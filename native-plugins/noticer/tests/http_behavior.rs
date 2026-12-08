use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ica_ext_sdk::{ConnectionState, Room, SdkError, SendMessage};
use noticer_ext::{
    config::Config,
    http::{AppState, build_router},
    idempotency::IdempotencyStore,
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

fn sample_config(auth_token: &str, direct_token: &str, queue_capacity: usize) -> Config {
    let toml = format!(
        r#"
[main]
host = "127.0.0.1"
port = 10020
auth_token = "{auth_token}"
direct_token = "{direct_token}"
queue_capacity = {queue_capacity}
send_timeout_seconds = 5
retry_attempts = 2
retry_delay_seconds = 0.01

[rooms]
notice = {{ id = -10001, desc = "项目提醒群" }}
"#
    );
    Config::load_from_str(&toml).unwrap().0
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

async fn read_json(resp: axum::response::Response) -> (StatusCode, axum::http::HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    (status, headers, value)
}

#[tokio::test]
async fn ready_on_handshake_auth_strict_json_idempotency_and_retry() {
    let config = Arc::new(sample_config("tok-auth", "tok-direct", 8));
    let runtime = Arc::new(RuntimeState::new());
    let queue = SendQueue::new(config.queue_capacity, config.send_timeout());
    let worker = queue.start_worker(runtime.clone(), config.clone());
    let idempotency = Arc::new(IdempotencyStore::default());
    let app = build_router(AppState {
        config,
        runtime: runtime.clone(),
        queue: queue.clone(),
        idempotency,
    });

    // 握手前 /ready 应返回 503
    let (status, _, body) = read_json(
        app.clone()
            .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["client_ready"], false);

    // 模拟 on_ready 握手捕获宿主与房间列表后立即可用，无需等待聊天消息
    let sender = MockSender::new(1); // 首次失败，第 2 次重试成功
    runtime.set_ready(
        sender.clone(),
        ConnectionState {
            ready: true,
            online: true,
            account: Some(10001),
            generation: 1,
        },
        vec![test_room(-10001), test_room(-20002)],
    );

    let (status, _, body) = read_json(
        app.clone()
            .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ready");

    // /status 需要 auth_token
    let (status, headers, _) = read_json(
        app.clone()
            .oneshot(Request::get("/status").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(headers.get(header::WWW_AUTHENTICATE).unwrap(), "Bearer");

    let (status, _, status_body) = read_json(
        app.clone()
            .oneshot(
                Request::get("/status")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_body["rooms"]["notice"]["configured"], true);
    assert_eq!(status_body["rooms"]["warning"]["configured"], false);

    // 严格 JSON 拒绝 NaN 与非法 Content-Type
    let (status, _, _) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let (status, _, err_body) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"room":"notice","message":NaN}"#))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err_body["error"]["code"], "invalid_json");

    // 幂等发送：首次触发重试后成功，重复同 key 同内容去重返回同一 request_id，不同内容返回 409
    let png_b64 = STANDARD.encode(PNG_BYTES);
    let payload = json!({
        "room": "notice",
        "message": "构建完成",
        "image": { "base64": png_b64, "type": "image/png", "as_sticker": true }
    })
    .to_string();

    let (status, _, first) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("Idempotency-Key", "deploy-42")
                    .body(Body::from(payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let req_id = first["request_id"].as_str().unwrap().to_owned();

    let (status, _, second) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("Idempotency-Key", "deploy-42")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["request_id"], req_id);
    let sent = sender.snapshot();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].room_id, -10001);
    assert!(sent[0].images[0].as_sticker);

    let (status, _, conflict) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("Idempotency-Key", "deploy-42")
                    .body(Body::from(r#"{"room":"notice","message":"changed"}"#))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");

    // /v1/send/direct 使用 direct_token 且校验会话内房间存在性
    let (status, _, _) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send/direct")
                    .header(header::AUTHORIZATION, "Bearer tok-auth")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"room_id":-20002,"message":"hi"}"#))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, not_joined) = read_json(
        app.clone()
            .oneshot(
                Request::post("/v1/send/direct")
                    .header(header::AUTHORIZATION, "Bearer tok-direct")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"room_id":-99999,"message":"hi"}"#))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(not_joined["error"]["code"], "room_not_found");

    // 连接断开后实时变为未就绪（503）
    runtime.set_connection(ConnectionState {
        ready: false,
        online: false,
        account: Some(10001),
        generation: 2,
    });
    let (status, _, _) = read_json(
        app.clone()
            .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // 405 与 404 语义
    let (status, _, _) = read_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/send")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let (status, _, _) = read_json(
        app.oneshot(Request::get("/missing").body(Body::empty()).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    queue.stop_accepting();
    worker.await.unwrap();
}

#[tokio::test]
async fn queue_backpressure_and_graceful_shutdown_release_port() {
    let config = Arc::new(sample_config("", "", 1));
    let runtime = Arc::new(RuntimeState::new());
    let (sender, unblock) = MockSender::blocking();
    runtime.set_ready(
        sender,
        ConnectionState {
            ready: true,
            online: true,
            account: Some(10001),
            generation: 1,
        },
        vec![test_room(-10001)],
    );

    let queue = SendQueue::new(config.queue_capacity, config.send_timeout());
    let worker = queue.start_worker(runtime.clone(), config.clone());
    let router = build_router(AppState {
        config,
        runtime,
        queue: queue.clone(),
        idempotency: Arc::new(IdempotencyStore::default()),
    });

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

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 第 1 个请求进入 worker 阻塞执行，第 2 个占满容量为 1 的队列，第 3 个应立返 503 + Retry-After: 1
    let req1 = tokio::spawn({
        let client = client.clone();
        let url = format!("{base}/send");
        async move {
            client
                .post(url)
                .json(&json!({"room": "notice", "message": "m1"}))
                .send()
                .await
                .unwrap()
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let req2 = tokio::spawn({
        let client = client.clone();
        let url = format!("{base}/send");
        async move {
            client
                .post(url)
                .json(&json!({"room": "notice", "message": "m2"}))
                .send()
                .await
                .unwrap()
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let resp3 = client
        .post(format!("{base}/send"))
        .json(&json!({"room": "notice", "message": "m3"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp3.headers().get("retry-after").unwrap(), "1");

    // 停机时：排队未开始的 req2 立即收到 503，在途 req1 放行完成后正常返回 200，随后端口立即可重绑
    queue.stop_accepting();
    let _ = shutdown_tx.send(());
    let _ = unblock.send(());

    let r1 = req1.await.unwrap();
    let r2 = req2.await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r2.status(), StatusCode::SERVICE_UNAVAILABLE);

    worker.await.unwrap();
    server.await.unwrap();

    // 验证 serial 热切前提：原端口已被干净释放
    let rebound = TcpListener::bind(addr).await;
    assert!(
        rebound.is_ok(),
        "port {addr} should be released after graceful shutdown"
    );
}
