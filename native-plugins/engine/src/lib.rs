//! 宿主及插件在同一工具链构建，共用此常驻 dylib 中的 SDK、Tokio 和 tracing。
pub use ext_common;
pub use ica_ext_sdk::{self, PluginHandler, PluginManifest};
pub use tokio;
pub use tracing;
pub type Instance = (PluginManifest, std::sync::Arc<dyn PluginHandler>);
// Rust ABI，仅限于同一个构建族，绝不作为通用第三方 FFI。
pub type FactoryFn = fn(Vec<std::ffi::OsString>) -> anyhow::Result<Instance>;

/// 每个插件导出相同的工厂符号；表明调用方必须先验证产物与常驻引擎匹配。
#[macro_export]
macro_rules! export_plugin {
    ($build:path) => {
        #[unsafe(no_mangle)]
        pub fn shen_plugin_v1(args: Vec<std::ffi::OsString>) -> anyhow::Result<$crate::Instance> {
            let layer = $crate::ext_common::HostLogLayer::new();
            let dispatch = $crate::ext_common::shared_dispatch(layer.clone());
            let (manifest, handler) = $crate::tracing::dispatcher::with_default(&dispatch, || {
                $build(args, layer.clone())
            })?;
            Ok((manifest, $crate::ext_common::shared_handler(handler, layer)))
        }
        const _: $crate::FactoryFn = shen_plugin_v1;
    };
}
