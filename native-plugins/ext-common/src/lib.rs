//! ICA 原生外部进程插件公共基础设施。
//!
//! 外部插件的 `stdout` 专用于 NDJSON 协议帧；为了避免 stderr 重复打印，
//! 通过 [`HostLogLayer`] 将 `tracing` 事件在握手前暂存到有界缓冲区，
//! 待 `on_ready` 挂载 [`HostClient`] 后按 FIFO 顺序一次性回放并切换为实时结构化日志转发。

use std::{
    collections::VecDeque,
    fmt, mem,
    sync::{Arc, Mutex},
};

mod upgrade;
use ica_ext_sdk::{HostClient, LogLevel, PluginHandler};
use tracing::instrument::WithSubscriber;
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{EnvFilter, Layer, layer::Context, prelude::*};
pub use upgrade::{Upgrade, set_shared_directory};

/// 管理诊断的进程内约定。只输出脱敏统计，不提供配置、令牌、消息或账号。
/// 每次查询实时采样；实现应短小、不阻塞，不持有活跃实例的强引用。
pub struct ServiceStatus(pub Box<dyn Fn() -> String + Send + Sync>);

/// 握手完成前默认最多缓存的启动日志条数，超出时丢弃最早条目。
pub const DEFAULT_BUFFER_CAPACITY: usize = 128;

/// 结构化日志目标抽象；生产环境直接由 [`HostClient`] 实现，单测可注入内存桩。
pub trait LogSink: Send + Sync + 'static {
    fn try_log(&self, level: LogLevel, message: &str) -> bool;
}

impl LogSink for HostClient {
    fn try_log(&self, level: LogLevel, message: &str) -> bool {
        HostClient::try_log(self, level, message)
    }
}

struct LogState {
    sink: Option<Arc<dyn LogSink>>,
    buffer: VecDeque<(LogLevel, String)>,
    max_buffered: usize,
}

#[derive(Default)]
struct LogVisitor {
    message: String,
    fields: Vec<String>,
}

impl Visit for LogVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_owned();
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }
}

/// 将 `tracing` 事件转发到 `ica_ext_sdk::HostClient::try_log` 的 [`Layer`]。
///
/// 在 [`HostLogLayer::attach`] 调用前，日志先暂存在内存有界队列中，不输出到 stderr；
/// 挂载宿主客户端后自动按原顺序刷出缓冲日志，随后实时转发。
#[derive(Clone)]
pub struct HostLogLayer {
    state: Arc<Mutex<LogState>>,
}

impl Default for HostLogLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl HostLogLayer {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_BUFFER_CAPACITY)
    }

    pub fn with_capacity(max_buffered: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(LogState {
                sink: None,
                buffer: VecDeque::with_capacity(max_buffered.min(DEFAULT_BUFFER_CAPACITY)),
                max_buffered,
            })),
        }
    }

    /// 在 `PluginHandler::on_ready` 中挂载宿主客户端并回放启动阶段缓存的日志。
    pub fn attach(&self, host: HostClient) {
        self.attach_sink(Arc::new(host));
    }

    /// 挂载自定义日志接收端并回放缓存日志。
    pub fn attach_sink(&self, sink: Arc<dyn LogSink>) {
        let pending = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.sink = Some(sink.clone());
            mem::take(&mut state.buffer)
        };
        for (level, text) in pending {
            let _ = sink.try_log(level, &text);
        }
    }

    fn emit(&self, level: LogLevel, text: String) {
        let sink = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sink) = &state.sink {
                Some(sink.clone())
            } else {
                if state.max_buffered > 0 {
                    if state.buffer.len() >= state.max_buffered {
                        state.buffer.pop_front();
                    }
                    state.buffer.push_back((level, text));
                }
                return;
            }
        };
        if let Some(sink) = sink {
            let _ = sink.try_log(level, &text);
        }
    }
}

impl<S: Subscriber> Layer<S> for HostLogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = LogVisitor::default();
        event.record(&mut visitor);
        let text = if visitor.fields.is_empty() {
            visitor.message
        } else if visitor.message.is_empty() {
            visitor.fields.join(" ")
        } else {
            format!("{} {}", visitor.message, visitor.fields.join(" "))
        };
        if text.is_empty() {
            return;
        }
        let level = match *event.metadata().level() {
            Level::TRACE | Level::DEBUG => LogLevel::Debug,
            Level::INFO => LogLevel::Info,
            Level::WARN => LogLevel::Warn,
            Level::ERROR => LogLevel::Error,
        };
        self.emit(level, text);
    }
}

/// 初始化全局 `tracing` 订阅器（默认 `info`，可通过 `RUST_LOG` 覆盖）并返回 [`HostLogLayer`] 句柄。
pub fn init_host_logging() -> HostLogLayer {
    init_host_logging_with_default("info")
}

/// 使用自定义默认日志级别过滤器初始化全局 `tracing` 订阅器并返回 [`HostLogLayer`] 句柄。
pub fn init_host_logging_with_default(default_filter: &str) -> HostLogLayer {
    let layer = HostLogLayer::new();
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(layer.clone())
        .try_init();
    layer
}

/// 为一次挂载创建专用过滤器与日志目标，供工厂通过 `with_default` 临时使用。
pub fn shared_dispatch(layer: HostLogLayer) -> tracing::Dispatch {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing::Dispatch::new(tracing_subscriber::registry().with(filter).with(layer))
}

struct SharedHandler<H> {
    inner: H,
    dispatch: tracing::Dispatch,
}

/// 每次轮询时恢复实例订阅器；业务只走 on_event，由内层处理器解派具体回调。
pub fn shared_handler(handler: impl PluginHandler, layer: HostLogLayer) -> Arc<dyn PluginHandler> {
    Arc::new(SharedHandler {
        inner: handler,
        dispatch: shared_dispatch(layer),
    })
}

#[ica_ext_sdk::async_trait]
impl<H: PluginHandler> PluginHandler for SharedHandler<H> {
    fn register_services(&self, services: &mut ica_ext_sdk::Services) -> Result<(), &'static str> {
        tracing::dispatcher::with_default(&self.dispatch, || self.inner.register_services(services))
    }

    fn startup_error(&self) -> Option<String> {
        tracing::dispatcher::with_default(&self.dispatch, || self.inner.startup_error())
    }

    async fn on_ready(&self, host: HostClient, ack: ica_ext_sdk::HelloAck) {
        self.inner
            .on_ready(host, ack)
            .with_subscriber(self.dispatch.clone())
            .await;
    }

    async fn on_event(&self, host: HostClient, event: ica_ext_sdk::Event) {
        self.inner
            .on_event(host, event)
            .with_subscriber(self.dispatch.clone())
            .await;
    }

    async fn on_shutdown(&self, host: HostClient, shutdown: ica_ext_sdk::Shutdown) {
        self.inner
            .on_shutdown(host, shutdown)
            .with_subscriber(self.dispatch.clone())
            .await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ica_ext_sdk::LogLevel;
    use tracing_subscriber::prelude::*;

    use super::{HostLogLayer, LogSink};

    #[derive(Default)]
    struct MemorySink {
        entries: Mutex<Vec<(LogLevel, String)>>,
    }

    impl MemorySink {
        fn snapshot(&self) -> Vec<(LogLevel, String)> {
            self.entries.lock().unwrap().clone()
        }
    }

    impl LogSink for MemorySink {
        fn try_log(&self, level: LogLevel, message: &str) -> bool {
            self.entries
                .lock()
                .unwrap()
                .push((level, message.to_owned()));
            true
        }
    }

    #[test]
    fn buffers_before_attach_and_forwards_structured_logs_after_attach() {
        let layer = HostLogLayer::with_capacity(2);
        let sink = Arc::new(MemorySink::default());
        let subscriber = tracing_subscriber::registry().with(layer.clone());

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("dropped when buffer overflows");
            tracing::warn!(code = 42, "startup warning");
            tracing::info!("boot ready");
            assert!(sink.snapshot().is_empty());

            layer.attach_sink(sink.clone());
            assert_eq!(
                sink.snapshot(),
                vec![
                    (LogLevel::Warn, "startup warning code=42".to_owned()),
                    (LogLevel::Info, "boot ready".to_owned()),
                ]
            );

            tracing::error!(reason = "boom", "runtime failure");
            tracing::debug!("detail");
        });

        assert_eq!(
            sink.snapshot(),
            vec![
                (LogLevel::Warn, "startup warning code=42".to_owned()),
                (LogLevel::Info, "boot ready".to_owned()),
                (LogLevel::Error, "runtime failure reason=boom".to_owned()),
                (LogLevel::Debug, "detail".to_owned()),
            ]
        );
    }

    #[test]
    fn preserves_multiline_and_escape_sequences_verbatim() {
        let layer = HostLogLayer::new();
        let sink = Arc::new(MemorySink::default());
        let subscriber = tracing_subscriber::registry().with(layer.clone());

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("boot line 1\n  room: -1 (demo)");
            layer.attach_sink(sink.clone());
            tracing::warn!("\x1b[33mwarn 1\nwarn 2\x1b[0m");
        });

        assert_eq!(
            sink.snapshot(),
            vec![
                (LogLevel::Info, "boot line 1\n  room: -1 (demo)".to_owned()),
                (LogLevel::Warn, "\x1b[33mwarn 1\nwarn 2\x1b[0m".to_owned()),
            ]
        );
    }
}
