//! 群聊 `/noticer` 与 `/noticer help` 命令处理（严禁输出密钥或 token）。

use ica_ext_sdk::{HostClient, NewMessage, SendMessage};

use crate::{config::Config, queue::RuntimeState};

pub const COMMAND: &str = "/noticer";

pub fn format_status_reply(config: &Config, client_ready: bool) -> String {
    let rooms_info = if config.rooms.is_empty() {
        "(暂无已配置的房间，请在配置文件中设置 [rooms])".to_owned()
    } else {
        config
            .rooms
            .iter()
            .map(|(name, entry)| format!("{name}: ✅ {} ({})", entry.id, entry.desc))
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "📡 Noticer 本地提醒服务\n\
         服务地址: http://{}:{}\n\
         客户端就绪: {}\n\
         ---\n\
         {rooms_info}",
        config.host,
        config.port,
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
            .filter(|(_, entry)| entry.id != 0)
            .map(|(name, entry)| format!("  {name} - {}", entry.desc))
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "📖 Noticer 使用帮助\n\
         发送: curl -X POST http://{}:{}/send \\\n\
           -H 'Content-Type: application/json' \\\n\
           -d '{{\"room\": \"notice\", \"message\": \"hello\"}}'\n\
         图片: JSON 可加 image 字段，支持 data URL 或 base64 对象\n\
           {{\"room\":\"notice\",\"message\":\"日报\",\"image\":{{\"base64\":\"...\",\"type\":\"image/png\"}}}}\n\
         文档: curl http://{}:{}/\n\
         状态: curl http://{}:{}/status\n\
         可用 room 名:\n\
         {rooms_text}",
        config.host, config.port, config.host, config.port, config.host, config.port,
    )
}

pub async fn handle_message(
    config: &Config,
    runtime: &RuntimeState,
    host: &HostClient,
    msg: &NewMessage,
) {
    if msg.is_from_self || msg.is_reply {
        return;
    }

    let reply = match msg.content.as_str() {
        "/noticer" => format_status_reply(config, runtime.is_client_ready()),
        "/noticer help" => format_help_reply(config),
        _ => return,
    };

    let send = SendMessage {
        room_id: msg.room_id,
        reply_to: Some(msg.msg_id.clone()),
        text: Some(reply),
        images: Vec::new(),
    };
    if let Err(err) = host.send_message(send).await {
        tracing::warn!(room_id = msg.room_id, %err, "noticer：回复命令消息失败");
    }
}
