# shenbot 插件市场

本仓库存放 [shenbot](https://github.com/shenjackyuanjie/icalingua-bridge-bot) 的 Python 和 Rust 原生插件。Windows 和 Linux 单进程原生宿主部署、升级和回退见 [迁移说明](docs/shared-host.md)。

- [ica_typing.py](ica_typing.py)：ICA/Tailchat 消息、客户端和 hook 的类型声明。
- [shenbot_api.py](shenbot_api.py)：Rust 内置模块 `shenbot_api` 的类型声明兼测试占位实现（同步至 **0.10.0** / ICA API **2.0.6** / Tailchat API **2.0.0**）。
- `plugins/*.py`：Bot 自动发现并加载的 Python 插件（当前保留 `base.py`、`status.py`、`bmcl.py`、`hyp_vote.py`、`score.py`）。
- `plugins/<name>/`：插件与原生引擎共用的辅助包或静态资源（如 `namerena_support/md5/`），不作为独立插件加载。
- `tools/`：离线维护脚本（如 `namer_history.py` 及其离线重算支撑 `namerena.py`），不参与 Bot 在线扫描。
- `native-plugins/`：单进程原生 Bot、共享引擎、六个原生业务插件及可选 DS Monitor 适配器。

## 0.10 单进程原生插件

在相邻的 `ica-bot` 根目录执行 `cargo run --locked -p shenctl -- build`。管理、查询、额度、绘图、提醒、名竞和可选监测统一在 [shared.toml](docs/examples/shared.toml) 注册。只启动发布目录中的 `shenbot`，不要再启动另一份 Bot。详见 [部署与回环验收](docs/shared-host.md)。

### 原生命令与状态服务

Admin（含群管、查询、签到）、Codex、Image、Noticer、Query（`/sr`）、Namer 均已接入 SDK 命令注册表。宿主管理员可直接发送 `/admin services` 查看同一进程中各已注册插件的脱敏状态（`query`、`noticer`、`codex`、`image`、`namer`）。详见 [命令和共享服务](docs/shared-host.md#命令和共享服务)。

### 管理员升级原生插件

六个插件共用 `ext_common::upgrade!`，以逻辑插件 ID 为目标：`/admin upgrade`、`/query upgrade`、`/noticer upgrade`、`/codex upgrade`、`/image upgrade`、`/namer upgrade`。`/sr` 与 `/hm` 属于同一个 `query`，签到与群管属于 `admin`。

- `/image upgrade` 从本地源码构建 `image`，成功后请求宿主热重载该插件。`/image upgrade git` 先检查已跟踪文件干净，再对 `ica-plugin` 当前分支执行 `git pull --ff-only --no-rebase`。其他五个前缀相同。
- Git 模式更新的是本仓库，只发布并重载指定插件，不更新相邻的 `ica-bot`；首次编译请先将相邻 Bot 仓库同步到 0.10 分支。构建失败不重载，不自动回滚已拉取的代码。仅重载现有二进制请用 `/bot-reload-<宿主编号> <插件ID>`。
- 限宿主管理员直接发送，引用消息和机器人自发消息不会触发。遵循宿主房间限制，`codex` 和 `image` 还要求在各自白名单群内使用。六个插件共用工作区升级锁，冲突时稍后再试。宿主受理不代表新版启动成功，使用 `/bot-ls` 核对。
- 确保源码和上游可信；升级器自动从 Bot 根目录、插件仓根目录、原生工作区或发布目录定位可信 `native-plugins` 工作区。只有清单中获授 `allow_self_reload = true` 的插件可以发起自升级。

## 插件文档

- [绘图插件 image](docs/codex-image.md)：`/image gpt` 和 `/image nano`（别名 `/image gemini`）生图与引用改图，审核预览后通过 `/image confirm` 生成。 `/image moss` 纯文生图；`/image diff <描述>` 默认对比 GPT、Gemini、MOSS，带图时对比前两家，确认后每路分别计费。
- [Codex 订阅查询](docs/codex.md)：指定群 `/codex check`，默认只读复用 DSH 当前账号，也可用 `dsh_account_email` 固定查询指定账号，显示套餐、剩余额度与重置时间；每两分钟通过 `HostClient::spawn` 轮询并提醒档位变化与 reset。
- [DeepSeek 监测](docs/ds-monitor-shared.md)：运行副本、命令、更新回滚与发布熔断。
- [名竞小工具 namer](docs/namer-commands.md)：命令表、依赖与配置项、`+ol` 导出格式、结构化存档及离线重算。
- [Socket.IO + oicq Python API 2.0.6](docs/oicq-plugin-api.md)：Python 插件消息结构、查询、转发、文件上传与连接代次约束。

## Python 插件文件规范

每个启用插件必须：

1. 使用 `from __future__ import annotations`，避免类型标注在运行时导入 IDE 类型文件。
2. 只在 `if TYPE_CHECKING:` 中导入 `ica_typing`。
3. 定义字符串常量 `VERSION`。
4. 定义唯一的 `PLUGIN_MANIFEST = PluginManifest(...)`，并使用 `version=VERSION`。
5. 只暴露 Bot 支持的 hook，参数顺序与类型保持一致。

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

`on_reload`、`on_config` 和 `require_config` 不是当前 PluginHost hook。配置应通过 `PluginManifest.config` / `ConfigStorage` 声明，并在 `on_load` 中读取。

## 验证

```powershell
# Python 插件与工具测试
uv run --no-project --no-cache --python 3.12 --with-requirements requirements.txt -m unittest discover -s tests -q
ruff check .

# 原生插件工作区
cargo test --manifest-path native-plugins/Cargo.toml --workspace
cargo clippy --manifest-path native-plugins/Cargo.toml --workspace --all-targets
cargo +nightly fmt --manifest-path native-plugins/Cargo.toml --all --check
```
