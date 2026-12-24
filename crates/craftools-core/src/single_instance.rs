use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

/// 单实例守卫：成功获得时持有命名互斥量，drop 时释放/关闭。
pub struct SingleInstance {
    handle: isize,
}

// 互斥量句柄可安全跨线程关闭。
unsafe impl Send for SingleInstance {}
unsafe impl Sync for SingleInstance {}

impl SingleInstance {
    /// 已有实例在运行时返回 `None`。
    pub fn acquire() -> Option<Self> {
        unsafe {
            match CreateMutexW(None, true, w!("Local\\Craftools_SingleInstance")) {
                Ok(h) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(h);
                        None
                    } else {
                        Some(Self { handle: h.0 as isize })
                    }
                }
                Err(_) => None,
            }
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(HANDLE(self.handle as *mut std::ffi::c_void));
        }
    }
}
