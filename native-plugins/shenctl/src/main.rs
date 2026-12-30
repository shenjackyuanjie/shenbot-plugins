//! 构建共享宿主；发布操作不直接触发运行中实例重载。
mod publish;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const PLUGINS: [&str; 7] = [
    "admin",
    "query",
    "codex",
    "image",
    "noticer",
    "namer",
    "ds_monitor",
];

#[derive(Parser)]
#[command(version, about = "在 native-plugins 工作区构建和发布共享插件")]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 整组发布；指定 ID 时验证公共产物，仅替换该插件及摘要。
    Build {
        #[arg(value_parser = PLUGINS)]
        plugin: Option<String>,
        #[arg(long, default_value = "target/dist")]
        output_dir: PathBuf,
        /// 已审核的 web_craw 源码目录，默认取 DS_MONITOR_SOURCE。
        #[arg(long)]
        monitor_source: Option<PathBuf>,
        /// 只使用本地 Cargo 缓存。
        #[arg(long)]
        offline: bool,
    },
}

fn main() -> Result<()> {
    let Action::Build {
        plugin,
        output_dir,
        monitor_source,
        offline,
    } = Cli::parse().command;
    ensure!(
        cfg!(any(windows, all(target_os = "linux", target_env = "gnu"))),
        "支持 Windows 或 glibc Linux"
    );
    ensure!(
        Path::new("shenctl/Cargo.toml").is_file() && Path::new("host/Cargo.toml").is_file(),
        "请在 native-plugins 目录执行"
    );
    let source = monitor_source
        .or_else(|| {
            env::var_os("DS_MONITOR_SOURCE")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .map(fs::canonicalize)
        .transpose()
        .context("无法访问监测源码目录")?;
    ensure!(
        plugin.as_deref() != Some("ds_monitor") || source.is_some(),
        "ds_monitor 需要 --monitor-source"
    );
    fs::create_dir_all("target")?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open("target/.shenctl.lock")?;
    fs2::FileExt::try_lock_exclusive(&lock).context("本工作区已有 shenctl 构建任务")?;
    if plugin.is_none() {
        build(false, offline, source.as_deref())?;
    }
    build(true, offline, source.as_deref())?;
    let std = dynamic_std()?;
    publish::release(&output_dir, plugin.as_deref(), source.is_some(), &std)
}

fn build(shared: bool, offline: bool, source: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new("cargo");
    cmd.args(["build", "--release", "--locked", "-j", "4"])
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("DS_MONITOR_SOURCE");
    if offline {
        cmd.arg("--offline");
    }
    if let Some(root) = source {
        cmd.env("DS_MONITOR_SOURCE", root);
    }
    if shared {
        // 同一特性闭包，单插件更新也不能改变共享引擎的链接方式。
        let flags = if cfg!(target_os = "linux") {
            "-C prefer-dynamic -C link-arg=-Wl,-rpath,$ORIGIN:$ORIGIN/.."
        } else {
            "-C prefer-dynamic"
        };
        cmd.env("RUSTFLAGS", flags)
            .args(["--target-dir", "target/shared", "-p", "plugin-host"]);
        for id in PLUGINS {
            cmd.arg("-p")
                .arg(format!("{}-plugin", id.replace('_', "-")));
        }
    } else {
        cmd.args([
            "--target-dir",
            "target/launcher",
            "-p",
            "shen-launcher",
            "-p",
            "shenctl",
        ]);
    }
    ensure!(
        cmd.status().context("无法启动 Cargo")?.success(),
        "构建失败，未发布"
    );
    Ok(())
}

fn dynamic_std() -> Result<PathBuf> {
    let output = Command::new("rustc")
        .args(["--print", "target-libdir"])
        .output()?;
    ensure!(output.status.success(), "无法解析 Rust 动态标准库");
    let dir = String::from_utf8(output.stdout)?;
    let mut found = None;
    for entry in fs::read_dir(dir.trim())? {
        let path = entry?.path();
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.starts_with(&format!("{}std-", env::consts::DLL_PREFIX))
                && n.ends_with(env::consts::DLL_SUFFIX)
        }) && path.is_file()
        {
            ensure!(found.replace(path).is_none(), "当前工具链有多份动态标准库");
        }
    }
    found.context("当前工具链没有动态标准库")
}
