//! 仅从经审核的上游版本生成适配代码；不执行外仓脚本、不递归扫描目录。

use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

// web_craw 0.7.6，按此顺序逐文件：CRLF 转 LF，文件末尾追加一个零字节。
const FILES: &[&str] = &[
    "cli.rs",
    "config/defaults.rs",
    "config/mod.rs",
    "fingerprint.rs",
    "ica/mod.rs",
    "ica/process.rs",
    "ica/publish.rs",
    "ica/reports.rs",
    "ica/watch.rs",
    "monitor/mod.rs",
    "notifier.rs",
    "paths.rs",
    "persist.rs",
    "status/mod.rs",
];
const SHA256: &str = "8762bafd2374eb7cc19f194f035d3bad4648a64167cdb9a04b5e72a42964a184";

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ds_monitor_source)");
    println!("cargo::rerun-if-env-changed=DS_MONITOR_SOURCE");
    let Some(root) = env::var_os("DS_MONITOR_SOURCE") else {
        return;
    };
    let root = PathBuf::from(root).join("src");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut hash = Sha256::new();
    let mut sources = Vec::new();
    for &file in FILES {
        let path = root.join(file);
        println!("cargo::rerun-if-changed={}", path.display());
        let text = fs::read_to_string(path)
            .unwrap_or_else(|_| panic!("DS_MONITOR_SOURCE 缺少可读的 src/{file}"))
            .replace("\r\n", "\n");
        hash.update(text.as_bytes());
        hash.update([0]);
        sources.push((file, text));
    }
    assert_eq!(
        hex::encode(hash.finalize()),
        SHA256,
        "web_craw 源码有变，须重新审核适配点，不能直接更新摘要"
    );
    for (file, text) in sources {
        let path = out.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, adapt(file, text)).unwrap();
    }
    // 只消费上游模块的部分接口，不为 CLI 专用分支关闭本地代码检查。
    let modules = [
        "cli",
        "config",
        "fingerprint",
        "ica",
        "monitor",
        "notifier",
        "paths",
        "persist",
        "status",
    ]
    .map(|name| format!("#[allow(dead_code)] mod {name};\n"))
    .concat();
    fs::write(out.join("modules.rs"), modules).unwrap();
    println!("cargo::rustc-cfg=ds_monitor_source");
}

// 区段结束标记保留。先校验摘要再改写，绝不对未知版本猜测匹配。
fn splice(text: &mut String, start: &str, end: &str, replacement: &str) {
    let from = text.find(start).expect(start);
    let to = from + text[from..].find(end).expect(end);
    text.replace_range(from..to, replacement);
}

fn adapt(file: &str, mut s: String) -> String {
    match file {
        "ica/mod.rs" => {
            // 只复用 Handler；实例锁原先在 SDK run 的栈上，现由 Handler 持有。
            s = s
                .replace("mod process;", "#[allow(unsafe_code)] mod process;")
                .replace(
                    "pub(crate) use process::{run_worker, wait_worker_gate};",
                    "",
                )
                .replace(
                    "executable: PathBuf,",
                    "executable: crate::Worker, lock: OnceLock<File>, layer: ext_common::HostLogLayer, startup: OnceLock<String>,",
                )
                .replace("publisher: Publish,", "publisher: OnceLock<Publish>,")
                .replace("self.publisher.clone()", "self.publisher.get().unwrap().clone()")
                .replace("self.publisher.state()", "self.publisher.get().unwrap().state()")
                .replace(".publisher\n            .manual", ".publisher.get().unwrap()\n            .manual")
                .replace("self.publisher.cycle_done(false);", "self.publisher.get().unwrap().cycle_done(false);")
                .replace(
                    "impl PluginHandler for Plugin {",
                    "impl PluginHandler for Plugin { fn startup_error(&self) -> Option<String> { self.startup.get().cloned() }",
                )
                .replace(
                    r#"host.error(format!("ICA watch 启动失败: {error:#}"));"#,
                    r#"let _ = self.startup.set("监测 worker 启动失败，请检查宿主日志".into()); host.error(format!("ICA watch 启动失败: {error:#}"));"#,
                )
                .replace("HelloAck", "HostSnapshot")
                .replace(
                    "path: Some(PathBuf::from(paths::readable(&path))),\n                base64: None,",
                    "source: ica_ext_sdk::ImageSource::Path(PathBuf::from(paths::readable(&path))),",
                )
                .replace(
                    "self.log.attach(host.clone());",
                    "self.layer.attach(host.clone());",
                );
            splice(
                &mut s,
                "/// 配置校验和实例锁发生在 hello 之前",
                "let cfg_text =",
                r#"/// 工厂预检配置，实例锁在 on_ready 才获取。
pub(crate) fn build(config_path: String, mut options: Options, executable: crate::Worker, layer: ext_common::HostLogLayer) -> Result<(PluginManifest, impl PluginHandler)> {
    ensure!(!options.publish, "共享模式不允许 --publish 自动发布");
    options.state_file = executable.state_path(&options.state_file)?;
    "#,
            );
            // 宿主先预检候选，旧代退场后才 on_ready；此时才能取锁及读取最终意图。
            splice(
                &mut s,
                "let saved: SavedState",
                "let image_limiter",
                "let enabled = false; ",
            );
            splice(
                &mut s,
                "let publisher = Publish::load(",
                "notifier::configure",
                "let publisher = OnceLock::new(); ",
            );
            s = s
                .replace("let cfg: config::Config =", "let mut cfg: config::Config =")
                .replace(
                    "notifier::configure(&cfg.noticer);",
                    "executable.resolve_reports(&mut cfg)?;",
                );
            splice(
                &mut s,
                "executable: std::env::current_exe()",
                "lifecycle: Mutex::new",
                "executable, lock: OnceLock::new(), layer, startup: OnceLock::new(), ",
            );
            splice(
                &mut s,
                "ica_ext_sdk::run(manifest, plugin)",
                "#[ica_ext_sdk::async_trait]",
                "Ok((manifest, plugin)) }\n",
            );
            // 禁止自动发布与构建外仓。手动发布仍走原管理员鉴权。
            splice(
                &mut s,
                "if self.options.publish {",
                "if lifecycle.enabled",
                r#"
        let mut lifecycle = self.lifecycle.lock().await;
        let load = || -> Result<bool> {
            let state = &self.options.state_file;
            let lock = lock_state_file(state)?;
            let saved: SavedState = persist::read_json_or_default(state)?;
            let publisher = Publish::load(state.with_extension("publish.json"), self.log.clone())?;
            ensure!(self.lock.set(lock).is_ok() && self.publisher.set(publisher).is_ok(), "重复激活");
            Ok(saved.enabled.unwrap_or(!self.options.start_paused))
        };
        match load() {
            Ok(enabled) => lifecycle.enabled = enabled,
            Err(error) => {
                let _ = self.startup.set("无法独占或加载监测状态".into());
                host.error(format!("监测状态初始化失败: {error:#}"));
                return;
            }
        }
        "#,
            );
            splice(&mut s, "async fn update(", "async fn images(", "");
            s = s
                .replace(
                    "self.update(host, message).await",
                    r#"Err(anyhow!("共享模式请由宿主管理员单独更新插件与 worker"))"#,
                )
                .replace("管理员构建 release 并请求宿主热切", "共享模式不可用")
                .replace(
                    r#"std::path::absolute(".ds-monitor-tmp")?"#,
                    r#"self.executable.dir.join(".ds-monitor-tmp")"#,
                );
        }
        "ica/process.rs" => {
            // 不编入可读 stdin、改变进程 cwd 或 exit 的 worker 入口。
            splice(
                &mut s,
                "pub(crate) fn wait_worker_gate",
                "pub(super) struct Process",
                "",
            );
            s = s
                .replace("use std::io::Read as _;", "")
                .replace("use std::path::{Path, PathBuf};", "")
                .replace("executable: &Path", "executable: &crate::Worker")
                .replace(
                    "Command::new(executable);",
                    "Command::new(&executable.binary); command.current_dir(&executable.dir);",
                );
        }
        "ica/watch.rs" => {
            s = s
                .replace("use std::path::Path;", "")
                .replace("executable: &Path", "executable: &crate::Worker");
        }
        "ica/publish.rs" => {
            s = s
                .replace("exe: &Path", "exe: &crate::Worker")
                .replace("archive_entries()", "archive_entries(&exe.dir)")
                .replace(
                    "fn archive_entries(&exe.dir)",
                    "fn archive_entries(dir: &Path)",
                )
                .replace(
                    r#"File::open("site/data/site.json")"#,
                    r#"File::open(dir.join("site/data/site.json"))"#,
                )
                .replace(
                    r#"Path::new("deploy.ps1")"#,
                    r#"exe.dir.join("deploy.ps1")"#,
                );
        }
        "config/mod.rs" => {
            // serve-ica 只解析已有配置；不嵌入示例或自动创建文件。
            splice(
                &mut s,
                "use anyhow::",
                "mod defaults;",
                "use serde::Deserialize;\n",
            );
            s.truncate(s.find("/// 读取配置文件；").unwrap());
        }
        "fingerprint.rs" => {
            s = s.replace(
                "old_counts.map_or(true, |old|",
                "old_counts.is_none_or(|old|",
            );
        }
        "monitor/mod.rs" => {
            let function = s
                .split_once("pub fn latest_docs_manifest")
                .unwrap()
                .1
                .split_once("\n}")
                .unwrap()
                .0;
            s = format!(
                "use anyhow::Result; use std::path::{{Path, PathBuf}}; pub fn latest_docs_manifest{function}\n}}"
            );
        }
        _ => {}
    }
    // --all-targets 也会编译 lib test；不拉入上游针对独立 CLI 的内联测试和夹具。
    if let Some(start) = s.find("#[cfg(test)]\nmod tests {") {
        s.truncate(start);
    }
    s.replace("#[cfg(test)]\nmod tests;", "")
}
