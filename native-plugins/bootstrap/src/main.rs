//! 静态链接的极小启动器，允许 shenbot 只复制可执行文件到任意影子目录。
//! 同进程显式从部署目录装入常驻宿主，不要求把动态标准库加入系统 PATH。
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod elf;

#[cfg(not(any(windows, all(target_os = "linux", target_env = "gnu"))))]
fn main() {
    eprintln!("共享宿主仅支持 Windows 和 Linux glibc");
    std::process::exit(1)
}

#[cfg(any(windows, all(target_os = "linux", target_env = "gnu")))]
fn main() -> std::io::Result<()> {
    use std::{io, path::PathBuf};

    // 主进程只复制了引导器，真实部署目录由 --config 所在目录确定。
    let mut args = std::env::args_os();
    let config = args
        .find(|a| a == "--config")
        .and_then(|_| args.next())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "缺少 --config PATH"))?;
    let config = std::path::absolute(PathBuf::from(config))?;
    let dir = config
        .parent()
        .ok_or_else(|| io::Error::other("清单路径无效"))?;
    let start = entry(dir)?;
    std::process::exit(start())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn entry(dir: &std::path::Path) -> std::io::Result<extern "C" fn() -> i32> {
    use std::{io, os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let path = dir.join("shen_host.dll");
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: 限定可信部署目录和系统目录；不从用户消息加载路径，不卸载宿主。
    let h = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 本工作区的 shen_host.dll 总是导出此固定 C 签名。
    let entry = unsafe { GetProcAddress(h, c"shen_host_main".as_ptr().cast()) }
        .ok_or_else(io::Error::last_os_error)?;
    let start: extern "C" fn() -> i32 = unsafe { std::mem::transmute(entry) };
    Ok(start)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
fn entry(dir: &std::path::Path) -> std::io::Result<extern "C" fn() -> i32> {
    // 引擎由宿主的 DT_NEEDED 和部署时设置的 RUNPATH 引入。
    let entry = elf::resolve(&dir.join("libshen_host.so"), c"shen_host_main")?;
    // SAFETY: 本工作区的常驻宿主导出此固定 C 签名。
    let start: extern "C" fn() -> i32 = unsafe { std::mem::transmute(entry) };
    Ok(start)
}
