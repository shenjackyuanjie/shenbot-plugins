//! 有界发送队列、串行工作协程、重试策略与运行时宿主状态管理。

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ica_ext_sdk::{ConnectionState, HostClient, Image, Room, SdkError, SendMessage};
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};
use uuid::Uuid;

use crate::{MAX_QUEUED_IMAGE_BYTES, config::Config, image::ImagePayload};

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
    connection: ConnectionState,
    rooms: HashSet<i64>,
}

/// 跟踪宿主客户端、ICA 连接就绪态与当前在线房间列表。
#[derive(Default)]
pub struct RuntimeState {
    inner: RwLock<RuntimeInner>,
}

impl RuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_ready(
        &self,
        sender: Arc<dyn MessageSender>,
        connection: ConnectionState,
        rooms: Vec<Room>,
    ) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.sender = Some(sender);
        inner.connection = connection;
        inner.rooms = rooms.into_iter().map(|r| r.room_id).collect();
    }

    pub fn set_connection(&self, connection: ConnectionState) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.connection = connection;
    }

    pub fn set_rooms(&self, rooms: Vec<Room>) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.rooms = rooms.into_iter().map(|r| r.room_id).collect();
    }

    pub fn is_client_ready(&self) -> bool {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        inner.sender.is_some() && inner.connection.ready
    }

    pub fn snapshot_for_send(&self, room_id: i64) -> SendTargetSnapshot {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if !inner.connection.ready {
            return SendTargetSnapshot::NotReady;
        }
        let Some(sender) = inner.sender.clone() else {
            return SendTargetSnapshot::NotReady;
        };
        if !inner.rooms.contains(&room_id) {
            return SendTargetSnapshot::RoomNotFound;
        }
        SendTargetSnapshot::Ready(sender)
    }
}

pub enum SendTargetSnapshot {
    NotReady,
    RoomNotFound,
    Ready(Arc<dyn MessageSender>),
}

#[derive(Debug, Clone)]
pub struct JobOutcome {
    pub status: u16,
    pub detail: String,
}

struct JobState {
    images: Vec<ImagePayload>,
    images_released: bool,
    started: bool,
    cancelled: bool,
    outcome: Option<JobOutcome>,
}

pub struct SendJob {
    pub request_id: String,
    pub room_name: String,
    pub room_id: i64,
    pub message: String,
    pub as_sticker: bool,
    pub image_count: usize,
    pub image_total_bytes: usize,
    state: Mutex<JobState>,
    done_tx: watch::Sender<Option<JobOutcome>>,
}

impl SendJob {
    pub fn new(
        request_id: String,
        room_name: String,
        room_id: i64,
        message: String,
        as_sticker: bool,
        images: Vec<ImagePayload>,
    ) -> Arc<Self> {
        let image_count = images.len();
        let image_total_bytes = images.iter().map(|img| img.data.len()).sum();
        let (done_tx, _) = watch::channel(None);
        Arc::new(Self {
            request_id,
            room_name,
            room_id,
            message,
            as_sticker,
            image_count,
            image_total_bytes,
            state: Mutex::new(JobState {
                images,
                images_released: false,
                started: false,
                cancelled: false,
                outcome: None,
            }),
            done_tx,
        })
    }

    pub fn for_each_image(&self, mut f: impl FnMut(&str, &[u8])) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for img in &state.images {
            f(&img.mime, &img.data);
        }
    }

    fn take_images_and_start(&self) -> Option<Vec<ImagePayload>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.cancelled {
            return None;
        }
        state.started = true;
        Some(std::mem::take(&mut state.images))
    }

    fn cancel_if_unstarted(&self, status: u16, detail: &str) -> Option<JobOutcome> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = &state.outcome {
            return Some(existing.clone());
        }
        if !state.started {
            state.cancelled = true;
            state.images.clear();
            let outcome = JobOutcome {
                status,
                detail: detail.to_owned(),
            };
            state.outcome = Some(outcome.clone());
            let _ = self.done_tx.send(Some(outcome.clone()));
            return Some(outcome);
        }
        None
    }

    fn finish(&self, status: u16, detail: String) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.outcome.is_some() {
            return;
        }
        state.images.clear();
        let outcome = JobOutcome { status, detail };
        state.outcome = Some(outcome.clone());
        let _ = self.done_tx.send(Some(outcome));
    }

    fn mark_images_released(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.images.clear();
        if state.images_released {
            0
        } else {
            state.images_released = true;
            self.image_total_bytes
        }
    }

    pub async fn wait(&self, timeout: Duration) -> JobOutcome {
        let mut rx = self.done_tx.subscribe();
        if let Some(outcome) = rx.borrow().clone() {
            return outcome;
        }
        match tokio::time::timeout(timeout, rx.wait_for(|v| v.is_some())).await {
            Ok(Ok(guard)) => guard.clone().unwrap_or(JobOutcome {
                status: 500,
                detail: "send failed".to_owned(),
            }),
            Ok(Err(_)) => JobOutcome {
                status: 500,
                detail: "send failed".to_owned(),
            },
            Err(_) => {
                if let Some(outcome) =
                    self.cancel_if_unstarted(504, "queue wait timeout; message was not sent")
                {
                    return outcome;
                }
                JobOutcome {
                    status: 504,
                    detail: "send timeout; outcome unknown".to_owned(),
                }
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
    queue: VecDeque<Arc<SendJob>>,
    queued_image_bytes: usize,
}

pub struct SendQueue {
    capacity: usize,
    send_timeout: Duration,
    inner: Mutex<QueueInner>,
    work_notify: Notify,
    stop_notify: Notify,
}

impl SendQueue {
    pub fn new(capacity: usize, send_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            capacity: capacity.max(1),
            send_timeout,
            inner: Mutex::new(QueueInner {
                accepting: false,
                queue: VecDeque::new(),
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
    ) -> JoinHandle<()> {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.accepting = true;
            inner.queue.clear();
            inner.queued_image_bytes = 0;
        }
        let queue = self.clone();
        tokio::spawn(async move {
            queue.worker_loop(runtime, config).await;
        })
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
            > MAX_QUEUED_IMAGE_BYTES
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
            return JobOutcome {
                status: 503,
                detail: err.detail().to_owned(),
            };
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
            image_byte_capacity: MAX_QUEUED_IMAGE_BYTES,
        }
    }

    pub fn stop_accepting(&self) {
        let pending: Vec<Arc<SendJob>> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.accepting = false;
            inner.queue.drain(..).collect()
        };
        for job in pending {
            job.cancel_if_unstarted(503, "service is stopping");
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

    async fn worker_loop(&self, runtime: Arc<RuntimeState>, config: Arc<Config>) {
        loop {
            let notified = self.work_notify.notified();
            match self.pop_or_check_done() {
                PopResult::Job(job) => {
                    self.run_job(&job, &runtime, &config).await;
                    self.release_job_images(&job);
                }
                PopResult::Stopped => return,
                PopResult::Empty => {
                    notified.await;
                }
            }
        }
    }

    async fn run_job(&self, job: &SendJob, runtime: &RuntimeState, config: &Config) {
        let Some(images) = job.take_images_and_start() else {
            return;
        };

        let sender = match runtime.snapshot_for_send(job.room_id) {
            SendTargetSnapshot::NotReady => {
                job.finish(503, "bot client not ready yet".to_owned());
                return;
            }
            SendTargetSnapshot::RoomNotFound => {
                job.finish(
                    404,
                    format!(
                        "room {} not found in current session (bot may not have joined this group)",
                        job.room_id
                    ),
                );
                return;
            }
            SendTargetSnapshot::Ready(sender) => sender,
        };

        let (send_msg, _temp_guard) = match build_sdk_message(job, &images).await {
            Ok(built) => built,
            Err(err) => {
                tracing::warn!(
                    request_id = %job.request_id,
                    target = %job.room_name,
                    %err,
                    "noticer：准备发送图片失败"
                );
                job.finish(500, "send failed".to_owned());
                return;
            }
        };

        let attempts = config.retry_attempts.max(1);
        let retry_delay = config.retry_delay();
        let mut status = 500u16;
        let mut detail = "send failed".to_owned();

        for attempt in 1..=attempts {
            match sender.send_message(send_msg.clone()).await {
                Ok(()) => {
                    status = 200;
                    detail = "ok".to_owned();
                    break;
                }
                Err(SdkError::Closed) => {
                    tracing::warn!(
                        request_id = %job.request_id,
                        target = %job.room_name,
                        attempt,
                        attempts,
                        "noticer：宿主连接已关闭，停止重试"
                    );
                    status = 500;
                    detail = "send failed".to_owned();
                    break;
                }
                Err(err) => {
                    tracing::warn!(
                        request_id = %job.request_id,
                        target = %job.room_name,
                        attempt,
                        attempts,
                        %err,
                        "noticer：发送消息失败"
                    );
                    status = 500;
                    detail = format!("send_message returned false (attempt {attempt}/{attempts})");
                    if attempt < attempts {
                        if !self.is_accepting() {
                            break;
                        }
                        if !retry_delay.is_zero() {
                            tracing::warn!(
                                request_id = %job.request_id,
                                target = %job.room_name,
                                attempt,
                                attempts,
                                delay_s = config.retry_delay_seconds,
                                "noticer：稍后重试发送"
                            );
                            tokio::select! {
                                _ = tokio::time::sleep(retry_delay) => {}
                                _ = self.stop_notify.notified() => break,
                            }
                        }
                    }
                }
            }
        }

        job.finish(status, detail);
    }

    fn is_accepting(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .accepting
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

async fn build_sdk_message(
    job: &SendJob,
    images: &[ImagePayload],
) -> std::io::Result<(SendMessage, TempFilesGuard)> {
    let selected: &[ImagePayload] = if job.as_sticker && !images.is_empty() {
        &images[..1]
    } else {
        images
    };
    let total_bytes: usize = selected.iter().map(|img| img.data.len()).sum();
    let use_temp_files = total_bytes > INLINE_IMAGE_BYTES_THRESHOLD;

    let mut temp_paths = Vec::new();
    let mut sdk_images = Vec::with_capacity(selected.len());
    for (idx, img) in selected.iter().enumerate() {
        if use_temp_files {
            let path = std::env::temp_dir()
                .join(format!("noticer-img-{}-{idx}.bin", Uuid::new_v4().simple()));
            if let Err(err) = tokio::fs::write(&path, &img.data).await {
                let _cleanup = TempFilesGuard { paths: temp_paths };
                return Err(err);
            }
            temp_paths.push(path.clone());
            sdk_images.push(Image {
                path: Some(path),
                base64: None,
                mime: img.mime.clone(),
                as_sticker: job.as_sticker,
            });
        } else {
            sdk_images.push(Image {
                path: None,
                base64: Some(STANDARD.encode(&img.data)),
                mime: img.mime.clone(),
                as_sticker: job.as_sticker,
            });
        }
    }

    let message = SendMessage {
        room_id: job.room_id,
        reply_to: None,
        text: if job.message.is_empty() {
            None
        } else {
            Some(job.message.clone())
        },
        images: sdk_images,
    };

    Ok((message, TempFilesGuard { paths: temp_paths }))
}
