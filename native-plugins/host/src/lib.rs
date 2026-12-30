//! 共享宿主入口。由静态启动器装入；与所有业务插件共享同一个 shen_engine。
mod config;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[path = "../../bootstrap/src/elf.rs"]
mod elf;
mod loader;

use anyhow::{Context, Result};
use clap::Parser;
use engine::tokio;
use ica_ext_sdk::{PluginManifest, Subscribe};
use std::path::PathBuf;

#[derive(Parser)]
struct Cli {
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    workspace: Option<PathBuf>,
    #[arg(long,default_value="2",value_parser=clap::value_parser!(u16).range(1..=64))]
    workers: u16,
}
fn start() -> Result<()> {
    let cli = Cli::try_parse()
        .map_err(|_| anyhow::anyhow!("参数：--config PATH [--workspace PATH] [--workers N]"))?;
    let path = std::path::absolute(&cli.config)?;
    let cfg = config::Config::read(&path)?;
    loader::init(path.parent().context("清单缺少目录")?)?;
    if let Some(dir) = cli.workspace {
        std::env::set_current_dir(dir).context("设置插件工作目录失败")?;
    }
    let manifest = PluginManifest {
        id: "shared".into(),
        name: "共享原生插件宿主".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands: vec![],
            all_messages: true,
            system_messages: true,
            connection_events: true,
            rooms_events: true,
            message_candidates: true,
            join_requests: true,
            delete_messages: true,
            message_updates: true,
        },
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(cli.workers.into())
        .thread_name("plugin-shared")
        .build()?;
    let result = rt.block_on(async {
        ica_ext_sdk::run(
            manifest,
            shen_runtime::Manager::new(cfg.plugins.into_iter().map(loader::register).collect()),
        )
        .await
    });
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    result.context("共享宿主会话退出")
}

// 唯一导出给本工作区静态启动器的稳定入口。
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn shen_host_main() -> i32 {
    match std::panic::catch_unwind(start) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            eprintln!("{e:#}");
            1
        }
        Err(_) => {
            eprintln!("共享宿主初始化异常");
            1
        }
    }
}
