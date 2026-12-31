# Shenbot 0.10 原生版：单进程部署

Windows 10+ MSVC 或 glibc Linux。`ica-bot` 和 `ica-plugin` 并排检出同一 0.10 分支。原生版直接把可信处理器装入 Bot，不再运行独立插件或 `plugin-host`。Python 仍由 Bot 托管。原生代码的致命错误可能终止整个 Bot，此模式不提供进程隔离。

## 构建与验证

在目标平台原生编译。以 Ubuntu 为例，准备 Rust 1.95+、`build-essential pkg-config libssl-dev`，运行验收还需 Python 3.10+；编译 Bot 需要对应的 Python 开发库（`python3-dev`）。不要混用两平台的发布目录。推荐放在允许执行且仅部署用户可写的本地文件系统。

以下命令在 **`ica-bot` 根目录**执行。`shenctl` 由 Bot 仓库提供，业务库仍由相邻的 `ica-plugin/native-plugins` 工作区构建。默认发布 Admin、Query、Noticer、Codex、Image、Namer 六个业务插件；DS Monitor 需要另给已审核的源码（也可设置 `DS_MONITOR_SOURCE`）。无需安装 PowerShell。首次构建会在发布目录生成 `shenctl`。

```text
cargo run --locked -p shenctl -- build
python -B ../ica-plugin/native-plugins/tests/single_bot.py target/dist
```

可选：在上面的回环命令后追加 `--check-upgrade`，在发布目录旁建立临时副本，使用本机 Cargo 缓存验证 `/query upgrade`，不拉取 Git、不替换原发布文件。

需要监测插件时在 `build` 后追加 `--monitor-source <源码目录>`，详见[构建约束和 GPL 许可](ds-monitor-shared.md)。Windows 需要可用的 Python 开发环境。建议固定 `PYO3_PYTHON`。首次使用空发布目录；`--output-dir` 可另指定目录，后续命令使用同一路径。离线验收复制程序、公共库、Admin、Query、名竞及已发布的监测库到临时目录，使用随机回环端口、合成配置和临时 Python 插件，验证房间授权、成员查询、跨房搜索、过期客户端拒绝、内置启停、并发回复、重载失败后旧代可用、恢复与重连。Linux 另外检查实际映射、子进程和正常停机。

## 迁移和启动

1. 在新目录整组构建、验收，保留旧版本用于整组回退。移除 Bot 配置的 `enable_ext`、`[ext]`；删除旧的 `*.plugins.toml` 注册清单，不再扫描它们。
2. 检查发布目录中的 [shared.toml](examples/shared.toml)。库文件、摘要、动态标准库、引擎和 Bot 在同一目录。按实际需要启用条目，避免 Python 与原生插件重复处理同一业务。新清单按 `ica-bot` 根目录启动填写，默认引用 `../ica-plugin/config` 和 `../ica-plugin/plugins`。旧清单不会自动改写，切换启动目录需核对原有路径。参数里的相对路径按 **启动目录** 解析，建议用绝对路径指定 Python 插件目录。
3. 先停止旧 Bot 和原插件进程，在 `ica-bot` 根目录执行 `target/dist/shenbot -c <Bot配置绝对路径>`（Windows 为 `shenbot.exe`）。只启动这一个程序。默认清单在程序旁，可用 `--plugins PATH` 指向同目录其他清单；修改清单需重启。
4. `/bot-ls` 查看内置、原生与 Python 插件。`builtin.admin`、`builtin.status`、`builtin.cache`、`builtin.message`、`builtin.room` 和 `builtin.permission` 常驻，`builtin.info` 和 `builtin.fetch` 可启停。管理员可使用 `/bot-disable-<client-id> builtin.info` 等命令；内置插件更新需重新构建 Bot。

## 命令和共享服务

`/admin services` 由 Admin 的命令表路由。仅宿主管理员直接发送时响应，自发、引用、附加参数和相似后缀不触发。输出只列同一进程中已发布 `ext_common::ServiceStatus` 的实例，按清单顺序显示：

- `query`：本代识别的 SR、HM 业务动作计数，包括帮助和参数提示，不等于外部 HTTP 成功次数。
- `noticer`：提醒服务就绪状态和发送队列深度/容量，不包含地址、账号、房间、令牌或消息。
- `codex`：已配置的允许群与告警群数量。
- `image`：全局生图开关状态、在途生图与排队计数。
- `namer`：并发上限与存档开关状态。

Admin 不要求所有提供者同时启用。停用后对应行消失；重载插件后新一代从零计数。无提供者时明确提示没有活动的状态服务。
命令表也用于 `/bot-history`、`/bot-search`、`/bot-media`、`/bot-sign`、`/noticer`、`/sr`、`/codex`、`/image` 和 `/namer` 系列；既有权限和参数规则保留。名竞命令的换行、名字内部空格和旧别名保持原语义。


## 更新与退场

- 只发布业务实现：`target/dist/shenctl build query`（Windows 用 `target/dist/shenctl.exe`），然后发送 `/bot-reload-<client-id> query`。即使只指定一个插件也按相同包集合构建以保持共同依赖一致，仅发布目标动态库和摘要侧车。DS Monitor 更新需另给 `--monitor-source`。公共产物、编译器、共享 SDK 或构建特性改变后，请在新目录整组准备并停机替换。发布采用逐文件原子替换，并非整组事务；已有 `shared.toml` 不会覆盖。切换可选监测插件或工具链时使用空发布目录，避免遗留旧文件。
- 原有 `<命令> upgrade [git]` 对原生插件默认关闭，需可信工作区、管理员身份和该子项显式 `allow_self_reload = true`。升级器会自动从 Bot 根目录、原生工作区、插件仓根目录或发布目录定位可信业务工作区；`upgrade git` 只快进 `ica-plugin`，不修改 Bot 仓库，并只调用清单同目录下的 `shenctl`。首次从旧部署升级需先整组发布。DS Monitor 不提供自动构建和 `--publish`；需要周期监测时会派生原来的 watch 工作进程，其他引擎也可能临时启动进程。
- 群管、Noticer、监测只允许串行退场。并行模式先等新实例就绪再换路由；串行失败时用旧映射重新创建实例，不保证持久化副作用回滚。停止接单后排空事件，超时取消后要等任务和关闭钩子确实结束，不能确认时隔离该单元直到宿主重启。回执不明不自动重发。
- **逻辑卸载，不执行 `FreeLibrary` 或 `dlclose`**。每个新摘要使用独立 `.loaded` 副本，已加载的相同摘要复用映射；Bot 启动时会自动清理历史未占用的 `.loaded` 影子副本。进程内最多保留 128 个不同映射，达到上限时拒绝新映射。进程重启不自动迁移内存状态。清单摘要只能识别误混，不是签名或沙箱；所有插件必须可信。

## 业务差异

名竞的属性、加成和基础面板已原生化。战斗和评分保留原 JS 引擎，队友评、CQP、DIY 使用预构建的 tswn-cli，存档兼容原 PostgreSQL 结构。详见 [名竞](namer-commands.md)。此模式不扩展 Tailchat。
