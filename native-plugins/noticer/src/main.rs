//! Noticer ICA 外部进程插件入口。stdout 专用于 NDJSON，日志通过宿主 Log API 发送。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, HelloAck, HostClient, NewMessage, PluginHandler, PluginManifest, Room,
    Shutdown, Subscribe,
};
use noticer_ext::{
    VERSION, commands,
    config::Config,
    http::{AppState, build_router},
    idempotency::IdempotencyStore,
    queue::{RuntimeState, SendQueue},
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, oneshot},
    task::JoinHandle,
};

#[derive(Parser, Debug)]
#[command(name = "noticer-ext", about = "ICA 外部插件：本地 Webhook 提醒服务")]
struct Cli {
    /// 配置文件路径（兼容 config/noticer.toml）
    #[arg(long)]
    config: Option<PathBuf>,
}

struct RunningServer {
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_handle: JoinHandle<()>,
    worker_handle: JoinHandle<()>,
}

struct NoticerPlugin {
    config: Arc<Config>,
    startup_warnings: Vec<String>,
    runtime: Arc<RuntimeState>,
    queue: Arc<SendQueue>,
    idempotency: Arc<IdempotencyStore>,
    stopped: AtomicBool,
    running: Mutex<Option<RunningServer>>,
}

impl NoticerPlugin {
    fn new(config: Config, startup_warnings: Vec<String>) -> Arc<Self> {
        let queue = SendQueue::new(config.queue_capacity, config.send_timeout());
        Arc::new(Self {
            config: Arc::new(config),
            startup_warnings,
            runtime: Arc::new(RuntimeState::new()),
            queue,
            idempotency: Arc::new(IdempotencyStore::default()),
            stopped: AtomicBool::new(false),
            running: Mutex::new(None),
        })
    }

    async fn start_services(&self) {
        let mut slot = self.running.lock().await;
        if slot.is_some() || self.stopped.load(Ordering::Acquire) {
            return;
        }

        let bind_addr = format!("{}:{}", self.config.host, self.config.port);
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(listener) => listener,
            Err(err) => {
                tracing::error!(addr = %bind_addr, %err, "noticer：HTTP 服务监听失败");
                return;
            }
        };

        let worker_handle = self
            .queue
            .start_worker(self.runtime.clone(), self.config.clone());

        let router = build_router(AppState {
            config: self.config.clone(),
            runtime: self.runtime.clone(),
            queue: self.queue.clone(),
            idempotency: self.idempotency.clone(),
        });

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_handle = tokio::spawn(async move {
            let result = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
            if let Err(err) = result {
                tracing::warn!(%err, "noticer：HTTP 服务异常退出");
            }
        });

        *slot = Some(RunningServer {
            shutdown_tx: Some(shutdown_tx),
            server_handle,
            worker_handle,
        });

        let rooms_summary = if self.config.rooms.is_empty() {
            "  (no rooms configured)".to_owned()
        } else {
            self.config
                .rooms
                .iter()
                .map(|(name, entry)| format!("  {name}: {} ({})", entry.id, entry.desc))
                .collect::<Vec<_>>()
                .join("\n")
        };
        tracing::info!(
            "HTTP server started on {}\nqueue_capacity={} send_timeout={}s retry={}x/{}s auth={} direct={} rooms={}\n{}",
            bind_addr,
            self.config.queue_capacity,
            self.config.send_timeout_seconds,
            self.config.retry_attempts,
            self.config.retry_delay_seconds,
            if self.config.auth_token.is_empty() {
                "disabled"
            } else {
                "enabled"
            },
            if self.config.direct_token.is_empty() {
                "disabled"
            } else {
                "enabled"
            },
            self.config.rooms.len(),
            rooms_summary,
        );
    }

    async fn stop_services(&self, grace_ms: u64) {
        self.stopped.store(true, Ordering::Release);
        let running = self.running.lock().await.take();
        self.queue.stop_accepting();

        let Some(mut running) = running else {
            self.idempotency.clear();
            return;
        };

        if let Some(tx) = running.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // 留出少量余量确保在宿主 grace_ms 超时前完成收尾并释放监听端口。
        let budget = Duration::from_millis(grace_ms.saturating_sub(200).max(100));
        let deadline = Instant::now() + budget;

        let remaining = deadline.saturating_duration_since(Instant::now());
        if tokio::time::timeout(remaining, &mut running.worker_handle)
            .await
            .is_err()
        {
            tracing::warn!("noticer：发送工作协程未在退场宽限期内结束，强制中止");
            running.worker_handle.abort();
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if tokio::time::timeout(remaining, &mut running.server_handle)
            .await
            .is_err()
        {
            tracing::warn!("noticer：HTTP 服务未在退场宽限期内结束，强制中止以释放端口");
            running.server_handle.abort();
            let _ = running.server_handle.await;
        }

        self.idempotency.clear();
        tracing::info!("noticer HTTP server stopped");
    }
}

#[derive(Clone)]
struct Handler {
    plugin: Arc<NoticerPlugin>,
    log_layer: HostLogLayer,
}

#[async_trait]
impl PluginHandler for Handler {
    async fn on_ready(&self, host: HostClient, ack: HelloAck) {
        self.log_layer.attach(host.clone());
        for warning in &self.plugin.startup_warnings {
            tracing::warn!("{warning}");
        }
        self.plugin
            .runtime
            .set_ready(Arc::new(host), ack.connection, ack.rooms);
        self.plugin.start_services().await;
    }

    async fn on_connection_state(&self, _host: HostClient, state: ConnectionState) {
        self.plugin.runtime.set_connection(state);
    }

    async fn on_rooms_updated(&self, _host: HostClient, rooms: Vec<Room>) {
        self.plugin.runtime.set_rooms(rooms);
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if self.plugin.stopped.load(Ordering::Acquire) {
            return;
        }
        commands::handle_message(&self.plugin.config, &self.plugin.runtime, &host, &msg).await;
    }

    async fn on_shutdown(&self, _host: HostClient, shutdown: Shutdown) {
        tracing::info!(
            ?shutdown.reason,
            grace_ms = shutdown.grace_ms,
            "noticer：收到停机通知，开始优雅排空并释放监听端口"
        );
        self.plugin.stop_services(shutdown.grace_ms).await;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();
    let cli = Cli::parse();

    let (config, warnings) = match cli.config {
        Some(path) => Config::load_from_path(&path)?,
        None => (
            Config::default(),
            vec!["未指定 --config，使用默认配置启动 noticer-ext".to_owned()],
        ),
    };

    let manifest = PluginManifest {
        id: "noticer".into(),
        name: "Noticer 本地提醒服务".into(),
        version: VERSION.into(),
        subscribe: Subscribe {
            commands: vec![commands::COMMAND.into()],
            connection_events: true,
            rooms_events: true,
            ..Subscribe::default()
        },
    };
    let plugin = NoticerPlugin::new(config, warnings);
    ica_ext_sdk::run(manifest, Handler { plugin, log_layer }).await?;
    Ok(())
}
