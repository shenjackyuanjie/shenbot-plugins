use super::*;

#[cfg(unix)]
#[test]
fn tswn_skips_non_executable_debug_artifact() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let repo = tempfile::tempdir()?;
    let debug = repo.path().join("target/debug/tswn-cli");
    let release = repo.path().join("target/release/tswn-cli");
    for file in [&debug, &release] {
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, [])?;
    }
    fs::set_permissions(&release, fs::Permissions::from_mode(0o700))?;
    let cfg = Settings {
        tswn_cli_path: repo.path().to_str().unwrap().to_owned(),
        ..Settings::default()
    };
    assert_eq!(engine::tswn_path(&cfg), Some(release));
    Ok(())
}

#[test]
fn pf_keeps_repeated_names_separate_and_rejects_a_partial_cycle() {
    let raw = "A+B pp:1\nA+B pd:22\nA+B qp:3\nA+B qd:4\nA+B sum:30\n\nA+B pp:3\nA+B pd:2\nA+B qp:4\nA+B qd:1\nA+B sum:10";
    let (data, text) = protocol::pf(raw, 2).unwrap();
    let run = Run {
        data,
        text,
        secs: 0.0,
    };
    let scores = ["3", "2", "4", "2"].map(str::to_owned);
    assert_eq!(
        difference(&scores, &run, 1, true).as_deref(),
        Some("diff[2]: qd=1, sum=1")
    );
    assert!(protocol::pf(raw.trim_end_matches("A+B sum:10"), 2).is_err());
}

#[test]
fn diy_round_trip_preserves_boosts_and_the_first_pair_subject() {
    let left = r#"A+ol:{"skills":{"merge":"17+5"}}"#;
    let right = r#"B+ol:{"skills":{}}"#;
    let (data, line) = protocol::file("to-diy", &format!("{left}+{right}"), 1).unwrap();
    assert_eq!(
        archive::split_parts(&line, "++", false).unwrap(),
        [left, right]
    );
    assert_eq!(
        data["items"][0]["members"][0]["overlays"][0]["value"]["skills"]["merge"],
        "17+5"
    );
}

#[tokio::test]
#[ignore = "需要 Node.js 或 Bun 及仓库中的原版引擎"]
async fn js_winner_is_an_input_index_and_not_raw_engine_output() {
    let cfg = Settings {
        support_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins/namerena_support"),
        use_tswn_compare: false,
        ..Settings::default()
    };
    let text = execute(&cfg, "/namer-fight", "\nAlpha+Beta").await.unwrap();
    assert!(matches!(text.lines().next(), Some("0" | "1")), "{text}");
}

#[tokio::test]
#[ignore = "需要 Node.js 或 Bun"]
async fn pf_stops_after_the_first_stalled_process() {
    use std::{fs, time::Duration};

    let support = tempfile::tempdir().unwrap();
    let dir = support.path().join("md5");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("md5-api.js"),
        r#"const mark = () => require("fs").appendFileSync("calls", "x"); mark(); setTimeout(mark, 2500);"#,
    )
    .unwrap();
    let cfg = Settings {
        support_dir: support.path().into(),
        ..Settings::default()
    };
    let mut js = Engine::js(&cfg).await.unwrap().unwrap();
    js.process_timeout = Duration::from_secs(2);
    let error = tokio::time::timeout(Duration::from_secs(6), score(&js, None, "A\nB", "pf"))
        .await
        .expect("批次没有及时中止")
        .unwrap_err();
    assert!(error.is::<tokio::time::error::Elapsed>());
    // 进程若只是被丢下而非终止，会继续写入第二个标记。
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "x");
}
