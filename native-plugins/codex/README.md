# codex-ext

基于 `ica-ext-sdk` 的订阅查询与自动提醒插件。

- `/codex`、`/codex help`、`/codex check`：只读复用 DSH `.credentials.yaml` 查询 Codex 订阅额度；默认跟随 `activeId`，配置 `dsh_account_email` 后固定查询该邮箱对应的唯一账号，失败不回退其他账号。支持可选 `openai_usage_api_key` 月度花费段，以及每 2 分钟自动轮询与 reset / 5% 档位下降提醒。

绘图已迁移到 [image-ext](../image/README.md)，旧绘图命令仅提示迁移，不再触发请求。

## 构建与接入

```powershell
cargo build --release -p codex-ext
```

1. 配置文件沿用 `[main]` 结构，可直接 `--config` 指向本地已有的 `codex.toml`。
2. 将 [codex.plugins.toml 模板](../../docs/examples/codex.plugins.toml) 复制到 `ica-plugin/plugins/codex.plugins.toml`（本地忽略文件）并确认 `binary`、`args` 指向本机路径；宿主按清单加载原生 `codex-ext`。
