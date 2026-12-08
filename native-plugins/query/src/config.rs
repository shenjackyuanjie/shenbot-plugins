//! 查询插件配置加载，兼容 `sr_info.toml` 与 `hm_market.toml` 的 `[main]` 结构。

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use thiserror::Error;

pub const DEFAULT_SR_API_URL: &str = "http://192.168.3.52:10002";
pub const DEFAULT_HM_API_URL: &str = "https://ddns.shenjack.top:10003";

pub const SR_CONFIG_FILENAME: &str = "sr_info.toml";
pub const HM_CONFIG_FILENAME: &str = "hm_market.toml";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("读取配置文件 {path} 失败: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("解析配置文件 {path} 失败: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawApiFile {
    main: Option<RawApiSection>,
    #[serde(flatten)]
    flat: RawApiSection,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawApiSection {
    api_url: Option<String>,
}

/// 合并后的查询插件配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryConfig {
    pub sr_api_url: String,
    pub hm_api_url: String,
}

impl Default for QueryConfig {
    fn default() -> Self {
        Self {
            sr_api_url: DEFAULT_SR_API_URL.to_owned(),
            hm_api_url: DEFAULT_HM_API_URL.to_owned(),
        }
    }
}

impl QueryConfig {
    /// 按优先级加载 `sr_info` 与 `hm_market` 配置：
    /// 1. 显式指定的 `--sr-config` / `--hm-config`（文件不存在时报错）
    /// 2. `--config-dir` 下的 `sr_info.toml` / `hm_market.toml`（文件缺省时回退默认值）
    /// 3. 内置默认值
    pub fn load(
        config_dir: Option<&Path>,
        sr_config: Option<&Path>,
        hm_config: Option<&Path>,
    ) -> Result<(Self, Vec<String>), ConfigError> {
        let mut warnings = Vec::new();
        let sr_api_url = load_api_url(
            "sr_info",
            sr_config,
            config_dir.map(|dir| dir.join(SR_CONFIG_FILENAME)),
            DEFAULT_SR_API_URL,
            &mut warnings,
        )?;
        let hm_api_url = load_api_url(
            "hm_market",
            hm_config,
            config_dir.map(|dir| dir.join(HM_CONFIG_FILENAME)),
            DEFAULT_HM_API_URL,
            &mut warnings,
        )?;

        Ok((
            Self {
                sr_api_url,
                hm_api_url,
            },
            warnings,
        ))
    }
}

fn load_api_url(
    label: &str,
    explicit_path: Option<&Path>,
    dir_fallback: Option<PathBuf>,
    default_url: &str,
    warnings: &mut Vec<String>,
) -> Result<String, ConfigError> {
    let (path, required) = match explicit_path {
        Some(path) => (path.to_path_buf(), true),
        None => match dir_fallback {
            Some(path) => (path, false),
            None => return Ok(default_url.to_owned()),
        },
    };

    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if !required && err.kind() == std::io::ErrorKind::NotFound => {
            warnings.push(format!(
                "{label}：未找到配置文件 {}，使用默认 api_url",
                path.display()
            ));
            return Ok(default_url.to_owned());
        }
        Err(source) => return Err(ConfigError::Read { path, source }),
    };

    let raw: RawApiFile = toml::from_str(&content).map_err(|source| ConfigError::Parse {
        path: path.clone(),
        source,
    })?;

    let configured = raw
        .main
        .and_then(|section| section.api_url)
        .or(raw.flat.api_url);

    match configured {
        Some(url) => {
            let normalized = url.trim().trim_end_matches('/').to_owned();
            if normalized.is_empty() {
                warnings.push(format!(
                    "{label}：配置文件 {} 中的 api_url 为空，回退默认值",
                    path.display()
                ));
                Ok(default_url.to_owned())
            } else {
                Ok(normalized)
            }
        }
        None => Ok(default_url.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{DEFAULT_HM_API_URL, DEFAULT_SR_API_URL, QueryConfig};

    fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "query_ext_cfg_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_config_dir_with_fallback_and_explicit_override() {
        let dir = unique_temp_dir("dir_override");
        fs::write(
            dir.join("sr_info.toml"),
            "[main]\napi_url = \"http://sr.example.invalid:10002/\"\n",
        )
        .unwrap();
        let custom_hm = dir.join("custom_hm.toml");
        fs::write(
            &custom_hm,
            "[main]\napi_url = \"https://hm.example.invalid:10003\"\n",
        )
        .unwrap();

        // config-dir 仅存在 sr_info.toml 时，hm_market 自动回退默认值并给出告警
        let (cfg, warnings) = QueryConfig::load(Some(&dir), None, None).unwrap();
        assert_eq!(cfg.sr_api_url, "http://sr.example.invalid:10002");
        assert_eq!(cfg.hm_api_url, DEFAULT_HM_API_URL);
        assert_eq!(warnings.len(), 1);

        // 显式 --hm-config 覆盖 config-dir 查找
        let (cfg, warnings) = QueryConfig::load(Some(&dir), None, Some(&custom_hm)).unwrap();
        assert_eq!(cfg.sr_api_url, "http://sr.example.invalid:10002");
        assert_eq!(cfg.hm_api_url, "https://hm.example.invalid:10003");
        assert!(warnings.is_empty());

        // 全部省略时使用内置默认值
        let (defaults, warnings) = QueryConfig::load(None, None, None).unwrap();
        assert_eq!(defaults.sr_api_url, DEFAULT_SR_API_URL);
        assert_eq!(defaults.hm_api_url, DEFAULT_HM_API_URL);
        assert!(warnings.is_empty());

        // 显式路径不存在时返回错误
        let missing = dir.join("missing.toml");
        assert!(QueryConfig::load(None, Some(&missing), None).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
