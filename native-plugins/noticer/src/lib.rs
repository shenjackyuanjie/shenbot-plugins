//! Noticer ICA 外部进程插件核心库。
//!
//! 兼容原 `plugins/noticer.py` 的配置格式、HTTP API 与群聊命令语义，
//! 并在 `on_ready` 握手完成时即捕获宿主连接与房间状态，无需等待首条聊天消息。

pub mod commands;
pub mod config;
pub mod http;
pub mod idempotency;
pub mod image;
pub mod queue;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 10020;

pub const MAX_BODY_SIZE: usize = 72 * 1024 * 1024;
pub const MAX_IMAGE_SIZE: usize = 8 * 1024 * 1024;
pub const MAX_IMAGE_COUNT: usize = 9;
pub const MAX_TOTAL_IMAGE_SIZE: usize = 48 * 1024 * 1024;
pub const MAX_QUEUED_IMAGE_BYTES: usize = 128 * 1024 * 1024;

pub const SOCKET_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_QUEUE_CAPACITY: usize = 256;
pub const DEFAULT_SEND_TIMEOUT_SECONDS: f64 = 60.0;
pub const DEFAULT_RETRY_ATTEMPTS: usize = 3;
pub const DEFAULT_RETRY_DELAY_SECONDS: f64 = 1.0;

pub const IDEMPOTENCY_TTL_SECONDS: u64 = 10 * 60;
pub const IDEMPOTENCY_MAX_ENTRIES: usize = 2048;

pub const ROOM_DESCRIPTIONS: &[(&str, &str)] = &[
    ("notice", "提醒房间（用于发送一般性提醒消息）"),
    ("warning", "警告房间（用于发送警告/异常消息）"),
];

pub const API_DOCS: &str = r#"noticer - 本地 Webhook 提醒服务插件

启动本地 HTTP 服务，接收外部请求并通过 bot 发送消息到指定 QQ 群。
适用于 CI/CD、定时任务、监控告警等场景。

# 配置 (noticer.toml)

```toml
[main]
host = "127.0.0.1"   # 监听地址，默认 127.0.0.1
port = 10020         # 监听端口，默认 10020
auth_token = ""      # 可选：保护 /send、/v1/send、/status
direct_token = ""    # 必填后才启用 /v1/send/direct
queue_capacity = 256
send_timeout_seconds = 60
retry_attempts = 3       # send_message 失败后的重试次数（含首次），默认 3
retry_delay_seconds = 1.0  # 每次重试前的固定等待秒数，默认 1.0

[rooms]
notice  = { id = -111111111, desc = "项目提醒群" }
warning = { id = -222222222 }
# 可自由添加更多房间，desc 不填则自动生成 "{name} room"
```

# API

## GET / — 返回本文档
  curl http://127.0.0.1:10020/

## GET /status — 服务状态（含房间列表）
  curl http://127.0.0.1:10020/status
  → {"server":"noticer/0.4.2","status":"running","client_ready":true,"rooms":{...}}

## GET /health — 健康检查
  curl http://127.0.0.1:10020/health
  → {"status":"running","client_ready":true}

## GET /ready — 就绪检查；未就绪或队列未启动时返回 503

## POST /send — 兼容发送接口
  参数:
    room         - 房间名（必填，见 [rooms] 配置）
    room_id      - 0.4 仅为兼容保留，已弃用；请迁移到 /v1/send/direct
    message      - 消息内容（可选，支持 \n 换行；不发图片时必填）
    image        - 图片（可选）。可传 data URL/base64 字符串，或对象：
                   {"base64":"...", "type":"image/png", "as_sticker":false}
    image_base64 - 图片 base64（可选，等价于 image；需配合 image_type）
    images       - 有序多图数组（最多 9 张；不可与单图字段或贴纸字段混用）
                   元素为 data URL 或 {"base64":"...", "type":"image/png"}
    image_type   - 图片 MIME，默认 image/png；常用 image/png 或 image/jpeg
    as_sticker   - 是否作为贴纸发送，默认 false

  成功: {"status":"ok","room":"notice"}
  失败: {"error":"描述信息"}

## POST /v1/send — 严格房间名接口
  只接受配置中的 room 名；成功响应包含 request_id。
  可选请求头 Idempotency-Key，用于安全重试。

## POST /v1/send/direct — 任意当前会话接口
  只接受整数 room_id，且必须配置 direct_token 并携带：
    Authorization: Bearer <direct_token>
  文本、图片与贴纸字段和 /v1/send 相同。

  错误码:
    400 - room 缺失/未知/内容为空/图片参数无效或冲突/房间未配置
    401 - 鉴权失败（缺少或无效 Bearer Token）
    404 - bot 未加入该群
    409 - Idempotency-Key 冲突
    413 - 请求体超过 72 MiB
    415 - Content-Type 非 application/json
    500 - 发送失败
    503 - 客户端未就绪 / 队列已满 / direct API 未启用
    504 - 队列等待或发送超时
"#;
