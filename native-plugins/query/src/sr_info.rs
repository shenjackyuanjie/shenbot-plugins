//! SimpleRockets (1) 存档/飞船信息查询模块，兼容原 `sr_info.py`。

use std::{collections::HashSet, sync::LazyLock};

use ica_ext_sdk::{
    NewMessage,
    commands::{Command, CommandRegistry},
};
use regex::Regex;
use reqwest::Client;
use serde_json::Value;

pub const VERSION: &str = "0.2.2";
pub const CMD_PREFIX: &str = "/sr";
pub const HELP_CMD: &str = "/sr help";
pub const LAST_CMD: &str = "/sr last";
pub const LAST_SHIP_CMD: &str = "/sr last ship";
pub const LAST_SAVE_CMD: &str = "/sr last save";
pub const INFO_CMD: &str = "/sr info";
pub const SHIP_URL_PREFIX: &str = "http://jundroo.com/ViewShip.html?id=";

pub const HELP_MSG: &str = "sr info-0.2.2\n\
在 QQ 群内获取 SimpleRockets (1) 的存档/飞船信息\n\
\n\
命令列表：\n\
/query upgrade [git]：宿主管理员构建并热重载，可选先快进更新。\n\
/sr help - 显示本帮助信息\n\
/sr last - 显示最新数据（自动识别类型）\n\
/sr last ship - 显示最新飞船数据\n\
/sr last save - 显示最新存档数据\n\
/sr info [ID] - 查询指定ID的数据信息（示例：/sr info 123456）\n\
\n\
功能特性：\n\
• 自动识别游戏飞船链接（格式：http://jundroo.com/ViewShip.html?id=XXXXXX）\n\
• 支持查询数据的哈希校验值\n\
• 显示数据体积的智能单位转换";

static LEADING_DIGITS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+)").expect("valid leading digits regex"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SrAction {
    Help,
    UsageError(String),
    Last { path: &'static str },
    Info { ship_id: String },
    ShipUrls { ship_ids: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrReply {
    pub text: String,
    pub warn: bool,
}

impl SrReply {
    fn normal(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            warn: false,
        }
    }

    fn warn(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            warn: true,
        }
    }
}

pub fn data_type_fmt(data_type: &str) -> String {
    match data_type {
        "ship" => "飞船".to_owned(),
        "save" => "存档".to_owned(),
        "none" => "无数据".to_owned(),
        "unknown" => "未知".to_owned(),
        other => format!("未知类型: {other}"),
    }
}

/// 兼容 `sr_info.py` 的体积格式化（最多保留 5 位小数，1024 进制）。
pub fn format_data_size(data_bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = data_bytes;
    for (idx, unit) in UNITS.iter().enumerate() {
        if size < 1024.0 {
            if idx == 0 && size.fract() == 0.0 && size.is_finite() {
                return format!("{}{}", size as i64, unit);
            }
            return format!("{}{}", format_python_round5(size), unit);
        }
        size /= 1024.0;
    }
    "0B".to_owned()
}

fn format_python_round5(value: f64) -> String {
    let rounded = (value * 100_000.0).round() / 100_000.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    let mut text = format!("{rounded:.5}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.push('0');
    }
    text
}

pub fn parse_url(suffix: &str) -> Option<String> {
    let matched = LEADING_DIGITS_RE.captures(suffix)?.get(1)?.as_str();
    // 与 Python `int(match.group(1))` 保持一致，归一化前导零。
    let normalized = matched.trim_start_matches('0');
    Some(if normalized.is_empty() {
        "0".to_owned()
    } else {
        normalized.to_owned()
    })
}

/// 从消息正文中提取所有 `http://jundroo.com/ViewShip.html?id=...` 飞船 ID 并去重（保序）。
pub fn extract_ship_ids(content: &str) -> Vec<String> {
    if !content.contains(SHIP_URL_PREFIX) {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for segment in content.split(SHIP_URL_PREFIX).skip(1) {
        if let Some(id) = parse_url(segment)
            && seen.insert(id.clone())
        {
            ids.push(id);
        }
    }
    ids
}

/// 按 `sr_info.py` 规则过滤并解析消息动作：仅处理群聊、非自己、非回复消息。
pub fn parse_message(msg: &NewMessage) -> Option<SrAction> {
    if msg.is_from_self || msg.is_reply || msg.room_id >= 0 {
        return None;
    }
    parse_content(&msg.content)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrRoute {
    Help,
    Last,
    LastShip,
    LastSave,
    Info,
}

pub const COMMANDS: CommandRegistry<SrRoute> = CommandRegistry::new(&[
    Command::new(CMD_PREFIX, SrRoute::Help).aliases(&[HELP_CMD]),
    Command::new(LAST_CMD, SrRoute::Last),
    Command::new(LAST_SHIP_CMD, SrRoute::LastShip),
    Command::new(LAST_SAVE_CMD, SrRoute::LastSave),
    Command::new(INFO_CMD, SrRoute::Info),
]);

pub fn parse_content(content: &str) -> Option<SrAction> {
    if content.starts_with(CMD_PREFIX) {
        let hit = COMMANDS.resolve(content.trim())?;
        return match hit.action {
            SrRoute::Help if hit.rest.is_empty() => Some(SrAction::Help),
            SrRoute::Last if hit.rest.is_empty() => Some(SrAction::Last { path: "data" }),
            SrRoute::LastShip if hit.rest.is_empty() => Some(SrAction::Last { path: "ship" }),
            SrRoute::LastSave if hit.rest.is_empty() => Some(SrAction::Last { path: "save" }),
            SrRoute::Info => {
                let mut parts = hit.rest.split_whitespace();
                let (Some(ship_id), None) = (parts.next(), parts.next()) else {
                    return Some(SrAction::UsageError(format!(
                        "用法：{INFO_CMD} <ID>，例如 /sr info 123456"
                    )));
                };
                if !ship_id.chars().all(|c| c.is_ascii_digit()) {
                    return Some(SrAction::UsageError("ID 必须是数字".to_owned()));
                }
                Some(SrAction::Info {
                    ship_id: ship_id.to_owned(),
                })
            }
            _ => None,
        };
    }

    let ship_ids = extract_ship_ids(content);
    if !ship_ids.is_empty() {
        return Some(SrAction::ShipUrls { ship_ids });
    }
    None
}

pub async fn execute_action(client: &Client, api_url: &str, action: SrAction) -> Option<SrReply> {
    match action {
        SrAction::Help => Some(SrReply::normal(HELP_MSG)),
        SrAction::UsageError(msg) => Some(SrReply::normal(msg)),
        SrAction::Last { path } => Some(SrReply::normal(
            fetch_last_data(client, api_url, path).await,
        )),
        SrAction::Info { ship_id } => Some(fetch_ship_info(client, api_url, &ship_id).await),
        SrAction::ShipUrls { ship_ids } => {
            if ship_ids.is_empty() {
                return None;
            }
            let mut results = Vec::with_capacity(ship_ids.len());
            for ship_id in ship_ids {
                results.push(fetch_ship_url_item(client, api_url, &ship_id).await);
            }
            Some(SrReply::normal(results.join("\n\n")))
        }
    }
}

fn json_scalar_str(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn json_len_f64(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

pub fn format_last_response(path: &str, data: &Value) -> String {
    if data.get("code").and_then(Value::as_i64) != Some(200) {
        let msg = json_scalar_str(data.get("msg"));
        return format!("请求失败: {msg}");
    }
    let Some(ship) = data.get("data").and_then(Value::as_object) else {
        return "请求失败: 返回数据格式异常".to_owned();
    };
    let save_id = json_scalar_str(ship.get("save_id"));
    let save_type = json_scalar_str(ship.get("save_type"));
    let len = format_data_size(json_len_f64(ship.get("len")));
    let blake_hash = json_scalar_str(ship.get("blake_hash"));
    let d_type_str = if path == "data" {
        format!("类型: {}", data_type_fmt(&save_type))
    } else {
        String::new()
    };
    format!("ID: {save_id}\n{d_type_str}\n数据长度: {len}\nblake3 hash: {blake_hash}")
}

pub fn format_info_response(data: &Value) -> Result<String, String> {
    if data.get("code").and_then(Value::as_i64) != Some(200) {
        let msg = json_scalar_str(data.get("msg"));
        return Err(format!("请求失败: {msg}"));
    }
    let Some(ship) = data.get("data").and_then(Value::as_object) else {
        return Err("请求失败: 返回数据格式异常".to_owned());
    };
    let save_id = json_scalar_str(ship.get("save_id"));
    let save_type = json_scalar_str(ship.get("save_type"));
    let len = format_data_size(json_len_f64(ship.get("len")));
    let blake_hash = json_scalar_str(ship.get("blake_hash"));
    Ok(format!(
        "ID: {save_id}\n类型: {}\n数据长度: {len}\nblake3 hash: {blake_hash}",
        data_type_fmt(&save_type)
    ))
}

pub fn format_url_item_response(data: &Value) -> String {
    if data.get("code").and_then(Value::as_i64) != Some(200) {
        let msg = json_scalar_str(data.get("msg"));
        return format!("请求失败: {msg}");
    }
    let Some(ship) = data.get("data").and_then(Value::as_object) else {
        return "请求失败: 返回数据格式异常".to_owned();
    };
    let save_id = json_scalar_str(ship.get("save_id"));
    let len = format_data_size(json_len_f64(ship.get("len")));
    let blake_hash = json_scalar_str(ship.get("blake_hash"));
    format!("ID: {save_id}-长度: {len}\nblake3 hash: {blake_hash}")
}

async fn get_json(client: &Client, url: &str) -> Result<Value, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("请求中出现问题: {err}"))?;
    resp.json::<Value>()
        .await
        .map_err(|err| format!("请求中出现问题: {err}"))
}

async fn fetch_last_data(client: &Client, api_url: &str, path: &str) -> String {
    let url = format!("{api_url}/last/{path}");
    match get_json(client, &url).await {
        Ok(data) => format_last_response(path, &data),
        Err(err) => err,
    }
}

async fn fetch_ship_info(client: &Client, api_url: &str, ship_id: &str) -> SrReply {
    let url = format!("{api_url}/info/{ship_id}");
    match get_json(client, &url).await {
        Ok(data) => match format_info_response(&data) {
            Ok(formatted) => SrReply::normal(formatted),
            Err(err) => SrReply::warn(err),
        },
        Err(err) => SrReply::warn(err),
    }
}

async fn fetch_ship_url_item(client: &Client, api_url: &str, ship_id: &str) -> String {
    let url = format!("{api_url}/info/{ship_id}");
    match get_json(client, &url).await {
        Ok(data) => format_url_item_response(&data),
        Err(err) => err,
    }
}

#[cfg(test)]
mod tests {
    use ica_ext_sdk::NewMessage;
    use serde_json::json;

    use super::{
        SrAction, data_type_fmt, extract_ship_ids, format_data_size, format_info_response,
        format_last_response, format_url_item_response, parse_content, parse_message,
    };

    fn group_msg(content: &str) -> NewMessage {
        NewMessage {
            room_id: -10001,
            msg_id: "m1".into(),
            sender_id: 42,
            sender_name: "user".into(),
            role: "member".into(),
            content: content.into(),
            time_ms: 1,
            is_from_self: false,
            is_admin: false,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }
    }

    #[test]
    fn parses_sr_commands_whitespace_and_message_gates() {
        assert_eq!(
            parse_content("/sr info  123456  "),
            Some(SrAction::Info {
                ship_id: "123456".into()
            })
        );
        assert_eq!(parse_content("/sr"), Some(SrAction::Help));
        assert_eq!(parse_content("/sr help"), Some(SrAction::Help));
        assert_eq!(
            parse_content("/sr last"),
            Some(SrAction::Last { path: "data" })
        );
        assert_eq!(
            parse_content("/sr last ship"),
            Some(SrAction::Last { path: "ship" })
        );
        assert_eq!(
            parse_content("/sr last save"),
            Some(SrAction::Last { path: "save" })
        );
        assert_eq!(
            parse_content("/sr info abc"),
            Some(SrAction::UsageError("ID 必须是数字".into()))
        );

        // 私聊、自身消息和回复消息必须忽略
        let mut dm = group_msg("/sr help");
        dm.room_id = 10001;
        assert_eq!(parse_message(&dm), None);

        let mut self_msg = group_msg("/sr help");
        self_msg.is_from_self = true;
        assert_eq!(parse_message(&self_msg), None);

        let mut reply_msg = group_msg("/sr help");
        reply_msg.is_reply = true;
        assert_eq!(parse_message(&reply_msg), None);
    }

    #[test]
    fn extracts_deduplicated_ship_urls_and_formats_responses() {
        let ids = extract_ship_ids(
            "看看 http://jundroo.com/ViewShip.html?id=1323466 和 \
             http://jundroo.com/ViewShip.html?id=01323466 还有 \
             http://jundroo.com/ViewShip.html?id=abc 以及 \
             http://jundroo.com/ViewShip.html?id=998877&foo=1",
        );
        assert_eq!(ids, vec!["1323466", "998877"]);

        assert_eq!(data_type_fmt("ship"), "飞船");
        assert_eq!(data_type_fmt("save"), "存档");
        assert_eq!(data_type_fmt("custom"), "未知类型: custom");
        assert_eq!(format_data_size(512.0), "512B");
        assert_eq!(format_data_size(1024.0), "1.0KB");
        assert_eq!(format_data_size(1_234_567.0), "1.17737MB");

        let payload = json!({
            "code": 200,
            "data": {
                "save_id": 123456,
                "save_type": "ship",
                "len": 1024,
                "blake_hash": "synthetic"
            }
        });
        assert_eq!(
            format_info_response(&payload).unwrap(),
            "ID: 123456\n类型: 飞船\n数据长度: 1.0KB\nblake3 hash: synthetic"
        );
        assert_eq!(
            format_last_response("ship", &payload),
            "ID: 123456\n\n数据长度: 1.0KB\nblake3 hash: synthetic"
        );
        assert_eq!(
            format_url_item_response(&payload),
            "ID: 123456-长度: 1.0KB\nblake3 hash: synthetic"
        );
    }
}
