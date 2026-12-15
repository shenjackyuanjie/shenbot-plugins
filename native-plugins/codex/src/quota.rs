//! DSH Codex 订阅读取、官方额度查询、OpenAI 用量段与两分钟轮询阈值计算。

use std::{
    collections::BTreeMap,
    fmt,
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Datelike, FixedOffset, TimeZone, Utc};
use reqwest::{Client, Proxy, redirect::Policy};
use serde_json::Value;

use crate::config::Settings;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const POLL_SECONDS: u64 = 120;
pub const THRESHOLD_STEP: i64 = 5;
const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const OPENAI_COSTS_URL: &str = "https://api.openai.com/v1/organization/costs";
const OPENAI_SPEND_LIMIT_URL: &str = "https://api.openai.com/v1/organization/spend_limit";
const OPENAI_USAGE_CACHE_SECONDS: f64 = 300.0;
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const LOGIN_HELP: &str = "请启动 DSH，在「设置 → Codex 订阅」刷新额度或重新登录后再试。";

#[derive(Debug, Clone)]
pub struct QueryError {
    pub message: String,
    pub retry_after: f64,
}

impl QueryError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_after: 0.0,
        }
    }

    pub fn with_retry_after(message: impl Into<String>, retry_after: f64) -> Self {
        Self {
            message: message.into(),
            retry_after,
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Clone)]
pub struct Login {
    pub access: String,
    pub account_id: String,
    pub owner_id: String,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub remaining: f64,
    pub reset_at: Option<f64>,
    pub lowest_remaining: f64,
}

#[derive(Clone, PartialEq)]
pub struct QuotaSnapshot {
    pub account_id: String,
    pub windows: BTreeMap<i64, QuotaWindow>,
}

impl fmt::Debug for QuotaSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuotaSnapshot")
            .field("windows", &self.windows)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default)]
pub struct UsageCache {
    entry: Option<(f64, String)>,
}

impl UsageCache {
    pub fn reset(&mut self) {
        self.entry = None;
    }
}

pub fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn read_login(settings: &Settings) -> Result<Login, QueryError> {
    let path = settings.resolve_dsh_credentials_path();
    read_login_from_path(&path, now_unix_secs(), &settings.dsh_account_email)
}

/// 读取 DSH 账号库。`pinned_email` 非空时只按 `credential.email` 匹配（忽略首尾空白与 ASCII 大小写）
/// 并固定使用该账号；为空时沿用 `activeId`。两种模式失败后都不会回退到其他账号。
pub fn read_login_from_path(
    path: &Path,
    now_secs: f64,
    pinned_email: &str,
) -> Result<Login, QueryError> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(QueryError::new(
                "未找到 DSH 登录文件，请检查插件的 dsh_home 配置。",
            ));
        }
        Err(_) => {
            return Err(QueryError::new(
                "暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。",
            ));
        }
    };
    let mut raw = Vec::new();
    if file
        .take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        return Err(QueryError::new(
            "暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。",
        ));
    }
    if raw.len() > MAX_FILE_BYTES {
        return Err(QueryError::new(
            "DSH 登录文件超出大小限制，请检查 dsh_home 配置。",
        ));
    }
    let text = String::from_utf8(raw)
        .map_err(|_| QueryError::new("暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let data: serde_norway::Value = serde_norway::from_str(text)
        .map_err(|_| QueryError::new("暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。"))?;

    let root = data
        .as_mapping()
        .ok_or_else(|| QueryError::new("DSH 登录文件格式不兼容，请更新查询插件。"))?;
    if root.get("version").and_then(|v| v.as_i64()) != Some(1) {
        return Err(QueryError::new("DSH 登录文件格式不兼容，请更新查询插件。"));
    }
    let record = root
        .get("records")
        .and_then(|v| v.as_mapping())
        .and_then(|m| m.get("codex-subscription/accounts"))
        .ok_or_else(|| QueryError::new(format!("DSH 尚无 Codex 订阅账号库。{LOGIN_HELP}")))?;
    let rec_map = record
        .as_mapping()
        .ok_or_else(|| QueryError::new("DSH Codex 账号库格式不兼容，请更新查询插件。"))?;
    if rec_map.get("kind").and_then(|v| v.as_str()) != Some("grant") {
        return Err(QueryError::new(
            "DSH Codex 账号库格式不兼容，请更新查询插件。",
        ));
    }
    let payload = rec_map
        .get("payload")
        .and_then(|v| v.as_mapping())
        .ok_or_else(|| QueryError::new("DSH Codex 账号库格式不兼容，请更新查询插件。"))?;
    if payload.get("version").and_then(|v| v.as_i64()) != Some(1) {
        return Err(QueryError::new(
            "DSH Codex 账号库格式不兼容，请更新查询插件。",
        ));
    }
    let accounts = payload
        .get("accounts")
        .and_then(|v| v.as_sequence())
        .ok_or_else(|| QueryError::new("DSH Codex 账号库格式不兼容，请更新查询插件。"))?;

    let pinned_email = pinned_email.trim();
    let pinned = !pinned_email.is_empty();
    let selected: Vec<&serde_norway::Mapping> = if pinned {
        accounts
            .iter()
            .filter_map(|v| v.as_mapping())
            .filter(|account| {
                account
                    .get("credential")
                    .and_then(|v| v.as_mapping())
                    .and_then(|cred| cred.get("email"))
                    .and_then(|v| v.as_str())
                    .is_some_and(|email| email.trim().eq_ignore_ascii_case(pinned_email))
            })
            .collect()
    } else {
        let active_id = payload
            .get("activeId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| QueryError::new("DSH Codex 账号库格式不兼容，请更新查询插件。"))?;
        accounts
            .iter()
            .filter_map(|v| v.as_mapping())
            .filter(|m| m.get("id").and_then(|v| v.as_str()) == Some(active_id))
            .collect()
    };
    if selected.len() != 1 {
        let message = if pinned {
            if selected.is_empty() {
                "DSH 账号库中未找到 dsh_account_email 配置的账号，请检查该配置或 DSH 账号库。"
            } else {
                "DSH 账号库中有多个账号使用 dsh_account_email 配置的邮箱，无法确定要查询哪一个。"
            }
        } else {
            "DSH 当前 Codex 账号不可用，请在 DSH 中重新选择账号。"
        };
        return Err(QueryError::new(message));
    }
    let account = selected[0];
    let incomplete = |with_help: bool| -> QueryError {
        let who = if pinned {
            "DSH 配置账号"
        } else {
            "DSH 当前账号"
        };
        let message = if with_help {
            format!("{who}的 Codex 登录态不完整。{LOGIN_HELP}")
        } else {
            format!("{who}的 Codex 登录态不完整。")
        };
        QueryError::new(message)
    };
    let cred = account
        .get("credential")
        .and_then(|v| v.as_mapping())
        .ok_or_else(|| incomplete(true))?;
    if cred.get("type").and_then(|v| v.as_str()) != Some("oauth") {
        return Err(incomplete(true));
    }
    let access = cred
        .get("access")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| incomplete(true))?;
    let account_id = cred
        .get("accountId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| incomplete(true))?;
    let expires = cred
        .get("expires")
        .and_then(yaml_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| incomplete(true))?;
    if expires <= now_secs * 1000.0 {
        let message = if pinned {
            format!("DSH 配置账号的 Codex 登录已过期。{LOGIN_HELP}")
        } else {
            format!("DSH 的 Codex 登录已过期。{LOGIN_HELP}")
        };
        return Err(QueryError::new(message));
    }
    let owner_id = account
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(account_id)
        .to_owned();
    Ok(Login {
        access: access.to_owned(),
        account_id: account_id.to_owned(),
        owner_id,
    })
}

fn yaml_f64(value: &serde_norway::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|n| n as f64))
        .or_else(|| value.as_u64().map(|n| n as f64))
}

fn parse_retry_after(raw: Option<&str>, now_secs: f64) -> f64 {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 60.0;
    };
    if let Ok(secs) = val.parse::<f64>() {
        return if secs.is_finite() {
            secs.max(1.0)
        } else {
            60.0
        };
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(val) {
        let secs = dt.timestamp() as f64 - now_secs;
        return if secs.is_finite() {
            secs.max(1.0)
        } else {
            60.0
        };
    }
    60.0
}

pub async fn fetch_usage(login: &Login, timeout_secs: u64) -> Result<Value, QueryError> {
    let client = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|_| QueryError::new("连接额度接口失败或超时，请检查网络与代理后重试。"))?;

    let mut resp = client
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {}", login.access))
        .header("ChatGPT-Account-Id", &login.account_id)
        .header("Accept", "application/json")
        .header("User-Agent", format!("shenbot-codex/{VERSION}"))
        .send()
        .await
        .map_err(|_| QueryError::new("连接额度接口失败或超时，请检查网络与代理后重试。"))?;

    let status = resp.status().as_u16();
    if status != 200 {
        return Err(match status {
            401 => QueryError::new(format!("DSH 的 Codex 登录已失效。{LOGIN_HELP}")),
            403 => QueryError::new("额度接口拒绝访问（HTTP 403），请检查网络、代理或账号权限。"),
            429 => {
                let ra = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok());
                QueryError::with_retry_after(
                    "额度接口请求过于频繁，请稍后再试。",
                    parse_retry_after(ra, now_unix_secs()),
                )
            }
            300..=399 => QueryError::new("额度接口被重定向，请检查网络或代理。"),
            _ => QueryError::new(format!("额度服务暂时不可用（HTTP {status}），请稍后重试。")),
        });
    }

    let mut raw = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| QueryError::new("连接额度接口失败或超时，请检查网络与代理后重试。"))?
    {
        if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(QueryError::new("额度接口返回内容过大，请稍后重试。"));
        }
        raw.extend_from_slice(&chunk);
    }

    let result: Value = serde_json::from_slice(&raw)
        .map_err(|_| QueryError::new("额度接口返回了无效数据，请稍后重试。"))?;
    if !result.is_object() {
        return Err(QueryError::new("额度接口格式不兼容，请更新查询插件。"));
    }
    Ok(result)
}

fn display_zone() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn format_when(timestamp: Option<f64>) -> String {
    let Some(ts) = timestamp.filter(|t| t.is_finite() && *t > 0.0) else {
        return "未知".into();
    };
    let secs = ts.trunc() as i64;
    Utc.timestamp_opt(secs, 0)
        .single()
        .map(|dt| {
            dt.with_timezone(&display_zone())
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "未知".into())
}

fn format_reset_time(timestamp: Option<f64>, now: f64) -> String {
    let absolute = format_when(timestamp);
    if absolute == "未知" {
        return absolute;
    }
    let remaining = timestamp.unwrap() - now;
    let duration = if remaining <= 0.0 {
        "已到重置时间".into()
    } else if remaining < 60.0 {
        "还剩不到 1 分钟".into()
    } else {
        let total = remaining as i64;
        let days = total / 86400;
        let hours = (total % 86400) / 3600;
        let minutes = (total % 3600) / 60;
        let mut parts = Vec::new();
        if days > 0 {
            parts.push(format!("{days} 天"));
        }
        if days > 0 || hours > 0 {
            parts.push(format!("{hours} 小时"));
        }
        if minutes > 0 {
            parts.push(format!("{minutes} 分钟"));
        }
        format!("还剩 {}", parts.join(" "))
    };
    format!("{absolute}（{duration}）")
}

fn format_percent(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        let s = format!("{value:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn format_window(value: Option<&Value>, fallback: &str, now: f64) -> Result<String, QueryError> {
    let Some(val) = value.filter(|v| !v.is_null()) else {
        return Ok(format!("{fallback}额度：未返回"));
    };
    let obj = val
        .as_object()
        .ok_or_else(|| QueryError::new("额度窗口格式不兼容，请更新查询插件。"))?;
    let used = obj
        .get("used_percent")
        .and_then(Value::as_f64)
        .filter(|u| u.is_finite() && (0.0..=100.0).contains(u))
        .ok_or_else(|| QueryError::new("额度接口未返回有效的使用百分比，请稍后重试。"))?;
    let seconds = obj.get("limit_window_seconds").and_then(Value::as_i64);
    let label = match seconds {
        Some(18000) => "5 小时".to_owned(),
        Some(604800) => "每周".to_owned(),
        Some(s) if s > 0 => format!("{} 小时", format_percent(s as f64 / 3600.0)),
        _ => fallback.to_owned(),
    };
    let mut resets = obj
        .get("reset_at")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    if resets.is_none()
        && let Some(after) = obj
            .get("reset_after_seconds")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
    {
        resets = Some(now + after);
    }
    Ok(format!(
        "{label}额度：剩余 {}%（已用 {}%）\n  重置：{}",
        format_percent(100.0 - used),
        format_percent(used),
        format_reset_time(resets, now)
    ))
}

/// 把接口的套餐标识归一为展示名：忽略大小写与下划线/连字符，已知档位用固定写法，
/// 未知的新档位按词首字母大写展示，只保留安全 ASCII 字符，无法识别时回退为“未知”。
pub fn format_plan_name(plan: Option<&str>) -> String {
    let normalized = plan
        .unwrap_or("")
        .chars()
        .map(|c| if matches!(c, '_' | '-') { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ");
    let known = match normalized.as_str() {
        "free" => "Free",
        "go" => "Go",
        "plus" => "Plus",
        "pro" => "Pro",
        "prolite" | "pro lite" => "Pro Lite",
        "team" => "Team",
        "business" => "Business",
        "enterprise" => "Enterprise",
        "edu" => "Edu",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    let display: Vec<String> = normalized
        .split(' ')
        .filter_map(|word| {
            let cleaned: String = word.chars().filter(char::is_ascii_alphanumeric).collect();
            let mut chars = cleaned.chars();
            let first = chars.next()?;
            Some(format!(
                "{}{}",
                first.to_ascii_uppercase(),
                chars.as_str().to_ascii_lowercase()
            ))
        })
        .collect();
    if display.is_empty() {
        "未知".into()
    } else {
        display.join(" ")
    }
}

pub fn format_usage(usage: &Value, now: f64, account_title: &str) -> Result<String, QueryError> {
    let plan_name = format_plan_name(usage.get("plan_type").and_then(Value::as_str));
    let mut lines = vec![
        format!("Codex 订阅（{account_title}）"),
        format!("套餐：{plan_name}"),
    ];
    match usage.get("rate_limit") {
        None | Some(Value::Null) => lines.push("订阅额度：暂未返回".into()),
        Some(Value::Object(rate)) => {
            if rate.get("allowed").and_then(Value::as_bool) == Some(false)
                || rate.get("limit_reached").and_then(Value::as_bool) == Some(true)
            {
                lines.push("状态：当前订阅额度受限".into());
            }
            lines.push(format_window(rate.get("primary_window"), "短周期", now)?);
            lines.push(format_window(rate.get("secondary_window"), "长周期", now)?);
        }
        _ => return Err(QueryError::new("额度接口格式不兼容，请更新查询插件。")),
    }
    if let Some(credits) = usage.get("credits").and_then(Value::as_object) {
        if credits.get("unlimited").and_then(Value::as_bool) == Some(true) {
            lines.push("额外 Credits：无限制".into());
        } else if credits.get("has_credits").and_then(Value::as_bool) == Some(false) {
            lines.push("额外 Credits：无".into());
        } else if credits.get("has_credits").and_then(Value::as_bool) == Some(true) {
            let bal_text = match credits.get("balance") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) => n.to_string(),
                _ => String::new(),
            };
            if bal_text.len() <= 32 && bal_text.parse::<f64>().is_ok_and(f64::is_finite) {
                lines.push(format!("额外 Credits：{bal_text}"));
            } else {
                lines.push("额外 Credits：未知".into());
            }
        }
    }
    lines.push(format!("查询时间：{}（UTC+8）", format_when(Some(now))));
    Ok(lines.join("\n"))
}

pub fn quota_snapshot(account_id: &str, usage: &Value) -> QuotaSnapshot {
    let mut windows = BTreeMap::new();
    if let Some(rate) = usage.get("rate_limit").and_then(Value::as_object) {
        for key in ["primary_window", "secondary_window"] {
            let Some(val) = rate.get(key).and_then(Value::as_object) else {
                continue;
            };
            let Some(seconds) = val
                .get("limit_window_seconds")
                .and_then(Value::as_i64)
                .filter(|s| *s > 0)
            else {
                continue;
            };
            let Some(used) = val
                .get("used_percent")
                .and_then(Value::as_f64)
                .filter(|u| u.is_finite() && (0.0..=100.0).contains(u))
            else {
                continue;
            };
            let reset_at = val
                .get("reset_at")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0);
            let remaining = 100.0 - used;
            windows.insert(
                seconds,
                QuotaWindow {
                    remaining,
                    reset_at,
                    lowest_remaining: remaining,
                },
            );
        }
    }
    QuotaSnapshot {
        account_id: account_id.to_owned(),
        windows,
    }
}

pub fn quota_changes(
    previous: Option<&QuotaSnapshot>,
    current: &QuotaSnapshot,
) -> (Vec<String>, QuotaSnapshot) {
    let Some(prev) = previous.filter(|p| p.account_id == current.account_id) else {
        return (Vec::new(), current.clone());
    };
    let mut updated = prev.windows.clone();
    let mut changes = Vec::new();
    for (&seconds, value) in &current.windows {
        let old = prev.windows.get(&seconds).cloned();
        updated.insert(seconds, value.clone());
        let Some(old) = old else {
            continue;
        };
        let label = match seconds {
            18000 => "5 小时".to_owned(),
            604800 => "每周".to_owned(),
            _ => format!("{} 小时", format_percent(seconds as f64 / 3600.0)),
        };
        if value.remaining > old.remaining {
            let mut notice = format!(
                "⚠️ {label}额度 reset：剩余 {}% → {}%",
                format_percent(old.remaining),
                format_percent(value.remaining)
            );
            if old.remaining > 0.0 {
                notice.push_str(&format!("，浪费了{}%额度😭", format_percent(old.remaining)));
            }
            changes.push(notice);
        }
        let reset_changed = match (old.reset_at, value.reset_at) {
            (Some(a), Some(b)) => (a - b).abs() > f64::EPSILON,
            _ => value.remaining > old.remaining,
        };
        if reset_changed {
            continue;
        }
        let crossed: Vec<String> = (0..=(100 - THRESHOLD_STEP))
            .rev()
            .step_by(THRESHOLD_STEP as usize)
            .filter(|&th| value.remaining <= th as f64 && (th as f64) < old.lowest_remaining)
            .map(|th| format!("{th}%"))
            .collect();
        if !crossed.is_empty() {
            changes.push(format!("{label}额度：跨过 {} 提醒线", crossed.join(" / ")));
        }
        updated.insert(
            seconds,
            QuotaWindow {
                remaining: value.remaining,
                reset_at: value.reset_at,
                lowest_remaining: old.lowest_remaining.min(value.remaining),
            },
        );
    }
    (
        changes,
        QuotaSnapshot {
            account_id: current.account_id.clone(),
            windows: updated,
        },
    )
}

/// 输出标题只说明账号来源，不在群里暴露配置的邮箱或账号标识。
pub fn subscription_account_title(settings: &Settings) -> &'static str {
    if settings.dsh_account_email.trim().is_empty() {
        "DSH 当前账号"
    } else {
        "DSH 指定账号"
    }
}

pub async fn query_subscription(settings: &Settings) -> Result<String, QueryError> {
    let login = read_login(settings)?;
    let usage = fetch_usage(&login, settings.timeout_seconds).await?;
    format_usage(
        &usage,
        now_unix_secs(),
        subscription_account_title(settings),
    )
}

fn usage_error_message(raw: &[u8]) -> String {
    let Ok(parsed) = serde_json::from_slice::<Value>(raw) else {
        return String::new();
    };
    let Some(error) = parsed.get("error") else {
        return String::new();
    };
    if let Some(msg) = error.get("message").and_then(Value::as_str) {
        return msg.to_owned();
    }
    error.as_str().unwrap_or("").to_owned()
}

fn usage_http_error(status: u16, raw: &[u8]) -> String {
    let message = usage_error_message(raw);
    if matches!(status, 401 | 403) && message.contains("api.management.read") {
        return "月度上限需 api.management.read 权限（Organization Admin key）".into();
    }
    if matches!(status, 401 | 403) && message.contains("api.usage.read") {
        return "该 Key 缺 api.usage.read，需要 Admin key（Settings → Organization → Admin keys）"
            .into();
    }
    if (300..400).contains(&status) {
        return "用量接口被重定向，请检查网络或代理".into();
    }
    if status == 404 && message.to_lowercase().contains("spend limit") {
        return "组织未设置月度预算上限，可在 OpenAI 控制台 Settings → Limits 设置".into();
    }
    match status {
        401 => "Key 认证失败（HTTP 401），请检查 openai_usage_api_key".into(),
        403 => "Key 没有组织用量权限（HTTP 403）".into(),
        429 => "用量接口被限流（HTTP 429），请稍后再查".into(),
        _ => format!("用量服务暂时不可用（HTTP {status}）"),
    }
}

async fn openai_get(url: &str, settings: &Settings, label: &str) -> Result<Value, String> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(settings.timeout_seconds));
    if !settings.openai_proxy.is_empty() {
        let p = Proxy::all(&settings.openai_proxy)
            .map_err(|_| format!("连接{label}接口失败或超时，请检查网络与 openai_proxy"))?;
        builder = builder.proxy(p);
    }
    let client = builder
        .build()
        .map_err(|_| format!("连接{label}接口失败或超时，请检查网络与 openai_proxy"))?;

    let mut resp = client
        .get(url)
        .header(
            "Authorization",
            format!("Bearer {}", settings.openai_usage_api_key),
        )
        .header("Accept", "application/json")
        .header("User-Agent", format!("shenbot-codex/{VERSION}"))
        .send()
        .await
        .map_err(|_| format!("连接{label}接口失败或超时，请检查网络与 openai_proxy"))?;

    let status = resp.status().as_u16();
    let mut raw = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| format!("连接{label}接口失败或超时，请检查网络与 openai_proxy"))?
    {
        if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(format!("{label}接口返回内容过大，请稍后重试"));
        }
        raw.extend_from_slice(&chunk);
    }
    if status != 200 {
        return Err(usage_http_error(status, &raw));
    }
    let parsed: Value =
        serde_json::from_slice(&raw).map_err(|_| format!("{label}接口返回的不是有效 JSON"))?;
    Ok(if parsed.is_object() {
        parsed
    } else {
        Value::Object(Default::default())
    })
}

fn month_start_utc(now: f64) -> i64 {
    let dt = Utc
        .timestamp_opt(now.trunc() as i64, 0)
        .single()
        .unwrap_or_else(Utc::now);
    Utc.with_ymd_and_hms(dt.year(), dt.month(), 1, 0, 0, 0)
        .single()
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

fn format_money(value: f64, currency: &str) -> String {
    let amount = if value >= 0.01 {
        format!("{value:.2}")
    } else {
        format!("{value:.4}")
    };
    let code = if currency.is_empty() {
        "USD".into()
    } else {
        currency.to_uppercase()
    };
    if code == "USD" {
        format!("${amount}")
    } else {
        format!("{code} {amount}")
    }
}

pub fn format_openai_costs(
    payload: &Value,
    spend_limit: Option<(f64, String)>,
    limit_hint: &str,
) -> Result<String, String> {
    let buckets = payload
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "用量响应缺少 data 字段".to_owned())?;
    let mut days = Vec::new();
    let mut total = 0.0;
    let mut currency = String::new();
    for bucket in buckets {
        let obj = bucket
            .as_object()
            .ok_or_else(|| "用量响应格式异常".to_owned())?;
        let mut amount = 0.0;
        if let Some(results) = obj.get("results").and_then(Value::as_array) {
            for item in results {
                let Some(money) = item.get("amount").and_then(Value::as_object) else {
                    continue;
                };
                let Some(val) = money.get("value") else {
                    continue;
                };
                let parsed_val = match val {
                    Value::Number(n) => n.as_f64(),
                    Value::String(s) => s.parse::<f64>().ok(),
                    _ => None,
                }
                .filter(|v| v.is_finite())
                .ok_or_else(|| "用量金额格式异常".to_owned())?;
                amount += parsed_val;
                if currency.is_empty()
                    && let Some(code) = money
                        .get("currency")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    currency = code.to_owned();
                }
            }
        }
        if let Some(started) = obj.get("start_time").and_then(Value::as_f64) {
            days.push((started, amount));
        }
        total += amount;
    }

    let mut lines = vec!["OpenAI API 本月已花费（估算）".to_owned()];
    if let Some((limit, limit_currency)) = spend_limit {
        let mut parts = vec![
            format!("本月上限 {}", format_money(limit, &limit_currency)),
            format!("已花费估算 {}", format_money(total, &currency)),
        ];
        let norm_limit = if limit_currency.is_empty() {
            "USD".into()
        } else {
            limit_currency.to_uppercase()
        };
        let norm_cur = if currency.is_empty() {
            "USD".into()
        } else {
            currency.to_uppercase()
        };
        if norm_limit == norm_cur {
            parts.push(format!(
                "按上限剩余（估算）{}",
                format_money((limit - total).max(0.0), &limit_currency)
            ));
        }
        lines.push(parts.join(" / "));
    } else {
        lines.push(format!("合计：{}", format_money(total, &currency)));
    }
    let spent: Vec<(f64, f64)> = days.into_iter().filter(|(_, a)| *a > 0.0).collect();
    for (started, amount) in spent.iter().rev().take(2) {
        let stamp = Utc
            .timestamp_opt(started.trunc() as i64, 0)
            .single()
            .map(|dt| {
                dt.with_timezone(&display_zone())
                    .format("%m-%d")
                    .to_string()
            })
            .unwrap_or_else(|| "未知日期".into());
        lines.push(format!("{stamp}：{}", format_money(*amount, &currency)));
    }
    if spent.is_empty() {
        lines.push("本月至今没有已记录的花费".into());
    }
    if !limit_hint.is_empty() {
        lines.push(limit_hint.to_owned());
    }
    lines.push("余额与账单请到 OpenAI 控制台查看".into());
    Ok(lines.join("\n"))
}

pub async fn openai_usage_section(
    settings: &Settings,
    cache: &tokio::sync::Mutex<UsageCache>,
) -> String {
    if settings.openai_usage_api_key.is_empty() {
        return String::new();
    }
    let moment = now_unix_secs();
    {
        let guard = cache.lock().await;
        if let Some((expires_at, text)) = &guard.entry
            && *expires_at > moment
        {
            return text.clone();
        }
    }

    let started = month_start_utc(moment);
    let days = (((moment as i64 - started).max(0) / 86400) + 1).min(180);
    let costs_url = format!("{OPENAI_COSTS_URL}?start_time={started}&bucket_width=1d&limit={days}");

    let text = match openai_get(&costs_url, settings, "用量").await {
        Err(err) => format!("OpenAI API 用量：{err}"),
        Ok(costs) => {
            let mut spend_limit = None;
            let mut hint = String::new();
            match openai_get(OPENAI_SPEND_LIMIT_URL, settings, "月度上限").await {
                Ok(limit_payload) => {
                    if let Some(threshold) = limit_payload
                        .get("threshold_amount")
                        .and_then(|v| match v {
                            Value::Number(n) => n.as_f64(),
                            Value::String(s) => s.parse::<f64>().ok(),
                            _ => None,
                        })
                        .filter(|v| v.is_finite())
                    {
                        let cur = limit_payload
                            .get("currency")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("USD")
                            .to_owned();
                        spend_limit = Some((threshold / 100.0, cur));
                    } else {
                        hint = "月度上限查询失败：月度上限响应缺少 threshold_amount".into();
                    }
                }
                Err(msg) => {
                    hint = if msg.contains("api.management.read")
                        || msg.starts_with("组织未设置月度预算上限")
                    {
                        msg
                    } else {
                        format!("月度上限查询失败：{msg}")
                    };
                }
            }
            format_openai_costs(&costs, spend_limit, &hint)
                .unwrap_or_else(|e| format!("OpenAI API 用量：{e}"))
        }
    };

    let mut guard = cache.lock().await;
    guard.entry = Some((moment + OPENAI_USAGE_CACHE_SECONDS, text.clone()));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quota_changes_tracks_downward_thresholds_and_reset_waste() {
        let base = quota_snapshot(
            "acc-1",
            &json!({"rate_limit": {"primary_window": {"limit_window_seconds": 18000, "used_percent": 4.0, "reset_at": 2000.0}}}),
        );
        let drop1 = quota_snapshot(
            "acc-1",
            &json!({"rate_limit": {"primary_window": {"limit_window_seconds": 18000, "used_percent": 6.0, "reset_at": 2000.0}}}),
        );
        let (changes1, state1) = quota_changes(Some(&base), &drop1);
        assert_eq!(changes1, vec!["5 小时额度：跨过 95% 提醒线"]);

        // 轻微回升会报 reset，但不丢掉同周期最低值，再次降回 94% 不重复报 95%
        let bounce = quota_snapshot(
            "acc-1",
            &json!({"rate_limit": {"primary_window": {"limit_window_seconds": 18000, "used_percent": 5.0, "reset_at": 2000.0}}}),
        );
        let (changes2, _state2) = quota_changes(Some(&state1), &bounce);
        assert_eq!(
            changes2,
            vec!["⚠️ 5 小时额度 reset：剩余 94% → 95%，浪费了94%额度😭"]
        );
    }

    #[test]
    fn format_usage_recognizes_pro_lite_and_new_plan_tiers() {
        // 接口实际返回的是连写的 Prolite。
        let usage = json!({"plan_type": "Prolite", "rate_limit": null});
        let text = format_usage(&usage, 1_700_000_000.0, "DSH 当前账号").unwrap();
        assert!(text.contains("套餐：Pro Lite"), "{text}");

        let spaced = json!({"plan_type": " Pro-Lite ", "rate_limit": null});
        assert!(
            format_usage(&spaced, 0.0, "DSH 当前账号")
                .unwrap()
                .contains("套餐：Pro Lite")
        );

        let new_tier = json!({"plan_type": "pro_max", "rate_limit": null});
        assert!(
            format_usage(&new_tier, 0.0, "DSH 当前账号")
                .unwrap()
                .contains("套餐：Pro Max")
        );

        let missing = json!({"rate_limit": null});
        assert!(
            format_usage(&missing, 0.0, "DSH 当前账号")
                .unwrap()
                .contains("套餐：未知")
        );
    }

    #[test]
    fn read_login_selects_active_account_and_rejects_expired() {
        let dir = std::env::temp_dir().join(format!("codex_ext_login_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cred_path = dir.join(".credentials.yaml");
        let yaml = r#"
version: 1
records:
  codex-subscription/accounts:
    kind: grant
    payload:
      version: 1
      activeId: acc-2
      accounts:
        - id: acc-1
          credential:
            type: oauth
            access: tok-1
            accountId: org-1
            email: first@example.com
            expires: 9999999999000
        - id: acc-2
          credential:
            type: oauth
            access: tok-2
            accountId: org-2
            email: second@example.com
            expires: 2000000
        - id: acc-3
          credential:
            type: oauth
            access: tok-3
            accountId: org-3
            email: second@example.com
            expires: 9999999999000
        - id: acc-4
          credential:
            type: oauth
            access: tok-4
            accountId: org-4
            email: expired@example.com
            expires: 2000000
"#;
        std::fs::write(&cred_path, yaml).unwrap();
        let ok = read_login_from_path(&cred_path, 1000.0, "").unwrap();
        assert_eq!(ok.owner_id, "acc-2");
        assert_eq!(ok.account_id, "org-2");

        let expired = read_login_from_path(&cred_path, 2500.0, "").unwrap_err();
        assert!(expired.message.contains("已过期"));

        // 指定邮箱时忽略 activeId 与大小写/首尾空白，且 owner_id 使用实际选中的账号。
        let pinned = read_login_from_path(&cred_path, 1000.0, "  FIRST@Example.COM ").unwrap();
        assert_eq!(pinned.owner_id, "acc-1");
        assert_eq!(pinned.account_id, "org-1");

        let missing = read_login_from_path(&cred_path, 1000.0, "nobody@example.com").unwrap_err();
        assert!(
            missing.message.contains("dsh_account_email"),
            "{}",
            missing.message
        );
        assert!(!missing.message.contains("nobody@example.com"));

        let duplicate = read_login_from_path(&cred_path, 1000.0, "second@example.com").unwrap_err();
        assert!(
            duplicate.message.contains("多个账号"),
            "{}",
            duplicate.message
        );

        // 指定账号过期时报过期，不回退到仍有效的 activeId 账号。
        let expired_pinned =
            read_login_from_path(&cred_path, 2500.0, "expired@example.com").unwrap_err();
        assert!(
            expired_pinned.message.contains("配置账号"),
            "{}",
            expired_pinned.message
        );
        assert!(expired_pinned.message.contains("已过期"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
