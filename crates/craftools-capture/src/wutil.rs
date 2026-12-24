//! 极小的 Win32 辅助函数：宽字符串、DPI 感知、坐标/颜色转换。

use std::sync::Once;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// 把 Rust 字符串转成以 0 结尾的 UTF-16 缓冲区。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 生成 COLORREF（0x00BBGGRR）。
pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

/// 尽量把进程设为 Per-Monitor V2 DPI 感知；若已被设置为其它模式则忽略失败。
pub fn ensure_dpi_aware() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// 返回当前模块实例句柄（失败时返回空句柄，CreateWindow 仍可工作）。
pub fn module_instance() -> HINSTANCE {
    unsafe {
        match GetModuleHandleW(PCWSTR::null()) {
            Ok(m) => HINSTANCE(m.0),
            Err(_) => HINSTANCE(std::ptr::null_mut()),
        }
    }
}

/// 当前窗口 DPI 缩放系数（96 DPI = 1.0）。
pub fn dpi_scale_for_window(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let dpi = if dpi == 0 { 96 } else { dpi };
    (dpi as f32 / 96.0).clamp(0.5, 4.0)
}

/// 鼠标光标的屏幕坐标。
pub fn cursor_pos() -> (i32, i32) {
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    (pt.x, pt.y)
}

/// 从 WM_* 消息的 lParam 解析客户区坐标。
pub fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0 as u64;
    let x = (v & 0xFFFF) as u16 as i16 as i32;
    let y = ((v >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}
