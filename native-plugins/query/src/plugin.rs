use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use crate::{config::QueryConfig, hm_market, sr_info};
use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    HostClient, HostSnapshot, NewMessage, PluginHandler, PluginManifest, SendMessage, Shutdown,
    Subscribe,
};
use reqwest::Client;

const HTTP_TIMEOUT_SECS: u64 = 10;

const UPGRADE: ext_common::Upgrade = ext_common::upgrade!("/query", "query");

#[derive(Parser, Debug)]
#[command(
    name = "query",
    about = "Shenbot 原生插件：SimpleRockets 与鸿蒙应用市场信息查询"
)]
struct Cli {
    /// 配置目录（自动读取其中的 sr_info.toml 与 hm_market.toml）
    #[arg(long)]
    config_dir: Option<PathBuf>,

    /// 覆盖 sr_info 配置文件路径
    #[arg(long)]
    sr_config: Option<PathBuf>,

    /// 覆盖 hm_market 配置文件路径
    #[arg(long)]
    hm_config: Option<PathBuf>,
}

#[derive(Default)]
struct Counters {
    sr: AtomicUsize,
    hm: AtomicUsize,
}

struct QueryPlugin {
    counters: Arc<Counters>,
    config: QueryConfig,
    http: Client,
    startup_warnings: Vec<String>,
    stopped: AtomicBool,
}

impl QueryPlugin {
    fn new(config: QueryConfig, http: Client, startup_warnings: Vec<String>) -> Self {
        Self {
            counters: Default::default(),
            config,
            http,
            startup_warnings,
            stopped: AtomicBool::new(false),
        }
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    async fn send_reply(host: &HostClient, room_id: i64, msg_id: &str, text: String) {
        if let Err(err) = host
            .send_message(SendMessage {
                room_id,
                reply_to: Some(msg_id.to_owned()),
                text: Some(text),
                images: Vec::new(),
            })
            .await
        {
            tracing::warn!(%err, room_id, "query：发送回复消息失败");
        }
    }
}

struct Handler {
    plugin: QueryPlugin,
    log_layer: HostLogLayer,
}

#[async_trait]
impl PluginHandler for Handler {
    fn register_services(&self, services: &mut ica_ext_sdk::Services) -> Result<(), &'static str> {
        let counters = self.plugin.counters.clone();
        services.provide(ext_common::ServiceStatus(Box::new(move || {
            format!(
                "SR {}，HM {}",
                counters.sr.load(Ordering::Relaxed),
                counters.hm.load(Ordering::Relaxed)
            )
        })))
    }

    async fn on_ready(&self, host: HostClient, _snapshot: HostSnapshot) {
        self.log_layer.attach(host);
        for warning in &self.plugin.startup_warnings {
            tracing::warn!("{warning}");
        }
        tracing::info!("query 已就绪");
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if self.plugin.is_stopped() {
            return;
        }

        if UPGRADE.handle(&host, &msg).await {
            return;
        }
        // 留在 SDK 托管的回调内；宿主统一排空或在宽限期到期时取消。
        let plugin = &self.plugin;
        let sr = async {
            if let Some(action) = sr_info::parse_message(&msg) {
                plugin.counters.sr.fetch_add(1, Ordering::Relaxed);
                let Some(reply) =
                    sr_info::execute_action(&plugin.http, &plugin.config.sr_api_url, action).await
                else {
                    return;
                };
                if reply.warn {
                    tracing::warn!("{}", reply.text);
                }
                QueryPlugin::send_reply(&host, msg.room_id, &msg.msg_id, reply.text).await;
            }
        };
        let hm = async {
            if let Some(action) = hm_market::parse_message(&msg) {
                plugin.counters.hm.fetch_add(1, Ordering::Relaxed);
                let replies = hm_market::execute_action(
                    &plugin.http,
                    &plugin.config.hm_api_url,
                    &msg.sender_name,
                    action,
                )
                .await;
                for text in replies {
                    QueryPlugin::send_reply(&host, msg.room_id, &msg.msg_id, text).await;
                }
            }
        };
        tokio::join!(sr, hm);
    }

    async fn on_shutdown(&self, _host: HostClient, shutdown: Shutdown) {
        tracing::info!(
            ?shutdown.reason,
            grace_ms = shutdown.grace_ms,
            "query：收到停机通知，等待在途查询完成"
        );
        self.plugin.stopped.store(true, Ordering::Release);
    }
}

/// 构建独立实例。args 不含程序名，参数错误交给调用方处理。
pub fn build_plugin(
    args: Vec<std::ffi::OsString>,
    log_layer: ext_common::HostLogLayer,
) -> anyhow::Result<(ica_ext_sdk::PluginManifest, impl ica_ext_sdk::PluginHandler)> {
    let cli = Cli::try_parse_from(
        std::iter::once(std::ffi::OsString::from(env!("CARGO_PKG_NAME"))).chain(args),
    )?;

    let (config, startup_warnings) = QueryConfig::load(
        cli.config_dir.as_deref(),
        cli.sr_config.as_deref(),
        cli.hm_config.as_deref(),
    )
    .map_err(|_| anyhow::anyhow!("Query 配置读取或解析失败"))?;

    let http = Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()?;

    let manifest = PluginManifest {
        id: "query".into(),
        name: "外部查询工具集".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: vec![
                UPGRADE.command.into(),
                sr_info::CMD_PREFIX.into(),
                hm_market::CMD_PREFIX.into(),
            ],
            all_messages: true,
            ..Subscribe::default()
        },
    };

    let plugin = QueryPlugin::new(config, http, startup_warnings);
    Ok((manifest, Handler { plugin, log_layer }))
}
