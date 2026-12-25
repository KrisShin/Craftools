//! Windows 平台辅助：ShellExecute 打开、资源管理器定位、剪贴板文本、本地时间转换。

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromWindow, SetWindowRgn,
    HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMSBT_NONE,
    DWMSBT_TRANSIENTWINDOW,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CallWindowProcW, DefWindowProcW, FindWindowW, GetCursorPos, IsWindowVisible,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    PostMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow,
    GWLP_WNDPROC, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, MA_NOACTIVATE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
    WM_MOUSEACTIVATE, WM_PAINT, WM_STYLECHANGING, WM_WINDOWPOSCHANGING, WNDPROC, WINDOWPOS,
    WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::w;

/// 剪贴板 Unicode 文本格式（windows crate 未导出该常量）。
const CF_UNICODETEXT: u32 = 13;
use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, ShellExecuteW, AO_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    LoadIconW, SendMessageW, HICON, ICON_BIG, ICON_SMALL, WM_SETICON,
};

/// 应用图标（资源 ID 1，由 build.rs 编译嵌入）。失败时返回 None，调用方回退系统默认图标。
pub fn app_icon() -> Option<HICON> {
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        // MAKEINTRESOURCEW(1)：地址 1 表示资源整数 ID，不能用对齐后的 dangling 指针替代。
        let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
        LoadIconW(windows::Win32::Foundation::HINSTANCE(module.0), res_id).ok()
    }
}

/// 给主窗口设置大/小图标（任务栏、Alt+Tab 与窗口标题栏）。
pub fn apply_window_icon(hwnd: HWND) -> bool {
    let Some(hicon) = app_icon() else {
        return false;
    };
    unsafe {
        SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(hicon.0 as isize));
        SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(hicon.0 as isize));
    }
    true
}

/// 启用主窗口的透明玻璃渲染。
///
/// 设计取舍：不设置 `DWMWA_SYSTEMBACKDROP_TYPE=DWMSBT_TRANSIENTWINDOW`。实测在
/// OpenGL/glow 窗口中启用系统 Acrylic 系统背景后，DWM 会忽略 GL 帧缓冲的 alpha，
/// 界面变成完全不透明（用户反馈“完全不透出底层内容”）；关闭系统背景并沿用 winit
/// 在创建透明窗口时设置的 `DwmEnableBlurBehindWindow` 空区域后，DWM 才会按 GL 输出
/// 的逐像素 alpha 合成桌面内容，使半透明玻璃底板真正透出下层窗口。
/// `dark` 同步标题栏深色模式与圆角；返回是否成功启用透明渲染。
/// 暗色主题下启用 DWM Acrylic 背景获得轻微背景模糊；空区域模糊仍由 winit 在创建透明窗口时
/// 保留，从而不破坏 GL 帧缓冲 alpha。旧版 Windows 返回错误时自动退回无模糊透明合成。
fn set_backdrop(hwnd: HWND, enabled: bool, dark: bool) -> windows::core::Result<()> {
    let backdrop = if enabled && dark {
        DWMSBT_TRANSIENTWINDOW.0
    } else {
        DWMSBT_NONE.0
    };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        )
    }
}

pub fn apply_glass_backdrop(enabled: bool, dark: bool) -> bool {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if hwnd.0.is_null() {
            craftools_core::log_warn!("apply_glass_backdrop: 未找到主窗口");
            return false;
        }
        install_startup_show_suppressor(hwnd);
        apply_window_icon(hwnd);
        apply_borderless_style(hwnd);
        disable_dwm_transitions(hwnd);
        let backdrop_hr = set_backdrop(hwnd, enabled, dark);
        let dark_val = if dark { 1i32 } else { 0i32 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        apply_round_region(hwnd);
        if backdrop_hr.is_ok() {
            craftools_core::log_info!("透明玻璃合成已启用（dark={dark}, acrylic={}）", enabled && dark);
        } else {
            craftools_core::log_warn!("透明玻璃合成设置失败: {backdrop_hr:?}");
        }
        backdrop_hr.is_ok()
    }
}

/// 给无边框主窗口设置圆角窗口区域。
/// DWM 的圆角偏好在无边框窗口上不生效，因此用 `SetWindowRgn` 按窗口尺寸裁剪圆角。
pub fn apply_round_region(hwnd: windows::Win32::Foundation::HWND) {
    unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 {
            return;
        }
        let radius = crate::theme::WINDOW_RADIUS.min(w / 2).min(h / 2);
        let hrgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius * 2, radius * 2);
        if hrgn.0.is_null() {
            return;
        }
        if SetWindowRgn(hwnd, hrgn, true) == 0 {
            let _ = DeleteObject(HGDIOBJ(hrgn.0));
        }
    }
}

/// 窗口尺寸变化（如最大化/还原）后同步深色模式与圆角区域。
pub fn refresh_window_chrome(dark: bool) {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        apply_window_icon(hwnd);
        apply_borderless_style(hwnd);
        disable_dwm_transitions(hwnd);
        let dark_val = if dark { 1i32 } else { 0i32 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = set_backdrop(hwnd, true, dark);
        apply_round_region(hwnd);
    }
}

/// 启动首帧临时停放位置：eframe 0.32 首帧 `post_rendering` 会强制 `set_visible(true)`，
/// 即使随后 `Visible(false)` 立即隐藏，窗口仍会出现约一帧（实测 16ms）。这里叠加两层保护：
/// 1) 窗口过程钩子拦截启动期间的 `ShowWindow`/`SetWindowLong(WS_VISIBLE)`；
/// 2) 首帧渲染前记下居中坐标并把窗口移到屏幕外，首次真正唤起时再移回原位置。
static STARTUP_PARKED: AtomicBool = AtomicBool::new(false);
static STARTUP_X: AtomicI32 = AtomicI32::new(0);
static STARTUP_Y: AtomicI32 = AtomicI32::new(0);
static SUPPRESS_STARTUP_SHOW: AtomicBool = AtomicBool::new(false);
static PREV_MAIN_WNDPROC: AtomicIsize = AtomicIsize::new(0);

/// 拦截首帧期间 eframe/winit 对主窗口的强制显示请求（`ShowWindow(SW_SHOWNOACTIVATE)`
/// 与 `SetWindowLong(GWL_STYLE, WS_VISIBLE)`），避免首帧渲染后出现一帧窗口闪现。
unsafe extern "system" fn startup_suppress_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if SUPPRESS_STARTUP_SHOW.load(Ordering::SeqCst) {
        if msg == WM_WINDOWPOSCHANGING {
            let wp = lparam.0 as *mut WINDOWPOS;
            if !wp.is_null() && ((*wp).flags.0 & SWP_SHOWWINDOW.0) != 0 {
                (*wp).flags.0 &= !SWP_SHOWWINDOW.0;
            }
        } else if msg == WM_STYLECHANGING && wparam.0 as i32 == GWL_STYLE.0 {
            let ss = lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::STYLESTRUCT;
            if !ss.is_null() && ((*ss).styleNew & WS_VISIBLE.0) != 0 {
                (*ss).styleNew &= !WS_VISIBLE.0;
            }
        }
    }
    let prev = PREV_MAIN_WNDPROC.load(Ordering::SeqCst);
    if prev != 0 {
        let proc: WNDPROC = std::mem::transmute(prev);
        CallWindowProcW(proc, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn install_startup_show_suppressor(hwnd: HWND) {
    if PREV_MAIN_WNDPROC.load(Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            startup_suppress_wndproc as *const () as usize as isize,
        );
        if prev != 0 {
            PREV_MAIN_WNDPROC.store(prev, Ordering::SeqCst);
        }
    }
}

pub fn park_main_window_offscreen() {
    SUPPRESS_STARTUP_SHOW.store(true, Ordering::SeqCst);
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            STARTUP_X.store(rect.left, Ordering::SeqCst);
            STARTUP_Y.store(rect.top, Ordering::SeqCst);
            STARTUP_PARKED.store(true, Ordering::SeqCst);
            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                -32000,
                -32000,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

fn restore_startup_parked(hwnd: HWND) {
    SUPPRESS_STARTUP_SHOW.store(false, Ordering::SeqCst);
    if STARTUP_PARKED.swap(false, Ordering::SeqCst) {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                STARTUP_X.load(Ordering::SeqCst),
                STARTUP_Y.load(Ordering::SeqCst),
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// 强制显示并激活主窗口。
///
/// 窗口隐藏后仅靠 egui `ViewportCommand::Visible/Focus` 可能被系统前台锁定拦截，
/// 托盘菜单「设置」等入口需要直接调用 `ShowWindow` + `SetForegroundWindow` 才能立即弹出。
pub fn show_main_window() {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        restore_startup_parked(hwnd);
        apply_borderless_style(hwnd);
        disable_dwm_transitions(hwnd);
        // 全局热键回调线程不是前台线程时，Windows 会拒绝 SetForegroundWindow；
        // 临时挂接当前前台线程输入队列以获得置前权限，随后立即解除。
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, windows::Win32::Foundation::BOOL(1)).as_bool();
        // 仅用 SW_SHOW：此前先 SW_RESTORE 会让隐藏中的无边框窗口经历一次默认框架还原，
        // 表现为唤起/收起瞬间闪现系统默认窗口样式。
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, windows::Win32::Foundation::BOOL(0));
        }
    }
}

/// 直接隐藏主窗口（SW_HIDE，无系统收起动画）。
pub fn hide_main_window() {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if !hwnd.0.is_null() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// 独立搜索预览窗口的标题（与 `ui::preview_window_builder` 设置的标题一致）。
pub const PREVIEW_WINDOW_TITLE: &str = "Craftools · 预览";

/// 当前可见的启动器/设置主窗口句柄：优先原生启动器（启动器视图），否则 eframe 设置窗口。
fn active_main_hwnd() -> HWND {
    unsafe {
        let launcher = FindWindowW(PCWSTR::null(), w!("Craftools · 启动器")).unwrap_or_default();
        if !launcher.0.is_null() && IsWindowVisible(launcher).as_bool() {
            return launcher;
        }
        FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default()
    }
}

/// 物理像素矩形（left, top, right, bottom）。
pub type PxRect = (i32, i32, i32, i32);

/// 预览窗口所属显示器的工作区与主窗口矩形（物理像素）。
/// 供 `ui` 计算预览窗口的初始尺寸与摆放位置，避免在无 Win32 依赖的纯几何函数里读系统状态。
pub fn main_and_work_area_rects() -> Option<(PxRect, PxRect)> {
    unsafe {
        let hwnd = active_main_hwnd();
        if hwnd.0.is_null() {
            return None;
        }
        let mut main_rect = RECT::default();
        GetWindowRect(hwnd, &mut main_rect).ok()?;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        Some((
            (main_rect.left, main_rect.top, main_rect.right, main_rect.bottom),
            (info.rcWork.left, info.rcWork.top, info.rcWork.right, info.rcWork.bottom),
        ))
    }
}

/// 预览窗口当前物理像素矩形（left, top, right, bottom）；窗口不存在时返回 None。
pub fn preview_window_rect_physical() -> Option<PxRect> {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · 预览")).unwrap_or_default();
        if hwnd.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        GetWindowRect(hwnd, &mut rc).ok()?;
        Some((rc.left, rc.top, rc.right, rc.bottom))
    }
}

static PREV_PREVIEW_WNDPROC: AtomicIsize = AtomicIsize::new(0);

/// 拦截预览窗口的鼠标激活：即使系统或 winit 忽略 `WS_EX_NOACTIVATE`，点击标题区拖动
/// 也不会抢走启动器的键盘焦点（返回 `MA_NOACTIVATE` 时 Windows 仍继续派发鼠标消息）。
unsafe extern "system" fn preview_no_activate_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    let prev = PREV_PREVIEW_WNDPROC.load(Ordering::SeqCst);
    if prev != 0 {
        let proc: WNDPROC = std::mem::transmute(prev);
        CallWindowProcW(proc, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// 修饰独立预览窗口：去掉可能被 winit 恢复的边框、设为工具窗口且不抢焦点，
/// 并同步图标、圆角区域与深色模式属性。返回窗口是否已创建（尚未创建时调用方下一帧重试）。
pub fn configure_preview_window(dark: bool) -> bool {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · 预览")).unwrap_or_default();
        if hwnd.0.is_null() {
            return false;
        }
        let ours = preview_no_activate_wndproc as *const () as usize as isize;
        let mut need_chrome = false;
        if GetWindowLongPtrW(hwnd, GWLP_WNDPROC) != ours {
            let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ours);
            if prev != 0 {
                PREV_PREVIEW_WNDPROC.store(prev, Ordering::SeqCst);
                need_chrome = true;
            }
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let drop = WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0 | WS_DLGFRAME.0 | WS_SYSMENU.0;
        let new_style = (style & !drop) | WS_POPUP.0;
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let new_ex =
            (ex & !WS_EX_APPWINDOW.0) | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
        if new_style != style || new_ex != ex {
            SetWindowLongW(hwnd, GWL_STYLE, new_style as i32);
            SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex as i32);
            need_chrome = true;
        }
        if !need_chrome {
            return true;
        }
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        apply_window_icon(hwnd);
        disable_dwm_transitions(hwnd);
        let _ = set_backdrop(hwnd, true, dark);
        let dark_val = if dark { 1i32 } else { 0i32 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        apply_round_region(hwnd);
        true
    }
}

/// 去掉可能被系统或 winit 恢复的标题栏/边框/任务栏样式：无边框工具窗口，
/// 避免隐藏或恢复时闪现系统默认窗口框架。
fn apply_borderless_style(hwnd: HWND) {
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let drop = WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0 | WS_DLGFRAME.0 | WS_SYSMENU.0;
        let new_style = (style & !drop) | WS_POPUP.0;
        if new_style != style {
            SetWindowLongW(hwnd, GWL_STYLE, new_style as i32);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let new_ex = (ex & !0x0004_0000) | WS_EX_TOOLWINDOW.0;
        if new_ex != ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex as i32);
        }
        let _ = SetWindowPos(
            hwnd,
            HWND(std::ptr::null_mut()),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// 禁用 DWM 窗口过渡动画，避免显示/隐藏时出现系统默认框架或淡入淡出残影。
fn disable_dwm_transitions(hwnd: HWND) {
    let disabled = 1i32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &disabled as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAG_LAST_X: AtomicI32 = AtomicI32::new(0);
static DRAG_LAST_Y: AtomicI32 = AtomicI32::new(0);

/// 开始拖动无边框主窗口。
///
/// 设计取舍：不依赖 egui `ViewportCommand::StartDrag`（egui-winit 要求其内部
/// `window.has_focus()` 为真，而隐藏窗口被热键/托盘外部 `ShowWindow` 唤起时该状态
/// 可能不同步，导致拖动无响应）；也不投递 `WM_NCLBUTTONDOWN(HTCAPTION)` 进入系统
/// 模态移动循环——模态循环会阻塞 egui 重绘，透明窗口拖动时画面更新停顿表现为卡顿。
/// 改为每帧由主循环调用 `tick_window_drag` 跟随鼠标增量 `SetWindowPos`，拖动期间保持全速重绘。
pub fn begin_window_drag() {
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            DRAG_LAST_X.store(pt.x, Ordering::SeqCst);
            DRAG_LAST_Y.store(pt.y, Ordering::SeqCst);
        }
    }
    DRAG_ACTIVE.store(true, Ordering::SeqCst);
}

/// 推进主窗口自定义拖动；返回当前是否仍在拖动（调用方据此保持即时重绘）。
pub fn tick_window_drag() -> bool {
    if !DRAG_ACTIVE.load(Ordering::SeqCst) {
        return false;
    }
    unsafe {
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        if !down {
            DRAG_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        }
        let mut pt = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return true;
        }
        let lx = DRAG_LAST_X.swap(pt.x, Ordering::SeqCst);
        let ly = DRAG_LAST_Y.swap(pt.y, Ordering::SeqCst);
        let (dx, dy) = (pt.x - lx, pt.y - ly);
        if dx != 0 || dy != 0 {
            let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
            if !hwnd.0.is_null() {
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_ok() {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND(std::ptr::null_mut()),
                        rc.left + dx,
                        rc.top + dy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }
    true
}

static PREVIEW_DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static PREVIEW_DRAG_LAST_X: AtomicI32 = AtomicI32::new(0);
static PREVIEW_DRAG_LAST_Y: AtomicI32 = AtomicI32::new(0);

/// 开始拖动独立预览窗口（标题区按下时调用，与主窗口自定义拖动同思路）。
pub fn begin_preview_window_drag() {
    // 幂等：拖动期间调用方每帧都可能重复调用，不能反复重设基准点，否则窗口位移恒为 0。
    if PREVIEW_DRAG_ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            PREVIEW_DRAG_LAST_X.store(pt.x, Ordering::SeqCst);
            PREVIEW_DRAG_LAST_Y.store(pt.y, Ordering::SeqCst);
        }
    }
    PREVIEW_DRAG_ACTIVE.store(true, Ordering::SeqCst);
}

/// 推进预览窗口自定义拖动；返回当前是否仍在拖动（调用方据此保持即时重绘）。
pub fn tick_preview_window_drag() -> bool {
    if !PREVIEW_DRAG_ACTIVE.load(Ordering::SeqCst) {
        return false;
    }
    unsafe {
        let down = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
        if !down {
            PREVIEW_DRAG_ACTIVE.store(false, Ordering::SeqCst);
            return false;
        }
        let mut pt = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return true;
        }
        let lx = PREVIEW_DRAG_LAST_X.swap(pt.x, Ordering::SeqCst);
        let ly = PREVIEW_DRAG_LAST_Y.swap(pt.y, Ordering::SeqCst);
        let (dx, dy) = (pt.x - lx, pt.y - ly);
        if dx != 0 || dy != 0 {
            let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · 预览")).unwrap_or_default();
            if !hwnd.0.is_null() {
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_ok() {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND(std::ptr::null_mut()),
                        rc.left + dx,
                        rc.top + dy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }
    true
}

/// 唤醒隐藏中的 eframe 主窗口处理事件队列。
///
/// 窗口被 `ShowWindow(SW_HIDE)` 隐藏后不再收到系统 WM_PAINT，eframe 的
/// `request_repaint()` 只会把重绘请求挂起，`App::update` 不会执行，导致热键/托盘事件
/// 堆积在通道里（表现为隐藏时 Alt+Space/F1 无反应、托盘退出无效）。
/// 直接向窗口投递一次 WM_PAINT，让 winit 派发 RedrawRequested 并驱动一帧 `update`，
/// 无需短暂显示窗口，也不会抢占焦点。
pub fn wake_main_window() {
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        let _ = PostMessageW(hwnd, WM_PAINT, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
    }
}

/// 启动器或独立预览窗口当前是否为系统前台窗口（用于失焦自动隐藏，避免依赖 winit 的激活状态）。
/// 点击预览窗口时不应连带隐藏启动器，因此预览窗口也视为前台。
pub fn main_window_is_foreground() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let main = FindWindowW(PCWSTR::null(), w!("Craftools · TopUtils")).unwrap_or_default();
        if !main.0.is_null() && fg == main {
            return true;
        }
        let launcher = FindWindowW(PCWSTR::null(), w!("Craftools · 启动器")).unwrap_or_default();
        if !launcher.0.is_null() && fg == launcher {
            return true;
        }
        let preview = FindWindowW(PCWSTR::null(), w!("Craftools · 预览")).unwrap_or_default();
        !preview.0.is_null() && fg == preview
    }
}

/// 当前前台窗口是否为独立预览窗口（用于兜底恢复启动器的键盘焦点）。
pub fn preview_window_is_foreground() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let preview = FindWindowW(PCWSTR::null(), w!("Craftools · 预览")).unwrap_or_default();
        !preview.0.is_null() && fg == preview
    }
}

/// 把键盘焦点交还启动器主窗口（不改变窗口位置与可见性）。
pub fn focus_main_window() {
    unsafe {
        let main = active_main_hwnd();
        if !main.0.is_null() {
            let _ = SetForegroundWindow(main);
        }
    }
}

/// 当前前台窗口（必须属于本进程）是否正处于 IME 组合/选词状态。
/// 用 Win32 IMM 直接查询，避免 egui-winit 的 IME 事件时序导致空格/回车误触发。
pub fn is_ime_composing() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != std::process::id() {
            return false;
        }
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return false;
        }
        let len = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
        let _ = ImmReleaseContext(hwnd, himc);
        len > 0
    }
}

/// UTF-16（NUL 结尾）宽字符串。
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 用系统默认程序打开文件/文件夹（ShellExecuteW "open"）。
pub fn shell_open(path: &Path) -> Result<()> {
    let file = to_wide(&path.to_string_lossy());
    let op = to_wide("open");
    unsafe {
        let ret = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        let code = ret.0 as isize;
        if code > 32 {
            Ok(())
        } else {
            bail!("ShellExecuteW 打开失败（返回码 {code}）");
        }
    }
}

/// 启动打包应用（UWP/MSIX）：优先用 `IApplicationActivationManager` 按 AUMID 激活，
/// 失败时回退 `explorer.exe shell:AppsFolder\<AUMID>`。调用线程无需预先初始化 COM。
pub fn activate_aumid(aumid: &str) -> Result<()> {
    let wide = to_wide(aumid);
    let empty_args = to_wide("");
    let com_result = unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();
        let result = (|| -> Result<()> {
            let manager: IApplicationActivationManager =
                CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
                    .context("创建 ApplicationActivationManager 失败")?;
            manager
                .ActivateApplication(
                    PCWSTR(wide.as_ptr()),
                    PCWSTR(empty_args.as_ptr()),
                    AO_NONE,
                )
                .context("ActivateApplication 失败")?;
            Ok(())
        })();
        if need_uninit {
            CoUninitialize();
        }
        result
    };
    if com_result.is_ok() {
        return Ok(());
    }
    let explorer = std::env::var("WINDIR")
        .map(|w| PathBuf::from(w).join("explorer.exe"))
        .unwrap_or_else(|_| PathBuf::from("explorer.exe"));
    std::process::Command::new(explorer)
        .arg(format!("shell:AppsFolder\\{aumid}"))
        .spawn()
        .context("启动资源管理器打开应用失败")?;
    Ok(())
}

/// 用系统默认浏览器打开 URL。
pub fn open_url(url: &str) -> Result<()> {
    shell_open(Path::new(url))
}

/// 在资源管理器中打开所在目录并选中该项。
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .map_err(|e| anyhow!("启动 explorer 失败: {e}"))?;
    Ok(())
}

/// 把文本写入系统剪贴板（CF_UNICODETEXT）。
pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        OpenClipboard(None).map_err(|e| anyhow!("OpenClipboard 失败: {e}"))?;
        let result = (|| -> Result<()> {
            EmptyClipboard().map_err(|e| anyhow!("EmptyClipboard 失败: {e}"))?;
            let hmem: HGLOBAL =
                GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| anyhow!("GlobalAlloc 失败: {e}"))?;
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(hmem);
                bail!("GlobalLock 失败");
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, bytes);
            let _ = GlobalUnlock(hmem);
            let handle = HANDLE(hmem.0);
            if let Err(e) = SetClipboardData(CF_UNICODETEXT, handle) {
                let _ = GlobalFree(hmem);
                return Err(anyhow!("SetClipboardData 失败: {e}"));
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

/// 当前进程专用工作集（Active Private Working Set，字节），与 Windows 任务管理器
/// 「内存」列口径一致：只统计本进程私有常驻页，不含共享 DLL/驱动代码与文件映射页。
/// 使用 `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize`；若系统未返回该字段则回退总工作集。
pub fn process_private_working_set_bytes() -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    };
    if ok.is_ok() && pmc.PrivateWorkingSetSize > 0 {
        pmc.PrivateWorkingSetSize as u64
    } else if ok.is_ok() {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

/// 测试辅助：返回系统统计的总工作集（含共享页），用于校验专用工作集口径不超过总工作集。
#[cfg(test)]
fn process_total_working_set_bytes() -> u64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok.is_ok() {
        pmc.WorkingSetSize as u64
    } else {
        0
    }
}

/// Unix 秒 → 本地时间 `YYYY-MM-DD HH:MM`（使用系统时区规则，含夏令时）。
pub fn unix_to_local_string(unix: i64) -> Option<String> {
    let days = unix.div_euclid(86_400);
    let rem = unix.rem_euclid(86_400);
    let (y, m, d) = crate::util::civil_from_days(days);
    let utc = SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDayOfWeek: 0,
        wDay: d as u16,
        wHour: (rem / 3600) as u16,
        wMinute: ((rem % 3600) / 60) as u16,
        wSecond: (rem % 60) as u16,
        wMilliseconds: 0,
    };
    let mut local = SYSTEMTIME::default();
    unsafe {
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_memory_is_private_working_set_not_total_working_set() {
        let private = process_private_working_set_bytes();
        let total = process_total_working_set_bytes();
        assert!(private > 0, "private working set should be reported");
        assert!(total > 0, "total working set should be queried for comparison");
        assert!(
            private < total,
            "private working set ({private}) should exclude shared pages from total working set ({total})"
        );
    }
}
