use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{
    engine::{Engine, Job},
    invalid,
};
use crate::{Settings, archive};

fn assets(cfg: &Settings, runner: &Path) -> Vec<PathBuf> {
    const BACKEND: &str = "crates/tswn_openbox_backend/assets";
    let mut dirs = Vec::new();
    let configured = cfg.tswn_assets_path.trim();
    if !configured.is_empty() {
        let root = Path::new(configured);
        let root = root
            .strip_prefix("~")
            .ok()
            .and_then(|tail| std::env::home_dir().map(|home| home.join(tail)))
            .unwrap_or_else(|| root.to_owned());
        dirs.extend([root.clone(), root.join("assets"), root.join(BACKEND)]);
    }
    let path = std::path::absolute(runner).unwrap_or_else(|_| runner.to_owned());
    for base in path
        .ancestors()
        .skip(1)
        .chain(cfg.support_dir.ancestors().skip(2).take(3))
    {
        for root in [
            base.to_owned(),
            base.join("tswn-new"),
            base.join("tswn-core"),
        ] {
            dirs.push(root.join(BACKEND));
        }
    }
    dirs
}

fn targets(dirs: &[PathBuf]) -> Option<[PathBuf; 2]> {
    for dir in dirs {
        let dir = dir.join("targets");
        for pair in [
            ["newTarget1.toml", "newTarget2.toml"],
            ["target1.txt", "target2.txt"],
        ] {
            let files = pair.map(|name| dir.join(name));
            if files.iter().all(|p| p.is_file()) {
                return Some(files);
            }
        }
    }
    None
}

async fn cqp(engine: &Engine, dirs: &[PathBuf], players: &[&str]) -> Result<String> {
    let Some(targets) = targets(dirs) else {
        return invalid(
            "assets_missing",
            "CQP 计算失败: 未找到 tswn-openbox 的单人/双人靶子；请检查 tswn_assets_path",
        );
    };
    let mut batches = [vec![], vec![]];
    for (i, line) in players.iter().enumerate() {
        let Ok(parts) = archive::pair_members(line) else {
            return invalid(
                "invalid_input",
                format!(
                    "CQP 计算失败: 第 {} 组必须是单人组或双人组（使用 + 连接）",
                    i + 1
                ),
            );
        };
        batches[parts.len() - 1].push(i);
    }
    let mut replies = vec![String::new(); players.len()];
    for (indexes, target) in batches.iter().zip(targets) {
        if indexes.is_empty() {
            continue;
        }
        let body = indexes
            .iter()
            .map(|&i| players[i])
            .collect::<Vec<_>>()
            .join("\n");
        let run = engine
            .run(Job::Cqp(&target), &body, Some(indexes), None)
            .await?;
        if run.data.is_null() {
            return Ok(format!("CQP 计算失败: {}", run.text));
        }
        for (&i, score) in indexes.iter().zip(run.text.lines()) {
            replies[i] = format!("{score} {}", players[i]);
        }
    }
    Ok(replies.join("\n"))
}

async fn pair(
    engine: &Engine,
    dirs: &[PathBuf],
    players: &[&str],
    teammate: &str,
) -> Result<String> {
    let Some(root) = dirs.iter().find(|dir| dir.join("settings.toml").is_file()) else {
        return invalid(
            "assets_missing",
            format!(
                "找不到队友评文件: {teammate}\n请在 namer 配置里把 tswn_assets_path 指到 tswn-openbox 的资产目录"
            ),
        );
    };
    let target = root.join("targets/newTarget2.toml");
    let teammate = root.join("teammates").join(teammate);
    if !target.is_file() || !teammate.is_file() {
        return invalid(
            "assets_missing",
            "队友评计算失败: 找不到队友评文件或 newTarget2.toml，请检查 tswn_assets_path",
        );
    }

    let mut subjects = Vec::new();
    let mut indexes = Vec::new();
    let mut pairs = Vec::new();
    for (i, line) in players.iter().enumerate() {
        let Ok(parts) = archive::pair_members(line) else {
            return invalid("invalid_input", "队友评每行请输入一个名字或 A+B");
        };
        if parts.len() == 2 {
            indexes.push(i);
            pairs.push(parts.join("++"));
        }
        subjects.push(parts[0].clone());
    }
    // 只冻结双人行的组队加成，取第一位成员交给队友评；单人行保持原样。
    if !pairs.is_empty() {
        let run = engine
            .run(Job::Diy, &pairs.join("\n"), Some(&indexes), None)
            .await?;
        if run.data.is_null() {
            return Ok(format!("队友评计算失败: {}", run.text));
        }
        for (i, line) in indexes.into_iter().zip(run.text.lines()) {
            let parts = archive::split_parts(line, "++", false)?;
            if parts.len() != 2 {
                return invalid(
                    "invalid_diy_pair",
                    format!("第 {} 行未能导出两个组员", i + 1),
                );
            }
            subjects[i] = parts[0].clone();
        }
    }
    let run = engine
        .run(
            Job::Pair(&target, &teammate),
            &subjects.join("\n"),
            None,
            None,
        )
        .await?;
    if run.data.is_null() {
        return Ok(format!("队友评计算失败: {}", run.text));
    }
    Ok(run
        .text
        .lines()
        .zip(players)
        .map(|(score, player)| format!("{score} {player}"))
        .collect::<Vec<_>>()
        .join("\n"))
}

pub(super) async fn execute(cfg: &Settings, cmd: &str, input: &str) -> Result<String> {
    let teammate = match cmd {
        "/namer-cp" | "/namer-bcp" => Some("teammate_fz.toml"),
        "/namer-fp" | "/namer-fzp" => Some("teammate_bc.toml"),
        "/namer-wcp" | "/namer-dp" => Some("teammate_wc.toml"),
        "/namer-fsp" => Some("teammate_pj.toml"),
        "/namer-pjp" => Some("teammate_fs.toml"),
        "/namer-cqp" | "/namer-cqd" | "/namer-todiy" => None,
        _ => return invalid("unknown_command", "未知名竞命令"),
    };
    let diy = cmd == "/namer-todiy";
    let body = if teammate.is_some() {
        input
    } else if let Some((_, body)) = input.split_once('\n') {
        body
    } else if diy {
        return invalid(
            "invalid_input",
            "请使用 /namer-todiy 命令，然后换行输入名字，例如：\n/namer-todiy\n名字A@队伍+名字B@队伍\n名字C\n组内多个号两边都有 @队伍 时用 + 连接; 无队伍的组要用 ++, 否则会被当成一个号 + 武器\n导出的组内分隔符统一是 ++ (同队加成已烘进导出)",
        );
    } else {
        return invalid(
            "invalid_input",
            format!("请使用 {cmd} 命令，然后换行输入名字组，每行一组，双人组用 + 连接"),
        );
    };
    let players = body
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if players.is_empty() {
        let msg = if teammate.is_some() {
            format!("请在 {cmd} 后输入待测名字或 A+B，每行一组")
        } else if diy {
            "请输入至少一个名字\n".into()
        } else {
            "请输入至少一组名字".into()
        };
        return invalid("invalid_input", msg);
    }
    let Some(engine) = Engine::tswn(cfg).await else {
        let msg = if diy {
            "错误: 未找到 tswn-cli, 无法导出 +ol\n请在 namer 配置里把 tswn_cli_path 指到 tswn-cli 的可执行文件或仓库根目录"
        } else if teammate.is_some() {
            "队友评计算失败: 未找到 tswn-cli"
        } else {
            "CQP 计算失败: 未找到 tswn-cli"
        };
        return invalid("runner_not_found", msg);
    };
    if diy {
        let run = engine
            .run(Job::Diy, &players.join("\n"), None, None)
            .await?;
        return Ok(if run.data.is_null() {
            format!("错误: DIY 转换失败\n{}", run.text)
        } else {
            run.text
        });
    }
    let dirs = assets(cfg, &engine.path);
    if let Some(name) = teammate {
        pair(&engine, &dirs, &players, name).await
    } else {
        cqp(&engine, &dirs, &players).await
    }
}
