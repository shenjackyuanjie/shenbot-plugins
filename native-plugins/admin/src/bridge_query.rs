use chrono::{DateTime, Utc};
use ica_ext_sdk::commands::{Command, CommandRegistry};
use ica_ext_sdk::{HostClient, MessageFile, NewMessage, SendMessage};

use crate::state::RuntimeState;

pub const HISTORY_COMMAND: &str = "/bot-history";
pub const SEARCH_COMMAND: &str = "/bot-search";
pub const MEDIA_COMMAND: &str = "/bot-media";
pub const DEFAULT_LIMIT: usize = 5;
pub const MAX_LIMIT: usize = 20;
pub const MAX_KEYWORD_LENGTH: usize = 200;

/// 展示纯文本摘要，避免把历史里的协议标记再次作为消息节点发送。
pub fn preview(value: &str, limit: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let escaped: String = collapsed
        .chars()
        .map(|ch| match ch {
            '[' => '［',
            ']' => '］',
            '<' => '＜',
            '>' => '＞',
            other => other,
        })
        .collect();
    if escaped.chars().count() > limit {
        let mut out: String = escaped.chars().take(limit.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        escaped
    }
}

pub fn media_summary(files: &[MessageFile]) -> String {
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for file in files {
        let raw_kind = file.file_type.split('/').next().unwrap_or("");
        let label = match raw_kind.to_ascii_lowercase().as_str() {
            "image" => "图片",
            "audio" => "语音",
            "video" => "视频",
            _ => "文件",
        };
        if let Some((_, count)) = counts.iter_mut().find(|(existing, _)| *existing == label) {
            *count += 1;
        } else {
            counts.push((label, 1));
        }
    }
    if counts.is_empty() {
        "无附件".to_owned()
    } else {
        counts
            .into_iter()
            .map(|(label, count)| format!("{label} {count}"))
            .collect::<Vec<_>>()
            .join("、")
    }
}

pub fn message_time(timestamp_ms: i64) -> String {
    match DateTime::<Utc>::from_timestamp_millis(timestamp_ms) {
        Some(when) => when.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        None => "时间未知".to_owned(),
    }
}

pub fn message_summary(message: &NewMessage) -> String {
    let content = preview(&message.content, 80);
    let content = if content.is_empty() {
        "（无正文）"
    } else {
        content.as_str()
    };
    let sender = preview(&message.sender_name, 30);
    let sender = if sender.is_empty() {
        "未知发送者"
    } else {
        sender.as_str()
    };
    let when = message_time(message.time_ms);
    let details = media_summary(&message.files);
    format!("{sender} · {when}\n{content}\n{details}")
}

pub fn format_history_response(records: &[NewMessage], limit: usize) -> String {
    let start = records.len().saturating_sub(limit);
    let selected = &records[start..];
    if selected.is_empty() {
        return "当前房间还没有历史消息。".to_owned();
    }
    let header = format!(
        "当前房间历史：本页 {} 条，展示末尾 {} 条。",
        records.len(),
        selected.len()
    );
    let mut parts = Vec::with_capacity(selected.len() + 1);
    parts.push(header);
    for (idx, record) in selected.iter().enumerate() {
        parts.push(format!("{}. {}", idx + 1, message_summary(record)));
    }
    parts.join("\n\n")
}

pub fn format_search_response(records: &[NewMessage]) -> String {
    let selected = &records[..records.len().min(DEFAULT_LIMIT)];
    if selected.is_empty() {
        return "没有找到匹配的消息。".to_owned();
    }
    let header = format!(
        "当前房间搜索：本页 {} 条，展示 {} 条。",
        records.len(),
        selected.len()
    );
    let mut parts = Vec::with_capacity(selected.len() + 1);
    parts.push(header);
    for (idx, record) in selected.iter().enumerate() {
        parts.push(format!("{}. {}", idx + 1, message_summary(record)));
    }
    parts.join("\n\n")
}

pub fn format_media_response(message: &NewMessage, arguments: &str) -> String {
    if !arguments.is_empty() || !message.is_reply {
        return "请回复一条消息并发送 /bot-media，查看其媒体结构摘要。".to_owned();
    }
    let Some(reply) = &message.reply_to else {
        return "这条回复里没有原消息结构。".to_owned();
    };
    let summary = media_summary(&reply.files);
    let content = preview(&reply.content, 80);
    let content = if content.is_empty() {
        "（无正文）"
    } else {
        content.as_str()
    };
    format!("回复消息媒体：{summary}\n正文摘要：{content}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    History,
    Search,
    Media,
    Services,
}

pub(crate) const COMMANDS: CommandRegistry<Route> = CommandRegistry::new(&[
    Command::new(HISTORY_COMMAND, Route::History),
    Command::new(SEARCH_COMMAND, Route::Search),
    Command::new(MEDIA_COMMAND, Route::Media),
    Command::new("/admin services", Route::Services),
]);

fn services(host: &HostClient) -> String {
    let mut lines = vec!["本进程插件服务".to_owned()];
    for (id, status) in host.services::<ext_common::ServiceStatus>() {
        // 查询和格式化均在宿主锁外；一个提供者异常不影响其他结果。
        let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (status.0)()))
            .unwrap_or_else(|_| "查询失败".into());
        lines.push(format!("{id}: {}", preview(&text, 120)));
    }
    if lines.len() == 1 {
        lines.push("没有活动的状态服务".into());
    }
    lines.join("\n")
}

pub fn parse_history_limit(arguments: &str) -> Option<usize> {
    let limit = if arguments.is_empty() {
        DEFAULT_LIMIT
    } else {
        arguments.parse::<usize>().ok()?
    };
    (1..=MAX_LIMIT).contains(&limit).then_some(limit)
}

pub fn is_valid_search_keyword(keyword: &str) -> bool {
    !keyword.is_empty() && keyword.chars().count() <= MAX_KEYWORD_LENGTH
}

async fn reply(host: &HostClient, message: &NewMessage, text: String) {
    let send = SendMessage {
        room_id: message.room_id,
        reply_to: Some(message.msg_id.clone()),
        text: Some(text),
        ..SendMessage::default()
    };
    if host.send_message(send).await.is_err() {
        tracing::warn!("bridge_query：摘要发送请求未受理");
    }
}

pub async fn handle_message(state: &RuntimeState, host: &HostClient, msg: &NewMessage) {
    if msg.is_from_self {
        return;
    }
    let Some(hit) = COMMANDS.resolve(msg.content.trim_start()) else {
        return;
    };
    let arguments = hit.rest.trim();
    let command = hit.name;
    if !state.is_admin(msg.sender_id) {
        return;
    }

    match hit.action {
        Route::History => {
            let Some(limit) = parse_history_limit(arguments) else {
                reply(
                    host,
                    msg,
                    "用法：/bot-history [N]，N 为 1-20，默认 5。".into(),
                )
                .await;
                return;
            };
            match host.fetch_messages(msg.room_id, None).await {
                Ok(records) => {
                    let text = format_history_response(&records, limit);
                    reply(host, msg, text).await;
                }
                Err(_) => {
                    // 不回显远端原始 payload 或异常文本，避免把凭据/临时资源 URL 放进聊天或日志。
                    tracing::warn!("bridge_query：{command} 查询失败");
                    reply(
                        host,
                        msg,
                        "查询失败，请检查 Bridge 连接或 Bot 日志。".into(),
                    )
                    .await;
                }
            }
        }
        Route::Search => {
            if !is_valid_search_keyword(arguments) {
                reply(
                    host,
                    msg,
                    "用法：/bot-search <关键词>，关键词为 1-200 个字符。".into(),
                )
                .await;
                return;
            }
            match host.search_messages(msg.room_id, arguments).await {
                Ok(records) => {
                    let text = format_search_response(&records);
                    reply(host, msg, text).await;
                }
                Err(_) => {
                    tracing::warn!("bridge_query：{command} 查询失败");
                    reply(
                        host,
                        msg,
                        "查询失败，请检查 Bridge 连接或 Bot 日志。".into(),
                    )
                    .await;
                }
            }
        }
        Route::Media => {
            let text = format_media_response(msg, arguments);
            reply(host, msg, text).await;
        }
        Route::Services => {
            if msg.is_admin && !msg.is_reply && msg.reply_to.is_none() && arguments.is_empty() {
                reply(host, msg, services(host)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ica_ext_sdk::ReplyMessage;

    use super::*;

    fn msg_with(content: &str) -> NewMessage {
        NewMessage {
            room_id: -42,
            msg_id: "m1".into(),
            sender_id: 101,
            sender_name: "测试发送者".into(),
            role: "member".into(),
            content: content.into(),
            time_ms: 0,
            is_from_self: false,
            is_admin: true,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }
    }

    fn file_with(file_type: &str, url: &str, fid: Option<&str>) -> MessageFile {
        MessageFile {
            file_type: file_type.into(),
            url: url.into(),
            fid: fid.map(str::to_owned),
            name: None,
            size: None,
            order: None,
            width: None,
            height: None,
            is_face: None,
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn history_and_search_formatting_slices_and_escapes_markup() {
        let records: Vec<NewMessage> = (0..8)
            .map(|i| msg_with(&format!("历史 {i} [CQ:image,file=r] <xml>card</xml>")))
            .collect();
        let history = format_history_response(&records, 2);
        assert!(history.contains("本页 8 条，展示末尾 2 条"));
        assert!(history.contains("历史 6"));
        assert!(history.contains("历史 7"));
        assert!(!history.contains("历史 5"));
        assert!(history.contains("［CQ:image,file=r］"));
        assert!(history.contains("＜xml＞card＜/xml＞"));
        assert!(!history.contains("[CQ:"));

        let search = format_search_response(&records);
        assert!(search.contains("本页 8 条，展示 5 条"));
        assert!(search.contains("历史 0"));
        assert!(!search.contains("历史 5"));
    }

    #[test]
    fn media_summary_counts_types_without_leaking_urls_or_fids() {
        let mut msg = msg_with("/bot-media");
        msg.is_reply = true;
        msg.reply_to = Some(ReplyMessage {
            msg_id: "orig".into(),
            sender_id: Some(102),
            sender_name: "原发送者".into(),
            content: "附件正文".into(),
            files: vec![
                file_with("image/jpeg", "https://example.test/private", None),
                file_with("image/png", "", Some("private-fid")),
                file_with("audio/ogg", "", None),
                file_with("video/mp4", "", None),
                file_with("application/pdf", "", None),
            ],
        });
        let text = format_media_response(&msg, "");
        assert_eq!(
            text,
            "回复消息媒体：图片 2、语音 1、视频 1、文件 1\n正文摘要：附件正文"
        );
        assert!(!text.contains("private"));
    }

    #[test]
    fn command_splitting_and_limit_validation() {
        let hit = COMMANDS
            .resolve("  /bot-search  中文  关键词  ".trim_start())
            .unwrap();
        assert_eq!(
            (hit.action, hit.rest.trim()),
            (Route::Search, "中文  关键词")
        );
        assert_eq!(parse_history_limit(""), Some(5));
        assert_eq!(parse_history_limit("20"), Some(20));
        assert_eq!(parse_history_limit("0"), None);
        assert_eq!(parse_history_limit("21"), None);
        assert!(!is_valid_search_keyword(""));
        assert!(!is_valid_search_keyword(&"字".repeat(201)));
        assert!(is_valid_search_keyword(&"字".repeat(200)));
    }
}
