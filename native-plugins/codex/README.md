# codex-ext

基于 `ica-ext-sdk` 的订阅查询与自动提醒插件。

- `/codex`、`/codex help`、`/codex check`：只读复用 DSH `.credentials.yaml` 查询 Codex 订阅额度；默认跟随 `activeId`，配置 `dsh_account_email` 后固定查询该邮箱对应的唯一账号，失败不回退其他账号。支持可选 `openai_usage_api_key` 月度花费段，以及每 2 分钟自动轮询与 reset / 5% 档位下降提醒。

绘图已迁移到 [image-ext](../image/README.md)，旧绘图命令仅提示迁移，不再触发请求。

## 构建与接入

按[原生版部署](../../docs/shared-host.md)整组构建。在 [shared.toml](../../docs/examples/shared.toml) 启用 `codex`，`--config` 指向已有 `[main]` 结构的 `codex.toml`。
