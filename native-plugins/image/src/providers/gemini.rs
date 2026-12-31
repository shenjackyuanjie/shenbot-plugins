//! Google Gemini generateContent：单次生图或带参考图改图。
use super::{Call, Parsed, ProviderError, image_mime, validate_references};
use crate::config::{GEMINI_MODELS, gemini_root};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// 生成和预览校验共用同一套能力规则；auto 和历史未设置的字段不下发。
pub fn generation_config(
    model: &str,
    params: &BTreeMap<String, String>,
) -> Result<Value, &'static str> {
    if !GEMINI_MODELS.contains(&model) {
        return Err("Gemini 图片模型不受支持。");
    }
    let get = |key: &str| params.get(key).map(String::as_str).unwrap_or("auto");
    let mut generation = json!({"responseModalities":["IMAGE"]});
    let size = get("size");
    if size != "auto" {
        generation["imageConfig"]["aspectRatio"] = json!(
            aspect_ratio(size)
                .ok_or("Gemini 仅按比例生成，请用 auto 或常用比例，例如 1536x1024（3:2）。")?
        );
    }
    let res = get("resolution");
    let thinking = get("thinking");
    let supported_res = match res {
        "auto" => true,
        "512" => model == "gemini-3.1-flash-image",
        "1K" => model != "gemini-2.5-flash-image",
        "2K" | "4K" => !matches!(
            model,
            "gemini-3.1-flash-lite-image" | "gemini-2.5-flash-image"
        ),
        "8K" => model == "gemini-nano-banana-3",
        _ => false,
    };
    if !supported_res {
        return Err("当前 Gemini 模型不支持该分辨率。请检查 --res，8K 仅限 Nano Banana 3。");
    }
    let supported_thinking = match thinking {
        "auto" => true,
        "minimal" | "high" => !matches!(model, "gemini-3-pro-image" | "gemini-2.5-flash-image"),
        "medium" => matches!(model, "gemini-nano-banana-3" | "gemini-nano-banana-2.1"),
        _ => false,
    };
    if !supported_thinking {
        return Err(
            "当前 Gemini 模型不支持该思考档位。请检查 --thinking，或单独使用 --res 调整分辨率。",
        );
    }
    if res != "auto" {
        generation["imageConfig"]["imageSize"] = json!(res);
    }
    if thinking != "auto" {
        generation["thinkingConfig"] = json!({"thinkingLevel":thinking.to_ascii_uppercase()});
    }
    Ok(generation)
}

pub fn aspect_ratio(size: &str) -> Option<&'static str> {
    let (w, h) = size.split_once('x')?;
    let (w, h) = (w.parse::<u64>().ok()?, h.parse::<u64>().ok()?);
    if !(512..=2048).contains(&w) || !(512..=2048).contains(&h) {
        return None;
    }
    [
        (1, 1, "1:1"),
        (2, 3, "2:3"),
        (3, 2, "3:2"),
        (3, 4, "3:4"),
        (4, 3, "4:3"),
        (4, 5, "4:5"),
        (5, 4, "5:4"),
        (9, 16, "9:16"),
        (16, 9, "16:9"),
        (21, 9, "21:9"),
    ]
    .into_iter()
    .find(|(x, y, _)| w * y == h * x)
    .map(|(_, _, ratio)| ratio)
}

pub fn call(
    prompt: &str,
    key: &str,
    model: &str,
    images: &[Vec<u8>],
    params: &BTreeMap<String, String>,
    proxy: &str,
) -> Result<Call, ProviderError> {
    if prompt.trim().is_empty() || key.trim().is_empty() {
        return Err(ProviderError::simple("INVALID_CREDENTIAL"));
    }
    let generation = generation_config(model, params)
        .map_err(|_| ProviderError::simple("INVALID_GEMINI_CONFIGURATION"))?;
    let root = gemini_root(
        params
            .get("resolution")
            .map(String::as_str)
            .unwrap_or("auto"),
    );
    let url = format!("{root}/models/{model}:generateContent");
    let (hashes, pictures) = validate_references(images)?;
    let mut parts = vec![json!({"text": prompt})];
    for pic in &pictures {
        parts.push(json!({"inlineData": {
            "mimeType": pic.media_type, "data": STANDARD.encode(&pic.data),
        }}));
    }
    let archive_payload = json!({
        "api_endpoint": url, "prompt": prompt, "reference_sha256": hashes,
        "generationConfig": generation,
    });
    Ok(Call {
        provider: "gemini".into(),
        stage: "generate".into(),
        model: model.into(),
        url,
        headers: vec![("x-goog-api-key".into(), key.trim().into())],
        payload: json!({"contents":[{"role":"user", "parts":parts}], "generationConfig":generation}),
        archive_payload,
        timeout_secs: super::IMAGE_TIMEOUT_SECS,
        proxy: (!proxy.is_empty()).then(|| proxy.to_owned()),
        files: Vec::new(),
    })
}

pub fn parse(body: &Value, model: &str) -> Result<Parsed, ProviderError> {
    if body
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
        .is_some()
    {
        return Err(ProviderError::simple("CONTENT_REJECTED"));
    }
    let invalid = || ProviderError::simple("INVALID_IMAGE_DATA");
    let candidates = body["candidates"].as_array().ok_or_else(invalid)?;
    let [candidate] = candidates.as_slice() else {
        return Err(ProviderError::simple("EXPECTED_ONE_IMAGE"));
    };
    match candidate["finishReason"].as_str() {
        Some("STOP") => {}
        Some(
            "SAFETY"
            | "IMAGE_SAFETY"
            | "PROHIBITED_CONTENT"
            | "IMAGE_PROHIBITED_CONTENT"
            | "BLOCKLIST"
            | "SPII"
            | "RECITATION"
            | "IMAGE_RECITATION",
        ) => return Err(ProviderError::simple("CONTENT_REJECTED")),
        _ => return Err(invalid()),
    }
    let mut outputs = candidate["content"]["parts"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|part| part["thought"] != true)
        .filter_map(|part| part.get("inlineData"));
    let output = outputs.next().ok_or_else(invalid)?;
    if outputs.next().is_some() {
        return Err(ProviderError::simple("EXPECTED_ONE_IMAGE"));
    }
    let encoded = output["data"]
        .as_str()
        .filter(|s| s.len() <= 70 * 1024 * 1024)
        .ok_or_else(invalid)?;
    let data = STANDARD.decode(encoded).map_err(|_| invalid())?;
    let mime = image_mime(&data).ok_or_else(invalid)?;
    if data.len() > 50 * 1024 * 1024 || output["mimeType"] != mime {
        return Err(invalid());
    }
    let digest = hex::encode(Sha256::digest(&data));
    Ok(Parsed {
        value: json!({
            "requested_model":model, "reported_model": body["modelVersion"], "image_sha256":digest,
            "response": {"responseId":body["responseId"], "finishReason":"STOP", "mimeType":mime},
        }),
        images: vec![("original".into(), data)],
    })
}
