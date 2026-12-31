use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    commands::{self, ParsedCommand},
    config::Settings,
    quota::{
        POLL_SECONDS, QuotaSnapshot, UsageCache, fetch_usage, format_usage, now_unix_secs,
        openai_usage_section, query_subscription, quota_changes, quota_snapshot, read_login,
        subscription_account_title,
    },
};
use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, HostClient, HostSnapshot, NewMessage, PluginHandler, PluginManifest, SdkError,
    SendMessage, Shutdown, Subscribe,
};
use tokio::sync::{Mutex, RwLock};
use tracing::instrument::WithSubscriber;

const UPGRADE: ext_common::Upgrade = ext_common::upgrade!(commands::COMMAND, "codex");

#[derive(Parser, Debug)]
#[command(name = "codex", about = "Shenbot 原生插件：Codex 订阅额度")]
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

struct CodexPlugin {
    settings: Arc<Settings>,
    stopped: AtomicBool,
    connection: RwLock<ConnectionState>,
    query_state: Mutex<QueryState>,
    usage_cache: Mutex<UsageCache>,
}

impl CodexPlugin {
    fn new(settings: Arc<Settings>) -> Arc<Self> {
        Arc::new(Self {
            settings,
            stopped: AtomicBool::new(false),
            connection: RwLock::new(ConnectionState::default()),
            query_state: Mutex::new(QueryState::default()),
            usage_cache: Mutex::new(UsageCache::default()),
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

    async fn handle_check(&self, host: HostClient, msg: NewMessage) {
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

        self.reply(&host, &msg, "正在查询 DSH 当前 Codex 订阅…".into())
            .await;

        if self.is_stopped() {
            return;
        }
        let text = match query_subscription(&self.settings).await {
            Ok(mut result) => {
                let usage = openai_usage_section(&self.settings, &self.usage_cache).await;
                if !usage.is_empty() {
                    result.push_str("\n\n");
                    result.push_str(&usage);
                }
                result
            }
            Err(err) => {
                if err.retry_after > 0.0 {
                    let mut qs = self.query_state.lock().await;
                    let target = Instant::now() + Duration::from_secs_f64(err.retry_after);
                    qs.next_query_at =
                        Some(qs.next_query_at.map_or(target, |prev| prev.max(target)));
                }
                format!("Codex 查询失败：{}", err.message)
            }
        };
        {
            let mut qs = self.query_state.lock().await;
            qs.busy = false;
        }
        self.reply(&host, &msg, text).await;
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

        let result: Result<(), crate::quota::QueryError> = async {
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
}

struct Handler {
    plugin: Arc<CodexPlugin>,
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
            format!(
                "允许 {} 群，告警 {} 群",
                plugin.settings.allowed_groups.len(),
                plugin.settings.alert_groups.len(),
            )
        })))
    }

    async fn on_ready(&self, host: HostClient, snapshot: HostSnapshot) {
        self.log_layer.attach(host.clone());
        *self.plugin.connection.write().await = snapshot.connection;
        let plugin = self.plugin.clone();
        if plugin.settings.alert_groups.is_empty() || plugin.is_stopped() {
            return;
        }
        let worker_host = host.clone();
        if host
            .spawn(
                async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    while !plugin.is_stopped() {
                        plugin.poll_once(&worker_host).await;
                        tokio::time::sleep(Duration::from_secs(POLL_SECONDS)).await;
                    }
                }
                .with_current_subscriber(),
            )
            .is_err()
        {
            tracing::warn!("codex：启动额度轮询任务失败");
        }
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
            ParsedCommand::Check => self.plugin.handle_check(host, msg).await,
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
    let settings = Settings::load_from_path(&cli.config).map_err(|err| anyhow::anyhow!("{err}"))?;
    let manifest = PluginManifest {
        id: "codex".into(),
        name: "Codex 订阅额度".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: commands::COMMANDS.commands(),
            connection_events: true,
            ..Subscribe::default()
        },
    };
    let plugin = CodexPlugin::new(Arc::new(settings));
    Ok((manifest, Handler { plugin, log_layer }))
}
