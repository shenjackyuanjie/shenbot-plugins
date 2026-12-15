//! 配置读取与校验；兼容原 Python `config/codex.toml` 的 `[main]` 结构，密钥不进入 Debug。

use std::{
    collections::BTreeSet,
    fmt, fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use url::Url;

pub const DEFAULT_DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com";
pub const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_TEXT_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_IMAGE_MODEL: &str = "gpt-image-2.6-flare";
pub const DEFAULT_REASONING_EFFORT: &str = "high";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawConfigFile {
    main: Option<RawMainConfig>,
    #[serde(flatten)]
    flat: RawMainConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct RawMainConfig {
    allowed_groups: Vec<i64>,
    alert_groups: Vec<i64>,
    dsh_home: String,
    dsh_account_email: String,
    timeout_seconds: u64,
    cooldown_seconds: u64,
    pg_connection: String,
    deepseek_api_key: String,
    deepseek_base_url: String,
    deepseek_model: String,
    image_backend: String,
    text_backend: String,
    codex_image_model: String,
    openai_text_api_key: String,
    openai_image_api_key: String,
    openai_usage_api_key: String,
    openai_base_url: String,
    openai_text_model: String,
    openai_image_model: String,
    openai_reasoning_effort: String,
    openai_proxy: String,
    image_concurrency: usize,
    image_queue_limit: usize,
}

impl Default for RawMainConfig {
    fn default() -> Self {
        Self {
            allowed_groups: Vec::new(),
            alert_groups: Vec::new(),
            dsh_home: String::new(),
            dsh_account_email: String::new(),
            timeout_seconds: 15,
            cooldown_seconds: 15,
            pg_connection: String::new(),
            deepseek_api_key: String::new(),
            deepseek_base_url: DEFAULT_DEEPSEEK_BASE_URL.into(),
            deepseek_model: DEFAULT_DEEPSEEK_MODEL.into(),
            image_backend: "codex".into(),
            text_backend: "deepseek".into(),
            codex_image_model: DEFAULT_IMAGE_MODEL.into(),
            openai_text_api_key: String::new(),
            openai_image_api_key: String::new(),
            openai_usage_api_key: String::new(),
            openai_base_url: DEFAULT_OPENAI_BASE_URL.into(),
            openai_text_model: DEFAULT_OPENAI_TEXT_MODEL.into(),
            openai_image_model: DEFAULT_IMAGE_MODEL.into(),
            openai_reasoning_effort: DEFAULT_REASONING_EFFORT.into(),
            openai_proxy: String::new(),
            image_concurrency: 3,
            image_queue_limit: 5,
        }
    }
}

#[derive(Clone)]
pub struct Settings {
    pub allowed_groups: BTreeSet<i64>,
    pub alert_groups: BTreeSet<i64>,
    pub dsh_home: String,
    /// 非空时固定查询 DSH 账号库里 credential.email 匹配的账号，不再跟随 activeId。
    pub dsh_account_email: String,
    pub timeout_seconds: u64,
    pub cooldown_seconds: u64,
    pub pg_connection: String,
    pub deepseek_api_key: String,
    pub deepseek_base_url: String,
    pub deepseek_model: String,
    pub image_backend: String,
    pub text_backend: String,
    pub codex_image_model: String,
    pub openai_text_api_key: String,
    pub openai_image_api_key: String,
    pub openai_usage_api_key: String,
    pub openai_base_url: String,
    pub openai_text_model: String,
    pub openai_image_model: String,
    pub openai_reasoning_effort: String,
    pub openai_proxy: String,
    pub image_concurrency: usize,
    pub image_queue_limit: usize,
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("allowed_groups", &self.allowed_groups)
            .field("alert_groups", &self.alert_groups)
            .field("dsh_home", &self.dsh_home)
            .field("timeout_seconds", &self.timeout_seconds)
            .field("cooldown_seconds", &self.cooldown_seconds)
            .field("image_backend", &self.image_backend)
            .field("text_backend", &self.text_backend)
            .field("codex_image_model", &self.codex_image_model)
            .field("openai_base_url", &self.openai_base_url)
            .field("openai_text_model", &self.openai_text_model)
            .field("openai_image_model", &self.openai_image_model)
            .field("openai_reasoning_effort", &self.openai_reasoning_effort)
            .field("image_concurrency", &self.image_concurrency)
            .field("image_queue_limit", &self.image_queue_limit)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub struct ExecutionConfig {
    pub image_backend: String,
    pub image_model: String,
    pub image_base_url: String,
    pub text_backend: String,
    pub text_model: String,
    pub text_base_url: String,
    pub text_reasoning_effort: String,
}

impl Settings {
    pub fn load_from_path(path: &Path) -> Result<(Self, Vec<String>), String> {
        let content = fs::read_to_string(path)
            .map_err(|err| format!("codex：读取配置文件失败（{}）：{err}", path.display()))?;
        Self::from_toml_str(&content)
    }

    pub fn from_toml_str(content: &str) -> Result<(Self, Vec<String>), String> {
        let parsed: RawConfigFile =
            toml::from_str(content).map_err(|err| format!("codex：解析 TOML 配置失败：{err}"))?;
        let raw = parsed.main.unwrap_or(parsed.flat);
        Self::from_raw(raw)
    }

    fn from_raw(raw: RawMainConfig) -> Result<(Self, Vec<String>), String> {
        if raw.allowed_groups.contains(&0) {
            return Err("codex：allowed_groups 必须为非零整数群号列表".into());
        }
        if raw.alert_groups.contains(&0) {
            return Err("codex：alert_groups 必须为非零整数群号列表".into());
        }
        if !(1..=8).contains(&raw.image_concurrency) {
            return Err("codex：image_concurrency 必须为 1-8 的整数".into());
        }
        if raw.image_queue_limit > 50 {
            return Err("codex：image_queue_limit 必须为 0-50 的整数".into());
        }
        if !(1..=60).contains(&raw.timeout_seconds) {
            return Err("codex：timeout_seconds 必须为 1-60 的整数".into());
        }
        if !(1..=3600).contains(&raw.cooldown_seconds) {
            return Err("codex：cooldown_seconds 必须为 1-3600 的整数".into());
        }

        let image_backend = non_empty_or(raw.image_backend, "codex");
        let text_backend = non_empty_or(raw.text_backend, "deepseek");
        if !matches!(image_backend.as_str(), "codex" | "openai")
            || !matches!(text_backend.as_str(), "deepseek" | "openai")
        {
            return Err(
                "codex：image_backend 需为 codex/openai，text_backend 需为 deepseek/openai".into(),
            );
        }

        let openai_base_url = non_empty_or(raw.openai_base_url, DEFAULT_OPENAI_BASE_URL);
        if !matches!(
            openai_base_url.trim_end_matches('/'),
            "https://api.openai.com" | "https://api.openai.com/v1"
        ) {
            return Err("codex：OpenAI 端点仅支持官方 https://api.openai.com/v1".into());
        }

        let openai_reasoning_effort =
            non_empty_or(raw.openai_reasoning_effort, DEFAULT_REASONING_EFFORT);
        if !matches!(
            openai_reasoning_effort.as_str(),
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        ) {
            return Err("codex：OpenAI reasoning effort 配置无效".into());
        }

        let openai_proxy = raw.openai_proxy.trim().to_owned();
        if !openai_proxy.is_empty() && !is_valid_http_proxy(&openai_proxy) {
            // 代理地址可能带凭据，报错不带原值。
            return Err("codex：openai_proxy 需为带端口的 HTTP(S) 代理地址".into());
        }

        let allowed_groups: BTreeSet<i64> = raw.allowed_groups.into_iter().map(i64::abs).collect();
        let alert_groups: BTreeSet<i64> = if raw.alert_groups.is_empty() {
            allowed_groups.clone()
        } else {
            raw.alert_groups.into_iter().map(i64::abs).collect()
        };

        let openai_text_api_key = raw.openai_text_api_key.trim().to_owned();
        let openai_image_api_key = raw.openai_image_api_key.trim().to_owned();
        let mut warnings = Vec::new();
        if text_backend == "openai" && openai_text_api_key.is_empty() {
            warnings.push(
                "codex：text_backend 为 openai 但 openai_text_api_key 未配置，提示词处理不可用"
                    .into(),
            );
        }
        if image_backend == "openai" && openai_image_api_key.is_empty() {
            warnings.push(
                "codex：image_backend 为 openai 但 openai_image_api_key 未配置，生图不可用".into(),
            );
        }

        Ok((
            Self {
                allowed_groups,
                alert_groups,
                dsh_home: raw.dsh_home,
                dsh_account_email: raw.dsh_account_email.trim().to_owned(),
                timeout_seconds: raw.timeout_seconds,
                cooldown_seconds: raw.cooldown_seconds,
                pg_connection: raw.pg_connection,
                deepseek_api_key: raw.deepseek_api_key.trim().to_owned(),
                deepseek_base_url: non_empty_or(raw.deepseek_base_url, DEFAULT_DEEPSEEK_BASE_URL),
                deepseek_model: non_empty_or(raw.deepseek_model, DEFAULT_DEEPSEEK_MODEL),
                image_backend,
                text_backend,
                codex_image_model: non_empty_or(raw.codex_image_model, DEFAULT_IMAGE_MODEL),
                openai_text_api_key,
                openai_image_api_key,
                openai_usage_api_key: raw.openai_usage_api_key.trim().to_owned(),
                openai_base_url,
                openai_text_model: non_empty_or(raw.openai_text_model, DEFAULT_OPENAI_TEXT_MODEL),
                openai_image_model: non_empty_or(raw.openai_image_model, DEFAULT_IMAGE_MODEL),
                openai_reasoning_effort,
                openai_proxy,
                image_concurrency: raw.image_concurrency,
                image_queue_limit: raw.image_queue_limit,
            },
            warnings,
        ))
    }

    /// 仅冻结非秘密字段；密钥始终按用途读取当前配置。
    pub fn execution_config(&self) -> ExecutionConfig {
        let api_root = format!(
            "{}/v1",
            self.openai_base_url
                .trim_end_matches('/')
                .strip_suffix("/v1")
                .unwrap_or_else(|| self.openai_base_url.trim_end_matches('/'))
        );
        let deepseek_root = self
            .deepseek_base_url
            .trim_end_matches('/')
            .strip_suffix("/v1")
            .unwrap_or_else(|| self.deepseek_base_url.trim_end_matches('/'))
            .to_owned();
        ExecutionConfig {
            image_backend: self.image_backend.clone(),
            image_model: if self.image_backend == "openai" {
                self.openai_image_model.clone()
            } else {
                self.codex_image_model.clone()
            },
            image_base_url: if self.image_backend == "openai" {
                api_root.clone()
            } else {
                "https://chatgpt.com/backend-api/codex".into()
            },
            text_backend: self.text_backend.clone(),
            text_model: if self.text_backend == "openai" {
                self.openai_text_model.clone()
            } else {
                self.deepseek_model.clone()
            },
            text_base_url: if self.text_backend == "openai" {
                api_root
            } else {
                deepseek_root
            },
            text_reasoning_effort: if self.text_backend == "openai" {
                self.openai_reasoning_effort.clone()
            } else {
                "high".into()
            },
        }
    }

    pub fn resolve_dsh_credentials_path(&self) -> PathBuf {
        let base = if !self.dsh_home.trim().is_empty() {
            expand_env_and_tilde(self.dsh_home.trim())
        } else if let Ok(env_home) = std::env::var("DSH_HOME") {
            if !env_home.trim().is_empty() {
                expand_env_and_tilde(env_home.trim())
            } else {
                default_dsh_dir()
            }
        } else {
            default_dsh_dir()
        };
        base.join(".credentials.yaml")
    }
}

fn non_empty_or(value: String, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.into()
    } else {
        value
    }
}

fn is_valid_http_proxy(proxy: &str) -> bool {
    let Ok(parsed) = Url::parse(proxy) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && parsed.port_or_known_default().is_some()
        && parsed.port().is_some()
}

fn default_dsh_dir() -> PathBuf {
    user_home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".dsh")
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_env_and_tilde(raw: &str) -> PathBuf {
    let mut expanded = raw.to_owned();
    if (expanded.starts_with("~/") || expanded.starts_with("~\\") || expanded == "~")
        && let Some(home) = user_home_dir()
    {
        let tail = expanded.strip_prefix('~').unwrap_or("");
        let tail = tail.trim_start_matches(['/', '\\']);
        expanded = if tail.is_empty() {
            home.to_string_lossy().into_owned()
        } else {
            home.join(tail).to_string_lossy().into_owned()
        };
    }
    PathBuf::from(expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_debug_excludes_secrets_and_normalizes_groups() {
        let toml = r#"
[main]
allowed_groups = [-123456, 789]
dsh_account_email = "  account@example.com  "
pg_connection = "postgresql://user:supersecret@localhost/db"
deepseek_api_key = "ds-secret-key"
openai_text_api_key = "sk-text-secret"
openai_image_api_key = "sk-img-secret"
openai_usage_api_key = "sk-admin-secret"
openai_proxy = "http://user:proxypass@127.0.0.1:7897"
image_backend = "openai"
text_backend = "openai"
"#;
        let (settings, warnings) = Settings::from_toml_str(toml).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(
            settings.allowed_groups.iter().copied().collect::<Vec<_>>(),
            vec![789, 123456]
        );
        assert_eq!(settings.alert_groups, settings.allowed_groups);
        assert_eq!(settings.dsh_account_email, "account@example.com");
        let debug_text = format!("{settings:?}");
        assert!(!debug_text.contains("account@example.com"));
        for secret in [
            "supersecret",
            "ds-secret-key",
            "sk-text-secret",
            "sk-img-secret",
            "sk-admin-secret",
            "proxypass",
        ] {
            assert!(!debug_text.contains(secret), "Debug output leaked {secret}");
        }
    }

    #[test]
    fn missing_openai_key_warns_without_failing_load() {
        let toml = r#"
[main]
allowed_groups = [123]
image_backend = "openai"
text_backend = "openai"
"#;
        let (_settings, warnings) = Settings::from_toml_str(toml).unwrap();
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("openai_text_api_key"));
        assert!(warnings[1].contains("openai_image_api_key"));
    }

    #[test]
    fn invalid_proxy_rejected_without_echoing_credentials() {
        let toml = r#"
[main]
openai_proxy = "socks5://user:pass@127.0.0.1:1080"
"#;
        let err = Settings::from_toml_str(toml).unwrap_err();
        assert!(!err.contains("pass"));
        assert!(err.contains("openai_proxy"));
    }
}
