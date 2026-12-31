//! Shenbot 原生插件：群门卫（group_door）、Bridge 查询（bridge_query）与自动签到（sign）。

pub mod bridge_query;
pub mod config;
pub mod group_door;
pub mod sign;
pub mod state;

use std::sync::Arc;

use async_trait::async_trait;
use ext_common::HostLogLayer;
use ica_ext_sdk::{
    ConnectionState, HostClient, HostSnapshot, JoinRequest, NewMessage, PluginHandler,
    PluginManifest, Room, Shutdown, Subscribe,
};

use crate::{config::GroupDoorConfig, sign::SignService, state::RuntimeState};

pub const PLUGIN_ID: &str = "admin";
pub const PLUGIN_NAME: &str = "群管与签到工具集";

const UPGRADE: ext_common::Upgrade = ext_common::upgrade!("/admin", PLUGIN_ID);

pub fn plugin_manifest() -> PluginManifest {
    let mut commands = bridge_query::COMMANDS.commands();
    for cmd in sign::COMMANDS.commands() {
        if !commands.contains(&cmd) {
            commands.push(cmd);
        }
    }
    if !commands.iter().any(|cmd| UPGRADE.command.starts_with(cmd)) {
        commands.push(UPGRADE.command.into());
    }
    PluginManifest {
        id: PLUGIN_ID.into(),
        name: PLUGIN_NAME.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        subscribe: Subscribe {
            commands,
            all_messages: true,
            system_messages: true,
            join_requests: true,
            rooms_events: true,
            connection_events: true,
            ..Subscribe::default()
        },
    }
}

#[derive(Clone)]
pub struct AdminHandler {
    log_layer: HostLogLayer,
    state: Arc<RuntimeState>,
    sign: SignService,
}

impl AdminHandler {
    pub fn new(log_layer: HostLogLayer, group_door: GroupDoorConfig) -> Self {
        Self {
            log_layer,
            state: Arc::new(RuntimeState::new(group_door)),
            sign: SignService::new(),
        }
    }
}

#[async_trait]
impl PluginHandler for AdminHandler {
    async fn on_ready(&self, host: HostClient, snapshot: HostSnapshot) {
        self.log_layer.attach(host);
        self.state.apply_snapshot(&snapshot);
        tracing::info!(
            rooms = self.state.room_count(),
            admins = self.state.admin_count(),
            forward_rules = self.state.group_door.request_forwards.len(),
            mute_rules = self.state.group_door.mute_rules.len(),
            "admin 已就绪"
        );
    }

    async fn on_connection_state(&self, _host: HostClient, state: ConnectionState) {
        self.state.set_connection(state.clone());
        tracing::debug!(
            ready = state.ready,
            online = state.online,
            generation = state.generation,
            "收到 ICA 连接状态更新"
        );
    }

    async fn on_rooms_updated(&self, _host: HostClient, rooms: Vec<Room>) {
        let count = rooms.len();
        self.state.set_rooms(rooms);
        tracing::debug!(rooms = count, "已更新房间列表");
    }

    async fn on_join_request(&self, host: HostClient, request: JoinRequest) {
        if !self.sign.is_stopped() {
            group_door::handle_join_request(&self.state, &host, &request).await;
        }
    }

    async fn on_system_message(&self, host: HostClient, message: NewMessage) {
        if !self.sign.is_stopped() {
            group_door::handle_message(&self.state, &host, &message).await;
        }
    }

    async fn on_message(&self, host: HostClient, message: NewMessage) {
        if self.sign.is_stopped() || UPGRADE.handle(&host, &message).await {
            return;
        }
        group_door::handle_message(&self.state, &host, &message).await;
        bridge_query::handle_message(&self.state, &host, &message).await;
        self.sign.handle_message(&self.state, &host, &message).await;
    }

    async fn on_shutdown(&self, _host: HostClient, shutdown: Shutdown) {
        tracing::info!(
            reason = ?shutdown.reason,
            grace_ms = shutdown.grace_ms,
            "admin 收到停机信号"
        );
        self.sign.shutdown_and_wait().await;
    }
}

mod plugin;
pub use plugin::build_plugin;
