//! 只加载锁步构建的可信产物。插件退场后仍可能有代码引用，所有映射都保留到进程退出。
#![allow(unsafe_code)]

use std::{
    ffi::{CStr, CString, c_void},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) fn resolve(path: &Path, name: &CStr) -> io::Result<*mut c_void> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "动态库需使用绝对路径",
        ));
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: 路径为 NUL 结尾的绝对路径，库及其依赖由部署者控制。
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(dl_error());
    }
    // SAFETY: 句柄始终有效；只查找固定入口，空地址不可调用。
    let ptr = unsafe {
        libc::dlerror();
        libc::dlsym(handle, name.as_ptr())
    };
    if ptr.is_null() {
        return Err(dl_error());
    }
    Ok(ptr)
}

fn dl_error() -> io::Error {
    // SAFETY: 在下一次动态链接操作前复制当前线程的错误信息。
    let err = unsafe { libc::dlerror() };
    if err.is_null() {
        return io::Error::other("动态库入口地址为空");
    }
    io::Error::other(
        unsafe { CStr::from_ptr(err) }
            .to_string_lossy()
            .into_owned(),
    )
}
