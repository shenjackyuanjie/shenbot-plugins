//! 共享的 DSH Codex 凭据只读加载与 HTTP(S) 代理校验（供 `codex` 与 `image` 共用，避免业务插件互相耦合）。

use std::{
    fmt,
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use url::Url;

const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const LOGIN_HELP: &str = "请启动 DSH，在「设置 → Codex 订阅」刷新额度或重新登录后再试。";

#[derive(Clone)]
pub struct DshLogin {
    pub access: String,
    pub account_id: String,
    pub owner_id: String,
}

impl fmt::Debug for DshLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DshLogin").finish_non_exhaustive()
    }
}

pub fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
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

/// 读取 DSH 账号库。`pinned_email` 非空时只按 `credential.email` 匹配（忽略首尾空白与 ASCII 大小写）
/// 并固定使用该账号；为空时沿用 `activeId`。两种模式失败后都不会回退到其他账号。
pub fn read_login_from_path(
    path: &Path,
    now_secs: f64,
    pinned_email: &str,
) -> Result<DshLogin, String> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err("未找到 DSH 登录文件，请检查插件的 dsh_home 配置。".into());
        }
        Err(_) => {
            return Err("暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。".into());
        }
    };
    let mut raw = Vec::new();
    if file
        .take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        return Err("暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。".into());
    }
    if raw.len() > MAX_FILE_BYTES {
        return Err("DSH 登录文件超出大小限制，请检查 dsh_home 配置。".into());
    }
    let text = String::from_utf8(raw)
        .map_err(|_| "暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。".to_owned())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let data: serde_norway::Value = serde_norway::from_str(text)
        .map_err(|_| "暂时无法读取 DSH 登录文件，请稍后重试并检查文件权限。".to_owned())?;

    let root = data
        .as_mapping()
        .ok_or_else(|| "DSH 登录文件格式不兼容，请更新查询插件。".to_owned())?;
    if root.get("version").and_then(|v| v.as_i64()) != Some(1) {
        return Err("DSH 登录文件格式不兼容，请更新查询插件。".into());
    }
    let record = root
        .get("records")
        .and_then(|v| v.as_mapping())
        .and_then(|m| m.get("codex-subscription/accounts"))
        .ok_or_else(|| format!("DSH 尚无 Codex 订阅账号库。{LOGIN_HELP}"))?;
    let rec_map = record
        .as_mapping()
        .ok_or_else(|| "DSH Codex 账号库格式不兼容，请更新查询插件。".to_owned())?;
    if rec_map.get("kind").and_then(|v| v.as_str()) != Some("grant") {
        return Err("DSH Codex 账号库格式不兼容，请更新查询插件。".into());
    }
    let payload = rec_map
        .get("payload")
        .and_then(|v| v.as_mapping())
        .ok_or_else(|| "DSH Codex 账号库格式不兼容，请更新查询插件。".to_owned())?;
    if payload.get("version").and_then(|v| v.as_i64()) != Some(1) {
        return Err("DSH Codex 账号库格式不兼容，请更新查询插件。".into());
    }
    let accounts = payload
        .get("accounts")
        .and_then(|v| v.as_sequence())
        .ok_or_else(|| "DSH Codex 账号库格式不兼容，请更新查询插件。".to_owned())?;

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
            .ok_or_else(|| "DSH Codex 账号库格式不兼容，请更新查询插件。".to_owned())?;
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
        return Err(message.into());
    }
    let account = selected[0];
    let incomplete = || -> String {
        let who = if pinned {
            "DSH 配置账号"
        } else {
            "DSH 当前账号"
        };
        format!("{who}的 Codex 登录态不完整。{LOGIN_HELP}")
    };
    let cred = account
        .get("credential")
        .and_then(|v| v.as_mapping())
        .ok_or_else(incomplete)?;
    if cred.get("type").and_then(|v| v.as_str()) != Some("oauth") {
        return Err(incomplete());
    }
    let access = cred
        .get("access")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(incomplete)?;
    let account_id = cred
        .get("accountId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(incomplete)?;
    let expires = cred
        .get("expires")
        .and_then(yaml_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(incomplete)?;
    if expires <= now_secs * 1000.0 {
        let message = if pinned {
            format!("DSH 配置账号的 Codex 登录已过期。{LOGIN_HELP}")
        } else {
            format!("DSH 的 Codex 登录已过期。{LOGIN_HELP}")
        };
        return Err(message);
    }
    let owner_id = account
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(account_id)
        .to_owned();
    Ok(DshLogin {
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

fn default_dsh_dir() -> PathBuf {
    user_home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".dsh")
}

fn user_home_dir() -> Option<PathBuf> {
    if cfg!(unix) {
        return std::env::home_dir().filter(|p| !p.as_os_str().is_empty());
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_env_and_tilde(raw: &str) -> PathBuf {
    if (raw.starts_with("~/") || raw.starts_with("~\\") || raw == "~")
        && let Some(home) = user_home_dir()
    {
        return home.join(raw[1..].trim_start_matches(['/', '\\']));
    }
    PathBuf::from(raw)
}
