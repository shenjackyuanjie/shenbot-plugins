//! Query 外部进程插件库模块：SimpleRockets 与鸿蒙应用市场查询。

pub mod config;
pub mod hm_market;
pub mod sr_info;

mod plugin;
pub use plugin::build_plugin;
