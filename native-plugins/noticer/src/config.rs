//! 兼容 `config/noticer.toml` 的配置加载与校验（不记录任何密钥或 token）。

use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use thiserror::Error;
use toml::Value;

use crate::{
    DEFAULT_HOST, DEFAULT_PORT, DEFAULT_QUEUE_CAPACITY, DEFAULT_RETRY_ATTEMPTS,
    DEFAULT_RETRY_DELAY_SECONDS, DEFAULT_SEND_TIMEOUT_SECONDS, ROOM_DESCRIPTIONS,
};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("读取配置文件失败: {0}")]
    Read(#[from] std::io::Error),
    #[error("解析 TOML 配置失败: {0}")]
    Parse(#[from] toml::de::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomConfig {
    pub id: i64,
    pub desc: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub auth_token: String,
    pub direct_token: String,
    pub queue_capacity: usize,
    pub send_timeout_seconds: f64,
    pub retry_attempts: usize,
    pub retry_delay_seconds: f64,
    pub rooms: BTreeMap<String, RoomConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_owned(),
            port: DEFAULT_PORT,
            auth_token: String::new(),
            direct_token: String::new(),
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            send_timeout_seconds: DEFAULT_SEND_TIMEOUT_SECONDS,
            retry_attempts: DEFAULT_RETRY_ATTEMPTS,
            retry_delay_seconds: DEFAULT_RETRY_DELAY_SECONDS,
            rooms: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn load_from_path(path: &Path) -> Result<(Self, Vec<String>), ConfigError> {
        let content = fs::read_to_string(path)?;
        Self::load_from_str(&content)
    }

    pub fn load_from_str(content: &str) -> Result<(Self, Vec<String>), ConfigError> {
        let root: toml::Table = toml::from_str(content)?;
        let mut cfg = Self::default();
        let mut warnings = Vec::new();

        if let Some(main) = root.get("main").and_then(Value::as_table) {
            if let Some(raw_host) = main.get("host") {
                let host = value_to_string(raw_host);
                if !host.is_empty() {
                    cfg.host = host;
                }
            }

            if let Some(raw_port) = main.get("port") {
                match value_to_i64(raw_port) {
                    Some(port) if (1..=65535).contains(&port) => {
                        cfg.port = port as u16;
                    }
                    Some(port) => {
                        warnings.push(format!("Invalid port {port}; using default {DEFAULT_PORT}"));
                    }
                    None => {
                        if !value_is_empty_str(raw_port) {
                            warnings.push(format!("Invalid port; using default {DEFAULT_PORT}"));
                        }
                    }
                }
            }

            if let Some(raw_auth) = main.get("auth_token") {
                cfg.auth_token = value_to_string(raw_auth).trim().to_owned();
            }

            if let Some(raw_direct) = main.get("direct_token") {
                cfg.direct_token = value_to_string(raw_direct).trim().to_owned();
            }

            if let Some(raw_cap) = main.get("queue_capacity") {
                match value_to_i64(raw_cap) {
                    Some(cap) if (1..=4096).contains(&cap) => {
                        cfg.queue_capacity = cap as usize;
                    }
                    Some(cap) => {
                        warnings.push(format!(
                            "Invalid queue_capacity {cap}; using default {DEFAULT_QUEUE_CAPACITY}"
                        ));
                    }
                    None => {
                        warnings.push(format!(
                            "Invalid queue_capacity; using default {DEFAULT_QUEUE_CAPACITY}"
                        ));
                    }
                }
            }

            if let Some(raw_timeout) = main.get("send_timeout_seconds") {
                match value_to_f64(raw_timeout) {
                    Some(v) if v.is_finite() && (1.0..=300.0).contains(&v) => {
                        cfg.send_timeout_seconds = v;
                    }
                    Some(v) => {
                        warnings.push(format!(
                            "Invalid send_timeout_seconds {v}; using default {DEFAULT_SEND_TIMEOUT_SECONDS}"
                        ));
                    }
                    None => {
                        warnings.push(format!(
                            "Invalid send_timeout_seconds; using default {DEFAULT_SEND_TIMEOUT_SECONDS}"
                        ));
                    }
                }
            }

            if let Some(raw_attempts) = main.get("retry_attempts") {
                match value_to_i64(raw_attempts) {
                    Some(v) if (1..=16).contains(&v) => {
                        cfg.retry_attempts = v as usize;
                    }
                    Some(v) => {
                        warnings.push(format!(
                            "Invalid retry_attempts {v}; using default {DEFAULT_RETRY_ATTEMPTS}"
                        ));
                    }
                    None => {
                        warnings.push(format!(
                            "Invalid retry_attempts; using default {DEFAULT_RETRY_ATTEMPTS}"
                        ));
                    }
                }
            }

            if let Some(raw_delay) = main.get("retry_delay_seconds") {
                match value_to_f64(raw_delay) {
                    Some(v) if v.is_finite() && (0.0..=30.0).contains(&v) => {
                        cfg.retry_delay_seconds = v;
                    }
                    Some(v) => {
                        warnings.push(format!(
                            "Invalid retry_delay_seconds {v}; using default {DEFAULT_RETRY_DELAY_SECONDS}"
                        ));
                    }
                    None => {
                        warnings.push(format!(
                            "Invalid retry_delay_seconds; using default {DEFAULT_RETRY_DELAY_SECONDS}"
                        ));
                    }
                }
            }
        }

        if let Some(rooms_table) = root.get("rooms").and_then(Value::as_table) {
            for (name, value) in rooms_table {
                let Some(entry) = value.as_table() else {
                    continue;
                };
                let rid = entry.get("id").and_then(value_to_i64).unwrap_or(0);
                if rid == 0 {
                    continue;
                }
                let raw_desc = entry.get("desc").map(value_to_string).unwrap_or_default();
                let desc = if raw_desc.is_empty() {
                    format!("{name} room")
                } else {
                    raw_desc
                };
                cfg.rooms.insert(name.clone(), RoomConfig { id: rid, desc });
            }
        }

        Ok((cfg, warnings))
    }

    pub fn send_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.send_timeout_seconds)
    }

    pub fn retry_delay(&self) -> Duration {
        Duration::from_secs_f64(self.retry_delay_seconds)
    }

    pub fn room_id(&self, name: &str) -> Option<i64> {
        self.rooms.get(name).map(|entry| entry.id)
    }

    pub fn room_description(&self, name: &str) -> String {
        if let Some(entry) = self.rooms.get(name) {
            return entry.desc.clone();
        }
        if let Some((_, desc)) = ROOM_DESCRIPTIONS.iter().find(|(k, _)| *k == name) {
            return (*desc).to_owned();
        }
        format!("{name} room")
    }

    pub fn room_names_str(&self) -> String {
        if !self.rooms.is_empty() {
            return self.rooms.keys().cloned().collect::<Vec<_>>().join(", ");
        }
        ROOM_DESCRIPTIONS
            .iter()
            .map(|(k, _)| *k)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn value_is_empty_str(value: &Value) -> bool {
    matches!(value, Value::String(s) if s.is_empty())
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

fn value_to_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Integer(i) => Some(*i),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn value_to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Float(f) => Some(*f),
        Value::Integer(i) => Some(*i as f64),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_main_and_rooms_with_fallback_validation() {
        let toml = r#"
[main]
host = "0.0.0.0"
port = 18080
auth_token = "  secret-a  "
direct_token = " secret-d "
queue_capacity = 512
send_timeout_seconds = 30
retry_attempts = 4
retry_delay_seconds = 0.5

[rooms]
notice = { id = -10001, desc = "项目提醒群" }
warning = { id = -10002 }
disabled = { id = 0, desc = "ignored" }
[rooms.ops]
id = -10003
desc = "运维告警"
"#;
        let (cfg, warnings) = Config::load_from_str(toml).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 18080);
        assert_eq!(cfg.auth_token, "secret-a");
        assert_eq!(cfg.direct_token, "secret-d");
        assert_eq!(cfg.queue_capacity, 512);
        assert_eq!(cfg.send_timeout_seconds, 30.0);
        assert_eq!(cfg.retry_attempts, 4);
        assert_eq!(cfg.retry_delay_seconds, 0.5);
        assert_eq!(cfg.rooms.len(), 3);
        assert_eq!(cfg.rooms["notice"].id, -10001);
        assert_eq!(cfg.rooms["notice"].desc, "项目提醒群");
        assert_eq!(cfg.rooms["warning"].desc, "warning room");
        assert_eq!(cfg.rooms["ops"].id, -10003);
        assert!(!cfg.rooms.contains_key("disabled"));

        // 越界配置回退默认值并产出告警
        let bad = r#"
[main]
port = 0
queue_capacity = 99999
send_timeout_seconds = 0.2
retry_attempts = 99
retry_delay_seconds = 60.0
"#;
        let (fallback, warns) = Config::load_from_str(bad).unwrap();
        assert_eq!(fallback.port, DEFAULT_PORT);
        assert_eq!(fallback.queue_capacity, DEFAULT_QUEUE_CAPACITY);
        assert_eq!(fallback.send_timeout_seconds, DEFAULT_SEND_TIMEOUT_SECONDS);
        assert_eq!(fallback.retry_attempts, DEFAULT_RETRY_ATTEMPTS);
        assert_eq!(fallback.retry_delay_seconds, DEFAULT_RETRY_DELAY_SECONDS);
        assert_eq!(warns.len(), 5);
    }
}
