//! 升级构建计划。只接受本地插件声明，不读取聊天文本；持锁至请求换代结束。
use std::{
    fs::{self, File},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

/// 只由共享插件宿主在启动时登记，路径不来自聊天输入。
static SHARED_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn set_shared_directory(path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("共享发布目录必须是绝对路径");
    }
    SHARED_DIR
        .set(path.to_owned())
        .map_err(|_| "已登记共享插件目录")
}

pub struct Build {
    package: &'static str,
    workspace: &'static str,
    shared: bool,
    _lock: File,
}

impl Build {
    pub fn prepare(package: &'static str, shared: bool) -> Result<Self, &'static str> {
        // 独立 Admin 的 working_dir 是插件仓库根，其他入口均在 native-plugins。
        let workspace = if !shared && package == "admin-ext" {
            "native-plugins"
        } else {
            "."
        };
        let lock = Self::lock_workspace(workspace)?;
        Ok(Self {
            package,
            workspace,
            shared,
            _lock: lock,
        })
    }

    fn lock_workspace(workspace: &str) -> Result<File, &'static str> {
        let root = Path::new(workspace);
        if !root.join("Cargo.toml").is_file() {
            return Err("找不到 Cargo 工作区，请检查插件 working_dir。");
        }
        let dir = root.join("target");
        let file = fs::create_dir_all(&dir)
            .and_then(|()| {
                File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(dir.join(".ica-upgrade.lock"))
            })
            .map_err(|_| "无法创建升级锁，请检查构建目录权限。")?;
        fs2::FileExt::try_lock_exclusive(&file)
            .map_err(|_| "工作区升级锁不可用，可能有其他插件正在升级，请稍后再试。")?;
        Ok(file)
    }

    pub async fn run_build(&self, pull: bool) -> Result<(), &'static str> {
        let (mut command, failed) = if self.shared {
            let dir = SHARED_DIR.get().ok_or("共享发布目录未设置")?;
            let id = self
                .package
                .strip_suffix("-ext")
                .ok_or("不是受支持的共享插件")?;
            let tool = dir.join(format!("shenctl{}", std::env::consts::EXE_SUFFIX));
            if !tool.is_file() {
                return Err("共享发布目录缺少 shenctl，请先发布构建工具。未构建、未重载。");
            }
            let mut command = Command::new(tool);
            command.args(["build", id, "--output-dir"]).arg(dir);
            (
                command,
                "共享插件构建或兼容检查失败，未切换；引擎变化需停机整组发布。",
            )
        } else {
            let mut command = Command::new("cargo");
            command.args([
                "build",
                "--release",
                "--locked",
                "--manifest-path",
                "Cargo.toml",
                "--target-dir",
                "target",
                "-p",
                self.package,
                "--bin",
                self.package,
            ]);
            (
                command,
                "构建失败，未请求重载。请在工作区手动构建检查。上次运行版本不变。",
            )
        };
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
        self.run(&mut command, 900, failed).await
    }

    async fn run(
        &self,
        command: &mut Command,
        secs: u64,
        failed: &'static str,
    ) -> Result<(), &'static str> {
        command
            .current_dir(self.workspace)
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
