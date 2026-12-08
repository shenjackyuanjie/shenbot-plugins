//! Axum HTTP 路由、鉴权、严格 JSON/参数校验与响应编码。

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, State},
    http::{
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri,
        header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER, WWW_AUTHENTICATE},
    },
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    API_DOCS, MAX_BODY_SIZE, ROOM_DESCRIPTIONS, SOCKET_TIMEOUT_SECS, VERSION,
    config::Config,
    idempotency::{
        IdempotencyOutcome, IdempotencyStore, send_fingerprint, validate_idempotency_key,
    },
    image::{ImagePayload, parse_image_payload, parse_images_payload},
    queue::{RuntimeState, SendJob, SendQueue},
};

const COMMON_FIELDS: &[&str] = &[
    "message",
    "image",
    "image_base64",
    "image_type",
    "as_sticker",
    "images",
];

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub runtime: Arc<RuntimeState>,
    pub queue: Arc<SendQueue>,
    pub idempotency: Arc<IdempotencyStore>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(handle_root))
        .route("/health", get(handle_health))
        .route("/ready", get(handle_ready))
        .route("/status", get(handle_status))
        .route("/send", post(handle_send_legacy))
        .route("/v1/send", post(handle_send_strict))
        .route("/v1/send/direct", post(handle_send_direct))
        .method_not_allowed_fallback(handle_method_not_allowed)
        .fallback(handle_fallback)
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SendMode {
    Legacy,
    Strict,
    Direct,
}

impl SendMode {
    fn is_legacy(self) -> bool {
        matches!(self, Self::Legacy)
    }
}

struct RequestError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl RequestError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

async fn handle_root() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    (StatusCode::OK, headers, API_DOCS).into_response()
}

async fn handle_health(State(state): State<AppState>) -> Response {
    json_response(
        StatusCode::OK,
        &json!({
            "status": "running",
            "client_ready": state.runtime.is_client_ready(),
        }),
        None,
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
        &json!({
            "status": if ready { "ready" } else { "not_ready" },
            "client_ready": client_ready,
            "queue_ready": queue_ready,
        }),
        None,
    )
}

async fn handle_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = authorize(&headers, &state.config.auth_token, true, None, false) {
        return resp;
    }

    let mut rooms = Map::new();
    for (name, entry) in &state.config.rooms {
        rooms.insert(
            name.clone(),
            json!({
                "room_id": entry.id,
                "description": state.config.room_description(name),
                "configured": true,
            }),
        );
    }
    for (name, desc) in ROOM_DESCRIPTIONS {
        if !rooms.contains_key(*name) {
            rooms.insert(
                (*name).to_owned(),
                json!({
                    "room_id": 0,
                    "description": desc,
                    "configured": false,
                }),
            );
        }
    }

    let stats = state.queue.stats();
    json_response(
        StatusCode::OK,
        &json!({
            "server": format!("noticer/{VERSION}"),
            "status": "running",
            "client_ready": state.runtime.is_client_ready(),
            "rooms": rooms,
            "queue": {
                "ready": stats.ready,
                "depth": stats.depth,
                "capacity": stats.capacity,
                "image_bytes": stats.image_bytes,
                "image_byte_capacity": stats.image_byte_capacity,
            }
        }),
        None,
    )
}

async fn handle_send_legacy(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_send(state, uri, headers, body, SendMode::Legacy).await
}

async fn handle_send_strict(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_send(state, uri, headers, body, SendMode::Strict).await
}

async fn handle_send_direct(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_send(state, uri, headers, body, SendMode::Direct).await
}

async fn handle_method_not_allowed() -> Response {
    api_error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed",
        None,
        false,
        None,
    )
}

async fn handle_fallback(method: Method, uri: Uri) -> Response {
    if matches!(method, Method::GET | Method::POST) {
        api_error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("not found: {}", uri.path()),
            None,
            false,
            None,
        )
    } else {
        handle_method_not_allowed().await
    }
}

async fn handle_send(
    state: AppState,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
    mode: SendMode,
) -> Response {
    let started_at = Instant::now();
    let mut request_id = Uuid::new_v4().simple().to_string();
    let legacy = mode.is_legacy();

    match mode {
        SendMode::Direct => {
            if state.config.direct_token.is_empty() {
                return api_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "direct_api_disabled",
                    "direct API is disabled",
                    Some(&request_id),
                    false,
                    None,
                );
            }
            if let Err(resp) = authorize(
                &headers,
                &state.config.direct_token,
                false,
                Some(&request_id),
                false,
            ) {
                return resp;
            }
        }
        SendMode::Legacy | SendMode::Strict => {
            if let Err(resp) = authorize(
                &headers,
                &state.config.auth_token,
                true,
                Some(&request_id),
                legacy,
            ) {
                return resp;
            }
        }
    }

    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return api_error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "Content-Type must be application/json",
            Some(&request_id),
            legacy,
            None,
        );
    }

    let data = match read_json_body(&headers, body).await {
        Ok(map) => map,
        Err(err) => {
            return api_error_response(
                err.status,
                err.code,
                &err.message,
                Some(&request_id),
                legacy,
                None,
            );
        }
    };

    let (mut job, deprecated_direct) = match build_job(&state.config, &data, mode, &request_id) {
        Ok(pair) => pair,
        Err(err) => {
            return api_error_response(
                err.status,
                err.code,
                &err.message,
                Some(&request_id),
                legacy,
                None,
            );
        }
    };

    let idempotency_key = if !legacy {
        match headers.get("idempotency-key") {
            None => None,
            Some(val) => match val.to_str() {
                Ok(s) => match validate_idempotency_key(Some(s)) {
                    Ok(valid) => valid,
                    Err(msg) => {
                        return api_error_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_idempotency_key",
                            &msg,
                            Some(&request_id),
                            false,
                            None,
                        );
                    }
                },
                Err(_) => {
                    return api_error_response(
                        StatusCode::BAD_REQUEST,
                        "invalid_idempotency_key",
                        "Idempotency-Key must use printable ASCII without spaces",
                        Some(&request_id),
                        false,
                        None,
                    );
                }
            },
        }
    } else {
        None
    };

    if !state.runtime.is_client_ready() {
        return api_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "client_not_ready",
            "bot client not ready yet",
            Some(&request_id),
            legacy,
            None,
        );
    }

    let path_str = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| uri.path());

    let outcome = if let Some(key) = idempotency_key {
        let fingerprint = send_fingerprint(path_str, &job);
        match state
            .idempotency
            .enqueue_or_dedup(&key, fingerprint, job, &state.queue)
        {
            IdempotencyOutcome::Selected(selected_job) => {
                request_id = selected_job.request_id.clone();
                job = selected_job;
                state.queue.wait_for_job(&job).await
            }
            IdempotencyOutcome::Conflict(msg) => {
                return api_error_response(
                    StatusCode::CONFLICT,
                    "idempotency_conflict",
                    msg,
                    Some(&request_id),
                    false,
                    None,
                );
            }
            IdempotencyOutcome::QueueError(err) => {
                let mut extra = HeaderMap::new();
                if err.detail() == "send queue is full" {
                    extra.insert(RETRY_AFTER, HeaderValue::from_static("1"));
                }
                return api_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    error_code(503, err.detail()),
                    err.detail(),
                    Some(&request_id),
                    false,
                    Some(extra),
                );
            }
        }
    } else {
        state.queue.queue_send(job.clone()).await
    };

    let elapsed_ms = started_at.elapsed().as_millis();
    if (200..300).contains(&outcome.status) {
        tracing::info!(
            request_id = %request_id,
            path = %path_str,
            target = %job.room_name,
            text_len = job.message.len(),
            image_count = job.image_count,
            image_bytes = job.image_total_bytes,
            status = outcome.status,
            elapsed_ms,
            "noticer send ok"
        );
    } else {
        tracing::warn!(
            request_id = %request_id,
            path = %path_str,
            target = %job.room_name,
            text_len = job.message.len(),
            image_count = job.image_count,
            image_bytes = job.image_total_bytes,
            status = outcome.status,
            elapsed_ms,
            "noticer send failed"
        );
    }

    let mut extra_headers = HeaderMap::new();
    if deprecated_direct {
        extra_headers.insert(
            HeaderName::from_static("deprecation"),
            HeaderValue::from_static("true"),
        );
        extra_headers.insert(
            HeaderName::from_static("link"),
            HeaderValue::from_static("</v1/send/direct>; rel=\"successor-version\""),
        );
        tracing::warn!(
            request_id = %request_id,
            "legacy /send room_id is deprecated and will be removed in noticer 0.5"
        );
    }

    if outcome.status == 200 {
        if legacy {
            return json_response(
                StatusCode::OK,
                &json!({
                    "status": "ok",
                    "room": job.room_name,
                }),
                Some(extra_headers),
            );
        }
        let body = if mode == SendMode::Direct {
            json!({
                "status": "ok",
                "request_id": request_id,
                "room_id": job.room_id,
            })
        } else {
            json!({
                "status": "ok",
                "request_id": request_id,
                "room": job.room_name,
            })
        };
        return json_response(StatusCode::OK, &body, None);
    }

    if outcome.status == 503 && outcome.detail == "send queue is full" {
        extra_headers.insert(RETRY_AFTER, HeaderValue::from_static("1"));
    }
    let status = StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    api_error_response(
        status,
        error_code(outcome.status, &outcome.detail),
        &outcome.detail,
        Some(&request_id),
        legacy,
        Some(extra_headers),
    )
}

async fn read_json_body(
    headers: &HeaderMap,
    body: Body,
) -> Result<Map<String, Value>, RequestError> {
    if let Some(raw_len) = headers.get(axum::http::header::CONTENT_LENGTH) {
        let parsed = raw_len
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<isize>().ok());
        match parsed {
            None => {
                return Err(RequestError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_content_length",
                    "invalid Content-Length",
                ));
            }
            Some(n) if n <= 0 => {
                return Err(RequestError::new(
                    StatusCode::BAD_REQUEST,
                    "empty_body",
                    "empty body",
                ));
            }
            Some(n) if (n as usize) > MAX_BODY_SIZE => {
                return Err(RequestError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    format!("request body too large (max {MAX_BODY_SIZE} bytes)"),
                ));
            }
            Some(_) => {}
        }
    }

    let bytes = match tokio::time::timeout(
        Duration::from_secs(SOCKET_TIMEOUT_SECS),
        to_bytes(body, MAX_BODY_SIZE),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            if err.to_string().contains("length limit") {
                return Err(RequestError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    format!("request body too large (max {MAX_BODY_SIZE} bytes)"),
                ));
            }
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "body_read_failed",
                "failed to read request body",
            ));
        }
        Err(_) => {
            return Err(RequestError::new(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "request body read timeout",
            ));
        }
    };

    if bytes.is_empty() {
        return Err(RequestError::new(
            StatusCode::BAD_REQUEST,
            "empty_body",
            "empty body",
        ));
    }

    // serde_json 严格遵循 RFC 8259，自动拒绝 NaN / Infinity / 非法 UTF-8。
    let value: Value = serde_json::from_slice(&bytes).map_err(|err| {
        RequestError::new(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            format!("invalid JSON: {err}"),
        )
    })?;

    match value {
        Value::Object(map) => Ok(map),
        _ => Err(RequestError::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "JSON body must be an object",
        )),
    }
}

fn build_job(
    config: &Config,
    data: &Map<String, Value>,
    mode: SendMode,
    request_id: &str,
) -> Result<(Arc<SendJob>, bool), RequestError> {
    let legacy = mode.is_legacy();
    let mut deprecated_direct = false;

    match mode {
        SendMode::Strict => check_unknown_fields(data, "room")?,
        SendMode::Direct => check_unknown_fields(data, "room_id")?,
        SendMode::Legacy => {}
    }

    let room_name_raw = data.get("room");
    let room_id_raw = data.get("room_id");

    let (room_name, room_id) = if mode == SendMode::Direct {
        let rid = require_room_id(room_id_raw)?;
        (format!("room_{rid}"), rid)
    } else if legacy && room_id_raw.is_some_and(|v| !v.is_null()) {
        let rid = require_room_id(room_id_raw)?;
        let name = room_name_raw
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("room_{rid}"));
        deprecated_direct = true;
        (name, rid)
    } else {
        let Some(raw_name) = room_name_raw.and_then(Value::as_str) else {
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "room_required",
                format!(
                    "`room` is required (available rooms: {})",
                    config.room_names_str()
                ),
            ));
        };
        let room_name = raw_name.trim();
        if room_name.is_empty() {
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "room_required",
                format!(
                    "`room` is required (available rooms: {})",
                    config.room_names_str()
                ),
            ));
        }
        let Some(rid) = config.room_id(room_name) else {
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "unknown_room",
                format!(
                    "unknown room '{room_name}', available: {}",
                    config.room_names_str()
                ),
            ));
        };
        if rid == 0 {
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "room_not_configured",
                format!("room '{room_name}' is not configured (room_id = 0)"),
            ));
        }
        (room_name.to_owned(), rid)
    };

    let message = match data.get("message") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "invalid_message",
                "`message` must be a string",
            ));
        }
    };

    let mut as_sticker = false;
    let images: Vec<ImagePayload> = if data.contains_key("images") {
        let mut conflicting: Vec<&str> = ["image", "image_base64", "image_type", "as_sticker"]
            .into_iter()
            .filter(|k| data.contains_key(*k))
            .collect();
        if !conflicting.is_empty() {
            conflicting.sort_unstable();
            return Err(RequestError::new(
                StatusCode::BAD_REQUEST,
                "conflicting_image_fields",
                format!(
                    "`images` cannot be combined with: {}",
                    conflicting.join(", ")
                ),
            ));
        }
        parse_images_payload(data.get("images"))
            .map_err(|msg| RequestError::new(StatusCode::BAD_REQUEST, "invalid_images", msg))?
    } else {
        let (single, sticker) = parse_image_payload(data, !legacy)
            .map_err(|msg| RequestError::new(StatusCode::BAD_REQUEST, "invalid_image", msg))?;
        as_sticker = sticker;
        single.into_iter().collect()
    };

    if message.is_empty() && images.is_empty() {
        return Err(RequestError::new(
            StatusCode::BAD_REQUEST,
            "content_required",
            "`message`, `image`, or `images` is required",
        ));
    }

    Ok((
        SendJob::new(
            request_id.to_owned(),
            room_name,
            room_id,
            message,
            as_sticker,
            images,
        ),
        deprecated_direct,
    ))
}

fn check_unknown_fields(data: &Map<String, Value>, target_field: &str) -> Result<(), RequestError> {
    let mut unknown: Vec<&str> = data
        .keys()
        .map(String::as_str)
        .filter(|k| *k != target_field && !COMMON_FIELDS.contains(k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(RequestError::new(
            StatusCode::BAD_REQUEST,
            "unknown_field",
            format!("unknown field(s): {}", unknown.join(", ")),
        ));
    }
    Ok(())
}

fn require_room_id(value: Option<&Value>) -> Result<i64, RequestError> {
    match value {
        Some(Value::Number(n)) => n.as_i64().ok_or_else(|| {
            RequestError::new(
                StatusCode::BAD_REQUEST,
                "invalid_room_id",
                "`room_id` must be an integer",
            )
        }),
        _ => Err(RequestError::new(
            StatusCode::BAD_REQUEST,
            "invalid_room_id",
            "`room_id` must be an integer",
        )),
    }
}

fn authorize(
    headers: &HeaderMap,
    expected_token: &str,
    optional: bool,
    request_id: Option<&str>,
    legacy: bool,
) -> Result<(), Response> {
    if optional && expected_token.is_empty() {
        return Ok(());
    }
    let authorized = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split_once(' '))
        .is_some_and(|(scheme, supplied)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !supplied.is_empty()
                && bool::from(supplied.trim().as_bytes().ct_eq(expected_token.as_bytes()))
        });
    if authorized {
        return Ok(());
    }

    let mut extra = HeaderMap::new();
    extra.insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    Err(api_error_response(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "valid Bearer token required",
        request_id,
        legacy,
        Some(extra),
    ))
}

fn error_code(status: u16, detail: &str) -> &'static str {
    match status {
        404 => "room_not_found",
        409 => "idempotency_conflict",
        503 => {
            if detail.contains("queue") {
                "queue_unavailable"
            } else {
                "client_not_ready"
            }
        }
        504 => {
            if detail.contains("outcome unknown") {
                "outcome_unknown"
            } else {
                "queue_timeout"
            }
        }
        _ => "send_failed",
    }
}

fn api_error_response(
    status: StatusCode,
    code: &str,
    message: &str,
    request_id: Option<&str>,
    legacy: bool,
    extra_headers: Option<HeaderMap>,
) -> Response {
    let body = if legacy {
        json!({ "error": message })
    } else {
        let mut obj = Map::new();
        obj.insert("status".to_owned(), json!("error"));
        obj.insert(
            "error".to_owned(),
            json!({
                "code": code,
                "message": message,
            }),
        );
        if let Some(req_id) = request_id {
            obj.insert("request_id".to_owned(), json!(req_id));
        }
        Value::Object(obj)
    };
    json_response(status, &body, extra_headers)
}

fn json_response(status: StatusCode, value: &Value, extra_headers: Option<HeaderMap>) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut headers = extra_headers.unwrap_or_default();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    (status, headers, body).into_response()
}
