//! Admin ICA 外部进程插件入口。stdout 专用于 NDJSON，日志通过宿主 Log API 发送。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::path::PathBuf;

use admin_ext::{
    AdminHandler,
    config::{ConfigLoadOutcome, load_group_door_config},
    plugin_manifest,
};
use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "admin-ext", about = "ICA 外部插件：群门卫、签到与 Bridge 管理")]
struct Cli {
    /// group_door 配置文件路径（例如 config/group_door.toml）
    #[arg(long)]
    config: Option<PathBuf>,

    /// 配置目录路径（未指定 --config 时尝试读取 <dir>/group_door.toml）
    #[arg(long)]
    config_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();
    let cli = Cli::parse();

    let group_door_config =
        match load_group_door_config(cli.config.as_deref(), cli.config_dir.as_deref()) {
            ConfigLoadOutcome::Loaded { path, config } => {
                tracing::info!(
                    path = %path.display(),
                    forward_rules = config.request_forwards.len(),
                    mute_rules = config.mute_rules.len(),
                    default_mute_seconds = config.default_mute_seconds,
                    "已加载 group_door 配置"
                );
                config
            }
            ConfigLoadOutcome::Disabled { reason } => {
                tracing::warn!("{reason}");
                admin_ext::config::GroupDoorConfig::default()
            }
        };

    let handler = AdminHandler::new(log_layer, group_door_config);
    ica_ext_sdk::run(plugin_manifest(), handler).await?;
    Ok(())
}
