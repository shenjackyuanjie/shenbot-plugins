use std::path::PathBuf;

use crate::{
    AdminHandler,
    config::{ConfigLoadOutcome, load_group_door_config},
    plugin_manifest,
};
use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "admin", about = "Shenbot 原生插件：群门卫、签到与 Bridge 管理")]
struct Cli {
    /// group_door 配置文件路径（例如 config/group_door.toml）
    #[arg(long)]
    config: Option<PathBuf>,

    /// 配置目录路径（未指定 --config 时尝试读取 <dir>/group_door.toml）
    #[arg(long)]
    config_dir: Option<PathBuf>,
}

/// 构建独立实例。args 不含程序名，参数错误交给调用方处理。
pub fn build_plugin(
    args: Vec<std::ffi::OsString>,
    log_layer: ext_common::HostLogLayer,
) -> anyhow::Result<(ica_ext_sdk::PluginManifest, impl ica_ext_sdk::PluginHandler)> {
    let cli = Cli::try_parse_from(
        std::iter::once(std::ffi::OsString::from(env!("CARGO_PKG_NAME"))).chain(args),
    )?;

    let group_door_config =
        match load_group_door_config(cli.config.as_deref(), cli.config_dir.as_deref()) {
            ConfigLoadOutcome::Loaded { config, .. } => {
                tracing::info!(
                    forward_rules = config.request_forwards.len(),
                    mute_rules = config.mute_rules.len(),
                    default_mute_seconds = config.default_mute_seconds,
                    "已加载 group_door 配置"
                );
                config
            }
            ConfigLoadOutcome::Disabled { .. } => {
                tracing::warn!("未指定或无法加载配置，已禁用 group_door 规则");
                crate::config::GroupDoorConfig::default()
            }
        };

    let handler = AdminHandler::new(log_layer, group_door_config);
    Ok((plugin_manifest(), handler))
}

#[cfg(test)]
mod tests {
    use ext_common::{HostLogLayer, shared_dispatch, shared_handler};
    use ica_ext_sdk::{HostClient, Shutdown, ShutdownReason};

    #[test]
    fn invalid_args_reject_only_the_candidate() {
        // 不能把第一个参数当成程序名忽略，也不能由 clap 退出整个宿主。
        assert!(crate::build_plugin(vec!["--invalid-flag".into()], HostLogLayer::new()).is_err());
        assert!(crate::build_plugin(vec![], HostLogLayer::new()).is_ok());
    }

    #[tokio::test]
    async fn reload_keeps_logs_on_their_own_instance_and_revokes_old_output() {
        struct Logs(tokio::sync::mpsc::UnboundedSender<String>);
        impl ica_ext_sdk::HostServices for Logs {
            fn log(&self, _id: &str, _level: ica_ext_sdk::LogLevel, message: String) {
                self.0.send(message).unwrap();
            }
        }
        let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let root = HostClient::new(std::sync::Arc::new(Logs(tx)));
        let mount = || {
            let host = root.scoped("admin".into(), None);
            let layer = HostLogLayer::new();
            let (manifest, handler) =
                tracing::dispatcher::with_default(&shared_dispatch(layer.clone()), || {
                    crate::build_plugin(vec![], layer.clone()).unwrap()
                });
            assert_eq!(manifest.id, "admin");
            layer.attach(host.clone());
            (host, shared_handler(handler, layer))
        };
        let (old, first) = mount();
        let (new, second) = mount();
        while frames.try_recv().is_ok() {}
        old.revoke();
        let shutdown = |grace_ms| Shutdown {
            reason: ShutdownReason::Reload,
            grace_ms,
        };
        tokio::join!(
            first.on_shutdown(old, shutdown(101)),
            second.on_shutdown(new, shutdown(202))
        );
        let mut logs = String::new();
        while let Ok(frame) = frames.try_recv() {
            logs.push_str(&frame);
        }
        assert!(!logs.contains("grace_ms=101"));
        assert!(logs.contains("grace_ms=202"));
    }
}
