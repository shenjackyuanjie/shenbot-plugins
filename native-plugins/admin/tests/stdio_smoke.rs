use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

use ica_ext_sdk::{
    HostToPlugin, JoinRequest, NewMessage, PROTOCOL_VERSION, PluginToHost, Response, Room,
    Shutdown, ShutdownReason,
};
use serde_json::json;
use uuid::Uuid;

fn read_non_log_frame(
    stdout: &mut BufReader<std::process::ChildStdout>,
    logs: &mut Vec<String>,
) -> PluginToHost {
    let mut line = String::new();
    loop {
        line.clear();
        let n = stdout.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "unexpected EOF while waiting for plugin frame");
        let frame: PluginToHost = serde_json::from_str(line.trim_end()).expect("valid JSON frame");
        if let PluginToHost::Log { message, .. } = frame {
            logs.push(message);
            continue;
        }
        return frame;
    }
}

fn send_frame(stdin: &mut std::process::ChildStdin, value: &impl serde::Serialize) {
    writeln!(stdin, "{}", serde_json::to_string(value).unwrap()).unwrap();
    stdin.flush().unwrap();
}

#[test]
fn admin_ext_stdio_smoke_covers_group_door_bridge_query_sign_and_shutdown() {
    let dir = std::env::temp_dir().join(format!("admin_ext_smoke_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("group_door.toml");
    std::fs::write(
        &cfg_path,
        r#"
[main]
default_mute_duration = "2d"

[request_forward]
rules = [{ receive = 10001, send = 20002 }]

[mute]
rules = [{ room = 10001, duration = "6h" }]
"#,
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_admin-ext"))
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

    // 1. 握手 Hello
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let hello: PluginToHost = serde_json::from_str(line.trim_end()).unwrap();
    match hello {
        PluginToHost::Hello(h) => {
            assert_eq!(h.protocol_version, PROTOCOL_VERSION);
            assert_eq!(h.id, "admin");
            assert!(h.subscribe.all_messages);
            assert!(h.subscribe.system_messages);
            assert!(h.subscribe.join_requests);
            assert!(h.subscribe.rooms_events);
            assert!(h.subscribe.connection_events);
        }
        other => panic!("unexpected first frame: {other:?}"),
    }

    let ack = json!({
        "type": "hello_ack",
        "client_id": "test",
        "self_id": 10000,
        "admin_list": [999],
        "connection": {
            "ready": true,
            "online": true,
            "account": 10000
        },
        "rooms": [
            { "room_id": -10001, "room_name": "源群", "utime": 1000 },
            { "room_id": -20002, "room_name": "审核群", "utime": 2000 }
        ]
    });
    send_frame(&mut stdin, &ack);

    // 2. group_door 加群申请转发
    let join_req = HostToPlugin::JoinRequest(JoinRequest {
        comment: "测试申请".into(),
        group_id: Some(10001),
        group_name: "源群".into(),
        user_id: 55555,
        nickname: "新用户".into(),
        request_type: "group".into(),
        post_type: "request".into(),
        sub_type: "add".into(),
        time: 100,
        tips: String::new(),
        flag: "req-flag".into(),
        source: String::new(),
        self_id: Some(10000),
        age: None,
        sex: None,
    });
    send_frame(&mut stdin, &join_req);
    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SendMessage { req_id, message } => {
            assert_eq!(message.room_id, -20002);
            let text = message.text.as_deref().unwrap_or("");
            assert!(text.contains("🚪 收到加群申请"));
            assert!(text.contains("源群 (10001)"));
            assert!(text.contains("新用户 (55555)"));
            send_frame(
                &mut stdin,
                &HostToPlugin::Response(Response {
                    req_id,
                    ok: true,
                    result: None,
                    error: None,
                }),
            );
        }
        other => panic!("expected forwarded join request message, got: {other:?}"),
    }

    // 3. group_door 新入群自动禁言（重复投递同一 msg_id 只禁言一次）
    let join_notice = HostToPlugin::NewMessage(NewMessage {
        room_id: -10001,
        msg_id: "1700000000-10001-55555".into(),
        sender_id: 0,
        sender_name: String::new(),
        role: String::new(),
        content: "新用户(55555) 加入了本群".into(),
        time_ms: 101,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    send_frame(&mut stdin, &join_notice);
    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SetGroupBan {
            req_id,
            room_id,
            user_id,
            duration,
        } => {
            assert_eq!(room_id, -10001);
            assert_eq!(user_id, 55555);
            assert_eq!(duration, 6 * 3600);
            send_frame(
                &mut stdin,
                &HostToPlugin::Response(Response {
                    req_id,
                    ok: true,
                    result: None,
                    error: None,
                }),
            );
        }
        other => panic!("expected set_group_ban, got: {other:?}"),
    }
    // 再发一次同 msg_id，紧接着发一个非管理员 /bot-history（应静默）与管理员 /bot-search（测试错误脱敏）
    send_frame(&mut stdin, &join_notice);
    send_frame(
        &mut stdin,
        &HostToPlugin::NewMessage(NewMessage {
            room_id: -10001,
            msg_id: "non-admin".into(),
            sender_id: 202,
            sender_name: "普通成员".into(),
            role: "member".into(),
            content: "/bot-history".into(),
            time_ms: 102,
            is_from_self: false,
            is_admin: false,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }),
    );
    send_frame(
        &mut stdin,
        &HostToPlugin::NewMessage(NewMessage {
            room_id: -10001,
            msg_id: "admin-search".into(),
            sender_id: 999,
            sender_name: "管理员".into(),
            role: "admin".into(),
            content: "/bot-search 关键词".into(),
            time_ms: 103,
            is_from_self: false,
            is_admin: true,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }),
    );

    // 下一个非日志帧应直接是 SearchMessages（说明重复入群通知和非管理员命令都未发出动作）
    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SearchMessages {
            req_id,
            room_id,
            keyword,
            ..
        } => {
            assert_eq!(room_id, -10001);
            assert_eq!(keyword, "关键词");
            send_frame(
                &mut stdin,
                &HostToPlugin::Response(Response {
                    req_id,
                    ok: false,
                    result: None,
                    error: Some("secret-token-should-not-leak".into()),
                }),
            );
        }
        other => panic!("expected search_messages, got: {other:?}"),
    }
    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SendMessage { req_id, message } => {
            let text = message.text.as_deref().unwrap_or("");
            assert!(text.contains("查询失败"));
            assert!(!text.contains("secret-token"));
            send_frame(
                &mut stdin,
                &HostToPlugin::Response(Response {
                    req_id,
                    ok: true,
                    result: None,
                    error: None,
                }),
            );
        }
        other => panic!("expected redacted failure reply, got: {other:?}"),
    }

    // 4. sign /bot-sign help + RoomsUpdated + Shutdown
    send_frame(
        &mut stdin,
        &HostToPlugin::RoomsUpdated {
            rooms: vec![Room {
                room_id: -10001,
                room_name: "源群".into(),
                utime: 3000,
                unread_count: 0,
                priority: 0,
            }],
        },
    );
    send_frame(
        &mut stdin,
        &HostToPlugin::NewMessage(NewMessage {
            room_id: -10001,
            msg_id: "sign-help".into(),
            sender_id: 999,
            sender_name: "管理员".into(),
            role: "admin".into(),
            content: "/bot-sign help".into(),
            time_ms: 104,
            is_from_self: false,
            is_admin: true,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }),
    );
    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SendMessage { req_id, message } => {
            assert_eq!(message.reply_to.as_deref(), Some("sign-help"));
            assert!(
                message
                    .text
                    .as_deref()
                    .is_some_and(|t| t.contains("/bot-sign want"))
            );
            send_frame(
                &mut stdin,
                &HostToPlugin::Response(Response {
                    req_id,
                    ok: true,
                    result: None,
                    error: None,
                }),
            );
        }
        other => panic!("expected sign help reply, got: {other:?}"),
    }

    send_frame(
        &mut stdin,
        &HostToPlugin::Shutdown(Shutdown {
            reason: ShutdownReason::Reload,
            grace_ms: 5000,
        }),
    );
    drop(stdin);

    let status = child.wait().unwrap();
    assert!(status.success(), "admin-ext exited with {status}");
    assert!(
        logs.iter().all(|log| !log.contains("secret-token")),
        "host logs leaked secret error payload: {logs:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn admin_ext_runs_cleanly_without_group_door_config() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_admin-ext"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut logs = Vec::new();

    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let hello: PluginToHost = serde_json::from_str(line.trim_end()).unwrap();
    assert!(matches!(hello, PluginToHost::Hello(_)));

    let ack = json!({
        "type": "hello_ack",
        "client_id": "test",
        "self_id": 10000,
        "admin_list": [999],
        "connection": { "ready": true, "online": true, "account": 10000 },
        "rooms": []
    });
    send_frame(&mut stdin, &ack);

    send_frame(
        &mut stdin,
        &HostToPlugin::NewMessage(NewMessage {
            room_id: -1,
            msg_id: "m-help".into(),
            sender_id: 999,
            sender_name: "管理员".into(),
            role: "admin".into(),
            content: "/bot-sign".into(),
            time_ms: 1,
            is_from_self: false,
            is_admin: true,
            is_reply: false,
            reply_to: None,
            files: Vec::new(),
        }),
    );
    match read_non_log_frame(&mut stdout, &mut logs) {
        PluginToHost::SendMessage { req_id, message } => {
            assert!(
                message
                    .text
                    .as_deref()
                    .is_some_and(|t| t.contains("bot sign"))
            );
            send_frame(
                &mut stdin,
                &HostToPlugin::Response(Response {
                    req_id,
                    ok: true,
                    result: None,
                    error: None,
                }),
            );
        }
        other => panic!("expected sign help reply, got: {other:?}"),
    }

    send_frame(
        &mut stdin,
        &HostToPlugin::Shutdown(Shutdown {
            reason: ShutdownReason::HostExit,
            grace_ms: 5000,
        }),
    );
    drop(stdin);

    let status = child.wait().unwrap();
    assert!(status.success(), "admin-ext exited with {status}");
}
