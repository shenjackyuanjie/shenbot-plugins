//! 命令解析、选项剥离与帮助文本。

use std::collections::BTreeMap;

use ica_ext_sdk::commands::{Command, CommandMatch, CommandRegistry};

use crate::config::ImageFamily;
use crate::image_service::{IMAGE_BACKGROUNDS, IMAGE_QUALITIES};

pub const COMMAND: &str = "/image";

pub const IMAGE_HELP: &str = "生图速查\n\
/image gpt [--max] <描述>：审核润色后等待确认；同条附图或引用图片可改图。\n\
/image nano [--max] <描述>：Gemini（别名 gemini），--max = 4K + 高思考。\n\
--res 8K：单独指定 8K，耗时和费用更高；可叠加 --max。\n\
/image moss [direct] <描述>：MOSS 文生图，仅支持 --size。\n\
/image diff [direct] <描述>：默认 GPT + Gemini + MOSS，带图时仅 GPT + Gemini，各通道分别计费。\n\
/image gpt direct <描述>：跳过润色，直接按原描述审核并确认。\n\
/image on|off：宿主管理员全局开关生图。\n\
/image confirm：确认本人唯一任务或整组对比；带 4 位编号只生成一路。\n\
/image cancel|status [编号]：取消、查看。\n\
/image set [编号] --max：按任务后端调整；GPT 为 Sunburst + 质量 max。\n\
Flare：最快日常生图；Sunburst：能力最强，侧重精细编辑。\n\
完整命令、参数与规则：/image help";

pub const IMAGE_DETAILED_HELP: &str = "生图完整帮助\n\
【生成与确认】\n\
/image gpt <描述> [参数]：前审 → 润色 → 后审 → 预览，确认后生成。\n\
/image nano <描述>：Gemini API，别名 gemini，也支持参考图改图。\n\
/image moss <描述>：仅文生图，提示词最多 4000 字，关闭 MOSS 自动增强。\n\
仅支持 --size 宽x高，默认 1024x1024，每边 256–2048 且为 16 的倍数，总像素最多 2097152。\n\
/image gpt|nano|gemini|moss direct <描述> [参数]：跳过润色，按原描述审核并确认。\n\
/image diff [direct] <描述> [--size 宽x高]：纯文字默认 GPT + Gemini + MOSS；附图或引用图片时仅 GPT + Gemini。\n\
本人在本群只剩一组对比时，/image confirm 逐路生成并分别计费。多组用 /image confirm <主编号> all。\n\
在命令消息里附图或引用带图消息即可改图，合计最多 5 张。\n\
/image confirm|cancel|status [编号]：带编号只操作单路。默认 4 位，重号用 8 位，管理员代确认须带编号。\n\
草稿 10 分钟内有效，按预览中的后端和参数生成。\n\
【确认前调整】\n\
/image set [编号] <参数>：在确认前修改指定参数。\n\
/image attach [编号]：同条附图或引用图片，追加参考图并重新审核。\n\
【Gemini 参数】\n\
--max：4K + 高思考；--res 8K（或 --res8k）仅 Nano Banana 3，可与 --max 叠加。\n\
--res auto/1K/2K/4K/8K；--thinking auto/minimal/medium/high。不同模型支持的档位不同。\n\
4K、8K 费用更高，可能耗时数分钟。\n\
--size auto 或 宽x高（仅指定比例，例如 1536x1024 为 3:2），不支持 GPT 模型、质量或背景选项。\n\
【GPT 参数与模型】\n\
--model flare|sunburst；未指定时新任务沿用默认配置，旧任务保留原模型。\n\
--max：固定 Sunburst + 质量 max。\n\
--quality auto/low/medium/high/xhigh/max；--background auto/transparent/opaque。\n\
--size auto 或 宽x高；尺寸、质量、背景默认 auto。\n\
Flare：日常高质量生图的最快模型；Sunburst：能力最强的生图与编辑模型，侧重编辑精度。\n\
【GPT 与 Gemini 尺寸】\n\
推荐 1024x1024、1536x1024、1024x1536 或 auto。\n\
插件支持每边 512–2048 像素（API 模式还需为 16 的倍数），建议优先用推荐尺寸。\n\
API 官方还要求比例在 1:3～3:1 之间，且总像素在 655360～8294400 之间。\n\
/image on|off：宿主管理员全局开关，关闭会清空排队，在途生成继续回图。\n\
/image upgrade [git]：宿主管理员构建并热重载，可选先快进更新。\n\
【重试、权限与计费】\n\
/image retry <编号>：生成失败或超时断线可手动重试，审核拒绝除外（可能重复计费）。\n\
支持在原群由本人操作，或由管理员代办 confirm/cancel/retry。\n\
实际使用的后端与模型以任务预览为准。\n\
返回简短速查：/image";

pub(crate) fn check_size(value: &str) -> Option<String> {
    if value == "auto" {
        return None;
    }
    if let Some((w, h)) = value.split_once('x')
        && !w.is_empty()
        && !h.is_empty()
        && w.bytes().all(|b| b.is_ascii_digit())
        && h.bytes().all(|b| b.is_ascii_digit())
        && let (Ok(wn), Ok(hn)) = (w.parse::<u32>(), h.parse::<u32>())
        && (512..=2048).contains(&wn)
        && (512..=2048).contains(&hn)
    {
        return None;
    }
    Some("尺寸需为 auto 或 512–2048 之间的 宽x高，例如 1024x1536。".into())
}

fn check_option(flag: &str, value: &str) -> Option<String> {
    match flag {
        // set 在读取任务后才能确定后端，届时再按各自的尺寸规则检查。
        "--quality" => {
            if IMAGE_QUALITIES.contains(&value) {
                None
            } else {
                Some(format!("质量可选：{}。", IMAGE_QUALITIES.join("/")))
            }
        }
        "--background" => {
            if IMAGE_BACKGROUNDS.contains(&value) {
                None
            } else {
                Some(format!("背景可选：{}。", IMAGE_BACKGROUNDS.join("/")))
            }
        }
        "--model" => {
            if matches!(value, "flare" | "sunburst") {
                None
            } else {
                Some("模型可选：flare/sunburst。".into())
            }
        }
        _ => None,
    }
}

pub fn split_image_options(tokens: &[&str]) -> Result<(BTreeMap<String, String>, String), String> {
    let mut options = BTreeMap::new();
    let mut rest = Vec::new();
    let mut idx = 0;
    while idx < tokens.len() {
        let token = tokens[idx];
        if token == "--max" {
            options.insert("max".into(), "true".into());
            idx += 1;
            continue;
        }
        if token.eq_ignore_ascii_case("--res8k") {
            options.insert("resolution".into(), "8K".into());
            idx += 1;
            continue;
        }
        if matches!(token, "--res" | "--resolution" | "--thinking") {
            let Some(value) = tokens.get(idx + 1) else {
                return Err(format!("{token} 需要一个取值。"));
            };
            if token == "--thinking" {
                options.insert("thinking".into(), value.to_ascii_lowercase());
            } else {
                let res = if value.eq_ignore_ascii_case("auto") {
                    "auto".into()
                } else {
                    value.to_ascii_uppercase()
                };
                options.insert("resolution".into(), res);
            }
            idx += 2;
            continue;
        }
        if matches!(token, "--size" | "--quality" | "--background" | "--model") {
            let Some(&value) = tokens.get(idx + 1) else {
                return Err(format!("{token} 需要一个取值。"));
            };
            if let Some(err) = check_option(token, value) {
                return Err(err);
            }
            options.insert(token[2..].to_owned(), value.to_owned());
            idx += 2;
            continue;
        }
        rest.push(token);
        idx += 1;
    }
    Ok((options, rest.join(" ").trim().to_owned()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImageCommand {
    Switch(bool),
    HelpShort,
    HelpDetailed,
    Diff {
        moss: bool,
        direct: bool,
        prompt: String,
        options: BTreeMap<String, String>,
    },
    ConfirmAll {
        prefix: String,
    },
    Create {
        family: ImageFamily,
        direct: bool,
        prompt: String,
        options: BTreeMap<String, String>,
    },
    Attach {
        prefix: Option<String>,
    },
    Set {
        prefix: Option<String>,
        options: BTreeMap<String, String>,
    },
    Confirm {
        prefix: Option<String>,
    },
    Cancel {
        prefix: Option<String>,
    },
    Status {
        prefix: Option<String>,
    },
    Retry {
        prefix: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    HelpShort,
    HelpDetailed,
    Switch(bool),
    Retry,
    Task(fn(Option<String>) -> ImageCommand),
    Set,
    Diff,
    Create(ImageFamily),
}

pub(crate) const COMMANDS: CommandRegistry<Action> = CommandRegistry::new(&[
    Command::new(COMMAND, Action::HelpShort),
    Command::new("/image help", Action::HelpDetailed),
    Command::new("/image on", Action::Switch(true)),
    Command::new("/image off", Action::Switch(false)),
    Command::new("/image retry", Action::Retry),
    Command::new(
        "/image confirm",
        Action::Task(|prefix| ImageCommand::Confirm { prefix }),
    ),
    Command::new(
        "/image cancel",
        Action::Task(|prefix| ImageCommand::Cancel { prefix }),
    ),
    Command::new(
        "/image status",
        Action::Task(|prefix| ImageCommand::Status { prefix }),
    ),
    Command::new(
        "/image attach",
        Action::Task(|prefix| ImageCommand::Attach { prefix }),
    ),
    Command::new("/image set", Action::Set),
    Command::new("/image diff", Action::Diff),
    Command::new("/image moss", Action::Create(ImageFamily::Moss)),
    Command::new("/image gpt", Action::Create(ImageFamily::Gpt)),
    Command::new("/image nano", Action::Create(ImageFamily::Gemini)).aliases(&["/image gemini"]),
]);

pub(crate) fn valid_prefix(id: &str) -> bool {
    matches!(id.len(), 4 | 8) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn parse_command(content: &str) -> Option<Result<ImageCommand, String>> {
    parse_with_references(content, false)
}

pub(crate) fn parse_with_references(
    content: &str,
    has_images: bool,
) -> Option<Result<ImageCommand, String>> {
    COMMANDS
        .resolve(content.trim_start())
        .map(|hit| parse_image(hit, has_images))
}

fn parse_image(hit: CommandMatch<'_, Action>, has_images: bool) -> Result<ImageCommand, String> {
    let args = hit.rest.split_whitespace().collect::<Vec<_>>();
    match hit.action {
        Action::HelpShort if args.is_empty() => Ok(ImageCommand::HelpShort),
        Action::HelpDetailed if args.is_empty() => Ok(ImageCommand::HelpDetailed),
        Action::HelpShort | Action::HelpDetailed => Err(IMAGE_HELP.into()),
        Action::Switch(enabled) if args.is_empty() => Ok(ImageCommand::Switch(enabled)),
        Action::Switch(_) => Err("用法：/image on 或 /image off".into()),
        Action::Retry => {
            if args.len() != 1 || !valid_prefix(args[0]) {
                return Err("用法：/image retry <4 或 8 位任务编号>（会再次消耗额度）".into());
            }
            Ok(ImageCommand::Retry {
                prefix: args[0].to_owned(),
            })
        }
        Action::Task(build) => match args.as_slice() {
            [prefix, "all"] if hit.matched == "/image confirm" && valid_prefix(prefix) => {
                Ok(ImageCommand::ConfirmAll {
                    prefix: (*prefix).to_owned(),
                })
            }
            [] => Ok(build(None)),
            [prefix] if valid_prefix(prefix) => Ok(build(Some((*prefix).to_owned()))),
            _ => Err(format!("用法：{} [4 或 8 位任务编号]。", hit.matched)),
        },
        Action::Set => {
            let mut rest_tokens = args.as_slice();
            let mut prefix = None;
            if let Some(&first) = rest_tokens.first()
                && valid_prefix(first)
            {
                prefix = Some(first.to_owned());
                rest_tokens = &rest_tokens[1..];
            }
            let (options, rest) = split_image_options(rest_tokens)?;
            if !rest.is_empty() || options.is_empty() {
                return Err("请至少指定一个要调整的参数：--size / --quality / --background / --model / --max / --res / --thinking".into());
            }
            Ok(ImageCommand::Set { prefix, options })
        }
        Action::Create(_) | Action::Diff => {
            let (direct, tokens) = match args.as_slice() {
                ["direct", rest @ ..] => (true, rest),
                rest => (false, rest),
            };
            let diff = matches!(hit.action, Action::Diff);
            let explicit_moss = diff && tokens.contains(&"--moss");
            let tokens: Vec<_> = tokens
                .iter()
                .copied()
                .filter(|t| !explicit_moss || *t != "--moss")
                .collect();
            let (options, prompt) = split_image_options(&tokens)?;
            if prompt.is_empty() {
                return Err(format!("用法：{} [direct] <图片描述>", hit.matched));
            }
            let unknown = prompt.split_whitespace().any(|t| t.starts_with("--"));
            let Action::Create(family) = hit.action else {
                if unknown || options.keys().any(|k| k != "size") {
                    return Err("对比仅支持 /image diff [direct] <描述> [--size 宽x高]。".into());
                }
                if let Some(err) = options.get("size").and_then(|s| check_size(s)) {
                    return Err(err);
                }
                // MOSS 不支持参考图；旧命令显式要求 MOSS 时不能静默少生成一路。
                if explicit_moss && has_images {
                    return Err(crate::providers::moss::NO_REFERENCES.into());
                }
                let moss = !has_images;
                if moss {
                    crate::providers::moss::size(&options)?;
                }
                return Ok(ImageCommand::Diff {
                    moss,
                    direct,
                    prompt,
                    options,
                });
            };
            if family == ImageFamily::Moss {
                if unknown {
                    return Err("MOSS 仅支持 --size 宽x高。".into());
                }
                crate::providers::moss::size(&options)?;
            } else if let Some(err) = options.get("size").and_then(|s| check_size(s)) {
                return Err(err);
            }
            Ok(ImageCommand::Create {
                family,
                direct,
                prompt,
                options,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_defaults_to_three_channels_and_accepts_short_or_legacy_ids() {
        let parse = |cmd| parse_command(cmd).unwrap().unwrap();
        assert!(matches!(
            parse("/image diff 灯塔"),
            ImageCommand::Diff {
                moss: true,
                direct: false,
                ..
            }
        ));
        assert!(
            matches!(parse("/image diff direct 灯塔"), ImageCommand::Diff { moss: true, direct: true, prompt, .. } if prompt == "灯塔")
        );
        assert_eq!(parse("/image diff --moss 灯塔"), parse("/image diff 灯塔"));
        assert!(matches!(
            parse_with_references("/image diff 灯塔", true),
            Some(Ok(ImageCommand::Diff { moss: false, .. }))
        ));
        assert!(
            parse_with_references("/image diff --moss 灯塔", true)
                .unwrap()
                .is_err()
        );
        assert!(
            parse_command("/image diff --size 2048x2048 灯塔")
                .unwrap()
                .is_err()
        );
        assert!(matches!(
            parse("/image confirm 0123abcd"),
            ImageCommand::Confirm { .. }
        ));
        assert!(matches!(
            parse("/image confirm 0123abcd all"),
            ImageCommand::ConfirmAll { .. }
        ));
        assert!(matches!(
            parse("/image confirm"),
            ImageCommand::Confirm { prefix: None }
        ));
        assert!(matches!(
            parse("/image confirm a1b2"),
            ImageCommand::Confirm { prefix: Some(_) }
        ));
        assert!(matches!(
            parse("/image confirm A1B2 all"),
            ImageCommand::ConfirmAll { .. }
        ));
        assert!(parse_command("/image confirm 012").unwrap().is_err());
        assert!(parse_command("/image retry 0123abcd all").unwrap().is_err());
    }

    #[test]
    fn max_overrides_model_and_quality_regardless_of_order() {
        let ImageCommand::Create {
            family: ImageFamily::Gpt,
            direct,
            prompt,
            options,
        } = parse_command("/image gpt direct --max --model flare --quality low 一只纸鹤")
            .unwrap()
            .unwrap()
        else {
            panic!("expected create command")
        };
        assert!(direct);
        assert_eq!(prompt, "一只纸鹤");
        let exec = serde_json::json!({"image_backend":"codex"});
        let (selected, options) =
            crate::image_service::select_image_model(&exec, &options).unwrap();
        assert_eq!(selected["image_model"], "gpt-image-2.6-sunburst");
        assert_eq!(options.get("quality").map(String::as_str), Some("max"));
    }
}
