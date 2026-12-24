//! 启动对账：用 `GetFileAttributesExW` 比较目录 mtime，找出软件关闭期间发生变化的目录。

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirProbe {
    /// 目录不存在
    Missing,
    /// 存在，返回最后修改时间（Unix 秒）
    Ok(u32),
    /// 无法访问（权限等）
    Error,
}

/// 读取目录的当前 mtime（等价于 GetFileAttributesExW(GetFileExInfoStandard)）。
pub fn probe_dir(path: &Path) -> DirProbe {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    let ok = unsafe {
        GetFileAttributesExW(
            PCWSTR(wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut core::ffi::c_void,
        )
    };
    if ok.is_err() {
        let code = unsafe { GetLastError() };
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
            return DirProbe::Missing;
        }
        return DirProbe::Error;
    }
    if data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
        || data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    {
        return DirProbe::Missing;
    }
    let ft = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
        | data.ftLastWriteTime.dwLowDateTime as u64;
    DirProbe::Ok(crate::util::unix_from_filetime(ft))
}

/// 把当前线程优先级降到低于正常（对账 I/O 温和）。
pub fn lower_current_thread_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let h = GetCurrentThread();
        let _ = SetThreadPriority(h, THREAD_PRIORITY_BELOW_NORMAL);
    }
}
