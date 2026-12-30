# image-ext

独立的 `/image` 绘图插件。只在编译时复用 `codex-ext` 库里的 DSH 登录读取和代理校验，无需运行额度查询进程。

1. 按[原生版部署](../../docs/shared-host.md)整组构建。
2. 在 [shared.toml](../../docs/examples/shared.toml) 启用 `image`，用 `--config` 指向 [image.toml](../../docs/examples/image.toml) 或兼容的旧配置。
3. 在白名单群发送 `/image` 看帮助；`/image gpt 一只纸鹤` 或 `/image nano 一只纸鹤` 预览，`/image confirm` 生成。

[命令、存档与迁移说明](../../docs/codex-image.md)
