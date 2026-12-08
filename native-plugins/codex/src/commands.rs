//! 命令解析、选项剥离与帮助文本。

use std::collections::BTreeMap;

use crate::image_service::{IMAGE_BACKGROUNDS, IMAGE_QUALITIES};
use crate::quota::POLL_SECONDS;

pub const COMMAND: &str = "/codex";

pub fn help_text() -> String {
    format!(
        "Codex 帮助\n\
         /codex check：查看 DSH 当前 Codex 订阅的套餐、剩余额度和重置时间。\n\
         /codex 或 /codex help：查看本帮助。\n\
         /codex image <描述>：润色并审核后预览提示词，本人确认后生成图片；可引用图片改图。\n\
         /codex image direct <描述>：跳过润色，直接按原描述生成。\n\
         /codex image attach <编号>：确认前追加参考图（引用含图片的消息）。\n\
         /codex image set <编号>：确认前调整尺寸、质量、背景与模型。\n\
         生图支持 --model flare|sunburst；--max 等同于 sunburst + 质量 max。\n\
         Flare：日常高质量生图、速度最快；Sunburst：能力最强，侧重精细编辑。\n\
         /codex image confirm|cancel|status <编号>：确认生成、取消或查看任务。\n\
         /codex retry <编号>：重试失败的生图任务（会再次消耗额度）。\n\
         /codex image help：完整生图帮助，含命令、参数、尺寸与重试规则。\n\
         生图子命令可以省略 image，例如直接发 /codex confirm、/codex cancel、/codex set。\n\
         自动提醒：每 {} 分钟检查一次，剩余额度每下降 5% 或重置时，在提醒群通知。\n\
         reset 警告：剩余额度比上次上涨时报告；上次不为 0% 时提示“浪费了xx%额度😭”。\n\
         API 账单请在 OpenAI 控制台查看。\n\
         登录失效时请在 DSH 中刷新。",
        POLL_SECONDS / 60
    )
}

pub const IMAGE_HELP: &str = "Codex 生图速查\n\
/codex image [--max] <描述>：审核润色后等待确认；引用图片可改图。\n\
/codex direct <描述>：跳过润色，直接按原描述审核并确认。\n\
/codex confirm|cancel|status [编号]：确认、取消、查看。\n\
/codex set [编号] --model flare|sunburst；--max = Sunburst + 质量 max。\n\
Flare：最快日常生图；Sunburst：能力最强，侧重精细编辑。\n\
完整命令、参数与规则：/codex image help";

pub const IMAGE_DETAILED_HELP: &str = "Codex 生图完整帮助\n\
【生成与确认】\n\
/codex image <描述> [参数]：前审 → 润色 → 后审 → 预览，确认后生成。\n\
/codex direct <描述> [参数]：跳过润色，按原描述审核并确认。\n\
引用带图片的消息就能改图，最多 5 张；请确保引用的消息里有图片。\n\
/codex confirm|cancel|status [编号]：确认、取消或查看任务（只有一个待确认任务时可省略编号）。\n\
草稿 10 分钟内有效，按预览中的后端和参数生成。\n\
【确认前调整】\n\
/codex set [编号] <参数>：在确认前修改指定参数。\n\
/codex attach [编号]：引用图片追加参考图并重新审核。\n\
【参数与模型】\n\
--model flare|sunburst；未指定时新任务沿用默认配置，旧任务保留原模型。\n\
--max：固定 Sunburst + 质量 max。\n\
--quality auto/low/medium/high/xhigh/max；--background auto/transparent/opaque。\n\
--size auto 或 宽x高；尺寸、质量、背景默认 auto。\n\
Flare：日常高质量生图的最快模型；Sunburst：能力最强的生图与编辑模型，侧重编辑精度。\n\
【尺寸】\n\
推荐 1024x1024、1536x1024、1024x1536 或 auto。\n\
插件支持每边 512–2048 像素（API 模式还需为 16 的倍数），建议优先用推荐尺寸。\n\
API 官方还要求比例在 1:3～3:1 之间，且总像素在 655360～8294400 之间。\n\
【重试、权限与计费】\n\
/codex retry <编号>：任务明确失败后可手动重试，沿用原内容（会再次消耗额度）。\n\
支持在原群由本人操作，或由管理员代办 confirm/cancel/retry。\n\
实际使用的后端与模型以任务预览为准。\n\
这些子命令可省略 image 前缀；返回简短速查：/codex image";

pub fn is_image_shortcut(token: &str) -> bool {
    matches!(
        token,
        "confirm" | "cancel" | "status" | "set" | "attach" | "direct" | "retry"
    )
}

fn check_size(value: &str) -> Option<String> {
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
        "--size" => check_size(value),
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
    let mut use_max = false;
    while idx < tokens.len() {
        let token = tokens[idx];
        if token == "--max" {
            use_max = true;
            idx += 1;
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
    if use_max {
        options.insert("model".into(), "sunburst".into());
        options.insert("quality".into(), "max".into());
    }
    Ok((options, rest.join(" ").trim().to_owned()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImageCommand {
    HelpShort,
    HelpDetailed,
    Create {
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

#[derive(Debug, PartialEq, Eq)]
pub enum ParsedCommand {
    Help,
    Check,
    Image(ImageCommand),
    ReplyError(String),
}

pub fn parse_command(content: &str) -> Option<ParsedCommand> {
    let raw: Vec<&str> = content.split_whitespace().collect();
    if raw.first().copied() != Some(COMMAND) {
        return None;
    }
    let mut tokens = raw;
    if tokens.len() > 1 && is_image_shortcut(tokens[1]) {
        let mut expanded = vec![COMMAND, "image"];
        expanded.extend_from_slice(&tokens[1..]);
        tokens = expanded;
    }

    if tokens.as_slice() == [COMMAND] || tokens.as_slice() == [COMMAND, "help"] {
        return Some(ParsedCommand::Help);
    }
    if tokens.as_slice() == [COMMAND, "check"] {
        return Some(ParsedCommand::Check);
    }
    if tokens.get(1).copied() != Some("image") {
        return None;
    }

    let parts = &tokens[2..];
    if parts.is_empty() {
        return Some(ParsedCommand::Image(ImageCommand::HelpShort));
    }
    if parts == ["help"] {
        return Some(ParsedCommand::Image(ImageCommand::HelpDetailed));
    }
    let action = parts[0];
    match action {
        "retry" => {
            if parts.len() != 2 || parts[1].len() != 8 {
                return Some(ParsedCommand::ReplyError(
                    "用法：/codex retry <8 位任务编号>（会再次消耗额度）".into(),
                ));
            }
            Some(ParsedCommand::Image(ImageCommand::Retry {
                prefix: parts[1].to_owned(),
            }))
        }
        "confirm" | "cancel" | "status" | "attach" => {
            let prefix = if parts.len() == 1 {
                None
            } else if parts.len() == 2 && parts[1].len() == 8 {
                Some(parts[1].to_owned())
            } else {
                return Some(ParsedCommand::ReplyError(format!(
                    "用法：/codex image {action} [8 位任务编号]；只剩一个待确认任务时可省略编号。"
                )));
            };
            let cmd = match action {
                "confirm" => ImageCommand::Confirm { prefix },
                "cancel" => ImageCommand::Cancel { prefix },
                "status" => ImageCommand::Status { prefix },
                _ => ImageCommand::Attach { prefix },
            };
            Some(ParsedCommand::Image(cmd))
        }
        "set" => {
            let mut rest_tokens = &parts[1..];
            let mut prefix = None;
            if let Some(&first) = rest_tokens.first()
                && first.len() == 8
                && first
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                prefix = Some(first.to_owned());
                rest_tokens = &rest_tokens[1..];
            }
            match split_image_options(rest_tokens) {
                Err(err) => Some(ParsedCommand::ReplyError(err)),
                Ok((options, rest)) => {
                    if !rest.is_empty() || options.is_empty() {
                        Some(ParsedCommand::ReplyError(
                            "请至少指定一个要调整的参数：--size / --quality / --background / --model / --max".into(),
                        ))
                    } else {
                        Some(ParsedCommand::Image(ImageCommand::Set { prefix, options }))
                    }
                }
            }
        }
        _ => {
            let (direct, sub_tokens) = if matches!(action, "create" | "generate" | "direct") {
                (action == "direct", &parts[1..])
            } else {
                (false, parts)
            };
            match split_image_options(sub_tokens) {
                Err(err) => Some(ParsedCommand::ReplyError(err)),
                Ok((options, prompt)) => {
                    if prompt.is_empty() {
                        Some(ParsedCommand::ReplyError(
                            "用法：/codex image <图片描述>".into(),
                        ))
                    } else {
                        Some(ParsedCommand::Image(ImageCommand::Create {
                            direct,
                            prompt,
                            options,
                        }))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_overrides_model_and_quality_regardless_of_order() {
        let parsed =
            parse_command("/codex image --max --model flare --quality low 一只纸鹤").unwrap();
        let ParsedCommand::Image(ImageCommand::Create {
            direct,
            prompt,
            options,
        }) = parsed
        else {
            panic!("expected create command");
        };
        assert!(!direct);
        assert_eq!(prompt, "一只纸鹤");
        assert_eq!(options.get("model").map(String::as_str), Some("sunburst"));
        assert_eq!(options.get("quality").map(String::as_str), Some("max"));
    }

    #[test]
    fn shortcuts_expand_to_image_subcommands() {
        assert_eq!(
            parse_command("/codex confirm 1234abcd"),
            Some(ParsedCommand::Image(ImageCommand::Confirm {
                prefix: Some("1234abcd".into())
            }))
        );
        assert_eq!(
            parse_command("/codex direct --size 1024x1024 hello"),
            Some(ParsedCommand::Image(ImageCommand::Create {
                direct: true,
                prompt: "hello".into(),
                options: BTreeMap::from([("size".into(), "1024x1024".into())]),
            }))
        );
    }
}
