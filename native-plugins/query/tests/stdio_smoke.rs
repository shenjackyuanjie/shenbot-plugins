use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

use ica_ext_sdk::{
    HostToPlugin, NewMessage, PROTOCOL_VERSION, PluginToHost, Response, Shutdown, ShutdownReason,
};
use serde_json::json;

#[test]
fn query_ext_handles_handshake_help_commands_and_shutdown() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_query-ext"))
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
            assert_eq!(h.id, "query");
            assert!(h.subscribe.all_messages);
            assert!(h.subscribe.commands.contains(&"/sr".to_owned()));
            assert!(h.subscribe.commands.contains(&"/hm".to_owned()));
        }
        other => panic!("unexpected first frame: {other:?}"),
    }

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
        "rooms": []
    });
    writeln!(stdin, "{ack}").unwrap();
    stdin.flush().unwrap();

    // 私聊 /sr help 应被 sr_info 忽略，私聊 /hm help 应正常返回帮助
    let dm_sr_ignored = HostToPlugin::NewMessage(NewMessage {
        room_id: 20001,
        msg_id: "m0".into(),
        sender_id: 222,
        sender_name: "u".into(),
        role: "member".into(),
        content: "/sr help".into(),
        time_ms: 1,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    let dm_hm_help = HostToPlugin::NewMessage(NewMessage {
        room_id: 20001,
        msg_id: "m1".into(),
        sender_id: 222,
        sender_name: "u".into(),
        role: "member".into(),
        content: "/hm help".into(),
        time_ms: 2,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    let group_sr_help = HostToPlugin::NewMessage(NewMessage {
        room_id: -10001,
        msg_id: "m2".into(),
        sender_id: 222,
        sender_name: "u".into(),
        role: "member".into(),
        content: "/sr help".into(),
        time_ms: 3,
        is_from_self: false,
        is_admin: false,
        is_reply: false,
        reply_to: None,
        files: Vec::new(),
    });
    writeln!(stdin, "{}", serde_json::to_string(&dm_sr_ignored).unwrap()).unwrap();
    writeln!(stdin, "{}", serde_json::to_string(&dm_hm_help).unwrap()).unwrap();
    writeln!(stdin, "{}", serde_json::to_string(&group_sr_help).unwrap()).unwrap();
    stdin.flush().unwrap();

    let mut received = Vec::new();
    while received.len() < 2 {
        line.clear();
        stdout.read_line(&mut line).unwrap();
        let frame: PluginToHost = serde_json::from_str(line.trim_end()).unwrap();
        match frame {
            PluginToHost::Log { .. } => continue,
            PluginToHost::SendMessage { req_id, message } => {
                received.push(message);
                let resp = HostToPlugin::Response(Response {
                    req_id,
                    ok: true,
                    result: None,
                    error: None,
                });
                writeln!(stdin, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
                stdin.flush().unwrap();
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    assert!(received.iter().any(|m| {
        m.room_id == 20001
            && m.reply_to.as_deref() == Some("m1")
            && m.text
                .as_deref()
                .is_some_and(|t| t.contains("鸿蒙应用市场信息查询"))
    }));
    assert!(received.iter().any(|m| {
        m.room_id == -10001
            && m.reply_to.as_deref() == Some("m2")
            && m.text
                .as_deref()
                .is_some_and(|t| t.contains("SimpleRockets"))
    }));

    let shutdown = HostToPlugin::Shutdown(Shutdown {
        reason: ShutdownReason::Reload,
        grace_ms: 5000,
    });
    writeln!(stdin, "{}", serde_json::to_string(&shutdown).unwrap()).unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    let status = child.wait().unwrap();
    assert!(status.success(), "query-ext exited with {status}");
}
