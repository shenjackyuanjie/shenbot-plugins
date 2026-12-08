//! 鸿蒙应用市场信息查询模块，兼容原 `hm_market.py`。

use std::sync::LazyLock;

use chrono::{DateTime, Duration as ChronoDuration, Local, NaiveDate, NaiveDateTime, TimeZone};
use ica_ext_sdk::NewMessage;
use regex::Regex;
use reqwest::Client;
use serde_json::{Map, Value, json};
use url::Url;

pub const VERSION: &str = "0.9.4";
pub const CMD_PREFIX: &str = "/hm";
pub const USER_AGENT: &str = "shenbot_hm_market/0.9.4";

pub const MARKET_PREFIX: &str = "https://appgallery.huawei.com/app/detail?id=";
pub const SUBSTANCE_PREFIX: &str = "https://appgallery.huawei.com/substance/detail?id=";
pub const GAME_PREFIX: &str = "https://game.cloud.huawei.com/gc/link/";

pub const HELP_MSG: &str = "鸿蒙应用市场信息查询 v0.9.4\n\
/hm pkg <包名>          按包名查询，可继续换行输入多个\n\
/hm id <应用ID>         按 App ID 查询，可继续换行输入多个\n\
/hm detail pkg <包名>   查看应用完整详情\n\
/hm detail id <应用ID>  按 App ID 查看完整详情\n\
/hm search <关键词>     搜索名称、包名和开发者\n\
/hm trend <包名或ID>    查看下载量历史趋势\n\
/hm top                 累计下载量排行\n\
/hm up                  近期下载增量排行\n\
/hm rating              评分排行\n\
/hm recent              最近更新排行\n\
/hm dev                 开发者应用数量排行\n\
/hm info                市场数据及同步状态\n\
/hm substance <专题ID>  查询应用市场专题\n\
\n\
多项查询示例：\n\
/hm pkg com.example.first\n\
com.example.second\n\
\n\
也可直接发送应用市场应用/专题或游戏中心链接";

static LINK_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:id=|appId=)([a-zA-Z0-9_.]+)").expect("valid link id regex"));
static APP_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?i)C\d+$").expect("valid app id regex"));
static DATE_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("valid date regex"));
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("valid whitespace regex"));
static HM_CMD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/hm(?:\s|$)").expect("valid hm cmd regex"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupMethod {
    PkgName,
    AppId,
}

impl LookupMethod {
    pub fn as_field(&self) -> &'static str {
        match self {
            Self::PkgName => "pkg_name",
            Self::AppId => "app_id",
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::PkgName => "包名",
            Self::AppId => "App ID",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HmAction {
    Help,
    LookupBatch {
        items: Vec<(String, LookupMethod)>,
        detailed: bool,
    },
    Substance(String),
    Search(String),
    Trend(String),
    Info,
    Top,
    Up,
    Rating,
    Recent,
    Developers,
}

pub fn map_sender(name: &str) -> String {
    if name == "You" {
        "shenjack".to_owned()
    } else {
        name.to_owned()
    }
}

pub fn is_app_id(identifier: &str) -> bool {
    APP_ID_RE.is_match(identifier)
}

pub fn get_id_from_link(link: &str) -> String {
    if link.is_empty() {
        return String::new();
    }
    LINK_ID_RE
        .captures(link)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_owned())
        .unwrap_or_default()
}

/// 按 `hm_market.py` 规则过滤并解析消息动作：忽略自身与回复，群聊和私聊均生效。
pub fn parse_message(msg: &NewMessage) -> Option<HmAction> {
    if msg.is_from_self || msg.is_reply {
        return None;
    }
    parse_content(&msg.content)
}

pub fn parse_content(raw_content: &str) -> Option<HmAction> {
    let content = raw_content.trim();
    if content.is_empty() {
        return None;
    }

    if content.starts_with(MARKET_PREFIX) {
        let mut items = Vec::new();
        for line in content.lines() {
            let line = line.trim();
            if line.starts_with(MARKET_PREFIX) {
                let id = get_id_from_link(line);
                if !id.is_empty() {
                    let method = if is_app_id(&id) {
                        LookupMethod::AppId
                    } else {
                        LookupMethod::PkgName
                    };
                    items.push((id, method));
                }
            }
        }
        return (!items.is_empty()).then_some(HmAction::LookupBatch {
            items,
            detailed: false,
        });
    }

    if content.starts_with(SUBSTANCE_PREFIX) {
        let substance_id = get_id_from_link(content);
        return (!substance_id.is_empty()).then_some(HmAction::Substance(substance_id));
    }

    if content.starts_with(GAME_PREFIX) {
        let game_id = get_id_from_link(content);
        return (!game_id.is_empty()).then_some(HmAction::LookupBatch {
            items: vec![(game_id, LookupMethod::AppId)],
            detailed: false,
        });
    }

    if let Some(args) = parse_command_lines(content, "/hm pkg") {
        if args.is_empty() {
            return Some(HmAction::Help);
        }
        return Some(HmAction::LookupBatch {
            items: args
                .into_iter()
                .map(|pkg| (pkg, LookupMethod::PkgName))
                .collect(),
            detailed: false,
        });
    }

    if let Some(args) = parse_command_lines(content, "/hm id") {
        if args.is_empty() {
            return Some(HmAction::Help);
        }
        return Some(HmAction::LookupBatch {
            items: args
                .into_iter()
                .map(|id| (id, LookupMethod::AppId))
                .collect(),
            detailed: false,
        });
    }

    if let Some(args) = parse_command_lines(content, "/hm detail pkg") {
        if args.len() != 1 {
            return Some(HmAction::Help);
        }
        return Some(HmAction::LookupBatch {
            items: vec![(args[0].clone(), LookupMethod::PkgName)],
            detailed: true,
        });
    }

    if let Some(args) = parse_command_lines(content, "/hm detail id") {
        if args.len() != 1 {
            return Some(HmAction::Help);
        }
        return Some(HmAction::LookupBatch {
            items: vec![(args[0].clone(), LookupMethod::AppId)],
            detailed: true,
        });
    }

    if let Some(args) = parse_command_lines(content, "/hm search") {
        let keyword = args.join(" ").trim().to_owned();
        if keyword.is_empty() {
            return Some(HmAction::Help);
        }
        return Some(HmAction::Search(keyword));
    }

    if let Some(args) = parse_command_lines(content, "/hm trend") {
        if args.len() != 1 {
            return Some(HmAction::Help);
        }
        return Some(HmAction::Trend(args[0].clone()));
    }

    if let Some(args) = parse_command_lines(content, "/hm substance") {
        if args.len() != 1 {
            return Some(HmAction::Help);
        }
        return Some(HmAction::Substance(args[0].clone()));
    }

    match content {
        "/hm info" => Some(HmAction::Info),
        "/hm top" => Some(HmAction::Top),
        "/hm up" => Some(HmAction::Up),
        "/hm rating" => Some(HmAction::Rating),
        "/hm recent" => Some(HmAction::Recent),
        "/hm dev" => Some(HmAction::Developers),
        _ if HM_CMD_RE.is_match(content) => Some(HmAction::Help),
        _ => None,
    }
}

fn parse_command_lines(content: &str, command: &str) -> Option<Vec<String>> {
    let mut lines = content.lines();
    let first_line = lines.next()?.trim();
    let rest = first_line.strip_prefix(command)?;
    if !rest.is_empty() && !rest.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    let first_arg = rest.trim();
    let mut args = Vec::new();
    if !first_arg.is_empty() {
        args.push(first_arg.to_owned());
    }
    for line in lines {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            args.push(trimmed.to_owned());
        }
    }
    Some(args)
}

/// 执行解析后的动作，返回需要按序回复的文本列表（多行查询逐条回复）。
pub async fn execute_action(
    client: &Client,
    api_url: &str,
    sender_name: &str,
    action: HmAction,
) -> Vec<String> {
    let sender = map_sender(sender_name);
    match action {
        HmAction::Help => vec![HELP_MSG.to_owned()],
        HmAction::LookupBatch { items, detailed } => {
            let mut replies = Vec::with_capacity(items.len());
            for (name, method) in items {
                tracing::debug!(name = %name, method = method.as_field(), "hm_market 查询应用");
                let text = match request_info(client, api_url, &name, &method, &sender).await {
                    Some(resp) => format_data(&resp, detailed),
                    None => format!("{} {name} 查询失败或数据为空", method.label()),
                };
                replies.push(text);
            }
            replies
        }
        HmAction::Substance(substance_id) => {
            tracing::debug!(substance_id = %substance_id, "hm_market 查询专题");
            let text = match request_substance(client, api_url, &substance_id, &sender).await {
                Some(resp) => format_substance(&resp),
                None => format!("专题 {substance_id} 查询失败或数据为空"),
            };
            vec![text]
        }
        HmAction::Search(keyword) => vec![query_search(client, api_url, &keyword).await],
        HmAction::Trend(identifier) => vec![query_trend(client, api_url, &identifier).await],
        HmAction::Info => vec![query_info(client, api_url).await],
        HmAction::Top => vec![query_top(client, api_url).await],
        HmAction::Up => vec![query_up(client, api_url).await],
        HmAction::Rating => vec![query_rating(client, api_url).await],
        HmAction::Recent => vec![query_recent(client, api_url).await],
        HmAction::Developers => vec![query_developers(client, api_url).await],
    }
}

fn percent_encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn request_api(
    client: &Client,
    api_url: &str,
    path: &str,
    method: reqwest::Method,
    params: &[(&str, &str)],
    json_body: Option<&Value>,
) -> Option<Value> {
    let raw_url = format!("{api_url}/api/v0/{}", path.trim_start_matches('/'));
    let url = match if params.is_empty() {
        Url::parse(&raw_url)
    } else {
        Url::parse_with_params(&raw_url, params)
    } {
        Ok(url) => url,
        Err(err) => {
            tracing::warn!(%err, path, "hm_market 构造请求 URL 失败");
            return None;
        }
    };

    let mut req = client.request(method, url).header("User-Agent", USER_AGENT);
    if let Some(body) = json_body {
        req = req.json(body);
    }

    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(%err, path, "hm_market 请求失败");
            return None;
        }
    };
    let resp = match resp.error_for_status() {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(%err, path, "hm_market HTTP 状态异常");
            return None;
        }
    };
    let result: Value = match resp.json().await {
        Ok(val) => val,
        Err(err) => {
            tracing::warn!(%err, path, "hm_market JSON 解析失败");
            return None;
        }
    };

    let Some(obj) = result.as_object() else {
        tracing::warn!(path, "hm_market API 返回的 JSON 不是对象");
        return None;
    };
    if obj.get("success").and_then(Value::as_bool) != Some(true) {
        tracing::warn!(path, error_data = ?obj.get("data"), "hm_market API 返回失败");
        return None;
    }
    if obj.get("data").is_none_or(Value::is_null) {
        tracing::warn!(path, "hm_market API 成功响应缺少 data");
        return None;
    }
    Some(result)
}

async fn request_info(
    client: &Client,
    api_url: &str,
    name: &str,
    method: &LookupMethod,
    sender_name: &str,
) -> Option<Value> {
    let mut body = Map::new();
    body.insert(method.as_field().to_owned(), Value::String(name.to_owned()));
    body.insert(
        "comment".to_owned(),
        json!({
            "user": sender_name,
            "platform": format!("shenbot-{VERSION}"),
        }),
    );
    request_api(
        client,
        api_url,
        "submit",
        reqwest::Method::POST,
        &[],
        Some(&Value::Object(body)),
    )
    .await
}

async fn request_substance(
    client: &Client,
    api_url: &str,
    substance_id: &str,
    sender_name: &str,
) -> Option<Value> {
    let body = json!({
        "comment": {
            "user": sender_name,
            "platform": format!("shenbot-{VERSION}"),
        }
    });
    let path = format!("submit_substance/{}", percent_encode_segment(substance_id));
    request_api(
        client,
        api_url,
        &path,
        reqwest::Method::POST,
        &[],
        Some(&body),
    )
    .await
}

async fn query_search(client: &Client, api_url: &str, keyword: &str) -> String {
    let pattern = format!("%{keyword}%");
    let body = json!({
        "or": [
            {"key": "name", "value": pattern, "op": "ilike"},
            {"key": "pkg_name", "value": pattern, "op": "ilike"},
            {"key": "developer_name", "value": pattern, "op": "ilike"},
        ]
    });
    let params = [
        ("page", "1"),
        ("page_size", "5"),
        ("detail", "true"),
        ("sort", "download_count"),
        ("desc", "true"),
    ];
    match request_api(
        client,
        api_url,
        "apps/query",
        reqwest::Method::POST,
        &params,
        Some(&body),
    )
    .await
    {
        Some(resp) => format_search_result(&resp, keyword),
        None => "搜索失败，请稍后重试".to_owned(),
    }
}

async fn resolve_pkg_name(client: &Client, api_url: &str, identifier: &str) -> Option<String> {
    if !is_app_id(identifier) {
        return Some(identifier.to_owned());
    }
    let path = format!("apps/app_id/{}", percent_encode_segment(identifier));
    let resp = request_api(
        client,
        api_url,
        &path,
        reqwest::Method::GET,
        &[("use_cache", "true")],
        None,
    )
    .await?;
    let app = extract_app(&resp)?;
    let pkg = app.get("pkg_name").filter(|v| has_value(Some(v)))?;
    Some(value_to_string(pkg))
}

async fn query_trend(client: &Client, api_url: &str, identifier: &str) -> String {
    let Some(pkg_name) = resolve_pkg_name(client, api_url, identifier).await else {
        return format!("无法通过 App ID {identifier} 找到对应包名");
    };
    let path = format!("apps/metrics/{}", percent_encode_segment(&pkg_name));
    let Some(resp) = request_api(client, api_url, &path, reqwest::Method::GET, &[], None).await
    else {
        return format!("{pkg_name} 下载趋势查询失败");
    };
    let Some(metrics) = extract_list(&resp) else {
        return format!("{pkg_name} 下载趋势数据为空");
    };
    format_trend(&pkg_name, metrics)
}

async fn query_info(client: &Client, api_url: &str) -> String {
    let (market_resp, star_resp) = tokio::join!(
        request_api(
            client,
            api_url,
            "market_info",
            reqwest::Method::GET,
            &[],
            None
        ),
        request_api(
            client,
            api_url,
            "charts/rating",
            reqwest::Method::POST,
            &[],
            None
        ),
    );
    format_info_responses(market_resp.as_ref(), star_resp.as_ref(), true)
}

async fn query_top(client: &Client, api_url: &str) -> String {
    let params = [
        ("page_size", "5"),
        ("detail", "true"),
        ("sort", "download_count"),
        ("desc", "true"),
    ];
    let exclude_params = [
        ("page_size", "5"),
        ("detail", "true"),
        ("sort", "download_count"),
        ("desc", "true"),
        ("exclude_huawei", "true"),
    ];
    let (all_resp, non_huawei_resp) = tokio::join!(
        request_api(
            client,
            api_url,
            "apps/list/1",
            reqwest::Method::GET,
            &params,
            None
        ),
        request_api(
            client,
            api_url,
            "apps/list/1",
            reqwest::Method::GET,
            &exclude_params,
            None
        ),
    );
    format_top_responses(all_resp.as_ref(), non_huawei_resp.as_ref())
}

async fn query_up(client: &Client, api_url: &str) -> String {
    let daily_params = [("days", "1"), ("limit", "5")];
    let recent_params = [
        ("days", "1"),
        ("limit", "5"),
        ("exclude_huawei", "true"),
        ("listed_days", "30"),
    ];
    let (daily_resp, recent_resp) = tokio::join!(
        request_api(
            client,
            api_url,
            "rankings/download_increase",
            reqwest::Method::GET,
            &daily_params,
            None
        ),
        request_api(
            client,
            api_url,
            "rankings/download_increase",
            reqwest::Method::GET,
            &recent_params,
            None
        ),
    );
    format_up_responses(daily_resp.as_ref(), recent_resp.as_ref())
}

async fn query_rating(client: &Client, api_url: &str) -> String {
    let resp = request_api(
        client,
        api_url,
        "rankings/ratings",
        reqwest::Method::GET,
        &[("limit", "5")],
        None,
    )
    .await;
    format_rating_response(resp.as_ref())
}

async fn query_recent(client: &Client, api_url: &str) -> String {
    let resp = request_api(
        client,
        api_url,
        "rankings/recent",
        reqwest::Method::GET,
        &[("limit", "5")],
        None,
    )
    .await;
    format_recent_response(resp.as_ref())
}

async fn query_developers(client: &Client, api_url: &str) -> String {
    let resp = request_api(
        client,
        api_url,
        "rankings/developers",
        reqwest::Method::GET,
        &[("limit", "5")],
        None,
    )
    .await;
    format_developers_response(resp.as_ref())
}

// ============================================================================
// 格式化辅助函数（与 hm_market.py 100% 行为对齐）
// ============================================================================

fn has_value(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(Value::Bool(_)) | Some(Value::Number(_)) => true,
    }
}

fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            n.as_i64().is_some_and(|i| i != 0)
                || n.as_u64().is_some_and(|u| u != 0)
                || n.as_f64().is_some_and(|f| f != 0.0)
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        other => other.to_string(),
    }
}

fn to_int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 按插件原有习惯，每四位添加一个分隔符。
pub fn format_number_str(raw: &str) -> String {
    let (sign, rest) = if let Some(stripped) = raw.strip_prefix('-') {
        ("-", stripped)
    } else if let Some(stripped) = raw.strip_prefix('+') {
        ("+", stripped)
    } else {
        ("", raw)
    };
    if rest.is_empty() {
        return sign.to_owned();
    }
    let chars: Vec<char> = rest.chars().collect();
    let mut groups: Vec<String> = Vec::new();
    let mut end = chars.len();
    while end > 0 {
        let start = end.saturating_sub(4);
        groups.push(chars[start..end].iter().collect());
        end = start;
    }
    groups.reverse();
    format!("{sign}{}", groups.join(","))
}

fn format_number_value(value: &Value) -> String {
    format_number_str(&value_to_string(value))
}

fn format_number_i64(value: i64) -> String {
    format_number_str(&value.to_string())
}

fn format_download_count(value: &Value) -> String {
    let formatted = format_number_value(value);
    if let Some(count) = to_int(Some(value))
        && count < 1000
    {
        return format!("{formatted}(假数据)");
    }
    formatted
}

fn format_download_count_i64(value: i64) -> String {
    let formatted = format_number_i64(value);
    if value < 1000 {
        format!("{formatted}(假数据)")
    } else {
        formatted
    }
}

fn format_delta(value: i64) -> String {
    if value > 0 {
        format!("+{}", format_number_i64(value))
    } else {
        format_number_i64(value)
    }
}

fn parse_timestamp_local(mut timestamp: f64) -> Option<NaiveDateTime> {
    if !timestamp.is_finite() {
        return None;
    }
    if timestamp.abs() > 100_000_000_000.0 {
        timestamp /= 1000.0;
    }
    let secs = timestamp.trunc() as i64;
    let nanos = ((timestamp.fract()) * 1_000_000_000.0).round() as i64;
    let (secs, nanos) = if nanos < 0 {
        (secs.checked_sub(1)?, (nanos + 1_000_000_000) as u32)
    } else if nanos >= 1_000_000_000 {
        (secs.checked_add(1)?, (nanos - 1_000_000_000) as u32)
    } else {
        (secs, nanos as u32)
    };
    let utc = DateTime::from_timestamp(secs, nanos)?;
    Some(Local.from_utc_datetime(&utc.naive_utc()).naive_local())
}

fn parse_datetime(value: Option<&Value>) -> Option<NaiveDateTime> {
    let val = value?;
    if !has_value(Some(val)) {
        return None;
    }
    match val {
        Value::Number(n) => parse_timestamp_local(n.as_f64()?),
        Value::String(raw) => {
            let text = raw.trim();
            if text.is_empty() {
                return None;
            }
            if text.chars().all(|c| c.is_ascii_digit()) {
                let ts = text.parse::<f64>().ok()?;
                return parse_timestamp_local(ts);
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
                return Some(dt.with_timezone(&Local).naive_local());
            }
            let normalized = text.replace(' ', "T");
            if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
                return Some(dt.with_timezone(&Local).naive_local());
            }
            for fmt in [
                "%Y-%m-%dT%H:%M:%S%.f%:z",
                "%Y-%m-%d %H:%M:%S%.f%:z",
                "%Y-%m-%dT%H:%M:%S%:z",
                "%Y-%m-%d %H:%M:%S%:z",
            ] {
                if let Ok(dt) = DateTime::parse_from_str(text, fmt) {
                    return Some(dt.with_timezone(&Local).naive_local());
                }
            }
            for fmt in [
                "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%d %H:%M:%S%.f",
                "%Y-%m-%dT%H:%M:%S",
                "%Y-%m-%d %H:%M:%S",
                "%Y-%m-%dT%H:%M",
                "%Y-%m-%d %H:%M",
            ] {
                if let Ok(dt) = NaiveDateTime::parse_from_str(text, fmt) {
                    return Some(dt);
                }
            }
            let prefix: String = text.chars().take(10).collect();
            NaiveDate::parse_from_str(&prefix, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        }
        _ => None,
    }
}

fn format_datetime(value: Option<&Value>, date_only: bool) -> String {
    let Some(val) = value else {
        return String::new();
    };
    let Some(parsed) = parse_datetime(Some(val)) else {
        return if has_value(Some(val)) {
            value_to_string(val)
        } else {
            String::new()
        };
    };
    let is_plain_date_str = val
        .as_str()
        .is_some_and(|s| DATE_ONLY_RE.is_match(s.trim()));
    if date_only || is_plain_date_str {
        parsed.format("%Y-%m-%d").to_string()
    } else {
        parsed.format("%Y-%m-%d %H:%M:%S").to_string()
    }
}

fn format_naive_datetime(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn format_size(value: Option<&Value>) -> String {
    let Some(size) = to_int(value).filter(|&s| s >= 0) else {
        return value
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_default();
    };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut amount = size as f64;
    let mut unit = UNITS[0];
    for &u in &UNITS {
        unit = u;
        if amount < 1024.0 || u == UNITS[UNITS.len() - 1] {
            break;
        }
        amount /= 1024.0;
    }
    if unit == "B" {
        format!("{size} B")
    } else {
        format!("{amount:.2} {unit}")
    }
}

fn truncate_text(value: Option<&Value>, limit: usize) -> String {
    let raw = value.map(value_to_string).unwrap_or_default();
    let normalized = WHITESPACE_RE.replace_all(&raw, " ");
    let text = normalized.trim();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(limit).collect();
    format!("{}……（已省略）", prefix.trim_end())
}

fn join_values(values: &[Option<&Value>], separator: &str) -> String {
    values
        .iter()
        .filter_map(|v| v.filter(|inner| has_value(Some(inner))))
        .map(value_to_string)
        .collect::<Vec<_>>()
        .join(separator)
}

fn format_collection(value: Option<&Value>) -> String {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| has_value(Some(item)))
            .map(value_to_string)
            .collect::<Vec<_>>()
            .join("、"),
        Some(other) if has_value(Some(other)) => value_to_string(other),
        _ => String::new(),
    }
}

fn format_device_codes(value: Option<&Value>) -> String {
    let Some(val) = value else {
        return String::new();
    };
    let device_name = |code: &str| -> &'static str {
        match code {
            "0" => "手机",
            "3" => "智慧屏",
            "4" => "平板",
            "7" => "智能手表",
            "9" => "运动手表",
            "15" => "电脑",
            _ => "未知",
        }
    };
    let items: Vec<&Value> = match val {
        Value::Array(arr) => arr.iter().collect(),
        single => vec![single],
    };
    items
        .into_iter()
        .filter(|code| has_value(Some(code)))
        .map(|code| {
            let code_str = value_to_string(code);
            format!("{}({code_str})", device_name(&code_str))
        })
        .collect::<Vec<_>>()
        .join("、")
}

fn format_timedelta_secs(secs: i64) -> String {
    let negative = secs < 0;
    let abs = secs.unsigned_abs();
    let days = abs / 86_400;
    let rem = abs % 86_400;
    let hours = rem / 3_600;
    let minutes = (rem % 3_600) / 60;
    let seconds = rem % 60;
    let prefix = if negative { "-" } else { "" };
    if days == 0 {
        format!("{prefix}{hours}:{minutes:02}:{seconds:02}")
    } else if days == 1 {
        format!("{prefix}1 day, {hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{prefix}{days} days, {hours}:{minutes:02}:{seconds:02}")
    }
}

fn extract_app(response: &Value) -> Option<&Map<String, Value>> {
    let payload = response.get("data")?.as_object()?;
    if let Some(full_info) = payload.get("full_info").and_then(Value::as_object) {
        return Some(full_info);
    }
    if has_value(payload.get("pkg_name")) || has_value(payload.get("app_id")) {
        return Some(payload);
    }
    None
}

fn extract_list(response: &Value) -> Option<&[Value]> {
    let payload = response.get("data")?;
    if let Some(arr) = payload.as_array() {
        return Some(arr);
    }
    payload
        .as_object()
        .and_then(|obj| obj.get("data"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
}

fn refresh_status(payload: &Map<String, Value>) -> String {
    if payload.get("new_app").is_some_and(json_truthy) {
        return "新应用".to_owned();
    }
    let mut updates = Vec::new();
    if payload.get("new_info").is_some_and(json_truthy) {
        updates.push("应用信息");
    }
    if payload.get("new_metric").is_some_and(json_truthy) {
        updates.push("下载数据");
    }
    if payload.get("new_rating").is_some_and(json_truthy) {
        updates.push("评分数据");
    }
    if !updates.is_empty() {
        return format!("已刷新{}", updates.join("、"));
    }
    if payload.get("cached").is_some_and(json_truthy) {
        return "缓存数据".to_owned();
    }
    "应用信息无更新".to_owned()
}

fn format_summary_lines(response: &Value, app: &Map<String, Value>) -> Vec<String> {
    let empty_payload = Map::new();
    let payload = response
        .get("data")
        .and_then(Value::as_object)
        .unwrap_or(&empty_payload);
    let mut lines = vec![format!("刷新状态: {}", refresh_status(payload))];

    let name_version = join_values(&[app.get("name"), app.get("version")], " ");
    if !name_version.is_empty() {
        lines.push(format!("名称/版本: {name_version}"));
    }

    let mut category_parts = Vec::new();
    let category = join_values(
        &[
            app.get("kind_name"),
            app.get("kind_type_name"),
            app.get("tag_name"),
        ],
        " / ",
    );
    if !category.is_empty() {
        category_parts.push(format!("分类: {category}"));
    }
    let devices = format_device_codes(app.get("main_device_codes"));
    if !devices.is_empty() {
        category_parts.push(format!("终端类型: {devices}"));
    }
    if !category_parts.is_empty() {
        lines.push(category_parts.join(" | "));
    }

    let mut identifiers = Vec::new();
    if let Some(pkg) = app.get("pkg_name").filter(|v| has_value(Some(v))) {
        identifiers.push(format!("包名: {}", value_to_string(pkg)));
    }
    if let Some(app_id) = app.get("app_id").filter(|v| has_value(Some(v))) {
        identifiers.push(format!("App ID: {}", value_to_string(app_id)));
    }
    if !identifiers.is_empty() {
        lines.push(identifiers.join(" | "));
    }

    if let Some(dev) = app.get("developer_name").filter(|v| has_value(Some(v))) {
        lines.push(format!("开发者: {}", value_to_string(dev)));
    }
    if let Some(dl) = app.get("download_count").filter(|v| has_value(Some(v))) {
        lines.push(format!("下载量: {}", format_download_count(dl)));
    }

    let mut ratings = Vec::new();
    if let Some(score) = app.get("info_score").filter(|v| has_value(Some(v))) {
        let mut info_rating = format!("信息评分: {}", value_to_string(score));
        if let Some(cnt) = app.get("info_rate_count").filter(|v| has_value(Some(v))) {
            info_rating.push_str(&format!("（{} 人）", format_number_value(cnt)));
        }
        ratings.push(info_rating);
    }
    if let Some(avg) = app.get("average_rating").filter(|v| has_value(Some(v))) {
        let mut card_rating = format!("显示评分: {}", value_to_string(avg));
        if let Some(cnt) = app
            .get("total_star_rating_count")
            .filter(|v| has_value(Some(v)))
        {
            card_rating.push_str(&format!("（{} 人）", format_number_value(cnt)));
        }
        ratings.push(card_rating);
    }
    if !ratings.is_empty() {
        lines.push(ratings.join(" | "));
    }

    if has_value(app.get("size_bytes")) {
        lines.push(format!("大小: {}", format_size(app.get("size_bytes"))));
    }

    let mut sdk_values = Vec::new();
    if let Some(v) = app.get("target_sdk").filter(|v| has_value(Some(v))) {
        sdk_values.push(format!("目标 SDK {}", value_to_string(v)));
    }
    if let Some(v) = app.get("minsdk").filter(|v| has_value(Some(v))) {
        sdk_values.push(format!("最低 SDK {}", value_to_string(v)));
    }
    if !sdk_values.is_empty() {
        lines.push(format!("SDK: {}", sdk_values.join(" | ")));
    }

    if has_value(app.get("release_date")) {
        lines.push(format!(
            "更新时间: {}",
            format_datetime(app.get("release_date"), false)
        ));
    }

    lines
}

pub fn format_data(response: &Value, detailed: bool) -> String {
    let Some(app) = extract_app(response) else {
        return "应用数据为空".to_owned();
    };

    let mut lines = format_summary_lines(response, app);
    if !detailed {
        return lines.join("\n");
    }

    lines.push(String::new());
    lines.push("详细信息".to_owned());
    if let Some(supplier) = app.get("supplier").filter(|v| has_value(Some(v))) {
        lines.push(format!("供应商: {}", value_to_string(supplier)));
    }

    let mut commercial = Vec::new();
    if let Some(price) = app.get("price").filter(|v| has_value(Some(v))) {
        commercial.push(format!("价格 {}", value_to_string(price)));
    }
    if let Some(tariff) = app.get("tariff_type").filter(|v| has_value(Some(v))) {
        commercial.push(format!("资费 {}", value_to_string(tariff)));
    }
    if let Some(iap) = app.get("iap").filter(|v| !v.is_null()) {
        commercial.push(format!(
            "IAP {}",
            if json_truthy(iap) { "是" } else { "否" }
        ));
    }
    if let Some(hms) = app.get("hms").filter(|v| !v.is_null()) {
        commercial.push(format!(
            "HMS {}",
            if json_truthy(hms) { "是" } else { "否" }
        ));
    }
    if !commercial.is_empty() {
        lines.push(format!("商业信息: {}", commercial.join(" | ")));
    }

    let mut sdk_details = Vec::new();
    if let Some(v) = app
        .get("compile_sdk_version")
        .filter(|v| has_value(Some(v)))
    {
        sdk_details.push(format!("编译 SDK {}", value_to_string(v)));
    }
    if let Some(v) = app.get("min_hmos_api_level").filter(|v| has_value(Some(v))) {
        sdk_details.push(format!("最低 HarmonyOS API {}", value_to_string(v)));
    }
    if let Some(v) = app.get("api_release_type").filter(|v| has_value(Some(v))) {
        sdk_details.push(format!("API 类型 {}", value_to_string(v)));
    }
    if !sdk_details.is_empty() {
        lines.push(format!("编译/API: {}", sdk_details.join(" | ")));
    }

    if let Some(v) = app.get("version_code").filter(|v| has_value(Some(v))) {
        lines.push(format!("版本代码: {}", value_to_string(v)));
    }
    if has_value(app.get("main_device_codes")) {
        lines.push(format!(
            "支持设备: {}",
            format_device_codes(app.get("main_device_codes"))
        ));
    }
    if has_value(app.get("release_countries")) {
        lines.push(format!(
            "发布地区: {}",
            format_collection(app.get("release_countries"))
        ));
    }

    for (label, key) in [
        ("上架时间", "listed_at"),
        ("应用采集时间", "created_at"),
        ("指标采集时间", "metrics_created_at"),
        ("评分采集时间", "rating_created_at"),
        ("数据更新时间", "updated_at"),
    ] {
        if has_value(app.get(key)) {
            lines.push(format!("{label}: {}", format_datetime(app.get(key), false)));
        }
    }

    let star_keys = [
        "star_1_rating_count",
        "star_2_rating_count",
        "star_3_rating_count",
        "star_4_rating_count",
        "star_5_rating_count",
    ];
    let star_parts: Vec<String> = star_keys
        .iter()
        .enumerate()
        .filter_map(|(idx, key)| {
            let val = app.get(*key).filter(|v| has_value(Some(v)))?;
            Some(format!("{}★ {}", idx + 1, format_number_value(val)))
        })
        .collect();
    if !star_parts.is_empty() {
        lines.push(format!("星级分布: {}", star_parts.join(" / ")));
    }

    let mut record_values = Vec::new();
    for key in [
        "title",
        "app_recordal_info",
        "recordal_entity_title",
        "recordal_entity_name",
    ] {
        if let Some(val) = app.get(key).filter(|v| has_value(Some(v))) {
            record_values.push(value_to_string(val));
        }
    }
    if !record_values.is_empty() {
        lines.push(format!("备案信息: {}", record_values.join(" | ")));
    }
    if let Some(url) = app.get("privacy_url").filter(|v| has_value(Some(v))) {
        lines.push(format!("隐私链接: {}", value_to_string(url)));
    }
    if has_value(app.get("brief_desc")) {
        lines.push(format!(
            "简介: {}",
            truncate_text(app.get("brief_desc"), 300)
        ));
    }

    let mut update_texts = Vec::new();
    if let Some(val) = app.get("new_features").filter(|v| has_value(Some(v))) {
        update_texts.push(value_to_string(val));
    }
    if let Some(val) = app.get("upgrade_msg").filter(|v| has_value(Some(v))) {
        let text = value_to_string(val);
        if !update_texts.contains(&text) {
            update_texts.push(text);
        }
    }
    if !update_texts.is_empty() {
        let combined = Value::String(update_texts.join(" "));
        lines.push(format!("更新说明: {}", truncate_text(Some(&combined), 300)));
    }

    lines.join("\n")
}

pub fn format_substance(response: &Value) -> String {
    let Some(payload) = response.get("data").and_then(Value::as_object) else {
        return "专题数据为空".to_owned();
    };
    let Some(substance) = payload.get("data").and_then(Value::as_object) else {
        return "专题数据为空".to_owned();
    };

    let mut lines = Vec::new();
    if payload.get("is_new").is_some_and(json_truthy) {
        lines.push("新专题！".to_owned());
    }
    if let Some(total) = response.get("total").filter(|v| has_value(Some(v))) {
        lines.push(format!("获取到专题，共 {} 个应用", value_to_string(total)));
    }
    let title = join_values(&[substance.get("title"), substance.get("subtitle")], " - ");
    if !title.is_empty() {
        lines.push(title);
    }
    if let Some(name) = substance.get("name").filter(|v| has_value(Some(v))) {
        lines.push(value_to_string(name));
    }
    if let Some(id) = substance.get("id").filter(|v| has_value(Some(v))) {
        lines.push(format!("专题 ID: {}", value_to_string(id)));
    }
    if lines.is_empty() {
        "专题数据为空".to_owned()
    } else {
        lines.join("\n")
    }
}

pub fn format_search_result(response: &Value, keyword: &str) -> String {
    let Some(apps) = extract_list(response) else {
        return format!("未找到与“{keyword}”匹配的应用");
    };
    if apps.is_empty() {
        return format!("未找到与“{keyword}”匹配的应用");
    }

    let nested_total = response
        .get("data")
        .and_then(Value::as_object)
        .and_then(|obj| obj.get("total_count"));
    let total_val = response
        .get("total")
        .filter(|v| has_value(Some(v)))
        .or_else(|| nested_total.filter(|v| has_value(Some(v))));
    let fallback_total = Value::from(apps.len() as u64);
    let total = total_val.unwrap_or(&fallback_total);

    if apps.len() == 1 && to_int(Some(total)) == Some(1) && apps[0].is_object() {
        // 搜索已返回完整应用数据，复用单应用摘要，无需再次请求刷新。
        let synthetic = json!({
            "data": {
                "full_info": apps[0],
                "cached": true
            }
        });
        return format_data(&synthetic, false);
    }

    let mut lines = vec![format!(
        "搜索“{keyword}”：共匹配 {} 项，显示前 {} 项",
        format_number_value(total),
        apps.len()
    )];
    for (idx, raw_app) in apps.iter().enumerate() {
        let empty = Map::new();
        let app = raw_app.as_object().unwrap_or(&empty);
        let name = app
            .get("name")
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_else(|| "未知应用".to_owned());
        lines.push(format!("({}) {name}", idx + 1));
        if let Some(dev) = app.get("developer_name").filter(|v| has_value(Some(v))) {
            lines.push(format!("开发者: {}", value_to_string(dev)));
        }
        let mut identifiers = Vec::new();
        if let Some(pkg) = app.get("pkg_name").filter(|v| has_value(Some(v))) {
            identifiers.push(format!("包名 {}", value_to_string(pkg)));
        }
        if let Some(app_id) = app.get("app_id").filter(|v| has_value(Some(v))) {
            identifiers.push(format!("App ID {}", value_to_string(app_id)));
        }
        if !identifiers.is_empty() {
            lines.push(identifiers.join(" | "));
        }
        let mut metrics = Vec::new();
        if let Some(dl) = app.get("download_count").filter(|v| has_value(Some(v))) {
            metrics.push(format!("下载量 {}", format_download_count(dl)));
        }
        let rating = app
            .get("average_rating")
            .filter(|v| has_value(Some(v)))
            .or_else(|| app.get("info_score").filter(|v| has_value(Some(v))));
        if let Some(r) = rating {
            metrics.push(format!("评分 {}", value_to_string(r)));
        }
        if !metrics.is_empty() {
            lines.push(metrics.join(" | "));
        }
    }
    if to_int(Some(total)).unwrap_or(0) > apps.len() as i64 {
        lines.push("还有更多匹配结果，请补充应用名、包名或开发者关键词缩小范围".to_owned());
    }
    lines.join("\n")
}

fn find_baseline(
    metrics: &[(NaiveDateTime, i64)],
    latest_time: NaiveDateTime,
    days: i64,
) -> Option<(NaiveDateTime, i64)> {
    let cutoff = latest_time - ChronoDuration::days(days);
    metrics.iter().copied().rfind(|(t, _)| *t <= cutoff)
}

pub fn format_trend(pkg_name: &str, metrics_data: &[Value]) -> String {
    let mut metrics: Vec<(NaiveDateTime, i64)> = metrics_data
        .iter()
        .filter_map(|raw| {
            let obj = raw.as_object()?;
            let created_at = parse_datetime(obj.get("created_at"))?;
            let download_count = to_int(obj.get("download_count"))?;
            Some((created_at, download_count))
        })
        .collect();
    metrics.sort_by_key(|(t, _)| *t);

    if metrics.is_empty() {
        return format!("{pkg_name} 暂无下载量历史记录");
    }

    let (latest_time, latest_count) = metrics[metrics.len() - 1];
    let mut lines = vec![
        format!("{pkg_name} 下载趋势"),
        format!(
            "最新下载量: {}（{}）",
            format_download_count_i64(latest_count),
            format_naive_datetime(latest_time)
        ),
    ];

    if metrics.len() >= 2 {
        let (prev_time, prev_count) = metrics[metrics.len() - 2];
        lines.push(format!(
            "较上一快照: {}（{}）",
            format_delta(latest_count - prev_count),
            format_naive_datetime(prev_time)
        ));
    } else {
        lines.push("较上一快照: 数据不足".to_owned());
    }

    for days in [7, 30] {
        if let Some((base_time, base_count)) = find_baseline(&metrics, latest_time, days) {
            lines.push(format!(
                "近 {days} 天变化: {}（基线 {}）",
                format_delta(latest_count - base_count),
                format_naive_datetime(base_time)
            ));
        } else {
            lines.push(format!("近 {days} 天变化: 数据不足"));
        }
    }

    let first_time = metrics[0].0;
    lines.push(format!(
        "历史覆盖: {} 至 {}，共 {} 条",
        format_naive_datetime(first_time),
        format_naive_datetime(latest_time),
        metrics.len()
    ));
    lines.join("\n")
}

pub fn format_info_responses(
    market_response: Option<&Value>,
    star_response: Option<&Value>,
    show_sync: bool,
) -> String {
    let (Some(market_resp), Some(star_resp)) = (market_response, star_response) else {
        return "获取应用市场数据失败或数据为空".to_owned();
    };
    let (Some(market_data), Some(star_data)) = (
        market_resp.get("data").and_then(Value::as_object),
        star_resp.get("data").and_then(Value::as_object),
    ) else {
        return "获取应用市场数据失败或数据为空".to_owned();
    };

    let crate_version = market_data
        .get("crate_version")
        .filter(|v| !v.is_null())
        .map(value_to_string)
        .unwrap_or_else(|| "未知版本".to_owned());
    let mut lines = vec![format!("鸿蒙应用市场数据-{crate_version}")];

    if let Some(app_count) = market_data.get("app_count").and_then(Value::as_object) {
        let total = to_int(app_count.get("total")).unwrap_or(0);
        let apps = to_int(app_count.get("apps")).unwrap_or(0);
        let atomic = to_int(app_count.get("atomic_services")).unwrap_or(0);
        lines.push(format!(
            "应用/元服务: {total}，应用: {apps}，元服务: {atomic}"
        ));
    }
    let substance_count = to_int(market_data.get("substance_count")).unwrap_or(0);
    let developer_count = to_int(market_data.get("developer_count")).unwrap_or(0);
    lines.push(format!(
        "已知专题数量: {substance_count}，已知开发者数量: {developer_count}"
    ));

    if show_sync
        && let Some(sync_status) = market_data.get("sync_status").and_then(Value::as_object)
    {
        lines.push("同步状态".to_owned());
        let elapsed_secs = sync_status
            .get("elapsed_time")
            .and_then(Value::as_object)
            .and_then(|o| to_int(o.get("secs")))
            .unwrap_or(0);
        let cost_time = format_timedelta_secs(elapsed_secs);
        let progress = sync_status.get("progress").and_then(Value::as_array);
        if sync_status.get("is_syncing_all").is_some_and(json_truthy)
            && let Some(prog) = progress
            && prog.len() >= 2
        {
            let current = prog[0].as_f64().unwrap_or(0.0);
            let total = prog[1].as_f64().unwrap_or(0.0);
            let percentage = if total != 0.0 {
                current / total * 100.0
            } else {
                0.0
            };
            lines.push(format!(
                "同步中 {}/{}（{percentage:.2}%）",
                value_to_string(&prog[0]),
                value_to_string(&prog[1])
            ));
            let estimated_secs = sync_status
                .get("estimated_total_time")
                .and_then(Value::as_object)
                .and_then(|o| to_int(o.get("secs")))
                .unwrap_or(0);
            lines.push(format!(
                "已经用时: {cost_time}，预计总时间: {}",
                format_timedelta_secs(estimated_secs)
            ));
        } else {
            let countdown_secs = sync_status
                .get("next_sync_countdown")
                .and_then(Value::as_object)
                .and_then(|o| to_int(o.get("secs")))
                .unwrap_or(0);
            lines.push(format!("上次同步用时: {cost_time}"));
            lines.push(format!(
                "下次同步倒计时: {}",
                format_timedelta_secs(countdown_secs)
            ));
        }
        lines.push(format!(
            "处理/插入/失败/跳过: {}/{}/{}/{}",
            to_int(sync_status.get("total_processed")).unwrap_or(0),
            to_int(sync_status.get("total_inserted")).unwrap_or(0),
            to_int(sync_status.get("total_failed")).unwrap_or(0),
            to_int(sync_status.get("total_skipped")).unwrap_or(0),
        ));
    }

    lines.push(format!(
        "应用评分计数: 无评分 {} | 1-2 分 {} | 2-3 分 {} | 3-4 分 {} | 4-5 分 {}",
        to_int(star_data.get("star_1")).unwrap_or(0),
        to_int(star_data.get("star_2")).unwrap_or(0),
        to_int(star_data.get("star_3")).unwrap_or(0),
        to_int(star_data.get("star_4")).unwrap_or(0),
        to_int(star_data.get("star_5")).unwrap_or(0),
    ));
    lines.join("\n")
}

fn format_top_group(title: &str, apps: &[Value]) -> Vec<String> {
    let mut lines = vec![title.to_owned()];
    for (idx, raw_app) in apps.iter().enumerate() {
        let empty = Map::new();
        let app = raw_app.as_object().unwrap_or(&empty);
        let name = app
            .get("name")
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_else(|| "未知应用".to_owned());
        let mut line = format!("({}) {name}", idx + 1);
        if let Some(dl) = app.get("download_count").filter(|v| has_value(Some(v))) {
            line.push_str(&format!(" · {} 下载", format_download_count(dl)));
        }
        lines.push(line);

        let mut details = Vec::new();
        let category = join_values(
            &[
                app.get("kind_name"),
                app.get("kind_type_name"),
                app.get("tag_name"),
            ],
            " / ",
        );
        if !category.is_empty() {
            details.push(category);
        }
        if let Some(pkg) = app.get("pkg_name").filter(|v| has_value(Some(v))) {
            details.push(value_to_string(pkg));
        }
        if !details.is_empty() {
            lines.push(details.join(" | "));
        }
    }
    lines
}

pub fn format_top_responses(
    all_response: Option<&Value>,
    non_huawei_response: Option<&Value>,
) -> String {
    let mut lines = Vec::new();
    for (title, response) in [
        ("全部应用下载量前 5", all_response),
        ("排除华为应用下载量前 5", non_huawei_response),
    ] {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        let Some(resp) = response else {
            lines.push(format!("{title}：查询失败，请稍后重试"));
            continue;
        };
        let Some(apps) = extract_list(resp).filter(|list| !list.is_empty()) else {
            lines.push(format!("{title}：暂无数据"));
            continue;
        };
        let limit = apps.len().min(5);
        lines.extend(format_top_group(title, &apps[..limit]));
    }
    lines.join("\n")
}

fn format_up_group(title: &str, apps: &[Value]) -> Vec<String> {
    let empty = Map::new();
    let first = apps.first().and_then(Value::as_object).unwrap_or(&empty);
    let current_date = format_datetime(first.get("current_period_date"), true);
    let prior_date = format_datetime(first.get("prior_period_date"), true);
    let period = if !current_date.is_empty() && !prior_date.is_empty() {
        format!("（{prior_date} → {current_date}）")
    } else {
        String::new()
    };
    let mut lines = vec![format!("{title}{period}")];
    for (idx, raw_app) in apps.iter().enumerate() {
        let app = raw_app.as_object().unwrap_or(&empty);
        let name = app
            .get("name")
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_else(|| "未知应用".to_owned());
        let increment = to_int(app.get("download_increment")).unwrap_or(0);
        lines.push(format!(
            "({}) {name} · {}",
            idx + 1,
            format_delta(increment)
        ));

        let mut details = Vec::new();
        if let (Some(prior), Some(current)) = (
            app.get("prior_download_count")
                .filter(|v| has_value(Some(v))),
            app.get("current_download_count")
                .filter(|v| has_value(Some(v))),
        ) {
            details.push(format!(
                "{} → {}",
                format_download_count(prior),
                format_download_count(current)
            ));
        }
        if let Some(pkg) = app.get("pkg_name").filter(|v| has_value(Some(v))) {
            details.push(value_to_string(pkg));
        }
        if !details.is_empty() {
            lines.push(details.join(" | "));
        }
    }
    lines
}

pub fn format_up_responses(
    daily_response: Option<&Value>,
    recent_response: Option<&Value>,
) -> String {
    let mut lines = Vec::new();
    for (title, response) in [
        ("最近一天下载增量前 5", daily_response),
        (
            "近 30 天上架且排除华为应用的最近一天增量前 5",
            recent_response,
        ),
    ] {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        let Some(resp) = response else {
            lines.push(format!("{title}：查询失败，请稍后重试"));
            continue;
        };
        let Some(apps) = extract_list(resp).filter(|list| !list.is_empty()) else {
            lines.push(format!("{title}：暂无数据"));
            continue;
        };
        let limit = apps.len().min(5);
        lines.extend(format_up_group(title, &apps[..limit]));
    }
    lines.join("\n")
}

pub fn format_rating_response(response: Option<&Value>) -> String {
    let Some(resp) = response else {
        return "评分排行查询失败，请稍后重试".to_owned();
    };
    let Some(apps) = extract_list(resp).filter(|list| !list.is_empty()) else {
        return "评分排行暂无数据".to_owned();
    };
    let mut lines = vec!["评分排行前 5".to_owned()];
    let empty = Map::new();
    for (idx, raw_app) in apps.iter().take(5).enumerate() {
        let app = raw_app.as_object().unwrap_or(&empty);
        let name = app
            .get("name")
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_else(|| "未知应用".to_owned());
        let rating = app
            .get("average_rating")
            .filter(|v| !v.is_null())
            .map(value_to_string)
            .unwrap_or_else(|| "暂无".to_owned());
        lines.push(format!("({}) {name} · 评分 {rating}", idx + 1));

        let mut details = Vec::new();
        if let Some(cnt) = app
            .get("total_star_rating_count")
            .filter(|v| has_value(Some(v)))
        {
            details.push(format!("{} 人评分", format_number_value(cnt)));
        }
        if let Some(dl) = app.get("download_count").filter(|v| has_value(Some(v))) {
            details.push(format!("{} 下载", format_download_count(dl)));
        }
        if let Some(pkg) = app.get("pkg_name").filter(|v| has_value(Some(v))) {
            details.push(value_to_string(pkg));
        }
        if !details.is_empty() {
            lines.push(details.join(" | "));
        }
    }
    lines.join("\n")
}

pub fn format_recent_response(response: Option<&Value>) -> String {
    let Some(resp) = response else {
        return "最近更新排行查询失败，请稍后重试".to_owned();
    };
    let Some(apps) = extract_list(resp).filter(|list| !list.is_empty()) else {
        return "最近更新排行暂无数据".to_owned();
    };
    let mut lines = vec!["最近更新应用前 5".to_owned()];
    let empty = Map::new();
    for (idx, raw_app) in apps.iter().take(5).enumerate() {
        let app = raw_app.as_object().unwrap_or(&empty);
        let name = app
            .get("name")
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_else(|| "未知应用".to_owned());
        let version = app
            .get("version")
            .filter(|v| has_value(Some(v)))
            .map(|v| format!(" [{}]", value_to_string(v)))
            .unwrap_or_default();
        lines.push(format!("({}) {name}{version}", idx + 1));

        let mut details = Vec::new();
        if has_value(app.get("release_date")) {
            details.push(format_datetime(app.get("release_date"), false));
        }
        if let Some(pkg) = app.get("pkg_name").filter(|v| has_value(Some(v))) {
            details.push(value_to_string(pkg));
        }
        if !details.is_empty() {
            lines.push(details.join(" | "));
        }
    }
    lines.join("\n")
}

pub fn format_developers_response(response: Option<&Value>) -> String {
    let Some(resp) = response else {
        return "开发者排行查询失败，请稍后重试".to_owned();
    };
    let Some(developers) = extract_list(resp).filter(|list| !list.is_empty()) else {
        return "开发者排行暂无数据".to_owned();
    };
    let mut lines = vec!["应用数量最多的开发者前 5".to_owned()];
    for (idx, raw_dev) in developers.iter().take(5).enumerate() {
        let (dev_id, dev_name, app_count) = if let Some(arr) = raw_dev.as_array()
            && arr.len() >= 3
        {
            (Some(&arr[0]), Some(&arr[1]), Some(&arr[2]))
        } else if let Some(obj) = raw_dev.as_object() {
            (
                obj.get("dev_id"),
                obj.get("developer_name"),
                obj.get("app_count"),
            )
        } else {
            continue;
        };
        let name = dev_name
            .filter(|v| has_value(Some(v)))
            .map(value_to_string)
            .unwrap_or_else(|| "未知开发者".to_owned());
        let count = app_count
            .filter(|v| has_value(Some(v)))
            .map(format_number_value)
            .unwrap_or_else(|| "0".to_owned());
        lines.push(format!("({}) {name} · {count} 个应用", idx + 1));
        if let Some(id) = dev_id.filter(|v| has_value(Some(v))) {
            lines.push(format!("开发者 ID: {}", value_to_string(id)));
        }
    }
    if lines.len() == 1 {
        return "开发者排行暂无可用数据".to_owned();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        GAME_PREFIX, HmAction, LookupMethod, MARKET_PREFIX, SUBSTANCE_PREFIX, format_data,
        format_developers_response, format_info_responses, format_number_str, format_search_result,
        format_top_responses, format_trend, format_up_responses, parse_content,
    };

    #[test]
    fn parses_links_and_multiline_commands() {
        // 应用市场链接按 C+数字 vs 包名自动选择查询方式，并支持多行
        let multi_link = format!(
            "{MARKET_PREFIX}C123456\n{MARKET_PREFIX}c987654\n{MARKET_PREFIX}com.example.app\n{MARKET_PREFIX}C123.example"
        );
        assert_eq!(
            parse_content(&multi_link),
            Some(HmAction::LookupBatch {
                items: vec![
                    ("C123456".into(), LookupMethod::AppId),
                    ("c987654".into(), LookupMethod::AppId),
                    ("com.example.app".into(), LookupMethod::PkgName),
                    ("C123.example".into(), LookupMethod::PkgName),
                ],
                detailed: false,
            })
        );

        assert_eq!(
            parse_content(&format!("{SUBSTANCE_PREFIX}sub_01")),
            Some(HmAction::Substance("sub_01".into()))
        );
        assert_eq!(
            parse_content(&format!("{GAME_PREFIX}open?appId=C55555")),
            Some(HmAction::LookupBatch {
                items: vec![("C55555".into(), LookupMethod::AppId)],
                detailed: false,
            })
        );

        assert_eq!(
            parse_content("/hm pkg com.example.first\ncom.example.second"),
            Some(HmAction::LookupBatch {
                items: vec![
                    ("com.example.first".into(), LookupMethod::PkgName),
                    ("com.example.second".into(), LookupMethod::PkgName),
                ],
                detailed: false,
            })
        );
        assert_eq!(
            parse_content("/hm detail id C123456"),
            Some(HmAction::LookupBatch {
                items: vec![("C123456".into(), LookupMethod::AppId)],
                detailed: true,
            })
        );
        assert_eq!(
            parse_content("/hm search 鸿蒙\n工具"),
            Some(HmAction::Search("鸿蒙 工具".into()))
        );
        assert_eq!(parse_content("/hm"), Some(HmAction::Help));
        assert_eq!(parse_content("/hm help"), Some(HmAction::Help));
        assert_eq!(parse_content("/hmfoo"), None);
    }

    #[test]
    fn formats_detail_search_trend_info_and_rankings() {
        assert_eq!(format_number_str("123456789"), "1,2345,6789");

        let app = json!({
            "name": "测试应用",
            "version": "1.2.3",
            "pkg_name": "com.example.test",
            "app_id": "C123456",
            "developer_name": "测试开发者",
            "main_device_codes": [0, 4],
            "download_count": 12345,
            "size_bytes": 1_048_576,
            "target_sdk": 12,
            "release_date": "2026-10-22",
            "iap": true,
            "hms": false,
            "star_5_rating_count": 20000
        });

        // 详情格式化
        let detail = format_data(&json!({"data": {"full_info": app, "new_info": true}}), true);
        assert!(detail.contains("刷新状态: 已刷新应用信息"));
        assert!(detail.contains("终端类型: 手机(0)、平板(4)"));
        assert!(detail.contains("下载量: 1,2345"));
        assert!(detail.contains("大小: 1.00 MB"));
        assert!(detail.contains("商业信息: IAP 是 | HMS 否"));
        assert!(detail.contains("星级分布: 5★ 2,0000"));

        // 搜索单条命中复用单应用摘要
        let single_search = format_search_result(&json!({"data": [app], "total": 1}), "测试");
        assert!(single_search.contains("刷新状态: 缓存数据"));
        assert!(single_search.contains("包名: com.example.test"));

        // 下载趋势计算上一快照与 7/30 天基线
        let trend = format_trend(
            "com.example.test",
            &[
                json!({"created_at": "2026-09-01 00:00:00", "download_count": 1000}),
                json!({"created_at": "2026-10-01 00:00:00", "download_count": 5000}),
                json!({"created_at": "2026-10-10 00:00:00", "download_count": 8000}),
                json!({"created_at": "2026-10-11 00:00:00", "download_count": 10000}),
            ],
        );
        assert!(trend.contains("最新下载量: 1,0000（2026-10-11 00:00:00）"));
        assert!(trend.contains("较上一快照: +2000（2026-10-10 00:00:00）"));
        assert!(trend.contains("近 7 天变化: +5000（基线 2026-10-01 00:00:00）"));
        assert!(trend.contains("近 30 天变化: +9000（基线 2026-09-01 00:00:00）"));

        // 榜单两组中一组失败时保留成功组
        let good = json!({"data": [{"name": "可用应用", "download_count": 10000}]});
        let top = format_top_responses(Some(&good), None);
        assert!(top.contains("可用应用"));
        assert!(top.contains("排除华为应用下载量前 5：查询失败，请稍后重试"));

        let up = format_up_responses(
            Some(&json!({"data": [{
                "name": "增量应用",
                "download_increment": 500,
                "prior_download_count": 900,
                "current_download_count": 1400,
                "prior_period_date": "2026-10-10",
                "current_period_date": "2026-10-11"
            }]})),
            None,
        );
        assert!(up.contains("最近一天下载增量前 5（2026-10-10 → 2026-10-11）"));
        assert!(up.contains("900(假数据) → 1400"));
        assert!(up.contains("查询失败，请稍后重试"));

        // 开发者排行兼容数组与对象两种格式
        let devs = format_developers_response(Some(&json!({
            "data": [["d1", "开发者甲", 12345], {"dev_id": "d2", "developer_name": "开发者乙", "app_count": 50}]
        })));
        assert!(devs.contains("(1) 开发者甲 · 1,2345 个应用"));
        assert!(devs.contains("(2) 开发者乙 · 50 个应用"));

        // 市场总览与同步状态
        let info = format_info_responses(
            Some(&json!({
                "data": {
                    "crate_version": "1.0.0",
                    "app_count": {"total": 10, "apps": 8, "atomic_services": 2},
                    "substance_count": 3,
                    "developer_count": 4,
                    "sync_status": {
                        "is_syncing_all": true,
                        "progress": [5, 10],
                        "elapsed_time": {"secs": 65},
                        "estimated_total_time": {"secs": 130},
                        "total_processed": 5,
                        "total_inserted": 2,
                        "total_failed": 1,
                        "total_skipped": 2
                    }
                }
            })),
            Some(
                &json!({"data": {"star_1": 1, "star_2": 2, "star_3": 3, "star_4": 4, "star_5": 5}}),
            ),
            true,
        );
        assert!(info.contains("同步中 5/10（50.00%）"));
        assert!(info.contains("已经用时: 0:01:05，预计总时间: 0:02:10"));
    }

    #[tokio::test]
    async fn executes_http_submit_and_search_with_user_agent_and_sender_mapping() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let mut captured = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let resp_body = if req.starts_with("POST /api/v0/submit ") {
                    json!({
                        "success": true,
                        "data": {
                            "cached": true,
                            "full_info": {
                                "name": "示例应用",
                                "pkg_name": "com.example.demo",
                                "download_count": 12000
                            }
                        }
                    })
                    .to_string()
                } else {
                    json!({
                        "success": true,
                        "total": 1,
                        "data": [{
                            "name": "示例应用",
                            "pkg_name": "com.example.demo",
                            "download_count": 12000
                        }]
                    })
                    .to_string()
                };
                captured.push(req);
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                sock.write_all(http_resp.as_bytes()).await.unwrap();
            }
            captured
        });

        let client = reqwest::Client::new();
        let base_url = format!("http://{addr}");

        let replies = super::execute_action(
            &client,
            &base_url,
            "You",
            HmAction::LookupBatch {
                items: vec![("com.example.demo".into(), LookupMethod::PkgName)],
                detailed: false,
            },
        )
        .await;
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains("名称/版本: 示例应用"));

        let search_replies =
            super::execute_action(&client, &base_url, "alice", HmAction::Search("示例".into()))
                .await;
        assert_eq!(search_replies.len(), 1);
        assert!(search_replies[0].contains("刷新状态: 缓存数据"));

        let captured = server.await.unwrap();
        assert!(
            captured[0]
                .to_ascii_lowercase()
                .contains("user-agent: shenbot_hm_market/0.9.4")
        );
        assert!(captured[0].contains("\"user\":\"shenjack\""));
        assert!(captured[1].starts_with(
            "POST /api/v0/apps/query?page=1&page_size=5&detail=true&sort=download_count&desc=true "
        ));
    }
}
