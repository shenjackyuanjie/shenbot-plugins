//! 只从引擎的结果协议生成存档与回复，不解析已排版的聊天消息。
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};

use crate::archive;

pub(super) const LABELS: [&str; 5] = ["pp", "pd", "qp", "qd", "sum"];

pub(super) fn md5(raw: &str, fight_only: bool, score_only: bool) -> Result<(Value, String)> {
    let output: Value = serde_json::from_str(raw)?;
    ensure!(output["version"] == 1, "md5 version");
    ensure!(!score_only || output["kind"] == "score", "expected score");
    let text = match output["kind"].as_str() {
        Some("fight") => {
            let name = output["winner"].as_str().context("winner")?;
            if fight_only {
                name.to_owned()
            } else {
                format!("赢家:|{name}|")
            }
        }
        Some(kind @ ("win_rate" | "score")) if !fight_only => {
            let rounds = output["rounds_completed"]
                .as_u64()
                .filter(|&n| n > 0)
                .or_else(|| output["rounds_requested"].as_u64().filter(|&n| n > 0))
                .context("rounds")?;
            if kind == "win_rate" {
                let wins = output["wins"].as_u64().context("wins")?;
                format!(
                    "最终胜率:|{:.4}%|({rounds}轮)",
                    wins as f64 * 100. / rounds as f64
                )
            } else {
                let n =
                    output["score_accumulated"].as_f64().context("score")? * 10000. / rounds as f64;
                ensure!(n.is_finite(), "score");
                if score_only {
                    format!("{n:.2}")
                } else {
                    format!("分数:|{n:.2}|({rounds}轮)\n{n:.2}({rounds})")
                }
            }
        }
        _ => bail!("md5 kind"),
    };
    Ok((output, text))
}

pub(super) fn winner_names(result: &Value) -> Vec<&str> {
    let Some(winners) = result["winner_ids"].as_array() else {
        return Vec::new();
    };
    result["final_states"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|state| winners.contains(&state["id"]))
        .filter_map(|state| state["id_name"].as_str())
        .collect()
}

pub(super) fn fight(raw: &str) -> Result<(Value, String)> {
    let mut event = raw
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "result")
        .context("missing fight result")?;
    let result = &mut event["data"];
    ensure!(result.is_object(), "fight data");
    if let Some(states) = result["final_states"].as_array_mut() {
        for state in states {
            state.as_object_mut().context("player")?.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "id" | "id_name"
                        | "base_name"
                        | "team_index"
                        | "hp"
                        | "alive"
                        | "active"
                        | "attack"
                        | "defense"
                        | "speed"
                        | "agility"
                        | "magic"
                        | "resistance"
                        | "wisdom"
                )
            });
        }
    }
    let names = winner_names(result);
    let team = result["winner_team_indices"]
        .as_array()
        .map(|v| {
            v.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let mut text = format!("win_idx=[{team}]");
    if !names.is_empty() {
        text = format!("赢家={}, {text}", names.join("|"));
    }
    Ok((json!({"version":1,"kind":"fight","result":result}), text))
}

pub(super) fn rate_diff(js: &Value, other: &Value) -> Option<f64> {
    let wins = js["wins"].as_u64()?;
    let rounds = js["rounds_completed"]
        .as_u64()
        .filter(|&n| n > 0)
        .or_else(|| js["rounds_requested"].as_u64().filter(|&n| n > 0))?;
    let metric = other["metrics"].as_array()?.iter().rev().find(|m| {
        matches!(
            m["metric"].as_str(),
            Some("win_rate_percent" | "aggregate_win_rate_percent")
        )
    })?;
    Some((wins as f64 * 100. / rounds as f64 - metric["value"].as_f64()?).abs() * 100.)
}

pub(super) fn bench(raw: &str) -> Result<(Value, String)> {
    static METRIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(普通评分|!评分|汇总胜率|胜率):\s*([\d.]+)(%| / 10000)\s*\((\d+)/(\d+)\)")
            .unwrap()
    });
    let mut metrics = vec![];
    let mut scores = [String::new(), String::new()];
    let mut rate = String::new();
    for m in METRIC.captures_iter(raw) {
        let (metric, label, display) = match &m[1] {
            "普通评分" => ("normal_score", "普通评分", &mut scores[0]),
            "!评分" => ("bang_score", "!评分", &mut scores[1]),
            "汇总胜率" => ("aggregate_win_rate_percent", "胜率", &mut rate),
            _ => ("win_rate_percent", "胜率", &mut rate),
        };
        *display = format!("{label}: {}{}", &m[2], &m[3]);
        let n = m[2].parse::<f64>()?;
        ensure!(n.is_finite(), "bench");
        metrics.push(json!({"metric":metric,"value":n,"wins":m[4].parse::<u64>()?,"rounds_completed":m[5].parse::<u64>()?}));
    }
    ensure!(!metrics.is_empty(), "missing bench result");
    let text = scores
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    Ok((
        json!({"version":1,"kind":"bench","metrics":metrics,"precision":"engine_reported"}),
        if text.is_empty() { rate } else { text },
    ))
}

pub(super) fn score_row(scores: &Value) -> Option<[i64; 5]> {
    let mut row = [0; 5];
    for (i, key) in LABELS.iter().enumerate().take(4) {
        row[i] = scores[*key].as_f64()? as i64;
    }
    row[4] = scores["sum"]
        .as_f64()
        .map(|n| n as i64)
        .or_else(|| row[..4].iter().try_fold(0i64, |n, v| n.checked_add(*v)))?;
    Some(row)
}

pub(super) fn pf(raw: &str, count: usize) -> Result<(Value, String)> {
    static PIPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^-?\d+(?:\.\d+)?(?:\s*\|\s*-?\d+(?:\.\d+)?){3,4}$").unwrap());
    static NAMED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.*)\s+(pp|pd|qp|qd|sum):\s*(-?\d+(?:\.\d+)?)$").unwrap());
    let mut items = Vec::new();
    let mut text = Vec::new();
    let mut label = None;
    let mut values = Vec::new();
    for line in raw.lines().map(str::trim) {
        if PIPE.is_match(line) {
            ensure!(label.is_none(), "mixed PF formats");
            values = line
                .split('|')
                .map(|s| s.trim().parse::<f64>())
                .collect::<Result<Vec<_>, _>>()?;
        } else if let Some(m) = NAMED.captures(line) {
            ensure!(items.is_empty() || label.is_some(), "mixed PF formats");
            let name = m.get(1).unwrap().as_str();
            ensure!(
                m[2] == *LABELS[values.len()] && (values.is_empty() || label == Some(name)),
                "incomplete PF cycle"
            );
            label = Some(name);
            values.push(m[3].parse::<f64>()?);
            if values.len() < 5 {
                continue;
            }
        } else {
            continue;
        }
        let mut scores = json!({});
        for (key, n) in LABELS.iter().zip(values.drain(..)) {
            ensure!(n.is_finite(), "invalid PF score");
            scores[*key] = json!(n);
        }
        let row = score_row(&scores).context("invalid PF row")?;
        text.push(row.map(|n| n.to_string()).join("|"));
        items.push(json!({"input_index":items.len(),"scores":scores}));
    }
    ensure!(
        values.is_empty() && items.len() == count && count > 0,
        "PF count"
    );
    Ok((
        json!({"version":1,"kind":"pf","items":items,"precision":"engine_reported"}),
        text.join("\n"),
    ))
}

// 导出名可能带武器，技能也可含 "17+5"；只在完整的覆盖 JSON 之后切分。
fn diy_line(mut line: &str) -> Result<String> {
    let mut members = vec![];
    while !line.is_empty() {
        let start = line.find("+ol:").context("overlay")? + 4;
        let mut json = serde_json::Deserializer::from_str(&line[start..]).into_iter::<Value>();
        ensure!(
            json.next().context("missing overlay")??.is_object(),
            "invalid overlay"
        );
        let end = start + json.byte_offset();
        members.push(&line[..end]);
        line = line[end..].trim_start_matches('+');
    }
    Ok(members.join("++"))
}

pub(super) fn file(operation: &str, raw: &str, count: usize) -> Result<(Value, String)> {
    let mut items = Vec::new();
    let mut text = Vec::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let mut item = if operation == "to-diy" {
            let line = diy_line(line)?;
            let group = archive::group(&line, "plus")?;
            text.push(line);
            group
        } else {
            let mut item: Value = serde_json::from_str(line)?;
            item.as_object_mut().context("item")?.remove("label");
            let score = item["score"]
                .as_f64()
                .or_else(|| item["avg_win_rate"].as_f64())
                .context("score")?;
            if let Some(pairs) = item["top_pairs"].as_array_mut() {
                for pair in pairs {
                    pair["teammate"] =
                        archive::group(pair["teammate"].as_str().context("teammate")?, "diy")?;
                }
            }
            text.push(format!("{score:.3}"));
            item
        };
        item["input_index"] = json!(items.len());
        items.push(item);
    }
    ensure!(items.len() == count, "file count");
    let output = if operation == "to-diy" {
        json!({"version":1,"kind":"diy","items":items})
    } else {
        json!({"version":1,"kind":operation,"items":items,"precision":"engine_reported"})
    };
    Ok((output, text.join("\n")))
}
