//! 把已知上游错误整理为中文说明；只展示，不改变停止或手动重试规则。

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::providers::ProviderError;

const QUOTA_HINT: (&str, &str) = (
    "上游余额或用量额度不足",
    "请检查对应账号的余额或额度；订阅额度可用 /codex check 查看。",
);

fn code_hint(code: &str) -> Option<(&'static str, &'static str)> {
    match code {
        "insufficient_quota" => Some(QUOTA_HINT),
        "moderation_blocked" => Some((
            "上游内容审核未通过",
            "请调整描述或参考图后再试；管理员可用 retry 重试。",
        )),
        "credit_balance_exhausted" => Some(("账户预付余额已用完", "请充值后再试。")),
        "organization_spend_limit_exceeded" => {
            Some(("已达到组织支出上限", "请在控制台调高组织支出上限后再试。"))
        }
        "project_spend_limit_exceeded" => {
            Some(("已达到项目支出上限", "请在控制台调高项目支出上限后再试。"))
        }
        "organization_usage_limit_exceeded" => {
            Some(("已达到组织用量上限", "请在控制台检查或申请提高用量上限。"))
        }
        "slow_down" => Some(("请求太快了", "稍等一会再试。")),
        "server_is_overloaded" => Some(("上游模型当前过载", "稍等一会再重试。")),
        "invalid_api_key" => type_hint("authentication_error"),
        "missing_scope" => Some((
            "该 Key 没有当前接口权限",
            "请确认文本审核 Key 和生图 Key 各自配置正确。",
        )),
        "model_not_found" => http_hint(404),
        "unsupported_country_region_territory" => Some((
            "当前所在地区不受上游支持",
            "请检查上游支持地区和账号访问条件。",
        )),
        "server_error" => type_hint("server_error"),
        "rate_limit_exceeded" => type_hint("rate_limit_error"),
        "invalid_prompt" => Some(("上游无法接受当前描述", "请调整描述后再试。")),
        "invalid_image" | "image_parse_error" => local_hint("INVALID_REFERENCE"),
        "invalid_image_format" => Some(("参考图格式无效", "请转换为支持的格式后再试。")),
        "invalid_base64_image" => Some(("参考图编码无效", "请重新发送图片。")),
        "invalid_image_url" => Some(("参考图地址无效", "请重新发送可访问的图片。")),
        "image_too_large" => Some(("参考图尺寸太大了", "请缩小图片尺寸后再试。")),
        "image_too_small" => Some(("参考图尺寸太小了", "请换一张更清晰的图片。")),
        "image_content_policy_violation" => Some(("参考图未通过上游审核", "请调整参考图后再试。")),
        "invalid_image_mode" => Some(("参考图色彩模式不支持", "请转换图片色彩模式后再试。")),
        "image_file_too_large" => local_hint("REFERENCE_TOO_LARGE"),
        "unsupported_image_media_type" => Some(("参考图类型不支持", "请检查图片格式与后缀。")),
        "empty_image_file" => Some(("参考图是空的", "请重新发送有效图片。")),
        "failed_to_download_image" => Some(("上游无法下载参考图", "请重新发送图片后再试。")),
        "image_file_not_found" => Some(("上游找不到参考图", "请重新发送图片后再试。")),
        _ => None,
    }
}

fn type_hint(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "image_generation_user_error" => Some((
            "上游无法按当前输入生成图片",
            "请根据提示调整描述或参考图后再试。",
        )),
        "invalid_request_error" => Some(("请求参数或输入有误", "请检查参数、描述和参考图后再试。")),
        "authentication_error" => Some((
            "身份认证失败",
            "请检查凭据：订阅模式在 DSH 刷新登录，API 模式检查对应的 API Key。",
        )),
        "permission_error" => Some(("当前账号没有访问权限", "请检查账号、模型权限和所在地区。")),
        "insufficient_quota" => Some(QUOTA_HINT),
        "rate_limit_error" => Some(("请求频率受限", "稍等一会再试。")),
        "server_error" => Some(("上游服务出错了", "稍等一会再重试。")),
        "service_unavailable_error" => Some(("上游服务暂时不可用", "稍等一会再试。")),
        _ => None,
    }
}

fn http_hint(status: u16) -> Option<(&'static str, &'static str)> {
    match status {
        400 => type_hint("invalid_request_error"),
        401 => type_hint("authentication_error"),
        403 => type_hint("permission_error"),
        404 => Some((
            "找不到对应的模型或资源",
            "请检查配置中的模型名称和接口地址。",
        )),
        408 => Some(("上游请求超时", "可以先查看任务记录确认状态。")),
        409 => Some(("上游资源状态冲突", "请稍后查看任务记录再试。")),
        413 => Some(("请求内容太大了", "请减少参考图数量或压缩图片后再试。")),
        415 => Some(("不支持该图片格式", "请更换图片格式后再试。")),
        422 => Some(("上游无法处理当前输入", "请检查参数和参考图后再试。")),
        429 => Some(("请求频率或额度受限", "请检查限流、余额或额度后再试。")),
        500 => type_hint("server_error"),
        502 => Some(("上游网关出错", "稍等一会再试。")),
        503 => type_hint("service_unavailable_error"),
        504 => Some(("上游网关超时", "可以先查看任务记录确认状态。")),
        _ => None,
    }
}

fn local_hint(code: &str) -> Option<(&'static str, &'static str)> {
    match code {
        "MOSS_DOWNLOAD_FAILED" => Some((
            "MOSS 已响应，但未能安全取得 PNG 原图",
            "本次可能已计费，不会自动重新生成。",
        )),
        "INVALID_MOSS_CONFIGURATION" => Some((
            "MOSS 仅支持纯文字生图",
            "请检查 moss_api_key、模型、尺寸及提示词长度。",
        )),
        "GEMINI_AUTH" => Some((
            "Gemini 认证或访问权限不足",
            "请检查 gemini_api_key、项目权限和可用地区。",
        )),
        "GEMINI_QUOTA" => Some((
            "Gemini 额度不足或请求过快",
            "请检查 Google AI Studio 中的额度和限流。",
        )),
        "CONTENT_REJECTED" => code_hint("moderation_blocked"),
        "AUTH_EXPIRED" => type_hint("authentication_error"),
        "ACCESS_REFUSED" => type_hint("permission_error"),
        "RATE_LIMITED" => http_hint(429),
        "TIMEOUT_UNCERTAIN" => Some(("请求超时", "请查看任务记录确认结果。")),
        "NETWORK_UNCERTAIN" => Some(("网络连接中断", "请查看任务记录确认结果。")),
        "CANCELLED_BEFORE_DISPATCH" => Some(("请求已取消", "任务已停止。")),
        "INVALID_JSON" => Some(("上游返回内容无法解析", "请查看任务记录确认结果。")),
        "INVALID_REWRITE" => Some(("润色结果格式异常", "请重新发起任务。")),
        "INVALID_IMAGE_DATA" => Some(("上游返回的图片数据无法解析", "请查看任务记录或重新发起。")),
        "INVALID_PNG" => Some(("上游返回的图片格式无效", "请查看任务记录或重新发起。")),
        "EXPECTED_ONE_IMAGE" => Some(("上游返回的图片数量不对", "请查看任务记录或重新发起。")),
        "INVALID_REFERENCE" => Some((
            "参考图无法识别或格式不支持",
            "请换用 PNG、JPEG 或 WebP 图片。",
        )),
        "REFERENCE_TOO_LARGE" => Some(("参考图太大了", "请压缩或减少参考图后再试。")),
        "INVALID_DEEPSEEK_CONFIGURATION" => Some((
            "审核或润色配置有误",
            "请检查 DeepSeek 模型、接口和密钥配置。",
        )),
        "INVALID_CODEX_CONFIGURATION" => {
            Some(("生图配置有误", "请检查图片模型和尺寸、质量、背景参数。"))
        }
        "INVALID_REVIEW" => Some(("审核返回内容异常", "请重新发起任务。")),
        "INVALID_OPENAI_CONFIGURATION" => Some((
            "OpenAI API 配置有误",
            "请检查 openai_base_url、模型名和 reasoning effort 配置。",
        )),
        "INVALID_HTTP_CLIENT" => Some((
            "代理配置有误",
            "请检查 openai_proxy 是否为有效的 HTTP(S) 代理地址。",
        )),
        "INVALID_CREDENTIAL" => type_hint("authentication_error"),
        "INVALID_API_URL" => Some(("接口地址不受支持", "请检查插件接口配置。")),
        "RESPONSE_TOO_LARGE" => Some(("上游返回内容太大了", "请查看任务记录确认结果。")),
        _ => None,
    }
}

fn category_name(cat: &str) -> Option<&'static str> {
    match cat {
        "harassment" => Some("骚扰"),
        "self-harm" => Some("自伤"),
        "sexual" => Some("色情或性内容"),
        "violence" => Some("暴力"),
        _ => None,
    }
}

fn stage_name(stage: &str) -> Option<&'static str> {
    match stage {
        "input" => Some("输入（描述或参考图）"),
        "output" => Some("输出（生成结果）"),
        "unknown" => Some("上游未确定"),
        _ => None,
    }
}

pub fn sanitize_text(value: &str, limit: usize) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    cleaned.trim().chars().take(limit).collect()
}

pub fn format_provider_error(error: &ProviderError) -> String {
    let local_code = error.code;
    let details = error.details();
    let code = details
        .and_then(|d| d.get("code"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 160));
    let kind = details
        .and_then(|d| d.get("type"))
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, 160));
    let status = error.http_status;

    let (label, hint) = code
        .as_deref()
        .and_then(code_hint)
        .or_else(|| kind.as_deref().and_then(type_hint))
        .or_else(|| local_hint(local_code))
        .or_else(|| status.and_then(http_hint))
        .or_else(|| {
            status.and_then(|s| {
                if (500..600).contains(&s) {
                    http_hint(500)
                } else {
                    None
                }
            })
        })
        .unwrap_or(("请求未能完成", "请查看上游说明和任务记录。"));

    let mut lines = vec![format!("原因：{label}")];

    let moderation = details
        .and_then(|d| d.get("moderation_details"))
        .and_then(Value::as_object);
    let mut categories: Vec<String> = moderation
        .and_then(|m| m.get("categories"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let message = error.upstream_message();
    if categories.is_empty() {
        static SAFETY_RE: OnceLock<Regex> = OnceLock::new();
        let re = SAFETY_RE.get_or_init(|| Regex::new(r"safety_violations=\[([^\]]*)\]").unwrap());
        if let Some(cap) = re.captures(message) {
            categories = cap[1]
                .split(',')
                .map(|part| part.trim().trim_matches(['"', '\'']).to_owned())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }

    if code.as_deref() == Some("moderation_blocked") || local_code == "CONTENT_REJECTED" {
        let names: Vec<String> = categories
            .iter()
            .take(8)
            .map(|item| match category_name(item) {
                Some(cn) => format!("{cn}（{item}）"),
                None => sanitize_text(item, 160),
            })
            .collect();
        if !names.is_empty() {
            lines.push(format!("上游标记：{}", names.join("、")));
        }
        if let Some(stage) = moderation
            .and_then(|m| m.get("moderation_stage"))
            .and_then(Value::as_str)
        {
            let shown = stage_name(stage)
                .map(str::to_owned)
                .unwrap_or_else(|| sanitize_text(stage, 160));
            lines.push(format!("审核阶段：{shown}"));
        }
    }

    if let Some(s) = status.filter(|s| (400..=599).contains(s)) {
        lines.push(format!("HTTP：{s}"));
    }
    let shown_code = code
        .as_deref()
        .map(|s| sanitize_text(s, 160))
        .unwrap_or_else(|| sanitize_text(local_code, 160));
    lines.push(format!("错误码：{shown_code}"));
    if let Some(k) = kind.filter(|s| !s.is_empty()) {
        lines.push(format!("错误类型：{k}"));
    }
    if let Some(param) = details.and_then(|d| d.get("param")).and_then(Value::as_str) {
        let p = sanitize_text(param, 160);
        if !p.is_empty() {
            lines.push(format!("相关参数：{p}"));
        }
    }

    let mut request_id = error
        .request_id()
        .or_else(|| {
            details
                .and_then(|d| d.get("request_id"))
                .and_then(Value::as_str)
        })
        .map(|s| sanitize_text(s, 160));
    if request_id.as_deref().is_none_or(str::is_empty) {
        static REQ_ID_RE: OnceLock<Regex> = OnceLock::new();
        let re = REQ_ID_RE.get_or_init(|| Regex::new(r"(?i)request ID ([A-Za-z0-9_-]+)").unwrap());
        if let Some(cap) = re.captures(message) {
            request_id = Some(sanitize_text(&cap[1], 160));
        }
    }
    if let Some(rid) = request_id.filter(|s| !s.is_empty()) {
        lines.push(format!("请求 ID：{rid}"));
    }
    if !message.is_empty() {
        lines.push(format!("上游原文：{}", sanitize_text(message, 1500)));
    }
    lines.push(format!("建议：{hint}"));
    lines.join("\n")
}

pub fn format_transport_error(code: &'static str) -> String {
    let (label, hint) = local_hint(code).unwrap_or(("请求未能完成", "请查看上游说明和任务记录。"));
    format!("原因：{label}\n错误码：{code}\n建议：{hint}")
}
