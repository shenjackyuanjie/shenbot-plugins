use std::{
    collections::{HashSet, VecDeque},
    sync::Mutex,
};

use ica_ext_sdk::{ConnectionState, HelloAck, Room};

use crate::config::GroupDoorConfig;

const RECENT_JOIN_NOTICE_CAPACITY: usize = 512;

#[derive(Default)]
struct RecentJoinNotices {
    order: VecDeque<(i64, String)>,
    seen: HashSet<(i64, String)>,
}

impl RecentJoinNotices {
    /// 返回 `true` 表示首次见到并已记录；返回 `false` 表示已处理过（防止重复禁言）。
    fn mark_if_new(&mut self, room_id: i64, msg_id: &str) -> bool {
        let key = (room_id, msg_id.to_owned());
        if self.seen.contains(&key) {
            return false;
        }
        if self.order.len() >= RECENT_JOIN_NOTICE_CAPACITY
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.seen.insert(key);
        true
    }
}

pub struct RuntimeState {
    pub group_door: GroupDoorConfig,
    admins: Mutex<HashSet<i64>>,
    rooms: Mutex<Vec<Room>>,
    connection: Mutex<ConnectionState>,
    recent_join_notices: Mutex<RecentJoinNotices>,
}

impl RuntimeState {
    pub fn new(group_door: GroupDoorConfig) -> Self {
        Self {
            group_door,
            admins: Mutex::new(HashSet::new()),
            rooms: Mutex::new(Vec::new()),
            connection: Mutex::new(ConnectionState::default()),
            recent_join_notices: Mutex::new(RecentJoinNotices::default()),
        }
    }

    pub fn apply_hello_ack(&self, ack: &HelloAck) {
        {
            let mut admins = self.admins.lock().unwrap_or_else(|e| e.into_inner());
            admins.clear();
            admins.extend(ack.admin_list.iter().copied());
        }
        self.set_rooms(ack.rooms.clone());
        self.set_connection(ack.connection.clone());
    }

    pub fn set_rooms(&self, rooms: Vec<Room>) {
        let mut guard = self.rooms.lock().unwrap_or_else(|e| e.into_inner());
        *guard = rooms;
    }

    pub fn set_connection(&self, state: ConnectionState) {
        let mut guard = self.connection.lock().unwrap_or_else(|e| e.into_inner());
        *guard = state;
    }

    pub fn is_admin(&self, user_id: i64) -> bool {
        self.admins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&user_id)
    }

    pub fn has_room(&self, room_id: i64) -> bool {
        self.rooms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|room| room.room_id == room_id)
    }

    pub fn group_rooms(&self) -> Vec<Room> {
        self.rooms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|room| room.is_group())
            .cloned()
            .collect()
    }

    pub fn room_count(&self) -> usize {
        self.rooms.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn admin_count(&self) -> usize {
        self.admins.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn connection_snapshot(&self) -> ConnectionState {
        self.connection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn mark_join_notice_if_new(&self, room_id: i64, msg_id: &str) -> bool {
        self.recent_join_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mark_if_new(room_id, msg_id)
    }
}
