# ds_monitor 共享模式

`web_craw` 直接提供 0.10 原生插件入口、命令和工作进程监管。`ds_monitor` 在 Bot 进程内运行，不再以 SDK 0.9 或独立插件进程接入。`ds-monitor` 与 `render-md` 仍是两个独立 CLI。

**进程边界**：开启周期监测时，仍有一个上游原本就监管的长驻 `ds-monitor watch` **业务子进程**。它执行抓取、分析、归档和通知，有自己的运行时；共享的是插件 Handler，不是抓取任务。渲染、手动分析和管理员部署也会按需运行受监管的工具。若部署要求连业务进程都不能存在，请不要启用本适配器。

## 构建与授权

在 `ica-bot` 根目录构建。默认不要求本机有 `web_craw`：未设置 `DS_MONITOR_SOURCE` 时 `AVAILABLE == false`，工厂明确返回错误，不能把此产物当作已接入的监测插件。设置后须**重新构建**，运行时设置该变量无效。

```powershell
# $sourceRoot 由本机指定，指向受信任的 web_craw 0.7.7 源码根目录。
$env:DS_MONITOR_SOURCE = (Resolve-Path -LiteralPath $sourceRoot).Path
cargo test --manifest-path ../ica-plugin/native-plugins/Cargo.toml -j 2 --locked -p ds-monitor-ext
cargo run --locked -p shenctl -- build --monitor-source $env:DS_MONITOR_SOURCE
python -B ../ica-plugin/native-plugins/tests/single_bot.py target/dist
```

发布时，在同一环境下按共享宿主的锁步构建流程生成引擎、宿主、业务动态库和清单，不要把单独编译的库混入另一组产物。另行准备来自同一受信版本的 `ds-monitor` 业务程序；本包不构建或更新它。

- 构建脚本只审核源码清单及摘要并指定 `src/ica_plugin.rs` 入口。编译器直接读取模块与公开配置模板，不再复制源码、截取函数或替换字段。缺文件或摘要不符会中止构建。
- 升级时需要审阅 `ds-monitor/build.rs` 中的文件清单及变动，尤其是权限、配置、进程门控、锁、发布和通知路径；复核后才可更新版本与摘要。不得提交本机路径、生成目录、凭据或外仓源码副本。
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
    "--monitor-dir", "../ica-plugin/native-plugins/monitor-sandbox",
    "--worker-binary", "target/release/ds-monitor-copy.exe",
    "--config", "monitor-test.toml",
    "--state-file", ".ds-monitor-tmp/ica-state.json",
    "--start-paused", "--no-analyze",
]
```

- `library` 相对原生清单；`--monitor-dir` 必填，相对宿主的工作目录。它必须是独立、受信的监测工作目录。适配器不修改宿主 cwd；仅为业务子进程设置目录。
- `--worker-binary` 必填。它和 `--config` 可用绝对路径，或相对 `--monitor-dir`。需使用真正的 `ds-monitor.exe` 或 `ds-monitor-copy.exe`（Linux 去掉 `.exe`），不能指向启动器或宿主。只检查定位和名称，不验证二进制来源。配置必须存在，默认 `config.toml`。旧配置需从 `args` 移除 `serve-ica`，只传选项。
- `--state-file` 只接受监测目录内的相对路径，不能含 `..`，示例即默认值。同一归档始终使用同一状态文件，不与其他实例共写。目录、配置和子目录均须受信；避免链接或配置把归档和状态指向别的实例。
- `--start-paused` 只决定**首次没有保存意图时**的默认值。已有 `enabled=true` 会在激活时启动真实监测。`--no-analyze` 不禁止抓取、通知或管理员手动操作。`--interval`、`--room-id` 沿用原监测语义。
- 共享模式拒绝 `--publish`，不启动自动部署任务；`/monitor update` 不构建外仓或请求自热切。手动 `/monitor deploy` 仍需宿主管理员权限且会执行真实发布。不要用它做连通性检查。

## 切换和离线验收

1. 先在没有任何历史状态的隔离目录验证，不能沿用生产配置、令牌和归档。上面的集成测试只用临时空配置、无执行能力的同名占位文件和 SDK 内存宿主，不访问网络，不运行 worker，不发送真实消息。
2. 生产切换前，先停用并排空旧 Python 插件或独立 `serve-ica` 和它监管的 `watch`。不要让不同入口同时使用同一归档。
3. 保持串行重载。工厂先验证参数、worker 与配置；旧代退出后，新代才在 `on_ready` 独占状态锁、读取最新意图并按需启动 `watch`。状态或启动失败经 `startup_error` 报告给宿主，不接收业务流量。锁随 Handler 释放。
4. 回退时先排空实例和 worker，再恢复配套的上一整组产物及清单。Windows 下更换运行副本前必须先停止使用它的业务进程。
