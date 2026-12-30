# shenbot 插件市场

本仓库存放 [shenbot](https://github.com/shenjackyuanjie/icalingua-bridge-bot) 的 Python 和 Rust 插件。Windows 和 Linux 共享宿主部署、升级和回退见 [迁移说明](docs/shared-host.md)。

- [ica_typing.py](ica_typing.py)：ICA/Tailchat 消息、客户端和 hook 的类型声明。
- [shenbot_api.py](shenbot_api.py)：Rust 内置模块 `shenbot_api` 的类型声明兼测试占位实现。
- `plugins/*.py`：Bot 会发现并加载的 Python 插件（当前保留 `base.py`、`status.py`、`bmcl.py`、`hyp_vote.py`、`namerena.py`、`score.py`）。
- `plugins/*.py_disable`：明确停用的插件源码；不会被 Bot 扫描。
- `plugins/<name>/`：插件共用的辅助包或资源，不作为独立插件加载。
- `native-plugins/`：基于 `ica-ext-sdk` 的 Rust 原生外部进程插件 Cargo workspace（包含共享宿主、六个原生业务包与可选 DS Monitor 适配器，独立 stdio 仍可用）。

## shenbot 0.9.6 / Socket.IO + oicq API 2.0.6

宿主声明同步到 **0.9.6**，ICA API 为 **2.0.6**，Tailchat API 保持 **2.0.0**。
版本和插件变更见 [更新日志](CHANGELOG.md)。

本轮以 Icalingua++ 实际 **Socket.IO + oicq Bridge** 对齐 Bot 可消费的数据与操作 API，
不扩展 Milky/OneBot，也不复制 native 桌面 UI。Python API `2.0.6` 与 Bridge 的服务版本、
`protocolVersion` 分开；完整方法签名、消息结构、事件参数及边界见
[oicq 插件 API 指南](docs/oicq-plugin-api.md)。

- 接收消息新增 `files/file/at/time/code/reply/raw_data/raw_msg`、状态字段、`to_dict()` 和
  `to_forward_node()`；保留旧 `reply_msg_*` 等接口。接收 `at` 是 `bool|'all'|None`，
  与发送 `IcaSendMessage.at` 的 mention 数组不同；接收 `time` 为毫秒或 `None`。
- 历史、关键词/发送者搜索、上下文、图片查询返回 `list[IcaNewMessage]`，可直接分析。
  `get_loaded_messages` 仅读缓存，查询不会重放到新消息 hook。
- 通用 `emit_event/request_event`、目录/系统申请、合并转发与分片文件/专用 fileMgr 接口复用
  Bot 连接。发送 `bool` 仅表示传输受理，不表示 QQ 最终成功；仅对真实有 ACK 的事件等待结果。
- 本体主连接未接通 `reportRead/stopFetchingHistory`，oicq 的 `getPrivateFileUrl` 未实现。
  新通用 API 对这些已知不可达点提前报错；旧 `report_read` 保留兼容，不能当已读成功回执。
- [bridge_query.py](plugins/bridge_query.py_disable)（已并入原生外部插件 `admin-ext`）提供管理员命令：`/bot-history [1-20]`、
  `/bot-search <关键词>`、回复消息 `/bot-media`。只操作当前房间、输出限长纯文本摘要，
  不自动发送、不下载媒体、不逐条回放历史。历史首屏会触发本体未读/提及状态更新。

## 原生外部插件（`native-plugins/`）

配合 shenbot 0.10 的 `ica-ext-sdk` 和 `shen-runtime`，本仓库维护 `native-plugins/` Rust workspace（公共日志桥接库 `ext-common`，全部使用宿主结构化 Log API）：

| 二进制 | 插件 ID | 替代的旧 Python 插件 | 清单模板 | 热切模式 |
| --- | --- | --- | --- | --- |
| `codex-ext` | `codex` | —（旧 Python 实现已移除） | [codex.plugins.toml](docs/examples/codex.plugins.toml) | `overlap` |
| `image-ext` | `image` | 从 `codex-ext` 拆出 | [image.plugins.toml](docs/examples/image.plugins.toml) | `overlap` |
| `noticer-ext` | `noticer` | [noticer.py_disable](plugins/noticer.py_disable) | [noticer.plugins.toml](docs/examples/noticer.plugins.toml) | `serial` |
| `admin-ext` | `admin` | [group_door.py_disable](plugins/group_door.py_disable)、[bridge_query.py_disable](plugins/bridge_query.py_disable)、[sign.py_disable](plugins/sign.py_disable) | [admin.plugins.toml](docs/examples/admin.plugins.toml) | `serial` |
| `query-ext` | `query` | [sr_info.py_disable](plugins/sr_info.py_disable)（原 `hm_market.py` 已移除） | [query.plugins.toml](docs/examples/query.plugins.toml) | `overlap` |

独立模式构建方式（共享模式请使用 [shenctl](docs/shared-host.md)）：

```powershell
cargo build --release --manifest-path native-plugins/Cargo.toml
```

### 原生命令与状态服务

Admin、Codex、Image、Namer 使用 SDK 命令注册表。宿主管理员可直接发送 `/admin services` 查看同一共享进程中 Query 与 Noticer 的脱敏状态。详见[命令和共享服务](docs/shared-host.md#命令和共享服务)。

### 管理员升级原生插件

六个插件共用 `ext_common::upgrade!`，以插件 ID 为命令名：`/admin upgrade`、`/query upgrade`、`/noticer upgrade`、`/codex upgrade`、`/image upgrade`、`/namer upgrade`。`/sr` 与 `/hm` 属于同一个 `query`，签到与群管属于 `admin`。

- `/image upgrade` 从本地源码构建 `image-ext`，成功后请求宿主热重载该插件。`/image upgrade git` 先检查已跟踪文件干净，再对 `ica-plugin` 当前分支执行 `git pull --ff-only --no-rebase`。其他五个前缀相同。
- Git 模式更新的是共享仓库，但只发布并重载指定插件，不更新相邻的 `ica-bot`；首次编译请先将相邻 Bot 仓库同步到 0.10 分支。构建失败不重载，不自动回滚已拉取的代码。仅重载现有二进制请用 `/bot-reload-<宿主编号> <插件ID>`。
- 限宿主管理员直接发送，引用消息和机器人自发消息不会触发。遵循宿主房间限制，`codex` 和 `image` 还要求在各自白名单群内使用。六个插件共用工作区升级锁，冲突时稍后再试。宿主受理不代表新版启动成功，使用 `/bot-ls` 核对。
- 确保源码与上游可信，Bot 可以非交互地运行 Git 和 Cargo。清单中 `allow_self_reload = true` 才能自行重载，修改清单后需重启宿主。独立模式的 `admin` 使用 `ica-plugin` 根目录，其他五个使用 `native-plugins`，`binary` 指向 `native-plugins/target/release` 下的独立程序。共享模式统一使用 `native-plugins`，根 `binary` 指向发布目录的 `plugin-host[.exe]`。

## 插件文档

- [绘图插件 image-ext](docs/codex-image.md)：`/image gpt` 和 `/image nano`（别名 `/image gemini`）生图与引用改图，审核预览后通过 `/image confirm` 生成。
- Codex 订阅查询（旧 Python 实现已移除，现行使用 [native-plugins/codex](native-plugins/codex/README.md) 的 `codex-ext`）：指定群 `/codex check`，默认只读复用 DSH 当前账号，也可用 `dsh_account_email` 固定查询指定账号，
  显示套餐（含 Pro Lite 等新档位）、剩余额度与重置时间；`/codex` 或 `/codex help` 查看帮助。每两分钟轮询，剩余额度跨过 95%、90%、85% 等档位时提醒；
  额度上涨报告 reset，上次余额不为 0% 时附上“浪费了xx%额度😭”。
  配置和 DSH 离线/重启行为见 [使用说明](docs/codex.md)；原生外部插件清单模板见 [docs/examples/codex.plugins.toml](docs/examples/codex.plugins.toml)。
- DeepSeek 监测（旧 [ds_monitor.py](plugins/ds_monitor.py_disable) 已归档停用，现行使用原生外部插件）：运行副本、命令、更新回滚与发布熔断见
  [监测插件维护说明](docs/ds-monitor.md)；原生清单模板见 [docs/examples/ds_monitor.plugins.toml](docs/examples/ds_monitor.plugins.toml)。
- 名竞小工具（[namerena.py](plugins/namerena.py)）：命令表、依赖与配置项、`+ol` 导出格式见
  [namer 命令说明](docs/namer-commands.md)。

## 插件文件规范

每个启用插件必须：

1. 使用 `from __future__ import annotations`，避免类型标注在运行时导入 IDE 类型文件。
2. 只在 `if TYPE_CHECKING:` 中导入 `ica_typing`。
3. 定义字符串常量 `VERSION`。
4. 定义唯一的 `PLUGIN_MANIFEST = PluginManifest(...)`，并使用 `version=VERSION`。
5. 只暴露 Bot 支持的 hook，参数顺序与类型保持一致。

最小示例：

```python
from __future__ import annotations

from typing import TYPE_CHECKING

from shenbot_api import PluginManifest

if TYPE_CHECKING:
    from ica_typing import IcaClient, IcaNewMessage

VERSION = "0.1.0"

PLUGIN_MANIFEST = PluginManifest(
    plugin_id="example",
    name="示例插件",
    version=VERSION,
    description="示例",
    authors=["author"],
)


def on_ica_message(msg: IcaNewMessage, client: IcaClient) -> None:
    pass
```

### 支持的 hook

| Hook | 签名 |
|---|---|
| `on_load` | `() -> None` |
| `on_unload` | `() -> None` |
| `on_ica_message` | `(IcaNewMessage, IcaClient) -> None` |
| `on_ica_system_message` | `(IcaNewMessage, IcaClient) -> None` |
| `on_ica_delete_message` | `(IcaType.MessageId, IcaClient) -> None` |
| `on_ica_join_request` | `(IcaJoinRequest, IcaClient) -> None` |
| `on_ica_message_updated` | `(client: IcaClient, room_id: int, message_id: str, patch: dict) -> None` |
| `on_ica_bridge_event` | `(client: IcaClient, event: str, args: list[JSON]) -> None` |
| `on_tailchat_message` | `(TailchatReciveMessage, TailchatClient) -> None` |

2.0.6 新增的更新/Bridge 事件 hook **client 在前**，与旧消息 hook 参数顺序不同。
更新 hook 用于消费撤回、媒体后处理等 patch；Bridge 事件 hook 提供宿主转交的原事件参数。
按事件名处理并保留敏感 payload，不把广播操作提示当作单次请求 ACK；
[使用示例](docs/oicq-plugin-api.md#更新与-bridge-推送-hook)。

`on_reload`、`on_config` 和 `require_config` 不是当前 PluginHost hook。配置应通过
`PluginManifest.config` / `ConfigStorage` 声明，并在 `on_load` 中读取。

## PluginHost 生命周期约束

- Hook 表在插件加载或重载成功时形成快照；运行中重新绑定 `on_*` 函数不会立即生效。
- 插件不能在自己的 hook、`on_load` 或 `on_unload` 中重载、启停自身。
- `Scheduler.start()` 必须从受管理的 hook 或生命周期函数调用。Scheduler 会绑定当前插件代，卸载时由宿主取消。
- 普通 hook 允许并发执行；共享可变状态必须自行加锁或使用线程安全对象。
- 自建线程、HTTP 服务和子进程不受 PluginHost 自动管理。插件必须在 `on_unload` 中停止长期后台资源；无法立即取消的一次性线程至少要避免在旧插件代卸载后继续回发消息。
- 不要依赖插件模块的 `__name__`。每次加载使用独立内部模块名，`__file__` 仍指向实际插件文件。

## 验证

```powershell
uv run --no-project --python 3.12 -m unittest discover -s tests -v
ruff check .
```

测试遵循本仓库 [AGENTS.md 的最小必要原则](AGENTS.md#测试)：只保留关键业务流程、高风险边界和必要的缺陷回归。
插件入口只做一项轻量检查，防止重复 ID、缺少 manifest 或 hook 参数不匹配导致插件无法被宿主调用；不再锁定版本常量、类型注解或提示文案。
网络、进程和消息发送使用隔离替身；名竞仅保留一项可选的真实 CLI 互操作校验。不要为测试数量扩充输入排列或重复异常分支。
