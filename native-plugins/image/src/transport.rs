//! 受限 HTTP 传输层：固定官方端点白名单、禁重定向、无重试、限长读取与脱敏错误分类。

use std::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use reqwest::{
    Client, Proxy,
    header::{HeaderMap, HeaderName, HeaderValue},
    multipart::{Form, Part},
    redirect::Policy,
};
use serde_json::Value;
use thiserror::Error;

pub const DEEPSEEK_CHAT_URL: &str = "https://api.deepseek.com/v1/chat/completions";
pub const OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
pub const OPENAI_IMAGE_GENERATIONS_URL: &str = "https://api.openai.com/v1/images/generations";
pub const OPENAI_IMAGE_EDITS_URL: &str = "https://api.openai.com/v1/images/edits";
pub const CODEX_IMAGE_GENERATIONS_URL: &str =
    "https://chatgpt.com/backend-api/codex/images/generations";
pub const CODEX_IMAGE_EDITS_URL: &str = "https://chatgpt.com/backend-api/codex/images/edits";

#[derive(Debug, Error)]
#[error("{code}")]
pub struct TransportError {
    pub code: &'static str,
}

impl TransportError {
    pub fn new(code: &'static str) -> Self {
        Self { code }
    }
}

#[derive(Clone)]
pub struct HttpResult {
    pub status: u16,
    pub body: Option<Value>,
    pub raw: Vec<u8>,
    pub request_id: Option<String>,
}

impl fmt::Debug for HttpResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResult")
            .field("status", &self.status)
            .field("raw_len", &self.raw.len())
            .field("request_id", &self.request_id)
            .finish()
    }
}

#[derive(Clone)]
pub struct MultipartFile {
    pub field: &'static str,
    pub filename: String,
    pub mime: String,
    pub data: Vec<u8>,
}

fn is_gemini_endpoint(url: &str) -> bool {
    let Some(path) = url.strip_suffix(":generateContent") else {
        return false;
    };
    if let Some(model) = path
        .strip_prefix(crate::config::GEMINI_BETA_ROOT)
        .and_then(|s| s.strip_prefix("/models/"))
    {
        return model == "gemini-nano-banana-3";
    }
    path.strip_prefix(crate::config::GEMINI_ROOT)
        .and_then(|s| s.strip_prefix("/models/"))
        .is_some_and(|model| crate::config::GEMINI_MODELS.contains(&model))
}

pub fn is_allowed_endpoint(url: &str) -> bool {
    is_gemini_endpoint(url)
        || matches!(
            url,
            DEEPSEEK_CHAT_URL
                | OPENAI_RESPONSES_URL
                | OPENAI_IMAGE_GENERATIONS_URL
                | OPENAI_IMAGE_EDITS_URL
                | CODEX_IMAGE_GENERATIONS_URL
                | CODEX_IMAGE_EDITS_URL
        )
}

#[allow(clippy::too_many_arguments)]
pub async fn post_request(
    url: &str,
    headers: &[(String, String)],
    payload: &Value,
    files: &[MultipartFile],
    timeout_secs: u64,
    maximum_bytes: usize,
    stopped: &AtomicBool,
    proxy: Option<&str>,
) -> Result<HttpResult, TransportError> {
    if stopped.load(Ordering::Acquire) {
        return Err(TransportError::new("CANCELLED_BEFORE_DISPATCH"));
    }
    if !is_allowed_endpoint(url) {
        return Err(TransportError::new("INVALID_API_URL"));
    }
    let gemini = is_gemini_endpoint(url);
    let mut authenticated = false;
    for (name, value) in headers {
        let bearer = name.eq_ignore_ascii_case("authorization");
        let google = name.eq_ignore_ascii_case("x-goog-api-key");
        if !bearer && !google {
            continue;
        }
        let valid = if gemini {
            google && !value.trim().is_empty()
        } else {
            bearer
                && value
                    .strip_prefix("Bearer ")
                    .is_some_and(|s| !s.trim().is_empty())
        };
        if !valid || authenticated {
            return Err(TransportError::new("INVALID_CREDENTIAL"));
        }
        authenticated = true;
    }
    if !authenticated {
        return Err(TransportError::new("INVALID_CREDENTIAL"));
    }

    let mut header_map = HeaderMap::new();
    for (k, v) in headers {
        if !files.is_empty() && k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| TransportError::new("INVALID_HTTP_CLIENT"))?;
        let mut value =
            HeaderValue::from_str(v).map_err(|_| TransportError::new("INVALID_CREDENTIAL"))?;
        if k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("x-goog-api-key") {
            value.set_sensitive(true);
        }
        header_map.insert(name, value);
    }

    let mut builder = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(timeout_secs));
    if let Some(proxy_url) = proxy.filter(|p| !p.trim().is_empty()) {
        let p = Proxy::all(proxy_url).map_err(|_| TransportError::new("INVALID_HTTP_CLIENT"))?;
        builder = builder.proxy(p);
    }
    let client = builder
        .build()
        .map_err(|_| TransportError::new("INVALID_HTTP_CLIENT"))?;

    let mut req = client.post(url).headers(header_map);
    if files.is_empty() {
        req = req.json(payload);
    } else {
        let mut form = Form::new();
        if let Some(obj) = payload.as_object() {
            for (k, v) in obj {
                let text = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    Value::Null => continue,
                    other => other.to_string(),
                };
                form = form.text(k.clone(), text);
            }
        }
        for file in files {
            let part = Part::bytes(file.data.clone())
                .file_name(file.filename.clone())
                .mime_str(&file.mime)
                .map_err(|_| TransportError::new("INVALID_REFERENCE"))?;
            form = form.part(file.field, part);
        }
        req = req.multipart(form);
    }

    let mut resp = req.send().await.map_err(|err| {
        if err.is_timeout() {
            TransportError::new("TIMEOUT_UNCERTAIN")
        } else {
            TransportError::new("NETWORK_UNCERTAIN")
        }
    })?;

    let status = resp.status().as_u16();
    let request_id = resp
        .headers()
        .get("x-request-id")
        .or_else(|| resp.headers().get("openai-request-id"))
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.chars()
                .filter(|c| !c.is_control())
                .take(160)
                .collect::<String>()
        });

    let mut raw = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        if err.is_timeout() {
            TransportError::new("TIMEOUT_UNCERTAIN")
        } else {
            TransportError::new("NETWORK_UNCERTAIN")
        }
    })? {
        if raw.len() + chunk.len() > maximum_bytes {
            return Err(TransportError::new("RESPONSE_TOO_LARGE"));
        }
        raw.extend_from_slice(&chunk);
    }

    let body = serde_json::from_slice::<Value>(&raw)
        .ok()
        .filter(|v| v.is_object());

    Ok(HttpResult {
        status,
        body,
        raw,
        request_id,
    })
}
