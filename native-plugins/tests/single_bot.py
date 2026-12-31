"""离线验收原生版：只复制测试需要的库，不使用用户清单、账号或 Bridge。"""

import argparse
import base64
import hashlib
import json
import os
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def listener(port=0):
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.listen()
    s.settimeout(11)
    return s


class Bridge:
    def __init__(self, s):
        self.c, _ = s.accept()
        self.c.settimeout(6)
        self.c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.f = self.c.makefile("rb", buffering=0)
        hdr = b""
        while not hdr.endswith(b"\r\n\r\n"):
            hdr += self.read(1)
            assert len(hdr) < 8192
        key = re.search(rb"sec-websocket-key: *([^\r]+)", hdr, re.IGNORECASE)[1]
        val = base64.b64encode(
            hashlib.sha1(key + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest()
        )
        self.c.sendall(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: "
            + val
            + b"\r\n\r\n"
        )
        self.send(
            "0"
            + json.dumps(
                {
                    "sid": os.urandom(12).hex(),
                    "upgrades": [],
                    "pingInterval": 25000,
                    "pingTimeout": 20000,
                    "maxPayload": 1000000,
                }
            )
        )
        opening = self.recv()
        while opening == b"3":
            opening = self.recv()
        assert opening.startswith(b"40"), opening[:8]
        self.send("40" + json.dumps({"sid": os.urandom(8).hex()}))
        self.emit(
            "requireAuth",
            os.urandom(32).hex(),
            {"version": "2.26.9", "protocolVersion": "2.26.9"},
        )
        frame = self.recv()
        while frame == b"3":
            frame = self.recv()
        assert b"auth" in frame
        if frame.startswith(b"451-"):
            assert len(self.recv()) == 64
        else:
            assert len(json.loads(frame[2:])[1]) in (64, 128)
        self.emit("authSucceed", {})
        self.emit(
            "onlineData",
            {"uin": 10001, "online": True, "nick": "fixture", "bkn": 0, "sysInfo": ""},
        )

    def read(self, n):
        b = b""
        while len(b) < n:
            d = self.f.read(n - len(b))
            assert d, "socket EOF"
            b += d
        return b

    def recv(self):
        _a, b = self.read(2)
        n = b & 127
        if n >= 126:
            n = int.from_bytes(self.read(2 if n == 126 else 8), "big")
        assert n < 2000000 and b & 128
        mask = self.read(4)
        raw = self.read(n)
        return bytes(v ^ mask[i % 4] for i, v in enumerate(raw))

    def send(self, s, opcode=1):
        b = s.encode() if type(s) == str else s
        n = len(b)
        self.c.sendall(
            bytes([128 + opcode])
            + (bytes([n]) if n < 126 else struct.pack("!BH", 126, n))
            + b
        )

    def emit(self, *a):
        self.send("42" + json.dumps(a))

    def msg(self, i, room, text):
        self.emit(
            "addMessage",
            {
                "roomId": room,
                "message": {
                    "_id": i,
                    "senderId": 20001,
                    "username": "fixture",
                    "content": text,
                    "time": int(time.time() * 1000),
                    "files": [],
                },
            },
        )

    def take(self):
        while True:
            b = self.recv()
            if b.startswith(b"42["):
                k, *v = json.loads(b[2:])
                if k == "sendMessage":
                    return v[0]

    def drain(self, duration):
        end = time.monotonic() + duration
        res = []
        while (
            time.monotonic() < end
            and select.select([self.c], [], [], max(0, end - time.monotonic()))[0]
        ):
            b = self.recv()
            if b.startswith(b"42[") and json.loads(b[2:])[0] == "sendMessage":
                res.append(json.loads(b[2:])[1])
        return res

    def drop(self, how):
        if how == "close":
            self.send(struct.pack("!H", 1000), 8)
            time.sleep(0.04)

        self.f.close()
        self.c.close()


PROBE = """from shenbot_api import PluginManifest
PLUGIN_MANIFEST = PluginManifest("probe", "probe", "fixture")
previous = None

def on_ica_message(msg, client):
    global previous
    if msg.content == "/probe":
        assert [room.room_id for room in client.status.rooms] == [-41]
        assert not client.send_message(client.new_message(-99, "blocked"))
        assert not client.delete_msg_raw(-99, "blocked")
        try:
            client.get_group_members(-99)
        except RuntimeError:
            pass
        else:
            raise AssertionError("disallowed room")
        members = client.get_group_members(-41)
        assert [g["group_id"] for g in client.get_groups()] == [41]
        assert [item.id for item in client.search_messages(0, "test")] == ["visible"]
        assert any(item.id == "visible" for item in client.get_loaded_messages(-41))
        previous = client
        client.send_message(msg.reply_with(members[0].nickname))
    elif msg.content == "/reconnected":
        assert not client.status.rooms
        assert not previous.status.rooms
        try:
            previous.get_loaded_messages(-41)
        except RuntimeError:
            pass
        else:
            raise AssertionError("stale cache access")
        assert not previous.send_message(msg.reply_with("stale"))
        client.send_message(msg.reply_with("fresh"))
"""


def check_services(c):
    def room(number):
        return {
            "roomId": number,
            "roomName": "fixture",
            "index": 0,
            "lastMessage": {},
            "unreadCount": 0,
            "priority": 3,
            "utime": 1,
        }

    c.emit("setAllRooms", [room(-41), room(-99)])
    c.msg("probe", -41, "/probe")

    # 被拒的发送、撤回、成员查询均不能抵达 Bridge；按实际 ACK 顺序核对。
    def answer(event, items):
        frame = c.recv()
        match = re.fullmatch(rb"42([0-9]+)(\[.*\])", frame)
        assert match and json.loads(match[2]) == event, frame[:90]
        c.send("43" + match[1].decode() + json.dumps([items]))

    answer(["getGroupMembers", 41], [{"user_id": 20, "nickname": "member"}])
    answer(["getGroups"], [{"group_id": 41}, {"group_id": 99}])
    answer(
        ["searchMessages", 0, "test", 0, None, None, None],
        [
            {"_id": "visible", "roomId": -41},
            {"_id": "blocked", "roomId": -99},
        ],
    )
    result = c.take()
    assert result["content"] == "member" and result["replyMessage"]["_id"] == "probe"


def verify(p, s, td, suffix, check_upgrade):
    c = Bridge(s)
    time.sleep(0.25)

    def ask(cmd):
        c.msg(os.urandom(6).hex(), -41, cmd)
        return c.take()["content"]

    plugins = ask("/bot-ls")
    assert all(
        key in plugins
        for key in (
            "builtin.status",
            "builtin.cache",
            "builtin.room",
            "builtin.message",
            "builtin.permission",
            "probe",
            "builtin.admin",
            "query",
            "namer",
            "admin(",
        )
    ), plugins
    assert "[失败]" not in plugins, plugins
    client = re.search(r"shenbot v[^\n]+-([0-9]{6})", plugins)[1]
    if (td / f"ds_monitor{suffix}").is_file():
        assert "ds_monitor" in plugins
        assert "已暂停" in ask("/monitor")
        assert "单独更新插件与 worker" in ask("/monitor update")
        assert "重载成功" in ask(f"/bot-reload-{client} ds_monitor")
        assert "已暂停" in ask("/monitor")
        print("监测 DLL 挂载、命令回复和串行重载通过")
    assert "常驻" in ask(f"/bot-disable-{client} builtin.admin")
    assert "禁用插件完成" in ask(f"/bot-disable-{client} builtin.info")
    c.msg("disabled", -41, "/bot-rs")
    assert not c.drain(0.2)
    assert "启用插件完成" in ask(f"/bot-enable-{client} builtin.info")
    assert client in ask("/bot-rs")
    if sys.platform.startswith("linux"):
        task = Path(f"/proc/{p.pid}/task")
        assert not any(
            f.read_text().strip() for f in task.glob("*/children") if f.exists()
        )
        maps = Path(f"/proc/{p.pid}/maps").read_text()
        assert all(
            name in maps for name in ("/query-", "/namer-", "/admin-", "libshen_engine")
        )
    print("内置管理防自锁、停用与恢复通过")
    if check_upgrade:
        # 只在临时发布副本中重建 Query，不拉取 Git、不替换原发布目录。
        assert "正在从本地源码构建 query" in ask("/query upgrade")
        c.c.settimeout(90)
        result = c.take()["content"]
        c.c.settimeout(6)
        assert "构建成功，宿主已受理热重载" in result, result
        print("从 Bot 发布目录定位业务仓、重建和受理自重载通过")
    check_services(c)
    for gen in range(2):
        pending = {
            "q": (-41, "/sr help", "SimpleRockets"),
            "n": (-42, "/namer-help", "/namer-peek"),
            # 换行后的 upgrade 是名字，离线夹具应进入普通计算而不是构建。
            "u": (-43, "/namer  \r\nupgrade", "未找到namerena运行文件"),
        }
        pending = {f"{gen}-{key}": item for key, item in pending.items()}
        for key, (room, text, _) in pending.items():
            c.msg(key, room, text)
        while pending:
            try:
                m = c.take()
            except TimeoutError as exc:
                raise AssertionError(f"未收到回复：{list(pending)}") from exc
            room, _, marker = pending.pop(m["replyMessage"]["_id"])
            assert room == m["roomId"] and marker in m["content"], m["content"][:80]
        if gen:
            break
        assert "重载成功" in ask(f"/bot-reload-{client} namer")
        meta = td / f"query{suffix}.json"
        previous = meta.read_bytes()
        meta.write_bytes(b"{}")
        assert "重载失败" in ask(f"/bot-reload-{client} query")
        assert "SimpleRockets" in ask("/sr help")
        assert "query: SR 2" in ask("/admin services")
        meta.write_bytes(previous)
        assert "重载成功" in ask(f"/bot-reload-{client} query")
        assert "query: SR 0" in ask("/admin services")
        c.drop("close")
        c = Bridge(s)
        time.sleep(0.2)
        c.emit("updateRoom", {"roomId": -41, "unreadCount": 1})
        assert ask("/reconnected") == "fresh"
    print("Python 成员查询、权限拒绝、重连代次与房间隔离通过")
    assert not c.drain(0.2)
    print("并发回包、串行重载、损坏拒绝与服务换代、重连后继续服务通过")
    c.drop("close")


def run(dist, td, s, check_upgrade):
    windows = os.name == "nt"
    suffix = ".dll" if windows else ".so"
    app = "shenbot.exe" if windows else "shenbot"
    for pattern in (app, "*shen_engine" + suffix, "*std-*" + suffix):
        for src in dist.glob(pattern):
            shutil.copy2(src, td / src.name)
    if check_upgrade:
        tool = "shenctl.exe" if windows else "shenctl"
        shutil.copy2(dist / tool, td / tool)
    cfg = []
    units = [("query", "overlap"), ("namer", "serial"), ("admin", "serial")]
    if (dist / f"ds_monitor{suffix}").is_file():
        units.append(("ds_monitor", "serial"))
        # 仅用临时空目录和不可执行的 worker 占位符；不得读取真实配置或启动 watch。
        worker = "ds-monitor.exe" if windows else "ds-monitor"
        (td / worker).touch()
        (td / "monitor.toml").touch()
    for name, mode in units:
        args = ["--config-dir", "."]
        if name == "ds_monitor":
            args = [
                "--monitor-dir",
                ".",
                "--worker-binary",
                worker,
                "--config",
                "monitor.toml",
                "--start-paused",
            ]
        for ext in (suffix, suffix + ".json"):
            shutil.copy2(dist / (name + ext), td / (name + ext))
        cfg.extend(
            [
                "[[plugins]]",
                f'id="{name}"',
                f'library="{name}{suffix}"',
                "args=" + json.dumps(args),
                "enabled=true",
                f"allow_self_reload={str(check_upgrade and name == 'query').lower()}",
                f'reload_mode="{mode}"',
            ]
        )
    (td / "shared.toml").write_text("\n".join(cfg))
    (td / "group_door.toml").write_text("[main]\n")
    (td / "namer.toml").write_text("[main]\ntelemetry=false\n")
    for name in ("sr_info", "hm_market"):
        (td / f"{name}.toml").write_text('[main]\napi_url="offline://disabled"\n')
    (td / "plugins").mkdir()
    (td / "config").mkdir()
    (td / "plugins/probe.py").write_text(PROBE, encoding="utf-8")
    port = s.getsockname()[1]
    (td / "fixture.toml").write_text(
        "\n".join(
            [
                "enable_ica=true",
                "enable_py=true",
                "[py]",
                "[ica]",
                f'host="http://127.0.0.1:{port}"',
                'private_key="' + os.urandom(32).hex() + '"',
                "allow_rooms=[-41,-42,-43]",
                "self_id=10001",
                "admin_list=[20001]",
                "notice_start=false",
            ]
        )
    )
    with subprocess.Popen(
        [td / app, "-c", "fixture.toml"],
        cwd=td,
        env={**os.environ, "CARGO_NET_OFFLINE": "true"},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as p:
        try:
            verify(p, s, td, suffix, check_upgrade)
        finally:
            if p.poll() is None:
                if windows:
                    p.terminate()
                else:
                    p.send_signal(signal.SIGINT)
            try:
                p.wait(12)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
                raise
        if not windows:
            assert p.returncode == 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", nargs="?", type=Path, default=Path("target/dist"))
    parser.add_argument(
        "--check-upgrade",
        action="store_true",
        help="在 Bot 的 target 下验证本地单库构建与自重载",
    )
    options = parser.parse_args()
    parent = options.dist.resolve().parent if options.check_upgrade else None
    with tempfile.TemporaryDirectory(dir=parent) as tmp, listener() as sock:
        run(options.dist.resolve(), Path(tmp), sock, options.check_upgrade)
