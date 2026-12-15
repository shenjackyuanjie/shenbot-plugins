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
    commands::{self, ImageCommand, ParsedCommand},
    config::Settings,
    image_service::{GenerationSlots, ImageService, SlotAcquire, send_reply_text},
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

#[derive(Parser, Debug)]
#[command(name = "codex-ext", about = "ICA 外部插件：Codex 订阅与生图")]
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
    startup_warnings: Vec<String>,
    stopped: AtomicBool,
    shutdown_notify: Notify,
    connection: RwLock<ConnectionState>,
    runtime_ids: RwLock<(Option<i64>, Vec<i64>)>,
    query_state: Mutex<QueryState>,
    usage_cache: Mutex<UsageCache>,
    image_slots: Arc<GenerationSlots>,
    tasks: Arc<TaskTracker>,
}

impl CodexPlugin {
    fn new(settings: Arc<Settings>, startup_warnings: Vec<String>) -> Arc<Self> {
        let image_slots =
            GenerationSlots::new(settings.image_concurrency, settings.image_queue_limit);
        Arc::new(Self {
            settings,
            startup_warnings,
            stopped: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
            connection: RwLock::new(ConnectionState::default()),
            runtime_ids: RwLock::new((None, Vec::new())),
            query_state: Mutex::new(QueryState::default()),
            usage_cache: Mutex::new(UsageCache::default()),
            image_slots,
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
        if let Err(err) = send_reply_text(host, msg, text).await {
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

    async fn handle_image(self: Arc<Self>, host: HostClient, msg: NewMessage, cmd: ImageCommand) {
        if self.is_stopped() {
            return;
        }
        let _task = self.tasks.enter();
        let this = self.clone();
        tokio::spawn(async move {
            let _task = _task;
            let (account, admins) = {
                let guard = this.runtime_ids.read().await;
                guard.clone()
            };
            let service = ImageService::new(this.settings.clone(), account, admins);
            let outcome: Result<Option<String>, codex_ext::image_service::ImageError> = match cmd {
                ImageCommand::HelpShort => Ok(Some(commands::IMAGE_HELP.into())),
                ImageCommand::HelpDetailed => Ok(Some(commands::IMAGE_DETAILED_HELP.into())),
                ImageCommand::Create {
                    direct,
                    prompt,
                    options,
                } => service
                    .create(&host, &msg, &prompt, direct, &options)
                    .await
                    .map(Some),
                ImageCommand::Attach { prefix } => service
                    .attach(&host, &msg, prefix.as_deref())
                    .await
                    .map(Some),
                ImageCommand::Set { prefix, options } => service
                    .set_params(&msg, prefix.as_deref(), &options)
                    .await
                    .map(Some),
                ImageCommand::Cancel { prefix } => {
                    service.cancel(&msg, prefix.as_deref()).await.map(Some)
                }
                ImageCommand::Status { prefix } => {
                    service.status(&msg, prefix.as_deref()).await.map(Some)
                }
                ImageCommand::Confirm { prefix } => {
                    this.run_generation(&host, &msg, &service, prefix.as_deref(), false)
                        .await
                }
                ImageCommand::Retry { prefix } => {
                    this.run_generation(&host, &msg, &service, Some(&prefix), true)
                        .await
                }
            };

            let reply = match outcome {
                Ok(text) => text,
                Err(err) => Some(err.0),
            };
            if let Some(text) = reply.filter(|t| !t.is_empty()) {
                // 在途已扣费或正常完成的响应，在 overlap 退场阶段也应尽力送达，这里不因 stopped 丢弃非排队取消消息
                if let Err(err) = send_reply_text(&host, &msg, text).await {
                    tracing::warn!(%err, "codex：发送生图回复失败");
                }
            }
        });
    }

    async fn run_generation(
        &self,
        host: &HostClient,
        msg: &NewMessage,
        service: &ImageService,
        prefix: Option<&str>,
        retry: bool,
    ) -> Result<Option<String>, codex_ext::image_service::ImageError> {
        let (running, waiting) = self.image_slots.snapshot().await;
        if running >= self.settings.image_concurrency {
            let _ = send_reply_text(
                host,
                msg,
                format!("已有 {running} 个生图任务在跑，本次排队等待（前面 {waiting} 个）。"),
            )
            .await;
        }
        let _slot = match self.image_slots.acquire().await {
            SlotAcquire::Acquired(guard) => guard,
            SlotAcquire::Closed => return Ok(None),
            SlotAcquire::QueueFull => {
                return Ok(Some(format!(
                    "当前排队已满（最多 {} 个），请稍后再试；草稿在有效期内仍可确认。",
                    self.settings.image_queue_limit
                )));
            }
        };
        service.confirm(host, msg, prefix, retry).await?;
        Ok(None)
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
        for warning in &self.plugin.startup_warnings {
            tracing::warn!("{warning}");
        }
        *self.plugin.connection.write().await = ack.connection;
        *self.plugin.runtime_ids.write().await = (ack.self_id, ack.admin_list);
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
        let Some(parsed) = commands::parse_command(&msg.content) else {
            return;
        };
        match parsed {
            ParsedCommand::Help => self.plugin.reply(&host, &msg, commands::help_text()).await,
            ParsedCommand::ReplyError(err) => self.plugin.reply(&host, &msg, err).await,
            ParsedCommand::Check => self.plugin.clone().handle_check(host, msg).await,
            ParsedCommand::Image(cmd) => self.plugin.clone().handle_image(host, msg, cmd).await,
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
        self.plugin.image_slots.close().await;
        self.plugin.tasks.wait_idle().await;
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();

    let cli = Cli::parse();
    let (settings, warnings) =
        Settings::load_from_path(&cli.config).map_err(|err| anyhow::anyhow!("{err}"))?;
    let manifest = PluginManifest {
        id: "codex".into(),
        name: "Codex 订阅与生图".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: vec![commands::COMMAND.into()],
            connection_events: true,
            ..Subscribe::default()
        },
    };
    let plugin = CodexPlugin::new(Arc::new(settings), warnings);
    ica_ext_sdk::run(manifest, Handler { plugin, log_layer }).await?;
    Ok(())
}
