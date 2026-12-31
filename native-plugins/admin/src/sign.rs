use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration as StdDuration, Instant},
};

use chrono::{Duration, Local, NaiveDate, NaiveDateTime, NaiveTime};
use ica_ext_sdk::{
    HostClient, NewMessage, Room, SendMessage,
    commands::{Command, CommandRegistry},
};
use rand::RngExt;
use tokio::{
    sync::watch,
    task::{AbortHandle, JoinSet},
};
use tracing::instrument::WithSubscriber;

use crate::state::RuntimeState;

pub const SIGN_VERSION: &str = "0.3.5";
pub const CMD_PREFIX: &str = "/bot-sign";
pub const HELP_CMD: &str = "/bot-sign help";
pub const ALL_CMD: &str = "/bot-sign all";
pub const WARM_CMD: &str = "/bot-sign warm";
pub const HOT_CMD: &str = "/bot-sign hot";
pub const WANT_CMD: &str = "/bot-sign want";

pub const WARM_ACTIVE_SECONDS: i64 = 7 * 24 * 3600;
pub const HOT_ACTIVE_SECONDS: i64 = 12 * 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignRoute {
    Help,
    All,
    Warm,
    Hot,
    Want,
}

pub const COMMANDS: CommandRegistry<SignRoute> = CommandRegistry::new(&[
    Command::new(CMD_PREFIX, SignRoute::Help).aliases(&[HELP_CMD]),
    Command::new(ALL_CMD, SignRoute::All),
    Command::new(WARM_CMD, SignRoute::Warm),
    Command::new(HOT_CMD, SignRoute::Hot),
    Command::new(WANT_CMD, SignRoute::Want),
]);

pub fn help_message() -> String {
    format!(
        "bot sign v{SIGN_VERSION} - 似乎有点用的自动签到\n\
         {ALL_CMD} - 签到所有群\n\
         {WARM_CMD} - 签到7天内有活动的群\n\
         {HOT_CMD} - 签到半天内有活动的群\n\
         {WANT_CMD} <24小时制(10:00)> - 在下一次指定时间签到当前群\n\
         /admin upgrade [git]：宿主管理员构建并热重载，可选先快进更新。\n\
         {HELP_CMD} - 查看帮助信息\n\
         {CMD_PREFIX} - 查看帮助信息\n"
    )
}

#[derive(Debug)]
struct ScheduledPlan {
    planned_at: NaiveDateTime,
    token: u64,
    handle: Option<AbortHandle>,
}

impl ScheduledPlan {
    fn abort(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

#[derive(Debug)]
pub struct SignState {
    sign_date: NaiveDate,
    sign_rec: HashMap<i64, NaiveDateTime>,
    sign_plan: HashMap<i64, ScheduledPlan>,
    in_flight: HashSet<i64>,
    next_token: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReserveDecision {
    AlreadySignedToday,
    DuplicatePlan {
        fmt_time: String,
    },
    KeepEarlierPlan {
        previous_text: String,
    },
    Schedule {
        want_time: NaiveDateTime,
        delay: StdDuration,
        token: u64,
        replaced_existing: bool,
        fmt_time: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackAction {
    Skip,
    ExecuteSign,
}

impl SignState {
    pub fn new(now: NaiveDateTime) -> Self {
        Self {
            sign_date: now.date(),
            sign_rec: HashMap::new(),
            sign_plan: HashMap::new(),
            in_flight: HashSet::new(),
            next_token: 0,
        }
    }

    pub fn reset_daily_state(&mut self, now: NaiveDateTime) {
        if now.date() == self.sign_date {
            return;
        }
        self.sign_date = now.date();
        self.sign_rec
            .retain(|_, signed_at| signed_at.date() == now.date());
        // 预约不等于已签到，跨日后保留今天及之后的预约。
        let expired_rooms: Vec<i64> = self
            .sign_plan
            .iter()
            .filter_map(|(&room_id, plan)| (plan.planned_at.date() < now.date()).then_some(room_id))
            .collect();
        for room_id in expired_rooms {
            if let Some(mut plan) = self.sign_plan.remove(&room_id) {
                plan.abort();
            }
        }
    }

    pub fn is_signed_on(&self, room_id: i64, date: NaiveDate) -> bool {
        self.sign_rec
            .get(&room_id)
            .is_some_and(|signed_at| signed_at.date() == date)
    }

    pub fn planned_time(&self, room_id: i64) -> Option<NaiveDateTime> {
        self.sign_plan.get(&room_id).map(|p| p.planned_at)
    }

    pub fn record_signed(&mut self, room_id: i64, signed_at: NaiveDateTime) {
        self.sign_rec.insert(room_id, signed_at);
    }

    /// 计算签到计划，过滤已经早于计划时间签到的群。
    pub fn build_sign_plan(
        &self,
        now: NaiveDateTime,
        rooms: &[Room],
        delays: &[f64],
    ) -> (Vec<f64>, Vec<Room>, f64) {
        let mut use_time = 0.0_f64;
        let mut sign_rooms = Vec::new();
        for (&delay, room) in delays.iter().zip(rooms.iter()) {
            use_time += delay;
            let plan_time = now + Duration::milliseconds((use_time * 1000.0) as i64);
            if self
                .sign_rec
                .get(&room.room_id)
                .is_some_and(|&signed_at| signed_at < plan_time)
            {
                continue;
            }
            sign_rooms.push(room.clone());
        }
        let selected_delays = delays[..sign_rooms.len()].to_vec();
        (selected_delays, sign_rooms, use_time)
    }

    /// 计算最近活跃群签到计划，按 `utime` 降序排列。
    pub fn build_recent_sign_plan(
        &self,
        now: NaiveDateTime,
        now_unix_secs: i64,
        rooms: &[Room],
        delays: &[f64],
        active_seconds: i64,
    ) -> (Vec<f64>, Vec<Room>, f64) {
        let mut use_time = 0.0_f64;
        let mut active_rooms = Vec::new();
        let cutoff = now_unix_secs - active_seconds;
        for (&delay, room) in delays.iter().zip(rooms.iter()) {
            use_time += delay;
            let plan_time = now + Duration::milliseconds((use_time * 1000.0) as i64);
            if self
                .sign_rec
                .get(&room.room_id)
                .is_some_and(|&signed_at| signed_at < plan_time)
            {
                continue;
            }
            if room.utime.div_euclid(1000) < cutoff {
                continue;
            }
            active_rooms.push(room.clone());
        }
        let selected_delays = delays[..active_rooms.len()].to_vec();
        active_rooms.sort_by_key(|room| std::cmp::Reverse(room.utime));
        (selected_delays, active_rooms, use_time)
    }

    pub fn reserve_want(
        &mut self,
        room_id: i64,
        now: NaiveDateTime,
        user_time: NaiveTime,
    ) -> ReserveDecision {
        let mut want_time = now.date().and_time(user_time);
        if now >= want_time {
            want_time += Duration::days(1);
        }
        let fmt_time = want_time.format("%m-%d %H:%M").to_string();

        if self.is_signed_on(room_id, want_time.date()) {
            return ReserveDecision::AlreadySignedToday;
        }

        let replaced_existing = if let Some(previous) = self.sign_plan.get(&room_id) {
            if previous.planned_at == want_time {
                return ReserveDecision::DuplicatePlan { fmt_time };
            }
            if previous.planned_at < want_time {
                return ReserveDecision::KeepEarlierPlan {
                    previous_text: previous.planned_at.format("%m-%d %H:%M").to_string(),
                };
            }
            true
        } else {
            false
        };

        if let Some(mut old) = self.sign_plan.remove(&room_id) {
            old.abort();
        }

        self.next_token = self.next_token.wrapping_add(1);
        let token = self.next_token;
        self.sign_plan.insert(
            room_id,
            ScheduledPlan {
                planned_at: want_time,
                token,
                handle: None,
            },
        );

        let delay = (want_time - now)
            .to_std()
            .unwrap_or_else(|_| StdDuration::from_secs(0));

        ReserveDecision::Schedule {
            want_time,
            delay,
            token,
            replaced_existing,
            fmt_time,
        }
    }

    fn attach_plan_handle(&mut self, room_id: i64, token: u64, handle: AbortHandle) {
        if let Some(plan) = self.sign_plan.get_mut(&room_id)
            && plan.token == token
        {
            plan.handle = Some(handle);
        } else {
            handle.abort();
        }
    }

    /// 定时任务触发时的状态校验与认领；返回 `ExecuteSign` 表示已占用 `in_flight`，调用方完成后必须调用 `finish_sign`。
    pub fn claim_scheduled_callback(
        &mut self,
        room_id: i64,
        token: u64,
        want_time: NaiveDateTime,
        callback_now: NaiveDateTime,
    ) -> CallbackAction {
        let matches_token = self
            .sign_plan
            .get(&room_id)
            .is_some_and(|plan| plan.token == token);
        if !matches_token {
            return CallbackAction::Skip;
        }
        self.sign_plan.remove(&room_id);

        if callback_now.date() != want_time.date() {
            return CallbackAction::Skip;
        }
        if self.is_signed_on(room_id, callback_now.date()) {
            return CallbackAction::Skip;
        }
        if !self.in_flight.insert(room_id) {
            return CallbackAction::Skip;
        }
        CallbackAction::ExecuteSign
    }

    /// 批量签到认领单个群，防止同日重复或并发冲突。
    pub fn try_claim_batch_sign(&mut self, room_id: i64, now: NaiveDateTime) -> bool {
        if self.is_signed_on(room_id, now.date()) {
            return false;
        }
        self.in_flight.insert(room_id)
    }

    pub fn finish_sign(&mut self, room_id: i64, succeeded_at: Option<NaiveDateTime>) {
        self.in_flight.remove(&room_id);
        if let Some(at) = succeeded_at {
            self.sign_rec.insert(room_id, at);
        }
    }

    pub fn cancel_all_plans(&mut self) -> usize {
        let count = self.sign_plan.len();
        for (_, mut plan) in self.sign_plan.drain() {
            plan.abort();
        }
        count
    }
}

pub fn parse_want_time(content: &str) -> Option<NaiveTime> {
    let parts: Vec<&str> = content.split_whitespace().collect();
    if parts.len() != 3 || parts[0] != CMD_PREFIX || parts[1] != "want" {
        return None;
    }
    NaiveTime::parse_from_str(parts[2], "%H:%M").ok()
}

pub fn can_handle_message(state: &RuntimeState, msg: &NewMessage) -> bool {
    msg.is_from_self || state.is_admin(msg.sender_id)
}

#[derive(Clone)]
pub struct SignService {
    state: Arc<Mutex<SignState>>,
    shutdown_tx: watch::Sender<bool>,
    // 预约触发后会从 sign_plan 移除；仍需跟踪它直到宿主回执和回复结束。
    tasks: Arc<Mutex<JoinSet<()>>>,
}

impl Default for SignService {
    fn default() -> Self {
        Self::new()
    }
}

impl SignService {
    pub fn new() -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            state: Arc::new(Mutex::new(SignState::new(Local::now().naive_local()))),
            shutdown_tx,
            tasks: Arc::new(Mutex::new(JoinSet::new())),
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    pub fn shutdown(&self) {
        self.shutdown_tx.send_replace(true);
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .abort_all();
        let cancelled = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel_all_plans();
        tracing::info!(cancelled, "已取消所有待执行签到定时任务");
    }

    pub(crate) async fn shutdown_and_wait(&self) {
        self.shutdown();
        let mut tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        while tasks.join_next().await.is_some() {}
    }

    pub async fn handle_message(
        &self,
        runtime: &RuntimeState,
        host: &HostClient,
        msg: &NewMessage,
    ) {
        let now_local = Local::now();
        let now = now_local.naive_local();
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.reset_daily_state(now);
        }

        if !can_handle_message(runtime, msg) {
            return;
        }

        let Some(hit) = COMMANDS.resolve(msg.content.trim()) else {
            return;
        };

        match hit.action {
            SignRoute::Help if hit.rest.is_empty() => {
                reply(host, msg, help_message()).await;
            }
            SignRoute::All if hit.rest.is_empty() => {
                self.handle_sign_all(runtime, host, msg, now).await;
            }
            SignRoute::Warm if hit.rest.is_empty() => {
                self.handle_sign_recent(
                    runtime,
                    host,
                    msg,
                    now,
                    now_local.timestamp(),
                    WARM_ACTIVE_SECONDS,
                    "7天内有活动",
                )
                .await;
            }
            SignRoute::Hot if hit.rest.is_empty() => {
                self.handle_sign_recent(
                    runtime,
                    host,
                    msg,
                    now,
                    now_local.timestamp(),
                    HOT_ACTIVE_SECONDS,
                    "半天内有活动",
                )
                .await;
            }
            SignRoute::Want => {
                self.handle_sign_want(host, msg).await;
            }
            _ => {}
        }
    }

    async fn handle_sign_all(
        &self,
        runtime: &RuntimeState,
        host: &HostClient,
        msg: &NewMessage,
        now: NaiveDateTime,
    ) {
        let started = Instant::now();
        let rooms = runtime.group_rooms();
        let random_delays = generate_delays(rooms.len());
        let (delays, sign_rooms, use_time) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.build_sign_plan(now, &rooms, &random_delays)
        };

        reply(
            host,
            msg,
            format!("将要签到{}个群\n需要 {use_time:.2} 秒", sign_rooms.len()),
        )
        .await;

        let signed = self.send_room_signs(host, &delays, &sign_rooms).await;
        let cost_time = started.elapsed().as_secs_f64();
        reply(
            host,
            msg,
            format!("✅已签到 {} 个 群\n耗时 {cost_time:.2} 秒", signed.len()),
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_sign_recent(
        &self,
        runtime: &RuntimeState,
        host: &HostClient,
        msg: &NewMessage,
        now: NaiveDateTime,
        now_unix_secs: i64,
        active_seconds: i64,
        label: &str,
    ) {
        let started = Instant::now();
        let rooms = runtime.group_rooms();
        let random_delays = generate_delays(rooms.len());
        let (delays, active_rooms, use_time) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.build_recent_sign_plan(now, now_unix_secs, &rooms, &random_delays, active_seconds)
        };
        if active_rooms.is_empty() {
            return;
        }

        reply(
            host,
            msg,
            format!(
                "将要签到 {} 个 {label}的群\n需要 {use_time:.2} 秒",
                active_rooms.len()
            ),
        )
        .await;

        let signed = self.send_room_signs(host, &delays, &active_rooms).await;
        let cost_time = started.elapsed().as_secs_f64();
        reply(
            host,
            msg,
            format!(
                "✅已签到 {} 个 {label}的群\n耗时{cost_time:.2}秒",
                signed.len()
            ),
        )
        .await;
    }

    async fn send_room_signs(&self, host: &HostClient, delays: &[f64], rooms: &[Room]) -> Vec<i64> {
        let mut signed = Vec::new();
        let mut shutdown_rx = self.shutdown_tx.subscribe();

        for (&delay_secs, room) in delays.iter().zip(rooms.iter()) {
            if *shutdown_rx.borrow() {
                break;
            }
            let now = Local::now().naive_local();
            let claimed = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.try_claim_batch_sign(room.room_id, now)
            };
            if !claimed {
                continue;
            }

            let ok = host.send_room_sign_in(room.room_id).await.is_ok();
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.finish_sign(room.room_id, ok.then_some(now));
            }
            if !ok {
                continue;
            }
            signed.push(room.room_id);

            let sleep_duration = StdDuration::from_secs_f64(delay_secs.max(0.0));
            tokio::select! {
                _ = tokio::time::sleep(sleep_duration) => {}
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
        signed
    }

    async fn handle_sign_want(&self, host: &HostClient, msg: &NewMessage) {
        let Some(user_time) = parse_want_time(&msg.content) else {
            reply(host, msg, format!("用法：{WANT_CMD} <HH:MM>，例如 13:00")).await;
            return;
        };

        let room_id = msg.room_id;
        let now = Local::now().naive_local();
        let decision = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if *self.shutdown_tx.borrow() {
                return;
            }
            guard.reserve_want(room_id, now, user_time)
        };

        match decision {
            ReserveDecision::AlreadySignedToday => {
                reply(host, msg, "拜托, 签过了欸".into()).await;
            }
            ReserveDecision::DuplicatePlan { fmt_time } => {
                reply(host, msg, format!("已经预约过 {fmt_time} 签到了")).await;
            }
            ReserveDecision::KeepEarlierPlan { previous_text } => {
                reply(
                    host,
                    msg,
                    format!("已有更早的 {previous_text} 签到预约，保留原计划"),
                )
                .await;
            }
            ReserveDecision::Schedule {
                want_time,
                delay,
                token,
                replaced_existing,
                fmt_time,
            } => {
                let state = self.state.clone();
                let host_clone = host.clone();
                let reply_msg = msg.clone();
                let mut shutdown_rx = self.shutdown_tx.subscribe();

                {
                    let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
                    if *shutdown_rx.borrow() {
                        return;
                    }
                    while tasks.try_join_next().is_some() {}
                    let handle = tasks.spawn(
                        async move {
                            tokio::select! {
                                _ = tokio::time::sleep(delay) => {}
                                _ = shutdown_rx.changed() => {
                                    if *shutdown_rx.borrow() {
                                        return;
                                    }
                                }
                            }

                            let callback_now = Local::now().naive_local();
                            let action = {
                                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                                guard.claim_scheduled_callback(
                                    room_id,
                                    token,
                                    want_time,
                                    callback_now,
                                )
                            };
                            if action != CallbackAction::ExecuteSign || *shutdown_rx.borrow() {
                                return;
                            }

                            let ok = host_clone.send_room_sign_in(room_id).await.is_ok();
                            {
                                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                                guard.finish_sign(room_id, ok.then_some(callback_now));
                            }
                            if ok {
                                reply(&host_clone, &reply_msg, "已发送当前群的签到请求".into())
                                    .await;
                            } else {
                                reply(&host_clone, &reply_msg, "签到发送失败，可以重新预约".into())
                                    .await;
                            }
                        }
                        .with_current_subscriber(),
                    );
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.attach_plan_handle(room_id, token, handle);
                }

                let action = if replaced_existing {
                    "将提前到"
                } else {
                    "将在"
                };
                reply(host, msg, format!("{action} {fmt_time} 开始签到")).await;
            }
        }
    }
}

fn generate_delays(count: usize) -> Vec<f64> {
    let mut rng = rand::rng();
    (0..count).map(|_| rng.random_range(0.0..3.0)).collect()
}

async fn reply(host: &HostClient, msg: &NewMessage, text: String) {
    let send = SendMessage {
        room_id: msg.room_id,
        reply_to: Some(msg.msg_id.clone()),
        text: Some(text),
        ..SendMessage::default()
    };
    if let Err(err) = host.send_message(send).await {
        tracing::warn!("sign：发送回复失败：{err}");
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;

    fn dt(y: i32, m: u32, d: u32, h: u32, min: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, 0)
            .unwrap()
    }

    fn room(room_id: i64, utime: i64) -> Room {
        Room {
            room_id,
            room_name: format!("room-{room_id}"),
            utime,
            unread_count: 0,
            priority: 0,
        }
    }

    #[test]
    fn recent_plan_filters_by_current_time_and_sorts_descending() {
        let now = dt(2026, 10, 23, 12, 0);
        let now_ts = 1_792_756_800_i64;
        let state = SignState::new(dt(2026, 10, 23, 0, 0));
        let rooms = vec![
            room(-102, (now_ts - 13 * 3600) * 1000),
            room(-101, (now_ts - 3600) * 1000),
            room(-103, (now_ts - 600) * 1000),
        ];
        let (_, selected, _) =
            state.build_recent_sign_plan(now, now_ts, &rooms, &[0.5, 0.5, 0.5], HOT_ACTIVE_SECONDS);
        let ids: Vec<i64> = selected.into_iter().map(|r| r.room_id).collect();
        assert_eq!(ids, vec![-103, -101]);
    }

    #[test]
    fn reservation_dedup_earlier_override_and_wrong_day_guard() {
        let now = dt(2026, 10, 23, 12, 0);
        let mut state = SignState::new(now);

        let first = state.reserve_want(-1, now, NaiveTime::from_hms_opt(15, 0, 0).unwrap());
        let first_token = match first {
            ReserveDecision::Schedule {
                token,
                replaced_existing: false,
                ..
            } => token,
            other => panic!("unexpected decision: {other:?}"),
        };

        assert!(matches!(
            state.reserve_want(-1, now, NaiveTime::from_hms_opt(15, 0, 0).unwrap()),
            ReserveDecision::DuplicatePlan { .. }
        ));
        assert!(matches!(
            state.reserve_want(-1, now, NaiveTime::from_hms_opt(16, 0, 0).unwrap()),
            ReserveDecision::KeepEarlierPlan { .. }
        ));

        let earlier = state.reserve_want(-1, now, NaiveTime::from_hms_opt(14, 0, 0).unwrap());
        let (second_token, want_time) = match earlier {
            ReserveDecision::Schedule {
                token,
                want_time,
                replaced_existing: true,
                ..
            } => (token, want_time),
            other => panic!("unexpected decision: {other:?}"),
        };

        // 旧预约 token 失效
        assert_eq!(
            state.claim_scheduled_callback(-1, first_token, dt(2026, 10, 23, 15, 0), want_time),
            CallbackAction::Skip
        );
        // 跨日延迟触发不签到并清理计划
        assert_eq!(
            state.claim_scheduled_callback(-1, second_token, want_time, dt(2026, 10, 24, 14, 0)),
            CallbackAction::Skip
        );
        assert!(state.planned_time(-1).is_none());
    }

    #[test]
    fn midnight_reset_preserves_tomorrow_plan_and_batch_sign_suppresses_callback() {
        let day1 = dt(2026, 10, 23, 12, 0);
        let mut state = SignState::new(day1);
        state.record_signed(-2, day1);

        let decision = state.reserve_want(-1, day1, NaiveTime::from_hms_opt(10, 0, 0).unwrap());
        let (token, want_time) = match decision {
            ReserveDecision::Schedule {
                token, want_time, ..
            } => (token, want_time),
            other => panic!("unexpected decision: {other:?}"),
        };
        assert_eq!(want_time, dt(2026, 10, 24, 10, 0));

        // 跨日重置：清理昨日已签记录，但保留今日 10:00 的待执行预约
        let midnight = dt(2026, 10, 24, 0, 0);
        state.reset_daily_state(midnight);
        assert!(!state.is_signed_on(-2, midnight.date()));
        assert!(!state.is_signed_on(-1, midnight.date()));
        assert_eq!(state.planned_time(-1), Some(want_time));

        // 如果批量签到先签了 -1，定时回调触发时应跳过
        assert!(state.try_claim_batch_sign(-1, dt(2026, 10, 24, 9, 0)));
        state.finish_sign(-1, Some(dt(2026, 10, 24, 9, 0)));
        assert_eq!(
            state.claim_scheduled_callback(-1, token, want_time, want_time),
            CallbackAction::Skip
        );
    }
}
