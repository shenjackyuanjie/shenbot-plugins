//! Codex ICA 外部进程插件入口。stdout 专用于 NDJSON，日志通过宿主 Log API 发送。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use clap::Parser;
use codex_ext::{
    commands::{self, ParsedCommand},
    config::Settings,
    quota::{
        POLL_SECONDS, QuotaSnapshot, UsageCache, fetch_usage, format_usage, now_unix_secs,
        openai_usage_section, query_subscription, quota_changes, quota_snapshot, read_login,
        subscription_account_title,
    },
};
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, HelloAck, HostClient, NewMessage, PluginHandler, PluginManifest, SdkError,
    SendMessage, Shutdown, Subscribe,
};
use tokio::sync::{Mutex, Notify, RwLock};

const UPGRADE: ica_ext_sdk::utils::CargoUpgrade = ica_ext_sdk::utils::CargoUpgrade {
    command: commands::COMMAND,
    package: env!("CARGO_PKG_NAME"),
    workspace: ".",
};

#[derive(Parser, Debug)]
#[command(name = "codex-ext", about = "ICA 外部插件：Codex 订阅额度")]
struct Cli {
    /// 配置文件路径（支持原 config/codex.toml 的 [main] 结构）
    #[arg(long)]
    config: PathBuf,
}

#[derive(Default)]
struct QueryState {
    busy: bool,
    next_query_at: Option<Instant>,
    poll_error: Option<String>,
    baselines: HashMap<i64, QuotaSnapshot>,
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

struct CodexPlugin {
    settings: Arc<Settings>,
    stopped: AtomicBool,
    shutdown_notify: Notify,
    connection: RwLock<ConnectionState>,
    query_state: Mutex<QueryState>,
    usage_cache: Mutex<UsageCache>,
    tasks: Arc<TaskTracker>,
}

impl CodexPlugin {
    fn new(settings: Arc<Settings>) -> Arc<Self> {
        Arc::new(Self {
            settings,
            stopped: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            connection: RwLock::new(ConnectionState::default()),
            query_state: Mutex::new(QueryState::default()),
            usage_cache: Mutex::new(UsageCache::default()),
            tasks: Arc::new(TaskTracker::new()),
        })
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    async fn reply(&self, host: &HostClient, msg: &NewMessage, text: String) {
        if self.is_stopped() {
            return;
        }
        if let Err(err) = host
            .send_message(SendMessage {
                room_id: msg.room_id,
                reply_to: Some(msg.msg_id.clone()),
                text: Some(text),
                images: Vec::new(),
            })
            .await
        {
            tracing::warn!(%err, "codex：发送消息失败");
        }
    }

    async fn handle_check(self: Arc<Self>, host: HostClient, msg: NewMessage) {
        let notice = {
            let mut qs = self.query_state.lock().await;
            if self.is_stopped() {
                return;
            }
            let now = Instant::now();
            if qs.busy {
                Some("Codex 订阅正在查询，请稍候。".to_owned())
            } else if let Some(next_at) = qs.next_query_at.filter(|t| *t > now) {
                let secs = (next_at - now).as_secs_f64().ceil() as u64;
                Some(format!("请在 {secs} 秒后再查 Codex 订阅。"))
            } else {
                qs.busy = true;
                qs.next_query_at = Some(now + Duration::from_secs(self.settings.cooldown_seconds));
                None
            }
        };
        if let Some(text) = notice {
            self.reply(&host, &msg, text).await;
            return;
        }

        let _task = self.tasks.enter();
        self.reply(&host, &msg, "正在查询 DSH 当前 Codex 订阅…".into())
            .await;

        let settings = self.settings.clone();
        let this = self.clone();
        tokio::spawn(async move {
            let _task = _task;
            let text = match query_subscription(&settings).await {
                Ok(mut result) => {
                    let usage = openai_usage_section(&settings, &this.usage_cache).await;
                    if !usage.is_empty() {
                        result.push_str("\n\n");
                        result.push_str(&usage);
                    }
                    result
                }
                Err(err) => {
                    if err.retry_after > 0.0 {
                        let mut qs = this.query_state.lock().await;
                        let target = Instant::now() + Duration::from_secs_f64(err.retry_after);
                        qs.next_query_at =
                            Some(qs.next_query_at.map_or(target, |prev| prev.max(target)));
                    }
                    format!("Codex 查询失败：{}", err.message)
                }
            };
            {
                let mut qs = this.query_state.lock().await;
                qs.busy = false;
            }
            this.reply(&host, &msg, text).await;
        });
    }

    async fn poll_once(self: &Arc<Self>, host: &HostClient) {
        if self.settings.alert_groups.is_empty() || self.is_stopped() {
            return;
        }
        let ready = self.connection.read().await.ready;
        if !ready {
            return;
        }
        {
            let mut qs = self.query_state.lock().await;
            let now = Instant::now();
            if self.is_stopped() || qs.busy || qs.next_query_at.is_some_and(|t| t > now) {
                return;
            }
            qs.busy = true;
            qs.next_query_at = Some(now + Duration::from_secs(self.settings.cooldown_seconds));
        }

        let result: Result<(), codex_ext::quota::QueryError> = async {
            let login = read_login(&self.settings)?;
            let usage = fetch_usage(&login, self.settings.timeout_seconds).await?;
            let summary = format_usage(
                &usage,
                now_unix_secs(),
                subscription_account_title(&self.settings),
            )?;
            let owner_key = if login.owner_id.is_empty() {
                &login.account_id
            } else {
                &login.owner_id
            };
            let current = quota_snapshot(owner_key, &usage);
            {
                self.query_state.lock().await.poll_error = None;
            }

            for &group in &self.settings.alert_groups {
                if self.is_stopped() {
                    return Ok(());
                }
                let previous = self.query_state.lock().await.baselines.get(&group).cloned();
                let (changes, baseline) = quota_changes(previous.as_ref(), &current);
                let mut accepted = true;
                if !changes.is_empty() {
                    let text = format!("Codex 额度变动提醒\n{}\n\n{summary}", changes.join("\n"));
                    match host
                        .send_message(SendMessage {
                            room_id: -group,
                            reply_to: None,
                            text: Some(text),
                            images: Vec::new(),
                        })
                        .await
                    {
                        Ok(()) => {}
                        Err(SdkError::Rejected(reason)) => {
                            accepted = false;
                            tracing::warn!(group, %reason, "codex：额度提醒未受理");
                        }
                        Err(_) => {
                            // 宿主约定不确定错误可能已外发；推进基准，避免下一轮盲目重复发送。
                            tracing::warn!(
                                group,
                                "codex：额度提醒发送结果不确定，不自动重发本次档位"
                            );
                        }
                    }
                }
                if accepted && !self.is_stopped() {
                    self.query_state
                        .lock()
                        .await
                        .baselines
                        .insert(group, baseline);
                }
            }
            Ok(())
        }
        .await;

        let mut qs = self.query_state.lock().await;
        if let Err(err) = result {
            if err.retry_after > 0.0 {
                let target = Instant::now() + Duration::from_secs_f64(err.retry_after);
                qs.next_query_at = Some(qs.next_query_at.map_or(target, |prev| prev.max(target)));
            }
            if !self.is_stopped() && qs.poll_error.as_deref() != Some("QueryError") {
                tracing::warn!("codex：自动轮询暂时失败，后续轮询继续重试");
            }
            qs.poll_error = Some("QueryError".into());
        }
        qs.busy = false;
    }

    fn start_polling(self: &Arc<Self>, host: HostClient) {
        if self.settings.alert_groups.is_empty() {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let mut delay = Duration::from_secs(1);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {},
                    _ = this.shutdown_notify.notified() => break,
                }
                if this.is_stopped() {
                    break;
                }
                this.poll_once(&host).await;
                delay = Duration::from_secs(POLL_SECONDS);
            }
        });
    }
}

#[derive(Clone)]
struct Handler {
    plugin: Arc<CodexPlugin>,
    log_layer: HostLogLayer,
}

#[async_trait]
impl PluginHandler for Handler {
    async fn on_ready(&self, host: HostClient, ack: HelloAck) {
        self.log_layer.attach(host.clone());
        *self.plugin.connection.write().await = ack.connection;
        self.plugin.start_polling(host);
    }

    async fn on_connection_state(&self, _host: HostClient, state: ConnectionState) {
        *self.plugin.connection.write().await = state;
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if msg.is_from_self || msg.room_id >= 0 || self.plugin.is_stopped() {
            return;
        }
        if !self
            .plugin
            .settings
            .allowed_groups
            .contains(&(-msg.room_id))
        {
            return;
        }
        if UPGRADE.handle(&host, &msg).await {
            return;
        }
        let Some(parsed) = commands::parse_command(&msg.content) else {
            return;
        };
        match parsed {
            ParsedCommand::Help => self.plugin.reply(&host, &msg, commands::help_text()).await,
            ParsedCommand::Check => self.plugin.clone().handle_check(host, msg).await,
            ParsedCommand::ImageMoved => self.plugin.reply(&host, &msg, "绘图已迁移到独立插件。请用 /image gpt <描述> 新建任务，或用 /image confirm、/image status 等操作原任务。".into()).await,
        }
    }

    async fn on_shutdown(&self, _host: HostClient, shutdown: Shutdown) {
        tracing::info!(
            ?shutdown.reason,
            grace_ms = shutdown.grace_ms,
            "codex：收到停机通知，等待在途任务完成"
        );
        self.plugin.stopped.store(true, Ordering::Release);
        self.plugin.shutdown_notify.notify_waiters();
        self.plugin.tasks.wait_idle().await;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();

    let cli = Cli::parse();
    let settings = Settings::load_from_path(&cli.config).map_err(|err| anyhow::anyhow!("{err}"))?;
    let manifest = PluginManifest {
        id: "codex".into(),
        name: "Codex 订阅额度".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: vec![commands::COMMAND.into()],
            connection_events: true,
            ..Subscribe::default()
        },
    };
    let plugin = CodexPlugin::new(Arc::new(settings));
    ica_ext_sdk::run(manifest, Handler { plugin, log_layer }).await?;
    Ok(())
}
