//! 独立模式：stdout 仅用于 SDK 协议。
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (manifest, handler) = namer_ext::build_plugin(
        std::env::args_os().skip(1).collect(),
        ext_common::init_host_logging(),
    )?;
    ica_ext_sdk::run(manifest, handler).await?;
    Ok(())
}
