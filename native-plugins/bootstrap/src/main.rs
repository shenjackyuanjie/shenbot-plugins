//! 静态链接的极小启动器，允许 shenbot 只复制 exe 到任意影子目录。
//! 同进程显式从部署目录装入常驻宿主，不要求把动态标准库加入系统 PATH。
#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(not(windows))]
fn main() {
    eprintln!("共享 DLL 宿主仅支持 Windows");
    std::process::exit(1)
}
#[cfg(windows)]
#[allow(unsafe_code)]
fn main() -> std::io::Result<()> {
    use std::{io, os::windows::ffi::OsStrExt, path::PathBuf, ptr};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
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
    std::process::exit(start())
}
