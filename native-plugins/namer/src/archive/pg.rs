//! 仅写 live。旧历史工具持有的 history_key、writer_token 和重算结果均不可由这里改写。

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use tokio::{task::JoinHandle, time::timeout};
use tokio_postgres::{Client, Config, NoTls, types::ToSql};
use uuid::Uuid;

use super::{ArchiveError, Source};

const CREATE_V1: &str = "
CREATE SCHEMA IF NOT EXISTS namerena;
CREATE TABLE namerena.schema_version (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton), version integer NOT NULL);
INSERT INTO namerena.schema_version(version) VALUES (1);
CREATE TABLE namerena.jobs (
    id uuid PRIMARY KEY, platform text NOT NULL, account text NOT NULL,
    room_id text NOT NULL, source_message_id text NOT NULL, sender_id text NOT NULL,
    plugin_version text NOT NULL, input jsonb NOT NULL, result jsonb,
    provenance jsonb NOT NULL, deliveries jsonb NOT NULL DEFAULT '[]',
    state text NOT NULL CHECK (state IN ('started','succeeded','partial','failed')),
    started_at timestamptz NOT NULL DEFAULT now(), finished_at timestamptz,
    UNIQUE(platform, account, room_id, source_message_id));
CREATE TABLE namerena.calls (
    id uuid PRIMARY KEY, job_id uuid NOT NULL REFERENCES namerena.jobs(id),
    engine text NOT NULL, operation text NOT NULL, input jsonb NOT NULL, output jsonb,
    state text NOT NULL CHECK (state IN ('started','succeeded','failed')),
    error jsonb, exit_code integer, elapsed_seconds double precision,
    started_at timestamptz NOT NULL DEFAULT now(), finished_at timestamptz);
CREATE INDEX calls_by_job ON namerena.calls(job_id, started_at);";

const MIGRATE_V2: &str = "
ALTER TABLE namerena.jobs ALTER COLUMN account DROP NOT NULL;
ALTER TABLE namerena.jobs ADD COLUMN history_key text UNIQUE;
ALTER TABLE namerena.jobs ADD COLUMN requested_at timestamptz;
ALTER TABLE namerena.jobs ADD COLUMN writer_token uuid;
ALTER TABLE namerena.jobs ADD CONSTRAINT live_account_required CHECK(history_key IS NOT NULL OR account IS NOT NULL);
UPDATE namerena.schema_version SET version=2;";

const UNAVAILABLE: ArchiveError = ArchiveError("archive_unavailable");
const CONNECT_LIMIT: Duration = Duration::from_secs(5);
const INIT_LIMIT: Duration = Duration::from_secs(20);
const OP_LIMIT: Duration = Duration::from_secs(12);

// 驱动的错误链可能含连接信息，不能通过 anyhow 的 source 链传到日志或回复。
fn db_error(_: tokio_postgres::Error) -> ArchiveError {
    UNAVAILABLE
}

// 仅丢弃查询 future 不会关闭半开的 TCP 连接。驱动必须随请求取消、初始化失败或超时退出。
struct Driver {
    task: JoinHandle<()>,
    discarded: AtomicBool,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Driver {
    async fn run<T>(
        &self,
        limit: Duration,
        operation: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T> {
        ensure!(!self.discarded.load(Ordering::Acquire), UNAVAILABLE);
        match timeout(limit, operation).await {
            Ok(result) => Ok(result.map_err(db_error)?),
            Err(_) => {
                // 写入可能已提交；立即封禁此连接（包括后续回执），不重连、不重试。
                self.discarded.store(true, Ordering::Release);
                self.task.abort();
                Err(UNAVAILABLE.into())
            }
        }
    }
}

async fn connect(dsn: &str) -> Result<(Client, Driver)> {
    let mut config = dsn.parse::<Config>().map_err(db_error)?;
    config.connect_timeout(CONNECT_LIMIT);
    let (mut client, connection) = timeout(CONNECT_LIMIT, config.connect(NoTls))
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(db_error)?;
    let driver = Driver {
        task: tokio::spawn(async move {
            let _ = connection.await;
        }),
        discarded: AtomicBool::new(false),
    };
    driver
        .run(
            OP_LIMIT,
            client.batch_execute("SET statement_timeout=10000; SET lock_timeout=3000;"),
        )
        .await?;
    // 与旧版初始化程序共用同一事务锁；未知 schema 一律拒绝修改。
    let tx = driver.run(OP_LIMIT, client.transaction()).await?;
    driver
        .run(
            OP_LIMIT,
            tx.query_one(
                "SELECT pg_advisory_xact_lock(hashtext('ica:namerena'))",
                &[],
            ),
        )
        .await?;
    let rows = driver
        .run(
            OP_LIMIT,
            tx.query(
                "SELECT tablename::text FROM pg_catalog.pg_tables
                 WHERE schemaname='namerena' ORDER BY tablename",
                &[],
            ),
        )
        .await?;
    let tables = rows
        .iter()
        .map(|r| r.try_get::<_, &str>(0))
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error)?;
    if tables.is_empty() {
        driver.run(OP_LIMIT, tx.batch_execute(CREATE_V1)).await?;
    } else {
        ensure!(
            tables == ["calls", "jobs", "schema_version"],
            ArchiveError("unknown_schema")
        );
    }
    let version: i32 = driver
        .run(
            OP_LIMIT,
            tx.query_one("SELECT version FROM namerena.schema_version", &[]),
        )
        .await?
        .try_get(0)
        .map_err(db_error)?;
    match version {
        1 => driver.run(OP_LIMIT, tx.batch_execute(MIGRATE_V2)).await?,
        2 => {}
        _ => return Err(ArchiveError("unsupported_schema_version").into()),
    }
    driver.run(OP_LIMIT, tx.commit()).await?;
    Ok((client, driver))
}

pub(super) struct Live {
    client: Client,
    driver: Driver,
    id: Uuid,
}

impl Live {
    pub async fn claim(dsn: &str, source: &Source, input: &Value) -> Result<Option<Self>> {
        // 从连接握手到来源登记共享总预算，避免多条缓慢语句串联占用并发槽。
        timeout(INIT_LIMIT, Self::initialize(dsn, source, input))
            .await
            .map_err(|_| UNAVAILABLE)?
    }

    async fn initialize(dsn: &str, source: &Source, input: &Value) -> Result<Option<Self>> {
        let (client, driver) = connect(dsn).await?;
        let id = Uuid::new_v4();
        let provenance = json!({"origin":"live","parser_version":1,"reconstruction":false});
        let sql = "INSERT INTO namerena.jobs
            (id,platform,account,room_id,source_message_id,sender_id,plugin_version,input,provenance,state)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'started')
            ON CONFLICT(platform,account,room_id,source_message_id) DO NOTHING";
        let params: &[&(dyn ToSql + Sync)] = &[
            &id,
            &source.platform,
            &source.account,
            &source.room_id,
            &source.message_id,
            &source.sender_id,
            &crate::VERSION,
            input,
            &provenance,
        ];
        let inserted = driver.run(OP_LIMIT, client.execute(sql, params)).await?;
        Ok((inserted == 1).then_some(Self { client, driver, id }))
    }

    async fn write(&self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<()> {
        let changed = self
            .driver
            .run(OP_LIMIT, self.client.execute(sql, params))
            .await?;
        ensure!(changed == 1, UNAVAILABLE);
        Ok(())
    }

    pub async fn begin_call(
        &self,
        id: Uuid,
        engine: &str,
        operation: &str,
        input: &Value,
    ) -> Result<()> {
        self.write(
            "INSERT INTO namerena.calls(id,job_id,engine,operation,input,state)
            SELECT $1,id,$3,$4,$5,'started' FROM namerena.jobs
            WHERE id=$2 AND state='started' AND history_key IS NULL AND writer_token IS NULL
            FOR UPDATE",
            &[&id, &self.id, &engine, &operation, input],
        )
        .await
    }

    pub async fn finish_call(
        &self,
        id: Uuid,
        output: Option<&Value>,
        error: Option<&Value>,
        exit: Option<i32>,
        elapsed: f64,
    ) -> Result<()> {
        let state = if error.is_some() {
            "failed"
        } else {
            "succeeded"
        };
        self.write(
            "UPDATE namerena.calls AS c SET output=$3,error=$4,state=$5,exit_code=$6,
            elapsed_seconds=$7,finished_at=now() FROM namerena.jobs AS j
            WHERE c.id=$1 AND c.job_id=$2 AND c.state='started' AND c.job_id=j.id
              AND j.state='started' AND j.history_key IS NULL AND j.writer_token IS NULL",
            &[&id, &self.id, &output, &error, &state, &exit, &elapsed],
        )
        .await
    }

    pub async fn finish(&self, state: &str, result: &Value) -> Result<()> {
        self.write(
            "UPDATE namerena.jobs SET state=$2,result=$3,finished_at=now()
            WHERE id=$1 AND state='started' AND history_key IS NULL AND writer_token IS NULL",
            &[&self.id, &state, result],
        )
        .await
    }

    pub async fn delivery(&self, event: Value) -> Result<()> {
        self.write(
            "UPDATE namerena.jobs SET deliveries=deliveries || $2::jsonb
            WHERE id=$1 AND history_key IS NULL AND writer_token IS NULL",
            &[&self.id, &json!([event])],
        )
        .await
    }
}

#[tokio::test]
async fn stalled_write_stops_driver_and_rejects_further_work() {
    use std::future::pending;
    // 模拟永远等不到响应的写入。请求仍持有 Driver 时，连接任务就必须被回收。
    let mut driver = Driver {
        task: tokio::spawn(pending::<()>()),
        discarded: AtomicBool::new(false),
    };
    let err = driver
        .run::<()>(Duration::from_millis(5), pending())
        .await
        .unwrap_err();
    assert!(super::is_archive_error(&err));
    let later = driver
        .run::<()>(OP_LIMIT, async {
            panic!("超时后不能再次投递数据库操作");
        })
        .await;
    assert!(later.is_err());
    let stopped = timeout(Duration::from_secs(1), &mut driver.task)
        .await
        .expect("驱动任务未退出");
    assert!(stopped.unwrap_err().is_cancelled());
}
