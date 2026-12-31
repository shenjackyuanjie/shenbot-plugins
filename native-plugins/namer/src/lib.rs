//! 名竞小工具：共享与独立宿主复用同一份消息处理逻辑。

mod archive;
mod cli;
mod config;
mod local;

use std::{ffi::OsString, path::PathBuf, sync::Mutex, time::Duration};

use anyhow::Result;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, HostClient, HostSnapshot, NewMessage, PluginHandler, PluginManifest, SdkError,
    SendMessage, Shutdown, Subscribe, async_trait,
    commands::{Command, CommandRegistry},
};
use serde::Deserialize;
use tokio::{sync::Semaphore, time::timeout};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const UPGRADE: ext_common::Upgrade = ext_common::upgrade!("/namer", "namer");
const ARCHIVE_FAILED: &str = "记录服务不可用，请联系管理员检查配置。";

#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub use_bun: bool,
    pub telemetry: bool,
    pub pg_connection: String,
    pub use_tswn_compare: bool,
    pub tswn_cli_path: String,
    pub tswn_assets_path: String,
    pub support_dir: PathBuf,
    pub max_concurrent: usize,
}

fn help() -> String {
    format!(
        r#"namerena-v[{VERSION}] 名字竞技场
/namer-help 查看帮助
/namerena 或 /namer 运行名字竞技场，输入格式与网页版相同
/namer-pp、/namer-pd、/namer-qp、/namer-qd 单项评分；/namer-pf 全评
/namer-fight 1v1 战斗，例如 AAA+BBB+seed:123@!
/namer-peek 查看属性和技能，/namer-peeks 按原始槽位排序
/namer-team 查看同队加成后的属性和熟练度，/namer-teams 按原始槽位排序
/namer-base 只接受一个名字
/namer-todiy 导出 +ol 覆盖格式，同组多个名字用 ++ 连接
/namer-cqp（/namer-cqd）100% CQP，双人组用 + 连接
/namer-cp（/namer-bcp）、/namer-fp（/namer-fzp）、/namer-wcp（/namer-dp）、/namer-fsp、/namer-pjp 队友评测
命令后换行，每行一个输入。队友评也可在命令同行输入，A+B 只评测组队后的 A。
管理员：/namer upgrade [git]"#
    )
}

#[derive(Clone, Copy)]
enum Route {
    Help,
    Local(local::Mode),
    Cli(cli::Mode),
    OpenBox(cli::openbox::Mode),
}

const COMMANDS: CommandRegistry<Route> = {
    use Route::{Cli, Help, Local, OpenBox};
    use cli::Mode::{Evaluate, Fight, Score};
    use cli::openbox::Mode::{Cqp, Diy, Pair};
    use local::Mode::{Base, Peek, Team};

    CommandRegistry::new(&[
        Command::new(UPGRADE.command, Cli(Evaluate)),
        Command::new("/namerena", Cli(Evaluate)),
        Command::new("/namer-help", Help),
        Command::new("/namer-peek", Local(Peek(true))),
        Command::new("/namer-peeks", Local(Peek(false))),
        Command::new("/namer-team", Local(Team(true))),
        Command::new("/namer-teams", Local(Team(false))),
        Command::new("/namer-base", Local(Base)),
        Command::new("/namer-fight", Cli(Fight)),
        Command::new("/namer-pf", Cli(Score("pf"))),
        Command::new("/namer-pp", Cli(Score("pp"))),
        Command::new("/namer-pd", Cli(Score("pd"))),
        Command::new("/namer-qp", Cli(Score("qp"))),
        Command::new("/namer-qd", Cli(Score("qd"))),
        Command::new("/namer-todiy", OpenBox(Diy)),
        Command::new("/namer-cqp", OpenBox(Cqp)).aliases(&["/namer-cqd"]),
        Command::new("/namer-cp", OpenBox(Pair("teammate_fz.toml"))).aliases(&["/namer-bcp"]),
        Command::new("/namer-fp", OpenBox(Pair("teammate_bc.toml"))).aliases(&["/namer-fzp"]),
        Command::new("/namer-wcp", OpenBox(Pair("teammate_wc.toml"))).aliases(&["/namer-dp"]),
        Command::new("/namer-fsp", OpenBox(Pair("teammate_pj.toml"))),
        Command::new("/namer-pjp", OpenBox(Pair("teammate_fs.toml"))),
    ])
};

struct Handler {
    cfg: Settings,
    log_layer: HostLogLayer,
    connection: Mutex<ConnectionState>,
    slots: Semaphore,
}

impl Handler {
    fn connection(&self) -> ConnectionState {
        self.connection.lock().unwrap().clone()
    }

    fn current(&self, source: &ConnectionState) -> bool {
        let now = self.connection();
        !self.slots.is_closed()
            && now.ready
            && now.generation == source.generation
            && now.account == source.account
    }
}

// 一个请求固定使用同一代连接、同一房间和被引用消息。
struct Request<'a> {
    handler: &'a Handler,
    host: HostClient,
    msg: &'a NewMessage,
    source: ConnectionState,
}

impl Request<'_> {
    async fn reply(&self, text: impl Into<String>, job: Option<&archive::Job>) {
        let state = if !self.handler.current(&self.source) {
            "skipped_unloaded"
        } else {
            let reply = SendMessage {
                room_id: self.msg.room_id,
                reply_to: Some(self.msg.msg_id.clone()),
                text: Some(text.into()),
                ..Default::default()
            };
            match timeout(Duration::from_secs(15), self.host.send_message(reply)).await {
                Ok(Ok(())) => "accepted",
                Ok(Err(SdkError::Rejected(_))) => "not_accepted",
                _ => "unknown",
            }
        };
        if let Some(job) = job
            && job.delivery(state).await.is_err()
        {
            tracing::warn!("namer：发送状态存档失败");
        }
    }

    async fn execute(&self, route: Route, cmd: &str, input: &str) {
        let cfg = &self.handler.cfg;
        let source = archive::Source {
            platform: "ica".into(),
            account: self
                .source
                .account
                .map(|id| id.to_string())
                .unwrap_or_default(),
            room_id: self.msg.room_id.to_string(),
            message_id: self.msg.msg_id.clone(),
            sender_id: self.msg.sender_id.to_string(),
        };
        let job = match archive::begin(cfg, source, cmd, input, 10000).await {
            Ok(Some(job)) => job,
            Ok(None) => return, // 来源已登记，不重复计算、发送。
            Err(_) => return self.reply(ARCHIVE_FAILED, None).await,
        };
        let (success, text) = if job.invalid_input() {
            (false, "输入无法解析".to_owned())
        } else {
            let result = job
                .scope(async {
                    if let Route::Cli(cli::Mode::Score("pf")) = route
                        && let Some(progress) = cli::progress(cfg, input)
                    {
                        self.reply(progress, Some(&job)).await;
                    }
                    match route {
                        Route::Help => Ok(help()),
                        Route::Local(mode) => local::execute(mode, input).await,
                        // 登记或等待进度回执时可能已经卸载，避免此时再启动子进程。
                        _ if !self.handler.current(&self.source) => {
                            archive::error("skipped_unloaded");
                            anyhow::bail!("skipped_unloaded");
                        }
                        Route::Cli(mode) => cli::execute(cfg, mode, input).await,
                        Route::OpenBox(mode) => cli::openbox::execute(cfg, mode, cmd, input).await,
                    }
                })
                .await;
            match result {
                Ok(text) => (true, text),
                Err(err) if archive::is_archive_error(&err) => (false, ARCHIVE_FAILED.into()),
                Err(_) => (false, "计算失败，请检查输入或联系管理员。".into()),
            }
        };
        if job.finish(success).await.is_err() {
            tracing::warn!("namer：结果存档失败，未重新计算");
            self.reply(ARCHIVE_FAILED, Some(&job)).await;
        } else {
            self.reply(text, Some(&job)).await;
        }
    }
}

#[async_trait]
impl PluginHandler for Handler {
    fn register_services(&self, services: &mut ica_ext_sdk::Services) -> Result<(), &'static str> {
        let max_concurrent = self.cfg.max_concurrent;
        let telemetry = self.cfg.telemetry && !self.cfg.pg_connection.trim().is_empty();
        services.provide(ext_common::ServiceStatus(Box::new(move || {
            let archive = if telemetry {
                "已启存档"
            } else {
                "未存档"
            };
            format!("并发上限 {max_concurrent}，{archive}")
        })))
    }

    async fn on_ready(&self, host: HostClient, snapshot: HostSnapshot) {
        self.log_layer.attach(host);
        let mut state = snapshot.connection;
        state.account = state.account.or(snapshot.self_id);
        *self.connection.lock().unwrap() = state;
        if self.cfg.telemetry && self.cfg.pg_connection.trim().is_empty() {
            tracing::warn!("namer：未配置 pg_connection，当前不保存请求");
        }
    }

    async fn on_connection_state(&self, _host: HostClient, state: ConnectionState) {
        let mut current = self.connection.lock().unwrap();
        if state.generation >= current.generation {
            *current = state;
        }
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        let source = self.connection();
        if self.slots.is_closed()
            || !source.ready
            || msg.room_id == 0
            || msg.is_from_self
            || msg.is_reply
            || msg.reply_to.is_some()
            || source.account == Some(msg.sender_id)
        {
            return;
        }
        let Some(hit) = COMMANDS.resolve(&msg.content) else {
            return;
        };
        let (route, cmd, input) = (hit.action, hit.name, hit.rest);
        if matches!(route, Route::Help) && !input.trim().is_empty() {
            return;
        }
        // 仅首行有参数时交给升级处理器；换行后的 upgrade 是竞技场名字。
        if cmd == UPGRADE.command
            && input
                .lines()
                .next()
                .is_some_and(|line| !line.trim().is_empty())
            && UPGRADE
                .handle_with(&host, &msg, |reply| async {
                    if !self.current(&source) {
                        return Err(SdkError::Closed);
                    }
                    timeout(Duration::from_secs(15), host.send_message(reply))
                        .await
                        .map_err(|_| SdkError::Closed)?
                })
                .await
        {
            return;
        }
        let request = Request {
            handler: self,
            host,
            msg: &msg,
            source,
        };
        let Ok(_permit) = self.slots.try_acquire() else {
            return request.reply("名竞计算繁忙，请稍后再试。", None).await;
        };
        // lines 按 LF / CRLF 分行，与下方换行规范化一致；空格本身可以是名字。
        if input.len() > 65536 || input.lines().filter(|s| !s.is_empty()).count() > 128 {
            return request
                .reply("输入过长，请分批提交（最多 128 行、64 KiB）。", None)
                .await;
        }
        request
            .execute(route, cmd, &input.replace("\r\n", "\n"))
            .await;
    }

    async fn on_shutdown(&self, _host: HostClient, _shutdown: Shutdown) {
        // 不派生后台任务；SDK 负责在宽限期内排空回调，到期取消。
        self.slots.close();
    }
}

pub fn build_plugin(
    args: Vec<OsString>,
    log_layer: HostLogLayer,
) -> Result<(PluginManifest, impl PluginHandler)> {
    let cfg = config::load(args)?;
    let manifest = PluginManifest {
        id: "namer".into(),
        name: "名竞小工具".into(),
        version: VERSION.into(),
        subscribe: Subscribe {
            commands: COMMANDS.commands(),
            connection_events: true,
            ..Subscribe::default()
        },
    };
    let handler = Handler {
        slots: Semaphore::new(cfg.max_concurrent),
        cfg,
        log_layer,
        connection: Mutex::default(),
    };
    Ok((manifest, handler))
}
