//! 与 namerena_support.model 的 version=1 词法模型兼容。仅保存结构，不猜测引擎的有效身份。

use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};

fn json_prefix(text: &str) -> Result<(Value, &str)> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<Value>();
    let value = stream
        .next()
        .and_then(Result::ok)
        .ok_or_else(|| anyhow!("invalid_overlay"))?;
    Ok((value, &text[stream.byte_offset()..]))
}

// 由 JSON 解码器定位覆盖段终点，不能将技能字符串里的 + 或 ++ 当成分隔符。
fn overlay(text: &str) -> Result<Option<(Value, &str)>> {
    if let Some(body) = text.strip_prefix("+ol:") {
        let (value, tail) = json_prefix(body)?;
        return Ok(Some((json!({"format":"ol", "value":value}), tail)));
    }
    if text.starts_with("+diy[") {
        let (attrs, tail) = json_prefix(&text[4..])?;
        let (skills, tail) = if tail.trim_start().starts_with('{') {
            json_prefix(tail.trim_start())?
        } else {
            (Value::Null, tail)
        };
        return Ok(Some((
            json!({"format":"diy", "attrs":attrs, "skills":skills}),
            tail,
        )));
    }
    Ok(None)
}

pub fn split_parts(text: &str, separator: &str, keep_empty: bool) -> Result<Vec<String>> {
    ensure!(!separator.is_empty(), "empty_separator");
    let mut parts = Vec::new();
    let mut part = text;
    let mut rest = text;
    while !rest.is_empty() {
        if let Some((_, tail)) = overlay(rest)? {
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix(separator) {
            let value = &part[..part.len() - rest.len()];
            if keep_empty || !value.is_empty() {
                parts.push(value.to_owned());
            }
            rest = tail;
            part = tail;
        } else {
            rest = &rest[rest.chars().next().unwrap().len_utf8()..];
        }
    }
    if keep_empty || !part.is_empty() {
        parts.push(part.to_owned());
    }
    Ok(parts)
}

pub fn pair_members(line: &str) -> Result<Vec<String>> {
    let mut parts = split_parts(line, "+", true)?;
    if parts.len() == 3 && parts[1].is_empty() {
        parts.remove(1);
    }
    ensure!(
        parts.len() <= 2 && parts.iter().all(|part| !part.trim().is_empty()),
        "队友评每行请输入一个名字或 A+B"
    );
    Ok(parts.into_iter().map(|s| s.trim().to_owned()).collect())
}

fn member(mut text: &str, index: usize) -> Result<Value> {
    let mut overlays = Vec::new();
    let mut plain = String::new();
    while let Some(pos) = text.find('+') {
        plain.push_str(&text[..pos]);
        text = &text[pos..];
        if let Some((value, tail)) = overlay(text)? {
            overlays.push(value);
            text = tail;
        } else {
            plain.push('+');
            text = &text[1..];
        }
    }
    plain.push_str(text);
    let mut pieces = plain.split('+');
    let identity = pieces.next().unwrap().split('@').collect::<Vec<_>>();
    Ok(
        json!({"member_index":index, "identity_parts":identity,"effective_identity":null,
        "weapons":pieces.collect::<Vec<_>>(),"overlays":overlays}),
    )
}

pub fn group(line: &str, mode: &str) -> Result<Value> {
    let parts = match mode {
        "member" => vec![line.to_owned()],
        "pair" => pair_members(line)?,
        _ => {
            let explicit = split_parts(line, "++", false)?;
            if explicit.len() > 1 {
                explicit
            } else {
                let parts = split_parts(line, "+", false)?;
                if mode == "diy"
                    && parts
                        .iter()
                        .any(|p| !p.split('+').next().unwrap().contains('@'))
                {
                    vec![line.to_owned()]
                } else {
                    parts
                }
            }
        }
    };
    let members = parts
        .iter()
        .enumerate()
        .map(|(i, part)| member(part, i))
        .collect::<Result<Vec<_>>>()?;
    let mut group = json!({"members":members});
    if mode == "pair" {
        group["evaluated_member_index"] = json!(0);
    }
    Ok(group)
}

pub fn engine_input(text: &str) -> Result<Value> {
    let mut lines = text.trim_start_matches('\u{feff}').split('\n').peekable();
    let bench = lines.next_if(|s| s.trim() == "!test!").is_some();
    let bang = bench && lines.next_if(|s| s.trim() == "!").is_some();
    let mut lines: Vec<_> = lines.collect();
    while lines.last() == Some(&"") {
        lines.pop();
    }
    let explicit = lines.contains(&"");
    let mut groups = Vec::new();
    let mut members = Vec::new();
    for line in lines.into_iter().chain([""]) {
        if (line.is_empty() || !explicit) && !members.is_empty() {
            groups.push(json!({"members":members}));
            members.clear();
        }
        if line.is_empty() {
            continue;
        }
        let mut m = member(line, members.len())?;
        let parts = &m["identity_parts"];
        if parts[1] == "!"
            && let Some(seed) = parts[0].as_str().and_then(|s| s.strip_prefix("seed:"))
        {
            m["control"] = json!({"kind":"seed", "value":seed});
        }
        members.push(m);
    }
    Ok(
        json!({"groups":groups,"grouping":if explicit {"blank_lines"} else {"one_line_per_group"},
        "settings":{"bench":bench,"bang":bang,"effective_seed":null,"identity_semantics":"engine_defined"}}),
    )
}

pub(super) fn local(cmd: &str) -> bool {
    matches!(
        cmd,
        "/namer-peek" | "/namer-peeks" | "/namer-team" | "/namer-teams" | "/namer-base"
    )
}

pub(super) fn pair(cmd: &str) -> bool {
    matches!(
        cmd,
        "/namer-cp"
            | "/namer-fp"
            | "/namer-wcp"
            | "/namer-fsp"
            | "/namer-pjp"
            | "/namer-bcp"
            | "/namer-fzp"
            | "/namer-dp"
    )
}

fn local_groups(cmd: &str, body: &str) -> Vec<Value> {
    let trim = matches!(cmd, "/namer-team" | "/namer-teams");
    body.split('\n')
        .map(|s| if trim { s.trim() } else { s })
        .filter(|s| !s.is_empty())
        .map(|s| {
            let explicit = s.rsplit_once('@');
            let (name, team) = explicit.unwrap_or((s, s));
            json!({"members":[{
                "member_index": 0, "name": name, "team": if team.is_empty() {name} else {team},
                "team_explicit": explicit.is_some(), "weapons": [], "overlays": []
            }]})
        })
        .collect()
}

pub(super) fn request(cmd: &str, input: &str, rounds: u32, compare: bool) -> Result<Value> {
    let body = input.split_once('\n').map(|(_, s)| s);
    let mut settings = json!({"rounds_requested":rounds});
    let mut groups = Vec::new();
    if pair(cmd) {
        for line in input.lines().filter(|s| !s.trim().is_empty()) {
            groups.push(group(line, "pair")?);
        }
        settings = json!({"rounds_requested":1000,"pair_rounds":1000});
    } else if local(cmd) {
        groups = local_groups(cmd, body.unwrap_or(""));
        settings = json!({});
    } else if matches!(cmd, "/namer" | "/namerena") {
        let mut parsed = engine_input(body.unwrap_or(input))?;
        groups = std::mem::take(parsed["groups"].as_array_mut().unwrap());
        settings = parsed["settings"].take();
        settings["rounds_requested"] = json!(rounds);
    } else if cmd != "/namer-help" {
        let diy = cmd == "/namer-todiy";
        // 只有通用引擎输入把 !test! 和 ! 视作控制行；逐行命令仍会计算它们。
        // 此处若跳过，后续引擎结果就会归到错误的输入序号。
        for line in body
            .unwrap_or(input)
            .lines()
            .filter(|s| !s.trim().is_empty())
        {
            let mut seed = Value::Null;
            let mut value = if diy || matches!(cmd, "/namer-cqp" | "/namer-cqd") {
                line.trim()
            } else {
                line
            }
            .to_owned();
            if cmd == "/namer-fight" {
                let mut parts = split_parts(line, "+", false)?;
                if parts.len() > 2
                    && let Some(control) = parts
                        .last()
                        .and_then(|s| s.strip_prefix("seed:"))
                        .and_then(|s| s.strip_suffix("@!"))
                {
                    seed = json!({"kind":"seed_control","value":control});
                    parts.pop();
                    value = parts.join("+");
                }
            }
            let mut entry = group(&value, if diy { "diy" } else { "plus" })?;
            entry["seed"] = seed;
            groups.push(entry);
        }
        settings["bench"] = json!(false);
        settings["bang"] = json!(false);
    }
    for (i, g) in groups.iter_mut().enumerate() {
        g["input_index"] = json!(i);
    }
    settings["tswn_compare"] = json!(compare);
    Ok(json!({"version":1,"command":cmd,"groups":groups,"settings":settings}))
}
