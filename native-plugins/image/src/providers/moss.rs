//! MOSS 纯文生图：生成结果中的临时链接仅在下载期间有效，不进入归档。

use std::{collections::BTreeMap, io::Cursor};

use image::{ImageFormat, ImageReader};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Call, Parsed, ProviderError};
use crate::transport::{
    HttpResult, MOSS_IMAGE_GENERATIONS_URL, TransportError, download_moss_image,
};

pub const MAX_PROMPT: usize = 4000;
pub const DEFAULT_SIZE: &str = "1024x1024";
pub const NO_REFERENCES: &str = "MOSS 仅支持文字生图，不支持参考图。";

fn valid_dimensions(w: u32, h: u32) -> bool {
    [w, h]
        .iter()
        .all(|n| (256..=2048).contains(n) && n % 16 == 0)
        && w * h <= 2_097_152
}

pub fn size(params: &BTreeMap<String, String>) -> Result<&str, &'static str> {
    if params.keys().any(|key| key != "size") {
        return Err("MOSS 只支持 --size 宽x高，不支持其他生图参数。");
    }
    let size = params
        .get("size")
        .map(String::as_str)
        .unwrap_or(DEFAULT_SIZE);
    if let Some((w, h)) = size.split_once('x')
        && let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>())
        && valid_dimensions(w, h)
        && format!("{w}x{h}") == size
    {
        return Ok(size);
    }
    Err("MOSS 尺寸需为宽x高，每边 256–2048 且为 16 的倍数，总像素不超过 2097152。")
}

pub fn payload(
    prompt: &str,
    model: &str,
    params: &BTreeMap<String, String>,
) -> Result<Value, &'static str> {
    if prompt.trim().is_empty() || prompt.chars().count() > MAX_PROMPT {
        return Err("MOSS 提示词需为 1–4000 字，请缩短描述或使用 direct。");
    }
    Ok(json!({
        "model": model, "prompt": prompt, "size": size(params)?,
        "n": 1, "response_format": "url", "prompt_enhance": false,
    }))
}

pub fn call(
    prompt: &str,
    key: &str,
    model: &str,
    images: &[Vec<u8>],
    params: &BTreeMap<String, String>,
) -> Result<Call, ProviderError> {
    let invalid = || ProviderError::simple("INVALID_MOSS_CONFIGURATION");
    if key.trim().is_empty() || model.trim().is_empty() || !images.is_empty() {
        return Err(invalid());
    }
    let payload = payload(prompt, model, params).map_err(|_| invalid())?;
    Ok(Call {
        provider: "moss".into(),
        stage: "generate".into(),
        model: model.into(),
        url: MOSS_IMAGE_GENERATIONS_URL.into(),
        archive_payload: json!({
            "api_endpoint": MOSS_IMAGE_GENERATIONS_URL, "prompt": prompt,
            "reference_sha256": [], "body": payload,
        }),
        payload,
        headers: vec![("Authorization".into(), format!("Bearer {}", key.trim()))],
        timeout_secs: super::IMAGE_TIMEOUT_SECS,
        proxy: None,
        files: Vec::new(),
    })
}

pub(super) async fn download_result(result: HttpResult) -> Result<HttpResult, TransportError> {
    // 只把生成的状态和图片交给上层；错误体、usage 及响应头也可能回显密钥或签名。
    let rejected = result
        .body
        .as_ref()
        .and_then(|body| body.pointer("/error/code").or_else(|| body.get("code")))
        .and_then(Value::as_str)
        .is_some_and(super::is_content_rejection);
    let raw = if result.status == 200 && !rejected {
        let link = result
            .body
            .as_ref()
            .and_then(|body| body["data"].as_array())
            .filter(|items| items.len() == 1)
            .and_then(|items| items[0]["url"].as_str())
            .ok_or_else(|| TransportError::new("MOSS_DOWNLOAD_FAILED"))?;
        download_moss_image(link).await?
    } else {
        Vec::new()
    };
    Ok(HttpResult {
        status: result.status,
        body: rejected.then(|| json!({"rejected":true})),
        raw,
        request_id: None,
    })
}

pub(super) fn parse(result: &HttpResult, model: &str) -> Result<Parsed, ProviderError> {
    let failed = |code| ProviderError {
        http_status: Some(result.status),
        ..ProviderError::simple(code)
    };
    if result
        .body
        .as_ref()
        .is_some_and(|body| body["rejected"] == true)
    {
        return Err(failed("CONTENT_REJECTED"));
    }
    if result.status != 200 {
        return Err(failed("UPSTREAM_HTTP_ERROR"));
    }
    let data = &result.raw;
    let reader = ImageReader::with_format(Cursor::new(data), ImageFormat::Png);
    if !reader
        .into_dimensions()
        .is_ok_and(|(w, h)| valid_dimensions(w, h))
        || image::load_from_memory_with_format(data, ImageFormat::Png).is_err()
    {
        return Err(failed("MOSS_DOWNLOAD_FAILED"));
    }
    let digest = hex::encode(Sha256::digest(data));
    Ok(Parsed {
        value: json!({"requested_model": model, "image_sha256": digest}),
        images: vec![("original".into(), data.clone())],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn signed_link_and_bad_png_never_become_archived_results() {
        let response = |status| HttpResult {
            status,
            body: Some(
                json!({"data":[{"url":"https://127.0.0.1/file?sig=private"}],"usage":{"msg":"private"}}),
            ),
            raw: b"private".to_vec(),
            request_id: Some("private".into()),
        };
        let failed = download_result(response(200)).await.unwrap_err();
        assert_eq!(failed.code, "MOSS_DOWNLOAD_FAILED");
        assert!(!format!("{failed:?}").contains("private"));
        let mut denied = response(403);
        denied.body =
            Some(json!({"error":{"code":"safety_guardrail_blocked","message":"private"}}));
        let safe = download_result(denied).await.unwrap();
        assert!(matches!(parse(&safe, "test"),Err(error) if error.code == "CONTENT_REJECTED"));
        assert!(!safe.body.unwrap().to_string().contains("private"));
        let mut result = download_result(response(401)).await.unwrap();
        assert!(result.body.is_none() && result.request_id.is_none() && result.raw.is_empty());
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(256, 256)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        result.status = 200;
        result.raw = png.into_inner();
        let parsed = parse(&result, "test").unwrap();
        assert_eq!(parsed.images[0].1, result.raw);
        result.raw.truncate(result.raw.len() / 2);
        assert!(parse(&result, "test").is_err());
    }
}
