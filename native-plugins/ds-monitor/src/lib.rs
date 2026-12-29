//! 共享宿主工厂；不加载外仓 CLI 入口。

#[cfg(not(ds_monitor_source))]
use std::ffi::OsString;

#[cfg(not(ds_monitor_source))]
use anyhow::Result;
#[cfg(not(ds_monitor_source))]
use ext_common::HostLogLayer;
#[cfg(not(ds_monitor_source))]
use ica_ext_sdk::{PluginHandler, PluginManifest};

/// 仅在构建时提供并校验通过上游源码时可用。
pub const AVAILABLE: bool = cfg!(ds_monitor_source);

#[cfg(not(ds_monitor_source))]
pub fn build_plugin(
    _args: Vec<OsString>,
    _log_layer: HostLogLayer,
) -> Result<(PluginManifest, impl PluginHandler)> {
    struct Unavailable;
    impl PluginHandler for Unavailable {}
    Err::<(PluginManifest, Unavailable), _>(anyhow::anyhow!(
        "ds_monitor 未编入业务代码；请设置 DS_MONITOR_SOURCE 后重新构建"
    ))
}

#[cfg(ds_monitor_source)]
include!(concat!(env!("OUT_DIR"), "/modules.rs"));

#[cfg(ds_monitor_source)]
mod shared;
#[cfg(ds_monitor_source)]
use shared::Worker;
#[cfg(ds_monitor_source)]
pub use shared::build_plugin;
