//! Noticer ICA 外部进程插件入口。stdout 专用于 NDJSON，日志通过宿主 Log API 发送。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();
    let (manifest, handler) =
        noticer_ext::build_plugin(std::env::args_os().skip(1).collect(), log_layer)?;
    ica_ext_sdk::run(manifest, handler).await?;
    Ok(())
}
