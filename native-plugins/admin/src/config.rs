use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use regex::Regex;
use toml::Value;

pub const DEFAULT_MUTE_DURATION: u64 = 2 * 24 * 60 * 60;
pub const GROUP_DOOR_CONFIG_FILE: &str = "group_door.toml";

fn duration_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(\d+(?:\.\d+)?)\s*([a-zA-Z\u{4e00}-\u{9fff}]*)\s*$")
            .expect("duration regex is valid")
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupDoorConfig {
    pub default_mute_seconds: u64,
    pub request_forwards: HashMap<i64, Vec<i64>>,
    pub mute_rules: HashMap<i64, u64>,
}

impl Default for GroupDoorConfig {
    fn default() -> Self {
        Self {
            default_mute_seconds: DEFAULT_MUTE_DURATION,
            request_forwards: HashMap::new(),
            mute_rules: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLoadOutcome {
    Loaded {
        path: PathBuf,
        config: GroupDoorConfig,
    },
    Disabled {
        reason: String,
    },
}

impl ConfigLoadOutcome {
    pub fn into_config(self) -> GroupDoorConfig {
        match self {
            Self::Loaded { config, .. } => config,
            Self::Disabled { .. } => GroupDoorConfig::default(),
        }
    }
}

pub fn resolve_group_door_config_path(
    config: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = config {
        return Some(path.to_path_buf());
    }
    config_dir.map(|dir| dir.join(GROUP_DOOR_CONFIG_FILE))
}

pub fn load_group_door_config(
    config: Option<&Path>,
    config_dir: Option<&Path>,
) -> ConfigLoadOutcome {
    let Some(path) = resolve_group_door_config_path(config, config_dir) else {
        return ConfigLoadOutcome::Disabled {
            reason: "未指定 --config 或 --config-dir，已禁用 group_door 规则".into(),
        };
    };

    if !path.is_file() {
        return ConfigLoadOutcome::Disabled {
            reason: format!(
                "找不到 group_door 配置文件 {}，已禁用 group_door 规则",
                path.display()
            ),
        };
    }

    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) => {
            return ConfigLoadOutcome::Disabled {
                reason: format!(
                    "读取 group_door 配置文件 {} 失败（{err}），已禁用 group_door 规则",
                    path.display()
                ),
            };
        }
    };

    match GroupDoorConfig::from_toml_str(&raw) {
        Ok(parsed) => ConfigLoadOutcome::Loaded {
            path,
            config: parsed,
        },
        Err(err) => ConfigLoadOutcome::Disabled {
            reason: format!(
                "解析 group_door 配置文件 {} 失败（{err}），已禁用 group_door 规则",
                path.display()
            ),
        },
    }
}

pub fn normalize_group_room_id_i64(room_id: i64) -> i64 {
    if room_id == 0 {
        0
    } else {
        room_id.checked_abs().map_or(room_id, |abs| -abs)
    }
}

pub fn to_i64(value: &Value) -> Result<i64, String> {
    match value {
        Value::Boolean(b) => Err(format!("不能把 bool 当作数字配置: {b}")),
        Value::Integer(n) => Ok(*n),
        Value::Float(f) => {
            if !f.is_finite() {
                return Err(format!("无效浮点数配置: {f}"));
            }
            Ok(*f as i64)
        }
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("无法将配置转换为整数: {s:?}")),
        other => Err(format!("无法将配置转换为整数: {other}")),
    }
}

pub fn normalize_group_room_id(value: &Value) -> Result<i64, String> {
    Ok(normalize_group_room_id_i64(to_i64(value)?))
}

pub fn parse_duration(value: Option<&Value>, default: u64) -> Result<u64, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    match value {
        Value::Boolean(b) => Err(format!("不能把 bool 当作禁言时长: {b}")),
        Value::Integer(n) => {
            if *n < 0 {
                return Err(format!("禁言时长不能为负数: {n}"));
            }
            Ok(*n as u64)
        }
        Value::Float(f) => {
            if !f.is_finite() || *f < 0.0 {
                return Err(format!("无效禁言时长: {f}"));
            }
            Ok(*f as u64)
        }
        Value::String(s) => {
            if s.is_empty() {
                return Ok(default);
            }
            parse_duration_str(s)
        }
        other => Err(format!("无法解析禁言时长: {other}")),
    }
}

pub fn parse_duration_str(raw: &str) -> Result<u64, String> {
    let text = raw.trim();
    let Some(caps) = duration_re().captures(text) else {
        return Err(format!("无法解析禁言时长: {raw:?}"));
    };
    let amount: f64 = caps[1]
        .parse()
        .map_err(|_| format!("无法解析禁言时长: {raw:?}"))?;
    let unit = caps[2].to_lowercase();
    let multiplier = match unit.as_str() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" | "秒" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" | "分钟" => 60.0,
        "h" | "hour" | "hours" | "小时" => 3600.0,
        "d" | "day" | "days" | "天" => 86_400.0,
        _ => return Err(format!("未知禁言时长单位: {raw:?}")),
    };
    let seconds = amount * multiplier;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!("禁言时长超出有效范围: {raw:?}"));
    }
    Ok(seconds as u64)
}

impl GroupDoorConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, String> {
        let parsed: Value = toml::from_str(raw).map_err(|err| format!("TOML 语法错误: {err}"))?;
        let Some(root) = parsed.as_table() else {
            return Ok(Self::default());
        };

        let mut cfg = Self::default();

        if let Some(main_table) = root.get("main").and_then(Value::as_table) {
            cfg.default_mute_seconds = parse_duration(
                main_table.get("default_mute_duration"),
                DEFAULT_MUTE_DURATION,
            )?;
        }

        let mute_table = root.get("mute").and_then(Value::as_table);
        if let Some(table) = mute_table
            && let Some(default_val) = table.get("default_duration")
        {
            cfg.default_mute_seconds = parse_duration(Some(default_val), cfg.default_mute_seconds)?;
        }

        if let Some(forward_table) = root.get("request_forward").and_then(Value::as_table) {
            cfg.load_forward_rules(forward_table)?;
        }
        if let Some(table) = mute_table {
            cfg.load_mute_rules(table, cfg.default_mute_seconds)?;
        }

        Ok(cfg)
    }

    fn add_forward_rule(&mut self, receive: &Value, send: &Value) -> Result<(), String> {
        let receive_room_id = normalize_group_room_id(receive)?;
        if receive_room_id == 0 {
            return Ok(());
        }

        let mut send_room_ids = Vec::new();
        match send {
            Value::Array(items) => {
                for item in items {
                    let room_id = normalize_group_room_id(item)?;
                    if room_id != 0 {
                        send_room_ids.push(room_id);
                    }
                }
            }
            single => {
                let room_id = normalize_group_room_id(single)?;
                if room_id != 0 {
                    send_room_ids.push(room_id);
                }
            }
        }

        if send_room_ids.is_empty() {
            return Ok(());
        }

        let targets = self.request_forwards.entry(receive_room_id).or_default();
        for room_id in send_room_ids {
            if !targets.contains(&room_id) {
                targets.push(room_id);
            }
        }
        Ok(())
    }

    fn load_forward_rules(&mut self, table: &toml::map::Map<String, Value>) -> Result<(), String> {
        let reserved: HashSet<&str> = ["rules", "pairs", "forwards", "rooms"]
            .into_iter()
            .collect();

        for key in ["rules", "pairs", "forwards"] {
            if let Some(items) = table.get(key).and_then(Value::as_array) {
                for item in items {
                    self.load_forward_rule_item(item)?;
                }
            }
        }

        if let Some(rooms) = table.get("rooms").and_then(Value::as_table) {
            for (receive, send) in rooms {
                self.add_forward_rule(&Value::String(receive.clone()), send)?;
            }
        }

        for (receive, send) in table {
            if !reserved.contains(receive.as_str()) {
                self.add_forward_rule(&Value::String(receive.clone()), send)?;
            }
        }

        Ok(())
    }

    fn load_forward_rule_item(&mut self, item: &Value) -> Result<(), String> {
        let Some(map) = item.as_table() else {
            return Ok(());
        };
        let receive = map
            .get("receive")
            .or_else(|| map.get("recive"))
            .or_else(|| map.get("recv"))
            .or_else(|| map.get("from"));
        let send = map.get("send").or_else(|| map.get("to"));
        let (Some(receive), Some(send)) = (receive, send) else {
            return Ok(());
        };
        self.add_forward_rule(receive, send)
    }

    fn load_mute_rules(
        &mut self,
        table: &toml::map::Map<String, Value>,
        default_duration: u64,
    ) -> Result<(), String> {
        let reserved: HashSet<&str> = ["rules", "rooms", "default_duration"].into_iter().collect();

        if let Some(rules) = table.get("rules").and_then(Value::as_array) {
            for item in rules {
                let Some(map) = item.as_table() else {
                    continue;
                };
                let Some(room) = map.get("room").or_else(|| map.get("room_id")) else {
                    continue;
                };
                let room_id = normalize_group_room_id(room)?;
                if room_id == 0 {
                    continue;
                }
                let duration = parse_duration(map.get("duration"), default_duration)?;
                self.mute_rules.insert(room_id, duration);
            }
        }

        if let Some(rooms) = table.get("rooms") {
            match rooms {
                Value::Table(map) => {
                    for (room, duration_val) in map {
                        let room_id = normalize_group_room_id(&Value::String(room.clone()))?;
                        if room_id == 0 {
                            continue;
                        }
                        let duration = parse_duration(Some(duration_val), default_duration)?;
                        self.mute_rules.insert(room_id, duration);
                    }
                }
                Value::Array(arr) => {
                    for room in arr {
                        let room_id = normalize_group_room_id(room)?;
                        if room_id == 0 {
                            continue;
                        }
                        self.mute_rules.insert(room_id, default_duration);
                    }
                }
                _ => {}
            }
        }

        for (room, duration_val) in table {
            if !reserved.contains(room.as_str()) {
                let room_id = normalize_group_room_id(&Value::String(room.clone()))?;
                if room_id == 0 {
                    continue;
                }
                let duration = parse_duration(Some(duration_val), default_duration)?;
                self.mute_rules.insert(room_id, duration);
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn parses_all_group_door_formats_and_durations() {
        let toml_text = r#"
[main]
default_mute_duration = "2天"

[request_forward]
rules = [
    { receive = 10001, send = 20001 },
    { recive = -10001, send = [-20001, 20002] },
]
pairs = [{ from = "10002", to = "20003" }]

[request_forward.rooms]
10003 = [20004, -20005]

[mute]
default_duration = "1.5小时"
rules = [
    { room = 10001 },
    { room_id = -10002, duration = "30分钟" },
]
rooms = [10003]
10004 = 90
"#;
        let cfg = GroupDoorConfig::from_toml_str(toml_text).expect("valid config");
        assert_eq!(cfg.default_mute_seconds, 5400);
        assert_eq!(
            cfg.request_forwards.get(&-10001),
            Some(&vec![-20001, -20002])
        );
        assert_eq!(cfg.request_forwards.get(&-10002), Some(&vec![-20003]));
        assert_eq!(
            cfg.request_forwards.get(&-10003),
            Some(&vec![-20004, -20005])
        );
        assert_eq!(cfg.mute_rules.get(&-10001), Some(&5400));
        assert_eq!(cfg.mute_rules.get(&-10002), Some(&1800));
        assert_eq!(cfg.mute_rules.get(&-10003), Some(&5400));
        assert_eq!(cfg.mute_rules.get(&-10004), Some(&90));
    }

    #[test]
    fn rejects_invalid_durations_and_bools() {
        assert!(parse_duration(Some(&Value::Boolean(true)), 10).is_err());
        assert!(parse_duration(Some(&Value::Integer(-5)), 10).is_err());
        assert!(parse_duration_str("10weeks").is_err());
        assert_eq!(
            parse_duration(Some(&Value::String(String::new())), 42),
            Ok(42)
        );
        assert_eq!(parse_duration_str("2d"), Ok(172_800));
    }

    #[test]
    fn missing_config_disables_group_door_cleanly() {
        let outcome = load_group_door_config(Some(Path::new("nonexistent_group_door.toml")), None);
        assert!(matches!(outcome, ConfigLoadOutcome::Disabled { .. }));
        assert!(outcome.into_config().mute_rules.is_empty());
    }
}
