//! 独立绘图插件。热重载时关闭队列，等待在途请求回图。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
use async_trait::async_trait;
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    HelloAck, HostClient, NewMessage, PluginHandler, PluginManifest, Shutdown, Subscribe,
};
use image_ext::{
    commands::{self, ImageCommand},
    config::Settings,
    image_service::{
        DISABLED_MESSAGE, GenerationSlots, ImageError, ImageService, SlotAcquire, send_reply_text,
    },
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

const UPGRADE: ica_ext_sdk::utils::CargoUpgrade = ica_ext_sdk::utils::CargoUpgrade {
    command: commands::COMMAND,
    package: env!("CARGO_PKG_NAME"),
    workspace: ".",
};

#[derive(Parser, Debug)]
#[command(name = "image-ext", about = "ICA 外部插件：多后端绘图")]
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
    tasks: Mutex<JoinSet<()>>,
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
            tasks: Mutex::new(JoinSet::new()),
        })
    }

    async fn handle_image(self: Arc<Self>, host: HostClient, msg: NewMessage, cmd: ImageCommand) {
        let mut tasks = self.tasks.lock().await;
        while tasks.try_join_next().is_some() {}
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        let this = self.clone();
        tasks.spawn(async move {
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
                    .create(&host, &msg, family, &prompt, direct, &options)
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
                    tracing::warn!(%err, "image：发送生图回复失败");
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
        service.confirm(host, msg, prefix, retry, &slot).await?;
        Ok(None)
    }
}

#[derive(Clone)]
struct Handler {
    plugin: Arc<ImagePlugin>,
    log_layer: HostLogLayer,
}

#[async_trait]
impl PluginHandler for Handler {
    async fn on_ready(&self, host: HostClient, ack: HelloAck) {
        self.log_layer.attach(host.clone());
        for warning in &self.plugin.startup_warnings {
            tracing::warn!("{warning}");
        }

        *self.plugin.runtime_ids.write().await = (ack.self_id, ack.admin_list);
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
        let Some(parsed) = commands::parse_command(&msg.content) else {
            return;
        };

        match parsed {
            Ok(cmd) => self.plugin.clone().handle_image(host, msg, cmd).await,
            Err(text) => {
                let _ = send_reply_text(&host, &msg, text).await;
            }
        }
    }

    async fn on_shutdown(&self, _host: HostClient, _shutdown: Shutdown) {
        self.plugin.stopped.store(true, Ordering::Release);
        self.plugin.image_slots.close().await;
        let mut tasks = std::mem::take(&mut *self.plugin.tasks.lock().await);
        while tasks.join_next().await.is_some() {}
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();

    let cli = Cli::parse();
    let (settings, warnings) =
        Settings::load_from_path(&cli.config).map_err(|err| anyhow::anyhow!("{err}"))?;
    let manifest = PluginManifest {
        id: "image".into(),
        name: "多后端绘图".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: vec![commands::COMMAND.into()],
            ..Subscribe::default()
        },
    };
    let plugin = ImagePlugin::new(Arc::new(settings), warnings, &cli.config);
    ica_ext_sdk::run(manifest, Handler { plugin, log_layer }).await?;
    Ok(())
}
