//! 订阅查询与账单配置。绘图字段由 image-ext 独立读取。
use std::{
    collections::BTreeSet,
    fmt, fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use url::Url;

#[derive(Deserialize)]
struct ConfigFile {
    main: Option<Settings>,
    #[serde(flatten)]
    flat: Settings,
}

#[derive(Clone, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub allowed_groups: BTreeSet<i64>,
    #[serde(default)]
    pub alert_groups: BTreeSet<i64>,
    #[serde(default)]
    pub dsh_home: String,
    #[serde(default)]
    pub dsh_account_email: String,
    #[serde(default = "default_seconds")]
    pub timeout_seconds: u64,
    #[serde(default = "default_seconds")]
    pub cooldown_seconds: u64,
    #[serde(default)]
    pub openai_usage_api_key: String,
    #[serde(default)]
    pub openai_proxy: String,
}

fn default_seconds() -> u64 {
    15
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("allowed_groups", &self.allowed_groups)
            .field("alert_groups", &self.alert_groups)
            .field("dsh_home", &self.dsh_home)
            .field("timeout_seconds", &self.timeout_seconds)
            .field("cooldown_seconds", &self.cooldown_seconds)
            .finish_non_exhaustive()
    }
}

impl Settings {
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|_| "codex：读取配置文件失败")?;
        Self::from_toml_str(&content)
    }

    pub fn from_toml_str(content: &str) -> Result<Self, String> {
        let parsed: ConfigFile =
            toml::from_str(content).map_err(|_| "codex：解析 TOML 配置失败")?;
        let mut raw = parsed.main.unwrap_or(parsed.flat);
        if raw.allowed_groups.contains(&0) {
            return Err("codex：allowed_groups 必须为非零整数群号列表".into());
        }
        if raw.alert_groups.contains(&0) {
            return Err("codex：alert_groups 必须为非零整数群号列表".into());
        }

        if !(1..=60).contains(&raw.timeout_seconds) {
            return Err("codex：timeout_seconds 必须为 1-60 的整数".into());
        }
        if !(1..=3600).contains(&raw.cooldown_seconds) {
            return Err("codex：cooldown_seconds 必须为 1-3600 的整数".into());
        }

        raw.openai_proxy = raw.openai_proxy.trim().to_owned();
        if !raw.openai_proxy.is_empty() && !is_valid_http_proxy(&raw.openai_proxy) {
            return Err("codex：openai_proxy 需为带端口的 HTTP(S) 代理地址".into());
        }
        raw.dsh_account_email = raw.dsh_account_email.trim().to_owned();
        raw.openai_usage_api_key = raw.openai_usage_api_key.trim().to_owned();
        raw.allowed_groups = raw.allowed_groups.into_iter().map(i64::abs).collect();
        raw.alert_groups = if raw.alert_groups.is_empty() {
            raw.allowed_groups.clone()
        } else {
            raw.alert_groups.into_iter().map(i64::abs).collect()
        };
        Ok(raw)
    }

    pub fn resolve_dsh_credentials_path(&self) -> PathBuf {
        resolve_dsh_credentials_path(&self.dsh_home)
    }
}

pub fn resolve_dsh_credentials_path(dsh_home: &str) -> PathBuf {
    let base = if !dsh_home.trim().is_empty() {
        expand_env_and_tilde(dsh_home.trim())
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

pub fn is_valid_http_proxy(proxy: &str) -> bool {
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
openai_usage_api_key = "sk-admin-secret"
openai_proxy = "http://user:proxypass@127.0.0.1:7897"
"#;
        let settings = Settings::from_toml_str(toml).unwrap();

        assert_eq!(
            settings.allowed_groups.iter().copied().collect::<Vec<_>>(),
            vec![789, 123456]
        );
        assert_eq!(settings.alert_groups, settings.allowed_groups);
        assert_eq!(settings.dsh_account_email, "account@example.com");
        let debug_text = format!("{settings:?}");
        assert!(!debug_text.contains("account@example.com"));
        for secret in ["supersecret", "sk-admin-secret", "proxypass"] {
            assert!(!debug_text.contains(secret), "Debug output leaked {secret}");
        }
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
