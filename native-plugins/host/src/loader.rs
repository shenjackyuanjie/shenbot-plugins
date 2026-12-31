//! 仅可信的锁步构建。插件关闭是逻辑退场，不卸载仍可能存在代码引用的动态库。
use crate::config::Unit;
use anyhow::{Context, Result, ensure};
use engine::FactoryFn;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use shen_runtime::Factory;
use std::{
    env::consts::{DLL_EXTENSION, DLL_PREFIX, DLL_SUFFIX},
    ffi::OsString,
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Deserialize)]
struct Build {
    abi: u32,
    id: String,
    engine: String,
    runtime: String,
    sha256: String,
}
// 启动时固定本进程的引擎指纹。磁盘上的新版不能改写当前进程身份。
static ABI: OnceLock<(String, String)> = OnceLock::new();
fn digest(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let n = f.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}
pub fn init(dir: &Path) -> Result<()> {
    engine::ext_common::set_shared_directory(dir).map_err(anyhow::Error::msg)?;
    cleanup_stale_shadows(&dir.join(".loaded"));
    let hashes = (
        digest(&dir.join(format!("{DLL_PREFIX}shen_engine{DLL_SUFFIX}")))?,
        digest(&std::env::current_exe()?)?,
    );
    ABI.set(hashes)
        .map_err(|_| anyhow::anyhow!("重复初始化共享引擎"))
}

/// 启动时清理历史未占用的影子动态库，避免 `.loaded/` 随多次热重载持续膨胀。
fn cleanup_stale_shadows(loaded_dir: &Path) {
    let Ok(entries) = fs::read_dir(loaded_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn resolve(file: &Path) -> Result<FactoryFn> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: 版本副本为绝对路径；映射及依赖的共享引擎在整个进程中保留。
    let h = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if h.is_null() {
        return Err(std::io::Error::last_os_error()).context("无法加载插件 DLL");
    }
    // SAFETY: 只加载同工具链、同一引擎构建的可信产物；导出由统一宏约束。
    let ptr = unsafe { GetProcAddress(h, c"shen_plugin_v1".as_ptr().cast()) }
        .context("缺少 shen_plugin_v1")?;
    Ok(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, FactoryFn>(ptr) })
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
fn resolve(file: &Path) -> Result<FactoryFn> {
    let ptr = crate::elf::resolve(file, c"shen_plugin_v1").context("无法加载插件 .so")?;
    // SAFETY: 同工具链和引擎的可信产物通过统一宏导出 Rust ABI 的 FactoryFn。
    Ok(unsafe { std::mem::transmute::<*mut std::ffi::c_void, FactoryFn>(ptr) })
}

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"))))]
fn resolve(_: &Path) -> Result<FactoryFn> {
    anyhow::bail!("共享宿主仅支持 Windows 和 Linux glibc")
}

fn factory_for(unit: &Unit) -> Result<FactoryFn> {
    static MODULES: Mutex<Vec<(String, FactoryFn)>> = Mutex::new(Vec::new());
    let (engine, runtime) = ABI.get().context("未初始化共享引擎")?;
    let sidecar = unit.library.with_extension(format!("{DLL_EXTENSION}.json"));
    let meta: Build = serde_json::from_slice(&fs::read(sidecar)?).context("无效构建清单")?;
    ensure!(
        meta.id == unit.id && meta.abi == 1 && meta.engine == *engine && meta.runtime == *runtime,
        "共享引擎或插件标识不匹配，需整组发布"
    );
    let actual = digest(&unit.library)?;
    ensure!(actual == meta.sha256, "插件文件与清单摘要不同");
    let mut modules = MODULES
        .lock()
        .map_err(|_| anyhow::anyhow!("映射表不可用"))?;
    if let Some((_, f)) = modules.iter().find(|(id, _)| *id == actual) {
        return Ok(*f);
    }
    ensure!(
        modules.len() < 128,
        "共享进程历史镜像已达上限，请排空并重启共享宿主"
    );
    let dir = unit
        .library
        .parent()
        .context("插件目录无效")?
        .join(".loaded");
    fs::create_dir_all(&dir)?;
    let copy = dir.join(format!("{}-{actual}{DLL_SUFFIX}", unit.id));
    if !copy.exists() {
        let tmp = dir.join(format!("{}.{}.tmp", actual, std::process::id()));
        fs::copy(&unit.library, &tmp)?;
        if let Err(e) = fs::rename(&tmp, &copy) {
            let _ = fs::remove_file(tmp);
            if !copy.exists() {
                return Err(e.into());
            }
        }
    }
    ensure!(digest(&copy)? == actual, "影子副本校验失败");
    let ptr = resolve(&copy)?;
    modules.push((actual, ptr));
    Ok(ptr)
}

pub fn register(unit: Unit) -> shen_runtime::Unit {
    shen_runtime::Unit {
        id: unit.id.clone(),
        enabled: unit.enabled,
        allow_self_reload: unit.allow_self_reload,
        drain_timeout_ms: unit.drain_timeout_ms,
        serial: unit.reload_mode == "serial",
        load: Box::new(move || load(&unit)),
    }
}

fn load(unit: &Unit) -> Result<Factory> {
    let create = factory_for(unit)?;
    let args = unit.args.iter().map(OsString::from).collect::<Vec<_>>();
    Ok(Arc::new(move || {
        catch_unwind(AssertUnwindSafe(|| create(args.clone())))
            .map_err(|_| anyhow::anyhow!("插件工厂 panic"))?
    }))
}
