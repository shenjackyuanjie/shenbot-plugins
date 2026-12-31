//! 解析升级命令、核验宿主权限、调用同目录 `shenctl` 构建并请求热切。
//! 不再反向依赖 `shenctl` crate，避免把 CLI 依赖编译进常驻 `shen_engine`。
use std::{
    fs::{self, File},
    future::Future,
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
    time::Duration,
};

use ica_ext_sdk::{HostClient, NewMessage, SdkError, SendMessage};
use tokio::{process::Command, time::timeout};

/// 只由原生宿主在启动时登记，路径不来自聊天输入。
static SHARED_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_shared_directory(path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("发布目录必须是绝对路径");
    }
    SHARED_DIR
        .set(path.to_owned())
        .map_err(|_| "已登记发布目录")
}

/// 命令与插件 ID 均只能来自编译期常量，不接受聊天消息指定的包名或目录。
#[macro_export]
macro_rules! upgrade {
    ($command:expr, $unit_id:expr) => {
        $crate::Upgrade::new($command, $unit_id)
    };
}

pub struct Upgrade {
    pub command: &'static str,
    pub unit_id: &'static str,
}

struct Build {
    unit_id: &'static str,
    workspace: PathBuf,
    shared_dir: PathBuf,
    _lock: File,
}

fn native_workspace(dir: &Path) -> Option<PathBuf> {
    // 即使从 Bot 启动，升级锁与 Git 快进也只作用于业务仓。
    let candidate = if dir.join("crates/shenctl/Cargo.toml").is_file() {
        dir.parent()?.join("ica-plugin/native-plugins")
    } else if dir.join("native-plugins/Cargo.toml").is_file() {
        dir.join("native-plugins")
    } else {
        dir.to_path_buf()
    };
    (candidate.join("Cargo.toml").is_file()
        && candidate.join("host/Cargo.toml").is_file()
        && candidate.join("engine/Cargo.toml").is_file()
        && candidate.join("ext-common/Cargo.toml").is_file())
    .then_some(candidate)
}

/// 优先使用启动目录；也支持从发布目录启动的实例。
fn locate_workspace(shared_dir: &Path) -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(native_workspace)
        .or_else(|| shared_dir.ancestors().take(5).find_map(native_workspace))
}

impl Build {
    fn prepare(unit_id: &'static str) -> Result<Self, &'static str> {
        let shared_dir = SHARED_DIR.get().ok_or("发布目录未设置")?.clone();
        let workspace = locate_workspace(&shared_dir)
            .ok_or("找不到 native-plugins 工作区，请检查启动目录或发布位置。")?;
        let target_dir = workspace.join("target");
        let file = fs::create_dir_all(&target_dir)
            .and_then(|()| {
                File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(target_dir.join(".ica-upgrade.lock"))
            })
            .map_err(|_| "无法创建升级锁，请检查构建目录权限。")?;
        fs2::FileExt::try_lock_exclusive(&file)
            .map_err(|_| "工作区构建锁不可用，可能有其他插件正在构建或升级，请稍后再试。")?;
        Ok(Self {
            unit_id,
            workspace,
            shared_dir,
            _lock: file,
        })
    }

    async fn run_build(&self, pull: bool) -> Result<(), &'static str> {
        let tool = self
            .shared_dir
            .join(format!("shenctl{}", std::env::consts::EXE_SUFFIX));
        if !tool.is_file() {
            return Err("发布目录缺少 shenctl，请先整组发布构建工具。未构建、未重载。");
        }
        if pull {
            self.run(
                Command::new("git").args(["diff", "--quiet", "HEAD", "--"]),
                30,
                "有未提交的改动或 Git 检查失败，未拉取也未重载。",
            )
            .await?;
            self.run(
                Command::new("git").args(["pull", "--ff-only", "--no-rebase"]),
                120,
                "Git 快进更新失败，请检查上游、网络或分支状态。未构建、未重载。",
            )
            .await?;
        }
        // 升级互斥锁（.ica-upgrade.lock）与 shenctl 构建锁（.shenctl.lock）分两层持有，避免子进程自锁。
        let mut command = Command::new(tool);
        command
            .args(["build", self.unit_id, "--output-dir"])
            .arg(&self.shared_dir);
        self.run(
            &mut command,
            900,
            "原生插件构建或兼容检查失败，未切换；引擎变化需停机整组发布。",
        )
        .await
    }

    async fn run(
        &self,
        command: &mut Command,
        secs: u64,
        failed: &'static str,
    ) -> Result<(), &'static str> {
        command
            .current_dir(&self.workspace)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        match timeout(Duration::from_secs(secs), command.status()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(_) => Err(failed),
            Err(_) => Err("升级操作超时，未请求重载。请检查工作区状态。"),
        }
    }
}

impl Upgrade {
    pub const fn new(command: &'static str, unit_id: &'static str) -> Self {
        Self { command, unit_id }
    }

    /// 在业务解析前、插件原有房间过滤后调用。返回 true 表示命令已消费。
    pub async fn handle(&self, host: &HostClient, msg: &NewMessage) -> bool {
        self.handle_with(host, msg, |reply| host.send_message(reply))
            .await
    }

    /// 需要登记出站回显的插件可自定义回执发送方式。
    pub async fn handle_with<F, Fut>(&self, host: &HostClient, msg: &NewMessage, send: F) -> bool
    where
        F: Fn(SendMessage) -> Fut,
        Fut: Future<Output = Result<(), SdkError>>,
    {
        if msg.is_from_self || msg.room_id == 0 || msg.is_reply {
            return false;
        }
        let mut words = msg.content.split_whitespace();
        if words.next() != Some(self.command) || words.next() != Some("upgrade") {
            return false;
        }
        let reply = |text: String| {
            send(SendMessage {
                room_id: msg.room_id,
                reply_to: Some(msg.msg_id.clone()),
                text: Some(text),
                images: Vec::new(),
            })
        };
        if !msg.is_admin {
            let _ = reply("仅宿主管理员可以升级插件。".into()).await;
            return true;
        }
        let pull = match (words.next(), words.next()) {
            (None, _) => false,
            (Some("git"), None) => true,
            _ => {
                let _ = reply(format!("用法：{} upgrade [git]", self.command)).await;
                return true;
            }
        };

        if !host.scoped_reload_allowed() {
            let _ = reply("原生插件未获自重载权限，未构建。".into()).await;
            return true;
        }
        let work = match Build::prepare(self.unit_id) {
            Ok(work) => work,
            Err(reason) => {
                let _ = reply(reason.into()).await;
                return true;
            }
        };
        let action = if pull {
            "快进更新并构建"
        } else {
            "从本地源码构建"
        };
        let _ = reply(format!("正在{action} {}，成功后请求热重载。", self.unit_id)).await;
        let result = match work.run_build(pull).await {
            Err(reason) => reason,
            Ok(()) => match host
                .request_reload(Some(format!("{} upgrade", self.command)))
                .await
            {
                Ok(()) => "构建成功，宿主已受理热重载。请用 /bot-ls 确认新版状态。",
                Err(SdkError::Rejected(_)) => {
                    "构建成功，宿主拒绝重载。请检查 allow_self_reload 和插件状态。"
                }
                Err(_) => "构建成功，未取得重载回执。请先用 /bot-ls 核对状态。",
            },
        };
        if reply(format!("{}：{result}", self.unit_id)).await.is_err() {
            host.warn("插件升级结果未取得消息回执，请查看 /bot-ls。");
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn upgrade_rejects_untrusted_and_malformed_requests_before_build() {
        struct Stub;
        impl ica_ext_sdk::HostServices for Stub {}
        let root = HostClient::new(std::sync::Arc::new(Stub));
        let host = root.scoped("demo".into(), None);
        let upgrade = Upgrade::new("/test", "demo");
        for (content, admin, expected) in [
            ("/test upgrade git", false, "宿主管理员"),
            ("/test upgrade git --force", true, "用法"),
            ("/test upgrade", true, "未获自重载权限"),
        ] {
            let message = serde_json::from_value(serde_json::json!({
                "room_id":-1,"msg_id":"upgrade","sender_id":2,"sender_name":"test","role":"owner","content":content,"time_ms":10,
                "is_from_self":false,"is_admin":admin,"is_reply":false,"files":[]
            })).unwrap();
            let replies = std::cell::RefCell::new(Vec::new());
            assert!(
                upgrade
                    .handle_with(&host, &message, |reply| {
                        replies.borrow_mut().push(reply);
                        std::future::ready(Ok(()))
                    })
                    .await
            );
            let replies = replies.into_inner();
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0].reply_to.as_deref(), Some("upgrade"));
            assert!(replies[0].text.as_ref().unwrap().contains(expected));
        }
    }
}
