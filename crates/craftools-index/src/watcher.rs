//! `ReadDirectoryChangesW` 实时监听：每个根目录一个线程（bWatchSubtree=TRUE，64 KB 缓冲）。
//! 事件只把受影响的目录放入脏集合（由引擎的 delta 工作线程防抖后重枚举 diff）。

use crate::engine::EngineInner;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const BUFFER_SIZE: usize = 64 * 1024;
const WAIT_SLICE_MS: u32 = 50;

/// 监听一个根目录，直到 `stop` 置位。内部捕获 panic，不让线程异常影响进程。
pub fn watch_root(inner: Arc<EngineInner>, root: PathBuf, stop: Arc<AtomicBool>) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        watch_root_inner(&inner, &root, &stop)
    }));
}

fn watch_root_inner(inner: &Arc<EngineInner>, root: &Path, stop: &AtomicBool) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_IO_INCOMPLETE, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
        FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
        FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    let wide: Vec<u16> = root
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle: HANDLE = match unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    } {
        Ok(h) if !h.is_invalid() => h,
        _ => return,
    };
    let event: HANDLE = match unsafe { CreateEventW(None, true, false, None) } {
        Ok(e) if !e.is_invalid() => e,
        _ => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return;
        }
    };
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;
    // u32 对齐的 64 KB 缓冲
    let mut buf: Vec<u32> = vec![0u32; BUFFER_SIZE / 4];

    'outer: while !stop.load(Ordering::Relaxed) {
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        unsafe {
            let _ = ResetEvent(event);
        }
        let issued = unsafe {
            ReadDirectoryChangesW(
                handle,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                BUFFER_SIZE as u32,
                true,
                filter,
                None,
                Some(&mut ov),
                None,
            )
        };
        if issued.is_err() {
            // 瞬时错误（如目录正被占用）不应让监听永久退出；触发全量对账后稍后重试。
            inner.notify_overflow(root);
            for _ in 0..10 {
                if stop.load(Ordering::Relaxed) {
                    break 'outer;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            continue;
        }
        let mut bytes: u32 = 0;
        let mut completed = false;
        let mut overflow = false;
        loop {
            let w = unsafe { WaitForSingleObject(event, WAIT_SLICE_MS) };
            if w == WAIT_OBJECT_0 {
                match unsafe { GetOverlappedResult(handle, &ov, &mut bytes, false) } {
                    Ok(()) => {
                        completed = true;
                    }
                    Err(_) => {
                        let code = unsafe { GetLastError() };
                        if code == ERROR_IO_INCOMPLETE {
                            continue;
                        }
                        // ERROR_NOTIFY_ENUM_DIR 或其它错误 → 视为溢出，需要重扫
                        overflow = true;
                    }
                }
                break;
            }
            if stop.load(Ordering::Relaxed) {
                unsafe {
                    let _ = CancelIoEx(handle, Some(&ov));
                }
                let mut b2: u32 = 0;
                let _ = unsafe { GetOverlappedResult(handle, &ov, &mut b2, true) };
                break 'outer;
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if overflow {
            inner.notify_overflow(root);
        } else if completed {
            if bytes == 0 {
                inner.notify_overflow(root);
            } else {
                parse_notify_buffer(inner, root, &buf, bytes as usize);
            }
        }
    }
    unsafe {
        let _ = CloseHandle(event);
        let _ = CloseHandle(handle);
    }
}

/// 解析 `FILE_NOTIFY_INFORMATION` 链表，把每条变更所在父目录放入脏集合。
fn parse_notify_buffer(inner: &Arc<EngineInner>, root: &Path, buf: &[u32], bytes: usize) {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    let base = buf.as_ptr() as *const u8;
    let mut off = 0usize;
    let mut dirs: Vec<PathBuf> = Vec::new();
    loop {
        if off.checked_add(12).is_none_or(|e| e > bytes) {
            break;
        }
        // SAFETY: off 在缓冲范围内；FILE_NOTIFY_INFORMATION 为 4 字节对齐结构。
        let next = unsafe { (base.add(off) as *const u32).read_unaligned() } as usize;
        let name_len = unsafe { (base.add(off + 8) as *const u32).read_unaligned() } as usize;
        if !name_len.is_multiple_of(2) || (next != 0 && next < 12) {
            break;
        }
        if off.checked_add(12).and_then(|v| v.checked_add(name_len)).is_none_or(|e| e > bytes) {
            break;
        }
        let name_ptr = unsafe { base.add(off + 12) } as *const u16;
        let units = unsafe { std::slice::from_raw_parts(name_ptr, name_len / 2) };
        let rel = OsString::from_wide(units).to_string_lossy().into_owned();
        let rel_path = Path::new(&rel);
        let parent = rel_path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let dir = if parent.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(parent)
        };
        dirs.push(dir);
        if next == 0 {
            break;
        }
        off = match off.checked_add(next) {
            Some(o) if o > off => o,
            _ => break,
        };
    }
    if !dirs.is_empty() {
        inner.notify_dirty_dirs(&dirs);
    }
}
