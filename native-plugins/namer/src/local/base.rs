use std::fmt::Write;

use serde_json::json;

use super::{LocalResult, PROPS, Player, SKILLS, VERSION, slots};

const SQRTOOLS_VERSION: &str = "3.3.2";

fn raw(values: &[u8]) -> String {
    values
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

pub(super) fn convert(body: Option<&str>) -> LocalResult {
    let Some(body) = body else {
        return Err("请使用 /namer-base 命令\n一次只能转换一个名字\n".into());
    };
    let mut names = body.split('\n').filter(|s| !s.is_empty());
    let (Some(name), None) = (names.next(), names.next()) else {
        return Err("请输入名字\n一次只能转换一个名字\n".into());
    };
    let Some(p) = Player::parse(name) else {
        return Err("错误: 名字载入失败\n".into());
    };
    let stats = p.stats(None);
    let attrs = stats.attributes;
    let upper = stats.potential;
    let mut reply = format!(
        "HP: {} / {}\n({})\n",
        attrs[0],
        upper[0],
        raw(&p.base[..10])
    );
    for (i, values) in (1..8).zip(p.base[10..31].as_chunks::<3>().0) {
        writeln!(
            reply,
            "{}: {} / {} ({})",
            PROPS[i],
            attrs[i],
            upper[i],
            raw(values)
        )
        .unwrap();
    }
    reply.push('\n');
    for (slot, (&id, group)) in p.order.iter().zip(p.skill_groups()).enumerate() {
        let Some((_, short)) = SKILLS.get(id) else {
            writeln!(reply, "#{slot:02} 空技能").unwrap();
            continue;
        };
        let mut sorted = *group;
        sorted.sort_unstable();
        let level = stats.levels[slot];
        let next = sorted[1].saturating_sub(10);
        let (potential, note) = if stats.last_active == Some(slot) {
            (next * 2, "\n    ↑末尾主动".to_owned())
        } else if slot >= 14 && level > 0 {
            // 一次升档可选技能组或座位，取两种提升中较大的一种。
            let [a, b] = p.seat(slot);
            let current = sorted[0] - 10;
            let skill = next + next.min(a).min(b);
            let seat = current + current.min(a.max(b));
            (
                skill.max(seat),
                format!("\n    ↑末尾座位加成: {a:02} {b:02}"),
            )
        } else {
            (next, String::new())
        };
        writeln!(
            reply,
            "#{slot:02} {short}: {level:02} / {potential:02} ({}){note}",
            raw(group)
        )
        .unwrap();
    }
    write!(reply, "\n版本: {VERSION} (sqrtools {SQRTOOLS_VERSION})").unwrap();
    let output = json!({"version":1, "kind":"base", "items":[{
        "input_index":0, "name_base":p.base.as_slice(), "attributes":attrs,
        "skills":slots(&p,&stats), "sqrtools_version":SQRTOOLS_VERSION
    }]});
    Ok((reply, output))
}
