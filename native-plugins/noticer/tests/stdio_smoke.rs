use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Command, Stdio},
    time::Duration,
};

use ica_ext_sdk::{
    HostToPlugin, NewMessage, PROTOCOL_VERSION, PluginToHost, Response, Shutdown, ShutdownReason,
};
use serde_json::json;
use uuid::Uuid;

fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn read_non_log_frame(
    stdout: &mut BufReader<std::process::ChildStdout>,
    logs: &mut Vec<String>,
) -> PluginToHost {
    let mut line = String::new();
    loop {
        line.clear();
        let n = stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "noticer-ext stdout closed unexpectedly");
        let frame: PluginToHost = serde_json::from_str(line.trim_end()).unwrap();
        if let PluginToHost::Log { message, .. } = frame {
            logs.push(message);
            continue;
        }
        return frame;
    }
}

#[test]
fn noticer_ext_stdio_handshake_http_send_command_and_serial_shutdown() {
    let port = reserve_free_port();
    let dir = std::env::temp_dir().join(format!("noticer_ext_smoke_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("noticer.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[main]
host = "127.0.0.1"
port = {port}

[rooms]
notice = {{ id = -123456, desc = "测试提醒群" }}
"#
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_noticer-ext"))
        .arg("--config")
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut logs = Vec::new();

    // 1. 验证 Hello 订阅项
    let first = read_non_log_frame(&mut stdout, &mut logs);
    match first {
        PluginToHost::Hello(h) => {
            assert_eq!(h.protocol_version, PROTOCOL_VERSION);
            assert_eq!(h.id, "noticer");
            assert_eq!(h.subscribe.commands, vec!["/noticer"]);
            assert!(h.subscribe.connection_events);
            assert!(h.subscribe.rooms_events);
        }
        other => panic!("unexpected first frame: {other:?}"),
    }

    // 2. 下发 HelloAck（已就绪 + 包含房间 -123456）
    let ack = json!({
        "type": "hello_ack",
        "client_id": "test",
        "self_id": 10001,
        "admin_list": [],
        "connection": {
            "ready": true,
            "online": true,
            "account": 10001
        },
        "rooms": [
            { "room_id": -123456, "room_name": "测试提醒群" }
        ]
    });
    writeln!(stdin, "{ack}").unwrap();
    stdin.flush().unwrap();

    // 3. 握手后立即可用：轮询 GET /ready 直到 200（无需先发聊天消息）
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{port}");
    rt.block_on(async {
        let mut ready = false;
        for _ in 0..40 {
            if let Ok(resp) = client.get(format!("{base}/ready")).send().await
                && resp.status().is_success()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            ready,
            "noticer-ext /ready did not become 200 after handshake"
        );
    });

    // 4. 在后台线程发 POST /v1/send，主线程在 stdio 上承接 SendMessage 并回执 ok
    let send_url = format!("{base}/v1/send");
    let http_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let resp = reqwest::Client::new()
                .post(send_url)
                .json(&json!({"room": "notice", "message": "hello from smoke"}))
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let body: serde_json::Value = resp.json().await.unwrap();
            (status, body)
        })
    });

    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SendMessage { req_id, message } => {
            assert_eq!(message.room_id, -123456);
            assert_eq!(message.text.as_deref(), Some("hello from smoke"));
            let resp = HostToPlugin::Response(Response {
                req_id,
                ok: true,
                result: None,
                error: None,
            });
            writeln!(stdin, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
            stdin.flush().unwrap();
        }
        other => panic!("expected send_message from HTTP /v1/send, got: {other:?}"),
    }

    assert!(
        logs.iter().any(|msg| {
            msg.contains(&format!("HTTP server started on 127.0.0.1:{port}\n"))
                && msg.contains("queue_capacity=")
                && msg.contains("\n  notice: -123456 (测试提醒群)")
        }),
        "expected single multiline startup log with vertical room list, got: {logs:?}"
    );

    let (http_status, http_body) = http_thread.join().unwrap();
    assert_eq!(http_status, reqwest::StatusCode::OK);
    assert_eq!(http_body["status"], "ok");
    assert_eq!(http_body["room"], "notice");
    assert!(http_body["request_id"].is_string());

    // 5. 测试 /noticer 群聊命令回复
    let cmd = HostToPlugin::NewMessage(NewMessage {
        room_id: -123456,
        msg_id: "m1".into(),
        sender_id: 222,
        sender_name: "u".into(),
        role: "member".into(),
        content: "/noticer".into(),
        time_ms: 1,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    writeln!(stdin, "{}", serde_json::to_string(&cmd).unwrap()).unwrap();
    stdin.flush().unwrap();

    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SendMessage { req_id, message } => {
            assert_eq!(message.room_id, -123456);
            assert_eq!(message.reply_to.as_deref(), Some("m1"));
            assert!(message.text.as_deref().is_some_and(
                |t| t.contains("Noticer 本地提醒服务") && t.contains("客户端就绪: ✅")
            ));
            let resp = HostToPlugin::Response(Response {
                req_id,
                ok: true,
                result: None,
                error: None,
            });
            writeln!(stdin, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
            stdin.flush().unwrap();
        }
        other => panic!("expected command reply send_message, got: {other:?}"),
    }

    // 6. 停机退出并验证端口释放且无多余 stderr 输出
    let shutdown = HostToPlugin::Shutdown(Shutdown {
        reason: ShutdownReason::Reload,
        grace_ms: 5000,
    });
    writeln!(stdin, "{}", serde_json::to_string(&shutdown).unwrap()).unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "noticer-ext exited with {}",
        output.status
    );
    assert!(
        output.stderr.is_empty(),
        "expected zero raw stderr logging, got: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "port {port} should be cleanly released after shutdown"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
