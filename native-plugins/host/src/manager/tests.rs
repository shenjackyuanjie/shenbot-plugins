//! 内存通道模拟控制面；工厂只创建测试处理器，不加载 DLL 或访问外部服务。
use std::{collections::VecDeque, future::pending};

use ica_ext_sdk::{PluginToHost, SdkError, ShutdownReason, Subscribe};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Build {
    Old,
    New,
    Failed,
    Panic,
    Stuck,
}

#[derive(Default)]
struct Trace {
    lifecycle: Vec<(Build, &'static str)>,
    ready: Vec<(HostClient, HelloAck)>,
    messages: Vec<String>,
    snapshots: Vec<Option<u64>>,
    accepted: bool,
}

struct Probe(Build, Arc<Mutex<Trace>>);

#[async_trait::async_trait]
impl PluginHandler for Probe {
    async fn on_ready(&self, host: HostClient, ack: HelloAck) {
        {
            let mut trace = self.1.lock().unwrap();
            trace.lifecycle.push((self.0, "ready"));
            trace.ready.push((host, ack));
        }
        if self.0 == Build::Panic {
            panic!("模拟候选初始化异常");
        }
    }

    fn startup_error(&self) -> Option<String> {
        (self.0 == Build::Failed).then(|| "模拟监听器启动失败".into())
    }

    async fn on_connection_state(&self, _: HostClient, state: ConnectionState) {
        tokio::task::yield_now().await;
        self.1
            .lock()
            .unwrap()
            .snapshots
            .push(Some(state.generation));
    }

    async fn on_rooms_updated(&self, _: HostClient, _: Vec<Room>) {
        self.1.lock().unwrap().snapshots.push(None);
    }

    async fn on_shutdown(&self, _: HostClient, _: Shutdown) {
        self.1.lock().unwrap().lifecycle.push((self.0, "stop"));
        if self.0 == Build::Stuck {
            pending::<()>().await;
        }
    }

    async fn on_message(&self, host: HostClient, msg: NewMessage) {
        if msg.content == "/upgrade" {
            let accepted = host.request_reload(None).await.is_ok();
            self.1.lock().unwrap().accepted = accepted;
        }
        if msg.content == "/slow" {
            self.1.lock().unwrap().messages.push(msg.content);
            pending::<()>().await;
            return;
        }
        self.1.lock().unwrap().messages.push(msg.content);
    }
}

struct Fixture {
    manager: Manager,
    host: HostClient,
    frames: mpsc::Receiver<Vec<u8>>,
    trace: Arc<Mutex<Trace>>,
}

impl Fixture {
    async fn start(mode: &str, builds: impl Into<VecDeque<Build>>) -> Self {
        let mut manager = Manager::new(vec![Unit {
            id: "probe".into(),
            library: Default::default(),
            args: vec![],
            enabled: true,
            allow_self_reload: true,
            drain_timeout_ms: 500,
            reload_mode: mode.into(),
        }]);
        let trace = Arc::new(Mutex::new(Trace::default()));
        let log = trace.clone();
        let queue = Mutex::new(builds.into());
        Arc::get_mut(&mut manager.core).unwrap().load = Arc::new(move |_| {
            let build = queue.lock().unwrap().pop_front().expect("意外的重复加载");
            let log = log.clone();
            let factory: Factory = Arc::new(move || {
                Ok((
                    PluginManifest {
                        id: "probe".into(),
                        name: format!("{build:?}"),
                        version: "test".into(),
                        subscribe: Subscribe {
                            commands: vec![String::new(), "/".into()],
                            connection_events: true,
                            rooms_events: true,
                            ..Default::default()
                        },
                    },
                    Arc::new(Probe(build, log.clone())),
                ))
            });
            let (manifest, handler) = factory()?;
            Ok((manifest, handler, factory))
        });
        let (host, frames) = HostClient::channel(16);
        let ack = serde_json::from_value(serde_json::json!({
            "client_id":"test", "admin_list":[], "rooms":[], "connection":ConnectionState::default()
        }))
        .unwrap();
        manager.on_ready(host.clone(), ack).await;
        let mut fixture = Self {
            manager,
            host,
            frames,
            trace,
        };
        assert_eq!(fixture.report().await.entries[0].state, "active");
        fixture
    }

    async fn report(&mut self) -> SharedReport {
        let frame = timeout(Duration::from_secs(3), self.frames.recv())
            .await
            .unwrap()
            .unwrap();
        match serde_json::from_slice(&frame).unwrap() {
            PluginToHost::SharedReport(report) => report,
            _ => panic!("子插件不应向根宿主发出升级请求"),
        }
    }

    async fn command(&mut self, action: SharedAction) -> SharedReport {
        self.manager
            .on_shared_command(
                self.host.clone(),
                SharedCommand {
                    req_id: 9,
                    id: "probe".into(),
                    action,
                },
            )
            .await;
        let report = self.report().await;
        assert_eq!(report.result.as_ref().unwrap().req_id, 9);
        report
    }

    async fn stop(&self) {
        self.manager
            .on_shutdown(
                self.host.clone(),
                Shutdown {
                    reason: ShutdownReason::HostExit,
                    grace_ms: 1000,
                },
            )
            .await;
    }
}

fn message(content: &str) -> NewMessage {
    NewMessage {
        content: content.into(),
        room_id: -1,
        msg_id: "test".into(),
        sender_id: 2,
        sender_name: String::new(),
        role: String::new(),
        time_ms: 0,
        is_from_self: false,
        is_admin: true,
        is_reply: false,
        reply_to: None,
        files: vec![],
    }
}

#[tokio::test]
async fn serial_failure_reconstructs_the_previous_build_with_a_fresh_scope() {
    use Build::{Failed, Old};
    let mut f = Fixture::start("serial", [Old, Failed]).await;
    let report = f.command(SharedAction::Reload).await;
    assert!(!report.result.unwrap().ok);
    assert_eq!(report.entries[0].state, "active");
    let handles: Vec<_> = {
        let trace = f.trace.lock().unwrap();
        assert_eq!(
            trace.lifecycle,
            [
                (Old, "ready"),
                (Old, "stop"),
                (Failed, "ready"),
                (Failed, "stop"),
                (Old, "ready")
            ]
        );
        trace.ready.iter().map(|(host, _)| host.clone()).collect()
    };
    for old in &handles[..2] {
        assert!(matches!(
            old.request_reload(None).await,
            Err(SdkError::Closed)
        ));
    }
    assert!(handles[2].scoped_reload_allowed());
    f.stop().await;
    assert!(matches!(
        handles[2].request_reload(None).await,
        Err(SdkError::Closed)
    ));
}

#[tokio::test]
async fn overlap_panic_preserves_routing_and_candidate_sees_current_snapshot() {
    use Build::{Old, Panic};
    let mut f = Fixture::start("overlap", [Old, Panic]).await;
    // 同一轮投递超过单代容量的快照，最后一次连接仍需先于所属房间抵达。
    for generation in 1..=80 {
        f.manager
            .on_connection_state(
                f.host.clone(),
                ConnectionState {
                    account: Some(42),
                    ready: true,
                    generation,
                    ..Default::default()
                },
            )
            .await;
    }
    f.manager
        .on_rooms_updated(
            f.host.clone(),
            vec![Room {
                room_id: -1,
                room_name: "test".into(),
                utime: 0,
                unread_count: 0,
                priority: 0,
            }],
        )
        .await;
    let report = f.command(SharedAction::Reload).await;
    assert!(!report.result.unwrap().ok);
    assert_eq!(report.entries[0].name, "Old");
    f.manager
        .on_shared_system(f.host.clone(), message("/system"))
        .await;
    f.manager.on_message(f.host.clone(), message("other")).await;
    f.manager
        .on_message(f.host.clone(), message("/business"))
        .await;
    f.stop().await;
    let trace = f.trace.lock().unwrap();
    assert_eq!(trace.messages, ["/business"]);
    assert!(trace.snapshots.ends_with(&[Some(80), None]));
    assert_eq!(
        trace.lifecycle,
        [
            (Old, "ready"),
            (Panic, "ready"),
            (Panic, "stop"),
            (Old, "stop")
        ]
    );
    let ack = &trace.ready[1].1;
    assert_eq!(ack.self_id, Some(42));
    assert_eq!(ack.rooms[0].room_id, -1);
}

#[tokio::test]
async fn self_reload_finishes_the_triggering_callback_without_reloading_the_root() {
    let mut f = Fixture::start("serial", [Build::Old, Build::New]).await;
    f.manager
        .on_message(f.host.clone(), message("/upgrade"))
        .await;
    let report = f.report().await;
    assert_eq!(report.entries[0].name, "New");
    assert!(report.result.is_none());
    assert!(f.trace.lock().unwrap().accepted);
    f.stop().await;
}

#[tokio::test]
async fn cancelled_event_does_not_quarantine_a_clean_shutdown() {
    let mut f = Fixture::start("serial", [Build::Old, Build::New]).await;
    f.manager.on_message(f.host.clone(), message("/slow")).await;
    timeout(Duration::from_secs(2), async {
        while f.trace.lock().unwrap().messages.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let result = f.command(SharedAction::Reload).await;
    assert!(result.result.unwrap().ok);
    assert_eq!(result.entries[0].name, "New");
    f.stop().await;
}

#[tokio::test]
async fn timed_out_serial_listener_cannot_be_started_again() {
    let mut f = Fixture::start("serial", [Build::Stuck, Build::New]).await;
    let report = f.command(SharedAction::Reload).await;
    assert_eq!(report.entries[0].state, "failed");
    assert!(!report.result.unwrap().ok);
    assert!(!f.command(SharedAction::Enable).await.result.unwrap().ok);
    let stale = f.trace.lock().unwrap().ready[0].0.clone();
    assert!(matches!(
        stale.request_reload(None).await,
        Err(SdkError::Closed)
    ));
    f.stop().await;
    assert_eq!(f.trace.lock().unwrap().ready.len(), 1);
}

#[tokio::test]
async fn host_deadline_revokes_scope_even_when_worker_is_already_draining() {
    let f = Fixture::start("serial", [Build::Stuck]).await;
    let stale = f.trace.lock().unwrap().ready[0].0.clone();
    let stop = async {
        while f.trace.lock().unwrap().lifecycle.len() < 2 {
            tokio::task::yield_now().await;
        }
        f.manager
            .on_shutdown(
                f.host.clone(),
                Shutdown {
                    reason: ShutdownReason::HostExit,
                    grace_ms: 1,
                },
            )
            .await;
        assert!(!stale.scoped_reload_allowed());
    };
    let disable = f.manager.command(SharedCommand {
        id: "probe".into(),
        req_id: 11,
        action: SharedAction::Disable,
    });
    let (outcome, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(disable, stop)
    })
    .await
    .unwrap();
    assert!(outcome.is_err());
}
