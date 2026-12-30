use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    API_VERSION, VERSION,
    ask::{AskInbound, AskStore},
    commands,
    config::Config,
    http::{AppState, build_router},
    queue::{RuntimeState, SendQueue},
};
use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, DeleteMessage, HelloAck, HostClient, NewMessage, PluginHandler,
    PluginManifest, Room, Shutdown, Subscribe,
};
use tokio::{
    net::TcpListener,
    sync::{Mutex, oneshot},
    task::JoinHandle,
};
use tracing::instrument::WithSubscriber;

const UPGRADE: ext_common::Upgrade = ext_common::upgrade!(commands::COMMAND);

#[derive(Parser, Debug)]
#[command(
    name = "noticer-ext",
    about = "ICA 外部插件：本地 Webhook 提醒与提问服务"
)]
struct Cli {
    /// 配置文件路径（兼容 config/noticer.toml）
    #[arg(long)]
    config: Option<PathBuf>,
}

struct RunningServer {
    _lifetime: tokio::sync::watch::Sender<()>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_handle: JoinHandle<()>,
    worker_handle: JoinHandle<()>,
}

// 即使停机回调被取消或握手断开，也不能把监听器和工作协程留给共享 Runtime。
impl Drop for RunningServer {
    fn drop(&mut self) {
        self.worker_handle.abort();
        self.server_handle.abort();
    }
}

struct NoticerPlugin {
    config: Arc<Config>,
    startup_warnings: Vec<String>,
    /// 配置校验失败的脱敏原因；非空时不启动 HTTP 服务，命令回复仍可用。
    startup_error: Option<String>,
    bind_failed: AtomicBool,
    runtime: Arc<RuntimeState>,
    queue: Arc<SendQueue>,
    asks: Arc<AskStore>,
    stopped: AtomicBool,
    running: Mutex<Option<RunningServer>>,
}

impl Drop for NoticerPlugin {
    fn drop(&mut self) {
        self.queue.stop_accepting();
        self.asks.cancel_all_pending();
    }
}

impl NoticerPlugin {
    fn new(config: Config, startup_warnings: Vec<String>) -> Arc<Self> {
        let startup_error = config
            .validate()
            .err()
            .map(|_| "Noticer 配置校验失败".to_owned());
        let queue = SendQueue::new(
            config.settings.queue_capacity,
            Duration::try_from_secs_f64(config.settings.send_timeout_seconds).unwrap_or_default(),
            config.settings.max_queued_image_bytes,
        );
        Arc::new(Self {
            config: Arc::new(config),
            startup_warnings,
            startup_error,
            bind_failed: AtomicBool::new(false),
            runtime: Arc::new(RuntimeState::new()),
            queue,
            asks: Arc::new(AskStore::default()),
            stopped: AtomicBool::new(false),
            running: Mutex::new(None),
        })
    }

    async fn start_services(&self, host: &HostClient) {
        let shared = host.is_scoped();
        let mut slot = self.running.lock().await;
        if slot.is_some() || self.stopped.load(Ordering::Acquire) {
            return;
        }
        if let Some(error) = &self.startup_error {
            tracing::error!(error = %error, "noticer：配置校验失败，HTTP 服务未启动");
            return;
        }
        if !self.config.enabled {
            tracing::info!("noticer：配置 enabled = false，HTTP 服务未启动");
            return;
        }
        let settings = &self.config.settings;
        let bind_addr = format!("{}:{}", settings.host, settings.port);
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(listener) => listener,
            Err(err) => {
                self.bind_failed.store(true, Ordering::Release);
                tracing::error!(kind = ?err.kind(), "noticer：HTTP 服务监听失败");
                return;
            }
        };

        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        {
            let runtime = self.runtime.clone();
            let asks = self.asks.clone();
            if host
                .spawn(
                    async move {
                        loop {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            asks.expire_due();
                            asks.cancel_unready(runtime.is_client_ready());
                        }
                    }
                    .with_current_subscriber(),
                )
                .is_err()
            {
                return;
            }
        }
        let worker_handle =
            self.queue
                .start_worker(self.runtime.clone(), self.config.clone(), self.asks.clone());

        let router = build_router(AppState::new(
            self.config.clone(),
            self.runtime.clone(),
            self.queue.clone(),
            self.asks.clone(),
        ));

        // Axum 独立派生连接任务，请求本身也要恢复实例的日志订阅器。
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        // 监听器停止后，仍在等请求体的连接不能无限期持有旧实例。
        let (lifetime, closed) = tokio::sync::watch::channel(());
        let router = router.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let mut closed = closed.clone();
                let dispatch = dispatch.clone();
                async move {
                    tokio::select! {
                        biased;
                        _ = closed.changed() => Err(axum::http::StatusCode::SERVICE_UNAVAILABLE),
                        response = next.run(request).with_subscriber(dispatch) => Ok(response),
                    }
                }
            },
        ));

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_handle = tokio::spawn(
            async move {
                let result = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        let _ = shutdown_rx.await;
                    })
                    .await;
                if let Err(err) = result {
                    tracing::warn!(%err, "noticer：HTTP 服务异常退出");
                }
            }
            .with_current_subscriber(),
        );

        *slot = Some(RunningServer {
            _lifetime: lifetime,
            shutdown_tx: Some(shutdown_tx),
            server_handle,
            worker_handle,
        });

        if shared {
            tracing::info!(rooms = self.config.rooms.len(), "noticer：HTTP 服务已启动");
        } else {
            let rooms_summary = if self.config.rooms.is_empty() {
                "  (no rooms configured)".to_owned()
            } else {
                self.config
                    .rooms
                    .iter()
                    .map(|(name, room)| {
                        format!("  {name}: {} ({})", room.room_id, room.description)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            tracing::info!(
                "HTTP server started on {}\nnoticer/{API_VERSION} queue_capacity={} send_timeout={}s retry={}x/{}s auth={} rooms={}\n{}",
                bind_addr,
                settings.queue_capacity,
                settings.send_timeout_seconds,
                settings.retry_attempts,
                settings.retry_delay_seconds,
                if self.config.auth_required {
                    "enabled"
                } else {
                    "disabled(legacy)"
                },
                self.config.rooms.len(),
                rooms_summary,
            );
        }
        if self.config.legacy_format {
            tracing::info!(
                "noticer：正在使用旧版 [main]/[rooms] 配置格式，建议迁移到 [noticer] token 与 [noticer.rooms]"
            );
        }
    }

    async fn stop_services(&self, grace_ms: u64) {
        self.stopped.store(true, Ordering::Release);
        let running = self.running.lock().await.take();
        self.queue.stop_accepting();
        self.asks.cancel_all_pending();

        let Some(mut running) = running else {
            return;
        };

        if let Some(tx) = running.shutdown_tx.take() {
            let _ = tx.send(());
        }

        // 留出少量余量确保在宿主 grace_ms 超时前完成收尾并释放监听端口。
        let budget = Duration::from_millis(grace_ms.saturating_sub(100));
        let deadline = Instant::now() + budget;

        let remaining = deadline.saturating_duration_since(Instant::now());
        if tokio::time::timeout(remaining, &mut running.worker_handle)
            .await
            .is_err()
        {
            tracing::warn!("noticer：发送工作协程未在退场宽限期内结束，强制中止");
            running.worker_handle.abort();
            let _ = (&mut running.worker_handle).await;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if tokio::time::timeout(remaining, &mut running.server_handle)
            .await
            .is_err()
        {
            tracing::warn!("noticer：HTTP 服务未在退场宽限期内结束，强制中止以释放端口");
            running.server_handle.abort();
            let _ = (&mut running.server_handle).await;
        }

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
    fn register_services(&self, services: &mut ica_ext_sdk::Services) -> Result<(), &'static str> {
        let plugin = Arc::downgrade(&self.plugin);
        services.provide(ext_common::ServiceStatus(Box::new(move || {
            let Some(plugin) = plugin.upgrade() else {
                return "已退场".into();
            };
            let stats = plugin.queue.stats();
            let state = if !plugin.config.enabled {
                "未启用"
            } else if stats.ready && plugin.runtime.is_client_ready() {
                "就绪"
            } else {
                "未就绪"
            };
            format!("{state}，队列 {}/{}", stats.depth, stats.capacity)
        })))
    }

    fn startup_error(&self) -> Option<String> {
        if let Some(error) = &self.plugin.startup_error {
            return Some(error.clone());
        }
        self.plugin
            .bind_failed
            .load(Ordering::Acquire)
            .then(|| "Noticer HTTP 监听失败".into())
    }

    async fn on_ready(&self, host: HostClient, ack: HelloAck) {
        self.log_layer.attach(host.clone());
        let shared = host.is_scoped();
        if shared && !self.plugin.startup_warnings.is_empty() {
            tracing::warn!(
                count = self.plugin.startup_warnings.len(),
                "Noticer 配置存在警告"
            );
        } else {
            for warning in &self.plugin.startup_warnings {
                tracing::warn!("{warning}");
            }
        }
        self.plugin.runtime.set_ready(
            Arc::new(host.clone()),
            ack.self_id,
            ack.connection,
            ack.rooms,
        );
        self.plugin.start_services(&host).await;
    }

    async fn on_connection_state(&self, _host: HostClient, state: ConnectionState) {
        self.plugin.runtime.set_connection(state);
        self.plugin
            .asks
            .cancel_unready(self.plugin.runtime.is_client_ready());
    }

    async fn on_rooms_updated(&self, _host: HostClient, rooms: Vec<Room>) {
        self.plugin.runtime.set_rooms(rooms);
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if self.plugin.stopped.load(Ordering::Acquire) {
            return;
        }
        if UPGRADE
            .handle_with(&host, &msg, |reply| {
                commands::send_reply(&host, &self.plugin.asks, reply)
            })
            .await
        {
            return;
        }
        self.plugin.asks.receive(&AskInbound::from(&msg));
        commands::handle_message(
            &self.plugin.config,
            &self.plugin.runtime,
            &self.plugin.asks,
            &host,
            &msg,
        )
        .await;
    }

    async fn on_delete_message(&self, _host: HostClient, delete: DeleteMessage) {
        if self.plugin.stopped.load(Ordering::Acquire) {
            return;
        }
        self.plugin.asks.note_recalled(&delete.msg_id);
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

/// 构建独立实例。args 不含程序名，参数错误交给调用方处理。
pub fn build_plugin(
    args: Vec<std::ffi::OsString>,
    log_layer: ext_common::HostLogLayer,
) -> anyhow::Result<(ica_ext_sdk::PluginManifest, impl ica_ext_sdk::PluginHandler)> {
    let cli = Cli::try_parse_from(
        std::iter::once(std::ffi::OsString::from(env!("CARGO_PKG_NAME"))).chain(args),
    )?;

    let (config, warnings) = match cli.config {
        Some(path) => Config::load_from_path(&path)
            .map_err(|_| anyhow::anyhow!("Noticer 配置读取或解析失败"))?,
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
            // 提问需要看到所有入站消息；系统消息不订阅（等价于忽略），撤回走 delete 事件。
            all_messages: true,
            delete_messages: true,
            connection_events: true,
            rooms_events: true,
            ..Subscribe::default()
        },
    };
    let plugin = NoticerPlugin::new(config, warnings);
    Ok((manifest, Handler { plugin, log_layer }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn occupied_port_rejects_candidate_and_drop_releases_replacement_listener() {
        let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = busy.local_addr().unwrap();
        let candidate = || {
            let mut config = Config::default();
            config.settings.port = addr.port();
            let plugin = NoticerPlugin::new(config, vec![]);
            let layer = HostLogLayer::new();
            let handler = ext_common::shared_handler(
                Handler {
                    plugin: plugin.clone(),
                    log_layer: layer.clone(),
                },
                layer,
            );
            (plugin, handler)
        };
        let (failed, handler) = candidate();
        let (root, _) = HostClient::channel(4);
        let host = root.scoped("noticer".into(), None);
        failed.start_services(&host).await;
        assert!(handler.startup_error().is_some());
        drop(busy);
        let (active, handler) = candidate();
        active.start_services(&host).await;
        assert!(handler.startup_error().is_none());
        assert!(active.queue.stats().ready);
        host.revoke();
        drop(active);
        drop(handler);
        tokio::time::timeout(Duration::from_secs(2), async {
            while TcpListener::bind(addr).await.is_err() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("退出时应释放监听端口");
    }
}
