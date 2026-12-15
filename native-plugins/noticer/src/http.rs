//! Axum HTTP/SSE 路由、Bearer 鉴权、严格 JSON/参数校验与 0.5.0 响应编码。
//!
//! 端点与 ica-native CPUI 内建 Noticer 0.5.0 对齐（单账号）：
//! `/health`、`/ready`、`/status`、`/config`、`/v1/send*`、`/v1/ask*`、
//! `/v1/asks/{id}`、`/v1/asks/{id}/events`、`/v1/asks/{id}/cancel`；
//! 另保留旧版 `/send` 兼容入口（错误体仍为 `{"error": ...}`）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
        header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, WWW_AUTHENTICATE},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Map, Value as JsonValue, json};

use crate::API_VERSION;
use crate::ask::{
    AskCreateError, AskLookupError, AskSnapshot, AskStore, DEFAULT_ASK_TIMEOUT_SECONDS,
    MAX_ASK_TIMEOUT_SECONDS, MAX_ASKS_GLOBAL, MAX_ASKS_PER_ACCOUNT, sse_stream,
};
use crate::config::{
    Config, HARD_MAX_BODY_SIZE, HARD_MAX_IDEMPOTENCY_ENTRIES, HARD_MAX_IDEMPOTENCY_TTL_SECONDS,
    HARD_MAX_IMAGE_COUNT, HARD_MAX_IMAGE_SIZE, HARD_MAX_QUEUE_CAPACITY,
    HARD_MAX_QUEUED_IMAGE_BYTES, HARD_MAX_RETRY_ATTEMPTS, HARD_MAX_RETRY_DELAY_SECONDS,
    HARD_MAX_SEND_TIMEOUT_SECONDS, HARD_MAX_TOKEN_LENGTH, HARD_MAX_TOTAL_IMAGE_SIZE, RoomConfig,
    Settings,
};
use crate::queue::{EnqueueError, JobOutcome, RuntimeState, SendJob, SendQueue};
use crate::send::{
    ApiError, IDEMPOTENCY_KEY_MAX_LENGTH, ParsedSend, SUPPORTED_IMAGE_TYPES, SendMode, Target,
    bearer_token, build_send, json_with_headers, next_request_id, send_fingerprint,
    validate_idempotency_key,
};

/// `GET /` 返回的纯文本端点说明。
const ROOT_DOC: &str = r"Noticer 本地提醒与提问服务（ICA 外部插件 noticer-ext，兼容 Noticer 0.5.0 单账号协议）

GET  /
GET  /health
GET  /ready
GET  /status
GET  /config
POST /v1/send
POST /v1/send/direct
POST /v1/ask
POST /v1/ask/direct
GET  /v1/asks/{id}
GET  /v1/asks/{id}/events
POST /v1/asks/{id}/cancel
POST /send              （旧版兼容入口）

使用配置中的 token 作为 Bearer 令牌；令牌即账号，只能访问本账号配置的房间与
当前会话目录内的 room_id。外部插件只绑定一个宿主账号；成功表示消息已交给宿主，
不代表 QQ 服务端最终送达。";

/// 幂等记录：请求指纹 → 已创建的任务，附过期时间。
pub struct IdempotencyEntry {
    pub fingerprint: [u8; 32],
    pub job: Arc<SendJob>,
    pub expires_at: Instant,
}

pub type IdempotencyTable = Mutex<HashMap<String, IdempotencyEntry>>;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub runtime: Arc<RuntimeState>,
    pub queue: Arc<SendQueue>,
    pub asks: Arc<AskStore>,
    pub idempotency: Arc<IdempotencyTable>,
}

impl AppState {
    pub fn new(
        config: Arc<Config>,
        runtime: Arc<RuntimeState>,
        queue: Arc<SendQueue>,
        asks: Arc<AskStore>,
    ) -> Self {
        Self {
            config,
            runtime,
            queue,
            asks,
            idempotency: Arc::new(IdempotencyTable::default()),
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(handle_root))
        .route("/health", get(handle_health))
        .route("/ready", get(handle_ready))
        .route("/status", get(handle_status))
        .route("/config", get(handle_config))
        .route("/send", post(handle_send_legacy))
        .route("/v1/send", post(handle_send_named))
        .route("/v1/send/direct", post(handle_send_direct))
        .route("/v1/ask", post(handle_ask_named))
        .route("/v1/ask/direct", post(handle_ask_direct))
        .route("/v1/asks/{id}", get(handle_ask_status))
        .route("/v1/asks/{id}/events", get(handle_ask_events))
        .route("/v1/asks/{id}/cancel", post(handle_ask_cancel))
        .method_not_allowed_fallback(handle_method_not_allowed)
        .fallback(handle_fallback)
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

fn authorize(state: &AppState, headers: &HeaderMap, request_id: &str) -> Result<(), ApiError> {
    if !state.config.auth_required {
        return Ok(());
    }
    if let Some(supplied) = bearer_token(headers)
        && state.config.token_matches(supplied)
    {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "valid Bearer token required",
    )
    .request(request_id)
    .header(WWW_AUTHENTICATE, "Bearer"))
}

/// 检查账号就绪与目标房间是否在当前会话目录中；不满足时返回 503/404。
fn check_target(state: &AppState, room_id: i64) -> Result<(), ApiError> {
    if !state.runtime.is_client_ready() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "client_not_ready",
            "bot client not ready yet",
        ));
    }
    if !state.runtime.contains_room(room_id) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "room_not_found",
            format!(
                "room {room_id} not found in current session (bot may not have joined this group)"
            ),
        ));
    }
    Ok(())
}

/// 读取并校验 JSON 请求体：Content-Type 必须是 application/json，大小受限，顶层必须是对象。
async fn read_json_body(
    request: Request,
    max_bytes: usize,
    request_id: &str,
) -> Result<Map<String, JsonValue>, ApiError> {
    let content_type = request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if content_type != "application/json" {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "Content-Type must be application/json",
        )
        .request(request_id));
    }
    let content_length = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if let Some(length) = content_length {
        if length == 0 {
            return Err(
                ApiError::new(StatusCode::BAD_REQUEST, "empty_body", "empty body")
                    .request(request_id),
            );
        }
        if length > max_bytes {
            return Err(payload_too_large(max_bytes, request_id));
        }
    }
    let Ok(body) = to_bytes(request.into_body(), max_bytes).await else {
        return Err(payload_too_large(max_bytes, request_id));
    };
    if body.is_empty() {
        return Err(
            ApiError::new(StatusCode::BAD_REQUEST, "empty_body", "empty body").request(request_id),
        );
    }
    if content_length.is_some_and(|length| body.len() != length) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "incomplete_body",
            "incomplete request body",
        )
        .request(request_id));
    }
    match serde_json::from_slice::<JsonValue>(&body) {
        Ok(JsonValue::Object(data)) => Ok(data),
        Ok(_) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "JSON body must be an object",
        )
        .request(request_id)),
        Err(error) => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            format!("invalid JSON: {error}"),
        )
        .request(request_id)),
    }
}

fn payload_too_large(max_bytes: usize, request_id: &str) -> ApiError {
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!("request body too large (max {max_bytes} bytes)"),
    )
    .request(request_id)
}

fn queue_error(error: EnqueueError, request_id: &str) -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "queue_unavailable",
        error.detail(),
    )
    .request(request_id)
    .header(HeaderName::from_static("retry-after"), "1")
}

fn outcome_error(outcome: JobOutcome, request_id: &str) -> ApiError {
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut error = ApiError::new(status, outcome.code, outcome.detail).request(request_id);
    if outcome.code == "queue_unavailable" {
        error = error.header(HeaderName::from_static("retry-after"), "1");
    }
    error
}

fn json_response(status: StatusCode, value: JsonValue) -> Response {
    (status, axum::Json(value)).into_response()
}

fn success_body(
    mode: SendMode,
    request_id: &str,
    target: &Target,
    ask_id: Option<&str>,
) -> JsonValue {
    let mut body = match mode {
        SendMode::Named => json!({
            "status": "ok",
            "request_id": request_id,
            "room": target.label(),
        }),
        SendMode::Direct => json!({
            "status": "ok",
            "request_id": request_id,
            "room_id": target.room_id,
        }),
    };
    if let Some(ask_id) = ask_id {
        body["ask_id"] = json!(ask_id);
    }
    body
}

fn room_status(room: &RoomConfig, in_directory: Option<bool>) -> JsonValue {
    let mut value = json!({
        "room_id": room.room_id,
        "description": room.description,
        "configured": true,
    });
    if let Some(in_directory) = in_directory {
        value["in_directory"] = json!(in_directory);
    }
    value
}

fn configured_limits_json(settings: &Settings) -> JsonValue {
    json!({
        "max_body_size_bytes": settings.max_body_size_bytes,
        "max_image_size_bytes": settings.max_image_size_bytes,
        "max_image_count": settings.max_image_count,
        "max_total_image_size_bytes": settings.max_total_image_size_bytes,
        "max_queued_image_bytes": settings.max_queued_image_bytes,
        "idempotency_ttl_seconds": settings.idempotency_ttl_seconds,
        "idempotency_max_entries": settings.idempotency_max_entries,
    })
}

fn hard_limits_json() -> JsonValue {
    json!({
        "max_body_size_bytes": HARD_MAX_BODY_SIZE,
        "max_image_size_bytes": HARD_MAX_IMAGE_SIZE,
        "max_image_count": HARD_MAX_IMAGE_COUNT,
        "max_total_image_size_bytes": HARD_MAX_TOTAL_IMAGE_SIZE,
        "max_queued_image_bytes": HARD_MAX_QUEUED_IMAGE_BYTES,
        "max_queue_capacity": HARD_MAX_QUEUE_CAPACITY,
        "max_send_timeout_seconds": HARD_MAX_SEND_TIMEOUT_SECONDS,
        "max_retry_attempts": HARD_MAX_RETRY_ATTEMPTS,
        "max_retry_delay_seconds": HARD_MAX_RETRY_DELAY_SECONDS,
        "max_idempotency_ttl_seconds": HARD_MAX_IDEMPOTENCY_TTL_SECONDS,
        "max_idempotency_entries": HARD_MAX_IDEMPOTENCY_ENTRIES,
        "max_token_length": HARD_MAX_TOKEN_LENGTH,
    })
}

async fn handle_root() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Body::from(ROOT_DOC))
        .expect("构造 Noticer 文档响应失败")
}

async fn handle_health(State(state): State<AppState>) -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "status": "running",
            "client_ready": state.runtime.is_client_ready(),
        }),
    )
}

async fn handle_ready(State(state): State<AppState>) -> Response {
    let client_ready = state.runtime.is_client_ready();
    let queue_ready = state.queue.stats().ready;
    let ready = client_ready && queue_ready;
    json_response(
        if ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        json!({
            "status": if ready { "ready" } else { "not_ready" },
            "client_ready": client_ready,
            "queue_ready": queue_ready,
        }),
    )
}

async fn handle_status(State(state): State<AppState>, request: Request) -> Response {
    let request_id = next_request_id();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    let account = state.runtime.account_status();
    let rooms = state
        .config
        .rooms
        .iter()
        .map(|(name, room)| {
            (
                name.clone(),
                room_status(room, Some(state.runtime.contains_room(room.room_id))),
            )
        })
        .collect::<Map<String, JsonValue>>();
    let stats = state.queue.stats();
    json_response(
        StatusCode::OK,
        json!({
            "server": format!("noticer/{API_VERSION}"),
            "status": "running",
            "client_ready": account.ready,
            "account": {
                "uin": account.uin,
                "authenticated": account.authenticated,
                "online": account.online,
                "identity_confirmed": account.identity_confirmed,
                "rooms_ready": account.rooms_ready,
                "room_count": account.room_count,
                "ready": account.ready,
            },
            "rooms": rooms,
            "queue": {
                "ready": stats.ready,
                "depth": stats.depth,
                "capacity": stats.capacity,
                "image_bytes": stats.image_bytes,
                "image_byte_capacity": stats.image_byte_capacity,
            },
            "limits": configured_limits_json(&state.config.settings),
            "config_endpoint": "/config",
        }),
    )
}

async fn handle_config(State(state): State<AppState>, request: Request) -> Response {
    let request_id = next_request_id();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    let settings = &state.config.settings;
    let rooms = state
        .config
        .rooms
        .iter()
        .map(|(name, room)| (name.clone(), room_status(room, None)))
        .collect::<Map<String, JsonValue>>();
    json_response(
        StatusCode::OK,
        json!({
            "server": format!("noticer/{API_VERSION}"),
            "listen": {
                "host": settings.host,
                "port": settings.port,
            },
            "security": {
                "auth_enabled": state.config.auth_required,
                "tokens_exposed": false,
            },
            "delivery": {
                "queue_capacity": settings.queue_capacity,
                "send_timeout_seconds": settings.send_timeout_seconds,
                "retry_attempts": settings.retry_attempts,
                "retry_delay_seconds": settings.retry_delay_seconds,
            },
            "limits": configured_limits_json(settings),
            "hard_limits": hard_limits_json(),
            "supported_image_types": SUPPORTED_IMAGE_TYPES,
            "idempotency_key": {
                "max_length": IDEMPOTENCY_KEY_MAX_LENGTH,
                "printable_ascii_without_spaces": true,
            },
            "asks": {
                "default_timeout_seconds": DEFAULT_ASK_TIMEOUT_SECONDS,
                "max_timeout_seconds": MAX_ASK_TIMEOUT_SECONDS,
                "max_per_account": MAX_ASKS_PER_ACCOUNT,
                "max_global": MAX_ASKS_GLOBAL,
            },
            "rooms": rooms,
            "endpoints": [
                {"method": "GET", "path": "/"},
                {"method": "GET", "path": "/health"},
                {"method": "GET", "path": "/ready"},
                {"method": "GET", "path": "/status"},
                {"method": "GET", "path": "/config"},
                {"method": "POST", "path": "/v1/send"},
                {"method": "POST", "path": "/v1/send/direct"},
                {"method": "POST", "path": "/v1/ask"},
                {"method": "POST", "path": "/v1/ask/direct"},
                {"method": "GET", "path": "/v1/asks/{id}"},
                {"method": "GET", "path": "/v1/asks/{id}/events"},
                {"method": "POST", "path": "/v1/asks/{id}/cancel"},
            ],
        }),
    )
}

/// 提交普通发送任务并处理幂等键：同键同内容复用同一任务，不同内容返回 409。
fn submit_send_job(
    state: &AppState,
    parsed: ParsedSend,
    request_id: &str,
    idempotency_key: Option<String>,
    path: &str,
) -> Result<Arc<SendJob>, ApiError> {
    let settings = &state.config.settings;
    let idempotency_ttl = Duration::from_secs(settings.idempotency_ttl_seconds);
    if let Some(key) = idempotency_key {
        let fingerprint = send_fingerprint(path, &parsed);
        let now = Instant::now();
        let mut entries = state
            .idempotency
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|_, entry| entry.expires_at > now);
        if let Some(entry) = entries.get_mut(&key) {
            if entry.fingerprint != fingerprint {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "idempotency_conflict",
                    "idempotency key was already used for another request",
                )
                .request(request_id));
            }
            entry.expires_at = now + idempotency_ttl;
            return Ok(Arc::clone(&entry.job));
        }
        while entries.len() >= settings.idempotency_max_entries {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else {
                break;
            };
            entries.remove(&oldest);
        }
        let job = SendJob::new(request_id.to_string(), parsed, None);
        state
            .queue
            .enqueue(Arc::clone(&job))
            .map_err(|error| queue_error(error, request_id))?;
        entries.insert(
            key,
            IdempotencyEntry {
                fingerprint,
                job: Arc::clone(&job),
                expires_at: now + idempotency_ttl,
            },
        );
        return Ok(job);
    }
    let job = SendJob::new(request_id.to_string(), parsed, None);
    state
        .queue
        .enqueue(Arc::clone(&job))
        .map_err(|error| queue_error(error, request_id))?;
    Ok(job)
}

async fn handle_send_named(State(state): State<AppState>, request: Request) -> Response {
    send_handler(state, request, SendMode::Named).await
}

async fn handle_send_direct(State(state): State<AppState>, request: Request) -> Response {
    send_handler(state, request, SendMode::Direct).await
}

/// 发送端点的统一流程：鉴权 → 校验请求体 → 解析/预检目标 → 入队/幂等 → 等待回执。
async fn send_handler(state: AppState, request: Request, mode: SendMode) -> Response {
    let started_at = Instant::now();
    let request_id = next_request_id();
    let path = request.uri().path().to_string();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    let idempotency_key = match validate_idempotency_key(request.headers()) {
        Ok(key) => key,
        Err(message) => {
            return ApiError::new(StatusCode::BAD_REQUEST, "invalid_idempotency_key", message)
                .request(&request_id)
                .response();
        }
    };
    let data = match read_json_body(
        request,
        state.config.settings.max_body_size_bytes,
        &request_id,
    )
    .await
    {
        Ok(data) => JsonValue::Object(data),
        Err(error) => return error.response(),
    };
    let parsed = match build_send(
        &state.config.settings,
        &state.config.rooms,
        &data,
        mode,
        false,
    ) {
        Ok(parsed) => parsed,
        Err(error) => return error.request(&request_id).response(),
    };
    if let Err(error) = check_target(&state, parsed.target.room_id) {
        return error.request(&request_id).response();
    }
    let job = match submit_send_job(&state, parsed, &request_id, idempotency_key, &path) {
        Ok(job) => job,
        Err(error) => return error.response(),
    };
    let effective_request_id = job.request_id.clone();
    let outcome = state.queue.wait_for_job(&job).await;
    tracing::info!(
        request_id = %effective_request_id,
        path = %path,
        room_id = job.target.room_id,
        status = outcome.status,
        elapsed_ms = started_at.elapsed().as_millis(),
        "Noticer 发送请求完成"
    );
    if outcome.status == 200 {
        return json_response(
            StatusCode::OK,
            success_body(mode, &effective_request_id, &job.target, None),
        );
    }
    outcome_error(outcome, &effective_request_id).response()
}

/// 解析提问特有字段：`responders` 可选 QQ 白名单，`timeout_seconds` 可选等待秒数。
fn parse_ask_options(
    object: &Map<String, JsonValue>,
) -> Result<(Option<HashSet<i64>>, Duration), ApiError> {
    let responders = match object.get("responders") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::Array(values)) => {
            let mut allowed = HashSet::new();
            for value in values {
                let qq = value
                    .as_i64()
                    .or_else(|| {
                        value
                            .as_str()
                            .and_then(|text| text.trim().parse::<i64>().ok())
                    })
                    .filter(|qq| *qq > 0)
                    .ok_or_else(|| {
                        ApiError::new(
                            StatusCode::BAD_REQUEST,
                            "invalid_responders",
                            "`responders` must be an array of positive QQ numbers",
                        )
                    })?;
                allowed.insert(qq);
            }
            Some(allowed)
        }
        Some(_) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_responders",
                "`responders` must be an array of positive QQ numbers",
            ));
        }
    };
    let timeout_seconds = match object.get("timeout_seconds") {
        None | Some(JsonValue::Null) => DEFAULT_ASK_TIMEOUT_SECONDS,
        Some(value) => value
            .as_f64()
            .filter(|seconds| {
                seconds.is_finite() && *seconds > 0.0 && *seconds <= MAX_ASK_TIMEOUT_SECONDS
            })
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_timeout",
                    format!("`timeout_seconds` must be within (0, {MAX_ASK_TIMEOUT_SECONDS}]"),
                )
            })?,
    };
    Ok((responders, Duration::from_secs_f64(timeout_seconds)))
}

async fn handle_ask_named(State(state): State<AppState>, request: Request) -> Response {
    ask_handler(state, request, SendMode::Named).await
}

async fn handle_ask_direct(State(state): State<AppState>, request: Request) -> Response {
    ask_handler(state, request, SendMode::Direct).await
}

/// 提问端点：与发送共用解析/鉴权/目标校验，另解析 responders 与 timeout，
/// 先占用同房间唯一待答槽位，再提交消息并等待发送回执。
async fn ask_handler(state: AppState, request: Request, mode: SendMode) -> Response {
    let started_at = Instant::now();
    let request_id = next_request_id();
    let path = request.uri().path().to_string();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    let data = match read_json_body(
        request,
        state.config.settings.max_body_size_bytes,
        &request_id,
    )
    .await
    {
        Ok(data) => data,
        Err(error) => return error.response(),
    };
    let (responders, timeout) = match parse_ask_options(&data) {
        Ok(options) => options,
        Err(error) => return error.request(&request_id).response(),
    };
    let parsed = match build_send(
        &state.config.settings,
        &state.config.rooms,
        &JsonValue::Object(data),
        mode,
        true,
    ) {
        Ok(parsed) => parsed,
        Err(error) => return error.request(&request_id).response(),
    };
    if let Err(error) = check_target(&state, parsed.target.room_id) {
        return error.request(&request_id).response();
    }
    let room_id = parsed.target.room_id;
    let (ask_id, _receiver) = match state.asks.create(room_id, responders, timeout) {
        Ok(created) => created,
        Err(AskCreateError::Conflict) => {
            return ApiError::new(
                StatusCode::CONFLICT,
                "ask_pending",
                "an ask is already pending for this account and room",
            )
            .request(&request_id)
            .response();
        }
        Err(AskCreateError::Full) => {
            return ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_asks",
                "pending ask capacity is full",
            )
            .request(&request_id)
            .response();
        }
    };
    let job = SendJob::new(request_id.clone(), parsed, Some(ask_id.clone()));
    if let Err(error) = state.queue.enqueue(Arc::clone(&job)) {
        state.asks.discard_pending(&ask_id);
        return queue_error(error, &request_id).response();
    }
    let effective_request_id = job.request_id.clone();
    let outcome = state.queue.wait_for_job(&job).await;
    tracing::info!(
        request_id = %effective_request_id,
        path = %path,
        room_id,
        status = outcome.status,
        elapsed_ms = started_at.elapsed().as_millis(),
        "Noticer 提问请求完成"
    );
    if outcome.status == 200 {
        return json_response(
            StatusCode::OK,
            success_body(mode, &effective_request_id, &job.target, Some(&ask_id)),
        );
    }
    // 发送未成功（含超时结果未知）：移除仍未定案的提问，避免占用房间槽位。
    state.asks.discard_pending(&ask_id);
    outcome_error(outcome, &effective_request_id).response()
}

fn ask_lookup_error(error: AskLookupError, request_id: &str) -> ApiError {
    match error {
        AskLookupError::NotFound => {
            ApiError::new(StatusCode::NOT_FOUND, "ask_not_found", "ask not found")
                .request(request_id)
        }
    }
}

async fn handle_ask_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let request_id = next_request_id();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    match state.asks.snapshot(&id) {
        Ok(snapshot) => json_response(StatusCode::OK, ask_snapshot_json(&snapshot)),
        Err(error) => ask_lookup_error(error, &request_id).response(),
    }
}

fn ask_snapshot_json(snapshot: &AskSnapshot) -> JsonValue {
    serde_json::to_value(snapshot).unwrap_or_else(|_| json!({}))
}

/// 按提问订阅 SSE；先推当前完整快照，变化推完整快照，终态后关闭。
async fn handle_ask_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let request_id = next_request_id();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    let (_current, receiver) = match state.asks.subscribe(&id) {
        Ok(subscription) => subscription,
        Err(error) => return ask_lookup_error(error, &request_id).response(),
    };
    match Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(sse_stream(receiver)))
    {
        Ok(response) => response,
        Err(_) => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "sse_failed",
            "failed to build event stream",
        )
        .request(&request_id)
        .response(),
    }
}

async fn handle_ask_cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let request_id = next_request_id();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return error.response();
    }
    match state.asks.cancel(&id) {
        Ok(snapshot) => {
            let mut body = ask_snapshot_json(&snapshot);
            body["status"] = json!("ok");
            body["request_id"] = json!(request_id);
            json_response(StatusCode::OK, body)
        }
        Err(error) => ask_lookup_error(error, &request_id).response(),
    }
}

/// 旧版兼容 `/send`：错误体为 `{"error": ...}`，未知字段忽略，支持已弃用的 room_id 路由。
async fn handle_send_legacy(State(state): State<AppState>, request: Request) -> Response {
    let started_at = Instant::now();
    let request_id = next_request_id();
    if let Err(error) = authorize(&state, request.headers(), &request_id) {
        return json_with_headers(
            error.status,
            json!({ "error": error.message }),
            error.headers,
        );
    }
    let data = match read_json_body(
        request,
        state.config.settings.max_body_size_bytes,
        &request_id,
    )
    .await
    {
        Ok(data) => data,
        Err(error) => {
            return json_with_headers(
                error.status,
                json!({ "error": error.message }),
                error.headers,
            );
        }
    };

    let mut deprecated_direct = false;
    let (mode, target_field) = match data.get("room_id") {
        Some(value) if !value.is_null() => {
            deprecated_direct = true;
            (SendMode::Direct, "room_id")
        }
        _ => (SendMode::Named, "room"),
    };
    let allowed: &[&str] = &[
        target_field,
        "message",
        "image",
        "image_base64",
        "images",
        "image_type",
        "as_sticker",
    ];
    let filtered = data
        .iter()
        .filter(|(key, _)| allowed.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<String, JsonValue>>();
    let parsed = match build_send(
        &state.config.settings,
        &state.config.rooms,
        &JsonValue::Object(filtered),
        mode,
        false,
    ) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_with_headers(
                error.status,
                json!({ "error": error.message }),
                error.headers,
            );
        }
    };
    let target = parsed.target.clone();
    let room_id = target.room_id;
    let job = SendJob::new(request_id.clone(), parsed, None);
    let outcome = state.queue.queue_send(Arc::clone(&job)).await;
    tracing::info!(
        request_id = %request_id,
        path = "/send",
        room_id,
        status = outcome.status,
        elapsed_ms = started_at.elapsed().as_millis(),
        "noticer send legacy 完成"
    );
    if outcome.status == 200 {
        let mut headers = HeaderMap::new();
        if deprecated_direct {
            headers.insert(
                HeaderName::from_static("deprecation"),
                HeaderValue::from_static("true"),
            );
            headers.insert(
                HeaderName::from_static("link"),
                HeaderValue::from_static("</v1/send/direct>; rel=\"successor-version\""),
            );
        }
        return json_with_headers(
            StatusCode::OK,
            json!({ "status": "ok", "room": target.label() }),
            headers,
        );
    }
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut headers = HeaderMap::new();
    if outcome.code == "queue_unavailable" {
        headers.insert(
            HeaderName::from_static("retry-after"),
            HeaderValue::from_static("1"),
        );
    }
    json_with_headers(status, json!({ "error": outcome.detail }), headers)
}

async fn handle_method_not_allowed() -> Response {
    let request_id = next_request_id();
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed",
    )
    .request(&request_id)
    .response()
}

async fn handle_fallback(method: Method, uri: axum::http::Uri) -> Response {
    let _ = method;
    let request_id = next_request_id();
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_found",
        format!("not found: {}", uri.path()),
    )
    .request(&request_id)
    .response()
}
