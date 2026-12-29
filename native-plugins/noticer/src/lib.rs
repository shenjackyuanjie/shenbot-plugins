//! Noticer ICA 外部进程插件核心库。
//!
//! 对齐 ica-native CPUI 内建 Noticer 的 0.5.0 单账号协议：单令牌 Bearer、
//! `/config` 与 `/status` 账号视图、严格发送契约、`/v1/ask*` 提问与 SSE 快照流。
//! 与 CPUI 版本的已知差异：外部插件只绑定一个宿主账号，因此不实现多账号，
//! `account` 状态字段由宿主连接/握手信息近似；回复匹配依赖宿主事件，撤回由
//! `delete_messages` 维护，隐藏消息没有等价信号。旧版 `[main]`/`[rooms]` 配置与
//! `/send` 兼容入口继续保留。

pub mod ask;
pub mod commands;
pub mod config;
pub mod http;
pub mod queue;
pub mod send;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 对外声明的 API 版本，出现在 `/status` 与 `/config` 的 `server` 字段。
pub const API_VERSION: &str = "0.5.0";

mod plugin;
pub use plugin::build_plugin;
