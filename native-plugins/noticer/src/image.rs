//! 图片 base64 / data URL 解析、魔数 MIME 校验与多图限制。

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value};

use crate::{MAX_IMAGE_COUNT, MAX_IMAGE_SIZE, MAX_TOTAL_IMAGE_SIZE};

const ALLOWED_IMAGE_TYPES_LIST: &str = "image/gif, image/jpeg, image/jpg, image/png, image/webp";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePayload {
    pub data: Vec<u8>,
    pub mime: String,
}

pub fn normalize_image_type(value: Option<&Value>) -> String {
    let Some(Value::String(raw)) = value else {
        return "image/png".to_owned();
    };
    normalize_image_type_str(raw)
}

fn normalize_image_type_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "image/png".to_owned();
    }
    let lowered = trimmed.to_ascii_lowercase();
    if lowered == "image/jpg" {
        "image/jpeg".to_owned()
    } else {
        lowered
    }
}

fn is_allowed_normalized_type(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

pub fn parse_bool(value: Option<&Value>, default: bool) -> bool {
    match value {
        None | Some(Value::Null) => default,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let lowered = s.trim().to_ascii_lowercase();
            match lowered.as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" | "" => false,
                _ => true,
            }
        }
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(obj)) => !obj.is_empty(),
    }
}

pub fn detect_image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// 匹配 `^data:(image/[a-zA-Z0-9.+-]+);base64,(.*)$`（大小写不敏感，允许换行）。
fn split_data_image_url(input: &str) -> Option<(&str, &str)> {
    let prefix = input.get(..5)?;
    if !prefix.eq_ignore_ascii_case("data:") {
        return None;
    }
    let after_data = &input[5..];
    let semi = after_data.find(';')?;
    let mime = &after_data[..semi];
    let mime_prefix = mime.get(..6)?;
    if !mime_prefix.eq_ignore_ascii_case("image/") {
        return None;
    }
    let subtype = &mime[6..];
    if subtype.is_empty()
        || !subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
    {
        return None;
    }
    let rest = &after_data[semi + 1..];
    let marker = rest.get(..7)?;
    if !marker.eq_ignore_ascii_case("base64,") {
        return None;
    }
    Some((mime, &rest[7..]))
}

pub fn decode_base64_image(
    raw_image: &str,
    fallback_type: Option<&Value>,
) -> Result<ImagePayload, String> {
    let mut file_type = normalize_image_type(fallback_type);
    let trimmed = raw_image.trim();
    let image_slice = if let Some((mime, payload)) = split_data_image_url(trimmed) {
        file_type = normalize_image_type_str(mime);
        payload.trim()
    } else {
        trimmed
    };

    if !is_allowed_normalized_type(&file_type) {
        return Err(format!(
            "`image_type` must be one of: {ALLOWED_IMAGE_TYPES_LIST}"
        ));
    }

    let cleaned: String = image_slice.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|err| format!("invalid image base64: {err}"))?;

    if bytes.is_empty() {
        return Err("image is empty".to_owned());
    }
    if bytes.len() > MAX_IMAGE_SIZE {
        return Err(format!("image too large (max {MAX_IMAGE_SIZE} bytes)"));
    }
    let Some(detected_type) = detect_image_type(&bytes) else {
        return Err("unsupported or malformed image data".to_owned());
    };
    if detected_type != file_type {
        return Err(format!(
            "image MIME mismatch: declared {file_type}, detected {detected_type}"
        ));
    }
    Ok(ImagePayload {
        data: bytes,
        mime: file_type,
    })
}

fn is_json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn first_truthy<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().copied().flatten().find(|v| is_json_truthy(v))
}

pub fn parse_image_payload(
    data: &Map<String, Value>,
    strict: bool,
) -> Result<(Option<ImagePayload>, bool), String> {
    let image_payload = data.get("image").filter(|v| !v.is_null());
    let top_level_base64 = data.get("image_base64").filter(|v| !v.is_null());
    let mut file_type = data.get("image_type");
    let raw_as_sticker = data.get("as_sticker");

    if strict && raw_as_sticker.is_some_and(|v| !v.is_null() && !v.is_boolean()) {
        return Err("`as_sticker` must be a boolean".to_owned());
    }
    let mut as_sticker = parse_bool(raw_as_sticker, false);

    if image_payload.is_none() && top_level_base64.is_none() {
        return Ok((None, as_sticker));
    }

    let base64_payload = if let Some(Value::Object(obj)) = image_payload {
        file_type = first_truthy(&[
            obj.get("type"),
            obj.get("mime"),
            obj.get("file_type"),
            file_type,
        ]);
        let nested_as_sticker = obj.get("as_sticker");
        if strict && nested_as_sticker.is_some_and(|v| !v.is_null() && !v.is_boolean()) {
            return Err("`image.as_sticker` must be a boolean".to_owned());
        }
        as_sticker = parse_bool(nested_as_sticker, as_sticker);
        first_truthy(&[obj.get("base64"), obj.get("data"), obj.get("content")])
    } else {
        image_payload.or(top_level_base64)
    };

    let Some(Value::String(raw_str)) = base64_payload else {
        return Err(
            "`image` must be a base64/data-url string or an object with `base64`".to_owned(),
        );
    };
    if raw_str.trim().is_empty() {
        return Err(
            "`image` must be a base64/data-url string or an object with `base64`".to_owned(),
        );
    }

    let decoded = decode_base64_image(raw_str, file_type)?;
    Ok((Some(decoded), as_sticker))
}

pub fn parse_images_payload(value: Option<&Value>) -> Result<Vec<ImagePayload>, String> {
    let Some(Value::Array(items)) = value else {
        return Err("`images` must be an array".to_owned());
    };
    if items.is_empty() {
        return Err("`images` must contain at least one image".to_owned());
    }
    if items.len() > MAX_IMAGE_COUNT {
        return Err(format!("too many images (max {MAX_IMAGE_COUNT})"));
    }

    let default_mime = Value::String("image/png".to_owned());
    let mut images = Vec::with_capacity(items.len());
    let mut total_size = 0usize;

    for (index, item) in items.iter().enumerate() {
        let (base64_payload, file_type) = match item {
            Value::String(_) => (Some(item), Some(&default_mime)),
            Value::Object(obj) => {
                let mut unknown: Vec<&str> = obj
                    .keys()
                    .map(String::as_str)
                    .filter(|k| !matches!(*k, "base64" | "type"))
                    .collect();
                if !unknown.is_empty() {
                    unknown.sort_unstable();
                    return Err(format!(
                        "images[{index}] has unknown field(s): {}",
                        unknown.join(", ")
                    ));
                }
                (obj.get("base64"), obj.get("type").or(Some(&default_mime)))
            }
            _ => {
                return Err(format!(
                    "images[{index}] must be a data-url string or an object with `base64`"
                ));
            }
        };

        let Some(Value::String(raw_str)) = base64_payload else {
            return Err(format!("images[{index}].base64 must be a non-empty string"));
        };
        if raw_str.trim().is_empty() {
            return Err(format!("images[{index}].base64 must be a non-empty string"));
        }

        let payload = decode_base64_image(raw_str, file_type)
            .map_err(|err| format!("images[{index}]: {err}"))?;
        total_size += payload.data.len();
        if total_size > MAX_TOTAL_IMAGE_SIZE {
            return Err(format!(
                "images total too large (max {MAX_TOTAL_IMAGE_SIZE} bytes)"
            ));
        }
        images.push(payload);
    }

    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    const JPEG_BYTES: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF";

    #[test]
    fn validates_data_url_mime_mismatch_and_multi_images() {
        let png_b64 = STANDARD.encode(PNG_BYTES);
        let jpg_b64 = STANDARD.encode(JPEG_BYTES);

        // data URL + MIME 检测通过
        let data_url = format!("data:image/jpg;base64,{jpg_b64}");
        let decoded = decode_base64_image(&data_url, None).unwrap();
        assert_eq!(decoded.mime, "image/jpeg");
        assert_eq!(decoded.data, JPEG_BYTES);

        // 声明类型与魔数不符应拒绝
        let err = decode_base64_image(&png_b64, Some(&json!("image/jpeg"))).unwrap_err();
        assert!(err.contains("image MIME mismatch"));

        // 多图数组校验未知字段与上限
        let bad_multi = json!([{"base64": png_b64, "as_sticker": true}]);
        let err = parse_images_payload(Some(&bad_multi)).unwrap_err();
        assert!(err.contains("unknown field(s): as_sticker"));

        let too_many = Value::Array(vec![json!(format!("data:image/png;base64,{png_b64}")); 10]);
        let err = parse_images_payload(Some(&too_many)).unwrap_err();
        assert!(err.contains("too many images"));
    }
}
