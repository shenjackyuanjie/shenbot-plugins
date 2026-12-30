# 在 Windows 和 Linux 上把七个处理器挂到一个 Plugin Host

适用范围：Windows 10+ (MSVC) 或 glibc Linux (x86_64 GNU 实测)，可信的同工具链插件及 Socket.IO + oicq Bridge。使用同一功能分支的 `ica-bot` 和 `ica-plugin`，两仓库并排。无需改电脑的全局 PATH，不要单独复制旧程序目录的 DLL。

## 从 0.9 切换到 0.10

两仓并排检出 `feat/0.10`。`ica-bot/crates/shen-runtime` 提供实例管理器，插件仓库的宿主读取清单并注册工厂，不再维护另一套分发逻辑。ext v1 未变，但 Rust 接口和公共构建产物已变。

先在新发布目录整组构建并验收，再排空旧宿主，迁移清单与业务配置，切换 Bot 及根 unit。保留旧发布目录供整组回退；不要对 0.9 目录执行单库升级。真实共享库必须在同一个插件工作区闭包构建，不能拿 Bot 工作区的静态编译产物替换。

## 构建与验证

在目标平台原生编译。以 Ubuntu 为例，准备 Rust、`build-essential pkg-config libssl-dev`，运行验收还需 Python 3.10+；编译 Bot 需要对应的 Python 开发库（`python3-dev`）。不要混用两平台的发布目录。推荐放在允许执行且仅部署用户可写的本地文件系统。

在 `native-plugins` 目录执行。默认发布 Admin、Query、Noticer、Codex、Image、Namer 六个业务插件；DS Monitor 需要另给已审核的源码（也可设置 `DS_MONITOR_SOURCE`）。无需安装 PowerShell。首次构建会在发布目录生成 `shenctl`，旧脚本仅转发参数。

```text
cargo run --locked -p shenctl -- build
cargo run --locked -p shenctl -- build --monitor-source <web_craw源码目录>
python3 -X utf8 -B tests/shared_stdio.py --dist target/dist --all
```

Windows 可将 `python3` 换为 `python`。指定其他发布目录用 `--output-dir <目录>`。依赖已缓存时可执行 `cargo run --locked --offline -p shenctl -- build --offline`（前者用于编译工具，后者用于编译业务组）。

离线验证使用独立临时配置和模拟回执。检查同进程握手、同一请求编号空间、反序回执、系统消息、独立管理、端口重绑、监测单写锁、被损坏的产物和正常退出。不发到真实账号，不启动真实监测工作。若启用了监测构建，务必阅读 [版本约束和 GPL 许可](ds-monitor-shared.md)。

## 命令和共享服务

`/admin services` 由 Admin 的命令表路由。仅宿主管理员直接发送时响应，自发、引用、附加参数和相似后缀不触发。输出只列同一共享宿主中已发布 `ext_common::ServiceStatus` 的实例，按清单顺序显示：

- `query`：本代识别的 SR、HM 业务动作计数，包括帮助和参数提示，不等于外部 HTTP 成功次数。
- `noticer`：提醒服务就绪状态和发送队列深度/容量，不包含地址、账号、房间、令牌或消息。

Admin 不要求两个提供者同时启用。停用后对应行消失；重载 Query 后新一代从零计数。独立运行 Admin 或无提供者时明确提示没有活动的状态服务。
命令表也用于 `/bot-history`、`/bot-search`、`/bot-media`、`/codex`、`/image` 和 `/namer` 系列；既有权限和参数规则保留。名竞命令的换行、名字内部空格和旧别名保持原语义。

本轮改动涉及 SDK 的 Rust trait。即使之前已使用 0.10 开发版，也要同步两仓、整组重建和切换，不能把新库单独装进旧宿主。

## 迁移

1. 检查 `native-plugins/target/dist/shared.toml`（首次构建自动复制 [模板](examples/shared.toml)，后续不覆盖）。模板只启用 Query，各项按需设 `enabled = true`。插件参数相对 `native-plugins`，配置和数据库凭据仅放本机。`ds_monitor` 未提供外部源码时保持禁用。
2. 先停止旧 Bot 或退出全部准备迁移的独立插件，并把原分散的 `*.plugins.toml` 移出扫描目录，**禁用项也占用 ID**。保持 `plugins/namerena_support`；若不再使用 Python 名竞可把旧入口移出扫描目录。同一个宿主中，插件 ID `namer` 已由共享声明占用，不会再启用同 ID 的 Python 实例。
3. 将 [shared.plugins.toml](examples/shared.plugins.toml) 复制到 `plugins`。Linux 将 `binary` 改为 `../native-plugins/target/dist/plugin-host`，不要带 `.exe`。主配置启用 `enable_ext = true`，`[py].plugin_path` 指向该目录。根 ID 是 `shared`；`shared_ids` 与 `[[plugins]]` 的所有 ID 必须完全相符，包含停用项。生产配置无需进入 Git。
4. 启动新版 Bot，用 `/bot-ls` 检查每项的状态。管理员可用 `/bot-reload-<client-id> query` 独立重载，或用 `enable`、`disable` 管理。修改子项参数、初始启用集合后重载 `shared` 以重读清单；改动根声明、ID 集合时重启 Bot。管理命令只改变内存状态。
5. 回退时先排空并停止共享宿主，移出根 unit，恢复原独立声明，必要时恢复 Python 名竞。禁止两套实例同时写相同归档或接收付费任务。

## 更新与退场

- `plugin-host[.exe]` 是独立引导器，影子启动后按 `--config` 定位发布目录。Windows 加载 `shen_host.dll` 与 `shen_engine.dll`；Linux 加载 `libshen_host.so` 与 `libshen_engine.so`，通过 `$ORIGIN` 和 `$ORIGIN/..` 解析依赖。不需要全局设置 `LD_LIBRARY_PATH`，避免通过它引入其他版本。Linux 业务库（如 `query.so`）及摘要（`query.so.json`）须与清单同目录。验收脚本会核查 `/proc/<pid>/maps` 中宿主、引擎和 Rust 标准库各只有一份。
- 只发布业务实现：`target/dist/shenctl build query`（Windows 用 `target/dist/shenctl.exe`），然后重载 `query`。即使只指定一个插件也按相同包集合构建以保持共同依赖一致，仅发布目标动态库和摘要侧车。DS Monitor 更新需另给 `--monitor-source`。公共产物、编译器、共享 SDK 或构建特性改变后，请在新目录整组准备并停机替换。发布采用逐文件原子替换，并非整组事务；已有 `shared.toml` 不会覆盖。切换可选监测插件或工具链时使用空发布目录，避免遗留旧文件。
- 原有 `<命令> upgrade [git]` 对共享子插件默认关闭，需可信工作区、管理员身份和该子项显式 `allow_self_reload = true`。执行时以 `native-plugins` 为当前工作目录、使用默认文件名和目录布局；升级工具只调用清单同目录下的 `shenctl`。首次从旧部署升级需先整组发布。根 `allow_self_reload` 与此分开。DS Monitor 不提供自动构建和 `--publish`；需要周期监测时会派生原来的 watch 工作进程，其他引擎也可能临时启动进程。
- 群管、Noticer、监测只允许串行退场。并行模式先等新实例就绪再换路由；串行失败时用旧映射重新创建实例，不保证持久化副作用回滚。停止接单后排空事件，超时取消后要等任务和关闭钩子确实结束，不能确认时隔离该单元直到宿主重启。回执不明不自动重发。
- **逻辑卸载，不执行 `FreeLibrary` 或 `dlclose`**。每个新摘要使用独立 `.loaded` 副本，已加载的相同摘要复用映射。进程内最多保留 128 个不同映射，达到上限时拒绝新映射；排空并重启共享进程后再清理旧影子目录。进程重启不自动迁移内存状态。清单摘要只能识别误混，不是签名或沙箱；所有插件必须可信。

## 业务差异

名竞的属性、加成和基础面板已原生化。战斗和评分保留原 JS 引擎，队友评、CQP、DIY 使用预构建的 tswn-cli，存档兼容原 PostgreSQL 结构。详见 [名竞](namer-commands.md)。此模式不扩展 Tailchat。
