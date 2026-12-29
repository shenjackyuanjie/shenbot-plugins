//! 有界发送队列、串行工作协程、重试策略与运行时宿主状态管理。
//!
//! 单账号模型：一个发送队列、一个幂等表、一个待答存储。发送经 ica-ext-sdk
//! 的 `HostClient::send_message` 交给宿主，超时视为结果未知（504 outcome_unknown）
//! 且不重试；宿主明确拒绝的失败按配置重试。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ica_ext_sdk::{ConnectionState, HostClient, Image, Room, SdkError, SendMessage};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

use crate::ask::AskStore;
use crate::config::Config;
use crate::send::{ImagePayload, ParsedSend, SendPayload, Target};

/// 单次发送原始图片总大小不超过 8 MiB 时直接内联 base64，超出则落盘临时文件避免触碰 16 MiB 帧上限。
const INLINE_IMAGE_BYTES_THRESHOLD: usize = 8 * 1024 * 1024;

#[async_trait]
pub trait MessageSender: Send + Sync + 'static {
    async fn send_message(&self, message: SendMessage) -> Result<(), SdkError>;
}

#[async_trait]
impl MessageSender for HostClient {
    async fn send_message(&self, message: SendMessage) -> Result<(), SdkError> {
        HostClient::send_message(self, message).await
    }
}

#[derive(Default)]
struct RuntimeInner {
    sender: Option<Arc<dyn MessageSender>>,
    self_id: Option<i64>,
    connection: ConnectionState,
    rooms: HashSet<i64>,
}

/// `/status` 中 account 对象的快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountStatus {
    pub uin: Option<i64>,
    pub authenticated: bool,
    pub online: bool,
    pub identity_confirmed: bool,
    pub rooms_ready: bool,
    pub room_count: usize,
    pub ready: bool,
}

/// 跟踪宿主客户端、ICA 连接就绪态与当前在线房间列表。
///
/// 外部插件只绑定一个宿主连接与账号；`authenticated` / `online` / `identity_confirmed`
/// 由 HelloAck 的 self_id、ConnectionState 与房间目录近似得出。
#[derive(Default)]
pub struct RuntimeState {
    inner: RwLock<RuntimeInner>,
}

impl RuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, RuntimeInner> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, RuntimeInner> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_ready(
        &self,
        sender: Arc<dyn MessageSender>,
        self_id: Option<i64>,
        connection: ConnectionState,
        rooms: Vec<Room>,
    ) {
        let mut inner = self.write();
        inner.sender = Some(sender);
        inner.self_id = self_id;
        inner.connection = connection;
        inner.rooms = rooms.into_iter().map(|r| r.room_id).collect();
    }

    pub fn set_connection(&self, connection: ConnectionState) {
        self.write().connection = connection;
    }

    pub fn set_rooms(&self, rooms: Vec<Room>) {
        self.write().rooms = rooms.into_iter().map(|r| r.room_id).collect();
    }

    pub fn is_client_ready(&self) -> bool {
        let inner = self.read();
        inner.sender.is_some() && inner.connection.ready
    }

    pub fn contains_room(&self, room_id: i64) -> bool {
        self.read().rooms.contains(&room_id)
    }

    fn sender(&self) -> Option<Arc<dyn MessageSender>> {
        self.read().sender.clone()
    }

    pub fn account_status(&self) -> AccountStatus {
        let inner = self.read();
        let uin = inner.self_id.or(inner.connection.account);
        let online = inner.connection.online;
        let identity_confirmed = uin.is_some()
            && inner.self_id.is_none_or(|self_id| {
                inner
                    .connection
                    .account
                    .is_none_or(|account| account == self_id)
            });
        AccountStatus {
            uin,
            authenticated: online && uin.is_some(),
            online,
            identity_confirmed,
            rooms_ready: inner.connection.ready,
            room_count: inner.rooms.len(),
            ready: inner.sender.is_some() && inner.connection.ready,
        }
    }
}

/// 一条发送请求的最终结果：HTTP 状态码、稳定错误码与可读说明。
#[derive(Debug, Clone)]
pub struct JobOutcome {
    pub status: u16,
    pub code: &'static str,
    pub detail: String,
}

impl JobOutcome {
    fn ok() -> Self {
        Self {
            status: 200,
            code: "ok",
            detail: "ok".to_owned(),
        }
    }

    pub fn failed(status: u16, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
        }
    }
}

struct JobState {
    payload: Option<SendPayload>,
    images_released: bool,
    started: bool,
    cancelled: bool,
    outcome: Option<JobOutcome>,
}

/// 一个待发送任务：HTTP 处理器与工作协程共享。
pub struct SendJob {
    pub request_id: String,
    pub target: Target,
    /// 提问式上报携带 ask_id，用于自发回显绑定；普通发送为 None。
    pub ask_id: Option<String>,
    image_total_bytes: usize,
    state: Mutex<JobState>,
    done_tx: watch::Sender<Option<JobOutcome>>,
}

impl SendJob {
    pub fn new(request_id: String, parsed: ParsedSend, ask_id: Option<String>) -> Arc<Self> {
        let image_total_bytes = parsed.image_bytes;
        let (done_tx, _) = watch::channel(None);
        Arc::new(Self {
            request_id,
            target: parsed.target,
            ask_id,
            image_total_bytes,
            state: Mutex::new(JobState {
                payload: Some(parsed.payload),
                images_released: false,
                started: false,
                cancelled: false,
                outcome: None,
            }),
            done_tx,
        })
    }

    fn take_payload_and_start(&self) -> Option<SendPayload> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.cancelled {
            return None;
        }
        state.started = true;
        state.payload.take()
    }

    fn cancel_if_unstarted(
        &self,
        status: u16,
        code: &'static str,
        detail: &str,
    ) -> Option<JobOutcome> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = &state.outcome {
            return Some(existing.clone());
        }
        if !state.started {
            state.cancelled = true;
            state.payload = None;
            let outcome = JobOutcome::failed(status, code, detail);
            state.outcome = Some(outcome.clone());
            self.done_tx.send_replace(Some(outcome.clone()));
            return Some(outcome);
        }
        None
    }

    fn finish(&self, outcome: JobOutcome) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.outcome.is_some() {
            return;
        }
        state.payload = None;
        state.outcome = Some(outcome.clone());
        self.done_tx.send_replace(Some(outcome));
    }

    fn mark_images_released(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.payload = None;
        if state.images_released {
            0
        } else {
            state.images_released = true;
            self.image_total_bytes
        }
    }

    /// 等待任务完成；排队阶段超时取消且消息不会发出，发送阶段超时返回结果未知。
    pub async fn wait(&self, timeout: Duration) -> JobOutcome {
        let mut rx = self.done_tx.subscribe();
        if let Some(outcome) = rx.borrow().clone() {
            return outcome;
        }
        match tokio::time::timeout(timeout, rx.wait_for(|value| value.is_some())).await {
            Ok(Ok(guard)) => guard
                .clone()
                .unwrap_or_else(|| JobOutcome::failed(500, "send_failed", "send failed")),
            Ok(Err(_)) => JobOutcome::failed(500, "send_failed", "send failed"),
            Err(_) => {
                if let Some(outcome) = self.cancel_if_unstarted(
                    504,
                    "queue_timeout",
                    "queue wait timeout; message was not sent",
                ) {
                    return outcome;
                }
                JobOutcome::failed(504, "outcome_unknown", "send timeout; outcome unknown")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueError {
    NotAvailable,
    Full,
}

impl EnqueueError {
    pub fn detail(self) -> &'static str {
        match self {
            Self::NotAvailable => "send queue is not available",
            Self::Full => "send queue is full",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct QueueStats {
    pub ready: bool,
    pub depth: usize,
    pub capacity: usize,
    pub image_bytes: usize,
    pub image_byte_capacity: usize,
}

struct QueueInner {
    accepting: bool,
    queue: std::collections::VecDeque<Arc<SendJob>>,
    queued_image_bytes: usize,
}

pub struct SendQueue {
    capacity: usize,
    send_timeout: Duration,
    image_byte_capacity: usize,
    inner: Mutex<QueueInner>,
    work_notify: Notify,
    stop_notify: Notify,
}

impl SendQueue {
    pub fn new(capacity: usize, send_timeout: Duration, image_byte_capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity: capacity.max(1),
            send_timeout,
            image_byte_capacity,
            inner: Mutex::new(QueueInner {
                accepting: false,
                queue: std::collections::VecDeque::new(),
                queued_image_bytes: 0,
            }),
            work_notify: Notify::new(),
            stop_notify: Notify::new(),
        })
    }

    pub fn start_worker(
        self: &Arc<Self>,
        runtime: Arc<RuntimeState>,
        config: Arc<Config>,
        asks: Arc<AskStore>,
    ) -> JoinHandle<()> {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.accepting = true;
            inner.queue.clear();
            inner.queued_image_bytes = 0;
        }
        let queue = self.clone();
        tokio::spawn(
            async move {
                queue.worker_loop(runtime, config, asks).await;
            }
            .with_current_subscriber(),
        )
    }

    pub fn enqueue(&self, job: Arc<SendJob>) -> Result<(), EnqueueError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.accepting {
            return Err(EnqueueError::NotAvailable);
        }
        if inner.queue.len() >= self.capacity {
            return Err(EnqueueError::Full);
        }
        if inner
            .queued_image_bytes
            .saturating_add(job.image_total_bytes)
            > self.image_byte_capacity
        {
            return Err(EnqueueError::Full);
        }
        inner.queued_image_bytes += job.image_total_bytes;
        inner.queue.push_back(job);
        drop(inner);
        self.work_notify.notify_one();
        Ok(())
    }

    pub async fn queue_send(&self, job: Arc<SendJob>) -> JobOutcome {
        if let Err(err) = self.enqueue(job.clone()) {
            return JobOutcome::failed(503, "queue_unavailable", err.detail());
        }
        job.wait(self.send_timeout).await
    }

    pub async fn wait_for_job(&self, job: &SendJob) -> JobOutcome {
        job.wait(self.send_timeout).await
    }

    pub fn stats(&self) -> QueueStats {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        QueueStats {
            ready: inner.accepting,
            depth: inner.queue.len(),
            capacity: self.capacity,
            image_bytes: inner.queued_image_bytes,
            image_byte_capacity: self.image_byte_capacity,
        }
    }

    pub fn stop_accepting(&self) {
        let pending: Vec<Arc<SendJob>> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.accepting = false;
            inner.queue.drain(..).collect()
        };
        for job in pending {
            job.cancel_if_unstarted(503, "queue_unavailable", "service is stopping");
            self.release_job_images(&job);
        }
        self.work_notify.notify_waiters();
        self.stop_notify.notify_waiters();
    }

    fn release_job_images(&self, job: &SendJob) {
        let bytes = job.mark_images_released();
        if bytes > 0 {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.queued_image_bytes = inner.queued_image_bytes.saturating_sub(bytes);
        }
    }

    fn pop_or_check_done(&self) -> PopResult {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = inner.queue.pop_front() {
            return PopResult::Job(job);
        }
        if !inner.accepting {
            return PopResult::Stopped;
        }
        PopResult::Empty
    }

    async fn worker_loop(
        self: Arc<Self>,
        runtime: Arc<RuntimeState>,
        config: Arc<Config>,
        asks: Arc<AskStore>,
    ) {
        loop {
            let notified = self.work_notify.notified();
            match self.pop_or_check_done() {
                PopResult::Job(job) => {
                    let active = ActiveJob { queue: &self, job };
                    self.run_job(&active.job, &runtime, &config, &asks).await;
                }
                PopResult::Stopped => return,
                PopResult::Empty => {
                    notified.await;
                }
            }
        }
    }

    async fn run_job(
        &self,
        job: &SendJob,
        runtime: &RuntimeState,
        config: &Config,
        asks: &AskStore,
    ) {
        let Some(payload) = job.take_payload_and_start() else {
            return;
        };
        if !runtime.is_client_ready() {
            job.finish(JobOutcome::failed(
                503,
                "client_not_ready",
                "bot client not ready yet",
            ));
            return;
        }
        let Some(sender) = runtime.sender() else {
            job.finish(JobOutcome::failed(
                503,
                "client_not_ready",
                "bot client not ready yet",
            ));
            return;
        };
        if !runtime.contains_room(job.target.room_id) {
            job.finish(JobOutcome::failed(
                404,
                "room_not_found",
                format!(
                    "room {} not found in current session (bot may not have joined this group)",
                    job.target.room_id
                ),
            ));
            return;
        }

        let (send_msg, _temp_guard) = match build_sdk_message(payload).await {
            Ok(built) => built,
            Err(err) => {
                tracing::warn!(
                    request_id = %job.request_id,
                    target = %job.target.label(),
                    %err,
                    "noticer：准备发送图片失败"
                );
                job.finish(JobOutcome::failed(500, "send_failed", "send failed"));
                return;
            }
        };
        // 每次实际发送只登记一条出站记录，供自发回显绑定提问消息 ID。
        asks.note_outbound(job.target.room_id, job.ask_id.clone());

        let attempts = config.settings.retry_attempts.max(1);
        let retry_delay = config.retry_delay();
        let send_timeout = config.send_timeout();
        let mut outcome = JobOutcome::failed(500, "send_failed", "send failed");

        for attempt in 1..=attempts {
            if !self.is_accepting() {
                break;
            }
            let result =
                tokio::time::timeout(send_timeout, sender.send_message(send_msg.clone())).await;
            match result {
                Ok(Ok(())) => {
                    outcome = JobOutcome::ok();
                    break;
                }
                Ok(Err(SdkError::Closed)) => {
                    tracing::warn!(
                        request_id = %job.request_id,
                        target = %job.target.label(),
                        attempt,
                        attempts,
                        "noticer：宿主连接已关闭，停止重试"
                    );
                    outcome = JobOutcome::failed(500, "send_failed", "send failed");
                    break;
                }
                Ok(Err(err)) => {
                    tracing::warn!(
                        request_id = %job.request_id,
                        target = %job.target.label(),
                        attempt,
                        attempts,
                        %err,
                        "noticer：发送消息失败"
                    );
                    outcome = JobOutcome::failed(500, "send_failed", format!("send failed: {err}"));
                    let stopped = self.stop_notify.notified();
                    if attempt < attempts && self.is_accepting() && !retry_delay.is_zero() {
                        tracing::warn!(
                            request_id = %job.request_id,
                            target = %job.target.label(),
                            attempt,
                            attempts,
                            delay_s = config.settings.retry_delay_seconds,
                            "noticer：稍后重试发送"
                        );
                        tokio::select! {
                            _ = tokio::time::sleep(retry_delay) => {}
                            _ = stopped => break,
                        }
                    }
                }
                Err(_) => {
                    // 超时后宿主可能已经发出消息：结果未知，不重试也不撤销出站记录。
                    tracing::warn!(
                        request_id = %job.request_id,
                        target = %job.target.label(),
                        attempt,
                        attempts,
                        "noticer：发送超时，结果未知"
                    );
                    outcome =
                        JobOutcome::failed(504, "outcome_unknown", "send timeout; outcome unknown");
                    break;
                }
            }
        }

        // 明确失败撤销未产生回显的出站记录；超时结果未知保留记录消费迟到回显。
        if outcome.status != 200 && outcome.code != "outcome_unknown" {
            asks.forget_outbound(job.target.room_id, job.ask_id.as_deref());
        }
        job.finish(outcome);
    }

    fn is_accepting(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .accepting
    }
}

/// 强制退场时也唤醒等待中的 HTTP 请求，发送是否已发生不能推断。
struct ActiveJob<'a> {
    queue: &'a SendQueue,
    job: Arc<SendJob>,
}

impl Drop for ActiveJob<'_> {
    fn drop(&mut self) {
        self.job.finish(JobOutcome::failed(
            504,
            "outcome_unknown",
            "send interrupted; outcome unknown",
        ));
        self.queue.release_job_images(&self.job);
    }
}

enum PopResult {
    Job(Arc<SendJob>),
    Empty,
    Stopped,
}

struct TempFilesGuard {
    paths: Vec<PathBuf>,
}

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn build_sdk_message(payload: SendPayload) -> std::io::Result<(SendMessage, TempFilesGuard)> {
    if payload.images.is_empty() {
        return prepare_message(&payload);
    }
    // 写入与清理守卫同属一个阻塞任务；即使等待方被取消也能清理部分写入。
    tokio::task::spawn_blocking(move || prepare_message(&payload)).await?
}

fn prepare_message(payload: &SendPayload) -> std::io::Result<(SendMessage, TempFilesGuard)> {
    let selected: &[ImagePayload] = if payload.as_sticker && !payload.images.is_empty() {
        &payload.images[..1]
    } else {
        &payload.images
    };
    let total_bytes: usize = selected.iter().map(|img| img.data.len()).sum();
    let use_temp_files = total_bytes > INLINE_IMAGE_BYTES_THRESHOLD;

    let mut temp = TempFilesGuard { paths: Vec::new() };
    let mut sdk_images = Vec::with_capacity(selected.len());
    for (idx, img) in selected.iter().enumerate() {
        if use_temp_files {
            let path = std::env::temp_dir()
                .join(format!("noticer-img-{}-{idx}.bin", Uuid::new_v4().simple()));
            temp.paths.push(path.clone());
            std::fs::write(&path, img.data.as_ref())?;
            sdk_images.push(Image {
                path: Some(path),
                base64: None,
                mime: img.mime.clone(),
                as_sticker: payload.as_sticker,
            });
        } else {
            sdk_images.push(Image {
                path: None,
                base64: Some(STANDARD.encode(img.data.as_ref())),
                mime: img.mime.clone(),
                as_sticker: payload.as_sticker,
            });
        }
    }

    let message = SendMessage {
        room_id: payload.room_id,
        reply_to: None,
        text: if payload.content.is_empty() {
            None
        } else {
            Some(payload.content.clone())
        },
        images: sdk_images,
    };

    Ok((message, temp))
}
