//! 只用空配置、不可执行的占位文件和内存宿主；不启动监测或发送真实消息。

use ds_monitor_ext::build_plugin;
use ext_common::HostLogLayer;

#[cfg(not(ds_monitor_source))]
#[test]
fn unavailable_is_not_a_successful_mount() {
    let err = build_plugin(Vec::new(), HostLogLayer::new()).err().unwrap();
    assert!(err.to_string().contains("DS_MONITOR_SOURCE"));
}

#[cfg(ds_monitor_source)]
#[tokio::test]
async fn paused_mount_owns_lock_and_enforces_admin_before_dispatch() -> anyhow::Result<()> {
    use ica_ext_sdk::{HostClient, PluginHandler, SendMessage, Shutdown, ShutdownReason};
    use serde_json::json;
    use std::{ffi::OsString, fs, time::Duration};

    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let cwd = std::env::current_dir()?;
    let worker = format!("ds-monitor{}", std::env::consts::EXE_SUFFIX);
    fs::write(dir.path().join(&worker), [])?;
    fs::write(dir.path().join("fixture.toml"), "")?;
    let mount = |extra: &[&str]| {
        let mut args: Vec<OsString> = vec![
            "--start-paused".into(),
            "--monitor-dir".into(),
            dir.path().into(),
            "--worker-binary".into(),
            worker.clone().into(),
            "--config".into(),
            "fixture.toml".into(),
        ];
        args.extend(extra.iter().map(OsString::from));
        build_plugin(args, HostLogLayer::new())
    };
    assert!(mount(&["--publish"]).is_err());
    assert!(mount(&["--state-file", "../outside.json"]).is_err());
    assert!(mount(&["--help"]).is_err());
    let (manifest, handler) = mount(&[])?;
    assert!(!dir.path().join(".ds-monitor-tmp").exists());
    struct Sink(tokio::sync::mpsc::UnboundedSender<SendMessage>);
    #[ica_ext_sdk::async_trait]
    impl ica_ext_sdk::HostServices for Sink {
        async fn send_message(&self, message: SendMessage) -> Result<(), String> {
            self.0.send(message).unwrap();
            Ok(())
        }
    }
    let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
    let root = HostClient::new(std::sync::Arc::new(Sink(tx)));
    let host = root.scoped(manifest.id, None);
    let ack: ica_ext_sdk::HostSnapshot = serde_json::from_value(json!({
        "client_id": "fixture", "admin_list": [], "rooms": [],
        "connection": {"ready": true, "online": false}
    }))?;
    handler.on_ready(host.clone(), ack.clone()).await;
    assert!(handler.startup_error().is_none());
    assert!(dir.path().join(".ds-monitor-tmp/ica-state.lock").is_file());
    let mut event: ica_ext_sdk::NewMessage = serde_json::from_value(json!({
        "room_id": -1, "msg_id": "fixture", "sender_id": 1, "sender_name": "离线测试",
        "role": "admin", "content": "/monitor off", "time_ms": 0,
        "is_from_self": false, "is_admin": false, "is_reply": false, "files": []
    }))?;
    tokio::time::timeout(
        Duration::from_secs(2),
        handler.on_message(host.clone(), event.clone()),
    )
    .await?;
    let message = frames.try_recv()?;
    assert_eq!(message.reply_to.as_deref(), Some("fixture"));
    assert_eq!(message.room_id, -1);
    assert!(message.text.unwrap().contains("宿主管理员"));
    assert!(!dir.path().join(".ds-monitor-tmp/ica-state.json").exists());
    event.is_admin = true;
    event.content = "/monitor update".into();
    handler.on_message(host.clone(), event.clone()).await;
    assert!(
        frames
            .try_recv()?
            .text
            .unwrap()
            .contains("单独更新插件与 worker")
    );
    event.content = "/monitor".into();
    handler.on_message(host.clone(), event).await;
    assert!(
        frames
            .try_recv()?
            .text
            .unwrap()
            .contains("看板自动发布：未启用")
    );
    // 串行热切先构造候选；并发激活则必须报告失败，防止双写。
    let (_, concurrent) = mount(&[])?;
    concurrent.on_ready(host.clone(), ack.clone()).await;
    assert!(concurrent.startup_error().is_some());
    drop(concurrent);
    let (_, next) = mount(&[])?;
    handler
        .on_shutdown(
            host,
            Shutdown {
                reason: ShutdownReason::Reload,
                grace_ms: 100,
            },
        )
        .await;
    drop(handler);
    next.on_ready(root, ack).await;
    assert!(next.startup_error().is_none());
    assert_eq!(std::env::current_dir()?, cwd);
    Ok(())
}
