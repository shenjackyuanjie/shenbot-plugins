//! 原生插件负责参数编排；战斗、评分与导出仍使用原 JS / tswn 引擎。
mod engine;
mod openbox;
mod protocol;
#[cfg(test)]
mod tests;

use std::time::Instant;

use anyhow::Result;

use self::{
    engine::{Engine, Job, Run},
    protocol::LABELS,
};
use crate::{Settings, archive};

fn invalid(code: &'static str, msg: impl Into<String>) -> Result<String> {
    archive::error(code);
    Ok(msg.into())
}

fn body(input: &str) -> &str {
    input.split_once('\n').map_or(input, |(_, s)| s)
}

pub fn progress(cfg: &Settings, cmd: &str, input: &str) -> Option<String> {
    if cmd != "/namer-pf" {
        return None;
    }
    let count = body(input).lines().filter(|s| !s.trim().is_empty()).count();
    if count == 0 {
        return None;
    }
    let compare = if cfg.use_tswn_compare && engine::tswn_path(cfg).is_some() {
        "\n已启用 tswn 对比, 总耗时会更久"
    } else {
        ""
    };
    Some(format!(
        "开始计算, 预计一个至少需要11s的时间, 大约需要 {}s{compare}",
        count * 11
    ))
}

pub async fn execute(cfg: &Settings, cmd: &str, input: &str) -> Result<String> {
    let mode = cmd.strip_prefix("/namer-").unwrap_or(cmd);
    if !matches!(
        mode,
        "/namer" | "/namerena" | "fight" | "pp" | "pd" | "qp" | "qd" | "pf"
    ) {
        return openbox::execute(cfg, cmd, input).await;
    }
    if mode.starts_with('/') && !input.contains('\n') && input.contains(' ') {
        return invalid(
            "invalid_input",
            "请使用 /namerena 命令，然后换行输入名字，例如：\n/namerena\n张三\n李四\n王五\n",
        );
    }
    let body = body(input);
    if body.trim().is_empty() {
        return invalid("invalid_input", "请输入名字");
    }
    if !cfg.support_dir.join("md5/md5-api.js").is_file() {
        return invalid("runner_not_found", "未找到namerena运行文件");
    }
    let Some(js) = Engine::js(cfg).await? else {
        return invalid(
            "runtime_not_found",
            "未找到 JavaScript 运行时，请安装 Node.js 或 Bun",
        );
    };
    let compare = if cfg.use_tswn_compare {
        Engine::tswn(cfg).await
    } else {
        None
    };
    let tswn = compare.as_ref();
    let start = Instant::now();
    let mut lines = match mode {
        "/namer" | "/namerena" => evaluate(&js, tswn, body).await?,
        "fight" => fight(&js, tswn, body).await?,
        _ => score(&js, tswn, body, mode).await?,
    };
    let runtime = js.runtime.unwrap();
    lines.push(format!(
        "耗时: {:.3}s\n版本: {}-{runtime}",
        start.elapsed().as_secs_f64(),
        crate::VERSION
    ));
    if let Some(v) = js.version {
        lines.push(format!("{runtime}: {v}"));
    }
    if let Some(v) = tswn.and_then(|engine| engine.version.as_ref()) {
        lines.push(format!("tswn: {v}"));
    }
    if runtime == "bun" {
        lines.push("powered by https://bun.sh".into());
    }
    Ok(lines.join("\n"))
}

async fn evaluate(js: &Engine, tswn: Option<&Engine>, input: &str) -> Result<Vec<String>> {
    let run = js.run(Job::Js("any"), input, None, None).await?;
    let mut lines = vec![run.text];
    if let Some(engine) = tswn {
        let clean = input.trim_start_matches('\u{feff}');
        let other = if clean.trim_start().starts_with("!test!") {
            let groups = clean
                .lines()
                .filter(|s| !matches!(s.trim(), "!test!" | "!"))
                .collect::<Vec<_>>()
                .join("\n");
            engine
                .run(Job::Bench, groups.trim_matches('\n'), None, None)
                .await?
        } else {
            engine.run(Job::Fight, input, None, None).await?
        };
        lines.push(format!("tswn: {}-{:.2}s", other.text, other.secs));
        if let Some(diff) = protocol::rate_diff(&run.data, &other.data) {
            lines.push(format!("diff! = {diff:.0}"));
        }
    }
    Ok(lines)
}

fn winner_index(name: &str, players: &[String]) -> String {
    players
        .iter()
        .position(|s| s == name)
        .map_or_else(|| name.to_owned(), |i| i.to_string())
}

async fn fight(js: &Engine, tswn: Option<&Engine>, input: &str) -> Result<Vec<String>> {
    let mut results = Vec::new();
    let mut compare = Vec::new();
    let mut secs = 0.;
    for (i, line) in input.lines().filter(|s| !s.trim().is_empty()).enumerate() {
        let names = archive::split_parts(line, "+", false)?;
        if names.len() < 2 {
            archive::error("invalid_fight");
            let msg = format!("输入错误, 只有{} 个部分", names.len());
            results.push(msg.clone());
            if tswn.is_some() {
                compare.push(msg);
            }
            continue;
        }
        let body = names.join("\n");
        let run = js.run(Job::Js("fight"), &body, Some(&[i]), None).await?;
        results.push(if run.data.is_null() {
            run.text
        } else {
            winner_index(&run.text, &names)
        });
        if let Some(engine) = tswn {
            let run = engine.run(Job::Fight, &body, Some(&[i]), None).await?;
            secs += run.secs;
            let winners = protocol::winner_names(&run.data["result"]);
            compare.push(match winners.as_slice() {
                [] => run.text,
                [name] => winner_index(name, &names),
                _ => winners.join("|"),
            });
        }
    }
    let mut lines = vec![results.join("|")];
    if !compare.is_empty() {
        lines.push(format!("tswn: {}-{secs:.2}s", compare.join("|")));
    }
    Ok(lines)
}

fn template(group: &str, metric: &str) -> String {
    let bang = if metric.starts_with('q') { "!\n" } else { "" };
    let mut input = format!("!test!\n{bang}\n{group}");
    if metric.ends_with('d') {
        input.push('\n');
        input.push_str(group);
    }
    input
}

fn difference(scores: &[String], compare: &Run, i: usize, multi: bool) -> Option<String> {
    let prefix = if multi {
        format!("diff[{}]", i + 1)
    } else {
        "diff".into()
    };
    let Some(other) = protocol::score_row(&compare.data["items"][i]["scores"]) else {
        return Some(format!("{prefix}: 无法解析"));
    };
    let mut differences = Vec::new();
    let mut sum = 0i64;
    for (j, metric) in LABELS.iter().enumerate() {
        let value = if j == 4 {
            sum
        } else {
            let Ok(n) = scores[j].parse::<f64>() else {
                return Some(format!("{prefix}: 无法解析"));
            };
            let Some(total) = sum.checked_add(n as i64) else {
                return Some(format!("{prefix}: 无法解析"));
            };
            sum = total;
            n as i64
        };
        if value != other[j] {
            differences.push(format!("{metric}={}", value.abs_diff(other[j])));
        }
    }
    (!differences.is_empty()).then(|| format!("{prefix}: {}", differences.join(", ")))
}

async fn score(js: &Engine, tswn: Option<&Engine>, body: &str, mode: &str) -> Result<Vec<String>> {
    let all = mode == "pf";
    let players = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    let mut diffs = Vec::new();
    let pf = if let (true, Some(engine)) = (all, tswn) {
        Some(engine.run(Job::Pf, body, None, None).await?)
    } else {
        None
    };
    if all {
        lines.push("pp|pd|qp|qd".into());
    }
    for (i, line) in players.iter().enumerate() {
        let group = archive::split_parts(line, "+", false)?.join("\n");
        let mut scores = Vec::new();
        let mut secs = 0.;
        for &metric in &LABELS[..4] {
            if !all && metric != mode {
                continue;
            }
            let run = js
                .run(
                    Job::Js("any"),
                    &template(&group, metric),
                    Some(&[i]),
                    Some(metric),
                )
                .await?;
            secs += run.secs;
            if all && let Some(integer) = run.text.strip_suffix(".00") {
                scores.push(integer.to_owned());
            } else {
                scores.push(run.text);
            }
        }
        if all
            && let Some(sum) = scores
                .iter()
                .try_fold(0u64, |sum, n| sum.checked_add(n.parse().ok()?))
        {
            scores.push(sum.to_string());
        }
        lines.push(format!("{}-{secs:.2}s", scores.join("|")));
        if let Some(run) = &pf {
            diffs.extend(difference(&scores, run, i, players.len() > 1));
        } else if !all && let Some(engine) = tswn {
            let run = engine.run(Job::Pf, line, Some(&[i]), Some(mode)).await?;
            let value = run.data["items"][0]["scores"][mode]
                .as_f64()
                .map_or(run.text, |v| (v as i64).to_string());
            lines.push(format!("tswn: {value}-{:.2}s", run.secs));
        }
    }
    if let Some(run) = pf {
        lines.push(format!("tswn:\n{}-{:.2}s", run.text, run.secs));
        if diffs.is_empty() {
            diffs.push("diff = 0".into());
        }
        lines.extend(diffs);
    }
    Ok(lines)
}
