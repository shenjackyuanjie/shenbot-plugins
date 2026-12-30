"""Windows / Linux，Python 3.10+：python tests/shared_stdio.py --dist <共享宿主构建目录>。

只模拟 Bot 的 NDJSON 管道，不连接 Bridge、数据库或查询服务。
"""

import argparse
import json
import queue
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

WORKSPACE = Path(__file__).resolve().parents[1]
PLUGINS = {"query": "overlap", "admin": "serial", "namer": "serial"}
if sys.platform == "win32":
    EXE_SUFFIX, LIB_SUFFIX = ".exe", ".dll"
    ENGINE, HOST, STD = "shen_engine.dll", "shen_host.dll", "std-*.dll"
elif sys.platform == "linux":
    EXE_SUFFIX, LIB_SUFFIX = "", ".so"
    ENGINE, HOST, STD = "libshen_engine.so", "libshen_host.so", "libstd-*.so"
else:
    raise SystemExit(f"不支持的平台：{sys.platform}")


def check(condition, detail):
    if not condition:
        raise AssertionError(detail)


def prepare(dist, tmp):
    runtime = list(dist.glob(STD))
    check(runtime, f"构建产物缺少 {STD}")
    for source in [dist / ENGINE, dist / HOST, *runtime]:
        shutil.copy(source, tmp)

    # 模拟 Bot 只复制启动器到影子目录；保留 Linux 执行权限。
    shadow = tmp / "shadow"
    shadow.mkdir()
    launcher = shadow / f"plugin-host{EXE_SUFFIX}"
    shutil.copy(dist / launcher.name, launcher)

    # 禁止回落到默认查询地址；帮助命令不使用 HTTP。
    for name in ("sr_info", "hm_market"):
        (tmp / f"{name}.toml").write_text(
            '[main]\napi_url = "offline://disabled"\n', encoding="utf-8"
        )
    (tmp / "group_door.toml").write_text("[main]\n", encoding="utf-8")
    (tmp / "namer.toml").write_text("[main]\ntelemetry = false\n", encoding="utf-8")

    config = tmp / "shared.toml"
    args_by_id = {p: ["--config-dir", str(tmp)] for p in ("query", "namer", "admin")}
    if "image" in PLUGINS:
        for name in ("codex", "image"):
            cfg = tmp / f"{name}.toml"
            cfg.write_text("[main]\nallowed_groups = [123456]\n", encoding="utf-8")
            args_by_id[name] = ["--config", str(cfg)]
        # 仅在本机回环、临时令牌和非生产端口运行；不发真实提醒。
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        cfg = tmp / "noticer.toml"
        cfg.write_text(
            f'[noticer]\nhost = "127.0.0.1"\nport = {port}\ntoken = "{secrets.token_hex(16)}"\n'
            "[noticer.rooms.test]\nroom_id = -123456\n",
            encoding="utf-8",
        )
        args_by_id["noticer"] = ["--config", str(cfg)]
    if "ds_monitor" in PLUGINS:
        # 独立空状态、不可执行占位：禁止运行真实监测和部署程序。
        worker = f"ds-monitor{EXE_SUFFIX}"
        (tmp / worker).touch()
        (tmp / "monitor.toml").touch()
        args_by_id["ds_monitor"] = [
            "serve-ica",
            "--monitor-dir",
            str(tmp),
            "--worker-binary",
            worker,
            "--config",
            "monitor.toml",
            "--start-paused",
            "--no-analyze",
        ]
    with config.open("w", encoding="utf-8") as output:
        for plugin, mode in PLUGINS.items():
            args = json.dumps(args_by_id[plugin], ensure_ascii=False)
            library = f"{plugin}{LIB_SUFFIX}"
            for name in (library, f"{library}.json"):
                shutil.copy(dist / name, tmp)
            output.write(f'''[[plugins]]
id = "{plugin}"
library = "{library}"
args = {args}
enabled = true
allow_self_reload = false
drain_timeout_ms = 4000
reload_mode = "{mode}"
''')
    return launcher, config


def check_shared_runtime(pid, tmp):
    if sys.platform != "linux":
        return
    # 一个 ELF 文件通常有多个映射段，按设备、inode 和路径去重。
    mapped = set()
    with Path(f"/proc/{pid}/maps").open(
        encoding="utf-8", errors="surrogateescape"
    ) as maps:
        for line in maps:
            fields = line.rstrip("\n").split(maxsplit=5)
            if len(fields) == 6 and fields[5].startswith("/"):
                path = Path(fields[5].removesuffix(" (deleted)"))
                mapped.add((fields[3], fields[4], path))
    for pattern in (ENGINE, HOST, STD):
        paths = [path for _, _, path in mapped if path.match(pattern)]
        check(
            len(paths) == 1 and paths[0].parent == tmp, f"{pattern} 映射异常：{paths}"
        )


def message(room, key, text, kind="new_message"):
    return {
        "type": kind,
        "room_id": room,
        "msg_id": key,
        "sender_id": 2,
        "sender_name": "模拟管理员",
        "role": "member",
        "content": text,
        "time_ms": 1,
        "is_from_self": False,
        "is_admin": True,
        "is_reply": False,
        "files": [],
    }


class Bot:
    def __init__(self, child):
        self.child = child
        self.lines = queue.Queue()
        self.req_id = 0
        self.enabled = set(PLUGINS)
        # Windows 匿名管道不能用 select；读取线程也避免宿主写满 stdout 后卡死。
        threading.Thread(target=self.read_stdout, daemon=True).start()

    def read_stdout(self):
        try:
            for line in self.child.stdout:
                self.lines.put(line)
        finally:
            self.lines.put(None)

    def send(self, **frame):
        self.child.stdin.write(
            json.dumps(frame, ensure_ascii=False).encode("utf-8") + b"\n"
        )
        self.child.stdin.flush()

    def expect(self, *kinds):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            try:
                line = self.lines.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                break
            if line is None:
                check(not kinds, f"等待 {kinds} 时宿主退出：{self.child.poll()}")
                return
            frame = json.loads(line)
            if frame["type"] == "log":
                continue
            check(frame["type"] in kinds, f"预期 {kinds or 'EOF'}，收到 {frame}")
            return frame
        raise TimeoutError(f"等待 {kinds or 'EOF'} 超时")

    def report(self):
        frame = self.expect("shared_report")
        entries = frame["entries"]
        check(sorted(e["id"] for e in entries) == sorted(PLUGINS), frame)
        for entry in entries:
            enabled = entry["id"] in self.enabled
            check(entry["name"] and entry["enabled"] is enabled, entry)
            check(entry["state"] == ("active" if enabled else "stopped"), entry)
        return frame.get("result")

    def handshake(self):
        hello = self.expect("hello")
        check(hello["protocol_version"] == 1 and hello["id"] == "shared", hello)
        check(sorted(hello["shared_ids"]) == sorted(PLUGINS), hello)
        sub = hello["subscribe"]
        check(sub["all_messages"] and sub["system_messages"], hello)
        self.send(
            type="hello_ack",
            client_id="offline",
            self_id=1,
            admin_list=[2],
            rooms=[],
            connection={"ready": True, "online": True, "account": 1, "generation": 1},
        )
        check(self.report() is None, "初始上报意外携带命令结果")

    def command(self, plugin, action, ok=True):
        self.req_id += 1
        self.send(type="shared_command", id=plugin, action=action, req_id=self.req_id)
        if ok and action == "disable":
            self.enabled.remove(plugin)
        elif ok and action == "enable":
            self.enabled.add(plugin)
        result = self.report()
        check(result and result["req_id"] == self.req_id, result)
        check(result["ok"] is ok and result["changed"] is ok, result)
        check(bool(result.get("error")) != ok, result)

    def replies(self, expected, reserved=None):
        # 先集齐所有回复，再逆序回执；串行阻塞、串房间、重复发送都会失败。
        pending = []
        while expected:
            reply = self.expect("send_message")
            key = reply["reply_to"]
            check(
                key in expected
                and reply["req_id"] not in pending
                and reply["req_id"] != reserved,
                reply,
            )
            room, marker = expected.pop(key)
            check(reply["room_id"] == room and marker in reply["text"], reply)
            pending.append(reply["req_id"])
        for req_id in reversed(pending):
            self.send(type="response", req_id=req_id, ok=True)

    def services(self, tag, sr_count):
        key = "services-" + tag
        self.send(**message(-1, key, "/admin services"))
        reply = self.expect("send_message")
        check(reply["room_id"] == -1 and reply["reply_to"] == key, reply)
        lines = reply["text"].splitlines()
        if sr_count is None:
            check(not any(s.startswith("query:") for s in lines), lines)
        else:
            check(f"query: SR {sr_count}，HM 0" in lines, lines)
        queues = [s for s in lines if s.startswith("noticer:")]
        if "noticer" in self.enabled:
            check(len(queues) == 1 and "队列 0/" in queues[0], lines)
        else:
            check(not queues, lines)
        self.send(type="response", req_id=reply["req_id"], ok=True)

    def parallel(self, tag):
        # 先让 admin 等待历史记录；在此期间 query 和 namer 必须仍能独立回复。
        self.send(**message(-1, tag + "-a", "/bot-history 1"))
        fetch = self.expect("fetch_messages")
        check(fetch["room_id"] == -1, fetch)
        self.send(**message(-2, tag + "-q", "/sr help"))
        self.send(**message(-3, tag + "-n", "/namer-help"))
        self.replies(
            {tag + "-q": (-2, "SimpleRockets"), tag + "-n": (-3, "/namer-peek")},
            fetch["req_id"],
        )
        record = message(-1, "history", "模拟历史-" + tag)
        self.send(
            type="response",
            req_id=fetch["req_id"],
            ok=True,
            result={"messages": [record]},
        )
        self.replies({tag + "-a": (-1, record["content"])})


def exercise(bot, dist, tmp):
    bot.handshake()
    check_shared_runtime(bot.child.pid, tmp)
    print("已激活", sorted(PLUGINS))
    # 真实 DLL/SO 跨库发现，权限不足、非完整路径不能产生回复。
    denied = message(-1, "denied", "/admin services")
    denied.update(is_admin=False, sender_id=3)
    bot.send(**denied)
    bot.send(**message(-1, "suffix", "/admin services-extra"))
    bot.parallel("initial")
    bot.services("initial", 1)
    if "image" in PLUGINS:
        # 命令经过真实宿主订阅和白名单，但只使用离线帮助，不发起生图或订阅查询。
        bot.send(**message(-123456, "codex-help", "/codex help"))
        bot.send(**message(-123456, "image-help", "/image help"))
        bot.replies(
            {
                "codex-help": (-123456, "Codex 帮助"),
                "image-help": (-123456, "生图完整帮助"),
            }
        )
    for key in ("noticer", "ds_monitor", "codex", "image", "namer"):
        if key in PLUGINS:
            bot.command(key, "reload")
    print("握手、三个插件并行回调与回执路由通过")

    # 系统消息只投递给订阅者；停用后也不能再接收普通消息。
    bot.send(**message(-2, "system-query", "/sr help", "shared_system"))
    bot.send(**message(-1, "system-admin", "/bot-media", "shared_system"))
    bot.replies({"system-admin": (-1, "/bot-media")})
    bot.command("query", "disable")
    bot.services("disabled", None)
    bot.send(**message(-2, "disabled", "/sr help"))
    bot.command("admin", "reload")
    bot.send(**message(-1, "admin", "/bot-media"))
    bot.send(**message(-3, "namer", "/namer-help"))
    bot.replies({"admin": (-1, "/bot-media"), "namer": (-3, "/namer-peek")})
    bot.command("query", "enable")
    bot.services("enabled", 0)
    print("注册命令鉴权、跨插件服务发现、停用摘除和新代统计通过")
    print("系统消息分流、独立启停与串行重载通过")

    # 只破坏临时副本。追加字节保持 PE/ELF 可加载，专门检验宿主没有绕过摘要校验。
    query = f"query{LIB_SUFFIX}"
    for name in (f"{query}.json", query):
        path = tmp / name
        if path.suffix == ".json":
            meta = json.loads(path.read_bytes())
            meta["engine"] = "0" * 64
            path.write_text(json.dumps(meta), encoding="utf-8")
        else:
            with path.open("ab") as file:
                file.write(b"bad")
        bot.command("query", "reload", ok=False)
        bot.send(**message(-2, name, "/sr help"))
        bot.replies({name: (-2, "SimpleRockets")})
        bot.services("failed-" + name, 1)
        shutil.copy(dist / name, path)
        bot.command("query", "reload")
        bot.services("restored-" + name, 0)
        print(f"{name} 损坏被拒、旧实例继续服务、恢复重载通过")
    bot.parallel("restored")
    check_shared_runtime(bot.child.pid, tmp)
    bot.send(type="shutdown", reason="host_exit", grace_ms=5000)
    bot.expect()  # 保持 stdin 打开直到 EOF，不能靠断管触发宿主退出。
    check(bot.child.wait(timeout=10) == 0, f"宿主退出码 {bot.child.returncode}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", required=True, type=Path)
    parser.add_argument(
        "--all",
        action="store_true",
        help="加载其余插件，若有 ds_monitor 制品也一并验证",
    )
    options = parser.parse_args()
    dist = options.dist.resolve(strict=True)
    if options.all:
        PLUGINS.update({"noticer": "serial", "codex": "overlap", "image": "serial"})
        if (dist / f"ds_monitor{LIB_SUFFIX}").exists():
            PLUGINS["ds_monitor"] = "serial"
    with tempfile.TemporaryDirectory(prefix="shared-stdio-") as directory:
        tmp = Path(directory).resolve()
        launcher, config = prepare(dist, tmp)
        cmd = [launcher, "--config", config, "--workspace", WORKSPACE]
        with subprocess.Popen(
            cmd, cwd=launcher.parent, stdin=subprocess.PIPE, stdout=subprocess.PIPE
        ) as child:
            try:
                exercise(Bot(child), dist, tmp)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)
    print("共享宿主正常停机，离线验收通过")


if __name__ == "__main__":
    main()
