//! 独立绘图插件。热重载时关闭队列，等待在途请求回图。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let log_layer = ext_common::init_host_logging();
    let (manifest, handler) =
        image_ext::build_plugin(std::env::args_os().skip(1).collect(), log_layer)?;
    ica_ext_sdk::run(manifest, handler).await?;
    Ok(())
}
