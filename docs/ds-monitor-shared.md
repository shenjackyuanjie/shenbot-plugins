# ds_monitor 共享模式

`ds-monitor-ext` 把原生 `serve-ica` 的命令解析、权限检查、消息回执、启停和子树监管放进 Plugin Host，使用宿主的 SDK、Tokio 和日志通道。它不运行外仓 `main`、不启动第二个 `serve-ica`，也不加载 Python 插件。外仓独立模式保持不变。

**进程边界**：开启周期监测时，仍有一个上游原本就监管的长驻 `ds-monitor watch` **业务子进程**。它执行抓取、分析、归档和通知，有自己的运行时；共享的是插件 Handler，不是抓取任务。渲染、手动分析和管理员部署也会按需运行受监管的工具。若部署要求连业务进程都不能存在，请不要启用本适配器。

## 构建与授权

在 `native-plugins` 工作区构建。默认不要求本机有 `web_craw`：未设置 `DS_MONITOR_SOURCE` 时 `AVAILABLE == false`，工厂明确返回错误，不能把此产物当作已接入的监测插件。设置后须**重新构建**，运行时设置该变量无效。

```powershell
# $sourceRoot 由本机指定，指向受信任的 web_craw 0.7.6 源码根目录。
$env:DS_MONITOR_SOURCE = (Resolve-Path -LiteralPath $sourceRoot).Path
cargo check -j 3 --offline --locked -p ds-monitor-ext
cargo test -j 3 --offline --locked -p ds-monitor-ext
```

发布时，在同一环境下按共享宿主的锁步构建流程生成引擎、宿主、业务动态库和清单，不要把单独编译的库 混入另一组产物。另行准备来自同一受信版本的 `ds-monitor` 业务程序；本包不构建或更新它。

- 构建脚本只读列明的 Rust 文件，规范化换行后校验整组 SHA-256，再在 Cargo `OUT_DIR` 中生成模块。它不运行上游构建脚本、不读取真实配置、示例配置、归档或字体，也不依赖上游的 Git 版 SDK。缺文件或摘要不符会中止构建，不会悄悄回退。
- 升级时需要审阅 `ds-monitor/build.rs` 中的文件清单和变换点，尤其是权限、配置、进程门控、锁、发布和通知路径；复核后才可更新版本与摘要。不得提交本机路径、生成目录、凭据或外仓源码副本。
- 上游 `web_craw` 及本适配包按 `GPL-3.0-or-later` 使用。可选构建不消除分发义务。对外分发包含上游实现的产物前，应核对组合程序及依赖的许可兼容性，随附许可、版权和修改说明，并按许可提供完整对应源码、适配与构建脚本。业务 worker、字体及其他第三方材料还需核对各自许可。

## 共享清单示例（默认关闭）

```toml
[[plugins]]
id = "ds_monitor"
library = "ds_monitor.dll" # Linux: ds_monitor.so
enabled = false
reload_mode = "serial"
allow_self_reload = false
drain_timeout_ms = 120000
args = [
    "serve-ica",
    "--monitor-dir", "monitor-sandbox",
    "--worker-binary", "target/release/ds-monitor-copy.exe",
    "--config", "monitor-test.toml",
    "--state-file", ".ds-monitor-tmp/ica-state.json",
    "--start-paused", "--no-analyze",
]
```

- `library` 相对共享清单；`--monitor-dir` 必填，相对宿主的工作目录（指定 `--workspace` 时以其为准）。它必须是独立、受信的监测工作目录。适配器不修改宿主 cwd；仅为业务子进程设置目录。
- `--worker-binary` 必填。它和 `--config` 可用绝对路径，或相对 `--monitor-dir`。需使用真正的 `ds-monitor.exe` 或 `ds-monitor-copy.exe`（Linux 去掉 `.exe`），不能指向启动器或宿主。只检查定位和名称，不验证二进制来源。配置必须存在，默认 `config.toml`。原 `serve-ica` 字样可省略；`args` 不包含程序名。
- `--state-file` 只接受监测目录内的相对路径，不能含 `..`，示例即默认值。同一归档始终使用同一状态文件，不与其他实例共写。目录、配置和子目录均须受信；避免链接或配置把归档和状态指向别的实例。
- `--start-paused` 只决定**首次没有保存意图时**的默认值。已有 `enabled=true` 会在激活时启动真实监测。`--no-analyze` 不禁止抓取、通知或管理员手动操作。`--interval`、`--room-id` 沿用原监测语义。
- 共享模式拒绝 `--publish`，不启动自动部署任务；`/monitor update` 不构建外仓或请求自热切。手动 `/monitor deploy` 仍需宿主管理员权限且会执行真实发布。不要用它做连通性检查。

## 切换和离线验收

1. 先在没有任何历史状态的隔离目录验证，不能沿用生产配置、令牌和归档。上面的集成测试只用临时空配置、无执行能力的同名占位文件和 SDK 内存通道，不访问网络，不运行 worker，不发送真实消息。
2. 生产切换前，先停用并排空旧 Python 插件或独立 `serve-ica` 和它监管的 `watch`。不要让不同入口同时使用同一归档。
3. 保持串行重载。工厂先验证参数、worker 与配置；旧代退出后，新代才在 `on_ready` 独占状态锁、读取最新意图并按需启动 `watch`。状态或启动失败经 `startup_error` 报告给宿主，不接收业务流量。锁随 Handler 释放。
4. 回退时先排空共享实例并确认旧业务子树结束，再恢复独立入口。Windows 下更新运行副本也要先停止使用该副本的业务进程。
