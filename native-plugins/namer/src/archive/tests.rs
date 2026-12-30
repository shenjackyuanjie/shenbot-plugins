use super::*;

#[tokio::test]
async fn strict_mode_never_uses_sender_as_account() {
    let source = || Source {
        platform: "ica".into(),
        account: String::new(),
        room_id: "room".into(),
        message_id: "message".into(),
        sender_id: "sender".into(),
    };
    // 故意使用无法解析的连接串，确保即使校验回归也不接触真实数据库。
    let mut cfg = crate::Settings {
        pg_connection: "invalid dsn".into(),
        telemetry: true,
        ..Default::default()
    };
    let err = begin(&cfg, source(), "/namer-peek", "\n测试", 10000)
        .await
        .err()
        .unwrap();
    assert!(is_archive_error(&err));
    assert_eq!(err.to_string(), "missing_account");
    cfg.telemetry = false;
    let job = begin(&cfg, source(), "/namer-peek", "\n测试", 10000)
        .await
        .unwrap()
        .unwrap();
    assert!(!job.scope(async { active() }).await);
}

#[test]
fn literal_names_and_dsl_overlays_keep_their_own_boundaries() {
    let raw = " A+B+ol:{bad @队 ";
    let local = model::request("/namer-peek", &format!("\n{raw}"), 10000, false).unwrap();
    let player = &local["groups"][0]["members"][0];
    assert_eq!(player["name"], " A+B+ol:{bad ");
    assert_eq!(player["team"], "队 ");
    let hit = crate::COMMANDS
        .resolve("/namer-bcp 甲@队+ol:{\"技能\":\"a++b\"}++乙+diy[1] {\"火+球\":2}\n丙")
        .unwrap();
    let pair = model::request(hit.name, hit.rest, 10000, true).unwrap();
    let members = &pair["groups"][0]["members"];
    assert_eq!(members[0]["overlays"][0]["value"]["技能"], "a++b");
    assert_eq!(members[1]["overlays"][0]["skills"]["火+球"], 2);
    assert_eq!(
        pair["groups"][1]["members"][0]["identity_parts"],
        json!(["丙"])
    );
}

#[test]
fn partial_scores_stay_with_their_input_and_wait_for_all_calls() {
    let input = model::request("/namer-pf", "\n同名\n同名", 10000, true).unwrap();
    let mut progress = Progress::default();
    progress.summary.calls.push(Entry {
        id: Uuid::new_v4(),
        engine: "tswn".into(),
        operation: "namer-pf".into(),
        metric: None,
        indexes: None,
        outcome: Ok(json!({"items":[{"scores":{"pp":10}},{"scores":{"pp":50}}]})),
    });
    let md5 = |index, metric: &str, outcome| Entry {
        id: Uuid::new_v4(),
        engine: "md5".into(),
        operation: "any".into(),
        metric: Some(metric.into()),
        indexes: Some(vec![index]),
        outcome,
    };
    let score =
        |value| Ok(json!({"kind":"score","rounds_completed":100,"score_accumulated":value}));
    progress.summary.calls.push(md5(1, "pp", score(2)));
    progress.summary.calls.push(md5(0, "pp", score(1)));
    progress.pending = 1;
    assert!(progress.take_summary().is_err());
    progress
        .summary
        .calls
        .push(md5(1, "pd", Err(failure("parse_failed"))));
    progress.pending = 0;
    let (state, output) = progress.take_summary().unwrap().finish(&input, true);
    assert_eq!(state, "partial");
    let items = &output["items"];
    assert_eq!(items[0]["comparison"]["pp"]["signed_difference"], 90.0);
    assert_eq!(items[1]["comparison"]["pp"]["absolute_difference"], 150.0);
    assert_eq!(items[1]["engines"]["md5"]["state"], "partial");
    assert!(items[1]["engines"]["md5"]["scores"]["sum"].is_null());
}
