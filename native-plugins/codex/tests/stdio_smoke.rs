use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

use ica_ext_sdk::{
    HostToPlugin, NewMessage, PROTOCOL_VERSION, PluginToHost, Shutdown, ShutdownReason,
};
use serde_json::json;
use uuid::Uuid;

#[test]
fn codex_ext_handles_handshake_help_whitelist_and_shutdown() {
    let dir = std::env::temp_dir().join(format!("codex_ext_smoke_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("codex.toml");
    std::fs::write(&cfg_path, "[main]\nallowed_groups = [123456]\n").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_codex-ext"))
        // 握手后会启动额度轮询，测试即使延迟也不能读取宿主登录信息。
        .env("DSH_HOME", &dir)
        .arg("--config")
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let hello: PluginToHost = serde_json::from_str(line.trim_end()).unwrap();
    match hello {
        PluginToHost::Hello(h) => {
            assert_eq!(h.protocol_version, PROTOCOL_VERSION);
            assert_eq!(h.id, "codex");
            assert_eq!(h.subscribe.commands, vec!["/codex"]);
            assert!(h.subscribe.connection_events);
        }
        other => panic!("unexpected first frame: {other:?}"),
    }

    let ack = json!({
        "type": "hello_ack",
        "client_id": "test",
        "self_id": 10001,
        "admin_list": [999],
        "connection": {
            "ready": true,
            "online": true,
            "account": 10001
        },
        "rooms": []
    });
    writeln!(stdin, "{ack}").unwrap();
    stdin.flush().unwrap();

    // 非白名单群消息应被忽略，白名单群 /codex help 应立即返回帮助
    let ignored = HostToPlugin::NewMessage(NewMessage {
        room_id: -999999,
        msg_id: "m0".into(),
        sender_id: 222,
        sender_name: "u".into(),
        role: "member".into(),
        content: "/codex help".into(),
        time_ms: 1,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    let allowed = HostToPlugin::NewMessage(NewMessage {
        room_id: -123456,
        msg_id: "m1".into(),
        sender_id: 222,
        sender_name: "u".into(),
        role: "member".into(),
        content: "/codex help".into(),
        time_ms: 2,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    writeln!(stdin, "{}", serde_json::to_string(&ignored).unwrap()).unwrap();
    writeln!(stdin, "{}", serde_json::to_string(&allowed).unwrap()).unwrap();
    stdin.flush().unwrap();

    let frame = loop {
        line.clear();
        stdout.read_line(&mut line).unwrap();
        let frame: PluginToHost = serde_json::from_str(line.trim_end()).unwrap();
        if matches!(frame, PluginToHost::Log { .. }) {
            continue;
        }
        break frame;
    };
    match frame {
        PluginToHost::SendMessage { req_id, message } => {
            assert_eq!(message.room_id, -123456);
            assert_eq!(message.reply_to.as_deref(), Some("m1"));
            assert!(
                message
                    .text
                    .as_deref()
                    .is_some_and(|t| t.contains("Codex 帮助"))
            );
            let resp = HostToPlugin::Response(ica_ext_sdk::Response {
                req_id,
                ok: true,
                result: None,
                error: None,
            });
            writeln!(stdin, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
        }
        other => panic!("expected send_message, got: {other:?}"),
    }

    let shutdown = HostToPlugin::Shutdown(Shutdown {
        reason: ShutdownReason::Reload,
        grace_ms: 5000,
    });
    writeln!(stdin, "{}", serde_json::to_string(&shutdown).unwrap()).unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    let status = child.wait().unwrap();
    assert!(status.success(), "codex-ext exited with {status}");
    let _ = std::fs::remove_dir_all(&dir);
}
