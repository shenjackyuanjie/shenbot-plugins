//! 每个单元有一个独立的生命周期任务。路由、快照与受理资格在同一把短锁下切换，
//! 加载、插件回调、排空与协议写入都在锁外执行。

use std::{
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};

use ica_ext_sdk::{
    ConnectionState, DeleteMessage, HelloAck, HostClient, HostToPlugin, JoinRequest,
    MessageCandidate, MessageUpdated, NewMessage, PluginHandler, PluginManifest, Room,
    SharedAction, SharedCommand, SharedEntry, SharedReport, SharedResult, Shutdown,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};

use crate::{
    config::Unit,
    loader::{self, Factory},
};

mod generation;
#[cfg(test)]
mod tests;
mod worker;

use generation::Generation;
use worker::Worker;

pub struct Manager {
    core: Arc<Core>,
    workers: Mutex<JoinSet<()>>,
}

// 工厂只在加载成功后随代保存。串行切换失败时从旧映射重新构造，绝不重启已关闭的实例。
type Loaded = (PluginManifest, Arc<dyn PluginHandler>, Factory);
type Load = Arc<dyn Fn(&Unit) -> anyhow::Result<Loaded> + Send + Sync>;
type Outcome = Result<bool, &'static str>;

struct Request {
    action: SharedAction,
    reply: Option<oneshot::Sender<Outcome>>,
}

struct Core {
    units: Vec<Unit>,
    load: Load,
    registry: Mutex<Registry>,
    stop: watch::Sender<Option<Shutdown>>,
    // 串行化快照的采集与发送，避免并发自重载的旧快照覆盖新状态。
    reporting: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Registry {
    ack: Option<HelloAck>,
    connection_revision: u64,
    rooms_revision: u64,
    slots: Vec<Slot>,
    // 退场中、正在初始化的代都可能不在 active 上；外层期限先到也要立即撤销。
    scopes: Vec<Weak<HostClient>>,
    closing: bool,
}

struct Slot {
    entry: SharedEntry,
    active: Option<Generation>,
    // 每次受理都取走入口，操作完成后才归还。自重载与外部命令不能交叉热切。
    idle: Option<mpsc::Sender<Request>>,
}

impl Manager {
    pub fn new(units: Vec<Unit>) -> Self {
        let slots = units
            .iter()
            .map(|unit| Slot {
                entry: SharedEntry {
                    id: unit.id.clone(),
                    name: unit.id.clone(),
                    enabled: unit.enabled,
                    state: if unit.enabled { "starting" } else { "stopped" }.into(),
                },
                active: None,
                idle: None,
            })
            .collect();
        Self {
            core: Arc::new(Core {
                units,
                load: Arc::new(loader::load),
                registry: Mutex::new(Registry {
                    slots,
                    ..Default::default()
                }),
                stop: watch::channel(None).0,
                reporting: tokio::sync::Mutex::new(()),
            }),
            workers: Mutex::new(JoinSet::new()),
        }
    }

    fn route(&self, event: HostToPlugin) {
        let mut registry = self.core.lock();
        if registry.closing {
            return;
        }
        let Some(ack) = registry.ack.as_mut() else {
            return;
        };
        match &event {
            HostToPlugin::ConnectionState(connection) => {
                if connection.generation < ack.connection.generation {
                    return;
                }
                // self_id 是宿主确认的主账号，不跟随未通过身份校验的连接切换。
                if connection.ready {
                    ack.self_id = ack.self_id.or(connection.account);
                }
                let clear_rooms = !ack.rooms.is_empty()
                    && (!connection.ready || connection.generation != ack.connection.generation);
                if clear_rooms {
                    ack.rooms.clear();
                }
                ack.connection = connection.clone();
                registry.connection_revision += 1;
                if clear_rooms {
                    registry.rooms_revision += 1;
                }
            }
            HostToPlugin::RoomsUpdated { rooms } => {
                ack.rooms.clone_from(rooms);
                registry.rooms_revision += 1;
            }
            _ => {}
        }
        for slot in &mut registry.slots {
            if let Some(active) = &mut slot.active {
                active.dispatch(&event);
            }
        }
    }

    async fn command(&self, cmd: SharedCommand) -> Outcome {
        let (tx, rx) = oneshot::channel();
        {
            let mut registry = self.core.lock();
            if registry.closing {
                return Err("共享宿主正在关闭");
            }
            let slot = registry
                .slots
                .iter_mut()
                .find(|s| s.entry.id == cmd.id)
                .ok_or("未知子插件")?;
            slot.submit(Request {
                action: cmd.action,
                reply: Some(tx),
            })?;
        }
        rx.await.unwrap_or(Err("子插件管理任务已结束"))
    }
}

impl Slot {
    fn submit(&mut self, request: Request) -> Result<(), &'static str> {
        self.idle
            .take()
            .ok_or("子插件正忙")?
            .try_send(request)
            .map_err(|_| "子插件管理任务不可用")
    }
}

impl Core {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap()
    }

    async fn report(&self, host: &HostClient, result: Option<SharedResult>) {
        let _turn = self.reporting.lock().await;
        let entries = self.lock().slots.iter().map(|s| s.entry.clone()).collect();
        if let Err(error) = host.shared_report(SharedReport { entries, result }).await {
            tracing::warn!(%error, "共享插件状态上报失败");
        }
    }
}

#[async_trait::async_trait]
impl PluginHandler for Manager {
    fn shared_ids(&self) -> Vec<String> {
        self.core.units.iter().map(|unit| unit.id.clone()).collect()
    }

    async fn on_ready(&self, host: HostClient, mut ack: HelloAck) {
        if ack.connection.ready {
            ack.self_id = ack.self_id.or(ack.connection.account);
        }
        let mut started = Vec::new();
        {
            let mut registry = self.core.lock();
            if registry.closing || registry.ack.is_some() {
                return;
            }
            registry.ack = Some(ack);
            let mut workers = self.workers.lock().unwrap();
            for index in 0..self.core.units.len() {
                let (tx, rx) = oneshot::channel();
                started.push(rx);
                let worker = Worker::new(self.core.clone(), index, host.clone());
                workers.spawn(worker.run(tx));
            }
        }
        for ready in started {
            if ready.await.is_err() {
                tracing::warn!("子插件启动任务提前结束");
            }
        }
        if !self.core.lock().closing {
            self.core.report(&host, None).await;
        }
    }

    async fn on_shared_command(&self, host: HostClient, cmd: SharedCommand) {
        let req_id = cmd.req_id;
        let outcome = self.command(cmd).await;
        let result = SharedResult {
            req_id,
            ok: outcome.is_ok(),
            changed: outcome.unwrap_or(false),
            error: outcome.err().map(String::from),
        };
        self.core.report(&host, Some(result)).await;
    }

    async fn on_shutdown(&self, _host: HostClient, shutdown: Shutdown) {
        {
            let mut registry = self.core.lock();
            if registry.closing {
                return;
            }
            registry.closing = true;
            self.core.stop.send_replace(Some(shutdown));
        }
        let mut workers = std::mem::take(&mut *self.workers.lock().unwrap());
        let budget = Duration::from_millis(shutdown.grace_ms);
        if timeout(budget, async {
            while let Some(result) = workers.join_next().await {
                if result.is_err() {
                    tracing::warn!("子插件管理任务异常退出");
                }
            }
        })
        .await
        .is_err()
        {
            tracing::warn!("共享宿主排空超时，撤销剩余子插件");
            workers.abort_all();
        }
        let (scopes, slots) = {
            let mut registry = self.core.lock();
            let remaining: Vec<_> = registry
                .slots
                .iter_mut()
                .filter_map(|s| s.active.take())
                .collect();
            (std::mem::take(&mut registry.scopes), remaining)
        };
        for scope in scopes.into_iter().filter_map(|scope| scope.upgrade()) {
            scope.revoke();
        }
        drop(slots);
    }

    async fn on_message(&self, _: HostClient, msg: NewMessage) {
        self.route(HostToPlugin::NewMessage(msg));
    }
    async fn on_shared_system(&self, _: HostClient, msg: NewMessage) {
        self.route(HostToPlugin::SharedSystem(msg));
    }
    async fn on_message_candidate(&self, _: HostClient, msg: MessageCandidate) {
        self.route(HostToPlugin::MessageCandidate(msg));
    }
    async fn on_connection_state(&self, _: HostClient, state: ConnectionState) {
        self.route(HostToPlugin::ConnectionState(state));
    }
    async fn on_rooms_updated(&self, _: HostClient, rooms: Vec<Room>) {
        self.route(HostToPlugin::RoomsUpdated { rooms });
    }
    async fn on_join_request(&self, _: HostClient, request: JoinRequest) {
        self.route(HostToPlugin::JoinRequest(request));
    }
    async fn on_delete_message(&self, _: HostClient, delete: DeleteMessage) {
        self.route(HostToPlugin::DeleteMessage(delete));
    }
    async fn on_message_updated(&self, _: HostClient, update: MessageUpdated) {
        self.route(HostToPlugin::MessageUpdated(update));
    }
}
