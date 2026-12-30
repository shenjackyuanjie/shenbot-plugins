use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub plugins: Vec<Unit>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub id: String,
    pub library: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub allow_self_reload: bool,
    #[serde(default = "default_timeout")]
    pub drain_timeout_ms: u64,
    #[serde(default = "serial")]
    pub reload_mode: String,
}
fn default_timeout() -> u64 {
    30_000
}
fn serial() -> String {
    "serial".to_owned()
}
impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path).context("读取共享插件清单失败")?;
        let mut cfg: Self = toml::from_str(&raw)
            .map_err(|_| anyhow::anyhow!("共享清单格式错误，需使用 [[plugins]]"))?;
        ensure!(!cfg.plugins.is_empty(), "共享清单为空");
        let dir = path.parent().context("清单没有父目录")?;
        let mut ids = HashSet::new();
        for unit in &mut cfg.plugins {
            ensure!(
                (1..=64).contains(&unit.id.len())
                    && unit
                        .id
                        .bytes()
                        .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'_' | b'-'))
                    && unit.id != "shared"
                    && ids.insert(unit.id.to_ascii_lowercase()),
                "插件 ID 无效或重复"
            );
            ensure!(
                (1..=300_000).contains(&unit.drain_timeout_ms),
                "非法退场时间"
            );
            ensure!(
                matches!(unit.reload_mode.as_str(), "serial" | "overlap"),
                "不支持的重载策略"
            );
            ensure!(
                !matches!(unit.id.as_str(), "noticer" | "ds_monitor" | "admin")
                    || unit.reload_mode == "serial",
                "独占资源插件必须串行更新"
            );
            ensure!(
                unit.library
                    .file_name()
                    .is_some_and(|name| Path::new(name) == unit.library),
                "插件库需为同目录文件名"
            );
            #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
            ensure!(
                unit.library
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("dll")),
                "库必须是 DLL"
            );
            unit.library = dir.join(&unit.library);
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            ensure!(
                unit.library.parent() == Some(dir)
                    && unit.library.extension().is_some_and(|ext| ext == "so"),
                "插件必须是与清单同目录的 .so 文件"
            );
        }
        Ok(cfg)
    }
}
