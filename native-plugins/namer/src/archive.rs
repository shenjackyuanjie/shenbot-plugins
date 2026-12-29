//! 实时存档按请求绑定任务，不使用全局当前账号或跨请求共享的调用索引。

mod model;
mod pg;
mod summary;
#[cfg(test)]
mod tests;

use std::{
    fmt,
    sync::{Arc, Mutex},
    time::Instant,
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

pub use model::{engine_input, group, pair_members, split_parts};
use summary::{Entry, Summary, failure};

#[derive(Debug)]
struct ArchiveError(&'static str);

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ArchiveError {}

pub fn is_archive_error(error: &anyhow::Error) -> bool {
    error.is::<ArchiveError>()
}

pub struct Source {
    pub platform: String,
    pub account: String,
    pub room_id: String,
    pub message_id: String,
    pub sender_id: String,
}

struct Session {
    live: pg::Live,
    input: Value,
    invalid: bool,
    progress: Mutex<Progress>,
}

#[derive(Default)]
struct Progress {
    summary: Summary,
    // 先记在途数，只有数据库确认写入终态才递减。中断或写失败时不能发布 job 结果。
    pending: usize,
}

impl Progress {
    fn take_summary(&mut self) -> Result<Summary> {
        ensure!(self.pending == 0, ArchiveError("archive_unavailable"));
        Ok(std::mem::take(&mut self.summary))
    }
}

pub struct Job(Option<Arc<Session>>);

/// None 仅表示来源重复；未配置连接时仍需正常执行命令。
pub async fn begin(
    cfg: &crate::Settings,
    source: Source,
    cmd: &str,
    input: &str,
    rounds: u32,
) -> Result<Option<Job>> {
    if !cfg.telemetry || cfg.pg_connection.trim().is_empty() {
        return Ok(Some(Job(None)));
    }
    ensure!(
        !matches!(source.account.trim(), "" | "None" | "0"),
        ArchiveError("missing_account")
    );
    ensure!(
        !source.message_id.trim().is_empty()
            && !source.platform.trim().is_empty()
            && !source.room_id.trim().is_empty(),
        ArchiveError("missing_source")
    );
    let mut progress = Progress::default();
    let request = model::request(cmd, input, rounds, cfg.use_tswn_compare);
    let invalid = request.is_err();
    let input = request.unwrap_or_else(|_| {
        progress.summary.errors.push(failure("invalid_input"));
        json!({
            "version": 1, "command": cmd, "groups": [],
            "settings": {"tswn_compare": cfg.use_tswn_compare}
        })
    });
    let live = pg::Live::claim(&cfg.pg_connection, &source, &input).await?;
    Ok(live.map(|live| {
        Job(Some(Arc::new(Session {
            live,
            input,
            invalid,
            progress: Mutex::new(progress),
        })))
    }))
}

// 同一 Future 即使跨运行时线程也保持归属；禁用时显式遮蔽外层作用域。
tokio::task_local! {static CURRENT: Option<Arc<Session>>;}

fn current() -> Option<Arc<Session>> {
    CURRENT.try_with(Clone::clone).ok().flatten()
}

pub fn active() -> bool {
    current().is_some()
}

pub fn error(code: &'static str) {
    if let Some(session) = current() {
        let mut progress = session.progress.lock().unwrap();
        let errors = &mut progress.summary.errors;
        if !errors.iter().any(|err| err["code"] == code) {
            errors.push(failure(code));
        }
    }
}

impl Job {
    pub fn invalid_input(&self) -> bool {
        self.0.as_ref().is_some_and(|s| s.invalid)
    }

    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        CURRENT.scope(self.0.clone(), future).await
    }

    pub async fn finish(&self, success: bool) -> Result<()> {
        let Some(session) = &self.0 else {
            return Ok(());
        };
        let summary = session.progress.lock().unwrap().take_summary()?;
        let (state, result) = summary.finish(&session.input, success);
        session.live.finish(state, &result).await
    }

    pub async fn delivery(&self, state: &str) -> Result<()> {
        let Some(session) = &self.0 else {
            return Ok(());
        };
        ensure!(
            matches!(
                state,
                "accepted" | "not_accepted" | "unknown" | "skipped_unloaded"
            ),
            ArchiveError("invalid_delivery")
        );
        let time = chrono::Utc::now().timestamp_micros() as f64 / 1_000_000.0;
        session
            .live
            .delivery(json!({"state":state,"time":time}))
            .await
    }
}

#[must_use = "引擎调用需以 success 或 fail 结束"]
pub struct Call(Option<(Arc<Session>, Entry, Instant)>);

pub async fn begin_call(
    engine: &str,
    operation: &str,
    indexes: Option<&[usize]>,
    metric: Option<&str>,
    mut payload: Value,
) -> Result<Call> {
    let Some(session) = current() else {
        return Ok(Call(None));
    };
    session.progress.lock().unwrap().pending += 1;
    if engine == "rust" {
        payload["request"] = session.input.clone();
    }
    payload["version"] = json!(1);
    payload["input_indexes"] = json!(indexes);
    payload["metric"] = json!(metric);
    let id = Uuid::new_v4();
    session
        .live
        .begin_call(id, engine, operation, &payload)
        .await?;
    let entry = Entry {
        id,
        engine: engine.to_owned(),
        operation: operation.to_owned(),
        indexes: indexes.map(<[usize]>::to_vec),
        metric: metric.map(str::to_owned),
        outcome: Err(Value::Null),
    };
    Ok(Call(Some((session, entry, Instant::now()))))
}

impl Call {
    pub async fn success(self, output: Value, exit_code: Option<i32>) -> Result<()> {
        self.end(Ok(output), exit_code).await
    }
    pub async fn fail(self, code: &str, exit_code: Option<i32>) -> Result<()> {
        self.end(Err(failure(code)), exit_code).await
    }

    async fn end(self, outcome: Result<Value, Value>, exit: Option<i32>) -> Result<()> {
        let Some((session, mut entry, started)) = self.0 else {
            return Ok(());
        };
        session
            .live
            .finish_call(
                entry.id,
                outcome.as_ref().ok(),
                outcome.as_ref().err(),
                exit,
                started.elapsed().as_secs_f64(),
            )
            .await?;
        entry.outcome = outcome;
        let mut progress = session.progress.lock().unwrap();
        progress.summary.calls.push(entry);
        progress.pending -= 1;
        Ok(())
    }
}
