//! 单进程原生版：Bot 与业务插件共用 Tokio、SDK 与服务目录。
mod config;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod elf;
mod loader;
use anyhow::{Context, Result, ensure};
use std::{env, path::PathBuf};

fn main() -> Result<()> {
    if env::args_os().any(|arg| arg == "-h" || arg == "--help") {
        println!("    --plugins PATH   原生插件清单，默认程序同目录 shared.toml");
        return shenbot::launch(Vec::new());
    }
    let exe = env::current_exe()?.canonicalize()?;
    let dir = exe.parent().context("无法解析程序目录")?;
    let mut args = env::args_os();
    let path = if args.any(|arg| arg == "--plugins") {
        PathBuf::from(args.next().context("--plugins 缺少清单路径")?).canonicalize()?
    } else {
        dir.join("shared.toml")
    };
    ensure!(path.parent() == Some(dir), "原生清单必须与 shenbot 同目录");
    let cfg = config::Config::read(&path)?;
    loader::init(dir)?;
    shenbot::launch(cfg.plugins.into_iter().map(loader::register).collect())
}
