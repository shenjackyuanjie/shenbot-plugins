//! Query ICA 外部进程插件入口。stdout 专用于 NDJSON，日志通过宿主 Log API 发送。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    HelloAck, HostClient, NewMessage, PluginHandler, PluginManifest, SendMessage, Shutdown,
    Subscribe,
};
use query_ext::{config::QueryConfig, hm_market, sr_info};
use reqwest::Client;
use tokio::sync::Notify;

const HTTP_TIMEOUT_SECS: u64 = 10;

const UPGRADE: ica_ext_sdk::utils::CargoUpgrade = ica_ext_sdk::utils::CargoUpgrade {
    command: "/query",
    package: env!("CARGO_PKG_NAME"),
    workspace: ".",
};

#[derive(Parser, Debug)]
#[command(
    name = "query-ext",
    about = "ICA 外部插件：SimpleRockets 与鸿蒙应用市场信息查询"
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

struct TaskTracker {
    active: AtomicUsize,
    zero: Notify,
}

impl TaskTracker {
    fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            zero: Notify::new(),
        }
    }

    fn enter(self: &Arc<Self>) -> TaskGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        TaskGuard {
            tracker: self.clone(),
        }
    }

    async fn wait_idle(&self) {
        while self.active.load(Ordering::Acquire) > 0 {
            self.zero.notified().await;
        }
    }
}

struct TaskGuard {
    tracker: Arc<TaskTracker>,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if self.tracker.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.tracker.zero.notify_waiters();
        }
    }
}

struct QueryPlugin {
    config: QueryConfig,
    http: Client,
    startup_warnings: Vec<String>,
    stopped: AtomicBool,
    tasks: Arc<TaskTracker>,
}

impl QueryPlugin {
    fn new(config: QueryConfig, http: Client, startup_warnings: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            config,
            http,
            startup_warnings,
            stopped: AtomicBool::new(false),
            tasks: Arc::new(TaskTracker::new()),
        })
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

#[derive(Clone)]
struct Handler {
    plugin: Arc<QueryPlugin>,
    log_layer: HostLogLayer,
}

#[async_trait]
impl PluginHandler for Handler {
    async fn on_ready(&self, host: HostClient, _ack: HelloAck) {
        self.log_layer.attach(host);
        for warning in &self.plugin.startup_warnings {
            tracing::warn!("{warning}");
        }
        tracing::info!(
            sr_api_url = %self.plugin.config.sr_api_url,
            hm_api_url = %self.plugin.config.hm_api_url,
            "query-ext 已就绪"
        );
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if self.plugin.is_stopped() {
            return;
        }

        if UPGRADE.handle(&host, &msg).await {
            return;
        }
        if let Some(action) = sr_info::parse_message(&msg) {
            let guard = self.plugin.tasks.enter();
            let plugin = self.plugin.clone();
            let host = host.clone();
            let room_id = msg.room_id;
            let msg_id = msg.msg_id.clone();
            tokio::spawn(async move {
                let _guard = guard;
                if let Some(reply) =
                    sr_info::execute_action(&plugin.http, &plugin.config.sr_api_url, action).await
                {
                    if reply.warn {
                        tracing::warn!("{}", reply.text);
                    }
                    QueryPlugin::send_reply(&host, room_id, &msg_id, reply.text).await;
                }
            });
        }

        if let Some(action) = hm_market::parse_message(&msg) {
            let guard = self.plugin.tasks.enter();
            let plugin = self.plugin.clone();
            let room_id = msg.room_id;
            let msg_id = msg.msg_id;
            let sender_name = msg.sender_name;
            tokio::spawn(async move {
                let _guard = guard;
                let replies = hm_market::execute_action(
                    &plugin.http,
                    &plugin.config.hm_api_url,
                    &sender_name,
                    action,
                )
                .await;
                for text in replies {
                    QueryPlugin::send_reply(&host, room_id, &msg_id, text).await;
                }
            });
        }
    }

    async fn on_shutdown(&self, _host: HostClient, shutdown: Shutdown) {
        tracing::info!(
            ?shutdown.reason,
            grace_ms = shutdown.grace_ms,
            "query-ext：收到停机通知，等待在途查询完成"
        );
        self.plugin.stopped.store(true, Ordering::Release);
        let budget = Duration::from_millis(shutdown.grace_ms.max(100));
        let _ = tokio::time::timeout(budget, self.plugin.tasks.wait_idle()).await;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();
    let cli = Cli::parse();

    let (config, startup_warnings) = QueryConfig::load(
        cli.config_dir.as_deref(),
        cli.sr_config.as_deref(),
        cli.hm_config.as_deref(),
    )?;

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
    ica_ext_sdk::run(manifest, Handler { plugin, log_layer }).await?;
    Ok(())
}
