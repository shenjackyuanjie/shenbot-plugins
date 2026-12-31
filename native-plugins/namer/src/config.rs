//! 兼容旧插件 namer.toml 的 [main]。配置错误不回显含连接串的 TOML 原文。

use std::{ffi::OsString, fs, path::PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use clap::Parser;

use crate::Settings;

#[derive(Parser)]
#[command(name = "namer", about = "Shenbot 原生插件：名竞小工具")]
struct Args {
    /// 原插件 namer.toml 的路径。
    #[arg(long, conflicts_with = "config_dir")]
    config: Option<PathBuf>,
    /// 配置目录，读取其中的 namer.toml。
    #[arg(long)]
    config_dir: Option<PathBuf>,
    /// 含 md5/md5-api.js 的 namerena_support 目录。
    #[arg(long)]
    support_dir: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            use_bun: false,
            telemetry: true,
            pg_connection: String::new(),
            use_tswn_compare: true,
            tswn_cli_path: String::new(),
            tswn_assets_path: String::new(),
            support_dir: "../plugins/namerena_support".into(),
            max_concurrent: 2,
        }
    }
}

pub(super) fn load(args: Vec<OsString>) -> Result<Settings> {
    let args = Args::try_parse_from(std::iter::once(OsString::from("namer")).chain(args))?;
    let path = args
        .config
        .or_else(|| args.config_dir.map(|dir| dir.join("namer.toml")));
    let mut cfg = match path {
        None => Settings::default(),
        Some(path) => {
            let text = fs::read_to_string(&path)
                .with_context(|| format!("无法读取名竞配置 {}", path.display()))?;
            let invalid = |_| {
                anyhow!(
                    "名竞配置格式错误，请检查 {} 的 [main] 及各字段类型",
                    path.display()
                )
            };
            let mut table = toml::from_str::<toml::Table>(&text).map_err(invalid)?;
            table
                .remove("main")
                .unwrap_or(toml::Value::Table(table))
                .try_into()
                .map_err(invalid)?
        }
    };
    ensure!(
        (1..=32).contains(&cfg.max_concurrent),
        "max_concurrent 必须在 1 到 32 之间"
    );
    if let Some(dir) = args.support_dir {
        cfg.support_dir = dir;
    }
    cfg.support_dir = std::path::absolute(cfg.support_dir)?;
    Ok(cfg)
}
