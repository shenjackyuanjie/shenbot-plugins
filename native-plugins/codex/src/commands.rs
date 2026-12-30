use ica_ext_sdk::commands::{Command, CommandRegistry};

use crate::quota::POLL_SECONDS;

pub const COMMAND: &str = "/codex";

pub fn help_text() -> String {
    format!(
        "Codex 帮助\n\
         /codex check：查看 DSH 当前 Codex 订阅的套餐、剩余额度和重置时间。\n\
         /codex upgrade [git]：宿主管理员构建并热重载，可选先快进更新。\n\
         /codex 或 /codex help：查看本帮助。\n\
         绘图已迁移至独立插件，发送 /image 查看帮助。\n\
         自动提醒：每 {} 分钟检查一次，剩余额度每下降 5% 或重置时，在提醒群通知。\n\
         reset 警告：剩余额度比上次上涨时报告；上次不为 0% 时提示“浪费了xx%额度😭”。\n\
         API 账单请在 OpenAI 控制台查看。\n\
         登录失效时请在 DSH 中刷新。",
        POLL_SECONDS / 60
    )
}

#[derive(Clone, Copy)]
pub enum ParsedCommand {
    Help,
    Check,
    ImageMoved,
}

pub(crate) const COMMANDS: CommandRegistry<ParsedCommand> = CommandRegistry::new(&[
    Command::new(COMMAND, ParsedCommand::Help).aliases(&["/codex help"]),
    Command::new("/codex check", ParsedCommand::Check),
    Command::new("/codex image", ParsedCommand::ImageMoved).aliases(&[
        "/codex direct",
        "/codex confirm",
        "/codex cancel",
        "/codex status",
        "/codex attach",
        "/codex set",
        "/codex retry",
    ]),
]);

pub fn parse_command(content: &str) -> Option<ParsedCommand> {
    let hit = COMMANDS.resolve(content.trim_start())?;
    match hit.action {
        ParsedCommand::ImageMoved => Some(hit.action),
        _ if hit.rest.trim().is_empty() => Some(hit.action),
        _ => None,
    }
}
