//! Noticer 0.5.0 配置：全局限额、单账号令牌与房间白名单。
//!
//! 新格式（推荐，对应 ica-native `[noticer]` + 账号令牌语义，但只支持单账号）：
//!
//! ```toml
//! [noticer]
//! host = "127.0.0.1"
//! port = 10020
//! token = "强随机令牌"
//! queue_capacity = 256
//!
//! [noticer.rooms.notice]
//! room_id = -10001
//! description = "项目提醒群"
//! ```
//!
//! 仍兼容旧版 `[main]` + `[rooms]` 配置：`auth_token` 与 `direct_token` 都视为
//! 同一账号的有效令牌；两者都为空时保持旧版免鉴权行为。房间条目的 `id`/`desc`
//! 与 `room_id`/`description` 两种写法都接受。

use std::{collections::BTreeMap, fmt, fs, path::Path, time::Duration};

use subtle::ConstantTimeEq;
use thiserror::Error;
use toml::Value;

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 10020;
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;
pub const DEFAULT_SEND_TIMEOUT_SECONDS: f64 = 60.0;
pub const DEFAULT_RETRY_ATTEMPTS: usize = 3;
pub const DEFAULT_RETRY_DELAY_SECONDS: f64 = 1.0;
/// 默认请求体上限（72 MiB）。
pub const DEFAULT_MAX_BODY_SIZE_BYTES: usize = 72 * 1024 * 1024;
/// 默认单张图片上限（8 MiB）。
pub const DEFAULT_MAX_IMAGE_SIZE_BYTES: usize = 8 * 1024 * 1024;
/// 默认单次请求图片数量上限。
pub const DEFAULT_MAX_IMAGE_COUNT: usize = 9;
/// 默认单次请求图片总大小上限（48 MiB）。
pub const DEFAULT_MAX_TOTAL_IMAGE_SIZE_BYTES: usize = 48 * 1024 * 1024;
/// 默认待发送图片队列字节上限（128 MiB）。
pub const DEFAULT_MAX_QUEUED_IMAGE_BYTES: usize = 128 * 1024 * 1024;
pub const DEFAULT_IDEMPOTENCY_TTL_SECONDS: u64 = 10 * 60;
pub const DEFAULT_IDEMPOTENCY_MAX_ENTRIES: usize = 2048;

/// 请求体大小硬上限（512 MiB）。
pub const HARD_MAX_BODY_SIZE: usize = 512 * 1024 * 1024;
/// 单张图片大小硬上限（64 MiB）。
pub const HARD_MAX_IMAGE_SIZE: usize = 64 * 1024 * 1024;
/// 单次请求图片数量硬上限。
pub const HARD_MAX_IMAGE_COUNT: usize = 32;
/// 单次请求图片总大小硬上限（512 MiB）。
pub const HARD_MAX_TOTAL_IMAGE_SIZE: usize = 512 * 1024 * 1024;
/// 队列中待发送图片的字节总量硬上限（1 GiB）。
pub const HARD_MAX_QUEUED_IMAGE_BYTES: usize = 1024 * 1024 * 1024;
/// 待发送队列容量硬上限（按任务个数计）。
pub const HARD_MAX_QUEUE_CAPACITY: usize = 4096;
/// 单次发送超时硬上限（秒）。
pub const HARD_MAX_SEND_TIMEOUT_SECONDS: f64 = 300.0;
/// 发送重试次数硬上限。
pub const HARD_MAX_RETRY_ATTEMPTS: usize = 16;
/// 重试间隔硬上限（秒）。
pub const HARD_MAX_RETRY_DELAY_SECONDS: f64 = 30.0;
/// 幂等记录存活时间硬上限（秒，24 小时）。
pub const HARD_MAX_IDEMPOTENCY_TTL_SECONDS: u64 = 24 * 60 * 60;
/// 幂等记录条数硬上限。
pub const HARD_MAX_IDEMPOTENCY_ENTRIES: usize = 65536;
/// 账号 Bearer 令牌最大长度（字符数）。
pub const HARD_MAX_TOKEN_LENGTH: usize = 1024;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("读取配置文件失败: {0}")]
    Read(#[from] std::io::Error),
    #[error("解析 TOML 配置失败: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("配置校验失败: {0}")]
    Invalid(String),
}

/// 与 0.5.0 对齐的全局参数、限额与队列/超时/幂等默认值。
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub queue_capacity: usize,
    pub send_timeout_seconds: f64,
    pub retry_attempts: usize,
    pub retry_delay_seconds: f64,
    pub max_body_size_bytes: usize,
    pub max_image_size_bytes: usize,
    pub max_image_count: usize,
    pub max_total_image_size_bytes: usize,
    pub max_queued_image_bytes: usize,
    pub idempotency_ttl_seconds: u64,
    pub idempotency_max_entries: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_owned(),
            port: DEFAULT_PORT,
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            send_timeout_seconds: DEFAULT_SEND_TIMEOUT_SECONDS,
            retry_attempts: DEFAULT_RETRY_ATTEMPTS,
            retry_delay_seconds: DEFAULT_RETRY_DELAY_SECONDS,
            max_body_size_bytes: DEFAULT_MAX_BODY_SIZE_BYTES,
            max_image_size_bytes: DEFAULT_MAX_IMAGE_SIZE_BYTES,
            max_image_count: DEFAULT_MAX_IMAGE_COUNT,
            max_total_image_size_bytes: DEFAULT_MAX_TOTAL_IMAGE_SIZE_BYTES,
            max_queued_image_bytes: DEFAULT_MAX_QUEUED_IMAGE_BYTES,
            idempotency_ttl_seconds: DEFAULT_IDEMPOTENCY_TTL_SECONDS,
            idempotency_max_entries: DEFAULT_IDEMPOTENCY_MAX_ENTRIES,
        }
    }
}

/// 一个命名房间：别名到 QQ 会话 ID 的映射（负数群聊，正数私聊）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomConfig {
    pub room_id: i64,
    pub description: String,
}

pub struct Config {
    /// 是否启用本地 HTTP 服务；显式 `enabled = false` 时插件仍运行命令，但不监听端口。
    pub enabled: bool,
    pub settings: Settings,
    /// 有效 Bearer 令牌（去除首尾空白后、去重）。单账号：新格式只有一枚 token；
    /// 旧格式把 auth_token/direct_token 合并为同一账号的兼容令牌。
    pub tokens: Vec<String>,
    /// 是否要求 Bearer。新格式恒为 true；旧格式在两枚令牌都为空时为 false（旧版免鉴权）。
    pub auth_required: bool,
    pub rooms: BTreeMap<String, RoomConfig>,
    pub legacy_format: bool,
    /// 解析阶段收集的严格校验错误；非空时 validate 失败、服务不启动。
    invalid: Vec<String>,
}

/// 手写 Debug：只输出令牌数量，绝不把令牌明文写入日志或调试字符串。
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("enabled", &self.enabled)
            .field("settings", &self.settings)
            .field(
                "tokens",
                &format!("<{} token(s) redacted>", self.tokens.len()),
            )
            .field("auth_required", &self.auth_required)
            .field("rooms", &self.rooms)
            .field("legacy_format", &self.legacy_format)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            settings: Settings::default(),
            tokens: Vec::new(),
            auth_required: false,
            rooms: BTreeMap::new(),
            legacy_format: true,
            invalid: Vec::new(),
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
        let mut warnings = Vec::new();
        let config = if let Some(section) = root.get("noticer") {
            Self::parse_new(&root, section, &mut warnings)
        } else {
            Self::parse_legacy(&root, &mut warnings)
        };
        Ok((config, warnings))
    }

    fn parse_new(root: &toml::Table, section: &Value, _warnings: &mut Vec<String>) -> Self {
        let mut config = Self {
            legacy_format: false,
            auth_required: true,
            ..Self::default()
        };
        let mut errors = Vec::new();
        let Value::Table(table) = section else {
            config.invalid.push("noticer 必须是表".to_owned());
            return config;
        };
        if let Some(value) = table.get("enabled") {
            match value.as_bool() {
                Some(enabled) => config.enabled = enabled,
                None => errors.push("noticer.enabled 必须是布尔值".to_owned()),
            }
        }
        config.settings = parse_settings(table, "noticer", &mut errors, ParseMode::Strict);
        match table.get("token") {
            None => {}
            Some(Value::String(raw)) => {
                let token = raw.trim();
                if !token.is_empty() {
                    config.tokens.push(token.to_owned());
                }
            }
            Some(_) => errors.push("noticer.token 必须是字符串".to_owned()),
        }
        let rooms_value = table.get("rooms").or_else(|| root.get("rooms"));
        if let Some(rooms_value) = rooms_value {
            config.rooms = parse_rooms(
                rooms_value,
                "noticer.rooms",
                true,
                &mut errors,
                &mut Vec::new(),
            );
        }
        config.invalid = errors;
        config
    }

    fn parse_legacy(root: &toml::Table, warnings: &mut Vec<String>) -> Self {
        let mut config = Self {
            legacy_format: true,
            auth_required: false,
            ..Self::default()
        };
        if let Some(main) = root.get("main") {
            if let Value::Table(table) = main {
                config.settings =
                    parse_settings(table, "main", &mut Vec::new(), ParseMode::Lenient(warnings));
                for key in ["auth_token", "direct_token"] {
                    match table.get(key) {
                        None => {}
                        Some(Value::String(raw)) => {
                            let token = raw.trim();
                            if !token.is_empty()
                                && !config.tokens.iter().any(|existing| existing == token)
                            {
                                config.tokens.push(token.to_owned());
                            }
                        }
                        Some(_) => warnings.push(format!("{key} 不是字符串，已忽略")),
                    }
                }
            } else {
                warnings.push("main 不是表，已使用默认配置".to_owned());
            }
        }
        config.auth_required = !config.tokens.is_empty();
        if let Some(rooms) = root.get("rooms") {
            config.rooms = parse_rooms(rooms, "rooms", false, &mut Vec::new(), warnings);
        }
        config
    }

    /// 校验生效配置；未启用或旧格式免鉴权配置直接放行。错误文案不包含令牌。
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }
        if !self.invalid.is_empty() {
            return Err(ConfigError::Invalid(self.invalid.join("；")));
        }
        let settings = &self.settings;
        let fail =
            |message: String| -> Result<(), ConfigError> { Err(ConfigError::Invalid(message)) };
        if settings.host.trim().is_empty() {
            return fail("noticer host 不能为空".to_owned());
        }
        if settings.queue_capacity == 0 || settings.queue_capacity > HARD_MAX_QUEUE_CAPACITY {
            return fail(format!(
                "noticer queue_capacity 必须在 1..={HARD_MAX_QUEUE_CAPACITY}"
            ));
        }
        if !settings.send_timeout_seconds.is_finite()
            || !(1.0..=HARD_MAX_SEND_TIMEOUT_SECONDS).contains(&settings.send_timeout_seconds)
        {
            return fail(format!(
                "noticer send_timeout_seconds 必须在 1..={HARD_MAX_SEND_TIMEOUT_SECONDS}"
            ));
        }
        if settings.retry_attempts == 0 || settings.retry_attempts > HARD_MAX_RETRY_ATTEMPTS {
            return fail(format!(
                "noticer retry_attempts 必须在 1..={HARD_MAX_RETRY_ATTEMPTS}"
            ));
        }
        if !settings.retry_delay_seconds.is_finite()
            || !(0.0..=HARD_MAX_RETRY_DELAY_SECONDS).contains(&settings.retry_delay_seconds)
        {
            return fail(format!(
                "noticer retry_delay_seconds 必须在 0..={HARD_MAX_RETRY_DELAY_SECONDS}"
            ));
        }
        if !(1..=HARD_MAX_BODY_SIZE).contains(&settings.max_body_size_bytes) {
            return fail(format!(
                "noticer max_body_size_bytes 必须在 1..={HARD_MAX_BODY_SIZE}"
            ));
        }
        if !(1..=HARD_MAX_IMAGE_SIZE).contains(&settings.max_image_size_bytes) {
            return fail(format!(
                "noticer max_image_size_bytes 必须在 1..={HARD_MAX_IMAGE_SIZE}"
            ));
        }
        if !(1..=HARD_MAX_IMAGE_COUNT).contains(&settings.max_image_count) {
            return fail(format!(
                "noticer max_image_count 必须在 1..={HARD_MAX_IMAGE_COUNT}"
            ));
        }
        if settings.max_total_image_size_bytes < settings.max_image_size_bytes
            || settings.max_total_image_size_bytes > HARD_MAX_TOTAL_IMAGE_SIZE
        {
            return fail(format!(
                "noticer max_total_image_size_bytes 必须不小于单图上限且不超过 {HARD_MAX_TOTAL_IMAGE_SIZE}"
            ));
        }
        if settings.max_queued_image_bytes < settings.max_total_image_size_bytes
            || settings.max_queued_image_bytes > HARD_MAX_QUEUED_IMAGE_BYTES
        {
            return fail(format!(
                "noticer max_queued_image_bytes 必须不小于多图总上限且不超过 {HARD_MAX_QUEUED_IMAGE_BYTES}"
            ));
        }
        if settings.idempotency_ttl_seconds == 0
            || settings.idempotency_ttl_seconds > HARD_MAX_IDEMPOTENCY_TTL_SECONDS
        {
            return fail(format!(
                "noticer idempotency_ttl_seconds 必须在 1..={HARD_MAX_IDEMPOTENCY_TTL_SECONDS}"
            ));
        }
        if settings.idempotency_max_entries == 0
            || settings.idempotency_max_entries > HARD_MAX_IDEMPOTENCY_ENTRIES
        {
            return fail(format!(
                "noticer idempotency_max_entries 必须在 1..={HARD_MAX_IDEMPOTENCY_ENTRIES}"
            ));
        }
        if self.auth_required && self.tokens.is_empty() {
            return fail("启用 noticer 时至少需要配置一个 token".to_owned());
        }
        for token in &self.tokens {
            if token.is_empty()
                || token.chars().count() > HARD_MAX_TOKEN_LENGTH
                || token.chars().any(char::is_control)
            {
                return fail("noticer 的 token 不能为空、不能超长或包含控制字符".to_owned());
            }
        }
        for (name, room) in &self.rooms {
            if name.trim().is_empty() || name.trim() != name {
                return fail("noticer 的房间名不能为空或包含首尾空白".to_owned());
            }
            if room.room_id == 0 {
                return fail(format!("noticer 房间 {name} 的 room_id 不能为 0"));
            }
        }
        Ok(())
    }

    pub fn send_timeout(&self) -> Duration {
        Duration::from_secs_f64(self.settings.send_timeout_seconds)
    }

    pub fn retry_delay(&self) -> Duration {
        Duration::from_secs_f64(self.settings.retry_delay_seconds)
    }

    /// 常量时间比较：给定 Bearer 令牌是否属于本账号。
    pub fn token_matches(&self, supplied: &str) -> bool {
        self.tokens.iter().fold(0_u8, |matched, token| {
            matched | u8::from(bool::from(supplied.as_bytes().ct_eq(token.as_bytes())))
        }) == 1
    }

    pub fn room_id(&self, name: &str) -> Option<i64> {
        self.rooms.get(name).map(|entry| entry.room_id)
    }

    pub fn room_names_str(&self) -> String {
        self.rooms.keys().cloned().collect::<Vec<_>>().join(", ")
    }
}

enum ParseMode<'a> {
    Strict,
    Lenient(&'a mut Vec<String>),
}

fn parse_settings(
    table: &toml::Table,
    section: &str,
    errors: &mut Vec<String>,
    mode: ParseMode<'_>,
) -> Settings {
    let mut settings = Settings::default();
    let mut problems = Vec::new();
    if let Some(value) = table.get("host") {
        match value.as_str() {
            Some(host) if !host.trim().is_empty() => settings.host = host.trim().to_owned(),
            Some(_) => problems.push(format!("{section}.host 不能为空；使用默认值")),
            None => problems.push(format!("{section}.host 必须是字符串；使用默认值")),
        }
    }
    if let Some(value) = table.get("port") {
        match value.as_integer().and_then(|port| u16::try_from(port).ok()) {
            Some(port) => settings.port = port,
            None => problems.push(format!(
                "{section}.port 必须是 0..=65535 的整数；使用默认值"
            )),
        }
    }
    read_usize(
        table,
        "queue_capacity",
        section,
        &mut settings.queue_capacity,
        &mut problems,
    );
    read_f64(
        table,
        "send_timeout_seconds",
        section,
        &mut settings.send_timeout_seconds,
        &mut problems,
    );
    read_usize(
        table,
        "retry_attempts",
        section,
        &mut settings.retry_attempts,
        &mut problems,
    );
    read_f64(
        table,
        "retry_delay_seconds",
        section,
        &mut settings.retry_delay_seconds,
        &mut problems,
    );
    read_usize(
        table,
        "max_body_size_bytes",
        section,
        &mut settings.max_body_size_bytes,
        &mut problems,
    );
    read_usize(
        table,
        "max_image_size_bytes",
        section,
        &mut settings.max_image_size_bytes,
        &mut problems,
    );
    read_usize(
        table,
        "max_image_count",
        section,
        &mut settings.max_image_count,
        &mut problems,
    );
    read_usize(
        table,
        "max_total_image_size_bytes",
        section,
        &mut settings.max_total_image_size_bytes,
        &mut problems,
    );
    read_usize(
        table,
        "max_queued_image_bytes",
        section,
        &mut settings.max_queued_image_bytes,
        &mut problems,
    );
    read_u64(
        table,
        "idempotency_ttl_seconds",
        section,
        &mut settings.idempotency_ttl_seconds,
        &mut problems,
    );
    read_usize(
        table,
        "idempotency_max_entries",
        section,
        &mut settings.idempotency_max_entries,
        &mut problems,
    );
    match mode {
        ParseMode::Strict => errors.extend(problems),
        ParseMode::Lenient(warnings) => warnings.extend(problems),
    }
    settings
}

fn read_usize(
    table: &toml::Table,
    key: &str,
    section: &str,
    slot: &mut usize,
    problems: &mut Vec<String>,
) {
    if let Some(value) = table.get(key) {
        match value
            .as_integer()
            .and_then(|number| usize::try_from(number).ok())
        {
            Some(number) => *slot = number,
            None => problems.push(format!("{section}.{key} 必须是非负整数")),
        }
    }
}

fn read_u64(
    table: &toml::Table,
    key: &str,
    section: &str,
    slot: &mut u64,
    problems: &mut Vec<String>,
) {
    if let Some(value) = table.get(key) {
        match value
            .as_integer()
            .and_then(|number| u64::try_from(number).ok())
        {
            Some(number) => *slot = number,
            None => problems.push(format!("{section}.{key} 必须是非负整数")),
        }
    }
}

fn read_f64(
    table: &toml::Table,
    key: &str,
    section: &str,
    slot: &mut f64,
    problems: &mut Vec<String>,
) {
    if let Some(value) = table.get(key) {
        let number = value
            .as_float()
            .or_else(|| value.as_integer().map(|number| number as f64));
        match number {
            Some(number) => *slot = number,
            None => problems.push(format!("{section}.{key} 必须是数字")),
        }
    }
}

/// 解析房间表。严格模式（新格式）把问题记入 errors；兼容模式跳过坏条目并写 warning。
fn parse_rooms(
    value: &Value,
    section: &str,
    strict: bool,
    errors: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> BTreeMap<String, RoomConfig> {
    let mut rooms = BTreeMap::new();
    let Value::Table(table) = value else {
        if strict {
            errors.push(format!("{section} 必须是表"));
        } else {
            warnings.push("rooms 必须是表，已忽略".to_owned());
        }
        return rooms;
    };
    for (name, raw) in table {
        let Some(entry) = raw.as_table() else {
            let message = format!("{section}.{name} 必须是表");
            if strict {
                errors.push(message);
            } else {
                warnings.push(message);
            }
            continue;
        };
        let name_ok = !name.trim().is_empty() && name.trim() == name;
        if !name_ok {
            let message = format!("{section} 的房间名不能为空或包含首尾空白");
            if strict {
                errors.push(message);
            } else {
                warnings.push(message);
            }
            continue;
        }
        let raw_id = entry.get("room_id").or_else(|| entry.get("id"));
        let room_id = match raw_id {
            Some(value) => match value.as_integer() {
                Some(id) => id,
                None => {
                    let message = format!("{section}.{name} 的 room_id 必须是整数");
                    if strict {
                        errors.push(message);
                    } else {
                        warnings.push(message);
                    }
                    continue;
                }
            },
            None => {
                let message = format!("{section}.{name} 缺少 room_id");
                if strict {
                    errors.push(message);
                } else {
                    warnings.push(message);
                }
                continue;
            }
        };
        if room_id == 0 {
            let message = format!("{section}.{name} 的 room_id 不能为 0");
            if strict {
                errors.push(message);
            } else {
                warnings.push(message);
            }
            continue;
        }
        let raw_description = entry.get("description").or_else(|| entry.get("desc"));
        let description = match raw_description {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => {
                let message = format!("{section}.{name} 的 description 必须是字符串");
                if strict {
                    errors.push(message);
                    String::new()
                } else {
                    warnings.push(message);
                    String::new()
                }
            }
        };
        rooms.insert(
            name.clone(),
            RoomConfig {
                room_id,
                description,
            },
        );
    }
    rooms
}
