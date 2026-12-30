//! 只连接子进程的 SDK 管道，以合成数据模拟宿主；不启动 Bot、数据库或外部引擎。

use std::{process::Stdio, time::Duration};

use anyhow::{Result, bail};
use ica_ext_sdk::{FrameReader, PluginToHost, SendMessage, write_frame};
use serde_json::{Value, json};
use tokio::{
    io::BufReader,
    process::{ChildStdout, Command},
    time::timeout,
};

fn event(room: i64, id: &str, text: &str) -> Value {
    json!({
        "type":"new_message","room_id":room,"msg_id":id,"sender_id":2,"sender_name":"测试员",
        "role":"member","content":text,"time_ms":1,"is_from_self":false,"is_admin":false,
        "is_reply":false,"files":[]
    })
}

async fn reply(reader: &mut FrameReader<BufReader<ChildStdout>>) -> Result<(u64, SendMessage)> {
    loop {
        match reader.read::<PluginToHost>().await? {
            Some(PluginToHost::Log { .. }) => continue,
            Some(PluginToHost::SendMessage { req_id, message }) => return Ok((req_id, message)),
            other => bail!("预期消息回复，实际收到 {other:?}"),
        }
    }
}

#[tokio::test]
async fn stdio_routes_group_messages_and_drains_without_duplicate_actions() -> Result<()> {
    timeout(Duration::from_secs(10), simulate()).await?
}

async fn simulate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("namer.toml"),
        "[main]\ntelemetry = false\nuse_tswn_compare = false\nmax_concurrent = 2\n",
    )?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_namer-ext"))
        .arg("--config-dir")
        .arg(dir.path())
        .arg("--support-dir")
        .arg(dir.path())
        .current_dir(dir.path())
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut tx = child.stdin.take().unwrap();
    let mut rx = FrameReader::new(BufReader::new(child.stdout.take().unwrap()));
    let Some(PluginToHost::Hello(hello)) = rx.read().await? else {
        bail!("缺少握手")
    };
    assert_eq!(hello.id, "namer");
    assert!(
        !hello.subscribe.all_messages
            && hello
                .subscribe
                .commands
                .iter()
                .any(|p| "/namer-team".starts_with(p))
    );
    write_frame(
        &mut tx,
        &json!({
            "type":"hello_ack","client_id":"mock","self_id":1,"admin_list":[],"rooms":[],
            "connection":{"ready":true,"online":true,"account":1,"generation":1}
        }),
    )
    .await?;

    let mut echo = event(-3, "echo", "/namer-help");
    echo["sender_id"] = json!(1);
    echo["is_from_self"] = json!(true);
    write_frame(&mut tx, &echo).await?;
    let mut quote = event(-3, "quote", "/namer-team");
    quote["is_reply"] = json!(true);
    quote["reply_to"] =
        json!({"msg_id":"old","sender_id":1,"sender_name":"插件","content":"旧结果","files":[]});
    write_frame(&mut tx, &quote).await?;
    write_frame(&mut tx, &event(-3, "typo", "/namer_team")).await?;

    // 换行后的 upgrade 是选手名字，应走普通计算而不是升级鉴权。
    write_frame(&mut tx, &event(-3, "player", "/namer  \r\nupgrade")).await?;
    let (id, player) = reply(&mut rx).await?;
    assert_eq!(player.reply_to.as_deref(), Some("player"));
    assert!(player.text.unwrap().contains("未找到namerena运行文件"));
    write_frame(&mut tx, &json!({"type":"response","req_id":id,"ok":true})).await?;

    // peek 将单空格当作名字；空行则不占额度。
    let at_limit = format!("/namer-peek{}", "\r\n\r\n ".repeat(128));
    write_frame(&mut tx, &event(-3, "limit", &at_limit)).await?;
    let (limit_id, limit) = reply(&mut rx).await?;
    assert_eq!(limit.text.unwrap().matches("|HP:").count(), 128);
    write_frame(
        &mut tx,
        &json!({"type":"response","req_id":limit_id,"ok":true}),
    )
    .await?;
    let over_limit = format!("{at_limit}\r\n ");
    write_frame(&mut tx, &event(-3, "over", &over_limit)).await?;
    let (over_id, over) = reply(&mut rx).await?;
    assert!(over.text.unwrap().contains("输入过长"));
    write_frame(
        &mut tx,
        &json!({"type":"response","req_id":over_id,"ok":true}),
    )
    .await?;

    write_frame(&mut tx, &event(-3, "team", "/namer-team\r\n1@a\r\n2@a")).await?;
    let (first, team) = reply(&mut rx).await?;
    assert_eq!((team.room_id, team.reply_to.as_deref()), (-3, Some("team")));
    let text = team.text.unwrap();
    assert!(
        text.contains("1@a|HP:") && text.contains("2@a|HP:") && text.contains("攻:85(+14)"),
        "{text}"
    );

    // 空 support 目录不会拉起引擎。全评应先发进度，再向同一条私聊消息报告缺少引擎。
    write_frame(&mut tx, &event(2, "pf", "/namer-pf\nA\nB")).await?;
    let (progress_id, progress) = reply(&mut rx).await?;
    assert_eq!(
        (progress.room_id, progress.reply_to.as_deref()),
        (2, Some("pf"))
    );
    assert!(progress.text.unwrap().contains("22s"));
    write_frame(
        &mut tx,
        &json!({"type":"response","req_id":progress_id,"ok":true}),
    )
    .await?;
    let (final_id, result) = reply(&mut rx).await?;
    assert_eq!(
        (result.room_id, result.reply_to.as_deref()),
        (2, Some("pf"))
    );
    assert!(result.text.unwrap().contains("未找到"));

    // 暂扣两个最终回执，让并发槽保持占用；下一条应就地拒绝而非排队。
    write_frame(&mut tx, &event(2, "busy", "/namer-peek\nA")).await?;
    let (busy_id, busy) = reply(&mut rx).await?;
    assert_eq!((busy.room_id, busy.reply_to.as_deref()), (2, Some("busy")));
    assert!(busy.text.unwrap().contains("繁忙"));
    for id in [first, final_id, busy_id] {
        write_frame(&mut tx, &json!({"type":"response","req_id":id,"ok":true})).await?;
    }
    write_frame(&mut tx, &event(2, "upgrade", "/namer upgrade")).await?;
    let (id, denied) = reply(&mut rx).await?;
    assert_eq!(denied.reply_to.as_deref(), Some("upgrade"));
    assert!(denied.text.unwrap().contains("管理员"));
    write_frame(&mut tx, &json!({"type":"response","req_id":id,"ok":true})).await?;
    write_frame(
        &mut tx,
        &json!({"type":"shutdown","reason":"reload","grace_ms":1000}),
    )
    .await?;
    drop(tx);
    while let Some(frame) = rx.read::<PluginToHost>().await? {
        assert!(
            matches!(frame, PluginToHost::Log { .. }),
            "收到意外动作 {frame:?}"
        );
    }
    assert!(child.wait().await?.success());
    Ok(())
}

#[test]
fn factory_rejects_invalid_startup_without_exiting_or_leaking_connection() -> Result<()> {
    use ext_common::HostLogLayer;
    use namer_ext::build_plugin;

    assert!(build_plugin(vec!["--help".into()], HostLogLayer::new()).is_err());
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("namer.toml");
    std::fs::write(&path, "[main]\npg_connection = ['synthetic-secret']\n")?;
    let err = build_plugin(vec!["--config".into(), path.into()], HostLogLayer::new())
        .err()
        .expect("配置类型错误必须拒绝加载");
    assert!(!format!("{err:?}").contains("synthetic-secret"));
    Ok(())
}
