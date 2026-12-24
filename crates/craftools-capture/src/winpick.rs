//! 截图选区的窗口感知：在冻结截图上按 z 序枚举可见顶层窗口，找出光标下的窗口边界。
//!
//! 截图浮层本身是全屏置顶窗口，`WindowFromPoint` 只会返回浮层自己；这里改为按
//! `EnumWindows` 的自上而下顺序过滤出可见、未最小化、未被 DWM 藏起（cloaked）的窗口，
//! 用 DWM 扩展窗口边界（不含不可见阴影）作为高亮/点选区域，并跳过桌面、任务栏、
//! 输入法/开始菜单宿主等系统壳层窗口，避免光标停在空白桌面时把整屏当成一个窗口。
//!
//! 纯几何函数（`pick_window_at` / `snap_point_to_edges`）与 Win32 枚举分离，便于单测。

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible,
    GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};

use crate::Rect;

const OVERLAY_CLASS: &str = "CraftoolsCaptureOverlayWnd";
const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
];

/// 系统壳层窗口（桌面/任务栏/开始菜单与搜索宿主）不作为可选窗口。
fn is_shell_class(class: &str) -> bool {
    SHELL_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(class))
}

/// 按给定顺序（自上而下）返回包含点的第一个窗口矩形；矩形尺寸为 0 时跳过。
pub fn pick_window_at(windows: &[Rect], x: i32, y: i32) -> Option<Rect> {
    windows
        .iter()
        .copied()
        .find(|r| r.w > 0 && r.h > 0 && x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h)
}

/// 把点吸附到 `threshold` 像素内最近的窗口左/右/上/下边；超出阈值则保持原坐标。
pub fn snap_point_to_edges(x: i32, y: i32, windows: &[Rect], threshold: i32) -> (i32, i32) {
    if threshold <= 0 {
        return (x, y);
    }
    let (mut best_x, mut best_dx) = (None, threshold + 1);
    let (mut best_y, mut best_dy) = (None, threshold + 1);
    for r in windows {
        for edge in [r.x, r.x + r.w] {
            let d = (x - edge).abs();
            if d <= threshold && d < best_dx {
                best_dx = d;
                best_x = Some(edge);
            }
        }
        for edge in [r.y, r.y + r.h] {
            let d = (y - edge).abs();
            if d <= threshold && d < best_dy {
                best_dy = d;
                best_y = Some(edge);
            }
        }
    }
    (best_x.unwrap_or(x), best_y.unwrap_or(y))
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn window_bounds(hwnd: HWND) -> Option<Rect> {
    let mut rc = RECT::default();
    let mut got = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if !got || w <= 0 || h <= 0 {
        rc = RECT::default();
        got = unsafe { GetWindowRect(hwnd, &mut rc).is_ok() };
    }
    if !got {
        return None;
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        None
    } else {
        Some(Rect { x: rc.left, y: rc.top, w, h })
    }
}

struct Collector {
    exclude: isize,
    rects: Vec<Rect>,
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let c = &mut *(lparam.0 as *mut Collector);
    if hwnd.0 as isize == c.exclude {
        return BOOL(1);
    }
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return BOOL(1);
    }
    if is_cloaked(hwnd) {
        return BOOL(1);
    }
    let class = class_name(hwnd);
    if class.eq_ignore_ascii_case(OVERLAY_CLASS) || is_shell_class(&class) {
        return BOOL(1);
    }
    if let Some(rect) = window_bounds(hwnd) {
        c.rects.push(rect);
    }
    BOOL(1)
}

/// 枚举当前虚拟屏幕坐标系下、自上而下 z 序的可见顶层窗口矩形。
pub fn visible_windows(exclude: HWND) -> Vec<Rect> {
    let mut collector = Collector {
        exclude: exclude.0 as isize,
        rects: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(collect_window),
            LPARAM(&mut collector as *mut Collector as isize),
        );
    }
    collector.rects
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn topmost_window_containing_point_is_picked_from_enumeration_order() {
        let windows = [rect(100, 100, 400, 300), rect(200, 150, 400, 300)];
        assert_eq!(pick_window_at(&windows, 250, 200), Some(windows[0]));
        assert_eq!(pick_window_at(&windows, 550, 400), Some(windows[1]));
        assert_eq!(pick_window_at(&windows, 100, 100), Some(windows[0]));
        assert_eq!(pick_window_at(&windows, 500, 100), None);
    }

    #[test]
    fn zero_sized_windows_are_never_picked() {
        let windows = [rect(10, 10, 0, 50), rect(10, 10, 50, 0)];
        assert_eq!(pick_window_at(&windows, 10, 10), None);
    }

    #[test]
    fn snap_point_moves_to_nearest_window_edge_within_threshold_only() {
        let windows = [rect(100, 100, 200, 150)];
        assert_eq!(snap_point_to_edges(104, 247, &windows, 6), (100, 250));
        assert_eq!(snap_point_to_edges(305, 95, &windows, 6), (300, 100));
        assert_eq!(snap_point_to_edges(150, 180, &windows, 6), (150, 180));
        assert_eq!(snap_point_to_edges(107, 250, &windows, 6), (107, 250));
        assert_eq!(snap_point_to_edges(104, 247, &windows, 0), (104, 247));
    }

    #[test]
    fn shell_classes_are_excluded_but_regular_app_windows_are_kept() {
        assert!(is_shell_class("Progman"));
        assert!(is_shell_class("WorkerW"));
        assert!(is_shell_class("Shell_TrayWnd"));
        assert!(is_shell_class("Windows.UI.Core.CoreWindow"));
        assert!(!is_shell_class("Notepad"));
        assert!(!is_shell_class("Chrome_WidgetWin_1"));
    }
}
