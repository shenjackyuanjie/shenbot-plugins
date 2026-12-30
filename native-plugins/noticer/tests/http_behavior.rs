use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ica_ext_sdk::{ConnectionState, Room, SdkError, SendMessage};
use noticer_ext::{
    ask::{AskInbound, AskStore},
    config::Config,
    http::{AppState, build_router},
    queue::{MessageSender, RuntimeState, SendQueue},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::oneshot};
use tower::ServiceExt;

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

#[derive(Default)]
struct MockSender {
    sent: Mutex<Vec<SendMessage>>,
    fail_times: AtomicUsize,
    block_rx: Mutex<Option<oneshot::Receiver<()>>>,
}

impl MockSender {
    fn new(fail_times: usize) -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            fail_times: AtomicUsize::new(fail_times),
            block_rx: Mutex::new(None),
        })
    }

    fn blocking() -> (Arc<Self>, oneshot::Sender<()>) {
        let (tx, rx) = oneshot::channel();
        let sender = Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            fail_times: AtomicUsize::new(0),
            block_rx: Mutex::new(Some(rx)),
        });
        (sender, tx)
    }

    fn snapshot(&self) -> Vec<SendMessage> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl MessageSender for MockSender {
    async fn send_message(&self, message: SendMessage) -> Result<(), SdkError> {
        let rx = self.block_rx.lock().unwrap().take();
        if let Some(rx) = rx {
            let _ = rx.await;
        }
        let remaining = self.fail_times.load(Ordering::Acquire);
        if remaining > 0 {
            self.fail_times.fetch_sub(1, Ordering::AcqRel);
            return Err(SdkError::Rejected("transient bridge failure".into()));
        }
        self.sent.lock().unwrap().push(message);
        Ok(())
    }
}

fn sample_config(token: &str, queue_capacity: usize) -> Config {
    let toml = format!(
        r#"
[noticer]
host = "127.0.0.1"
port = 10020
token = "{token}"
queue_capacity = {queue_capacity}
send_timeout_seconds = 5
retry_attempts = 2
retry_delay_seconds = 0.01

[noticer.rooms.notice]
room_id = -10001
description = "项目提醒群"
"#
    );
    let (config, _) = Config::load_from_str(&toml).unwrap();
    config.validate().unwrap();
    config
}

fn open_legacy_config(queue_capacity: usize) -> Config {
    let toml = format!(
        r#"
[main]
host = "127.0.0.1"
port = 10020
queue_capacity = {queue_capacity}
send_timeout_seconds = 5
retry_attempts = 2
retry_delay_seconds = 0.01

[rooms]
notice = {{ id = -10001, desc = "项目提醒群" }}
"#
    );
    let (config, _) = Config::load_from_str(&toml).unwrap();
    config.validate().unwrap();
    config
}

fn test_room(room_id: i64) -> Room {
    Room {
        room_id,
        room_name: format!("room-{room_id}"),
        utime: 0,
        unread_count: 0,
        priority: 0,
    }
}

fn ready_connection() -> ConnectionState {
    ConnectionState {
        ready: true,
        online: true,
        account: Some(10001),
        generation: 1,
    }
}

struct Service {
    app: Router,
    runtime: Arc<RuntimeState>,
    queue: Arc<SendQueue>,
    asks: Arc<AskStore>,
    worker: tokio::task::JoinHandle<()>,
}

fn start_service(config: Config) -> Service {
    let config = Arc::new(config);
    let runtime = Arc::new(RuntimeState::new());
    let queue = SendQueue::new(
        config.settings.queue_capacity,
        config.send_timeout(),
        config.settings.max_queued_image_bytes,
    );
    let asks = Arc::new(AskStore::default());
    let worker = queue.start_worker(runtime.clone(), config.clone(), asks.clone());
    let app = build_router(AppState::new(
        config.clone(),
        runtime.clone(),
        queue.clone(),
        asks.clone(),
    ));
    Service {
        app,
        runtime,
        queue,
        asks,
        worker,
    }
}

async fn read_json(resp: axum::response::Response) -> (StatusCode, HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, value)
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

fn get_auth(path: &str, token: &str) -> Request<Body> {
    Request::get(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn post_auth(path: &str, token: &str, body: String) -> Request<Body> {
    Request::post(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn ready_status_send_idempotency_retry_and_direct_directory() {
    let svc = start_service(sample_config("tok-secret", 8));
    let app = svc.app.clone();
    let token = "tok-secret";

    // 握手前未就绪；on_ready 捕获宿主与房间目录后立即可用。
    let (status, _, _) = read_json(app.clone().oneshot(get("/ready")).await.unwrap()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let sender = MockSender::new(1); // 首次明确失败，第 2 次重试成功
    svc.runtime.set_ready(
        sender.clone(),
        Some(10001),
        ready_connection(),
        vec![test_room(-10001), test_room(-20002)],
    );
    let (status, _, _) = read_json(app.clone().oneshot(get("/ready")).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    // /status 与 /config 强制 Bearer，且不回显令牌。
    let (status, headers, body) =
        read_json(app.clone().oneshot(get("/status")).await.unwrap()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(headers.get(header::WWW_AUTHENTICATE).unwrap(), "Bearer");
    assert_eq!(body["error"]["code"], "unauthorized");
    let (status, _, status_body) = read_json(
        app.clone()
            .oneshot(get_auth("/status", token))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_body["server"], "noticer/0.5.0");
    assert_eq!(status_body["account"]["uin"], 10001);
    assert_eq!(status_body["account"]["ready"], true);
    assert_eq!(status_body["rooms"]["notice"]["in_directory"], true);
    assert!(!status_body.to_string().contains(token));
    let (status, _, config_body) = read_json(
        app.clone()
            .oneshot(get_auth("/config", token))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config_body["security"]["tokens_exposed"], false);
    assert_eq!(config_body["asks"]["default_timeout_seconds"], 300.0);
    assert_eq!(config_body["rooms"]["notice"]["room_id"], -10001);
    assert!(!config_body.to_string().contains(token));

    // 未知房间名给出 400 unknown_room；skill 依靠它提示拼写错误。
    let (status, _, unknown) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/send",
                token,
                r#"{"room":"nope","message":"x"}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(unknown["error"]["code"], "unknown_room");

    // 幂等发送：首次触发重试后成功；同键同内容复用 request_id 不重复发送；不同内容 409。
    let png_b64 = STANDARD.encode(PNG_BYTES);
    let payload = json!({
        "room": "notice",
        "message": "构建完成",
        "image": { "base64": png_b64, "type": "image/png", "as_sticker": true }
    })
    .to_string();
    let idempotent_request = |body: String| {
        Request::post("/v1/send")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", "deploy-42")
            .body(Body::from(body))
            .unwrap()
    };
    let (status, _, first) = read_json(
        app.clone()
            .oneshot(idempotent_request(payload.clone()))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {first}");
    assert_eq!(first["room"], "notice");
    let req_id = first["request_id"].as_str().unwrap().to_owned();
    let (status, _, second) = read_json(
        app.clone()
            .oneshot(idempotent_request(payload))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["request_id"], req_id);
    let sent = sender.snapshot();
    assert_eq!(sent.len(), 1, "幂等重放不得重复发送");
    assert_eq!(sent[0].room_id, -10001);
    assert_eq!(sent[0].text.as_deref(), Some("构建完成"));
    assert!(sent[0].images[0].as_sticker);
    let (status, _, conflict) = read_json(
        app.clone()
            .oneshot(idempotent_request(
                r#"{"room":"notice","message":"changed"}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");

    // 直发使用同一账号令牌，只接受当前会话目录内的房间。
    let (status, _, direct) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/send/direct",
                token,
                r#"{"room_id":-20002,"message":"hi"}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(direct["room_id"], -20002);
    let (status, _, not_joined) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/send/direct",
                token,
                r#"{"room_id":-99999,"message":"hi"}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(not_joined["error"]["code"], "room_not_found");

    // 连接断开后实时变为未就绪。
    svc.runtime.set_connection(ConnectionState {
        ready: false,
        online: false,
        account: Some(10001),
        generation: 2,
    });
    let (status, _, _) = read_json(app.oneshot(get("/ready")).await.unwrap()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    svc.queue.stop_accepting();
    svc.worker.await.unwrap();
}

fn inbound(
    room_id: i64,
    msg_id: &str,
    sender_id: i64,
    sender_name: &str,
    content: &str,
    is_self: bool,
    reply_to_msg_id: Option<&str>,
) -> AskInbound {
    AskInbound {
        room_id,
        msg_id: msg_id.to_owned(),
        sender_id,
        sender_name: sender_name.to_owned(),
        content: content.to_owned(),
        is_self,
        reply_to_msg_id: reply_to_msg_id.map(str::to_owned),
    }
}

#[tokio::test]
async fn ask_matches_echo_reply_responders_and_streams_terminal_snapshot() {
    let svc = start_service(sample_config("tok-ask", 8));
    let app = svc.app.clone();
    let token = "tok-ask";
    let sender = MockSender::new(0);
    svc.runtime.set_ready(
        sender.clone(),
        Some(10001),
        ready_connection(),
        vec![test_room(-10001), test_room(55555)],
    );

    // 群聊提问：带 responders 白名单与等待超时。
    let (status, _, created) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/ask",
                token,
                r#"{"room":"notice","message":"确认部署?","timeout_seconds":30,"responders":[20002]}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {created}");
    let ask_id = created["ask_id"].as_str().unwrap().to_owned();
    assert_eq!(sender.snapshot()[0].text.as_deref(), Some("确认部署?"));
    let snapshot_path = format!("/v1/asks/{ask_id}");
    let snapshot_state = || async {
        let (status, _, snap) = read_json(
            app.clone()
                .oneshot(get_auth(&snapshot_path, token))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        snap
    };

    // 同房间第二个未决提问返回 409 ask_pending。
    let (status, _, pending) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/ask",
                token,
                r#"{"room":"notice","message":"再来一个"}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(pending["error"]["code"], "ask_pending");

    // 未绑定提问消息前、引用错楼、不在 responders 名单、已撤回的消息都不算回复。
    svc.asks.receive(&inbound(
        -10001,
        "u0",
        20002,
        "值班员",
        "抢答",
        false,
        Some("prompt-1"),
    ));
    svc.asks.receive(&inbound(
        -10001,
        "prompt-1",
        10001,
        "bot",
        "确认部署?",
        true,
        None,
    ));
    svc.asks.receive(&inbound(
        -10001,
        "u1",
        20002,
        "值班员",
        "回复错楼",
        false,
        Some("other"),
    ));
    svc.asks.receive(&inbound(
        -10001,
        "u2",
        30003,
        "路人",
        "可以",
        false,
        Some("prompt-1"),
    ));
    svc.asks.note_recalled("recalled-1");
    svc.asks.receive(&inbound(
        -10001,
        "recalled-1",
        20002,
        "值班员",
        "撤回的回复",
        false,
        Some("prompt-1"),
    ));
    assert_eq!(snapshot_state().await["state"], "pending");

    // 首个有效回复定案，后续回复忽略。
    svc.asks.receive(&inbound(
        -10001,
        "u3",
        20002,
        "值班员",
        "可以，发吧",
        false,
        Some("prompt-1"),
    ));
    svc.asks.receive(&inbound(
        -10001,
        "u4",
        20002,
        "值班员",
        "改主意了",
        false,
        Some("prompt-1"),
    ));
    let snap = snapshot_state().await;
    assert_eq!(snap["state"], "answered");
    assert_eq!(snap["answer"]["text"], "可以，发吧");
    assert_eq!(snap["answer"]["sender_id"], 20002);
    assert_eq!(snap["answer"]["message_id"], "u3");

    // 私聊直发：认对端在待答期间的下一条消息（不需要引用）。
    let (status, _, created) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/ask/direct",
                token,
                r#"{"room_id":55555,"message":"私聊确认"}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {created}");
    assert_eq!(created["room_id"], 55555);
    let private_id = created["ask_id"].as_str().unwrap().to_owned();
    svc.asks.receive(&inbound(
        55555,
        "prompt-private",
        10001,
        "bot",
        "私聊确认",
        true,
        None,
    ));
    svc.asks
        .receive(&inbound(55555, "dm-1", 88888, "好友", "好的", false, None));
    let (_, _, snap) = read_json(
        app.clone()
            .oneshot(get_auth(&format!("/v1/asks/{private_id}"), token))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(snap["state"], "answered");
    assert_eq!(snap["answer"]["text"], "好的");

    // 未决提问的 SSE 先推当前 pending 快照，cancel 后收到 cancelled 终态并结束。
    let (status, _, created) = read_json(
        app.clone()
            .oneshot(post_auth(
                "/v1/ask",
                token,
                r#"{"room":"notice","message":"还在吗?","timeout_seconds":60}"#.to_owned(),
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {created}");
    let third_id = created["ask_id"].as_str().unwrap().to_owned();
    let response = app
        .clone()
        .oneshot(get_auth(&format!("/v1/asks/{third_id}/events"), token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let collect =
        tokio::spawn(async move { to_bytes(response.into_body(), 1024 * 1024).await.unwrap() });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let (status, _, cancelled) = read_json(
        app.clone()
            .oneshot(
                Request::post(format!("/v1/asks/{third_id}/cancel"))
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["state"], "cancelled");
    let bytes = collect.await.unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(
        text.contains("\"state\":\"pending\""),
        "expected initial pending snapshot: {text}"
    );
    assert!(
        text.contains("\"state\":\"cancelled\""),
        "expected cancelled terminal SSE: {text}"
    );
    assert_eq!(
        snapshot_state().await["state"],
        "answered",
        "旧快照不应被第三个提问覆盖"
    );
    svc.queue.stop_accepting();
    svc.worker.await.unwrap();
}

#[tokio::test]
async fn legacy_config_maps_tokens_and_open_mode_stays_valid() {
    let (legacy, _) = Config::load_from_str(
        r#"
[main]
host = "127.0.0.1"
port = 10020
auth_token = "legacy-a"
direct_token = "legacy-b"
queue_capacity = 4
send_timeout_seconds = 5
retry_attempts = 1
retry_delay_seconds = 0.01

[rooms]
notice = { id = -10001, desc = "旧配置提醒群" }
"#,
    )
    .unwrap();
    legacy.validate().unwrap();
    assert!(legacy.token_matches("legacy-a") && legacy.token_matches("legacy-b"));
    assert!(!legacy.token_matches("other"));
    assert_eq!(legacy.rooms["notice"].room_id, -10001);
    assert_eq!(legacy.rooms["notice"].description, "旧配置提醒群");

    // 旧配置两枚令牌都为空时保持旧版免鉴权行为。
    let (open, _) = Config::load_from_str("[main]\nhost = \"127.0.0.1\"\n").unwrap();
    open.validate().unwrap();
    assert!(!open.auth_required);

    // 新格式缺少令牌或限额非法时服务不启动；错误与 Debug 输出不泄露令牌。
    let secret = "super-secret-token-value";
    let (missing, _) = Config::load_from_str("[noticer]\nhost = \"127.0.0.1\"\n").unwrap();
    assert!(missing.validate().is_err());
    let (invalid, _) = Config::load_from_str(&format!(
        "[noticer]\ntoken = \"{secret}\"\nqueue_capacity = 0\n"
    ))
    .unwrap();
    let error = invalid.validate().unwrap_err().to_string();
    assert!(error.contains("queue_capacity") && !error.contains(secret));
    assert!(
        !format!("{invalid:?}").contains(secret) && !format!("{legacy:?}").contains("legacy-a")
    );
}

#[tokio::test]
async fn queue_backpressure_and_graceful_shutdown_release_port() {
    let config = Arc::new(open_legacy_config(1));
    let runtime = Arc::new(RuntimeState::new());
    let (sender, unblock) = MockSender::blocking();
    runtime.set_ready(
        sender,
        Some(10001),
        ready_connection(),
        vec![test_room(-10001)],
    );
    let queue = SendQueue::new(
        config.settings.queue_capacity,
        config.send_timeout(),
        config.settings.max_queued_image_bytes,
    );
    let asks = Arc::new(AskStore::default());
    let worker = queue.start_worker(runtime.clone(), config.clone(), asks.clone());
    let router = build_router(AppState::new(config, runtime, queue.clone(), asks));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");

    // 旧版免鉴权 /send：容量为 1；第 1 个在途阻塞，第 2 个排队，第 3 个立返 503。
    let post = |client: reqwest::Client, message: &'static str| {
        let url = format!("{base}/send");
        tokio::spawn(async move {
            client
                .post(url)
                .json(&json!({"room": "notice", "message": message}))
                .send()
                .await
                .unwrap()
        })
    };
    let req1 = post(client.clone(), "m1");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let req2 = post(client.clone(), "m2");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let resp3 = client
        .post(format!("{base}/send"))
        .json(&json!({"room": "notice", "message": "m3"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp3.headers().get("retry-after").unwrap(), "1");

    // 停机时：排队未开始的 req2 立即收到 503，在途 req1 放行完成后正常返回 200，随后端口立即可重绑。
    queue.stop_accepting();
    let _ = shutdown_tx.send(());
    let _ = unblock.send(());
    let r1 = req1.await.unwrap();
    let r2 = req2.await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::SERVICE_UNAVAILABLE);
    worker.await.unwrap();
    server.await.unwrap();
    assert!(
        TcpListener::bind(addr).await.is_ok(),
        "port {addr} should be released after graceful shutdown"
    );
}
