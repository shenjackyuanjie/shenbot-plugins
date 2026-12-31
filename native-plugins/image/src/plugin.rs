use crate::{
    commands::{self, ImageCommand},
    config::{ImageFamily, Settings},
    image_service::{
        DISABLED_MESSAGE, GenerationSlots, ImageError, ImageService, SlotAcquire, send_reply_text,
    },
};
use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, HostClient, HostSnapshot, NewMessage, PluginHandler, PluginManifest, Shutdown,
    Subscribe,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{
    sync::{Mutex, RwLock},
    task::JoinSet,
};
use tracing::instrument::WithSubscriber;

const UPGRADE: ext_common::Upgrade = ext_common::upgrade!(commands::COMMAND, "image");

#[derive(Parser, Debug)]
#[command(name = "image", about = "Shenbot 原生插件：多后端绘图")]
struct Cli {
    #[arg(long)]
    config: PathBuf,
}

struct ImagePlugin {
    settings: Arc<Settings>,
    startup_warnings: Vec<String>,
    stopped: AtomicBool,
    runtime_ids: RwLock<(Option<i64>, Vec<i64>)>,
    image_slots: Arc<GenerationSlots>,
}

impl ImagePlugin {
    fn new(
        settings: Arc<Settings>,
        startup_warnings: Vec<String>,
        config: &std::path::Path,
    ) -> Arc<Self> {
        let image_slots = GenerationSlots::new(
            settings.image_concurrency,
            settings.image_queue_limit,
            config,
        );
        Arc::new(Self {
            settings,
            startup_warnings,
            stopped: AtomicBool::new(false),
            runtime_ids: RwLock::new((None, Vec::new())),
            image_slots,
        })
    }

    async fn handle_image(
        self: &Arc<Self>,
        tasks: &Mutex<JoinSet<()>>,
        host: HostClient,
        msg: NewMessage,
        cmd: ImageCommand,
    ) {
        let mut tasks = tasks.lock().await;
        while tasks.try_join_next().is_some() {}
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let this = self.clone();
        tasks.spawn(
            async move {
                let (account, admins) = this.runtime_ids.read().await.clone();
                let service = ImageService::new(this.settings.clone(), account, admins);
                let outcome: Result<Option<String>, ImageError> = match cmd {
                    ImageCommand::Switch(enabled) => {
                        if !msg.is_admin {
                            Ok(Some("仅宿主管理员可切换全局生图开关。".into()))
                        } else {
                            this.image_slots.set_enabled(enabled).await.map(|()| {
                                Some(if enabled {
                                    "全局生图已开启，所有白名单群均可使用。".into()
                                } else {
                                    "全局生图已关闭，排队已取消，已开始生成的任务仍会回图。".into()
                                })
                            })
                        }
                    }
                    ImageCommand::Create { .. }
                    | ImageCommand::Diff { .. }
                    | ImageCommand::ConfirmAll { .. }
                    | ImageCommand::Attach { .. }
                    | ImageCommand::Confirm { .. }
                    | ImageCommand::Retry { .. }
                        if !this.image_slots.enabled() =>
                    {
                        Ok(Some(DISABLED_MESSAGE.into()))
                    }
                    ImageCommand::HelpShort => {
                        let status = if this.image_slots.enabled() {
                            "已开启"
                        } else {
                            "已关闭"
                        };
                        Ok(Some(format!(
                            "全局生图：{status}\n{}",
                            commands::IMAGE_HELP
                        )))
                    }
                    ImageCommand::HelpDetailed => Ok(Some(commands::IMAGE_DETAILED_HELP.into())),
                    ImageCommand::Create {
                        family,
                        direct,
                        prompt,
                        options,
                    } => service
                        .create(&host, &msg, &[family], &prompt, direct, &options)
                        .await
                        .map(Some),
                    ImageCommand::Diff {
                        moss,
                        direct,
                        prompt,
                        options,
                    } => {
                        let mut families = vec![ImageFamily::Gpt, ImageFamily::Gemini];
                        if moss {
                            families.push(ImageFamily::Moss);
                        }
                        service
                            .create(&host, &msg, &families, &prompt, direct, &options)
                            .await
                            .map(Some)
                    }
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
                    cmd @ (ImageCommand::Confirm { .. }
                    | ImageCommand::Retry { .. }
                    | ImageCommand::ConfirmAll { .. }) => {
                        this.run_generation(&host, &msg, &service, cmd).await
                    }
                };

                let reply = match outcome {
                    Ok(text) => text,
                    Err(err) => Some(err.0),
                };
                if let Some(text) = reply.filter(|t| !t.is_empty()) {
                    // 在途已扣费或正常完成的响应，在 overlap 退场阶段也应尽力送达，这里不因 stopped 丢弃非排队取消消息
                    if let Err(err) = send_reply_text(&host, &msg, text).await {
                        tracing::warn!(%err, "image：发送生图回复失败");
                    }
                }
            }
            .with_current_subscriber(),
        );
    }

    async fn run_generation(
        &self,
        host: &HostClient,
        msg: &NewMessage,
        service: &ImageService,
        command: ImageCommand,
    ) -> Result<Option<String>, ImageError> {
        let (running, waiting, epoch) = self.image_slots.snapshot().await;
        if running >= self.settings.image_concurrency {
            let _ = send_reply_text(
                host,
                msg,
                format!("已有 {running} 个生图任务在跑，本次排队等待（前面 {waiting} 个）。"),
            )
            .await;
        }
        let slot = match self.image_slots.acquire(epoch).await {
            SlotAcquire::Disabled => return Ok(Some(DISABLED_MESSAGE.into())),
            SlotAcquire::Acquired(guard) => guard,
            SlotAcquire::Closed => return Ok(None),
            SlotAcquire::QueueFull => {
                return Ok(Some(format!(
                    "当前排队已满（最多 {} 个），请稍后再试；草稿在有效期内仍可确认。",
                    self.settings.image_queue_limit
                )));
            }
        };
        match command {
            ImageCommand::ConfirmAll { prefix } => {
                service.confirm_all(host, msg, &prefix, &slot).await?
            }
            ImageCommand::Confirm { prefix } => {
                service
                    .confirm(host, msg, prefix.as_deref(), false, &slot)
                    .await?
            }
            ImageCommand::Retry { prefix } => {
                service
                    .confirm(host, msg, Some(&prefix), true, &slot)
                    .await?
            }
            _ => unreachable!("仅确认或重试可领取生成名额"),
        }
        Ok(None)
    }
}

struct Handler {
    // 任务仅持有 ImagePlugin，避免形成任务与 JoinSet 互相持有的环。
    tasks: Mutex<JoinSet<()>>,
    plugin: Arc<ImagePlugin>,
    log_layer: HostLogLayer,
}

// 归档以机器人账号隔离。自动绑定只填补握手时缺失的账号，重连不能改写已确认的归属。
fn bound_account(current: Option<i64>, state: &ConnectionState) -> Option<i64> {
    current
        .filter(|id| *id > 0)
        .or_else(|| state.account.filter(|id| state.ready && *id > 0))
}

#[async_trait]
impl PluginHandler for Handler {
    fn register_services(&self, services: &mut ica_ext_sdk::Services) -> Result<(), &'static str> {
        let slots = Arc::downgrade(&self.plugin.image_slots);
        services.provide(ext_common::ServiceStatus(Box::new(move || {
            slots
                .upgrade()
                .map_or_else(|| "已退场".into(), |s| s.status_summary())
        })))
    }

    async fn on_ready(&self, host: HostClient, snapshot: HostSnapshot) {
        self.log_layer.attach(host.clone());
        for warning in &self.plugin.startup_warnings {
            tracing::warn!("{warning}");
        }

        let mut ids = self.plugin.runtime_ids.write().await;
        ids.0 = bound_account(ids.0.or(snapshot.self_id), &snapshot.connection);
        ids.1 = snapshot.admin_list;
    }

    async fn on_connection_state(&self, _host: HostClient, state: ConnectionState) {
        let mut ids = self.plugin.runtime_ids.write().await;
        ids.0 = bound_account(ids.0, &state);
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if msg.is_from_self || msg.room_id >= 0 || self.plugin.stopped.load(Ordering::Acquire) {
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
        let Some(parsed) = commands::parse_with_references(
            &msg.content,
            crate::image_service::has_image_references(&msg),
        ) else {
            return;
        };

        match parsed {
            Ok(cmd) => self.plugin.handle_image(&self.tasks, host, msg, cmd).await,
            Err(text) => {
                let _ = send_reply_text(&host, &msg, text).await;
            }
        }
    }

    async fn on_shutdown(&self, _host: HostClient, _shutdown: Shutdown) {
        self.plugin.stopped.store(true, Ordering::Release);
        self.plugin.image_slots.close().await;
        let mut tasks = std::mem::take(&mut *self.tasks.lock().await);
        while tasks.join_next().await.is_some() {}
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
    let (settings, warnings) =
        Settings::load_from_path(&cli.config).map_err(|err| anyhow::anyhow!("{err}"))?;
    let manifest = PluginManifest {
        id: "image".into(),
        name: "多后端绘图".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: commands::COMMANDS.commands(),
            connection_events: true,
            ..Subscribe::default()
        },
    };
    let plugin = ImagePlugin::new(Arc::new(settings), warnings, &cli.config);
    Ok((
        manifest,
        Handler {
            plugin,
            log_layer,
            tasks: Mutex::new(JoinSet::new()),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn auto_binding_waits_for_ready_and_never_switches_archive_owner() {
        let (settings, warnings) = Settings::from_toml_str("[main]").unwrap();
        let handler = Handler {
            plugin: ImagePlugin::new(Arc::new(settings), warnings, std::path::Path::new("unused")),
            log_layer: HostLogLayer::new(),
            tasks: Mutex::new(JoinSet::new()),
        };
        struct Stub;
        impl ica_ext_sdk::HostServices for Stub {}
        let host = HostClient::new(std::sync::Arc::new(Stub));
        let state = |ready, id| ConnectionState {
            ready,
            account: Some(id),
            ..Default::default()
        };
        let snapshot: HostSnapshot = serde_json::from_value(serde_json::json!({
            "client_id": "test", "self_id": 0, "admin_list": [7],
            "connection": state(false, 1), "rooms": []
        }))
        .unwrap();
        handler.on_ready(host.clone(), snapshot).await;
        handler
            .on_connection_state(host.clone(), state(true, -1))
            .await;
        handler
            .on_connection_state(host.clone(), state(false, 2))
            .await;
        assert_eq!(handler.plugin.runtime_ids.read().await.0, None);
        handler
            .on_connection_state(host.clone(), state(true, 3))
            .await;
        handler.on_connection_state(host, state(true, 4)).await;
        assert_eq!(*handler.plugin.runtime_ids.read().await, (Some(3), vec![7]));
    }
}
