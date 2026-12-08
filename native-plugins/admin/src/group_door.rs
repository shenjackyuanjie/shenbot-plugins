use std::sync::OnceLock;

use ica_ext_sdk::{HostClient, JoinRequest, NewMessage, SendMessage};
use regex::Regex;

use crate::{config::normalize_group_room_id_i64, state::RuntimeState};

fn join_msg_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+-([1-9]\d*)-([1-9]\d*)$").expect("join msg_id regex"))
}

fn join_content_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^.+\((\d+)\)\s*加入了本群\s*$").expect("join content regex"))
}

pub fn format_join_request(event: &JoinRequest, receive_room_id: i64) -> String {
    let comment = event.comment.trim();
    let tips = event.tips.trim();
    let flag = event.flag.trim();

    let mut lines = vec![
        "🚪 收到加群申请".to_owned(),
        format!(
            "群：{} ({})",
            event.group_name,
            receive_room_id.unsigned_abs()
        ),
        format!("用户：{} ({})", event.nickname, event.user_id),
    ];
    if !comment.is_empty() {
        lines.push(format!("验证：{comment}"));
    }
    if !tips.is_empty() {
        lines.push(format!("提示：{tips}"));
    }
    if !flag.is_empty() {
        lines.push(format!("flag：{flag}"));
    }
    lines.join("\n")
}

pub fn parse_join_notice(msg: &NewMessage, room_id: i64) -> Option<i64> {
    let id_caps = join_msg_id_re().captures(&msg.msg_id)?;
    let msg_group_id: u64 = id_caps[1].parse().ok()?;
    let user_id: i64 = id_caps[2].parse().ok()?;
    if msg_group_id != room_id.unsigned_abs() {
        return None;
    }

    let content_caps = join_content_re().captures(&msg.content)?;
    let content_user_id: i64 = content_caps[1].parse().ok()?;
    if content_user_id != user_id {
        return None;
    }

    Some(user_id)
}

pub async fn handle_join_request(state: &RuntimeState, host: &HostClient, event: &JoinRequest) {
    if event.request_type != "group" || event.sub_type != "add" {
        return;
    }
    let Some(group_id) = event.group_id else {
        return;
    };

    let receive_room_id = normalize_group_room_id_i64(group_id);
    let Some(send_room_ids) = state.group_door.request_forwards.get(&receive_room_id) else {
        return;
    };
    if send_room_ids.is_empty() {
        return;
    }

    let text = format_join_request(event, receive_room_id);
    for &room_id in send_room_ids {
        if !state.has_room(room_id) {
            tracing::warn!("[group-door] 转发加群申请失败，找不到目标群 {room_id}");
            continue;
        }
        let message = SendMessage {
            room_id,
            text: Some(text.clone()),
            ..SendMessage::default()
        };
        if let Err(err) = host.send_message(message).await {
            tracing::warn!("[group-door] 转发加群申请失败，目标群 {room_id}：{err}");
        }
    }
}

pub async fn handle_message(state: &RuntimeState, host: &HostClient, msg: &NewMessage) {
    if msg.room_id >= 0 {
        return;
    }

    let room_id = normalize_group_room_id_i64(msg.room_id);
    let Some(&duration) = state.group_door.mute_rules.get(&room_id) else {
        return;
    };

    let Some(user_id) = parse_join_notice(msg, room_id) else {
        return;
    };

    if !state.mark_join_notice_if_new(room_id, &msg.msg_id) {
        return;
    }

    match host.set_group_ban(room_id, user_id, duration).await {
        Ok(()) => {
            tracing::info!("[group-door] 已在群 {room_id} 禁言新成员 {user_id} {duration} 秒");
        }
        Err(err) => {
            tracing::warn!("[group-door] 在群 {room_id} 禁言新成员 {user_id} 失败：{err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GroupDoorConfig;

    fn sample_msg(msg_id: &str, content: &str) -> NewMessage {
        NewMessage {
            room_id: -10001,
            msg_id: msg_id.into(),
            sender_id: 0,
            sender_name: String::new(),
            role: String::new(),
            content: content.into(),
            time_ms: 0,
            is_from_self: false,
            is_admin: false,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }
    }

    #[test]
    fn parses_valid_join_notice_and_rejects_mismatch() {
        let valid = sample_msg("1700000000-10001-20002", "新成员(20002) 加入了本群");
        assert_eq!(parse_join_notice(&valid, -10001), Some(20002));

        let wrong_group = sample_msg("1700000000-99999-20002", "新成员(20002) 加入了本群");
        assert_eq!(parse_join_notice(&wrong_group, -10001), None);

        let wrong_user = sample_msg("1700000000-10001-20002", "新成员(30003) 加入了本群");
        assert_eq!(parse_join_notice(&wrong_user, -10001), None);
    }

    #[test]
    fn formats_join_request_omitting_blank_optional_fields() {
        let req = JoinRequest {
            comment: "  我是来学习的  ".into(),
            group_id: Some(10001),
            group_name: "测试群".into(),
            user_id: 20002,
            nickname: "小明".into(),
            request_type: "group".into(),
            post_type: "request".into(),
            sub_type: "add".into(),
            time: 0,
            tips: "   ".into(),
            flag: "flag-123".into(),
            source: String::new(),
            self_id: None,
            age: None,
            sex: None,
        };
        assert_eq!(
            format_join_request(&req, -10001),
            "🚪 收到加群申请\n群：测试群 (10001)\n用户：小明 (20002)\n验证：我是来学习的\nflag：flag-123"
        );
    }

    #[test]
    fn join_notice_dedup_prevents_double_ban() {
        let state = RuntimeState::new(GroupDoorConfig::default());
        assert!(state.mark_join_notice_if_new(-10001, "1-10001-20002"));
        assert!(!state.mark_join_notice_if_new(-10001, "1-10001-20002"));
        assert!(state.mark_join_notice_if_new(-10001, "2-10001-20002"));
    }
}
