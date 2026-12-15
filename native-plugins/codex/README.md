# codex-ext

Codex 订阅与生图的 Rust 原生外部进程插件（基于 `ica-ext-sdk` NDJSON v1 协议）；旧 Python 实现 `plugins/codex.py`、`plugins/codex_support/` 及其旧测试已移除。

## 功能与特性

- `/codex`、`/codex help`、`/codex check`：只读复用 DSH `.credentials.yaml` 查询 Codex 订阅额度；默认跟随 `activeId`，配置 `dsh_account_email` 后固定查询该邮箱对应的唯一账号，失败不回退其他账号。支持可选 `openai_usage_api_key` 月度花费段，以及每 2 分钟自动轮询与 reset / 5% 档位下降提醒。
- `/codex image ...`（及缩写子命令 `confirm`/`cancel`/`status`/`set`/`attach`/`direct`/`retry`）：双后端审核/润色/生图，兼容现有 PostgreSQL `codex` schema v5 存档与原子确认闸门。
- 支持 `reload_mode = "overlap"`：热切时新版立即接管新命令，旧版继续把已确认的在途生图任务执行完并回图到原群后再退出。

## 构建与接入

```powershell
cargo build --release -p codex-ext
```

1. 配置文件沿用 `[main]` 结构，可直接 `--config` 指向本地已有的 `codex.toml`。
2. 将 [codex.plugins.toml 模板](../../docs/examples/codex.plugins.toml) 复制到 `ica-plugin/plugins/codex.plugins.toml`（本地忽略文件）并确认 `binary`、`args` 指向本机路径；宿主按清单加载原生 `codex-ext`。
