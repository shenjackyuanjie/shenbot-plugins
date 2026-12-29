//! 每个 Handler 绑定自己的监测目录与业务程序，不修改宿主进程的工作目录。

use anyhow::{Context, Result, ensure};
use clap::Parser;
use ext_common::HostLogLayer;
use ica_ext_sdk::{PluginHandler, PluginManifest};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{config, ica};

#[derive(Parser)]
#[command(name = "ds-monitor")]
struct Args {
    /// 兼容原插件参数。不接受其他 CLI 子命令。
    #[arg(value_parser = ["serve-ica"])]
    mode: Option<String>,
    /// 监测仓库根目录；配置、状态和 worker 路径均以此为基准。
    #[arg(long)]
    monitor_dir: PathBuf,
    /// 已部署的 ds-monitor 业务程序，而非宿主程序。
    #[arg(long)]
    worker_binary: PathBuf,
    #[arg(long, default_value = "config.toml")]
    config: PathBuf,
    #[command(flatten)]
    options: ica::Options,
}

#[derive(Clone)]
pub(crate) struct Worker {
    pub(crate) dir: PathBuf,
    pub(crate) binary: PathBuf,
}

impl Worker {
    /// 状态、锁和待办文件使用同一监测根目录，不接受盘符相对路径或向上跳转。
    pub(crate) fn state_path(&self, path: &Path) -> Result<PathBuf> {
        use std::path::Component;
        ensure!(
            path.file_name().is_some()
                && path
                    .components()
                    .all(|p| matches!(p, Component::Normal(_) | Component::CurDir)),
            "--state-file 必须是监测目录中的相对文件路径"
        );
        Ok(self.dir.join(path))
    }

    /// 与 worker 使用相同的路径基准，只展开 Handler 自身查询的归档路径。
    pub(crate) fn resolve_reports(&self, cfg: &mut config::Config) -> Result<()> {
        for path in [
            &mut cfg.target.output,
            &mut cfg.official.output,
            &mut cfg.harness.output,
            &mut cfg.platform.output,
            &mut cfg.docs.output,
            &mut cfg.fingerprint.history,
        ] {
            *path = utf8(&self.dir.join(&*path))?;
        }
        Ok(())
    }
}

fn utf8(path: &Path) -> Result<String> {
    Ok(path
        .to_str()
        .context("监测路径必须是有效的 UTF-8")?
        .to_owned())
}

/// 工厂只预检参数及配置；实例锁和业务任务在旧实例退场后的 on_ready 阶段取得。
pub fn build_plugin(
    args: Vec<OsString>,
    log_layer: HostLogLayer,
) -> Result<(PluginManifest, impl PluginHandler)> {
    let args = Args::try_parse_from(std::iter::once(OsString::from("ds-monitor")).chain(args))?;
    let dir = args
        .monitor_dir
        .canonicalize()
        .context("找不到 --monitor-dir")?;
    ensure!(dir.is_dir(), "--monitor-dir 必须指向监测仓库目录");
    let binary = dir
        .join(args.worker_binary)
        .canonicalize()
        .context("找不到 --worker-binary")?;
    let worker_name = format!("ds-monitor{}", std::env::consts::EXE_SUFFIX);
    let copy_name = format!("ds-monitor-copy{}", std::env::consts::EXE_SUFFIX);
    ensure!(
        binary.is_file()
            && binary
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == worker_name || n == copy_name)
            && binary != std::env::current_exe()?.canonicalize()?,
        "--worker-binary 必须指向独立的 ds-monitor 或 ds-monitor-copy 业务程序"
    );
    let config = utf8(&dir.join(args.config))?;
    ica::build(config, args.options, Worker { dir, binary }, log_layer)
}
