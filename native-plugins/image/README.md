# image-ext

独立的 `/image` 绘图插件。只在编译时复用 `codex-ext` 库里的 DSH 登录读取和代理校验，无需运行额度查询进程。

1. 在 `native-plugins` 下运行 `cargo build --release -p image-ext`。
2. 配置 [image.toml](../../docs/examples/image.toml)，将 [清单](../../docs/examples/image.plugins.toml) 复制为 `plugins/image.plugins.toml`，核对路径，首次安装重启 shenbot。迁移时也可以让 `--config` 指向原 `config/codex.toml`。
3. 在白名单群发送 `/image` 看帮助；`/image gpt 一只纸鹤` 或 `/image nano 一只纸鹤` 预览，`/image confirm` 生成。

[命令、存档与迁移说明](../../docs/codex-image.md)
