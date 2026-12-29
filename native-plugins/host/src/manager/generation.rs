use std::{
    collections::VecDeque,
    future::Future,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::FutureExt;
use ica_ext_sdk::{HostClient, HostToPlugin, PluginHandler, PluginManifest, Shutdown, Subscribe};
use tokio::{
    task::JoinSet,
    time::{Instant, timeout_at},
};

use super::{Factory, Loaded};

// 与独立进程 SDK 一致；一个慢插件不能耗尽其他单元的事件额度。
const MAX_EVENTS: usize = 32;

pub(super) struct Generation {
    pub manifest: PluginManifest,
    pub handler: Arc<dyn PluginHandler>,
    pub factory: Factory,
    scope: Arc<HostClient>,
    pub token: Arc<()>,
    snapshots: Arc<Mutex<Option<VecDeque<HostToPlugin>>>>,
    events: JoinSet<()>,
}

impl Drop for Generation {
    fn drop(&mut self) {
        // 也覆盖父任务被取消、失败的候选以及 SDK 提前断管。
        self.scope.revoke();
        self.events.abort_all();
    }
}

impl Generation {
    pub fn new(
        (manifest, handler, factory): Loaded,
        scope: Arc<HostClient>,
        token: Arc<()>,
    ) -> Self {
        Self {
            manifest,
            handler,
            factory,
            scope,
            token,
            snapshots: Default::default(),
            events: JoinSet::new(),
        }
    }

    pub fn host(&self) -> HostClient {
        self.scope.as_ref().clone()
    }

    pub fn dispatch(&mut self, event: &HostToPlugin) {
        if !subscribed(&self.manifest.subscribe, event) {
            return;
        }
        while self.events.try_join_next().is_some() {}
        if matches!(
            event,
            HostToPlugin::ConnectionState(_) | HostToPlugin::RoomsUpdated { .. }
        ) {
            self.snapshot(event.clone());
            return;
        }
        if self.events.len() >= MAX_EVENTS {
            tracing::warn!(id = %self.manifest.id, "子插件事件积压，丢弃新事件");
            return;
        }
        let handler = self.handler.clone();
        let host = self.host();
        let event = event.clone();
        self.events.spawn(async move {
            deliver(&*handler, &host, event).await;
        });
    }

    // 只在有待派发的状态时运行一个串行任务；None 表示当前无需接续旧任务。
    fn snapshot(&mut self, mut event: HostToPlugin) {
        let mut pending = self.snapshots.lock().unwrap();
        if let Some(queue) = pending.as_mut() {
            if queue.len() == MAX_EVENTS {
                // 积压时只保留末次房间、所属连接和之后可能出现的新连接。
                let rooms = queue
                    .iter()
                    .rposition(|e| matches!(e, HostToPlugin::RoomsUpdated { .. }));
                let latest = queue
                    .iter()
                    .rposition(|e| matches!(e, HostToPlugin::ConnectionState(_)));
                let owner = rooms.and_then(|end| {
                    (0..end)
                        .rev()
                        .find(|&i| matches!(queue[i], HostToPlugin::ConnectionState(_)))
                });
                let mut indices = 0..;
                queue.retain(|_| {
                    let i = indices.next();
                    i == rooms || i == latest || i == owner
                });
            }
            queue.push_back(event);
            return;
        }
        *pending = Some(VecDeque::new());
        let snapshots = self.snapshots.clone();
        let handler = self.handler.clone();
        let host = self.host();
        self.events.spawn(async move {
            loop {
                deliver(&*handler, &host, event).await;
                let mut pending = snapshots.lock().unwrap();
                let Some(next) = pending.as_mut().and_then(VecDeque::pop_front) else {
                    *pending = None;
                    return;
                };
                event = next;
            }
        });
    }

    pub async fn drain(mut self, mut shutdown: Shutdown) -> Result<(), &'static str> {
        // 先停止投递并排空已受理事件，再关闭监听器，避免在 shutdown 之后才进入旧回调。
        // 为插件自行派生的后台任务及端口释放预留一段独立时间。
        let grace = Duration::from_millis(shutdown.grace_ms);
        let deadline = Instant::now() + grace;
        let reserved = (grace / 2).min(Duration::from_secs(2));
        let drained = timeout_at(deadline - reserved, async {
            while self.events.join_next().await.is_some() {}
        })
        .await
        .is_ok();
        if !drained {
            self.events.abort_all();
        }
        shutdown.grace_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        timeout_at(
            deadline,
            isolated(async {
                if !drained {
                    self.events.shutdown().await;
                }
                self.handler.on_shutdown(self.host(), shutdown).await;
            }),
        )
        .await
        .map_err(|_| "子插件退场超时")?
        .map_err(|_| "子插件退场异常")?;
        // 取消后已成功 join，且 on_shutdown 在总期限内确认完成，可以重新挂载。
        if !drained {
            tracing::warn!(id=%self.manifest.id, "已在退场期限内取消并回收未完成的事件；不自动重放");
        }
        Ok(())
    }
}

pub(super) async fn isolated(future: impl Future<Output = ()>) -> Result<(), &'static str> {
    AssertUnwindSafe(future)
        .catch_unwind()
        .await
        .map_err(|_| "子插件回调异常")
}

fn subscribed(subscribe: &Subscribe, event: &HostToPlugin) -> bool {
    match event {
        HostToPlugin::SharedSystem(_) => subscribe.system_messages,
        HostToPlugin::NewMessage(msg) => {
            subscribe.all_messages
                || subscribe
                    .commands
                    .iter()
                    .any(|prefix| !prefix.is_empty() && msg.content.starts_with(prefix))
        }
        HostToPlugin::MessageCandidate(_) => subscribe.message_candidates,
        HostToPlugin::ConnectionState(_) => subscribe.connection_events,
        HostToPlugin::RoomsUpdated { .. } => subscribe.rooms_events,
        HostToPlugin::JoinRequest(_) => subscribe.join_requests,
        HostToPlugin::DeleteMessage(_) => subscribe.delete_messages,
        HostToPlugin::MessageUpdated(_) => subscribe.message_updates,
        _ => false,
    }
}

async fn deliver(handler: &dyn PluginHandler, scope: &HostClient, event: HostToPlugin) {
    let host = scope.clone();
    if isolated(async {
        match event {
            HostToPlugin::NewMessage(msg) | HostToPlugin::SharedSystem(msg) => {
                handler.on_message(host, msg).await
            }
            HostToPlugin::MessageCandidate(msg) => handler.on_message_candidate(host, msg).await,
            HostToPlugin::ConnectionState(state) => handler.on_connection_state(host, state).await,
            HostToPlugin::RoomsUpdated { rooms } => handler.on_rooms_updated(host, rooms).await,
            HostToPlugin::JoinRequest(request) => handler.on_join_request(host, request).await,
            HostToPlugin::DeleteMessage(delete) => handler.on_delete_message(host, delete).await,
            HostToPlugin::MessageUpdated(update) => handler.on_message_updated(host, update).await,
            _ => unreachable!("管理事件不能投递到子插件"),
        }
    })
    .await
    .is_err()
    {
        scope.error("子插件事件回调异常，已隔离");
    }
}
