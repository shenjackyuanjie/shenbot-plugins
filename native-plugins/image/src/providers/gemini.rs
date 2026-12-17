//! Google Gemini generateContent：单次生图或带参考图改图。
use super::{Call, Parsed, ProviderError, image_mime, validate_references};
use crate::config::{GEMINI_MODELS, GEMINI_ROOT};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub fn endpoint(model: &str) -> Option<String> {
    GEMINI_MODELS
        .contains(&model)
        .then(|| format!("{GEMINI_ROOT}/models/{model}:generateContent"))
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
    size: &str,
    proxy: &str,
) -> Result<Call, ProviderError> {
    if prompt.trim().is_empty() || key.trim().is_empty() {
        return Err(ProviderError::simple("INVALID_CREDENTIAL"));
    }
    let url = endpoint(model).ok_or_else(|| ProviderError::simple("INVALID_API_URL"))?;
    let (hashes, pictures) = validate_references(images)?;
    let mut generation = json!({"responseModalities": ["IMAGE"]});
    if size != "auto" {
        let ratio =
            aspect_ratio(size).ok_or_else(|| ProviderError::simple("INVALID_IMAGE_SIZE"))?;
        generation["imageConfig"] = json!({"aspectRatio": ratio});
    }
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
        timeout_secs: 300,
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
