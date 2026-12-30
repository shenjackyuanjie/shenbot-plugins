use std::{
    env, io,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

use super::protocol;
use crate::{Settings, archive};

const ROUNDS: u32 = 10000;
const PAIR_ROUNDS: u32 = 1000;
const PROCESS_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_OUTPUT: usize = 8 * 1024 * 1024;

fn executable(path: &Path) -> Option<PathBuf> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    // JS 引擎启动时会切换子进程工作目录，先固定相对 PATH 命中的程序。
    std::path::absolute(path).ok()
}

fn in_path(name: &str) -> Option<PathBuf> {
    let suffix = env::consts::EXE_SUFFIX;
    let file = if name.to_ascii_lowercase().ends_with(suffix) {
        name.to_owned()
    } else {
        format!("{name}{suffix}")
    };
    env::split_paths(&env::var_os("PATH")?).find_map(|dir| executable(&dir.join(&file)))
}

fn tswn_candidate(path: &Path) -> Option<PathBuf> {
    if let Some(file) = executable(path) {
        return Some(file);
    }
    let root = if path.ends_with("crates/tswn_core") {
        path.parent()?.parent()?
    } else {
        path
    };
    let file = format!("tswn-cli{}", env::consts::EXE_SUFFIX);
    ["target/debug", "target/release"]
        .into_iter()
        .find_map(|dir| executable(&root.join(dir).join(&file)))
}

pub(super) fn tswn_path(cfg: &Settings) -> Option<PathBuf> {
    let configured = cfg.tswn_cli_path.trim();
    if !configured.is_empty()
        && let Some(found) = tswn_candidate(Path::new(configured)).or_else(|| in_path(configured))
    {
        return Some(found);
    }
    let local = cfg.support_dir.join("name_utils");
    tswn_candidate(&local.join(format!("tswn-cli{}", env::consts::EXE_SUFFIX)))
        .or_else(|| tswn_candidate(&local.join("tswn-cli")))
        .or_else(|| in_path("tswn-cli"))
        .or_else(|| {
            let parent = cfg.support_dir.ancestors().nth(3)?;
            tswn_candidate(&parent.join("tswn-new"))
                .or_else(|| tswn_candidate(&parent.join("tswn-core")))
                .or_else(|| tswn_candidate(&parent.parent()?.join("namer/tswn-core")))
        })
}

// 引擎不能继承插件宿主的协议通道。读写并行，超时或请求取消时丢弃并终止子进程。
async fn process(
    cmd: &mut Command,
    input: &str,
    file_output: bool,
    fight: bool,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(if file_output {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let write = async move {
        if let Some(mut pipe) = stdin {
            pipe.write_all(input.as_bytes()).await?;
        }
        Ok::<_, io::Error>(())
    };
    let read = async move {
        let mut output = Vec::new();
        if let Some(mut pipe) = stdout {
            // fight JSONL 可能有大量逐帧轨迹，只保留尾部的 result。
            while pipe.read_buf(&mut output).await? != 0 {
                if output.len() > MAX_OUTPUT {
                    if !fight {
                        return Err(io::Error::other("output limit"));
                    }
                    output.drain(..MAX_OUTPUT / 2);
                }
            }
        }
        Ok(output)
    };
    let (_, bytes, status) = tokio::try_join!(write, read, child.wait())?;
    Ok((status, bytes))
}

// PATH 上的 node 可能只是版本管理器。业务调用必须直接启动实际引擎，
// 否则 kill_on_drop 只会停止启动器，遗留的孙进程仍持有管道。
async fn node_runtime(path: &Path) -> Option<(PathBuf, String)> {
    let mut probe = Command::new(path);
    probe.args(["-p", "JSON.stringify([process.execPath, process.version])"]);
    let (status, out) = timeout(
        Duration::from_secs(5),
        process(&mut probe, "", false, false),
    )
    .await
    .ok()?
    .ok()?;
    let (exe, version): (PathBuf, String) = serde_json::from_slice(&out).ok()?;
    (status.success() && exe.is_absolute() && exe.is_file()).then_some((exe, version))
}

async fn version(path: &Path) -> Option<String> {
    let (status, out) = timeout(
        Duration::from_secs(5),
        process(Command::new(path).arg("--version"), "", false, false),
    )
    .await
    .ok()?
    .ok()?;
    let raw = std::str::from_utf8(&out)
        .ok()?
        .trim()
        .lines()
        .next_back()?
        .trim();
    let value = raw.strip_prefix("tswn-cli ").unwrap_or(raw);
    (status.success() && value.len() <= 120 && value.contains(|c: char| c.is_ascii_digit()))
        .then(|| value.to_owned())
}

async fn snapshot(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).await?;
    Ok(json!({"sha256":hex::encode(Sha256::digest(&bytes)),"bytes":bytes.len()}))
}

pub(super) struct Engine {
    pub path: PathBuf,
    pub version: Option<String>,
    pub runtime: Option<&'static str>,
    pub(super) process_timeout: Duration,
    dir: PathBuf,
    asset: Value,
}

pub(super) enum Job<'a> {
    Js(&'static str),
    Fight,
    Bench,
    Pf,
    Diy,
    Cqp(&'a Path),
    Pair(&'a Path, &'a Path),
}

impl Job<'_> {
    fn operation(&self) -> &'static str {
        match self {
            Self::Js(mode) => mode,
            Self::Fight => "fight",
            Self::Bench => "auto",
            Self::Pf => "namer-pf",
            Self::Diy => "to-diy",
            Self::Pair(..) => "pair",
            Self::Cqp(_) => "cqp",
        }
    }

    async fn parse(
        &self,
        out: Vec<u8>,
        output_path: Option<PathBuf>,
        count: usize,
        score_only: bool,
    ) -> Result<(Value, String)> {
        if let Some(path) = output_path {
            anyhow::ensure!(
                fs::metadata(&path).await?.len() <= MAX_OUTPUT as u64,
                "output limit"
            );
            return protocol::file(self.operation(), &fs::read_to_string(path).await?, count);
        }
        if matches!(self, Self::Fight) {
            return protocol::fight(&String::from_utf8_lossy(&out));
        }
        let raw = std::str::from_utf8(&out)?;
        match self {
            Self::Js(mode) => protocol::md5(raw, *mode == "fight", score_only),
            Self::Bench => protocol::bench(raw),
            Self::Pf => protocol::pf(raw, count),
            _ => anyhow::bail!("missing output"),
        }
    }
}

pub(super) struct Run {
    pub text: String,
    pub data: Value,
    pub secs: f64,
}

impl Engine {
    pub async fn js(cfg: &Settings) -> Result<Option<Self>> {
        let runtimes = if cfg.use_bun {
            ["bun", "node"]
        } else {
            ["node", "bun"]
        };
        for runtime in runtimes {
            let Some(mut path) = in_path(runtime) else {
                continue;
            };
            let version = if runtime == "node" {
                let Some((exe, version)) = node_runtime(&path).await else {
                    continue;
                };
                path = exe;
                Some(version)
            } else {
                version(&path).await
            };
            let dir = cfg.support_dir.join("md5");
            let asset = if archive::active() {
                snapshot(&dir.join("md5.js")).await?
            } else {
                Value::Null
            };
            return Ok(Some(Self {
                version,
                path,
                runtime: Some(runtime),
                process_timeout: PROCESS_TIMEOUT,
                dir,
                asset,
            }));
        }
        Ok(None)
    }

    pub async fn tswn(cfg: &Settings) -> Option<Self> {
        let path = tswn_path(cfg)?;
        Some(Self {
            version: version(&path).await,
            path,
            runtime: None,
            process_timeout: PROCESS_TIMEOUT,
            dir: PathBuf::new(),
            asset: Value::Null,
        })
    }

    pub async fn run(
        &self,
        job: Job<'_>,
        input: &str,
        indexes: Option<&[usize]>,
        metric: Option<&str>,
    ) -> Result<Run> {
        let mut cmd = Command::new(&self.path);
        let mut settings = json!({});
        let mut input_meta = json!({"settings":{}});
        let archived = archive::active();
        let file = matches!(job, Job::Diy | Job::Cqp(_) | Job::Pair(..));
        let temp = if file {
            Some(tempfile::tempdir()?)
        } else {
            None
        };
        let mut output_path = None;
        let mut count = 0;
        if file || matches!(job, Job::Pf) {
            let mode = if matches!(job, Job::Diy) {
                "diy"
            } else {
                "plus"
            };
            let mut groups = Vec::new();
            for line in input.lines().filter(|s| !s.trim().is_empty()) {
                if archived {
                    let mut group = archive::group(line, mode)?;
                    group["input_index"] = json!(count);
                    groups.push(group);
                }
                count += 1;
            }
            input_meta = json!({"groups":groups,"grouping":"one_line_per_group","settings":{}});
        } else if archived {
            input_meta = archive::engine_input(input)?;
        }
        let op = job.operation();
        match job {
            Job::Js(mode) => {
                cmd.current_dir(&self.dir).args([
                    "md5-api.js",
                    mode,
                    &ROUNDS.to_string(),
                    "--json",
                ]);
                input_meta["runtime_version"] = json!(self.version);
                input_meta["engine_asset"] = self.asset.clone();
                settings["rounds_requested"] = json!(ROUNDS);
            }
            Job::Fight => {
                cmd.args(["fight", "--jsonl", "--max-rounds", "20000"]);
                settings["max_rounds_requested"] = json!(20000);
            }
            Job::Pf | Job::Bench => {
                if matches!(job, Job::Bench) {
                    cmd.arg("bench");
                }
                cmd.args([op, "-n", &ROUNDS.to_string()]);
                settings["rounds_requested"] = json!(ROUNDS);
            }
            Job::Diy | Job::Cqp(_) | Job::Pair(..) => {
                let dir = temp.as_ref().unwrap().path();
                let path = dir.join("players.txt");
                fs::write(&path, format!("{input}\n")).await?;
                let output = dir.join("output.txt");
                if let Job::Cqp(target) | Job::Pair(target, _) = job {
                    let pair = matches!(job, Job::Pair(..));
                    let rounds = if pair { PAIR_ROUNDS } else { ROUNDS };
                    let factored = target.extension().is_some_and(|ext| ext == "toml");
                    settings = json!({"target_factored":factored,"teammate_factored":pair,"keep_rq":true,"rounds_requested":rounds});
                    if archived {
                        input_meta["targets"] = snapshot(target).await?;
                    }
                    cmd.args(["bench", op, "-l"])
                        .arg(target)
                        .arg("-p")
                        .arg(path);
                    if factored {
                        cmd.arg("--target-factored");
                    }
                    if let Job::Pair(_, teammate) = job {
                        cmd.args(["--player-list-double-plus", "--teammate-list"])
                            .arg(teammate)
                            .args(["--teammate-factored", "--head", "4"]);
                        settings["head"] = json!(4);
                        settings["player_list_double_plus"] = json!(true);
                        if archived {
                            input_meta["teammates"] = snapshot(teammate).await?;
                        }
                    }
                    cmd.args(["-n", &rounds.to_string(), "--keep-rq", "-f", "--log"]);
                } else {
                    cmd.args(["to-diy", "-f"]).arg(path);
                };
                cmd.arg("-o").arg(&output);
                output_path = Some(output);
            }
        };
        let engine = if self.runtime.is_some() {
            "md5"
        } else {
            input_meta["engine_version"] = json!(self.version);
            "tswn"
        };
        for (k, v) in settings.as_object().unwrap() {
            input_meta["settings"][k] = v.clone();
        }
        let call = archive::begin_call(engine, op, indexes, metric, input_meta).await?;
        let start = Instant::now();
        let stdin = if file { "" } else { input };
        let run = timeout(
            self.process_timeout,
            process(&mut cmd, stdin, file, matches!(job, Job::Fight)),
        )
        .await;
        let secs = start.elapsed().as_secs_f64();
        let (reason, text, code) = match run {
            Err(elapsed) => {
                // 先提交超时终态，再中止整个批次，避免每个后续指标重复等待。
                call.fail("process_timeout", None).await?;
                return Err(elapsed.into());
            }
            Ok(Err(_)) => ("process_failed", "引擎运行失败", None),
            Ok(Ok((status, _))) if !status.success() => {
                ("engine_exit", "引擎计算失败", status.code())
            }
            Ok(Ok((status, out))) => {
                match job.parse(out, output_path, count, metric.is_some()).await {
                    Ok((data, text)) => {
                        call.success(data.clone(), status.code()).await?;
                        return Ok(Run { data, text, secs });
                    }
                    Err(_) => {
                        let text = if file {
                            "引擎结果无法解析或行数不一致"
                        } else {
                            "引擎结果无法解析"
                        };
                        ("parse_failed", text, status.code())
                    }
                }
            }
        };
        call.fail(reason, code).await?;
        Ok(Run {
            text: text.into(),
            data: Value::Null,
            secs,
        })
    }
}
