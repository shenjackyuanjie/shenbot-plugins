//! 绘图 PostgreSQL 归档与确认闸门；从旧 codex schema 自动迁移。

use std::{fmt, io::Cursor, str::FromStr, sync::OnceLock, time::Duration};

use chrono::{DateTime, Utc};
use image::{ImageFormat, ImageReader};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio_postgres::{Client, NoTls, Row};
use uuid::Uuid;

pub const SCHEMA_VERSION: i32 = 6;
pub const MAX_REFERENCES: usize = 5;
pub const MAX_REPLY_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REFERENCE_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const SCHEMA_SQL: &str = include_str!("../schema.sql");
const SCHEMA_V6_SQL: &str = include_str!("../schema_v6.sql");

/// (bot_account, room_id, sender_id_or_none_for_admin_delegate)
pub type Scope = (i64, i64, Option<i64>);

pub(crate) struct DraftTarget {
    pub execution: Value,
    pub params: Value,
}

#[derive(Default)]
pub(crate) struct ReferenceImages<'a> {
    pub(crate) images: Vec<Vec<u8>>,
    sources: Vec<ReferenceSource<'a>>,
}

struct ReferenceSource<'a> {
    message_id: &'a str,
    offset: i32,
    count: i32,
}

impl<'a> ReferenceImages<'a> {
    pub(crate) fn extend(&mut self, message_id: &'a str, images: Vec<Vec<u8>>) {
        if !message_id.trim().is_empty() && !images.is_empty() {
            self.sources.push(ReferenceSource {
                message_id,
                offset: self.images.len() as i32,
                count: images.len() as i32,
            });
        }
        self.images.extend(images);
    }
}

#[derive(Debug, Error)]
#[error("{0}")]
pub struct ArchiveError(pub String);

impl ArchiveError {
    pub fn msg(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

#[derive(Debug, Clone)]
pub struct JobRow {
    pub id: Uuid,
    pub sender_id: i64,
    pub reviewed_prompt: Option<String>,
    pub original_prompt: String,
    pub approval_digest: Option<String>,
    pub image_params: Value,
    pub execution_config: Value,
    pub state: String,
    pub generation_attempt: i32,
    // 仅本次成功领取整组确认的内存快照可在等待前一路时跨过草稿到期时间。
    batch_confirmed: bool,
}

/// 排队前锁定具体任务或组，不能等到获得名额再重新解释无编号命令。
pub(crate) enum Generation {
    Single { job: Box<JobRow>, retry: bool },
    Group(Uuid),
}

impl Generation {
    pub(crate) fn single(job: JobRow, retry: bool) -> Self {
        Self::Single {
            job: Box::new(job),
            retry,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecentJobRow {
    pub short: String,
    pub state: String,
    pub created_at: DateTime<Utc>,
}

fn is_secret_key(name: &str) -> bool {
    let lowered = name.to_lowercase();
    if matches!(lowered.as_str(), "access" | "refresh" | "token") {
        return true;
    }
    if lowered.ends_with("_token") || lowered.ends_with("-token") {
        return true;
    }
    const MARKERS: &[&str] = &[
        "api_key",
        "api-key",
        "apikey",
        "secret",
        "password",
        "cookie",
        "authorization",
        "connection_string",
        "connectionstring",
        "pg_connection",
        "dsn",
    ];
    MARKERS.iter().any(|marker| lowered.contains(marker))
}

pub fn sanitized(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_secret_key(k) {
                    out.insert(k.clone(), Value::String("[已剔除]".into()));
                } else {
                    out.insert(k.clone(), sanitized(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitized).collect()),
        other => other.clone(),
    }
}

const EXECUTION_FIELDS: [&str; 7] = [
    "image_backend",
    "image_model",
    "image_base_url",
    "text_backend",
    "text_model",
    "text_base_url",
    "text_reasoning_effort",
];

fn validate_execution_snapshot(config: Option<&Value>) -> Result<Value, ArchiveError> {
    let Some(cfg) = config else {
        return Ok(json!({}));
    };
    let obj = cfg
        .as_object()
        .ok_or_else(|| ArchiveError::msg("执行配置必须是完整的非秘密配置对象。"))?;
    if obj.is_empty() {
        return Ok(json!({}));
    }
    let mut snapshot = Map::new();
    for key in EXECUTION_FIELDS {
        let Some(val) = obj.get(key).and_then(Value::as_str) else {
            return Err(ArchiveError::msg(
                "执行配置缺少有效的后端、模型、端点或推理强度。",
            ));
        };
        if val.is_empty() || val.chars().any(char::is_whitespace) {
            return Err(ArchiveError::msg(
                "执行配置缺少有效的后端、模型、端点或推理强度。",
            ));
        }
        snapshot.insert(key.into(), Value::String(val.to_owned()));
    }
    if !matches!(
        snapshot["image_backend"].as_str(),
        Some("openai" | "codex" | "gemini" | "moss")
    ) || !matches!(
        snapshot["text_backend"].as_str(),
        Some("openai" | "deepseek")
    ) {
        return Err(ArchiveError::msg("执行配置的模型后端不受支持。"));
    }
    for key in ["image_base_url", "text_base_url"] {
        let raw = snapshot[key].as_str().unwrap_or("");
        let parsed = url::Url::parse(raw)
            .map_err(|_| ArchiveError::msg("执行端点必须是无认证、查询参数和片段的 HTTP 地址。"))?;
        if !matches!(parsed.scheme(), "https" | "http")
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ArchiveError::msg(
                "执行端点必须是无认证、查询参数和片段的 HTTP 地址。",
            ));
        }
        let trimmed = raw.trim_end_matches('/');
        let normalized = if key == "text_base_url" && snapshot["text_backend"] == "deepseek" {
            trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_owned()
        } else {
            trimmed.to_owned()
        };
        snapshot.insert(key.into(), Value::String(normalized));
    }
    if snapshot["image_backend"] == "moss" && snapshot["image_base_url"] != crate::config::MOSS_ROOT
    {
        return Err(ArchiveError::msg("MOSS 仅允许官方生图端点。"));
    }
    Ok(Value::Object(snapshot))
}

fn validate_execution_request(
    config: &Value,
    provider: &str,
    stage: &str,
    model: &str,
    payload: &Value,
) -> Result<(), ArchiveError> {
    if provider == "moss"
        && (stage != "generate"
            || config["image_base_url"] != crate::config::MOSS_ROOT
            || payload["reference_sha256"] != json!([])
            || payload["body"]["prompt_enhance"] != false
            || payload["body"]["n"] != 1
            || payload["body"]["response_format"] != "url")
    {
        return Err(ArchiveError::msg("MOSS 请求端点或生成参数不受支持。"));
    }
    let Some(obj) = config.as_object() else {
        return Ok(());
    };
    if obj.is_empty() {
        return Ok(());
    }
    if obj.len() == 1 && obj.contains_key("image_model") {
        if stage == "generate"
            && (provider != "codex" || obj["image_model"].as_str() != Some(model))
        {
            return Err(ArchiveError::msg("模型请求与任务选择的图片模型不一致。"));
        }
        return Ok(());
    }
    let gemini_suffix;
    let (prefix, suffix) = if stage == "generate" && provider == "gemini" {
        let res = payload
            .pointer("/generationConfig/imageConfig/imageSize")
            .and_then(Value::as_str)
            .unwrap_or("auto");
        if config["image_base_url"] != crate::config::gemini_root(res)
            || !crate::config::GEMINI_MODELS.contains(&model)
        {
            return Err(ArchiveError::msg("Gemini 模型或端点不受支持。"));
        }
        gemini_suffix = format!("/models/{model}:generateContent");
        ("image", gemini_suffix.as_str())
    } else if stage == "generate" {
        let has_refs = payload
            .get("reference_sha256")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        (
            "image",
            if has_refs {
                "/images/edits"
            } else {
                "/images/generations"
            },
        )
    } else if matches!(stage, "pre_review" | "rewrite" | "post_review") {
        let is_openai = obj.get("text_backend").and_then(Value::as_str) == Some("openai");
        (
            "text",
            if is_openai {
                "/responses"
            } else {
                "/v1/chat/completions"
            },
        )
    } else {
        return Err(ArchiveError::msg("执行配置不允许此模型请求阶段。"));
    };

    let backend_key = format!("{prefix}_backend");
    let model_key = format!("{prefix}_model");
    let base_key = format!("{prefix}_base_url");
    if obj.get(&backend_key).and_then(Value::as_str) != Some(provider)
        || obj.get(&model_key).and_then(Value::as_str) != Some(model)
    {
        return Err(ArchiveError::msg("模型请求与任务冻结的后端或模型不一致。"));
    }
    let expected_endpoint = format!(
        "{}{suffix}",
        obj.get(&base_key).and_then(Value::as_str).unwrap_or("")
    );
    if payload.get("api_endpoint").and_then(Value::as_str) != Some(expected_endpoint.as_str()) {
        return Err(ArchiveError::msg(
            "模型请求端点与任务冻结的执行端点不一致。",
        ));
    }
    Ok(())
}

type ImageMeta = (String, &'static str, i32, i32);

fn image_meta(data: &[u8], original: bool) -> Result<ImageMeta, ArchiveError> {
    if data.is_empty() || data.len() > 50 * 1024 * 1024 {
        return Err(ArchiveError::msg("图片超过存档大小限制。"));
    }
    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| ArchiveError::msg("无法解码待存档图片。"))?;
    let media_type = match reader.format() {
        Some(ImageFormat::Png) => "image/png",
        Some(ImageFormat::Jpeg) => "image/jpeg",
        Some(ImageFormat::WebP) => "image/webp",
        _ => return Err(ArchiveError::msg("图片格式或像素量超出支持范围。")),
    };
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| ArchiveError::msg("无法解码待存档图片。"))?;
    // Nano Banana 3 的方形 8K 原图为 67,108,864 像素，参考图仍沿用原限制。
    let max_pixels = if original { 8192 * 8192 } else { 64_000_000 };
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > max_pixels {
        return Err(ArchiveError::msg("图片格式或像素量超出支持范围。"));
    }
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map(|r| r.decode())
        .map_err(|_| ArchiveError::msg("无法解码待存档图片。"))?
        .map_err(|_| ArchiveError::msg("无法解码待存档图片。"))?;

    let digest = hex::encode(Sha256::digest(data));
    Ok((digest, media_type, width as i32, height as i32))
}

#[derive(Clone)]
pub struct Archive {
    connection: String,
    schema: String,
    quoted_schema: String,
}

impl fmt::Debug for Archive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Archive")
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

// 客户端与驱动同寿命；被取消的数据库操作也不能留下独立等待网络的连接任务。
struct DbConnection {
    client: Client,
    driver: tokio::task::JoinHandle<()>,
}

impl std::ops::Deref for DbConnection {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}

impl std::ops::DerefMut for DbConnection {
    fn deref_mut(&mut self) -> &mut Client {
        &mut self.client
    }
}

impl Drop for DbConnection {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

impl Archive {
    pub fn new(
        connection: impl Into<String>,
        schema: impl Into<String>,
    ) -> Result<Self, ArchiveError> {
        let schema = schema.into();
        static SCHEMA_RE: OnceLock<Regex> = OnceLock::new();
        let re =
            SCHEMA_RE.get_or_init(|| Regex::new(r"^(codex|codex_test_[0-9a-f]{16})$").unwrap());
        if !re.is_match(&schema) {
            return Err(ArchiveError::msg("归档 schema 不在允许范围内。"));
        }
        let quoted_schema = format!("\"{}\"", schema.replace('"', "\"\""));
        Ok(Self {
            connection: connection.into(),
            schema,
            quoted_schema,
        })
    }

    fn sql(&self, template: &str) -> String {
        template.replace("{schema}", &self.quoted_schema)
    }

    async fn connect(&self) -> Result<DbConnection, ArchiveError> {
        let mut cfg = tokio_postgres::Config::from_str(&self.connection)
            .map_err(|_| ArchiveError::msg("存档数据库操作失败，请稍后重试。"))?;
        cfg.connect_timeout(Duration::from_secs(5));
        let (client, connection) = cfg
            .connect(NoTls)
            .await
            .map_err(|_| ArchiveError::msg("存档数据库操作失败，请稍后重试。"))?;
        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });
        let client = DbConnection { client, driver };
        client
            .batch_execute("SET statement_timeout = 10000; SET lock_timeout = 3000;")
            .await
            .map_err(|_| ArchiveError::msg("存档数据库操作失败，请稍后重试。"))?;
        Ok(client)
    }

    fn db_err(_err: tokio_postgres::Error) -> ArchiveError {
        ArchiveError::msg("存档数据库操作失败，请稍后重试。")
    }

    pub async fn initialize(&self) -> Result<(), ArchiveError> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let lock_key = format!("ica:{}", self.schema);
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&lock_key],
        )
        .await
        .map_err(Self::db_err)?;

        let rows = tx
            .query(
                "SELECT tablename FROM pg_tables WHERE schemaname=$1",
                &[&self.schema],
            )
            .await
            .map_err(Self::db_err)?;
        if !rows.is_empty() {
            let has_ver = rows
                .iter()
                .any(|r| r.get::<_, String>("tablename") == "schema_version");
            if !has_ver {
                return Err(ArchiveError::msg(
                    "codex schema 已有未知数据，不自动覆盖或迁移。",
                ));
            }
            let ver_rows = tx
                .query(
                    &self.sql("SELECT version FROM {schema}.schema_version"),
                    &[],
                )
                .await
                .map_err(Self::db_err)?;
            if ver_rows.len() != 1 {
                return Err(ArchiveError::msg("codex 存档版本不兼容，停止初始化。"));
            }
            let mut version: i32 = ver_rows[0].get("version");
            if version == 1 {
                tx.batch_execute(&self.sql(
                    "ALTER TABLE {schema}.jobs ADD COLUMN IF NOT EXISTS image_params jsonb NOT NULL DEFAULT '{}'::jsonb;
                     UPDATE {schema}.schema_version SET version=2;"
                ))
                .await
                .map_err(Self::db_err)?;
                version = 2;
            }
            if version == 2 {
                tx.batch_execute(&self.sql(
                    "ALTER TABLE {schema}.job_assets ADD COLUMN IF NOT EXISTS position integer NOT NULL DEFAULT 0;
                     ALTER TABLE {schema}.job_assets DROP CONSTRAINT IF EXISTS job_assets_pkey;
                     ALTER TABLE {schema}.job_assets ADD PRIMARY KEY (job_id, role, position);
                     UPDATE {schema}.schema_version SET version=3;"
                ))
                .await
                .map_err(Self::db_err)?;
                version = 3;
            }
            if version == 3 {
                tx.batch_execute(&self.sql(
                    "ALTER TABLE {schema}.jobs ADD COLUMN generation_attempt integer NOT NULL DEFAULT 0;
                     ALTER TABLE {schema}.requests ADD COLUMN generation_attempt integer NOT NULL DEFAULT 0;
                     DROP INDEX {schema}.one_generation_per_job;
                     CREATE UNIQUE INDEX one_generation_per_attempt ON {schema}.requests(job_id,generation_attempt) WHERE stage='generate';
                     UPDATE {schema}.schema_version SET version=4;"
                ))
                .await
                .map_err(Self::db_err)?;
                version = 4;
            }
            if version == 4 {
                tx.batch_execute(&self.sql(
                    "ALTER TABLE {schema}.jobs ADD COLUMN execution_config jsonb NOT NULL DEFAULT '{}'::jsonb;
                     UPDATE {schema}.schema_version SET version=5;"
                ))
                .await
                .map_err(Self::db_err)?;
                version = 5;
            }
            if version == 5 {
                tx.batch_execute(&self.sql(SCHEMA_V6_SQL))
                    .await
                    .map_err(Self::db_err)?;
                version = 6;
            }
            if version != SCHEMA_VERSION {
                return Err(ArchiveError::msg("codex 存档版本不兼容，停止初始化。"));
            }
            tx.commit().await.map_err(Self::db_err)?;
            return Ok(());
        }

        tx.batch_execute(&self.sql(SCHEMA_SQL))
            .await
            .map_err(Self::db_err)?;
        tx.batch_execute(&self.sql(SCHEMA_V6_SQL))
            .await
            .map_err(Self::db_err)?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok(())
    }

    pub async fn create_job(
        &self,
        owner: (i64, i64, i64),
        source_id: &str,
        prompt: &str,
        params: &Value,
        execution_config: Option<&Value>,
    ) -> Result<Uuid, ArchiveError> {
        if source_id.is_empty() || prompt.trim().is_empty() {
            return Err(ArchiveError::msg("任务缺少可靠来源或图片描述。"));
        }
        let snapshot = validate_execution_snapshot(execution_config)?;
        let clean_params = sanitized(params);
        let client = self.connect().await?;
        let new_id = Uuid::new_v4();
        let row = client
            .query_opt(
                &self.sql(
                    "INSERT INTO {schema}.jobs(id,account,room_id,sender_id,source_message_id,original_prompt,image_params,execution_config) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(account,room_id,source_message_id) \
                     DO NOTHING RETURNING id",
                ),
                &[
                    &new_id,
                    &owner.0,
                    &owner.1,
                    &owner.2,
                    &source_id,
                    &prompt,
                    &clean_params,
                    &snapshot,
                ],
            )
            .await
            .map_err(Self::db_err)?;
        if let Some(row) = row {
            return Ok(row.get("id"));
        }
        Err(ArchiveError::msg(
            "这条生图命令已经处理过了，请用 /image status 查看任务。",
        ))
    }

    pub async fn owned_job_by_prefix(
        &self,
        prefix: &str,
        owner: Scope,
    ) -> Result<JobRow, ArchiveError> {
        if !crate::commands::valid_prefix(prefix) {
            return Err(ArchiveError::msg("任务编号应为 4 位或 8 位十六进制字符。"));
        }
        let pattern = format!("{}%", prefix.to_ascii_lowercase());
        let client = self.connect().await?;
        let rows = client
            .query(
                &self.sql(
                    "SELECT id,sender_id,reviewed_prompt,original_prompt,approval_digest,image_params,execution_config,state,generation_attempt \
                     FROM {schema}.jobs WHERE id::text LIKE $1 AND account=$2 AND room_id=$3 \
                     AND ($4::bigint IS NULL OR sender_id=$4)",
                ),
                &[&pattern, &owner.0, &owner.1, &owner.2],
            )
            .await
            .map_err(Self::db_err)?;
        if rows.len() > 1 {
            let candidates = rows
                .iter()
                .map(|row| {
                    let id: Uuid = row.get("id");
                    let cfg: Value = row.get("execution_config");
                    format!(
                        "{} ({})",
                        &id.to_string()[..8],
                        cfg["image_backend"].as_str().unwrap_or("codex")
                    )
                })
                .collect::<Vec<_>>()
                .join("、");
            return Err(ArchiveError::msg(format!(
                "编号重号，未执行。请核对并使用 8 位编号：{candidates}"
            )));
        }
        if rows.is_empty() {
            return Err(ArchiveError::msg("没有找到对应的任务，请检查任务编号。"));
        }
        Ok(job_from_row(&rows[0]))
    }

    async fn pending_jobs(&self, owner: Scope) -> Result<Vec<JobRow>, ArchiveError> {
        let client = self.connect().await?;
        let rows = client
            .query(
                &self.sql(
                    "SELECT id,sender_id,reviewed_prompt,original_prompt,approval_digest,image_params,execution_config,state,generation_attempt \
                     FROM {schema}.jobs WHERE account=$1 AND room_id=$2 \
                     AND ($3::bigint IS NULL OR sender_id=$3) \
                     AND state='awaiting_confirmation' AND expires_at>now() ORDER BY created_at",
                ),
                &[&owner.0, &owner.1, &owner.2],
            )
            .await
            .map_err(Self::db_err)?;
        if rows.is_empty() {
            return Err(ArchiveError::msg("当前没有待确认的任务。"));
        }
        Ok(rows.iter().map(job_from_row).collect())
    }

    pub async fn pending_job(&self, owner: Scope) -> Result<JobRow, ArchiveError> {
        let mut jobs = self.pending_jobs(owner).await?;
        if jobs.len() > 1 {
            return Err(multiple_pending(&jobs));
        }
        Ok(jobs.remove(0))
    }

    /// 无编号确认只能选中本人本群的一项普通任务或一个对比组，管理员也不例外。
    pub(crate) async fn implicit_confirmation(
        &self,
        account: i64,
        room: i64,
        sender: i64,
    ) -> Result<Generation, ArchiveError> {
        let mut jobs = self.pending_jobs((account, room, Some(sender))).await?;
        let group = jobs[0].image_params["diff_id"].as_str();
        if let Some(id) = group
            && jobs.iter().all(|job| job.image_params["diff_id"] == id)
        {
            let root = Uuid::parse_str(id).map_err(|_| ArchiveError::msg("对比组编号无效。"))?;
            return Ok(Generation::Group(root));
        }
        if jobs.len() != 1 {
            return Err(multiple_pending(&jobs));
        }
        Ok(Generation::single(jobs.remove(0), false))
    }

    pub async fn recent_jobs(
        &self,
        owner: Scope,
        limit: i64,
    ) -> Result<Vec<RecentJobRow>, ArchiveError> {
        let client = self.connect().await?;
        let rows = client
            .query(
                &self.sql(
                    "SELECT left(id::text,4) AS short, state, created_at FROM {schema}.jobs \
                     WHERE account=$1 AND room_id=$2 AND ($3::bigint IS NULL OR sender_id=$3) \
                     ORDER BY created_at DESC LIMIT $4",
                ),
                &[&owner.0, &owner.1, &owner.2, &limit],
            )
            .await
            .map_err(Self::db_err)?;
        Ok(rows
            .into_iter()
            .map(|r| RecentJobRow {
                short: r.get("short"),
                state: r.get("state"),
                created_at: r.get("created_at"),
            })
            .collect())
    }

    pub async fn resolve_job(
        &self,
        prefix: Option<&str>,
        owner: Scope,
    ) -> Result<JobRow, ArchiveError> {
        match prefix {
            Some(p) => self.owned_job_by_prefix(p, owner).await,
            None => self.pending_job(owner).await,
        }
    }

    pub async fn begin_request(
        &self,
        job_id: Option<Uuid>,
        provider: &str,
        stage: &str,
        model: &str,
        payload: &Value,
    ) -> Result<Uuid, ArchiveError> {
        let request_id = Uuid::new_v4();
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let mut attempt: i32 = 0;

        if let Some(jid) = job_id {
            let job = tx
                .query_opt(
                    &self.sql("SELECT state,execution_config,image_params,reviewed_prompt,generation_attempt FROM {schema}.jobs WHERE id=$1 FOR UPDATE"),
                    &[&jid],
                )
                .await
                .map_err(Self::db_err)?;
            let expected = if stage == "generate" {
                "generating"
            } else {
                "reviewing"
            };
            let Some(job) = job else {
                return Err(ArchiveError::msg("任务状态不允许发起本次模型请求。"));
            };
            if job.get::<_, String>("state") != expected {
                return Err(ArchiveError::msg("任务状态不允许发起本次模型请求。"));
            }
            let exec_cfg: Value = job.get("execution_config");
            validate_execution_request(&exec_cfg, provider, stage, model, payload)?;
            if stage == "generate" && provider == "gemini" {
                // 防止确认后重建请求时意外把普通任务升级至高价档位。
                let params = serde_json::from_value(job.get::<_, Value>("image_params"))
                    .map_err(|_| ArchiveError::msg("Gemini 存档参数无效。"))?;
                let expected = crate::providers::gemini::generation_config(model, &params)
                    .map_err(ArchiveError::msg)?;
                if payload["generationConfig"] != expected {
                    return Err(ArchiveError::msg("Gemini 生成参数与确认内容不一致。"));
                }
            }
            if stage == "generate" {
                let reviewed: Option<String> = job.get("reviewed_prompt");
                if payload.get("prompt").and_then(Value::as_str) != reviewed.as_deref() {
                    return Err(ArchiveError::msg("生成提示词与已审核的草稿不一致。"));
                }
                if provider == "moss" {
                    let mut params: Value = job.get("image_params");
                    if let Some(obj) = params.as_object_mut() {
                        obj.remove("diff_id");
                    }
                    let params = serde_json::from_value(params)
                        .map_err(|_| ArchiveError::msg("MOSS 存档参数无效。"))?;
                    let expected = crate::providers::moss::payload(
                        reviewed.as_deref().unwrap_or(""),
                        model,
                        &params,
                    )
                    .map_err(ArchiveError::msg)?;
                    if payload["body"] != expected {
                        return Err(ArchiveError::msg("MOSS 生成参数与确认内容不一致。"));
                    }
                }
                attempt = job.get("generation_attempt");
                let refs = self.reference_hashes(&tx, jid).await?;
                let payload_refs: Vec<&str> = payload
                    .get("reference_sha256")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let expected_refs: Vec<&str> = refs.iter().map(String::as_str).collect();
                if payload_refs != expected_refs {
                    return Err(ArchiveError::msg("生成参考图与已审核的草稿不一致。"));
                }
            }
        } else if !matches!(stage, "quota_check" | "quota_poll") {
            return Err(ArchiveError::msg("图片与审核请求必须属于一个持久任务。"));
        }

        let clean_payload = sanitized(payload);
        tx.execute(
            &self.sql(
                "INSERT INTO {schema}.requests(id,job_id,provider,stage,model,request_payload,generation_attempt) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7)",
            ),
            &[
                &request_id,
                &job_id,
                &provider,
                &stage,
                &model,
                &clean_payload,
                &attempt,
            ],
        )
        .await
        .map_err(Self::db_err)?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok(request_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finish_request(
        &self,
        request_id: Uuid,
        state: &str,
        response: Option<&Value>,
        http_status: Option<u16>,
        upstream_id: Option<&str>,
        error_code: Option<&str>,
        usage: Option<&Value>,
    ) -> Result<(), ArchiveError> {
        if !matches!(state, "succeeded" | "failed" | "unknown") {
            return Err(ArchiveError::msg("无效的请求终态。"));
        }
        let client = self.connect().await?;
        let clean_resp = response.map(sanitized);
        let clean_usage = usage.map(sanitized);
        let status_i32 = http_status.map(i32::from);
        let row = client
            .query_opt(
                &self.sql(
                    "UPDATE {schema}.requests SET state=$1,response_payload=$2,http_status=$3,upstream_request_id=$4,\
                     error_code=$5,usage=$6,finished_at=now() WHERE id=$7 AND state='started' RETURNING id",
                ),
                &[
                    &state,
                    &clean_resp,
                    &status_i32,
                    &upstream_id,
                    &error_code,
                    &clean_usage,
                    &request_id,
                ],
            )
            .await
            .map_err(Self::db_err)?;
        if row.is_none() {
            return Err(ArchiveError::msg("请求已归档或不存在，不覆盖既有结果。"));
        }
        Ok(())
    }

    pub(crate) async fn prepare_draft(
        &self,
        job_id: Uuid,
        prompt: &str,
        pre_request: Uuid,
        post_request: Option<Uuid>,
        siblings: &[DraftTarget],
    ) -> Result<Vec<Uuid>, ArchiveError> {
        if prompt.trim().is_empty() || post_request == Some(pre_request) {
            return Err(ArchiveError::msg("草稿或独立审核记录无效。"));
        }
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let job = tx
            .query_opt(
                &self.sql("SELECT state,original_prompt FROM {schema}.jobs WHERE id=$1 FOR UPDATE"),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;
        let Some(job) = job else {
            return Err(ArchiveError::msg("任务不在审核阶段，不能替换已冻结草稿。"));
        };
        if job.get::<_, String>("state") != "reviewing" {
            return Err(ArchiveError::msg("任务不在审核阶段，不能替换已冻结草稿。"));
        }
        let original_prompt: String = job.get("original_prompt");
        let mut reviews: Vec<(Uuid, &str, &str)> =
            vec![(pre_request, "pre_review", &original_prompt)];

        if let Some(post) = post_request {
            reviews.push((post, "post_review", prompt));
        } else {
            let rewritten = tx
                .query_opt(
                    &self.sql("SELECT 1 FROM {schema}.requests WHERE job_id=$1 AND stage='rewrite' LIMIT 1"),
                    &[&job_id],
                )
                .await
                .map_err(Self::db_err)?;
            if prompt != original_prompt || rewritten.is_some() {
                return Err(ArchiveError::msg(
                    "只有未润色且保持原描述的直出任务可以省略后审。",
                ));
            }
        }

        let references = self.reference_hashes(&tx, job_id).await?;
        let expected_refs: Vec<&str> = references.iter().map(String::as_str).collect();
        for (req_id, stage, reviewed) in reviews {
            let verdict = tx
                .query_opt(
                    &self.sql(
                        "SELECT request_payload FROM {schema}.requests WHERE id=$1 AND job_id=$2 AND stage=$3 \
                         AND state='succeeded' AND response_payload->>'decision'='pass'",
                    ),
                    &[&req_id, &job_id, &stage],
                )
                .await
                .map_err(Self::db_err)?;
            let Some(verdict) = verdict else {
                return Err(ArchiveError::msg("缺少独立且通过的前置或后置审核。"));
            };
            let reviewed_input: Value = verdict.get("request_payload");
            let input_refs: Vec<&str> = reviewed_input
                .get("reference_sha256")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if reviewed_input.get("prompt").and_then(Value::as_str) != Some(reviewed)
                || input_refs != expected_refs
            {
                return Err(ArchiveError::msg("审核输入与待确认的提示词或图片不一致。"));
            }
        }

        let frozen = json!([original_prompt, prompt, references]).to_string();
        let digest = hex::encode(Sha256::digest(frozen.as_bytes()));
        tx.execute(
            &self.sql(
                "UPDATE {schema}.jobs SET reviewed_prompt=$1,approval_digest=$2,state='awaiting_confirmation',\
                 updated_at=now(),expires_at=now()+interval '10 minutes' WHERE id=$3",
            ),
            &[&prompt, &digest, &job_id],
        )
        .await
        .map_err(Self::db_err)?;
        self.insert_event(
            &tx,
            job_id,
            "draft_ready",
            &json!({
                "pre_request": pre_request.to_string(),
                "post_request": post_request.map(|u| u.to_string()),
                "digest": digest,
            }),
        )
        .await?;
        let mut ids = vec![job_id];
        if !siblings.is_empty() {
            // 同一事务复制已通过审核的快照和参考图关联；仅主任务拥有真实审核请求。
            let group = json!({"diff_id": job_id});
            tx.execute(
                &self.sql("UPDATE {schema}.jobs SET image_params=image_params || $1 WHERE id=$2"),
                &[&group, &job_id],
            )
            .await
            .map_err(Self::db_err)?;
            for target in siblings {
                let cfg = validate_execution_snapshot(Some(&target.execution))?;
                let id = Uuid::new_v4();
                let source = format!(
                    "diff:{job_id}:{}",
                    cfg["image_backend"].as_str().unwrap_or_default()
                );
                let mut params = sanitized(&target.params);
                params["diff_id"] = json!(job_id);
                tx.execute(&self.sql(
                    "INSERT INTO {schema}.jobs(id,account,room_id,sender_id,source_message_id,original_prompt,reviewed_prompt,approval_digest,image_params,execution_config,state,expires_at) \
                     SELECT $1,account,room_id,sender_id,$2,original_prompt,reviewed_prompt,approval_digest,$3,$4,state,expires_at FROM {schema}.jobs WHERE id=$5"
                ), &[&id, &source, &params, &cfg, &job_id]).await.map_err(Self::db_err)?;
                tx.execute(&self.sql(
                    "INSERT INTO {schema}.job_assets(job_id,sha256,role,position) \
                     SELECT $1,sha256,role,position FROM {schema}.job_assets WHERE job_id=$2 AND role='reference'"
                ), &[&id, &job_id]).await.map_err(Self::db_err)?;
                self.insert_event(
                    &tx,
                    id,
                    "draft_ready",
                    &json!({"diff_id": job_id, "digest": digest}),
                )
                .await?;
                ids.push(id);
            }
        }
        tx.commit().await.map_err(Self::db_err)?;
        Ok(ids)
    }

    pub async fn update_image_params(
        &self,
        job_id: Uuid,
        owner: Scope,
        params: &Value,
        image_model: Option<&str>,
    ) -> Result<(Value, Value), ArchiveError> {
        let params_empty = params.as_object().is_none_or(Map::is_empty);
        if params_empty && image_model.is_none() {
            return Err(ArchiveError::msg("没有需要更新的生成参数。"));
        }
        if let Some(model) = image_model
            && !matches!(
                model,
                "gpt-image-2.6-flare"
                    | "gpt-image-2.6-sunburst"
                    | "gpt-image-2.5-flare"
                    | "gpt-image-2.5-sunburst"
            )
        {
            return Err(ArchiveError::msg("图片模型只允许 flare/sunburst。"));
        }
        let clean_params = sanitized(params);
        let mut execution_patch = match image_model {
            Some(m) => json!({"image_model": m}),
            None => json!({}),
        };
        // 只在显式调整分辨率时同步切换 API 版本，与参数在同一条 UPDATE 内生效。
        if let Some(res) = params.get("resolution").and_then(Value::as_str) {
            execution_patch["image_base_url"] = json!(crate::config::gemini_root(res));
        }

        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let row = tx
            .query_opt(
                &self.sql(
                    "UPDATE {schema}.jobs SET image_params=image_params||$1, \
                     execution_config=execution_config||$2,updated_at=now() \
                     WHERE id=$3 AND account=$4 AND room_id=$5 AND ($6::bigint IS NULL OR sender_id=$6) \
                     AND state='awaiting_confirmation' AND expires_at>now() AND NOT (image_params ? 'diff_id') \
                     RETURNING image_params,execution_config",
                ),
                &[
                    &clean_params,
                    &execution_patch,
                    &job_id,
                    &owner.0,
                    &owner.1,
                    &owner.2,
                ],
            )
            .await
            .map_err(Self::db_err)?;
        let Some(row) = row else {
            return Err(ArchiveError::msg(
                "任务当前无法调整参数，可能已过期、已确认或不属于你。",
            ));
        };
        let mut details = Map::new();
        details.insert("image_params".into(), clean_params);
        if let Some(m) = image_model {
            details.insert("image_model".into(), Value::String(m.to_owned()));
        }
        self.insert_event(&tx, job_id, "params_updated", &Value::Object(details))
            .await?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok((row.get("image_params"), row.get("execution_config")))
    }

    /// 在草稿有效期内一次领取整组。每路真正派发前独立检查取消、权限和开关。
    pub(crate) async fn confirm_diff(
        &self,
        root: Uuid,
        owner: Scope,
    ) -> Result<Vec<JobRow>, ArchiveError> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let main = tx.query_opt(&self.sql(
            "SELECT sender_id,approval_digest FROM {schema}.jobs WHERE id=$1 AND account=$2 AND room_id=$3 \
             AND ($4::bigint IS NULL OR sender_id=$4) AND image_params->>'diff_id'=id::text \
             AND approval_digest IS NOT NULL AND expires_at>now() FOR UPDATE"
        ), &[&root, &owner.0, &owner.1, &owner.2]).await.map_err(Self::db_err)?
            .ok_or_else(|| ArchiveError::msg("请使用有效的对比主编号确认整组。"))?;
        let previous = tx.query_opt(&self.sql(
            "SELECT 1 FROM {schema}.events WHERE job_id=$1 AND kind='diff_confirmed' LIMIT 1"
        ), &[&root]).await.map_err(Self::db_err)?;
        if previous.is_some() {
            return Err(ArchiveError::msg(
                "整组已经确认过，未开始的通道请按各自编号单独确认。",
            ));
        }
        let sender: i64 = main.get("sender_id");
        let digest: String = main.get("approval_digest");
        let rows = tx.query(&self.sql(
            "SELECT id,sender_id,reviewed_prompt,original_prompt,approval_digest,image_params,execution_config,state,generation_attempt \
             FROM {schema}.jobs WHERE account=$1 AND room_id=$2 AND sender_id=$3 AND approval_digest=$4 \
             AND image_params->>'diff_id'=$5 AND expires_at>now() \
             ORDER BY CASE WHEN id=$6 THEN 0 WHEN execution_config->>'image_backend'='gemini' THEN 1 ELSE 2 END"
        ), &[&owner.0, &owner.1, &sender, &digest, &root.to_string(), &root]).await.map_err(Self::db_err)?;
        let jobs: Vec<_> = rows.iter().map(job_from_row).collect();
        if !(2..=3).contains(&jobs.len())
            || jobs[0].id != root
            || !matches!(
                jobs[0].execution_config["image_backend"].as_str(),
                Some("openai" | "codex")
            )
            || jobs[1].execution_config["image_backend"] != "gemini"
            || jobs
                .get(2)
                .is_some_and(|j| j.execution_config["image_backend"] != "moss")
            || jobs.iter().any(|j| {
                j.reviewed_prompt != jobs[0].reviewed_prompt
                    || j.original_prompt != jobs[0].original_prompt
            })
        {
            return Err(ArchiveError::msg(
                "对比组不完整或草稿不一致，已停止整组确认。",
            ));
        }
        let mut pending: Vec<_> = jobs
            .into_iter()
            .filter(|j| j.state == "awaiting_confirmation")
            .collect();
        if pending.is_empty() {
            return Err(ArchiveError::msg("对比组已无待确认任务。"));
        }
        self.insert_event(
            &tx,
            root,
            "diff_confirmed",
            &json!({"jobs": pending.iter().map(|j| j.id).collect::<Vec<_>>()}),
        )
        .await?;
        tx.commit().await.map_err(Self::db_err)?;
        for job in &mut pending {
            job.batch_confirmed = true;
        }
        Ok(pending)
    }

    pub(crate) async fn claim_confirmation(
        &self,
        selected: &JobRow,
        owner: Scope,
    ) -> Result<JobRow, ArchiveError> {
        let job_id = selected.id;
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let row = tx
            .query_opt(
                &self.sql(
                    "UPDATE {schema}.jobs SET state='generating',updated_at=now() WHERE id=$1 AND account=$2 \
                     AND room_id=$3 AND ($4::bigint IS NULL OR sender_id=$4) \
                     AND state='awaiting_confirmation' AND (expires_at>now() OR $5) \
                     RETURNING id,sender_id,reviewed_prompt,original_prompt,approval_digest,image_params,execution_config,state,generation_attempt",
                ),
                &[&job_id, &owner.0, &owner.1, &owner.2,&selected.batch_confirmed],
            )
            .await
            .map_err(Self::db_err)?;
        let Some(row) = row else {
            return Err(ArchiveError::msg(
                "任务当前无法确认，可能已过期、已确认或不属于你。",
            ));
        };
        let job = job_from_row(&row);
        self.insert_event(
            &tx,
            job_id,
            "confirmed",
            &json!({"digest": job.approval_digest}),
        )
        .await?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok(job)
    }

    pub async fn claim_retry(
        &self,
        job_id: Uuid,
        owner: Scope,
        source_id: &str,
        operator_id: Option<i64>,
        expected_attempt: i32,
    ) -> Result<JobRow, ArchiveError> {
        if source_id.is_empty() {
            return Err(ArchiveError::msg("重试命令缺少可靠消息来源。"));
        }
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;

        let job = tx
            .query_opt(
                &self.sql(
                    "SELECT state,approval_digest,generation_attempt FROM {schema}.jobs \
                     WHERE id=$1 AND account=$2 AND room_id=$3 AND ($4::bigint IS NULL OR sender_id=$4) FOR UPDATE",
                ),
                &[&job_id, &owner.0, &owner.1, &owner.2],
            )
            .await
            .map_err(Self::db_err)?;
        let Some(job) = job else {
            return Err(ArchiveError::msg("当前群里没有找到你的任务。"));
        };
        let state: String = job.get("state");
        let digest: Option<String> = job.get("approval_digest");
        let attempt: i32 = job.get("generation_attempt");
        if attempt != expected_attempt {
            return Err(ArchiveError::msg(
                "排队期间该任务已被重试，请查看最新状态。",
            ));
        }
        if state == "blocked" {
            return Err(ArchiveError::msg(
                "审核未通过，请修改描述或参考图后重新发起。",
            ));
        }
        if !matches!(state.as_str(), "failed" | "unknown") || digest.is_none() {
            return Err(ArchiveError::msg(
                "只能重试已确认且生成失败或结果未知的任务。",
            ));
        }

        let previous = tx
            .query_opt(
                &self.sql(
                    "SELECT id,state,error_code,response_payload->'error'->>'code' AS upstream_error_code \
                     FROM {schema}.requests WHERE job_id=$1 AND stage='generate' AND generation_attempt=$2",
                ),
                &[&job_id, &attempt],
            )
            .await
            .map_err(Self::db_err)?;

        let Some(prev) = previous else {
            return Err(ArchiveError::msg("没有已确认的生成请求，请重新发起。"));
        };
        let code: Option<String> = prev.get("error_code");
        let upstream: Option<String> = prev.get("upstream_error_code");
        if [code.as_deref(), upstream.as_deref()]
            .into_iter()
            .flatten()
            .any(crate::providers::is_content_rejection)
        {
            return Err(ArchiveError::msg(
                "上游内容审核未通过，请修改描述或参考图后重新发起。",
            ));
        }
        let prev_state: &str = prev.get("state");
        if !matches!(prev_state, "failed" | "unknown") {
            return Err(ArchiveError::msg("上次生成尚未结束或已成功，不能重试。"));
        }

        let replay = tx
            .query_opt(
                &self.sql(
                    "SELECT 1 FROM {schema}.events WHERE job_id=$1 AND kind='generation_retry' \
                     AND details->>'source_message_id'=$2 LIMIT 1",
                ),
                &[&job_id, &source_id],
            )
            .await
            .map_err(Self::db_err)?;
        if replay.is_some() {
            return Err(ArchiveError::msg(
                "这条重试命令已经处理过了，如需再试请重新发一条。",
            ));
        }

        let updated = tx
            .query_one(
                &self.sql(
                    "UPDATE {schema}.jobs SET state='generating',generation_attempt=generation_attempt+1,\
                     updated_at=now() WHERE id=$1 \
                     RETURNING id,sender_id,reviewed_prompt,original_prompt,approval_digest,image_params,execution_config,state,generation_attempt",
                ),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;

        let prev_id: Uuid = prev.get("id");
        let new_attempt: i32 = updated.get("generation_attempt");
        self.insert_event(
            &tx,
            job_id,
            "generation_retry",
            &json!({
                "previous_request": prev_id.to_string(),
                "attempt": new_attempt,
                "source_message_id": source_id,
                "digest": digest,
                "previous_state": prev_state,
                "operator_id": operator_id.or(owner.2),
            }),
        )
        .await?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok(job_from_row(&updated))
    }

    pub async fn cancel(&self, job_id: Uuid, owner: Scope) -> Result<(), ArchiveError> {
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let row = tx
            .query_opt(
                &self.sql(
                    "UPDATE {schema}.jobs SET state='cancelled',updated_at=now() WHERE id=$1 AND account=$2 \
                     AND room_id=$3 AND ($4::bigint IS NULL OR sender_id=$4) \
                     AND state IN ('reviewing','awaiting_confirmation','generating','failed','unknown','blocked') RETURNING id",
                ),
                &[&job_id, &owner.0, &owner.1, &owner.2],
            )
            .await
            .map_err(Self::db_err)?;
        if row.is_none() {
            return Err(ArchiveError::msg("这个任务现在无法取消。"));
        }
        self.insert_event(&tx, job_id, "cancelled", &json!({}))
            .await?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok(())
    }

    pub async fn finish_job(&self, job_id: Uuid, state: &str) -> Result<bool, ArchiveError> {
        if !matches!(
            state,
            "succeeded" | "blocked" | "failed" | "unknown" | "expired"
        ) {
            return Err(ArchiveError::msg("无效的任务终态。"));
        }
        let client = self.connect().await?;
        let row = client
            .query_opt(
                &self.sql(
                    "UPDATE {schema}.jobs SET state=$1,updated_at=now() WHERE id=$2 \
                     AND state IN ('reviewing','awaiting_confirmation','generating') RETURNING id",
                ),
                &[&state, &job_id],
            )
            .await
            .map_err(Self::db_err)?;
        Ok(row.is_some())
    }

    pub async fn put_image(
        &self,
        job_id: Uuid,
        role: &str,
        data: &[u8],
        request_id: Option<Uuid>,
        position: i32,
    ) -> Result<String, ArchiveError> {
        if !matches!(role, "original" | "delivery") || position < 0 {
            return Err(ArchiveError::msg("图片用途无效或超过存档大小限制。"));
        }
        let (digest, media_type, width, height) = image_meta(data, role == "original")?;
        let bytes_len = data.len() as i32;
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;

        let job = tx
            .query_opt(
                &self.sql("SELECT id FROM {schema}.jobs WHERE id=$1 FOR UPDATE"),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;
        if job.is_none() {
            return Err(ArchiveError::msg("图片所属任务不存在。"));
        }
        if let Some(req_id) = request_id {
            let row = tx
                .query_opt(
                    &self.sql("SELECT id FROM {schema}.requests WHERE id=$1 AND job_id=$2"),
                    &[&req_id, &job_id],
                )
                .await
                .map_err(Self::db_err)?;
            if row.is_none() {
                return Err(ArchiveError::msg("图片与请求所属任务不一致。"));
            }
        }

        tx.execute(
            &self.sql(
                "INSERT INTO {schema}.assets(sha256,media_type,width,height,bytes,data) \
                 VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(sha256) DO NOTHING",
            ),
            &[&digest, &media_type, &width, &height, &bytes_len, &data],
        )
        .await
        .map_err(Self::db_err)?;

        let inserted = tx
            .query_opt(
                &self.sql(
                    "INSERT INTO {schema}.job_assets(job_id,sha256,role,position,request_id) \
                     VALUES ($1,$2,$3,$4,$5) \
                     ON CONFLICT(job_id,role,position) DO UPDATE SET sha256=EXCLUDED.sha256 \
                     WHERE {schema}.job_assets.sha256=EXCLUDED.sha256 RETURNING sha256",
                ),
                &[&job_id, &digest, &role, &position, &request_id],
            )
            .await
            .map_err(Self::db_err)?;
        if inserted.is_none() {
            return Err(ArchiveError::msg("已有对应图片存档。"));
        }
        tx.commit().await.map_err(Self::db_err)?;
        Ok(digest)
    }

    pub async fn cached_references(
        &self,
        account: i64,
        room_id: i64,
        message_id: &str,
        image_count: usize,
    ) -> Result<Option<Vec<Vec<u8>>>, ArchiveError> {
        let client = self.connect().await?;
        let rows = client
            .query(
                &self.sql(
                    "SELECT a.data,a.sha256 FROM {schema}.reference_sources r \
                     JOIN {schema}.jobs b ON b.id=r.job_id AND b.account=r.account AND b.room_id=r.room_id \
                     JOIN {schema}.job_assets j ON j.job_id=b.id AND j.role='reference' \
                          AND j.position>=r.first_position AND j.position<r.first_position+r.image_count \
                     JOIN {schema}.assets a ON a.sha256=j.sha256 \
                     WHERE r.account=$1 AND r.room_id=$2 AND r.reply_message_id=$3 AND r.image_count=$4 \
                     ORDER BY j.position",
                ),
                &[&account, &room_id, &message_id, &(image_count as i32)],
            )
            .await
            .map_err(Self::db_err)?;
        if rows.len() != image_count {
            return Ok(None);
        }
        checked_image_data(&rows).map(Some)
    }

    pub(crate) async fn initial_references(
        &self,
        job_id: Uuid,
        references: &ReferenceImages<'_>,
    ) -> Result<(), ArchiveError> {
        if references.images.is_empty() {
            return Ok(());
        }
        let metas = reference_metas(&references.images)?;
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;
        let job = tx
            .query_opt(
                &self.sql("SELECT state FROM {schema}.jobs WHERE id=$1 FOR UPDATE"),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;
        let started = tx
            .query_opt(
                &self.sql("SELECT 1 FROM {schema}.requests WHERE job_id=$1 LIMIT 1"),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;
        if job.is_none_or(|row| row.get::<_, &str>("state") != "reviewing") || started.is_some() {
            return Err(ArchiveError::msg("任务已经在审核了，没法再改参考图。"));
        }
        self.store_references(&tx, job_id, 0, references, &metas)
            .await?;
        tx.commit().await.map_err(Self::db_err)
    }

    pub(crate) async fn append_references(
        &self,
        job_id: Uuid,
        owner: Scope,
        references: &ReferenceImages<'_>,
    ) -> Result<usize, ArchiveError> {
        let images = &references.images;
        if images.is_empty() {
            return Err(ArchiveError::msg("没有需要追加的参考图。"));
        }
        let metas = reference_metas(images)?;
        let mut client = self.connect().await?;
        let tx = client.transaction().await.map_err(Self::db_err)?;

        let job = tx
            .query_opt(
                &self.sql(
                    "SELECT state, expires_at > now() AND NOT (image_params ? 'diff_id') AS valid FROM {schema}.jobs \
                     WHERE id=$1 AND account=$2 AND room_id=$3 AND ($4::bigint IS NULL OR sender_id=$4) FOR UPDATE",
                ),
                &[&job_id, &owner.0, &owner.1, &owner.2],
            )
            .await
            .map_err(Self::db_err)?;
        let Some(job) = job else {
            return Err(ArchiveError::msg("当前群里没有找到你的任务。"));
        };
        if job.get::<_, String>("state") != "awaiting_confirmation" || !job.get::<_, bool>("valid")
        {
            return Err(ArchiveError::msg(
                "只有待确认且在有效期内的任务才能追加参考图。",
            ));
        }
        let existing = tx
            .query_one(
                &self.sql(
                    "SELECT count(*) AS n, coalesce(max(position), -1) AS last FROM {schema}.job_assets \
                     WHERE job_id=$1 AND role='reference'",
                ),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;
        let count: i64 = existing.get("n");
        let last: i32 = existing.get("last");
        if count as usize + images.len() > MAX_REFERENCES {
            return Err(ArchiveError::msg(format!(
                "参考图最多 {MAX_REFERENCES} 张。"
            )));
        }

        self.store_references(&tx, job_id, last + 1, references, &metas)
            .await?;
        tx.execute(
            &self.sql(
                "UPDATE {schema}.jobs SET state='reviewing',reviewed_prompt=NULL,approval_digest=NULL,\
                 updated_at=now() WHERE id=$1",
            ),
            &[&job_id],
        )
        .await
        .map_err(Self::db_err)?;
        self.insert_event(
            &tx,
            job_id,
            "references_appended",
            &json!({"count": images.len()}),
        )
        .await?;
        tx.commit().await.map_err(Self::db_err)?;
        Ok(count as usize + images.len())
    }

    async fn store_references(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        job_id: Uuid,
        first: i32,
        references: &ReferenceImages<'_>,
        metas: &[ImageMeta],
    ) -> Result<(), ArchiveError> {
        for (offset, (digest, media_type, width, height)) in metas.iter().enumerate() {
            let data = references.images[offset].as_slice();
            let bytes_len = data.len() as i32;
            let pos = first + offset as i32;
            tx.execute(
                &self.sql(
                    "INSERT INTO {schema}.assets(sha256,media_type,width,height,bytes,data) \
                     VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(sha256) DO NOTHING",
                ),
                &[digest, media_type, width, height, &bytes_len, &data],
            )
            .await
            .map_err(Self::db_err)?;
            let inserted = tx
                .execute(
                    &self.sql(
                        "INSERT INTO {schema}.job_assets(job_id,sha256,role,position,request_id) \
                     VALUES ($1,$2,'reference',$3,NULL) \
                     ON CONFLICT(job_id,role,position) DO UPDATE SET sha256=EXCLUDED.sha256 \
                     WHERE {schema}.job_assets.sha256=EXCLUDED.sha256",
                    ),
                    &[&job_id, digest, &pos],
                )
                .await
                .map_err(Self::db_err)?;
            if inserted == 0 {
                return Err(ArchiveError::msg("已有对应图片存档。"));
            }
        }

        for source in &references.sources {
            // 一条来源只登记第一批完整参考图；并发请求不能拼出一批混合图。
            tx.execute(
                &self.sql(
                    "INSERT INTO {schema}.reference_sources(account,room_id,reply_message_id,job_id,first_position,image_count) \
                     SELECT account,room_id,$2,id,$3,$4 FROM {schema}.jobs WHERE id=$1 \
                     ON CONFLICT(account,room_id,reply_message_id) DO NOTHING",
                ),
                &[&job_id, &source.message_id, &(first + source.offset), &source.count],
            )
            .await
            .map_err(Self::db_err)?;
        }
        Ok(())
    }

    pub async fn has_stage(&self, job_id: Uuid, stage: &str) -> Result<bool, ArchiveError> {
        let client = self.connect().await?;
        let row = client
            .query_opt(
                &self.sql(
                    "SELECT 1 AS hit FROM {schema}.requests WHERE job_id=$1 AND stage=$2 LIMIT 1",
                ),
                &[&job_id, &stage],
            )
            .await
            .map_err(Self::db_err)?;
        Ok(row.is_some())
    }

    pub async fn images(&self, job_id: Uuid, role: &str) -> Result<Vec<Vec<u8>>, ArchiveError> {
        let client = self.connect().await?;
        let rows = client
            .query(
                &self.sql(
                    "SELECT a.data,a.sha256 FROM {schema}.assets a JOIN {schema}.job_assets j USING(sha256) \
                     WHERE j.job_id=$1 AND j.role=$2 ORDER BY j.position",
                ),
                &[&job_id, &role],
            )
            .await
            .map_err(Self::db_err)?;
        checked_image_data(&rows)
    }

    pub async fn image(&self, job_id: Uuid, role: &str) -> Result<Option<Vec<u8>>, ArchiveError> {
        let mut all = self.images(job_id, role).await?;
        Ok(if all.is_empty() {
            None
        } else {
            Some(all.remove(0))
        })
    }

    async fn reference_hashes(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        job_id: Uuid,
    ) -> Result<Vec<String>, ArchiveError> {
        let rows = tx
            .query(
                &self.sql(
                    "SELECT sha256 FROM {schema}.job_assets WHERE job_id=$1 AND role='reference' ORDER BY position",
                ),
                &[&job_id],
            )
            .await
            .map_err(Self::db_err)?;
        Ok(rows.into_iter().map(|r| r.get("sha256")).collect())
    }

    async fn insert_event(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        job_id: Uuid,
        kind: &str,
        details: &Value,
    ) -> Result<(), ArchiveError> {
        let clean = sanitized(details);
        tx.execute(
            &self.sql("INSERT INTO {schema}.events(job_id,kind,details) VALUES ($1,$2,$3)"),
            &[&job_id, &kind, &clean],
        )
        .await
        .map_err(Self::db_err)?;
        Ok(())
    }
}

fn reference_metas(images: &[Vec<u8>]) -> Result<Vec<ImageMeta>, ArchiveError> {
    if images.len() > MAX_REFERENCES
        || images.iter().any(|data| data.len() > MAX_REPLY_IMAGE_BYTES)
        || images.iter().map(Vec::len).sum::<usize>() > MAX_REFERENCE_TOTAL_BYTES
    {
        return Err(ArchiveError::msg("参考图数量或大小超过限制。"));
    }
    images.iter().map(|data| image_meta(data, false)).collect()
}

fn checked_image_data(rows: &[Row]) -> Result<Vec<Vec<u8>>, ArchiveError> {
    rows.iter()
        .map(|row| {
            let data: Vec<u8> = row.get("data");
            let expected_hash: &str = row.get("sha256");
            if hex::encode(Sha256::digest(&data)) != expected_hash {
                return Err(ArchiveError::msg("图片校验失败，无法发送。"));
            }
            Ok(data)
        })
        .collect()
}

fn multiple_pending(jobs: &[JobRow]) -> ArchiveError {
    let mut options = Vec::new();
    for job in jobs {
        let choice = match job.image_params["diff_id"].as_str() {
            Some(root) => format!("{} all", root.chars().take(4).collect::<String>()),
            None => job.id.to_string()[..4].to_owned(),
        };
        if !options.contains(&choice) {
            options.push(choice);
        }
    }
    let ids = jobs
        .iter()
        .map(|job| job.id.to_string()[..8].to_owned())
        .collect::<Vec<_>>();
    ArchiveError::msg(format!(
        "有多个待确认任务，请指定编号。\n确认：/image confirm {}\n单路编号：{}",
        options.join(" 或 /image confirm "),
        ids.join("、")
    ))
}

fn job_from_row(row: &Row) -> JobRow {
    JobRow {
        id: row.get("id"),
        sender_id: row.get("sender_id"),
        reviewed_prompt: row.get("reviewed_prompt"),
        original_prompt: row.get("original_prompt"),
        approval_digest: row.get("approval_digest"),
        image_params: row.get("image_params"),
        execution_config: row.get("execution_config"),
        state: row.get("state"),
        generation_attempt: row.get("generation_attempt"),
        batch_confirmed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_strips_secrets_and_preserves_usage_tokens() {
        let input = json!({
            "api_key": "sk-123",
            "openai_text_api_key": "sk-456",
            "auth_token": "tok",
            "access": "acc",
            "usage": {"input_tokens": 42, "output_tokens": 12}
        });
        let out = sanitized(&input);
        assert_eq!(out["api_key"], "[已剔除]");
        assert_eq!(out["openai_text_api_key"], "[已剔除]");
        assert_eq!(out["auth_token"], "[已剔除]");
        assert_eq!(out["access"], "[已剔除]");
        assert_eq!(out["usage"]["input_tokens"], 42);
        assert_eq!(out["usage"]["output_tokens"], 12);
    }

    #[tokio::test]
    #[ignore = "仅在临时本机 PostgreSQL 空库中运行，指定 IMAGE_TEST_PG_PORT 和 IMAGE_TEST_PG_PASSWORD"]
    async fn diff_drafts_share_approval_and_cannot_be_charged_twice() {
        use crate::{
            config::{ImageFamily, Settings},
            providers::moss,
        };
        let port: u16 = std::env::var("IMAGE_TEST_PG_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let password = std::env::var("IMAGE_TEST_PG_PASSWORD").unwrap();
        let db = Archive::new(
            format!(
                "host=127.0.0.1 port={port} user=image_test dbname=postgres password={password}"
            ),
            format!("codex_test_{}", &Uuid::new_v4().simple().to_string()[..16]),
        )
        .unwrap();
        db.initialize().await.unwrap();
        let settings = Settings::from_toml_str("[main]").unwrap().0;
        let cfg = |family| json!(settings.execution_config(family));
        let owner = (1, -2, Some(3));
        let root = db
            .create_job(
                (1, -2, 3),
                "test",
                "纸鹤",
                &json!({}),
                Some(&cfg(ImageFamily::Gpt)),
            )
            .await
            .unwrap();
        let review = db.begin_request(Some(root), "deepseek", "pre_review", &settings.deepseek_model, &json!({
            "api_endpoint":"https://api.deepseek.com/v1/chat/completions", "prompt":"纸鹤", "reference_sha256":[]
        })).await.unwrap();
        db.finish_request(
            review,
            "succeeded",
            Some(&json!({"decision":"pass"})),
            Some(200),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let ids = db
            .prepare_draft(
                root,
                "纸鹤",
                review,
                None,
                &[
                    DraftTarget {
                        execution: cfg(ImageFamily::Gemini),
                        params: json!({}),
                    },
                    DraftTarget {
                        execution: cfg(ImageFamily::Moss),
                        params: json!({"size":"1024x1024"}),
                    },
                ],
            )
            .await
            .unwrap();
        assert!(
            db.update_image_params(ids[1], owner, &json!({"resolution":"8K"}), None)
                .await
                .is_err()
        );
        assert!(
            matches!(db.implicit_confirmation(1,-2,3).await.unwrap(),Generation::Group(id) if id==root)
        );
        assert!(db.implicit_confirmation(1, -2, 4).await.is_err());
        // 同一群内其他人的草稿不能被无编号确认；本人有多项时不能猜。
        let client = db.connect().await.unwrap();
        let insert=db.sql("INSERT INTO {schema}.jobs(id,account,room_id,sender_id,source_message_id,original_prompt,state) VALUES ($1,1,-2,$2,$3,'test','awaiting_confirmation')");
        let first = Uuid::parse_str("abcd1111-0000-4000-8000-000000000001").unwrap();
        let second = Uuid::parse_str("abcd2222-0000-4000-8000-000000000002").unwrap();
        client
            .execute(&insert, &[&first, &4_i64, &"other"])
            .await
            .unwrap();
        assert!(
            matches!(db.implicit_confirmation(1,-2,3).await.unwrap(),Generation::Group(id) if id==root)
        );
        assert_eq!(
            db.owned_job_by_prefix("ABCD", (1, -2, Some(4)))
                .await
                .unwrap()
                .id,
            first
        );
        client
            .execute(&insert, &[&second, &3_i64, &"extra"])
            .await
            .unwrap();
        assert!(db.implicit_confirmation(1, -2, 3).await.is_err());
        assert!(
            db.owned_job_by_prefix("abcd", (1, -2, None))
                .await
                .unwrap_err()
                .0
                .contains("重号")
        );
        assert_eq!(
            db.owned_job_by_prefix("abcd2222", owner).await.unwrap().id,
            second
        );
        db.cancel(second, owner).await.unwrap();
        assert!(db.confirm_diff(root, (1, -4, Some(3))).await.is_err());
        assert!(db.confirm_diff(root, (1, -2, Some(4))).await.is_err());
        db.cancel(ids[1], owner).await.unwrap();
        let (a, b) = tokio::join!(db.confirm_diff(root, owner), db.confirm_diff(root, owner));
        assert_ne!(a.is_ok(), b.is_ok());
        let jobs = a.or(b).unwrap();
        assert_eq!(
            jobs.iter().map(|j| j.id).collect::<Vec<_>>(),
            [root, ids[2]]
        );
        let id = ids[2];
        let model = &settings.moss_image_model;
        let call = moss::call("纸鹤", "fake", model, &[], &Default::default()).unwrap();
        let generate =
            || db.begin_request(Some(id), "moss", "generate", model, &call.archive_payload);
        assert!(generate().await.is_err());
        // 整组已在有效期内确认，前一路耗时不能让后一路失去授权。
        client
            .execute(
                &db.sql(
                    "UPDATE {schema}.jobs SET expires_at=now()-interval '1 minute' WHERE id=$1",
                ),
                &[&id],
            )
            .await
            .unwrap();
        let single = db
            .owned_job_by_prefix(&id.to_string()[..8], owner)
            .await
            .unwrap();
        assert!(db.claim_confirmation(&single, owner).await.is_err());
        db.claim_confirmation(&jobs[1], owner).await.unwrap();
        assert!(db.claim_confirmation(&jobs[1], owner).await.is_err());
        let first_request = generate().await.unwrap();
        assert!(generate().await.is_err());
        db.finish_request(
            first_request,
            "unknown",
            None,
            None,
            None,
            Some("TIMEOUT_UNCERTAIN"),
            None,
        )
        .await
        .unwrap();
        db.finish_job(id, "unknown").await.unwrap();
        let retry = |source, attempt| db.claim_retry(id, owner, source, Some(3), attempt);
        let (a, b) = tokio::join!(retry("again", 0), retry("again", 0));
        assert_ne!(a.is_ok(), b.is_ok());
        let second_request = generate().await.unwrap();
        db.finish_request(
            second_request,
            "failed",
            None,
            Some(200),
            None,
            Some("INVALID_IMAGE_DATA"),
            None,
        )
        .await
        .unwrap();
        db.finish_job(id, "failed").await.unwrap();
        assert!(retry("again", 1).await.is_err());
        assert!(retry("stale", 0).await.is_err());
        retry("fresh", 1).await.unwrap();
        let last = generate().await.unwrap();
        db.finish_request(
            last,
            "failed",
            Some(&json!({"error":{"code":"moderation_blocked"}})),
            Some(400),
            None,
            Some("UPSTREAM_HTTP_ERROR"),
            None,
        )
        .await
        .unwrap();
        db.finish_job(id, "failed").await.unwrap();
        assert!(
            db.claim_retry(id, (1, -2, None), "admin", Some(9), 2)
                .await
                .is_err()
        );
    }

    #[test]
    fn moss_uses_only_approved_text_and_never_enhances_it() {
        use crate::{
            commands::{ImageCommand, parse_command},
            config::Settings,
            providers::moss,
            transport::is_allowed_endpoint,
        };
        let Some(Ok(ImageCommand::Create {
            family,
            prompt,
            options,
            direct: true,
        })) = parse_command("/image moss direct --size 256x512 纸鹤")
        else {
            panic!()
        };
        let (settings, _) =
            Settings::from_toml_str("[main]\nmoss_api_key = 'test-moss-only'").unwrap();
        let cfg = settings.execution_config(family);
        let snapshot = validate_execution_snapshot(Some(&json!(cfg))).unwrap();
        let build = |images: &[Vec<u8>]| {
            moss::call(
                &prompt,
                &settings.moss_api_key,
                &cfg.image_model,
                images,
                &options,
            )
        };
        assert!(build(&[vec![1]]).is_err());
        let call = build(&[]).unwrap();
        assert!(is_allowed_endpoint(&call.url));
        assert_eq!(call.payload["prompt"], "纸鹤");
        assert_eq!(call.payload["size"], "256x512");
        assert_eq!(call.payload["prompt_enhance"], false);
        assert!(
            !format!("{snapshot} {} {call:?}", call.archive_payload)
                .contains(&settings.moss_api_key)
        );
        let validate = |p: &Value| {
            validate_execution_request(&snapshot, &call.provider, &call.stage, &call.model, p)
        };
        validate(&call.archive_payload).unwrap();
        let mut changed = call.archive_payload.clone();
        changed["body"]["prompt_enhance"] = json!(true);
        assert!(validate(&changed).is_err());
        assert!(parse_command("/image moss --max 纸鹤").unwrap().is_err());
        assert!(
            parse_command("/image moss --size 2048x2048 纸鹤")
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn nano_edit_stays_on_google_and_returns_only_the_final_image() {
        use crate::{
            commands::{ImageCommand, parse_command},
            config::Settings,
            providers::gemini,
            transport::{HttpResult, is_allowed_endpoint},
        };
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let parsed = parse_command("/image nano direct --size 1536x1024 改成蓝色");
        assert_eq!(
            parsed,
            parse_command("/image gemini direct --size 1536x1024 改成蓝色")
        );
        let Some(Ok(ImageCommand::Create {
            family,
            prompt,
            options,
            direct: true,
        })) = parsed
        else {
            panic!("expected edit command");
        };
        let (settings, _) = Settings::from_toml_str(
            r#"[main]
image_backend = "openai"
gemini_api_key = "test-only-google-key"
"#,
        )
        .unwrap();
        let cfg = settings.execution_config(family);
        let snapshot = validate_execution_snapshot(Some(&json!(cfg))).unwrap();
        let mut reference = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut reference, ImageFormat::Jpeg)
            .unwrap();
        let images = [reference.into_inner()];
        let call = gemini::call(
            &prompt,
            &settings.gemini_api_key,
            &cfg.image_model,
            &images,
            &options,
            "",
        )
        .unwrap();
        assert!(is_allowed_endpoint(&call.url));
        validate_execution_request(
            &snapshot,
            &call.provider,
            &call.stage,
            &call.model,
            &call.archive_payload,
        )
        .unwrap();
        let encoded = STANDARD.encode(&images[0]);
        assert_eq!(
            call.payload["contents"][0]["parts"][1]["inlineData"]["data"],
            encoded
        );
        let result = HttpResult {
            status: 200,
            raw: vec![],
            request_id: None,
            body: Some(json!({
                "candidates":[{"finishReason":"STOP", "content":{"parts":[
                    {"thought":true, "inlineData":{"mimeType":"image/jpeg", "data":"not-final"}},
                    {"inlineData":{"mimeType":"image/jpeg", "data":encoded}}
                ]}}]
            })),
        };
        let output = call.parse(&result).unwrap();
        assert_eq!(output.images[0].1, images[0]);
        let stored = format!(
            "{snapshot} {} {} {call:?} {settings:?}",
            call.archive_payload, output.value
        );
        assert!(!stored.contains(&settings.gemini_api_key));
        assert!(!stored.contains(&encoded));
    }

    #[test]
    fn execution_request_guard_blocks_backend_or_endpoint_mismatch() {
        let cfg = json!({
            "image_backend": "openai",
            "image_model": "gpt-image-2.6-flare",
            "image_base_url": "https://api.openai.com/v1",
            "text_backend": "openai",
            "text_model": "gpt-6-luna",
            "text_base_url": "https://api.openai.com/v1",
            "text_reasoning_effort": "high"
        });
        let ok_payload = json!({
            "api_endpoint": "https://api.openai.com/v1/images/generations",
            "reference_sha256": []
        });
        assert!(
            validate_execution_request(
                &cfg,
                "openai",
                "generate",
                "gpt-image-2.6-flare",
                &ok_payload
            )
            .is_ok()
        );

        let wrong_provider = validate_execution_request(
            &cfg,
            "codex",
            "generate",
            "gpt-image-2.6-flare",
            &ok_payload,
        );
        assert!(wrong_provider.is_err());

        let wrong_endpoint = json!({
            "api_endpoint": "https://chatgpt.com/backend-api/codex/images/generations",
            "reference_sha256": []
        });
        assert!(
            validate_execution_request(
                &cfg,
                "openai",
                "generate",
                "gpt-image-2.6-flare",
                &wrong_endpoint
            )
            .is_err()
        );
    }
}
