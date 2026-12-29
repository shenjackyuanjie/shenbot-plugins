//! 仅可信的锁步构建。插件关闭是逻辑退场，不对存在潜在代码引用的 DLL 执行 FreeLibrary。
use crate::config::Unit;
use anyhow::{Context, Result, ensure};
use engine::{FactoryFn, Instance};
use ica_ext_sdk::{PluginHandler, PluginManifest};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

pub type Factory = Arc<dyn Fn() -> Result<Instance> + Send + Sync>;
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
    let mut hash = Sha256::new();
    std::io::copy(&mut f, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
pub fn init(dir: &Path) -> Result<()> {
    ica_ext_sdk::utils::set_shared_directory(dir).map_err(anyhow::Error::msg)?;
    let hashes = (
        digest(&dir.join("shen_engine.dll"))?,
        digest(&dir.join("shen_host.dll"))?,
    );
    ABI.set(hashes)
        .map_err(|_| anyhow::anyhow!("重复初始化共享引擎"))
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
#[cfg(not(windows))]
fn resolve(_: &Path) -> Result<FactoryFn> {
    anyhow::bail!("共享 DLL 仅支持 Windows")
}

fn factory_for(unit: &Unit) -> Result<FactoryFn> {
    static MODULES: Mutex<Vec<(String, FactoryFn)>> = Mutex::new(Vec::new());
    let (engine, runtime) = ABI.get().context("未初始化共享引擎")?;
    let meta: Build = serde_json::from_slice(&fs::read(unit.library.with_extension("dll.json"))?)
        .context("无效构建清单")?;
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
        .context("DLL 目录无效")?
        .join(".loaded");
    fs::create_dir_all(&dir)?;
    let copy = dir.join(format!("{}-{}.dll", unit.id, actual));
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

pub fn load(unit: &Unit) -> Result<(PluginManifest, Arc<dyn PluginHandler>, Factory)> {
    let create = factory_for(unit)?;
    let id = unit.id.clone();
    let args = unit.args.iter().map(OsString::from).collect::<Vec<_>>();
    let f: Factory = Arc::new(move || {
        let (manifest, handler) = catch_unwind(AssertUnwindSafe(|| create(args.clone())))
            .map_err(|_| anyhow::anyhow!("插件工厂 panic"))??;
        ensure!(manifest.id == id, "DLL 与配置 ID 不符");
        Ok((manifest, handler))
    });
    let (m, h) = f()?;
    Ok((m, h, f))
}
