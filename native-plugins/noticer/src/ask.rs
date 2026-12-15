//! 提问式上报的待答记录、回复匹配与 SSE 状态快照（单账号版本）。
//!
//! 所有状态只在内存中保存并有界：过期/取消/已答的终态记录保留到被容量淘汰；
//! 状态变化通过 `watch` 通道推送给每个 SSE 连接，晚到的订阅者先拿到当前完整
//! 快照，流在终态帧后结束。回复正文只进入 answered 快照，不写入日志。
//!
//! 与 CPUI 内建 Noticer 的差异：外部插件经宿主事件总线拿消息，系统消息不订阅
//! 即天然忽略；撤回依赖 `delete_messages` 事件维护已撤回集合；隐藏消息没有等价
//! 信号。

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures_util::Stream;
use futures_util::stream;
use ica_ext_sdk::NewMessage;
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

/// 提问记录上限（单账号）。
pub const MAX_ASKS_PER_ACCOUNT: usize = 32;
/// 与 0.5.0 `/config` 响应对齐的全局上限字段。
pub const MAX_ASKS_GLOBAL: usize = 256;
/// 提问未指定 `timeout_seconds` 时的默认等待时长（秒）。
pub const DEFAULT_ASK_TIMEOUT_SECONDS: f64 = 300.0;
/// `timeout_seconds` 允许的最大值（秒，24 小时）。
pub const MAX_ASK_TIMEOUT_SECONDS: f64 = 24.0 * 60.0 * 60.0;
/// 自发回显等待绑定的最长记录时间；超过后出站记录被惰性清理。
const ECHO_WAIT_TTL: Duration = Duration::from_secs(120);
/// 同一房间最多保留的待回显出站记录数。
const MAX_OUTBOUND_PER_ROOM: usize = 64;
/// 已撤回消息 ID 的记忆容量。
const MAX_RECALLED_IDS: usize = 4096;

/// 提问状态；终态为 answered / expired / cancelled。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
    Pending,
    Answered,
    Expired,
    Cancelled,
}

impl AskState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending)
    }
}

/// 有效回复定案后的答案快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskAnswer {
    /// 回复原文；只存在内存快照中，不写日志。
    pub text: String,
    pub sender_id: i64,
    pub sender_name: String,
    pub room_id: i64,
    pub message_id: String,
    /// RFC3339 UTC 时间。
    pub answered_at: String,
}

/// 对外展示的提问完整状态快照；SSE 的每条 `data` 都是这个对象。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskSnapshot {
    pub ask_id: String,
    pub state: AskState,
    /// 过期时间（RFC3339 UTC）；终态后保留原定过期时间。
    pub expires_at: String,
    /// 仅 answered 状态携带答案。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<AskAnswer>,
}

/// 创建提问时的冲突/容量错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskCreateError {
    /// 同一房间已有未决提问。
    Conflict,
    /// 记录达到上限且没有可淘汰的终态。
    Full,
}

/// 查询、订阅或取消时找不到提问。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskLookupError {
    NotFound,
}

/// 入站消息中与回复匹配相关的字段；由宿主的 NewMessage 转换而来。
#[derive(Debug, Clone)]
pub struct AskInbound {
    pub room_id: i64,
    pub msg_id: String,
    pub sender_id: i64,
    pub sender_name: String,
    pub content: String,
    /// 机器人自发消息（包括本次提问消息的回显）。
    pub is_self: bool,
    /// 被引用消息的 ID；仅群聊回复匹配使用。
    pub reply_to_msg_id: Option<String>,
}

impl From<&NewMessage> for AskInbound {
    fn from(message: &NewMessage) -> Self {
        Self {
            room_id: message.room_id,
            msg_id: message.msg_id.clone(),
            sender_id: message.sender_id,
            sender_name: message.sender_name.clone(),
            content: message.content.clone(),
            is_self: message.is_from_self,
            reply_to_msg_id: message.reply_to.as_ref().map(|reply| reply.msg_id.clone()),
        }
    }
}

struct AskRecord {
    room_id: i64,
    responders: Option<HashSet<i64>>,
    created_at: Instant,
    deadline: Instant,
    bound_message_id: Option<String>,
    snapshot: AskSnapshot,
    updates: watch::Sender<AskSnapshot>,
}

struct OutboundRecord {
    ask_id: Option<String>,
    at: Instant,
}

#[derive(Default)]
struct AskStoreInner {
    asks: HashMap<String, AskRecord>,
    pending_rooms: HashSet<i64>,
    outbound: HashMap<i64, VecDeque<OutboundRecord>>,
    recalled: HashSet<String>,
    recalled_order: VecDeque<String>,
}

/// 全部提问的共享内存存储。
#[derive(Default)]
pub struct AskStore {
    inner: std::sync::Mutex<AskStoreInner>,
}

fn timestamp(duration: Duration) -> String {
    let deadline = chrono::Utc::now()
        + chrono::Duration::from_std(duration).unwrap_or_else(|_| chrono::Duration::seconds(300));
    deadline.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn now_timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl AskStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, AskStoreInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 创建一条待答提问；同房间已有未决提问返回冲突，容量满返回 Full。
    pub fn create(
        &self,
        room_id: i64,
        responders: Option<HashSet<i64>>,
        timeout: Duration,
    ) -> Result<(String, watch::Receiver<AskSnapshot>), AskCreateError> {
        let now = Instant::now();
        let mut inner = self.lock();
        if inner.pending_rooms.contains(&room_id) {
            return Err(AskCreateError::Conflict);
        }
        // 先淘汰最早的终态记录；若仍满且全是未决提问则拒绝，保证内存有界。
        while inner.asks.len() >= MAX_ASKS_PER_ACCOUNT {
            let victim = inner
                .asks
                .iter()
                .filter(|(_, ask)| ask.snapshot.state.is_terminal())
                .min_by_key(|(_, ask)| ask.created_at)
                .map(|(id, _)| id.clone());
            let Some(victim) = victim else {
                return Err(AskCreateError::Full);
            };
            inner.asks.remove(&victim);
        }
        let ask_id = loop {
            let id = Uuid::new_v4().simple().to_string();
            if !inner.asks.contains_key(&id) {
                break id;
            }
        };
        let snapshot = AskSnapshot {
            ask_id: ask_id.clone(),
            state: AskState::Pending,
            expires_at: timestamp(timeout),
            answer: None,
        };
        let (updates, receiver) = watch::channel(snapshot.clone());
        let record = AskRecord {
            room_id,
            responders,
            created_at: now,
            deadline: now + timeout,
            bound_message_id: None,
            snapshot,
            updates,
        };
        inner.asks.insert(ask_id.clone(), record);
        inner.pending_rooms.insert(room_id);
        Ok((ask_id, receiver))
    }

    /// 若提问仍在等待且已到截止时间，转为 expired 并通知订阅者。
    fn expire_locked(inner: &mut AskStoreInner, ask_id: &str, now: Instant) {
        let ask = inner.asks.get_mut(ask_id);
        if let Some(record) = ask
            && record.snapshot.state == AskState::Pending
            && now >= record.deadline
        {
            record.snapshot.state = AskState::Expired;
            inner.pending_rooms.remove(&record.room_id);
            let _ = record.updates.send_replace(record.snapshot.clone());
        }
    }

    /// 扫描所有待答记录并让到期项转为 expired，由后台定时任务周期性调用。
    pub fn expire_due(&self) {
        let now = Instant::now();
        let mut inner = self.lock();
        let expired = inner
            .asks
            .iter()
            .filter(|(_, record)| {
                record.snapshot.state == AskState::Pending && now >= record.deadline
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for ask_id in expired {
            Self::expire_locked(&mut inner, &ask_id, now);
        }
    }

    /// 宿主连接不再就绪时取消所有未决提问，让等待中的 SSE 立即收到 cancelled。
    pub fn cancel_unready(&self, ready: bool) {
        if ready {
            return;
        }
        let mut inner = self.lock();
        let mut cancelled_rooms = Vec::new();
        for record in inner.asks.values_mut() {
            if record.snapshot.state == AskState::Pending {
                record.snapshot.state = AskState::Cancelled;
                cancelled_rooms.push(record.room_id);
                let _ = record.updates.send_replace(record.snapshot.clone());
            }
        }
        for room_id in cancelled_rooms {
            inner.pending_rooms.remove(&room_id);
        }
    }

    /// 服务停机时取消所有未决提问，释放等待中的 SSE 连接。
    pub fn cancel_all_pending(&self) {
        self.cancel_unready(false);
    }

    /// 创建提问后的发送失败清理：仅移除仍未定案的待答记录并释放房间占位。
    pub fn discard_pending(&self, ask_id: &str) {
        let mut inner = self.lock();
        if inner
            .asks
            .get(ask_id)
            .is_some_and(|record| record.snapshot.state == AskState::Pending)
            && let Some(record) = inner.asks.remove(ask_id)
        {
            inner.pending_rooms.remove(&record.room_id);
        }
    }

    /// 读取提问即时完整快照。
    pub fn snapshot(&self, ask_id: &str) -> Result<AskSnapshot, AskLookupError> {
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, ask_id, Instant::now());
        inner
            .asks
            .get(ask_id)
            .map(|record| record.snapshot.clone())
            .ok_or(AskLookupError::NotFound)
    }

    /// 订阅提问状态变化：返回当前快照与后续变化接收端。
    pub fn subscribe(
        &self,
        ask_id: &str,
    ) -> Result<(AskSnapshot, watch::Receiver<AskSnapshot>), AskLookupError> {
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, ask_id, Instant::now());
        let record = inner.asks.get(ask_id).ok_or(AskLookupError::NotFound)?;
        Ok((record.snapshot.clone(), record.updates.subscribe()))
    }

    /// 取消未决提问并唤醒 SSE；终态提问原样返回，重复取消幂等。
    pub fn cancel(&self, ask_id: &str) -> Result<AskSnapshot, AskLookupError> {
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, ask_id, Instant::now());
        let Some(record) = inner.asks.get_mut(ask_id) else {
            return Err(AskLookupError::NotFound);
        };
        if record.snapshot.state == AskState::Pending {
            record.snapshot.state = AskState::Cancelled;
            let room_id = record.room_id;
            let _ = record.updates.send_replace(record.snapshot.clone());
            inner.pending_rooms.remove(&room_id);
        }
        Ok(inner
            .asks
            .get(ask_id)
            .expect("提问刚被访问")
            .snapshot
            .clone())
    }

    /// 记下一次即将提交的出站消息，用于按发送顺序匹配机器人自发回显。
    pub fn note_outbound(&self, room_id: i64, ask_id: Option<String>) {
        let mut inner = self.lock();
        let queue = inner.outbound.entry(room_id).or_default();
        let now = Instant::now();
        queue.retain(|record| now.duration_since(record.at) <= ECHO_WAIT_TTL);
        while queue.len() >= MAX_OUTBOUND_PER_ROOM {
            queue.pop_front();
        }
        queue.push_back(OutboundRecord { ask_id, at: now });
    }

    /// 明确发送失败时撤销尚未产生回显的出站记录；结果未知时保留以消费迟到回显。
    pub fn forget_outbound(&self, room_id: i64, ask_id: Option<&str>) {
        let mut inner = self.lock();
        let Some(queue) = inner.outbound.get_mut(&room_id) else {
            return;
        };
        if let Some(position) = queue
            .iter()
            .position(|record| record.ask_id.as_deref() == ask_id)
        {
            queue.remove(position);
        }
        if queue.is_empty() {
            inner.outbound.remove(&room_id);
        }
    }

    /// 记录一条被撤回的消息 ID；之后到达的同 ID 入站消息不再作为回复。
    pub fn note_recalled(&self, msg_id: &str) {
        let mut inner = self.lock();
        if !inner.recalled.insert(msg_id.to_owned()) {
            return;
        }
        inner.recalled_order.push_back(msg_id.to_owned());
        while inner.recalled_order.len() > MAX_RECALLED_IDS {
            if let Some(oldest) = inner.recalled_order.pop_front() {
                inner.recalled.remove(&oldest);
            }
        }
    }

    /// 自发消息回显到达：按房间 FIFO 认领最早的出站记录并绑定提问远端 msg_id。
    fn bind_echo_locked(inner: &mut AskStoreInner, inbound: &AskInbound) {
        let now = Instant::now();
        let Some(queue) = inner.outbound.get_mut(&inbound.room_id) else {
            return;
        };
        queue.retain(|record| now.duration_since(record.at) <= ECHO_WAIT_TTL);
        let Some(record) = queue.pop_front() else {
            return;
        };
        if let Some(ask_id) = record.ask_id
            && let Some(ask) = inner.asks.get_mut(&ask_id)
            && ask.room_id == inbound.room_id
            && ask.snapshot.state == AskState::Pending
            && ask.bound_message_id.is_none()
        {
            ask.bound_message_id = Some(inbound.msg_id.clone());
        }
    }

    /// 处理一条入站消息：自发回显只绑定消息 ID，对端有效回复按规则定案。
    ///
    /// 匹配规则：已撤回消息忽略；群聊只认 `reply_to.msg_id` 等于已绑定提问
    /// 消息 ID 的回复；私聊认待答期间对端下一条消息；配置 responders 时只收
    /// 名单内 QQ；首个有效回复定案后后续回复忽略；过期或取消后的回复丢弃。
    pub fn receive(&self, inbound: &AskInbound) {
        if inbound.room_id == 0 || inbound.msg_id.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if inner.recalled.contains(&inbound.msg_id) {
            return;
        }
        if inbound.is_self {
            Self::bind_echo_locked(&mut inner, inbound);
            return;
        }
        let now = Instant::now();
        let Some(record) = inner
            .asks
            .values_mut()
            .find(|ask| ask.room_id == inbound.room_id && ask.snapshot.state == AskState::Pending)
        else {
            return;
        };
        if now >= record.deadline {
            record.snapshot.state = AskState::Expired;
            let room_id = record.room_id;
            let _ = record.updates.send_replace(record.snapshot.clone());
            inner.pending_rooms.remove(&room_id);
            return;
        }
        let Some(bound) = record.bound_message_id.as_deref() else {
            return;
        };
        if inbound.room_id < 0 && inbound.reply_to_msg_id.as_deref() != Some(bound) {
            return;
        }
        if record
            .responders
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&inbound.sender_id))
        {
            return;
        }
        record.snapshot.state = AskState::Answered;
        record.snapshot.answer = Some(AskAnswer {
            text: inbound.content.clone(),
            sender_id: inbound.sender_id,
            sender_name: inbound.sender_name.clone(),
            room_id: inbound.room_id,
            message_id: inbound.msg_id.clone(),
            answered_at: now_timestamp(),
        });
        let room_id = record.room_id;
        let _ = record.updates.send_replace(record.snapshot.clone());
        inner.pending_rooms.remove(&room_id);
    }
}

/// 把一次提问的 watch 通道转成 SSE 字节流：先推当前快照，每次变化推完整快照，
/// 终态快照发送后结束流。不做 Last-Event-ID 补发，也不支持跨提问全局流。
pub fn sse_stream(
    rx: watch::Receiver<AskSnapshot>,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send + 'static {
    stream::unfold((rx, true, false), |(mut rx, first, done)| async move {
        if done {
            return None;
        }
        if !first && rx.changed().await.is_err() {
            return None;
        }
        let snapshot = rx.borrow_and_update().clone();
        let terminal = snapshot.state.is_terminal();
        let data = serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".to_string());
        let frame = Bytes::from(format!("event: state\ndata: {data}\n\n"));
        Some((Ok(frame), (rx, false, terminal)))
    })
}
