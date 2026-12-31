//! 群聊 `/noticer` 与 `/noticer help` 命令处理（严禁输出密钥或 token）。

use ica_ext_sdk::{
    HostClient, NewMessage, SendMessage,
    commands::{Command, CommandRegistry},
};

use crate::ask::AskStore;
use crate::config::Config;
use crate::queue::RuntimeState;

pub const COMMAND: &str = "/noticer";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Status,
    Help,
}

pub const COMMANDS: CommandRegistry<Route> = CommandRegistry::new(&[
    Command::new("/noticer", Route::Status),
    Command::new("/noticer help", Route::Help),
]);

pub fn format_status_reply(config: &Config, client_ready: bool) -> String {
    let rooms_info = if config.rooms.is_empty() {
        "(暂无已配置的房间，请在配置文件中设置 [noticer.rooms])".to_owned()
    } else {
        config
            .rooms
            .iter()
            .map(|(name, room)| format!("{name}: ✅ {} ({})", room.room_id, room.description))
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "📡 Noticer 本地提醒服务\n\
         服务地址: http://{}:{}\n\
         协议版本: {}\n\
         客户端就绪: {}\n\
         ---\n\
         {rooms_info}",
        config.settings.host,
        config.settings.port,
        crate::API_VERSION,
        if client_ready { "✅" } else { "❌" },
    )
}

pub fn format_help_reply(config: &Config) -> String {
    let rooms_text = if config.rooms.is_empty() {
        "  (暂无已配置的房间)".to_owned()
    } else {
        config
            .rooms
            .iter()
            .map(|(name, room)| format!("  {name} - {}", room.description))
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "📖 Noticer 使用帮助（0.5.0 单账号协议）\n\
         发送: curl -X POST http://{}:{}/v1/send \\\n\
           -H 'Authorization: Bearer <token>' -H 'Content-Type: application/json' \\\n\
           -d '{{\"room\": \"notice\", \"message\": \"hello\"}}'\n\
         图片: JSON 可加 image 字段，支持 data URL 或 base64 对象\n\
           {{\"room\":\"notice\",\"message\":\"日报\",\"image\":{{\"base64\":\"...\",\"type\":\"image/png\"}}}}\n\
         提问: POST /v1/ask 后读取 GET /v1/asks/{{id}}/events（SSE 快照流）\n\
         文档: curl http://{}:{}/\n\
         状态: curl -H 'Authorization: Bearer <token>' http://{}:{}/status\n\
         /noticer upgrade [git]：宿主管理员构建并热重载，可选先快进更新。\n\
         可用 room 名:\n\
         {rooms_text}",
        config.settings.host,
        config.settings.port,
        config.settings.host,
        config.settings.port,
        config.settings.host,
        config.settings.port,
    )
}

pub async fn handle_message(
    config: &Config,
    runtime: &RuntimeState,
    asks: &AskStore,
    host: &HostClient,
    msg: &NewMessage,
) {
    if msg.is_from_self || msg.is_reply {
        return;
    }

    let Some(hit) = COMMANDS.resolve(msg.content.trim()) else {
        return;
    };
    if !hit.rest.is_empty() {
        return;
    }
    let reply = match hit.action {
        Route::Status => format_status_reply(config, runtime.is_client_ready()),
        Route::Help => format_help_reply(config),
    };

    let send = SendMessage {
        room_id: msg.room_id,
        reply_to: Some(msg.msg_id.clone()),
        text: Some(reply),
        images: Vec::new(),
    };
    if let Err(err) = send_reply(host, asks, send).await {
        tracing::warn!(room_id = msg.room_id, %err, "noticer：回复命令消息失败");
    }
}

/// 包括升级进度在内的命令回执也要登记，避免抢占提问的回显绑定。
pub async fn send_reply(
    host: &HostClient,
    asks: &AskStore,
    send: SendMessage,
) -> Result<(), ica_ext_sdk::SdkError> {
    let room = send.room_id;
    asks.note_outbound(room, None);
    let result = host.send_message(send).await;
    if result.is_err() {
        asks.forget_outbound(room, None);
    }
    result
}
