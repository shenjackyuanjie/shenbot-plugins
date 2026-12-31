//! QQ 生图任务的编排：审核、润色、预览确认、生成与原群回图。

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

use chrono::FixedOffset;
use ica_ext_sdk::{HostClient, Image as ExtImage, MessageFile, NewMessage, SendMessage};
use reqwest::Client;
use serde_json::{Map, Value};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    archive::{
        Archive, ArchiveError, DraftTarget, Generation, JobRow, MAX_REFERENCE_TOTAL_BYTES,
        MAX_REFERENCES, MAX_REPLY_IMAGE_BYTES, ReferenceImages, Scope,
    },
    config::{ImageFamily, Settings, gemini_root},
    error_messages::{format_provider_error, format_transport_error},
    providers::{
        Call, ProviderError, codex_call, deepseek_call, gemini, image_mime, moss,
        openai_image_call, openai_text_call,
    },
    transport::TransportError,
};
use ext_common::dsh::{
    DshLogin as Login, now_unix_secs, read_login_from_path, resolve_dsh_credentials_path,
};

pub const MAX_PROMPT_CHARS: usize = 2000;
pub const IMAGE_QUALITIES: &[&str] = &["auto", "low", "medium", "high", "xhigh", "max"];
pub const IMAGE_BACKGROUNDS: &[&str] = &["auto", "transparent", "opaque"];

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ImageError(pub String);

impl ImageError {
    pub fn msg(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

impl From<ArchiveError> for ImageError {
    fn from(value: ArchiveError) -> Self {
        Self(value.0)
    }
}

#[derive(Default)]
struct SlotsInner {
    running: usize,
    waiting: usize,
    closed: bool,
    epoch: u64,
}

/// 限制同时执行的收费生成；满员排队，队列满则拒绝，插件卸载时唤醒等待者按取消处理。
pub struct GenerationSlots {
    off_marker: PathBuf,
    concurrency: usize,
    max_waiting: usize,
    inner: Mutex<SlotsInner>,
    notify: Notify,
}

pub const DISABLED_MESSAGE: &str = "全局生图已关闭或本次排队已取消，开启后请重新操作。";

pub enum SlotAcquire {
    Disabled,
    Acquired(SlotGuard),
    QueueFull,
    Closed,
}

pub struct SlotGuard {
    epoch: u64,
    slots: Arc<GenerationSlots>,
}

impl SlotGuard {
    /// 在领取确认前最后检查一次，避免等待数据库时关闭开关却继续扣费。
    async fn check_enabled(&self) -> Result<(), ImageError> {
        let guard = self.slots.lock();
        if guard.closed || guard.epoch != self.epoch || !self.slots.enabled() {
            return Err(ImageError::msg(DISABLED_MESSAGE));
        }
        Ok(())
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.slots.lock().running -= 1;
        self.slots.notify.notify_waiters();
    }
}

// 等待中的回调也可能被宿主取消，不能永久占用排队名额。
struct Waiting<'a>(&'a GenerationSlots);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.lock().waiting -= 1;
    }
}

impl GenerationSlots {
    fn lock(&self) -> std::sync::MutexGuard<'_, SlotsInner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }
    pub fn status_summary(&self) -> String {
        let guard = self.lock();
        let state = if self.enabled() { "开启" } else { "关闭" };
        format!(
            "{state}，生图 {}/{}，排队 {}/{}",
            guard.running, self.concurrency, guard.waiting, self.max_waiting
        )
    }

    pub fn new(concurrency: usize, max_waiting: usize, config_path: &std::path::Path) -> Arc<Self> {
        let mut marker = config_path.as_os_str().to_owned();
        marker.push(".image-off");
        Arc::new(Self {
            off_marker: marker.into(),
            concurrency,
            max_waiting,
            inner: Mutex::new(SlotsInner::default()),
            notify: Notify::new(),
        })
    }

    /// 配置旁的空标记文件表示全局关闭，跨热重载共享；读取异常时禁止新任务。
    pub fn enabled(&self) -> bool {
        matches!(std::fs::symlink_metadata(&self.off_marker), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<(), ImageError> {
        let mut guard = self.lock();
        if guard.closed {
            return Err(ImageError::msg("插件正在退出，未修改生图开关。"));
        }
        let failed = |_| ImageError::msg("切换生图开关失败，请检查配置目录权限与关闭标记。");
        if enabled {
            match std::fs::symlink_metadata(&self.off_marker) {
                Ok(info) if info.is_file() && info.len() == 0 => {
                    std::fs::remove_file(&self.off_marker).map_err(failed)?;
                }
                Ok(_) => {
                    return Err(ImageError::msg(
                        "关闭标记不是空文件，请管理员检查后再开启。",
                    ));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(failed(err)),
            }
        } else {
            match std::fs::File::create_new(&self.off_marker) {
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(failed(err)),
            }
            // 快速 off → on 也不能使旧队列自动恢复收费。
            guard.epoch += 1;
            self.notify.notify_waiters();
        }
        Ok(())
    }

    pub async fn snapshot(&self) -> (usize, usize, u64) {
        let guard = self.lock();
        (guard.running, guard.waiting, guard.epoch)
    }

    pub async fn acquire(self: &Arc<Self>, epoch: u64) -> SlotAcquire {
        let mut waiting = None;
        loop {
            let notified = self.notify.notified();
            {
                let mut guard = self.lock();
                if guard.closed {
                    return SlotAcquire::Closed;
                }
                if guard.epoch != epoch || !self.enabled() {
                    return SlotAcquire::Disabled;
                }
                if guard.running < self.concurrency {
                    guard.running += 1;
                    return SlotAcquire::Acquired(SlotGuard {
                        slots: self.clone(),
                        epoch,
                    });
                }
                if waiting.is_none() {
                    if guard.waiting >= self.max_waiting {
                        return SlotAcquire::QueueFull;
                    }
                    guard.waiting += 1;
                    waiting = Some(Waiting(self));
                }
            }
            notified.await;
        }
    }

    pub async fn close(&self) {
        let mut guard = self.lock();
        guard.closed = true;
        self.notify.notify_waiters();
    }
}

pub fn select_image_model(
    execution: &Value,
    params: &BTreeMap<String, String>,
) -> Result<(Value, BTreeMap<String, String>), ImageError> {
    let mut next_params = params.clone();
    let mut next_exec = execution.clone();
    if execution["image_backend"] == "moss" {
        moss::size(params).map_err(ImageError::msg)?;
        return Ok((next_exec, next_params));
    }
    // set 命令只有读到任务快照后才知道 --max 应该对应哪种后端。
    let max = next_params.remove("max").is_some();
    if execution["image_backend"] == "gemini" {
        if next_params.contains_key("model") {
            return Err(ImageError::msg("Gemini 不支持 GPT 专用的 --model。"));
        }
        if max {
            next_params.insert("thinking".into(), "high".into());
            next_params
                .entry("resolution".into())
                .or_insert_with(|| "4K".into());
        }
        if let Some(res) = next_params.get("resolution") {
            next_exec["image_base_url"] = Value::from(gemini_root(res));
        }
        return Ok((next_exec, next_params));
    }
    if next_params.contains_key("resolution") || next_params.contains_key("thinking") {
        return Err(ImageError::msg(
            "--res 和 --thinking 仅用于 Gemini，GPT 请用 --size 和 --quality。",
        ));
    }
    if max {
        next_params.insert("model".into(), "sunburst".into());
        next_params.insert("quality".into(), "max".into());
    }
    if let Some(model) = next_params.remove("model") {
        if !matches!(model.as_str(), "flare" | "sunburst") {
            return Err(ImageError::msg("模型可选：flare/sunburst。"));
        }
        if let Some(obj) = next_exec.as_object_mut() {
            obj.insert(
                "image_model".into(),
                Value::String(format!("gpt-image-2.6-{model}")),
            );
        }
    }
    Ok((next_exec, next_params))
}

pub fn check_backend_params(
    execution: &Value,
    params: &BTreeMap<String, String>,
) -> Result<(), ImageError> {
    let model = execution
        .get("image_model")
        .and_then(Value::as_str)
        .unwrap_or("gpt-image-2.5-flare");
    if execution["image_backend"] == "moss" {
        if execution["image_base_url"] != crate::config::MOSS_ROOT
            || model.is_empty()
            || model.chars().any(char::is_whitespace)
        {
            return Err(ImageError::msg("MOSS 模型或端点不受支持。"));
        }
        moss::size(params).map_err(ImageError::msg)?;
        return Ok(());
    }
    if let Some(err) = params
        .get("size")
        .and_then(|s| crate::commands::check_size(s))
    {
        return Err(ImageError::msg(err));
    }
    if execution["image_backend"] == "gemini" {
        gemini::generation_config(model, params).map_err(ImageError::msg)?;
        let res = params
            .get("resolution")
            .map(String::as_str)
            .unwrap_or("auto");
        if execution["image_base_url"] != gemini_root(res) {
            return Err(ImageError::msg("Gemini 图片模型或端点不受支持。"));
        }
        if ["quality", "background"]
            .iter()
            .any(|k| params.get(*k).is_some_and(|v| v != "auto"))
        {
            return Err(ImageError::msg(
                "Gemini 不支持 GPT 质量和背景参数，请使用 --max、--res 或 --thinking。",
            ));
        }
        return Ok(());
    }
    if !matches!(
        execution.get("image_backend").and_then(Value::as_str),
        None | Some("codex" | "openai")
    ) {
        return Err(ImageError::msg("未知绘图后端，已停止生成。"));
    }
    if !matches!(
        model,
        "gpt-image-2.6-flare"
            | "gpt-image-2.6-sunburst"
            | "gpt-image-2.5-flare"
            | "gpt-image-2.5-flare-2026-09-08"
            | "gpt-image-2.5-sunburst"
            | "gpt-image-2.5-sunburst-2026-09-08"
    ) {
        return Err(ImageError::msg(
            "当前配置的模型不受支持，请改用 GPT Image 2.6 Flare/Sunburst 后重新发起。",
        ));
    }
    let quality = params.get("quality").map(String::as_str).unwrap_or("auto");
    if !IMAGE_QUALITIES.contains(&quality) {
        return Err(ImageError::msg(format!(
            "质量可选：{}。",
            IMAGE_QUALITIES.join("/")
        )));
    }
    if execution.get("image_backend").and_then(Value::as_str) != Some("openai") {
        return Ok(());
    }
    let size = params.get("size").map(String::as_str).unwrap_or("auto");
    if size != "auto" {
        let valid_mult16 = size
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?)))
            .is_some_and(|(w, h)| w % 16 == 0 && h % 16 == 0);
        if !valid_mult16 {
            return Err(ImageError::msg(
                "OpenAI API 模式的尺寸宽高需能被 16 整除，例如 1024x1536。",
            ));
        }
    }
    Ok(())
}

// 2026-12-17 按成功 generate 请求的 P10–P90 估计；不足 5 次的组合按观测范围放宽。
fn generation_eta(backend: &str, model: &str) -> &'static str {
    match (backend, model) {
        ("gemini", "gemini-nano-banana-3") => "10–25 秒",
        ("codex", "gpt-image-2.6-flare") => "20–50 秒",
        ("openai", "gpt-image-2.6-flare") => "10–25 秒",
        ("codex", "gpt-image-2.6-sunburst") => "25–65 秒",
        ("openai", "gpt-image-2.6-sunburst") => "70–120 秒",
        ("codex", "gpt-image-2.5-flare") => "20–55 秒",
        ("openai", "gpt-image-2.5-flare") => "15–50 秒",
        ("openai", "gpt-image-2.5-sunburst") => "90–110 秒",
        _ => "1–2 分钟",
    }
}

fn backend_label(config: &Value) -> String {
    let model = config
        .get("image_model")
        .and_then(Value::as_str)
        .unwrap_or("gpt-image-2.5-flare");
    if config["image_backend"] == "gemini" {
        format!("Gemini API（独立计费） / {model}")
    } else if config["image_backend"] == "moss" {
        format!("MOSS API（独立计费） / {model}")
    } else if config.get("image_backend").and_then(Value::as_str) == Some("openai") {
        format!("OpenAI API（独立计费） / {model}")
    } else {
        format!("Codex 订阅 / 请求模型 {model}")
    }
}

fn params_label(execution: &Value, params: &BTreeMap<String, String>) -> String {
    let get = |k: &str| params.get(k).map(String::as_str).unwrap_or("auto");
    if execution["image_backend"] == "moss" {
        return format!("尺寸 {} / MOSS 自动增强关闭", get("size"));
    }
    if execution["image_backend"] == "gemini" {
        let ratio = gemini::aspect_ratio(get("size")).unwrap_or("auto");
        let res = get("resolution");
        let thinking = get("thinking");
        let note = match res {
            "8K" => "（8K 费用显著增加，可能耗时数分钟）",
            "4K" => "（费用较高，可能耗时数分钟）",
            _ => "",
        };
        format!("画幅比例 {ratio} / 分辨率 {res} / 思考 {thinking}{note}")
    } else {
        format!(
            "尺寸 {} / 质量 {} / 背景 {}",
            get("size"),
            get("quality"),
            get("background")
        )
    }
}

fn diff_preview(ids: &[Uuid], targets: &[DraftTarget], prompt: &str, direct: bool) -> String {
    let root = &ids[0].to_string()[..4];
    let mode = if direct { "原始" } else { "润色后" };
    let mut lines = vec![format!(
        "对比组 {root} 待确认，共 {} 路，每路各生成 1 张并分别计费或消耗额度。\n共享{mode}提示词：{prompt}",
        ids.len()
    )];
    for (id, target) in ids.iter().zip(targets) {
        lines.push(format!(
            "{} · {} · {}",
            &id.to_string()[..4],
            backend_label(&target.execution),
            params_label(&target.execution, &params_map_from_value(&target.params))
        ));
    }
    lines.push(format!("10 分钟内有效，参数和参考图已固定。\n本群仅有这一组待确认时，发 /image confirm 即可逐路生成。多组时用 /image confirm {root} all。\n也可逐项 /image confirm <编号> 或 /image cancel <编号>。"));
    lines.join("\n")
}

fn params_map_from_value(value: &Value) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(obj) = value.as_object() {
        for (k, v) in obj {
            if k != "diff_id"
                && let Some(s) = v.as_str()
            {
                map.insert(k.clone(), s.to_owned());
            }
        }
    }
    map
}

fn params_value_from_map(map: &BTreeMap<String, String>) -> Value {
    let mut obj = Map::new();
    for (k, v) in map {
        obj.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(obj)
}

async fn download_image(url: &str) -> Result<Vec<u8>, ImageError> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| ImageError::msg("下载参考图失败，请稍后重试。"))?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|_| ImageError::msg("下载参考图失败，请稍后重试。"))?;
    if resp.status().as_u16() != 200 {
        return Err(ImageError::msg("下载参考图失败，请重新发送。"));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_REPLY_IMAGE_BYTES as u64
    {
        return Err(ImageError::msg("参考图太大了，单张请控制在 8MB 以内。"));
    }
    let mut data = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| ImageError::msg("下载参考图失败，请稍后重试。"))?
    {
        if data.len() + chunk.len() > MAX_REPLY_IMAGE_BYTES {
            return Err(ImageError::msg("参考图太大了，单张请控制在 8MB 以内。"));
        }
        data.extend_from_slice(&chunk);
    }
    if data.is_empty() {
        return Err(ImageError::msg("参考图为空，请重新发送。"));
    }
    Ok(data)
}

async fn fetch_reference(host: &HostClient, item: &MessageFile) -> Result<Vec<u8>, ImageError> {
    if !item.url.is_empty() {
        return download_image(&item.url).await;
    }
    let Some(fid) = item.fid.as_deref().filter(|s| !s.is_empty()) else {
        return Err(ImageError::msg("无法读取参考图，请重新发送。"));
    };
    let url = host
        .get_nt_pic_url(fid)
        .await
        .map_err(|_| ImageError::msg("无法从 QQ 取回参考图，请重新发送。"))?;
    download_image(&url).await
}

pub(crate) fn has_image_references(msg: &NewMessage) -> bool {
    msg.files
        .iter()
        .chain(msg.reply_to.iter().flat_map(|r| &r.files))
        .any(|f| f.file_type.starts_with("image/"))
}

async fn reference_images<'a>(
    archive: &Archive,
    account: i64,
    msg: &'a NewMessage,
    host: &HostClient,
) -> Result<ReferenceImages<'a>, ImageError> {
    // 保留引用图原有顺序，将本条消息的图片放在引用图之后。
    let sources: Vec<_> = msg
        .reply_to
        .iter()
        .map(|reply| (reply.msg_id.as_str(), reply.files.as_slice()))
        .chain(std::iter::once((msg.msg_id.as_str(), msg.files.as_slice())))
        .map(|(id, files)| {
            let images: Vec<_> = files
                .iter()
                .filter(|f| f.file_type.starts_with("image/"))
                .collect();
            (id, images)
        })
        .filter(|(_, images)| !images.is_empty())
        .collect();
    let count: usize = sources.iter().map(|(_, images)| images.len()).sum();
    if count == 0
        && msg
            .reply_to
            .as_ref()
            .is_some_and(|reply| !reply.files.is_empty())
    {
        return Err(ImageError::msg("引用的消息里没有可编辑的图片。"));
    }
    if count > MAX_REFERENCES {
        return Err(ImageError::msg(format!(
            "一次最多使用 {MAX_REFERENCES} 张参考图。"
        )));
    }

    let mut references = ReferenceImages::default();
    let mut remaining = MAX_REFERENCE_TOTAL_BYTES;
    let mut take_bytes = |size| -> Result<(), ImageError> {
        remaining = remaining
            .checked_sub(size)
            .ok_or_else(|| ImageError::msg("参考图总量过大，请减少数量或压缩后重试。"))?;
        Ok(())
    };
    for (message_id, images) in sources {
        let cached = if message_id.trim().is_empty() {
            None
        } else {
            archive
                .cached_references(account, msg.room_id, message_id, images.len())
                .await?
        };
        let data = if let Some(cached) = cached {
            take_bytes(cached.iter().map(Vec::len).sum())?;
            cached
        } else {
            let mut data = Vec::with_capacity(images.len());
            for item in images {
                let bytes = fetch_reference(host, item).await?;
                take_bytes(bytes.len())?;
                data.push(bytes);
            }
            data
        };
        references.extend(message_id, data);
    }
    Ok(references)
}

#[derive(Clone)]
pub struct ImageService {
    settings: Arc<Settings>,
    account: Option<i64>,
    admins: Vec<i64>,
    archive: Arc<tokio::sync::Mutex<Option<Archive>>>,
}

impl ImageService {
    pub fn new(settings: Arc<Settings>, account: Option<i64>, admins: Vec<i64>) -> Self {
        Self {
            settings,
            account,
            admins,
            archive: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    async fn archive(&self) -> Result<Archive, ImageError> {
        let mut guard = self.archive.lock().await;
        if let Some(arch) = guard.as_ref() {
            return Ok(arch.clone());
        }
        if self.settings.pg_connection.trim().is_empty() {
            return Err(ImageError::msg(
                "尚未配置 PostgreSQL 连接，生图功能不可用。",
            ));
        }
        let arch = Archive::new(&self.settings.pg_connection, "codex")?;
        arch.initialize().await?;
        *guard = Some(arch.clone());
        Ok(arch)
    }

    fn owner(&self, msg: &NewMessage) -> Result<(i64, i64, i64), ImageError> {
        let account = self
            .account
            .filter(|id| *id > 0)
            .ok_or_else(|| ImageError::msg("当前连接缺少可用机器人账号。"))?;
        Ok((account, msg.room_id, msg.sender_id))
    }

    fn scope(&self, msg: &NewMessage) -> Result<Scope, ImageError> {
        let (account, room, sender) = self.owner(msg)?;
        let delegated = msg.is_admin || self.admins.contains(&sender);
        Ok((account, room, if delegated { None } else { Some(sender) }))
    }

    fn check_image_key(&self, execution: &Value) -> Result<(), ImageError> {
        let name = match execution["image_backend"].as_str() {
            Some("openai") if self.settings.openai_image_api_key.is_empty() => {
                "openai_image_api_key"
            }
            Some("gemini") if self.settings.gemini_api_key.is_empty() => "gemini_api_key",
            Some("moss") if self.settings.moss_api_key.is_empty() => "moss_api_key",
            _ => return Ok(()),
        };
        Err(ImageError::msg(format!(
            "尚未配置 {name}，此绘图后端不可用。"
        )))
    }

    fn text_key(&self, execution: &Value) -> Result<String, ImageError> {
        let backend = execution
            .get("text_backend")
            .and_then(Value::as_str)
            .unwrap_or("deepseek");
        let (key, name) = if backend == "openai" {
            (&self.settings.openai_text_api_key, "openai_text_api_key")
        } else {
            (&self.settings.deepseek_api_key, "deepseek_api_key")
        };
        if key.is_empty() {
            return Err(ImageError::msg(format!(
                "尚未配置 {name}，提示词处理不可用。"
            )));
        }
        Ok(key.clone())
    }

    async fn call_upstream(
        &self,
        archive: &Archive,
        call: &Call,
        job_id: Uuid,
        stopped: &AtomicBool,
    ) -> Result<(Uuid, crate::providers::Parsed), ImageFailure> {
        let short = &job_id.to_string()[..4];
        let started = Instant::now();
        let request_id = archive
            .begin_request(
                Some(job_id),
                &call.provider,
                &call.stage,
                &call.model,
                &call.archive_payload,
            )
            .await
            .map_err(ImageFailure::Archive)?;
        tracing::info!(job = short, stage = %call.stage, model = %call.model, "request");

        let result = match call.send(request_id, stopped).await {
            Ok(res) => res,
            Err(err) => {
                let state = if err.code.ends_with("UNCERTAIN") {
                    "unknown"
                } else {
                    "failed"
                };
                let _ = archive
                    .finish_request(request_id, state, None, None, None, Some(err.code), None)
                    .await;
                tracing::warn!(
                    job = short,
                    stage = %call.stage,
                    code = err.code,
                    cost = format!("{:.1}s", started.elapsed().as_secs_f64()),
                    "request failed"
                );
                return Err(ImageFailure::Transport(err));
            }
        };

        let google = call.provider == "gemini";
        let usage = result
            .body
            .as_ref()
            .and_then(|b| b.get(if google { "usageMetadata" } else { "usage" }));
        let parsed = match call.parse(&result) {
            Ok(p) => p,
            Err(err) => {
                let _ = archive
                    .finish_request(
                        request_id,
                        "failed",
                        if google { None } else { result.body.as_ref() },
                        Some(result.status),
                        result.request_id.as_deref(),
                        Some(err.code),
                        usage,
                    )
                    .await;
                tracing::warn!(
                    job = short,
                    stage = %call.stage,
                    http = result.status,
                    code = err.code,
                    cost = format!("{:.1}s", started.elapsed().as_secs_f64()),
                    "request rejected"
                );
                return Err(ImageFailure::Provider(err));
            }
        };

        archive
            .finish_request(
                request_id,
                "succeeded",
                Some(&parsed.value),
                Some(result.status),
                result.request_id.as_deref(),
                None,
                usage,
            )
            .await
            .map_err(ImageFailure::Archive)?;
        for (role, data) in &parsed.images {
            archive
                .put_image(job_id, role, data, Some(request_id), 0)
                .await
                .map_err(ImageFailure::Archive)?;
            tracing::info!(job = short, role = %role, bytes = data.len(), "image stored");
        }
        tracing::info!(
            job = short,
            stage = %call.stage,
            http = result.status,
            cost = format!("{:.1}s", started.elapsed().as_secs_f64()),
            "request ok"
        );
        Ok((request_id, parsed))
    }

    fn draft_target(
        &self,
        family: ImageFamily,
        params: &BTreeMap<String, String>,
    ) -> Result<DraftTarget, ImageError> {
        let cfg = serde_json::json!(self.settings.execution_config(family));
        let (execution, extra_params) = select_image_model(&cfg, params)?;
        let mut merged = if family == ImageFamily::Moss {
            BTreeMap::from([("size".into(), moss::DEFAULT_SIZE.into())])
        } else {
            BTreeMap::from([
                ("size".into(), "auto".into()),
                ("quality".into(), "auto".into()),
                ("background".into(), "auto".into()),
            ])
        };
        merged.extend(extra_params);
        check_backend_params(&execution, &merged)?;
        self.check_image_key(&execution)?;
        Ok(DraftTarget {
            execution,
            params: params_value_from_map(&merged),
        })
    }

    pub(crate) async fn create(
        &self,
        host: &HostClient,
        msg: &NewMessage,
        families: &[ImageFamily],
        prompt: &str,
        direct: bool,
        params: &BTreeMap<String, String>,
    ) -> Result<String, ImageError> {
        let prompt = prompt.trim();
        let chars = prompt.chars().count();
        let limit = if families == [ImageFamily::Moss] {
            moss::MAX_PROMPT
        } else {
            MAX_PROMPT_CHARS
        };
        if chars == 0 || chars > limit {
            return Err(ImageError::msg(format!("图片描述需为 1–{limit} 字。")));
        }
        if families.contains(&ImageFamily::Moss) && has_image_references(msg) {
            return Err(ImageError::msg(moss::NO_REFERENCES));
        }
        let targets: Vec<_> = families
            .iter()
            .map(|&family| self.draft_target(family, params))
            .collect::<Result<_, _>>()?;
        let main = &targets[0];
        self.text_key(&main.execution)?;
        let owner = self.owner(msg)?;
        let archive = self.archive().await?;
        let references = reference_images(&archive, owner.0, msg, host).await?;
        let job_id = archive
            .create_job(
                owner,
                &msg.msg_id,
                prompt,
                &main.params,
                Some(&main.execution),
            )
            .await?;
        let short = &job_id.to_string()[..4];
        tracing::info!(
            job = short,
            chars,
            references = references.images.len(),
            "create"
        );
        archive.initial_references(job_id, &references).await?;
        self.review(
            &archive,
            job_id,
            prompt,
            &references.images,
            direct,
            &targets,
        )
        .await
    }

    async fn review(
        &self,
        archive: &Archive,
        job_id: Uuid,
        prompt: &str,
        images: &[Vec<u8>],
        direct: bool,
        targets: &[DraftTarget],
    ) -> Result<String, ImageError> {
        let execution = &targets[0].execution;
        let short = &job_id.to_string()[..4];
        let stopped = AtomicBool::new(false);

        let build_review_call =
            |stage: &str, content: &str, original: Option<&str>| -> Result<Call, ProviderError> {
                let text_key = self
                    .text_key(execution)
                    .map_err(|_| ProviderError::simple("INVALID_CREDENTIAL"))?;
                let text_backend = execution
                    .get("text_backend")
                    .and_then(Value::as_str)
                    .unwrap_or("deepseek");
                if text_backend == "openai" {
                    openai_text_call(
                        execution
                            .get("text_base_url")
                            .and_then(Value::as_str)
                            .unwrap_or(&self.settings.openai_base_url),
                        &text_key,
                        execution
                            .get("text_model")
                            .and_then(Value::as_str)
                            .unwrap_or(&self.settings.openai_text_model),
                        stage,
                        content,
                        original,
                        images,
                        execution
                            .get("text_reasoning_effort")
                            .and_then(Value::as_str)
                            .unwrap_or(&self.settings.openai_reasoning_effort),
                        &self.settings.openai_proxy,
                    )
                } else {
                    deepseek_call(
                        execution
                            .get("text_base_url")
                            .and_then(Value::as_str)
                            .unwrap_or(&self.settings.deepseek_base_url),
                        &text_key,
                        execution
                            .get("text_model")
                            .and_then(Value::as_str)
                            .unwrap_or(&self.settings.deepseek_model),
                        stage,
                        content,
                        original,
                        images,
                    )
                }
            };

        let run_step = |stage: &'static str, content: &str, original: Option<&str>| {
            let call_res = build_review_call(stage, content, original);
            let stopped_ref = &stopped;
            async move {
                let call = call_res.map_err(ImageFailure::Provider)?;
                self.call_upstream(archive, &call, job_id, stopped_ref)
                    .await
            }
        };

        let outcome: Result<(String, Uuid, Option<Uuid>), ImageFailure> = async {
            let (pre_id, pre_parsed) = run_step("pre_review", prompt, None).await?;
            let decision = pre_parsed
                .value
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("");
            let reason = pre_parsed
                .value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("");
            tracing::info!(job = short, decision, "pre_review");
            if decision != "pass" {
                let _ = archive.finish_job(job_id, "blocked").await;
                tracing::warn!(job = short, stage = "pre_review", "blocked");
                return Err(ImageFailure::User(format!(
                    "内容未通过 NSFW 审核：{reason}"
                )));
            }
            if direct {
                tracing::info!(job = short, "direct");
                return Ok((prompt.to_owned(), pre_id, None));
            }
            let (_, rewritten) = run_step("rewrite", prompt, None).await?;
            let final_prompt = rewritten
                .value
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            tracing::info!(job = short, chars = final_prompt.chars().count(), "rewrite");
            let (post_id, post_parsed) =
                run_step("post_review", &final_prompt, Some(prompt)).await?;
            let post_dec = post_parsed
                .value
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("");
            let post_reason = post_parsed
                .value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("");
            tracing::info!(job = short, decision = post_dec, "post_review");
            if post_dec != "pass" {
                let _ = archive.finish_job(job_id, "blocked").await;
                tracing::warn!(job = short, stage = "post_review", "blocked");
                return Err(ImageFailure::User(format!(
                    "润色结果未通过 NSFW 审核：{post_reason}"
                )));
            }
            Ok((final_prompt, pre_id, Some(post_id)))
        }
        .await;

        let (final_prompt, pre_id, post_id) = match outcome {
            Ok(v) => v,
            Err(ImageFailure::User(msg)) => return Err(ImageError::msg(msg)),
            Err(ImageFailure::Archive(e)) => return Err(ImageError::from(e)),
            Err(ImageFailure::Provider(err)) => {
                let _ = archive.finish_job(job_id, "failed").await;
                tracing::warn!(job = short, code = err.code, "review failed");
                return Err(ImageError::msg(format!(
                    "任务 {short} 的提示词处理失败\n{}\n可用 /image status {short} 查看记录。",
                    format_provider_error(&err)
                )));
            }
            Err(ImageFailure::Transport(err)) => {
                let _ = archive.finish_job(job_id, "failed").await;
                tracing::warn!(job = short, code = err.code, "review failed");
                return Err(ImageError::msg(format!(
                    "任务 {short} 的提示词处理失败\n{}\n可用 /image status {short} 查看记录。",
                    format_transport_error(err.code)
                )));
            }
        };

        if targets
            .iter()
            .any(|t| t.execution["image_backend"] == "moss")
            && final_prompt.chars().count() > moss::MAX_PROMPT
        {
            archive.finish_job(job_id, "failed").await?;
            return Err(ImageError::msg(
                "润色后超过 MOSS 的 4000 字上限，请缩短描述或使用 direct。",
            ));
        }
        let ids = archive
            .prepare_draft(job_id, &final_prompt, pre_id, post_id, &targets[1..])
            .await?;
        tracing::info!(job = short, "draft ready");
        if ids.len() > 1 {
            return Ok(diff_preview(&ids, targets, &final_prompt, direct));
        }
        let head = if direct {
            "模式：直接生成（按你的原始描述）\n".to_owned()
        } else {
            format!("模式：润色\n提示词：{final_prompt}\n")
        };
        let label = params_label(execution, &params_map_from_value(&targets[0].params));
        let attach = if execution["image_backend"] == "moss" {
            moss::NO_REFERENCES
        } else {
            "用 /image attach 同条附图或引用图片，可追加参考图；需要指定任务时带上开头的编号。"
        };
        Ok(format!(
            "任务 {short} 待确认\n\
             后端：{}\n\
             {head}\
             参数：{label}\n\
             回复 /image confirm 开始生成、/image cancel 取消、/image set --size 1536x1024 调参数。\n\
             {attach}\n\
             10 分钟内有效。",
            backend_label(execution)
        ))
    }

    pub async fn attach(
        &self,
        host: &HostClient,
        msg: &NewMessage,
        prefix: Option<&str>,
    ) -> Result<String, ImageError> {
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        let job = archive.resolve_job(prefix, owner).await?;
        if job.image_params.get("diff_id").is_some() {
            return Err(ImageError::msg("对比任务参考图已固定，请重新发起对比。"));
        }
        if job.execution_config["image_backend"] == "moss" {
            return Err(ImageError::msg(moss::NO_REFERENCES));
        }
        self.text_key(&job.execution_config)?;
        let references = reference_images(&archive, owner.0, msg, host).await?;
        if references.images.is_empty() {
            return Err(ImageError::msg(
                "请在 attach 消息中附图，或引用带图片的消息。",
            ));
        }
        let total = archive
            .append_references(job.id, owner, &references)
            .await?;
        let merged = archive.images(job.id, "reference").await?;
        let short = &job.id.to_string()[..4];
        tracing::info!(
            job = short,
            added = references.images.len(),
            total,
            "references appended"
        );
        let direct = !archive.has_stage(job.id, "rewrite").await?;
        let mut params = BTreeMap::from([
            ("size".to_owned(), "auto".to_owned()),
            ("quality".to_owned(), "auto".to_owned()),
            ("background".to_owned(), "auto".to_owned()),
        ]);
        params.extend(params_map_from_value(&job.image_params));
        self.review(
            &archive,
            job.id,
            &job.original_prompt,
            &merged,
            direct,
            &[DraftTarget {
                execution: job.execution_config,
                params: params_value_from_map(&params),
            }],
        )
        .await
    }

    pub async fn set_params(
        &self,
        msg: &NewMessage,
        prefix: Option<&str>,
        params: &BTreeMap<String, String>,
    ) -> Result<String, ImageError> {
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        let job = archive.resolve_job(prefix, owner).await?;
        let short = &job.id.to_string()[..4];
        if job.image_params.get("diff_id").is_some() {
            return Err(ImageError::msg("对比任务参数已固定，请重新发起对比。"));
        }
        let (execution, clean_params) = select_image_model(&job.execution_config, params)?;
        let mut check_map = params_map_from_value(&job.image_params);
        check_map.extend(clean_params.clone());
        check_backend_params(&execution, &check_map)?;

        let model_override = if execution["image_backend"] != "gemini"
            && (params.contains_key("model") || params.contains_key("max"))
        {
            execution.get("image_model").and_then(Value::as_str)
        } else {
            None
        };
        let (updated_params, updated_exec) = archive
            .update_image_params(
                job.id,
                owner,
                &params_value_from_map(&clean_params),
                model_override,
            )
            .await?;
        let merged = params_map_from_value(&updated_params);
        let keys: Vec<&str> = clean_params.keys().map(String::as_str).collect();
        tracing::info!(job = short, keys = keys.join(","), "params updated");
        Ok(format!(
            "任务 {short} 参数已更新：{}。\n\
             后端：{}\n\
             发送 /image confirm {short} 开始生成。",
            params_label(&updated_exec, &merged),
            backend_label(&updated_exec)
        ))
    }

    pub(crate) async fn resolve_generation(
        &self,
        msg: &NewMessage,
        command: crate::commands::ImageCommand,
    ) -> Result<Generation, ImageError> {
        use crate::commands::ImageCommand;
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        let target = match command {
            ImageCommand::Confirm { prefix: None } => {
                archive
                    .implicit_confirmation(owner.0, owner.1, msg.sender_id)
                    .await?
            }
            ImageCommand::ConfirmAll { prefix } => {
                Generation::Group(archive.owned_job_by_prefix(&prefix, owner).await?.id)
            }
            ImageCommand::Confirm {
                prefix: Some(prefix),
            } => Generation::single(archive.owned_job_by_prefix(&prefix, owner).await?, false),
            ImageCommand::Retry { prefix } => {
                let job = archive.owned_job_by_prefix(&prefix, owner).await?;
                if job.state == "blocked" {
                    return Err(ImageError::msg(
                        "审核未通过，请修改描述或参考图后重新发起。",
                    ));
                }
                if !matches!(job.state.as_str(), "unknown" | "failed") {
                    return Err(ImageError::msg(
                        "只能重试已确认且生成失败或结果未知的任务。",
                    ));
                }
                Generation::single(job, true)
            }
            _ => unreachable!("仅确认或重试可领取生成名额"),
        };
        Ok(target)
    }

    pub(crate) async fn execute_generation(
        &self,
        host: &HostClient,
        msg: &NewMessage,
        target: Generation,
        slot: &SlotGuard,
    ) -> Result<(), ImageError> {
        let root = match target {
            Generation::Single { job, retry } => {
                return self.generate(host, msg, *job, retry, slot).await;
            }
            Generation::Group(root) => root,
        };
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        slot.check_enabled().await?;
        let jobs = archive.confirm_diff(root, owner).await?;
        // 单槽串行执行；独立确认闸门在每次派发前复查开关、权限及任务状态。
        for job in jobs {
            slot.check_enabled().await?;
            let label = backend_label(&job.execution_config);
            let short = &job.id.to_string()[..4];
            if let Err(err) = self.generate(host, msg, job, false, slot).await {
                let _ = send_reply_text(host, msg, format!("{short} · {label}\n{err}")).await;
            }
        }
        Ok(())
    }

    async fn generate(
        &self,
        host: &HostClient,
        msg: &NewMessage,
        job: JobRow,
        retry: bool,
        slot: &SlotGuard,
    ) -> Result<(), ImageError> {
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        let short = &job.id.to_string()[..4];
        let params_map = params_map_from_value(&job.image_params);
        check_backend_params(&job.execution_config, &params_map)?;

        let image_backend = job
            .execution_config
            .get("image_backend")
            .and_then(Value::as_str)
            .unwrap_or("codex");
        self.check_image_key(&job.execution_config)?;
        let login: Option<Login> = if image_backend == "codex" {
            Some(
                read_login_from_path(
                    &resolve_dsh_credentials_path(&self.settings.dsh_home),
                    now_unix_secs(),
                    &self.settings.dsh_account_email,
                )
                .map_err(ImageError::msg)?,
            )
        } else {
            None
        };

        slot.check_enabled().await?;
        let claimed = if retry {
            archive
                .claim_retry(
                    job.id,
                    owner,
                    &msg.msg_id,
                    Some(msg.sender_id),
                    job.generation_attempt,
                )
                .await?
        } else {
            archive.claim_confirmation(&job, owner).await?
        };
        let delegated = claimed.sender_id != msg.sender_id;
        let params = params_map_from_value(&claimed.image_params);
        let images = archive.images(claimed.id, "reference").await?;
        tracing::info!(
            job = short,
            references = images.len(),
            mode = if retry { "retry" } else { "confirmed" },
            "starting generation"
        );

        let prefix_tag = if delegated { "管理员代办：" } else { "" };
        let action_word = if retry {
            "已开始重试（会再次消耗生成额度）"
        } else {
            "已确认"
        };
        let backend = claimed.execution_config["image_backend"]
            .as_str()
            .unwrap_or("codex");
        let model = claimed
            .execution_config
            .get("image_model")
            .and_then(Value::as_str)
            .unwrap_or("gpt-image-2.5-flare");
        let eta = match (backend, params.get("resolution").map(String::as_str)) {
            ("gemini", Some("4K" | "8K")) => "高分辨率生成可能需要数分钟".to_owned(),
            ("gemini", Some("2K")) => "预计需要 1–2 分钟".to_owned(),
            ("gemini", _) if params.get("thinking").is_some_and(|v| v == "high") => {
                "预计需要 1–2 分钟".to_owned()
            }
            _ => format!("预计需要 {}", generation_eta(backend, model)),
        };
        let receipt = format!(
            "{prefix_tag}任务 {short} {action_word}，正在生成图片，{eta}。\n后端：{}",
            backend_label(&claimed.execution_config)
        );
        if let Err(err) = send_reply_text(host, msg, receipt).await {
            tracing::info!(job = short, %err, "receipt not accepted");
        }

        let reviewed_prompt = claimed
            .reviewed_prompt
            .as_deref()
            .unwrap_or(&claimed.original_prompt);
        let size = params.get("size").map(String::as_str).unwrap_or("auto");
        let quality = params.get("quality").map(String::as_str).unwrap_or("auto");
        let background = params
            .get("background")
            .map(String::as_str)
            .unwrap_or("auto");

        let call = match backend {
            "moss" => moss::call(
                reviewed_prompt,
                &self.settings.moss_api_key,
                model,
                &images,
                &params,
            ),
            "gemini" => gemini::call(
                reviewed_prompt,
                &self.settings.gemini_api_key,
                model,
                &images,
                &params,
                &self.settings.gemini_proxy,
            ),
            "openai" => openai_image_call(
                reviewed_prompt,
                &self.settings.openai_image_api_key,
                model,
                claimed.execution_config["image_base_url"]
                    .as_str()
                    .unwrap_or(""),
                &images,
                size,
                quality,
                background,
                &self.settings.openai_proxy,
            ),
            "codex" => login
                .as_ref()
                .ok_or_else(|| ProviderError::simple("INVALID_CODEX_CONFIGURATION"))
                .and_then(|l| {
                    codex_call(
                        reviewed_prompt,
                        &l.access,
                        &l.account_id,
                        model,
                        &images,
                        size,
                        quality,
                        background,
                    )
                }),
            _ => Err(ProviderError::simple("INVALID_API_URL")),
        };

        let call = match call {
            Ok(c) => c,
            Err(err) => {
                let _ = archive.finish_job(claimed.id, "failed").await;
                return Err(ImageError::msg(format!(
                    "任务 {short} 生成失败\n{}\n请修正配置或参数后重新发起。",
                    format_provider_error(&err)
                )));
            }
        };

        let started = Instant::now();
        let stopped = AtomicBool::new(false);
        let gen_result = self
            .call_upstream(&archive, &call, claimed.id, &stopped)
            .await;
        let generation_time = format!("{:.1}s", started.elapsed().as_secs_f64());

        if let Err(err) = gen_result {
            let (code, detail) = match &err {
                ImageFailure::Provider(p) => (p.code, format_provider_error(p)),
                ImageFailure::Transport(t) => (t.code, format_transport_error(t.code)),
                ImageFailure::Archive(a) => {
                    let _ = archive.finish_job(claimed.id, "failed").await;
                    return Err(ImageError::from(ArchiveError::msg(a.0.clone())));
                }
                ImageFailure::User(u) => ("USER_ERROR", u.clone()),
            };
            let state = if code == "CONTENT_REJECTED" {
                "blocked"
            } else if code.contains("UNCERTAIN") {
                "unknown"
            } else {
                "failed"
            };
            let _ = archive.finish_job(claimed.id, state).await;
            tracing::warn!(job = short, state, code, "generate failed");
            let header = if state == "unknown" {
                format!("任务 {short} 生成结果未知（已等待 {generation_time}）\n{detail}")
            } else {
                format!("任务 {short} 生成失败\n{detail}")
            };
            let hint = if code == "CONTENT_REJECTED" {
                "请调整描述或参考图后重新发起，审核拒绝不能重试。".to_owned()
            } else {
                format!(
                    "如需按原内容重新生成，发送 /image retry {short}。上次可能已计费，重试将再次消耗额度。"
                )
            };
            return Err(ImageError::msg(format!("{header}\n{hint}")));
        }

        if !archive.finish_job(claimed.id, "succeeded").await? {
            tracing::info!(job = short, "generation stopped");
            return Ok(());
        }
        let Some(data) = archive.image(claimed.id, "original").await? else {
            tracing::warn!(job = short, "image missing");
            return Err(ImageError::msg(
                "生成已完成但未取到图片存档，请检查数据库。",
            ));
        };
        tracing::info!(job = short, bytes = data.len(), cost = %generation_time, "generated");
        // 宿主单次发图限 32 MiB；仅缩小超限的发送副本，存档保留原始分辨率。
        let mut caption = format!(
            "任务 {short} · {}，用时 {generation_time}",
            backend_label(&claimed.execution_config)
        );
        let data = if data.len() > 32 * 1024 * 1024 {
            caption.push_str("（原图超过 32 MiB，已存档，发送缩略图）");
            tokio::task::spawn_blocking(move || -> image::ImageResult<Vec<u8>> {
                let preview = image::load_from_memory(&data)?
                    .thumbnail(4096, 4096)
                    .to_rgb8();
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
                    .encode_image(&preview)?;
                Ok(jpeg)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| ImageError::msg("原图已存档，但超出宿主大小限制且生成缩略图失败。"))?
        } else {
            data
        };
        send_reply_image(host, msg, caption, &data).await?;
        tracing::info!(job = short, "delivered");
        Ok(())
    }

    pub async fn status(
        &self,
        msg: &NewMessage,
        prefix: Option<&str>,
    ) -> Result<String, ImageError> {
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        if let Some(p) = prefix {
            let job = archive.owned_job_by_prefix(p, owner).await?;
            let advice = if job.state == "unknown" {
                format!("\n上游可能已执行。如需重新生成：/image retry {p}（可能重复计费）。")
            } else {
                String::new()
            };
            return Ok(format!(
                "任务 {p} 当前状态：{}。\n后端：{}{advice}",
                job.state,
                backend_label(&job.execution_config)
            ));
        }
        match archive.pending_job(owner).await {
            Ok(job) => Ok(format!(
                "待确认任务 {}，10 分钟内有效。\n后端：{}",
                &job.id.to_string()[..4],
                backend_label(&job.execution_config)
            )),
            Err(err) => {
                let rows = archive.recent_jobs(owner, 5).await?;
                if rows.is_empty() {
                    return Ok(err.0);
                }
                let tz = FixedOffset::east_opt(8 * 3600).unwrap();
                let mut lines = vec!["最近的任务（任务号：状态）：".to_owned()];
                for row in rows {
                    let local_ts = row.created_at.with_timezone(&tz).format("%m-%d %H:%M");
                    lines.push(format!("{}：{}（{local_ts}）", row.short, row.state));
                }
                Ok(lines.join("\n"))
            }
        }
    }

    pub async fn cancel(
        &self,
        msg: &NewMessage,
        prefix: Option<&str>,
    ) -> Result<String, ImageError> {
        let archive = self.archive().await?;
        let owner = self.scope(msg)?;
        let job = archive.resolve_job(prefix, owner).await?;
        let short = &job.id.to_string()[..4];
        archive.cancel(job.id, owner).await?;
        tracing::info!(job = short, "cancelled");
        Ok(format!("任务 {short} 已取消。"))
    }
}

enum ImageFailure {
    Provider(ProviderError),
    Transport(TransportError),
    Archive(ArchiveError),
    User(String),
}

pub async fn send_reply_text(
    host: &HostClient,
    msg: &NewMessage,
    text: String,
) -> Result<(), ica_ext_sdk::SdkError> {
    host.send_message(SendMessage {
        room_id: msg.room_id,
        reply_to: Some(msg.msg_id.clone()),
        text: Some(text),
        images: Vec::new(),
    })
    .await
}

async fn send_reply_image(
    host: &HostClient,
    msg: &NewMessage,
    text: String,
    bytes: &[u8],
) -> Result<(), ImageError> {
    let mime = image_mime(bytes).ok_or_else(|| ImageError::msg("不支持的回图格式。"))?;
    host.send_message(SendMessage {
        room_id: msg.room_id,
        reply_to: Some(msg.msg_id.clone()),
        text: Some(text),
        images: vec![ExtImage::from_bytes(bytes.to_vec(), mime)],
    })
    .await
    .map_err(|err| {
        tracing::warn!(%err, "image：发送生成图片失败");
        ImageError::msg("图片已生成但发送到 QQ 失败，可用 /image status 查看记录。")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn shutdown_cancels_queued_and_unclaimed_confirmations() {
        let config = std::env::temp_dir().join(format!("image-{}.toml", Uuid::new_v4()));
        let slots = GenerationSlots::new(1, 1, &config);
        let (_, _, epoch) = slots.snapshot().await;
        let SlotAcquire::Acquired(active) = slots.acquire(epoch).await else {
            panic!("initial slot")
        };
        let (queued, ()) = tokio::join!(biased; slots.acquire(epoch), slots.close());
        assert!(matches!(queued, SlotAcquire::Closed));
        assert!(active.check_enabled().await.is_err());
        drop(active);
        let (running, waiting, _) = slots.snapshot().await;
        assert_eq!((running, waiting), (0, 0));
    }

    #[tokio::test]
    async fn switching_off_invalidates_queued_confirmations_even_after_reopening() {
        let config = std::env::temp_dir().join(format!("image-{}.toml", Uuid::new_v4()));
        let slots = GenerationSlots::new(1, 1, &config);
        let (_, _, epoch) = slots.snapshot().await;
        let SlotAcquire::Acquired(active) = slots.acquire(epoch).await else {
            panic!("initial slot")
        };
        let queued = tokio::time::timeout(Duration::from_secs(2), async {
            let (queued, ()) = tokio::join!(biased; slots.acquire(epoch), async {
                assert_eq!(slots.snapshot().await.1,1);
                slots.set_enabled(false).await.unwrap();
                let restarted = GenerationSlots::new(1,1,&config);
                assert!(!restarted.enabled());
                slots.set_enabled(true).await.unwrap();
            });
            queued
        })
        .await
        .expect("off must wake the queue without waiting for active generation");
        assert!(matches!(queued, SlotAcquire::Disabled));
        assert!(active.check_enabled().await.is_err());
        let (running, waiting, next) = slots.snapshot().await;
        assert_eq!((running, waiting), (1, 0));
        drop(active);
        assert!(matches!(
            slots.acquire(next).await,
            SlotAcquire::Acquired(_)
        ));
    }

    #[test]
    fn nano_max_stays_at_4k_until_explicit_8k_and_set_can_revert_it() {
        use crate::{
            commands::{ImageCommand, parse_command},
            config::{ImageFamily, Settings},
            transport::is_allowed_endpoint,
        };
        let (settings, _) = Settings::from_toml_str("[main]").unwrap();
        let cfg = json!(settings.execution_config(ImageFamily::Gemini));
        let ImageCommand::Create { options, .. } =
            parse_command("/image nano --max 纸鹤").unwrap().unwrap()
        else {
            panic!()
        };
        let (mut exec, mut params) = select_image_model(&cfg, &options).unwrap();
        let build = |exec: &Value, params: &BTreeMap<String, String>| {
            check_backend_params(exec, params).unwrap();
            let call = gemini::call(
                "纸鹤",
                "dummy",
                exec["image_model"].as_str().unwrap(),
                &[],
                params,
                "",
            )
            .unwrap();
            assert!(is_allowed_endpoint(&call.url));
            assert!(
                call.url
                    .starts_with(&format!("{}/", exec["image_base_url"].as_str().unwrap()))
            );
            call
        };
        let normal = build(&exec, &params);
        assert_eq!(
            normal.payload["generationConfig"]["imageConfig"]["imageSize"],
            "4K"
        );
        assert_eq!(
            normal.payload["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        let mut set = |cmd: &str| {
            let ImageCommand::Set { options, .. } = parse_command(cmd).unwrap().unwrap() else {
                panic!()
            };
            let (next, patch) = select_image_model(&exec, &options).unwrap();
            exec = next;
            params.extend(patch);
            build(&exec, &params)
        };
        let large = set("/image set --res 8k");
        assert!(large.url.contains("/v1beta/"));
        assert_eq!(
            large.payload["generationConfig"]["imageConfig"]["imageSize"],
            "8K"
        );
        assert_eq!(set("/image set --max").url, normal.url);
    }
}
