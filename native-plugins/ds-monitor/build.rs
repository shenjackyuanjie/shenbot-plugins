//! 只校验可选监测源码并选择入口。Rust 直接编译外仓模块，不生成或改写源码。

use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

// web_craw 0.7.7：按相对路径、零字节、规范化换行的内容、零字节依次计算。
const FILES: &[&str] = &[
    "src/ica_plugin.rs",
    "src/ica/mod.rs",
    "src/ica/balance.rs",
    "src/ica/factory.rs",
    "src/ica/process.rs",
    "src/ica/publish.rs",
    "src/ica/reports.rs",
    "src/ica/watch.rs",
    "src/monitor_target.rs",
    "src/config/mod.rs",
    "src/config/defaults.rs",
    "src/docs_archive.rs",
    "src/fingerprint.rs",
    "src/notifier.rs",
    "src/paths.rs",
    "src/persist.rs",
    "src/status/mod.rs",
    "config.example.toml",
    "src/config/tests.rs",
    "src/fingerprint/tests.rs",
    "src/ica/tests.rs",
    "src/notifier/tests.rs",
    "src/status/tests.rs",
];
const SHA256: &str = "adc8ca597c8c70aa25ace78538992854b2eb5a1c44de7565fccbf144bffbd58d";

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ds_monitor_source)");
    println!("cargo::rerun-if-env-changed=DS_MONITOR_SOURCE");
    let Some(root) = env::var_os("DS_MONITOR_SOURCE") else {
        return;
    };
    let root = PathBuf::from(root)
        .canonicalize()
        .expect("无法定位 DS_MONITOR_SOURCE");
    let mut hash = Sha256::new();
    for file in FILES {
        let path = root.join(file);
        println!("cargo::rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).unwrap_or_else(|_| panic!("缺少监测源码：{file}"));
        hash.update(file.as_bytes());
        hash.update([0]);
        hash.update(text.replace("\r\n", "\n").as_bytes());
        hash.update([0]);
    }
    assert_eq!(
        hex::encode(hash.finalize()),
        SHA256,
        "监测源码与已审核版本不符"
    );
    println!(
        "cargo::rustc-env=DS_MONITOR_ENTRY={}",
        root.join("src/ica_plugin.rs").display()
    );
    println!("cargo::rustc-cfg=ds_monitor_source");
}
