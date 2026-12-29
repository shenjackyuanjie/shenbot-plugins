mod base;
mod game;

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::{Value, json};

use self::game::{Player, Stats, upgrade};
use crate::{Settings, VERSION, archive};

const PROPS: [&str; 8] = ["HP", "攻", "防", "速", "敏", "魔", "抗", "智"];
// 普通面板用全称，base 面板使用 sqrtools 的简称。
const SKILLS: [(&str, &str); 35] = [
    ("火球术", "火球"),
    ("冰冻术", "冰冻"),
    ("雷击术", "雷击"),
    ("地裂术", "地裂"),
    ("吸血攻击", "吸血"),
    ("投毒", "投毒"),
    ("连击", "连击"),
    ("会心一击", "会心"),
    ("瘟疫", "瘟疫"),
    ("生命之轮", "命轮"),
    ("狂暴术", "狂暴"),
    ("魅惑", "魅惑"),
    ("加速术", "加速"),
    ("减速术", "减速"),
    ("诅咒", "诅咒"),
    ("治愈魔法", "治愈"),
    ("苏生术", "苏生"),
    ("净化", "净化"),
    ("铁壁", "铁壁"),
    ("蓄力", "蓄力"),
    ("聚气", "聚气"),
    ("潜行", "潜行"),
    ("血祭", "血祭"),
    ("分身", "分身"),
    ("幻术", "幻术"),
    ("防御", "防御"),
    ("守护", "守护"),
    ("伤害反弹", "反弹"),
    ("护身符", "护符"),
    ("护盾", "护盾"),
    ("反击", "反击"),
    ("吞噬", "吞噬"),
    ("召唤亡灵", "亡灵"),
    ("垂死抗争", "垂死"),
    ("隐匿", "隐匿"),
];

// 成功时同时返回展示文本和结构化结果；输入错误只回复提示，存档标为失败。
type LocalResult = Result<(String, Value), String>;

pub async fn execute(_cfg: &Settings, cmd: &str, input: &str) -> anyhow::Result<String> {
    let operation = match cmd {
        "/namer-peek" | "/namer-peeks" => "convert_name",
        "/namer-team" | "/namer-teams" => "convert_team",
        "/namer-base" => "convert_base",
        _ => anyhow::bail!("不支持的本地命令"),
    };
    let call = archive::begin_call("rust", operation, None, None, json!({})).await?;
    let body = input.split_once('\n').map(|(_, body)| body);
    let result = match cmd {
        "/namer-peek" | "/namer-peeks" => peek(body, cmd == "/namer-peek"),
        "/namer-team" | "/namer-teams" => team(body, cmd == "/namer-team"),
        _ => base::convert(body),
    };
    match result {
        Ok((reply, output)) => {
            call.success(output, None).await?;
            Ok(reply)
        }
        Err(prompt) => {
            call.fail("invalid_input", None).await?;
            Ok(prompt)
        }
    }
}

fn slots(p: &Player<'_>, stats: &Stats) -> Vec<Value> {
    p.order
        .iter()
        .enumerate()
        .map(|(slot, id)| json!({"slot":slot, "id":id, "level":stats.levels[slot]}))
        .collect()
}

fn peek(body: Option<&str>, sorted: bool) -> LocalResult {
    let Some(body) = body else {
        return Err(
            "请使用 /namer-peek 命令，然后换行输入名字，例如：\n/namer-peek\n张三\n李四\n王五\n"
                .into(),
        );
    };
    let mut reply = String::new();
    let mut valid = String::new();
    let mut items = Vec::new();
    // peek 和 base 以整行作为名字，不拆分 +、!、引号，也不去除空白。
    for (i, raw) in body.split('\n').filter(|s| !s.is_empty()).enumerate() {
        let Some(p) = Player::parse(raw) else {
            writeln!(reply, "{} {raw} 无法解析", i + 1).unwrap();
            items.push(json!({"input_index": i, "error": {"code": "invalid_player"}}));
            continue;
        };
        let stats = p.stats(None);
        let [
            hp,
            attack,
            defense,
            speed,
            agility,
            magic,
            resistance,
            wisdom,
        ] = stats.attributes;
        items.push(json!({
            "input_index":i, "name":p.name, "team":p.team, "name_base":p.base.as_slice(),
            "attributes": {"attack":attack,"defense":defense,"speed":speed,"agility":agility,
                "magic":magic,"resistance":resistance,"wisdom":wisdom,"hp":hp},
            "skills":slots(&p,&stats)
        }));
        display(&mut valid, &p, &stats, None, sorted);
    }
    reply.push_str(&valid);
    write!(reply, "版本:{VERSION}").unwrap();
    Ok((
        reply,
        json!({"version":1,"kind":"attributes","items":items}),
    ))
}

fn team_stats(p: &Player<'_>, stats: &Stats) -> Value {
    let mut attributes = stats.attributes;
    attributes.rotate_left(1); // team 存档的 HP 在末尾。
    let skills: BTreeMap<_, _> = p
        .order
        .iter()
        .zip(stats.levels)
        .filter(|(_, level)| *level > 0)
        .collect();
    json!({"attributes":attributes, "skills":skills})
}

fn team(body: Option<&str>, sorted: bool) -> LocalResult {
    let Some(body) = body else {
        return Err("请使用 /namer-team 命令，然后换行输入名字，例如：\n/namer-team\n名字A@队伍\n名字B@队伍".into());
    };
    let mut players = Vec::new();
    for raw in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if raw.split('@').any(|part| part.len() > 255) {
            return Err(format!("错误: 名字或队伍名超过 255 字节: {raw}"));
        }
        players.push(Player::parse(raw).ok_or_else(|| format!("错误: 名字载入失败: {raw}"))?);
    }
    if players.is_empty() {
        return Err("请输入至少一个名字\n".into());
    }
    let original: Vec<_> = players.iter().map(|p| p.stats(None)).collect();
    upgrade(&mut players);
    let mut items = Vec::with_capacity(players.len());
    let mut reply = String::new();
    for (i, (p, before)) in players.iter().zip(&original).enumerate() {
        let after = p.stats(Some(before));
        items.push(json!({
            "input_index":i, "name":p.name, "team":p.team,
            "before":team_stats(p,before), "after":team_stats(p,&after),
            "name_base":p.base.as_slice(), "skill_order":p.order
        }));
        display(&mut reply, p, &after, Some(before), sorted);
    }
    write!(reply, "版本: {VERSION}").unwrap();
    Ok((reply, json!({"version":1,"kind":"team","items":items})))
}

fn display(out: &mut String, p: &Player<'_>, stats: &Stats, before: Option<&Stats>, sorted: bool) {
    write!(out, "{}@{}", p.name, p.team).unwrap();
    for (i, label) in PROPS.iter().enumerate() {
        let value = stats.attributes[i];
        write!(out, "|{label}:{value}").unwrap();
        if let Some(old) = before
            && value > old.attributes[i]
        {
            write!(out, "(+{})", value - old.attributes[i]).unwrap();
        }
    }
    let total = stats.attributes[1..].iter().sum::<u16>() + (stats.attributes[0] + 1) / 3;
    writeln!(out, "|八围:{total}").unwrap();
    let mut active: Vec<_> = stats
        .levels
        .iter()
        .enumerate()
        .filter(|&(_, &level)| level > 0)
        .collect();
    if sorted {
        active.sort_by_key(|&(_, level)| Reverse(level));
    }
    if active.is_empty() && before.is_some() {
        return;
    }
    for (index, (slot, &level)) in active.into_iter().enumerate() {
        if index != 0 {
            out.push('|');
        }
        write!(out, "{}:{level}", SKILLS[p.order[slot]].0).unwrap();
        if let Some(old) = before
            && level > old.levels[slot]
        {
            write!(out, "(+{})", level - old.levels[slot]).unwrap();
        }
    }
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn team_applies_bonuses_without_changing_skill_order_or_other_teams() {
        let first = "大家好啊，我是媒莺旷籍@otto";
        let second = "大家好啊，我是婪蛤渤泪@otto";
        let cfg = Settings::default();
        let input = format!("\n{first}\n{second}");
        let sorted = execute(&cfg, "/namer-team", &input).await.unwrap();
        assert_eq!(
            sorted,
            format!(
                "{first}|HP:305|攻:60|防:92(+10)|速:94(+5)|敏:59|魔:92|抗:95|智:91|八围:685\n\
             潜行:98|召唤亡灵:44|防御:26|吞噬:13|伤害反弹:10|魅惑:4\n\
             {second}|HP:330|攻:72|防:89|速:98|敏:94|魔:82|抗:96|智:94|八围:735\n\
             守护:82|铁壁:68|垂死抗争:21|伤害反弹:15|苏生术:10|吸血攻击:8|魅惑:6|聚气:5\n\
             版本: {VERSION}"
            )
        );
        let raw = execute(&cfg, "/namer-teams", &input).await.unwrap();
        assert!(raw.find("魅惑:4").unwrap() < raw.find("伤害反弹:10").unwrap());
        let split = input.replacen("@otto", "@other", 1);
        let mixed = execute(&cfg, "/namer-team", &split).await.unwrap();
        let solo = execute(&cfg, "/namer-peek", &split).await.unwrap();
        assert_eq!(mixed, solo.replace("版本:", "版本: "));
    }

    #[test]
    fn peek_keeps_literal_names_and_slots_aligned_with_invalid_rows() {
        let (text, output) = peek(Some(" A+B[\" \nbad@x@y"), false).unwrap();
        assert!(text.starts_with("2 bad@x@y 无法解析\n A+B[\" @ A+B[\" |HP:278|"));
        assert!(text.contains("垂死抗争:9|魅惑:6|反击:2|火球术:19|净化:52|守护:3"));
        assert_eq!(output["items"][0]["team"], " A+B[\" ");
        assert_eq!(output["items"][1]["error"]["code"], "invalid_player");
    }

    #[tokio::test]
    async fn base_reports_distinct_last_active_and_seat_potential() {
        let text = execute(&Settings::default(), "/namer-base", "\nmario")
            .await
            .unwrap();
        assert!(text.starts_with("HP: 293 / 317\n(26,37,63,50,22,50,45,1,17,31)"));
        assert!(text.contains("#14 净化: 20 / 32 (24,36,44,46)\n    ↑末尾座位加成: 06 12\n#15 瘟疫: 10 / 44 (35,39,32,15)\n    ↑末尾主动"));
    }
}
