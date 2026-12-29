//! Windows 平台辅助：ShellExecute 打开、资源管理器定位、剪贴板文本、本地时间转换，
//! 以及无 eframe 主循环所需的线程消息唤醒与活动窗口查询。

use anyhow::{anyhow, bail, Context, Result};
use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, ShellExecuteW, AO_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, GetClassNameW, GetClientRect, GetForegroundWindow,
    GetWindowRect, IsWindowVisible, LoadIconW, MsgWaitForMultipleObjects, PeekMessageW,
    PostThreadMessageW, SetForegroundWindow, SetWindowTextW, TranslateMessage, MSG, PM_NOREMOVE,
    PM_REMOVE, QS_ALLINPUT, SW_SHOWNORMAL,
};

#[link(name = "user32")]
extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

const CF_UNICODETEXT: u32 = 13;
const WM_APP_WAKE: u32 = 0x8001;

/// 前台窗口客户区是否覆盖其所在显示器（含无边框全屏与全屏视频）。
///
/// 判断用客户区而不是窗口矩形：最大化窗口的窗口矩形会超出屏幕边缘（不可见边框），
/// 但客户区不含任务栏，不会被误判为全屏；桌面/任务栏等壳层窗口直接排除。
pub fn is_foreground_fullscreen() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() {
            return false;
        }
        let mut class = [0u16; 64];
        let len = GetClassNameW(fg, &mut class).max(0) as usize;
        let len = len.min(class.len());
        if let Ok(name) = String::from_utf16(&class[..len]) {
            if matches!(
                name.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
        }
        let mut rc = RECT::default();
        if GetClientRect(fg, &mut rc).is_err() {
            return false;
        }
        let mut tl = POINT { x: rc.left, y: rc.top };
        let mut br = POINT { x: rc.right, y: rc.bottom };
        if !ClientToScreen(fg, &mut tl).as_bool() || !ClientToScreen(fg, &mut br).as_bool() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        rect_covers_monitor((tl.x, tl.y, br.x, br.y), (m.left, m.top, m.right, m.bottom))
    }
}

/// 客户区 `(left, top, right, bottom)` 是否完整覆盖显示器矩形。
pub(crate) fn rect_covers_monitor(
    client: (i32, i32, i32, i32),
    monitor: (i32, i32, i32, i32),
) -> bool {
    client.0 <= monitor.0
        && client.1 <= monitor.1
        && client.2 >= monitor.2
        && client.3 >= monitor.3
}

/// 主循环线程 id（0 表示尚未启动）；跨线程唤醒通过 `PostThreadMessageW` 投递消息，
/// 不依赖任何窗口句柄，因此主窗口隐藏或尚未创建时同样可唤醒。
static EVENT_LOOP_THREAD: AtomicU32 = AtomicU32::new(0);

/// 在主循环启动前调用：记录主线程 id 并确保线程消息队列已建立。
pub fn init_event_loop_thread() {
    let tid = unsafe { GetCurrentThreadId() };
    EVENT_LOOP_THREAD.store(tid, Ordering::SeqCst);
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0, PM_NOREMOVE);
    }
}

/// 向主循环线程投递唤醒消息；未初始化时静默忽略。
pub fn wake_event_loop() {
    let tid = EVENT_LOOP_THREAD.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

/// 排空当前线程消息队列并派发消息；返回是否处理到至少一条消息。
pub fn pump_thread_messages() -> bool {
    let mut any = false;
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            any = true;
        }
    }
    any
}

/// 等待线程消息或超时（`timeout_ms`）；返回时调用方应重新排空消息队列并执行一帧逻辑。
pub fn wait_event_loop(timeout_ms: u32) {
    unsafe {
        let _ = MsgWaitForMultipleObjects(None, false, timeout_ms, QS_ALLINPUT);
    }
}

/// 原生窗口标题的中英文候选：窗口标题只在创建时写入一次，切换界面语言后仍需能用任一语言找到窗口。
fn app_window_title_variants(title: &str) -> [std::borrow::Cow<'_, str>; 2] {
    use craftools_core::i18n::{translate_for, Language};
    [
        translate_for(Language::SimplifiedChinese, title),
        translate_for(Language::English, title),
    ]
}

/// 查找本应用的原生窗口：按中英文全部候选标题查找，避免语言切换后前台判定失效导致窗口被误隐藏。
fn find_app_window(title: &str) -> HWND {
    for text in app_window_title_variants(title) {
        let wide = to_wide(&text);
        let hwnd = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())).unwrap_or_default() };
        if !hwnd.0.is_null() {
            return hwnd;
        }
    }
    HWND::default()
}

/// 切换界面语言后同步原生窗口标题，使任务栏/Alt+Tab 与窗口查找都使用当前语言。
pub fn refresh_app_window_titles() {
    for title in [
        "Craftools · 启动器",
        "Craftools · 设置",
        "Craftools · 预览",
        "Craftools · 文字识别",
        "Craftools · 二维码识别",
    ] {
        let hwnd = find_app_window(title);
        if hwnd.0.is_null() {
            continue;
        }
        let text = craftools_core::i18n::translate(title);
        let wide = to_wide(&text);
        unsafe {
            let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
        }
    }
}

/// 当前可见的启动器/设置主窗口句柄：优先原生启动器，其次设置窗口。
pub(crate) fn active_main_hwnd() -> HWND {
    unsafe {
        let launcher = find_app_window("Craftools · 启动器");
        if !launcher.0.is_null() && IsWindowVisible(launcher).as_bool() {
            return launcher;
        }
        let settings = find_app_window("Craftools · 设置");
        if !settings.0.is_null() && IsWindowVisible(settings).as_bool() {
            return settings;
        }
        HWND::default()
    }
}

/// 物理像素矩形（left, top, right, bottom）。
pub type PxRect = (i32, i32, i32, i32);

/// 当前活动主窗口所在显示器的工作区与主窗口矩形（物理像素）。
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

/// 活动主窗口（或预览窗口）的 DPI 缩放系数（96 DPI = 1.0）。
pub fn preview_dpi_scale() -> f32 {
    unsafe {
        let hwnd = active_main_hwnd();
        if !hwnd.0.is_null() {
            let dpi = GetDpiForWindow(hwnd);
            if dpi > 0 {
                return dpi as f32 / 96.0;
            }
        }
        let preview = find_app_window("Craftools · 预览");
        if !preview.0.is_null() {
            let dpi = GetDpiForWindow(preview);
            if dpi > 0 {
                return dpi as f32 / 96.0;
            }
        }
    }
    1.0
}

/// 指定窗口当前 DPI（96 = 100% 缩放）；获取失败时回退 96。
pub(crate) fn dpi_for_window(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi > 0 { dpi } else { 96 }
}

/// 原生窗口 DWM 透明/亚克力是否可用；旧版 Windows 上 `WindowHost` 会自动退回逐像素透明玻璃，
/// 因此这里保持 true，具体的 Acrylic 属性失败在窗口线程内独立降级。
pub fn backdrop_supported() -> bool {
    true
}

/// 启动器、设置或独立预览窗口当前是否为系统前台窗口（用于失焦自动隐藏）。
pub fn main_window_is_foreground() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        for title in ["Craftools · 启动器", "Craftools · 设置", "Craftools · 预览"] {
            let hwnd = find_app_window(title);
            if !hwnd.0.is_null() && fg == hwnd {
                return true;
            }
        }
        false
    }
}

/// 当前前台窗口是否为独立预览窗口（点击预览不应收起启动器，用于恢复启动器焦点）。
pub fn preview_window_is_foreground() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let preview = find_app_window("Craftools · 预览");
        !preview.0.is_null() && fg == preview
    }
}

/// 托盘菜单点击设置时调用：主窗口显示由随后入队的 `OpenSettings` 事件驱动，
/// 这里仅把键盘焦点交给当前活动主窗口。
pub fn show_main_window() {
    focus_main_window();
}

/// 应用图标（资源 ID 1），供托盘与窗口复用。
pub fn app_icon() -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).ok()?;
        let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
        LoadIconW(module, res_id).ok()
    }
}

/// 把键盘焦点交还当前活动主窗口（不改变窗口位置与可见性）。
pub fn focus_main_window() {
    unsafe {
        let main = active_main_hwnd();
        if !main.0.is_null() {
            let _ = SetForegroundWindow(main);
        }
    }
}

/// UTF-16（NUL 结尾）宽字符串。
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 隐藏的启动代理参数：由本程序以该参数重新拉起自身，再由代理进程调用 ShellExecuteW。
/// 代理进程在发出打开请求后立即退出，目标程序就不会留在 Craftools 的进程树里，
/// 任务管理器也不会把被打开应用（及其子进程）的内存合并算到 Craftools 头上。
const SHELL_OPEN_HELPER_ARG: &str = "--internal-shell-open";
/// 不创建控制台窗口，避免 debug 构建的代理进程闪黑框。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn parse_shell_open_helper_request<I>(args: I) -> Option<Result<PathBuf>>
where
    I: IntoIterator<Item = OsString>,
{
    let mut it = args.into_iter();
    let mode = it.next()?;
    if mode.to_str() != Some(SHELL_OPEN_HELPER_ARG) {
        return None;
    }
    Some(it.next().map(PathBuf::from).ok_or_else(|| anyhow!("缺少打开目标")))
}

/// 启动代理模式下执行真正的 ShellExecuteW，并返回进程退出码；普通启动返回 None。
pub fn run_shell_open_helper() -> Option<i32> {
    let request = parse_shell_open_helper_request(std::env::args_os().skip(1))?;
    Some(match request.and_then(|target| shell_open_in_process(&target)) {
        Ok(()) => 0,
        Err(_) => 1,
    })
}

fn shell_open_in_process(path: &Path) -> Result<()> {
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

/// 用系统默认程序打开文件/文件夹（ShellExecuteW "open"）。
/// 通过短命自启代理转发，避免目标应用成为 Craftools 子进程而被任务管理器合并计入内存。
pub fn shell_open(path: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("定位 Craftools 可执行文件失败")?;
    let mut child = Command::new(exe)
        .arg(SHELL_OPEN_HELPER_ARG)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("启动打开代理失败")?;
    // 回收代理进程句柄，但不阻塞主线程（打开 UAC 程序时 ShellExecuteW 可能等待用户确认）。
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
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
                .ActivateApplication(PCWSTR(wide.as_ptr()), PCWSTR(empty_args.as_ptr()), AO_NONE)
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
    fn app_window_lookup_tries_both_languages_so_language_switch_keeps_focus_detection() {
        let variants = app_window_title_variants("Craftools · 设置");
        assert_eq!(variants[0].as_ref(), "Craftools · 设置");
        assert_eq!(variants[1].as_ref(), "Craftools · Settings");
        let preview = app_window_title_variants("Craftools · 预览");
        assert_eq!(preview[1].as_ref(), "Craftools · Preview");
    }

    #[test]
    fn shell_open_helper_request_is_only_triggered_by_internal_marker() {
        assert!(parse_shell_open_helper_request([OsString::from("--settings")]).is_none());
        assert!(parse_shell_open_helper_request([OsString::from("--render"), OsString::from("x.png")]).is_none());
        let req = parse_shell_open_helper_request([
            OsString::from("--internal-shell-open"),
            OsString::from("C:\\demo\\file.txt"),
        ])
        .expect("helper marker should trigger helper mode")
        .expect("target path should parse");
        assert_eq!(req, PathBuf::from("C:\\demo\\file.txt"));
        assert!(parse_shell_open_helper_request([
            OsString::from("--internal-shell-open"),
        ])
        .expect("helper marker should trigger helper mode")
        .is_err());
    }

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

#[cfg(test)]
mod fullscreen_tests {
    use super::rect_covers_monitor;

    #[test]
    fn fullscreen_cover_accepts_client_area_matching_or_exceeding_monitor() {
        let mon = (0, 0, 2560, 1440);
        assert!(rect_covers_monitor((0, 0, 2560, 1440), mon));
        assert!(rect_covers_monitor((-8, -8, 2568, 1448), mon), "无边框全屏可能略超出显示器");
    }

    #[test]
    fn fullscreen_cover_rejects_maximized_window_with_taskbar_area() {
        let mon = (0, 0, 2560, 1440);
        // 最大化窗口客户区高度扣除了任务栏高度，不应判定为全屏。
        assert!(!rect_covers_monitor((0, 0, 2560, 1392), mon));
        assert!(!rect_covers_monitor((100, 100, 1200, 900), mon));
        assert!(!rect_covers_monitor((0, 0, 2560, 1440), (1920, 0, 4480, 1440)));
    }
}
