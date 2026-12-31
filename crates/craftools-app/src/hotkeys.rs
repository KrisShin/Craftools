//! 全局热键 + 系统托盘线程。
//!
//! 独立线程创建 Win32 message-only 窗口并运行自己的 `GetMessageW` 消息循环：
//! - 动态注册 4 个可自定义全局热键（配置变更时通过 `WM_TRAY_RELOAD_HOTKEYS` 热更新）；
//! - `Shell_NotifyIconW` 添加托盘图标，左键唤起主界面，右键弹出菜单及「保持唤醒」二级菜单；
//! - 事件通过 `std::sync::mpsc` 发给主循环，并用线程消息唤醒主循环的等待。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use craftools_core::hotkeys::{
    parse_tap_gesture, HotkeyConfig, TapTracker, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN,
};
use craftools_core::i18n::translate;
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush,
    DeleteObject, DrawTextW, FillRect, FrameRect, GetDC, GetTextExtentPoint32W, GetWindowDC,
    LineTo, MoveToEx, ReleaseDC, SelectObject, SetBkMode, SetTextColor, SetWindowRgn,
    BACKGROUND_MODE, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, HDC,
    HGDIOBJ, HFONT, OUT_DEFAULT_PRECIS, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_SELECTED, ODT_MENU,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CallWindowProcW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, EnumThreadWindows, GetClassNameW, GetClientRect,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect, HMENU, KBDLLHOOKSTRUCT, LoadIconW,
    NONCLIENTMETRICSW, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    SetMenuInfo, SetWindowLongPtrW, SetWindowsHookExW, SystemParametersInfoW, TrackPopupMenu,
    TranslateMessage, UnhookWindowsHookEx, IDI_APPLICATION, MENU_ITEM_FLAGS, MENUINFO, MF_CHECKED,
    MF_OWNERDRAW, MF_POPUP, MIM_APPLYTOSUBMENUS, MIM_BACKGROUND, MSG, SPI_GETNONCLIENTMETRICS,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TRACK_POPUP_MENU_FLAGS, WH_KEYBOARD_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WNDCLASSW, WNDPROC, GWLP_WNDPROC, HCBT_CREATEWND, HHOOK, WH_CBT,
    WM_ENTERMENULOOP, WM_INITMENUPOPUP, WM_KEYDOWN, WM_KEYUP, WM_NCDESTROY, WM_NCPAINT, WM_PAINT,
    WM_PRINT, WM_PRINTCLIENT, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_WINDOWPOSCHANGED,
};

#[link(name = "user32")]
extern "system" {
    /// Win10 1607+ 按指定 DPI 返回系统度量（含菜单字体），使自绘菜单字体与系统原生菜单一致。
    fn SystemParametersInfoForDpi(
        ui_action: u32,
        ui_param: u32,
        pv_param: *mut core::ffi::c_void,
        win_ini: u32,
        dpi: u32,
    ) -> i32;
}

const WM_NULL: u32 = 0x0000;
const WM_HOTKEY: u32 = 0x0312;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;
const WM_DRAWITEM_MSG: u32 = 0x002B;
const WM_MEASUREITEM_MSG: u32 = 0x002C;
const WM_APP: u32 = 0x8000;
const WM_TRAY_MSG: u32 = WM_APP + 1;
const WM_TRAY_CLEANUP: u32 = WM_APP + 2;
const WM_TRAY_RELOAD_HOTKEYS: u32 = WM_APP + 3;
/// 托盘气泡通知事件（WinUser.h）：隐藏、超时、用户左键点击。
const NIN_BALLOONHIDE: u32 = 0x0403;
const NIN_BALLOONTIMEOUT: u32 = 0x0404;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

const TPM_RETURNCMD: u32 = 0x0100;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_NONOTIFY: u32 = 0x0080;

// 热键注册 ID 为 1..=9，与 craftools_core::hotkeys::HOTKEY_ACTIONS 顺序一致，
// 支持全部功能自定义全局快捷键（见 `hotkey_id`）。

const MENU_SEARCH: usize = 101;
const MENU_SCREENSHOT: usize = 102;
const MENU_PIN: usize = 103;
const MENU_RECORD: usize = 104;
const MENU_SETTINGS: usize = 105;
const MENU_QUIT: usize = 106;
const MENU_THEME: usize = 107;
const MENU_REBUILD: usize = 108;
const MENU_UPDATE: usize = 109;
const MENU_LOCALSEND: usize = 110;
const MENU_AWAKE_OFF: usize = 201;
const MENU_AWAKE_ALWAYS: usize = 206;
/// 自定义定时选项的动态菜单 ID 起点（避免与固定菜单项冲突）。
const MENU_AWAKE_OPTION_BASE: usize = 1000;

/// 托盘菜单展示的保持唤醒策略快照。
#[derive(Clone, Debug)]
pub struct TrayAwakeState {
    pub on: bool,
    /// 模式名，如 `系统与屏幕唤醒` / `仅系统唤醒`。
    pub mode_label: String,
    /// `None`=无限期；`Some(m)`=定时分钟数（仅在 `on` 时有意义）。
    pub minutes: Option<u32>,
    /// 二级菜单中展示的定时选项（分钟，已按配置过滤启用项并去重）。
    pub options: Vec<u32>,
    /// 托盘右键菜单额外显示的可选功能 id（固定项始终显示，不在此列）。
    pub menu_items: Vec<String>,
    /// LocalSend 服务当前是否处于开启意图；托盘可选菜单项总是显示并用勾选标记该状态，
    /// 点击直接切换开启/关闭，不再要求先在设置页启用。
    pub drop_enabled: bool,
}

impl Default for TrayAwakeState {
    fn default() -> Self {
        Self {
            on: false,
            mode_label: String::new(),
            minutes: None,
            options: craftools_core::config::DEFAULT_AWAKE_DURATION_MINUTES.to_vec(),
            menu_items: Vec::new(),
            drop_enabled: false,
        }
    }
}

/// 可手动加入托盘右键菜单的可选功能：`(配置 id, 菜单紧凑显示名, 设置页说明)`。
/// 搜索 / 截图 / 保持唤醒 / 设置 / 退出为固定项，始终显示。
pub const TRAY_MENU_OPTIONAL_ACTIONS: &[(&str, &str, &str)] = &[
    ("drop", "LocalSend", "开启/关闭 LocalSend 文件互传"),
    ("pin", "贴图", "剪贴板贴图"),
    ("record", "录屏", "开始/停止录屏"),
    ("theme", "切换主题", "切换深色/浅色主题"),
    ("rebuild", "重建索引", "重建搜索索引"),
    ("update", "检查更新", "检查更新"),
];

/// 按配置中选中的 id 过滤出托盘右键菜单可选功能，保持固定展示顺序并忽略未知 id。
pub fn tray_menu_optional_items(selected: &[String]) -> Vec<(&'static str, &'static str)> {
    TRAY_MENU_OPTIONAL_ACTIONS
        .iter()
        .filter(|(id, _, _)| selected.iter().any(|s| s == id))
        .map(|(id, label, _)| (*id, *label))
        .collect()
}

fn tray_menu_action_id(action: &str) -> Option<usize> {
    match action {
        "drop" => Some(MENU_LOCALSEND),
        "pin" => Some(MENU_PIN),
        "record" => Some(MENU_RECORD),
        "theme" => Some(MENU_THEME),
        "rebuild" => Some(MENU_REBUILD),
        "update" => Some(MENU_UPDATE),
        _ => None,
    }
}

/// 托盘左键单击可选动作（配置值, 显示名）。
pub const TRAY_CLICK_ACTIONS: &[(&str, &str)] = &[
    ("launcher", "启动器"),
    ("settings", "设置"),
    ("screenshot", "截图"),
    ("pin", "贴图"),
    ("record", "开始/停止录屏"),
    ("awake", "保持唤醒"),
    ("theme", "切换主题"),
    ("rebuild", "重建索引"),
    ("update", "检查更新"),
];

/// 把分钟数格式化为紧凑可读的时长（支持天/小时/分钟组合，如 `1 天 1 小时 30 分钟`）。
pub fn awake_minutes_label(minutes: u32) -> String {
    let d = minutes / 1440;
    let h = (minutes % 1440) / 60;
    let m = minutes % 60;
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(format!("{d} 天"));
    }
    if h > 0 {
        parts.push(format!("{h} 小时"));
    }
    if m > 0 {
        parts.push(format!("{m} 分钟"));
    }
    if parts.is_empty() {
        "0 分钟".to_string()
    } else {
        parts.join(" ")
    }
}

/// 保持唤醒时长的菜单选项名（与托盘二级菜单项一致）。
pub fn awake_option_label(minutes: Option<u32>) -> String {
    match minutes {
        None | Some(0) => "永久".to_string(),
        Some(m) => awake_minutes_label(m),
    }
}

/// 托盘二级菜单的动态定时选项：过滤未启用（由调用方传入已启用项）与非法 0 值并去重，
/// 保持配置顺序。永久（0）由固定菜单项展示，不在此列。
pub fn tray_awake_duration_items(options: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for &m in options {
        if m > 0 && !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// 托盘一级菜单「保持唤醒」的标题：非关闭状态时在展开箭头前显示当前选项。
pub fn tray_awake_menu_label(state: &TrayAwakeState) -> String {
    if !state.on {
        return "保持唤醒".to_string();
    }
    format!(
        "保持唤醒（{}）",
        craftools_core::i18n::translate(&awake_option_label(state.minutes))
    )
}

/// 托盘二级菜单某项是否应显示勾选：`None` 表示「关闭」，`Some(0)` 表示「永久」，
/// 与 `state.minutes` 的 `None`/`Some(0)` 都按永久归一比较。
pub fn tray_awake_item_checked(state: &TrayAwakeState, minutes: Option<u32>) -> bool {
    match minutes {
        None => !state.on,
        Some(_) => state.on && state.minutes.unwrap_or(0) == minutes.unwrap_or(0),
    }
}

impl TrayAwakeState {
    /// 保持唤醒菜单项使用的简短状态文字（不展示模式等冗长说明）。
    #[allow(dead_code)]
    pub fn summary(&self) -> String {
        if !self.on {
            return "不启用".to_string();
        }
        awake_option_label(self.minutes)
    }
}

/// 互传服务后台启动结果包装：`DropService` 不实现 `Debug`，仅用于让 `AppEvent` 保持可调试。
pub struct DropStartOutcome(pub Result<craftools_drop::DropService, String>);

impl std::fmt::Debug for DropStartOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Ok(_) => write!(f, "DropStartOutcome(Ok)"),
            Err(e) => write!(f, "DropStartOutcome(Err({e:?}))"),
        }
    }
}

/// 跨线程事件：托盘/热键线程与后台工作线程 → UI 线程。
#[derive(Debug)]
pub enum AppEvent {
    /// 后台线程完成开始菜单 / AppsFolder 应用枚举后回传，避免阻塞冷启动与托盘。
    AppsLoaded(Vec<crate::launcher::AppEntry>),
    /// 打包应用官方卸载（PackageManager）完成，携带结果用于提示并刷新应用列表。
    PackagedUninstalled { name: String, result: Result<(), String> },
    ToggleSearch,
    Screenshot,
    PinClipboard,
    ToggleRecord,
    /// 界面按钮切换保持唤醒。
    ToggleAwake,
    /// 托盘二级菜单选择保持唤醒时长：`None`=关闭，`Some(0)`=永久，`Some(n)`=n 分钟。
    SetAwake { minutes: Option<u32> },
    OpenSettings,
    /// 托盘右键菜单或全局热键：直接切换 LocalSend 开启/关闭。
    ToggleDrop,
    /// 局域网互传服务后台启动完成（携带当前世代号，过期结果会被丢弃）。
    DropStarted { generation: u64, outcome: DropStartOutcome },
    /// 局域网互传服务事件转发。
    DropEvent { generation: u64, event: craftools_drop::DropEvent },
    /// 自定义全局热键触发主题切换/重建索引/检查更新。
    ToggleTheme,
    RebuildIndex,
    CheckUpdate,
    /// 「找鼠标」：连按修饰键手势或自定义快捷键触发。
    FindMouse,
    Quit,
    TrayLeftClick,
    HotkeysRegistered { failed: Vec<String> },
    Notice { ok: bool, text: String },
    /// 截图浮层工具条触发的动作（选区直接录屏 / OCR 结果提示）。
    CaptureAction(craftools_capture::CaptureAction),
    /// 录屏叠加层：倒计时结束（主线程据此真正开始 Recorder）与取消。
    RecordCountdownDone { rect: craftools_capture::Rect, mic_on: bool, sys_on: bool, show_clicks: bool },
    RecordCancel,
    /// 悬浮控制条按钮事件。
    RecordStopRequested,
    RecordTogglePause,
    RecordToggleMic,
    RecordToggleSystem,
    RecordToggleClicks,
    /// 录屏停止并封装完成（成功时进入录屏管理页面）。
    RecordingFinished(Result<craftools_record::RecordingInfo, String>),
    /// 录屏管理页面导出完成。
    RecordExportFinished(Result<std::path::PathBuf, String>),
    UpdateChecked(Result<craftools_core::updater::UpdateInfo, String>),
    UpdateDone(Result<(), String>),
    /// 系统浅色/深色应用主题或系统强调色发生变化（由独立监听线程发送）。
    SystemThemeChanged { light: bool, accent: Option<[u8; 3]> },
}

#[derive(Clone)]
pub struct Emitter {
    tx: Sender<AppEvent>,
}

impl Emitter {
    pub fn new() -> (Self, Receiver<AppEvent>) {
        let (tx, rx) = channel::<AppEvent>();
        (Self { tx }, rx)
    }

    pub fn send(&self, ev: AppEvent) {
        let _ = self.tx.send(ev);
        // 主循环可能正阻塞等待消息/定时器，投递线程消息立即唤醒处理事件。
        crate::winutil::wake_event_loop();
    }
}

thread_local! {
    static EMITTER: RefCell<Option<Emitter>> = const { RefCell::new(None) };
    static AWAKE_STATE: RefCell<Option<Arc<Mutex<TrayAwakeState>>>> = const { RefCell::new(None) };
    static HOTKEY_CFG: RefCell<Option<Arc<Mutex<HotkeyConfig>>>> = const { RefCell::new(None) };
    /// 找鼠标连按手势追踪器；仅在启用手势绑定时存在（低级键盘钩子回调在本线程执行）。
    static FIND_MOUSE_TAP: RefCell<Option<TapTracker>> = const { RefCell::new(None) };
    static BALLOON_REVEAL: RefCell<Option<Arc<Mutex<Option<PathBuf>>>>> = const { RefCell::new(None) };
    /// 托盘右键菜单使用自绘项以收紧行高与左右留白；菜单项把地址交给 Win32 菜单，
    /// Vec 增长时 Box 让每个元素地址保持稳定（因此不能直接存成 Vec<TrayMenuDrawItem>）。
    #[allow(clippy::vec_box)]
    static TRAY_MENU_ITEMS: RefCell<Vec<Box<TrayMenuDrawItem>>> = const { RefCell::new(Vec::new()) };
    static TRAY_MENU_FONT: Cell<isize> = const { Cell::new(0) };
    static TRAY_MENU_DPI: Cell<u32> = const { Cell::new(96) };
    /// 当前托盘菜单配色快照：每次弹出菜单时读取系统浅/深色与强调色。
    static TRAY_MENU_LIGHT: Cell<bool> = const { Cell::new(true) };
    static TRAY_MENU_ACCENT: Cell<Option<[u8; 3]>> = const { Cell::new(None) };
    /// 当前托盘菜单背景色（COLORREF），用于覆盖系统经典菜单默认绘制的 1px 浅灰外框。
    static TRAY_MENU_BG_COLOR: Cell<u32> = const { Cell::new(0) };
    /// 已接管的 #32768 菜单弹窗及其原始窗口过程。
    static TRAY_MENU_SUBCLASSES: RefCell<Vec<(isize, isize)>> = const { RefCell::new(Vec::new()) };
    /// 每个菜单弹窗最近一次设置的圆角区域尺寸 (hwnd, width, height)，避免重复创建。
    static TRAY_MENU_REGION_SIZES: RefCell<Vec<(isize, i32, i32)>> =
        const { RefCell::new(Vec::new()) };
}

/// 托盘自绘菜单配色（跟随系统浅色/深色应用主题）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TrayMenuColors {
    pub bg: [u8; 3],
    pub fg: [u8; 3],
    pub disabled: [u8; 3],
    pub highlight_bg: [u8; 3],
    pub highlight_fg: [u8; 3],
    pub check: [u8; 3],
}

fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    [mix(a[0], b[0]), mix(a[1], b[1]), mix(a[2], b[2])]
}

/// 系统浅色时使用浅灰底深色字，系统深色时使用深灰底浅色字；勾选/高亮色结合系统强调色。
pub(crate) fn tray_menu_colors(light: bool, accent: Option<[u8; 3]>) -> TrayMenuColors {
    if light {
        let accent = accent.unwrap_or([0, 120, 212]);
        // 浅色强调色（如淡黄）上用深色文字，避免白字对比度不足。
        let luma = 0.299 * accent[0] as f32 + 0.587 * accent[1] as f32 + 0.114 * accent[2] as f32;
        TrayMenuColors {
            bg: [243, 243, 243],
            fg: [26, 26, 26],
            disabled: [128, 128, 128],
            highlight_bg: accent,
            highlight_fg: if luma > 160.0 { [26, 26, 26] } else { [255, 255, 255] },
            check: accent,
        }
    } else {
        let accent = accent.unwrap_or([96, 205, 255]);
        TrayMenuColors {
            bg: [43, 43, 43],
            fg: [255, 255, 255],
            disabled: [150, 150, 150],
            highlight_bg: [61, 61, 61],
            highlight_fg: [255, 255, 255],
            check: blend_rgb(accent, [255, 255, 255], 0.25),
        }
    }
}

fn colorref_rgb(rgb: [u8; 3]) -> COLORREF {
    COLORREF(rgb[0] as u32 | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16))
}

/// 在 uxtheme 可用时启用 AllowDark 模式并刷新菜单主题，让系统绘制的菜单外框/二级菜单
/// 也跟随系统的浅色/深色应用模式（Win10 1903+ 的未文档化序号 135/136，失败时静默忽略）。
fn sync_tray_menu_theme(light: bool) {
    use std::sync::OnceLock;
    type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemesFn = unsafe extern "system" fn();
    static APIS: OnceLock<Option<(SetPreferredAppModeFn, FlushMenuThemesFn)>> = OnceLock::new();
    let api = APIS.get_or_init(|| unsafe {
        let module = GetModuleHandleW(w!("uxtheme.dll")).ok()?;
        let set = GetProcAddress(module, PCSTR(135 as *const u8))?;
        let flush = GetProcAddress(module, PCSTR(136 as *const u8))?;
        Some((
            std::mem::transmute::<unsafe extern "system" fn() -> isize, SetPreferredAppModeFn>(set),
            std::mem::transmute::<unsafe extern "system" fn() -> isize, FlushMenuThemesFn>(flush),
        ))
    });
    if let Some((set_mode, flush)) = api {
        static INIT: AtomicBool = AtomicBool::new(false);
        if !INIT.swap(true, Ordering::SeqCst) {
            // 1 = AllowDark：允许系统按浅色/深色应用模式绘制菜单框体。
            unsafe {
                let _ = set_mode(1);
            }
        }
        static LAST_LIGHT: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);
        let cur = if light { 1 } else { 0 };
        if LAST_LIGHT.swap(cur, Ordering::SeqCst) != cur {
            unsafe {
                flush();
            }
        }
    }
}

/// Windows 11 的 #32768 弹出菜单外框由 DWM / 系统描绘；写入深色模式与边框色，
/// 让主菜单与二级菜单的窗口外框跟随浅色/深色主题。
unsafe fn apply_tray_menu_frame_theme(menu_hwnd: HWND, light: bool) {
    let dark: i32 = if light { 0 } else { 1 };
    let _ = DwmSetWindowAttribute(
        menu_hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark as *const i32 as *const core::ffi::c_void,
        std::mem::size_of::<i32>() as u32,
    );
    let border = colorref_rgb(if light { [204, 204, 204] } else { [70, 70, 70] });
    let _ = DwmSetWindowAttribute(
        menu_hwnd,
        DWMWA_BORDER_COLOR,
        &border as *const COLORREF as *const core::ffi::c_void,
        std::mem::size_of::<COLORREF>() as u32,
    );
}

/// 经典 `#32768` 菜单弹窗不会接受 DWM 圆角属性（实测仍为直角），因此用窗口区域
/// 强制裁剪出圆角；尺寸变化时重新设置。区域由系统在 SetWindowRgn 成功后接管，
/// 失败时自行删除避免泄漏。
unsafe fn apply_tray_menu_rounded_region(hwnd: HWND) {
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        return;
    }
    let width = rc.right - rc.left;
    let height = rc.bottom - rc.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let raw = hwnd.0 as isize;
    let same_size = TRAY_MENU_REGION_SIZES.with(|cell| {
        cell.borrow()
            .iter()
            .any(|&(h, w, ht)| h == raw && w == width && ht == height)
    });
    if same_size {
        return;
    }
    // 先记录尺寸，防止 SetWindowRgn 触发重绘时重入再次创建区域。
    TRAY_MENU_REGION_SIZES.with(|cell| {
        let mut entries = cell.borrow_mut();
        entries.retain(|&(h, _, _)| h != raw);
        entries.push((raw, width, height));
    });
    let dpi = TRAY_MENU_DPI.get().max(96);
    let radius = scale_dip(8.0, dpi).max(6);
    let diameter = radius * 2;
    let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
    if region.0.is_null() {
        TRAY_MENU_REGION_SIZES.with(|cell| cell.borrow_mut().retain(|&(h, _, _)| h != raw));
        return;
    }
    if SetWindowRgn(hwnd, region, true) == 0 {
        let _ = DeleteObject(HGDIOBJ(region.0));
        TRAY_MENU_REGION_SIZES.with(|cell| cell.borrow_mut().retain(|&(h, _, _)| h != raw));
    }
}

/// 把菜单边沿 1px 系统经典边框重绘为菜单背景色。Windows 11 上经典 `#32768` 菜单
/// 仍会用 `COLOR_3DSHADOW`（RGB 160,160,160）画一圈浅灰外框，AllowDark 与 DWM 属性
/// 都覆盖不到它；自绘菜单项时这圈亮边会像白边一样明显。
unsafe fn paint_menu_frame_on_dc(hwnd: HWND, hdc: HDC, window_coords: bool) {
    let bg = TRAY_MENU_BG_COLOR.get();
    if hdc.0.is_null() || bg == 0 {
        return;
    }
    let mut rc = RECT::default();
    let ok = if window_coords {
        GetWindowRect(hwnd, &mut rc).is_ok()
    } else {
        GetClientRect(hwnd, &mut rc).is_ok()
    };
    if !ok {
        return;
    }
    let rect = RECT {
        left: 0,
        top: 0,
        right: rc.right - rc.left,
        bottom: rc.bottom - rc.top,
    };
    let brush = CreateSolidBrush(COLORREF(bg));
    if brush.0.is_null() {
        return;
    }
    let _ = FrameRect(hdc, &rect, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn overpaint_tray_menu_frame(hwnd: HWND) {
    let dc = GetDC(hwnd);
    if !dc.0.is_null() {
        paint_menu_frame_on_dc(hwnd, dc, false);
        let _ = ReleaseDC(hwnd, dc);
    }
    let wdc = GetWindowDC(hwnd);
    if !wdc.0.is_null() {
        paint_menu_frame_on_dc(hwnd, wdc, true);
        let _ = ReleaseDC(hwnd, wdc);
    }
}

unsafe extern "system" fn tray_menu_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let original = TRAY_MENU_SUBCLASSES.with(|cell| {
        cell.borrow()
            .iter()
            .find(|(h, _)| *h == hwnd.0 as isize)
            .map(|(_, p)| *p)
            .unwrap_or(0)
    });
    let original_proc = std::mem::transmute::<isize, WNDPROC>(original);
    let result = if original_proc.is_some() {
        CallWindowProcW(original_proc, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    };
    match msg {
        WM_SIZE | WM_WINDOWPOSCHANGED => apply_tray_menu_rounded_region(hwnd),
        WM_NCPAINT | WM_PAINT => {
            apply_tray_menu_rounded_region(hwnd);
            overpaint_tray_menu_frame(hwnd);
        }
        WM_PRINT | WM_PRINTCLIENT => {
            if wparam.0 != 0 {
                paint_menu_frame_on_dc(
                    hwnd,
                    HDC(wparam.0 as *mut core::ffi::c_void),
                    true,
                );
            }
        }
        WM_NCDESTROY => {
            TRAY_MENU_SUBCLASSES.with(|cell| {
                cell.borrow_mut()
                    .retain(|(h, _)| *h != hwnd.0 as isize);
            });
            TRAY_MENU_REGION_SIZES.with(|cell| {
                cell.borrow_mut()
                    .retain(|&(h, _, _)| h != hwnd.0 as isize);
            });
        }
        _ => {}
    }
    result
}

unsafe fn subclass_tray_menu_window(window: HWND) {
    let raw = window.0 as isize;
    let our_proc = tray_menu_window_proc as *const () as isize;
    let original = GetWindowLongPtrW(window, GWLP_WNDPROC);
    if original == 0 || original == our_proc {
        return;
    }
    // 用 SetWindowLongPtrW 接管原过程；若系统在创建后重写了 WndProc，
    // 下次消息触发时会重新接管并把当时的 WndProc 记为原始过程。
    TRAY_MENU_SUBCLASSES.with(|cell| {
        cell.borrow_mut()
            .retain(|(h, _)| *h != raw);
    });
    SetWindowLongPtrW(window, GWLP_WNDPROC, our_proc);
    TRAY_MENU_SUBCLASSES.with(|cell| {
        cell.borrow_mut().push((raw, original));
    });
    apply_tray_menu_rounded_region(window);
}

fn is_menu_window_class(class: &[u16]) -> bool {
    const MENU_CLASS: [u16; 6] = [
        b'#' as u16,
        b'3' as u16,
        b'2' as u16,
        b'7' as u16,
        b'6' as u16,
        b'8' as u16,
    ];
    class.len() == MENU_CLASS.len() && class == MENU_CLASS
}

unsafe extern "system" fn tray_menu_cbt_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HCBT_CREATEWND as i32 && wparam.0 != 0 {
        let window = HWND(wparam.0 as *mut core::ffi::c_void);
        let mut class = [0u16; 16];
        let len = GetClassNameW(window, &mut class).max(0) as usize;
        if len <= class.len() && is_menu_window_class(&class[..len]) {
            apply_tray_menu_frame_theme(window, TRAY_MENU_LIGHT.get());
            subclass_tray_menu_window(window);
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn theme_tray_menu_window(window: HWND, lparam: LPARAM) -> BOOL {
    let mut class = [0u16; 16];
    let len = GetClassNameW(window, &mut class).max(0) as usize;
    if len <= class.len() && is_menu_window_class(&class[..len]) {
        apply_tray_menu_frame_theme(window, lparam.0 != 0);
        subclass_tray_menu_window(window);
    }
    BOOL(1)
}

/// 处理托盘气泡回调事件：用户点击气泡时取出待定位的文件路径（只消费一次）；
/// 气泡超时或隐藏时清掉旧路径，避免之后点击其他通知误打开旧文件。
fn take_balloon_reveal_on_event(slot: &Mutex<Option<PathBuf>>, event: u32) -> Option<PathBuf> {
    match event {
        NIN_BALLOONUSERCLICK => slot.lock().unwrap_or_else(|p| p.into_inner()).take(),
        NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => {
            *slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
            None
        }
        _ => None,
    }
}

fn emit(ev: AppEvent) {
    EMITTER.with(|cell| {
        if let Some(em) = cell.borrow().as_ref() {
            em.send(ev);
        }
    });
}

/// 供 UI 线程使用的轻量控制句柄，可与主 `TrayHandle` 共享状态。
#[derive(Clone)]
pub struct TrayControl {
    hwnd: Arc<Mutex<Option<isize>>>,
    hotkeys: Arc<Mutex<HotkeyConfig>>,
    /// 找鼠标功能开关（关闭后不注册其快捷键也不安装连按手势钩子）。
    find_mouse_enabled: Arc<AtomicBool>,
    /// 当前显示的气泡通知对应的待定位文件；用户点击气泡时由托盘线程取走。
    balloon_reveal: Arc<Mutex<Option<PathBuf>>>,
}

impl TrayControl {
    pub fn reload_hotkeys(&self, cfg: HotkeyConfig, find_mouse_enabled: bool) {
        *self.hotkeys.lock().unwrap_or_else(|p| p.into_inner()) = cfg;
        self.find_mouse_enabled.store(find_mouse_enabled, Ordering::SeqCst);
        if let Some(h) = *self.hwnd.lock().unwrap_or_else(|p| p.into_inner()) {
            unsafe {
                let _ = PostMessageW(HWND(h as _), WM_TRAY_RELOAD_HOTKEYS, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn request_tray_cleanup(&self) {
        if let Some(h) = *self.hwnd.lock().unwrap_or_else(|p| p.into_inner()) {
            unsafe {
                let _ = PostMessageW(HWND(h as _), WM_TRAY_CLEANUP, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// 请求托盘线程清理并等待其结束（移除图标、注销热键、销毁窗口），最多等待 `timeout`。
    /// 返回是否在超时前确认托盘线程已退出。
    pub fn request_tray_cleanup_and_wait(&self, timeout: Duration) -> bool {
        self.request_tray_cleanup();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self
                .hwnd
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
            {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 通过托盘气泡提示反馈后台动作结果。
    ///
    /// 主窗口隐藏时（热键/托盘触发录屏、保持唤醒、区域录屏、OCR）界面 Toast 不可见，
    /// 用户会误以为操作未生效；气泡提示不抢焦点，是最轻量的可见反馈。
    pub fn notify(&self, title: &str, text: &str) {
        self.notify_inner(title, text, None);
    }

    /// 显示「文件已保存」气泡通知；点击气泡后在资源管理器中打开所在目录并选中该文件。
    pub fn notify_saved(&self, title: &str, text: &str, path: &Path) {
        self.notify_inner(title, text, Some(path.to_path_buf()));
    }

    fn notify_inner(&self, title: &str, text: &str, reveal: Option<PathBuf>) {
        let Some(h) = *self.hwnd.lock().unwrap_or_else(|p| p.into_inner()) else {
            *self.balloon_reveal.lock().unwrap_or_else(|p| p.into_inner()) = None;
            return;
        };
        *self.balloon_reveal.lock().unwrap_or_else(|p| p.into_inner()) = reveal;
        // 托盘气泡由系统绘制，不经过 craftools-ui 文本层，需要在此处按当前语言翻译。
        let title = translate(title);
        let text = translate(text);
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(h as _),
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: windows::Win32::UI::Shell::NOTIFY_ICON_INFOTIP_FLAGS(
                NIIF_INFO.0 | NIIF_NOSOUND.0,
            ),
            ..Default::default()
        };
        let info: Vec<u16> = text.encode_utf16().collect();
        let n = info.len().min(nid.szInfo.len() - 1);
        nid.szInfo[..n].copy_from_slice(&info[..n]);
        nid.szInfo[n] = 0;
        let title_w: Vec<u16> = title.encode_utf16().collect();
        let tn = title_w.len().min(nid.szInfoTitle.len() - 1);
        nid.szInfoTitle[..tn].copy_from_slice(&title_w[..tn]);
        nid.szInfoTitle[tn] = 0;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

pub struct TrayHandle {
    control: TrayControl,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl TrayHandle {
    pub fn control(&self) -> TrayControl {
        self.control.clone()
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut hwnd_opt = None;
        for _ in 0..200 {
            hwnd_opt = *self.control.hwnd.lock().unwrap_or_else(|p| p.into_inner());
            if hwnd_opt.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(h) = hwnd_opt {
            unsafe {
                let _ = PostMessageW(HWND(h as _), WM_TRAY_CLEANUP, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        *self.control.hwnd.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn spawn_hotkey_tray(
    emitter: Emitter,
    config: HotkeyConfig,
    awake_state: Arc<Mutex<TrayAwakeState>>,
    find_mouse_enabled: bool,
) -> TrayHandle {
    let hwnd_slot: Arc<Mutex<Option<isize>>> = Arc::new(Mutex::new(None));
    let hotkeys = Arc::new(Mutex::new(config));
    let find_mouse_flag = Arc::new(AtomicBool::new(find_mouse_enabled));
    let balloon_reveal: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let control = TrayControl {
        hwnd: Arc::clone(&hwnd_slot),
        hotkeys: Arc::clone(&hotkeys),
        find_mouse_enabled: Arc::clone(&find_mouse_flag),
        balloon_reveal: Arc::clone(&balloon_reveal),
    };
    let stop_flag = Arc::clone(&stop);
    let join = std::thread::Builder::new()
        .name("craftools-tray-hotkeys".to_string())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_tray_thread(
                    emitter.clone(),
                    hwnd_slot,
                    hotkeys,
                    awake_state,
                    balloon_reveal,
                    find_mouse_flag,
                    stop_flag,
                )
            }));
            if outcome.is_err() {
                emitter.send(AppEvent::Notice {
                    ok: false,
                    text: "热键/托盘线程异常终止".to_string(),
                });
            }
        })
        .ok();
    TrayHandle {
        control,
        stop,
        join,
    }
}

fn hotkey_id(action_index: usize) -> i32 {
    1 + action_index as i32
}

/// 动作 id 的中文名称，用于设置页与注册失败提示。
pub fn hotkey_action_label(action: &str) -> &'static str {
    match action {
        "search" => "呼出/隐藏搜索启动器",
        "screenshot" => "区域截图",
        "pin" => "剪贴板贴图",
        "record" => "开始/停止录屏",
        "awake" => "切换保持唤醒",
        "settings" => "打开设置",
        "drop" => "开启/关闭 LocalSend",
        "rebuild" => "重建搜索索引",
        "update" => "检查更新",
        "find_mouse" => "找鼠标",
        _ => "自定义快捷键",
    }
}

fn hotkey_event(action: &str) -> Option<AppEvent> {
    match action {
        "search" => Some(AppEvent::ToggleSearch),
        "screenshot" => Some(AppEvent::Screenshot),
        "pin" => Some(AppEvent::PinClipboard),
        "record" => Some(AppEvent::ToggleRecord),
        "awake" => Some(AppEvent::ToggleAwake),
        "settings" => Some(AppEvent::OpenSettings),
        "drop" => Some(AppEvent::ToggleDrop),
        "rebuild" => Some(AppEvent::RebuildIndex),
        "update" => Some(AppEvent::CheckUpdate),
        "find_mouse" => Some(AppEvent::FindMouse),
        _ => None,
    }
}

/// 低级键盘钩子：只跟踪找鼠标连按手势并投递给主循环，所有按键原样放行（不拦截输入）。
unsafe extern "system" fn find_mouse_keyboard_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        let triggered = FIND_MOUSE_TAP.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(tracker) = guard.as_mut() else {
                return false;
            };
            match msg {
                WM_KEYDOWN | WM_SYSKEYDOWN => tracker.on_key_down(info.vkCode),
                WM_KEYUP | WM_SYSKEYUP => {
                    tracker.on_key_up(info.vkCode);
                    false
                }
                _ => false,
            }
        });
        if triggered {
            emit(AppEvent::FindMouse);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// 按当前配置同步找鼠标连按手势钩子：仅在功能启用且绑定为连按手势时安装。
fn sync_find_mouse_hook(current: &mut Option<HHOOK>, cfg: &HotkeyConfig, enabled: bool) {
    if let Some(hook) = current.take() {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    let gesture = if enabled {
        parse_tap_gesture(cfg.binding("find_mouse"))
    } else {
        None
    };
    FIND_MOUSE_TAP.with(|cell| *cell.borrow_mut() = gesture.map(TapTracker::new));
    let Some(_) = gesture else {
        return;
    };
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(find_mouse_keyboard_hook), hinstance, 0) {
            Ok(hook) => *current = Some(hook),
            Err(e) => {
                craftools_core::log_warn!("安装找鼠标键盘钩子失败: {e}");
                FIND_MOUSE_TAP.with(|cell| *cell.borrow_mut() = None);
            }
        }
    }
}

fn register_hotkeys(cfg: &HotkeyConfig, find_mouse_enabled: bool) -> Vec<String> {
    let mut failed = Vec::new();
    for (idx, action) in craftools_core::hotkeys::HOTKEY_ACTIONS.iter().enumerate() {
        if *action == "find_mouse" && !find_mouse_enabled {
            continue;
        }
        let label = cfg.binding(action);
        if label.trim().is_empty() {
            continue;
        }
        // 连按手势由低级键盘钩子识别，不走 RegisterHotKey。
        if parse_tap_gesture(label).is_some() {
            continue;
        }
        let Some((mods, vk)) = craftools_core::hotkeys::parse(label) else {
            failed.push(format!(
                "{} {label}（格式无效）",
                craftools_core::i18n::translate(hotkey_action_label(action))
            ));
            continue;
        };
        let mut flags = MOD_NOREPEAT.0;
        if mods & MOD_ALT != 0 {
            flags |= MOD_ALT;
        }
        if mods & MOD_CONTROL != 0 {
            flags |= MOD_CONTROL;
        }
        if mods & MOD_SHIFT != 0 {
            flags |= MOD_SHIFT;
        }
        if mods & MOD_WIN != 0 {
            flags |= MOD_WIN;
        }
        let id = hotkey_id(idx);
        if let Err(e) = unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(flags), vk) } {
            craftools_core::log_warn!("RegisterHotKey {label} failed: {e}");
            failed.push(format!(
                "{} {label}（可能被占用）",
                craftools_core::i18n::translate(hotkey_action_label(action))
            ));
        }
    }
    failed
}

fn unregister_hotkeys() {
    for idx in 0..craftools_core::hotkeys::HOTKEY_ACTIONS.len() {
        let _ = unsafe { UnregisterHotKey(None, hotkey_id(idx)) };
    }
}

fn run_tray_thread(
    emitter: Emitter,
    hwnd_slot: Arc<Mutex<Option<isize>>>,
    hotkeys: Arc<Mutex<HotkeyConfig>>,
    awake_state: Arc<Mutex<TrayAwakeState>>,
    balloon_reveal: Arc<Mutex<Option<PathBuf>>>,
    find_mouse_enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    EMITTER.with(|cell| *cell.borrow_mut() = Some(emitter.clone()));
    AWAKE_STATE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&awake_state)));
    HOTKEY_CFG.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&hotkeys)));
    BALLOON_REVEAL.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&balloon_reveal)));
    let mut find_mouse_hook: Option<HHOOK> = None;

    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        let class_name = w!("CraftoolsTrayMessageWindow");

        let wc = WNDCLASSW {
            style: Default::default(),
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: class_name,
        };
        let _ = RegisterClassW(&wc);

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("CraftoolsTray"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND(-3isize as _),
            None,
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                emitter.send(AppEvent::Notice {
                    ok: false,
                    text: format!("创建托盘消息窗口失败: {e}"),
                });
                EMITTER.with(|cell| *cell.borrow_mut() = None);
                AWAKE_STATE.with(|cell| *cell.borrow_mut() = None);
                HOTKEY_CFG.with(|cell| *cell.borrow_mut() = None);
                return;
            }
        };
        *hwnd_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(hwnd.0 as isize);
        craftools_core::log_info!("托盘消息窗口已创建: hwnd=0x{:x}", hwnd.0 as usize);

        let cfg = hotkeys.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let find_mouse_on = find_mouse_enabled.load(Ordering::SeqCst);
        let failed = register_hotkeys(&cfg, find_mouse_on);
        sync_find_mouse_hook(&mut find_mouse_hook, &cfg, find_mouse_on);
        emitter.send(AppEvent::HotkeysRegistered { failed });

        let hicon = crate::winutil::app_icon().unwrap_or_else(|| {
            LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
        });
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_MSG,
            hIcon: hicon,
            ..Default::default()
        };
        let tip: Vec<u16> = "Craftools · TopUtils".encode_utf16().collect();
        let n = tip.len().min(nid.szTip.len().saturating_sub(1));
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        nid.szTip[n] = 0;
        let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        craftools_core::log_info!("托盘图标添加结果: {added}");
        if !added {
            emitter.send(AppEvent::Notice {
                ok: false,
                text: "托盘图标添加失败".to_string(),
            });
        }

        if stop.load(Ordering::SeqCst) {
            let _ = PostMessageW(hwnd, WM_TRAY_CLEANUP, WPARAM(0), LPARAM(0));
        }

        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                craftools_core::log_warn!("托盘消息循环结束: GetMessage 返回 {}", r.0);
                break;
            }
            if msg.message == WM_HOTKEY && msg.hwnd == HWND::default() {
                let id = msg.wParam.0 as i32;
                if id >= 1 {
                    let idx = (id - 1) as usize;
                    if let Some(action) = craftools_core::hotkeys::HOTKEY_ACTIONS.get(idx) {
                        if let Some(ev) = hotkey_event(action) {
                            emit(ev);
                        }
                    }
                }
                continue;
            }
            // TrayControl 通过 PostMessage 投递到本线程窗口的消息不会进入上面的
            // hwnd == NULL 分支，必须在派发前显式处理，否则热键热重载与托盘清理都会丢失。
            match msg.message {
                WM_TRAY_RELOAD_HOTKEYS => {
                    unregister_hotkeys();
                    let cfg = hotkeys.lock().unwrap_or_else(|p| p.into_inner()).clone();
                    let find_mouse_on = find_mouse_enabled.load(Ordering::SeqCst);
                    let failed = register_hotkeys(&cfg, find_mouse_on);
                    sync_find_mouse_hook(&mut find_mouse_hook, &cfg, find_mouse_on);
                    emit(AppEvent::HotkeysRegistered { failed });
                    continue;
                }
                WM_TRAY_CLEANUP => {
                    PostQuitMessage(0);
                    continue;
                }
                _ => {}
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        unregister_hotkeys();
        if let Some(hook) = find_mouse_hook.take() {
            let _ = UnhookWindowsHookEx(hook);
        }
        FIND_MOUSE_TAP.with(|cell| *cell.borrow_mut() = None);
        let _ = DestroyWindow(hwnd);
        *hwnd_slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
        EMITTER.with(|cell| *cell.borrow_mut() = None);
        AWAKE_STATE.with(|cell| *cell.borrow_mut() = None);
        HOTKEY_CFG.with(|cell| *cell.borrow_mut() = None);
    }
}

/// 托盘菜单固定项文案：有绑定时用制表符接快捷键，由 Win32 菜单右对齐显示为快捷键列。
fn tray_menu_label_with_hotkey(label: &str, binding: &str) -> String {
    let binding = binding.trim();
    if binding.is_empty() {
        label.to_string()
    } else {
        format!("{label}\t{binding}")
    }
}

/// 托盘菜单自绘项：高度与左右内边距按 DIP 自定，比系统默认菜单更紧凑；
/// 文案、勾选、快捷键列与二级菜单箭头保持原样。
struct TrayMenuDrawItem {
    label: String,
    hotkey: Option<String>,
    checked: bool,
    submenu: bool,
    label_w: i32,
    hotkey_w: i32,
}

const TRAY_MENU_ITEM_HEIGHT_DIP: f32 = 24.0;
const TRAY_MENU_LABEL_INSET_DIP: f32 = 24.0;
const TRAY_MENU_RIGHT_PAD_DIP: f32 = 10.0;
const TRAY_MENU_HOTKEY_GAP_DIP: f32 = 16.0;
const TRAY_MENU_ARROW_GUTTER_DIP: f32 = 16.0;
const TRAY_MENU_MIN_WIDTH_DIP: f32 = 96.0;

fn scale_dip(value: f32, dpi: u32) -> i32 {
    (value * dpi.max(96) as f32 / 96.0).round() as i32
}

/// 托盘菜单单项高度（物理像素）：96 DPI 下 24px，按窗口 DPI 缩放。
fn tray_menu_item_height(dpi: u32) -> i32 {
    scale_dip(TRAY_MENU_ITEM_HEIGHT_DIP, dpi).max(18)
}

/// 把菜单文案拆成左侧名称与右侧快捷键列（沿用现有 tab 分隔约定）。
fn tray_menu_item_parts(label: &str) -> (&str, Option<&str>) {
    match label.split_once('\t') {
        Some((name, binding)) => {
            let binding = binding.trim();
            (name, if binding.is_empty() { None } else { Some(binding) })
        }
        None => (label, None),
    }
}

fn tray_menu_item_width(item: &TrayMenuDrawItem, dpi: u32) -> i32 {
    let mut width = scale_dip(TRAY_MENU_LABEL_INSET_DIP, dpi)
        + item.label_w
        + scale_dip(TRAY_MENU_RIGHT_PAD_DIP, dpi);
    if item.hotkey.is_some() {
        width += item.hotkey_w + scale_dip(TRAY_MENU_HOTKEY_GAP_DIP, dpi);
    }
    if item.submenu {
        width += scale_dip(TRAY_MENU_ARROW_GUTTER_DIP, dpi);
    }
    width.max(scale_dip(TRAY_MENU_MIN_WIDTH_DIP, dpi))
}

/// 使用系统原生菜单字体（按窗口 DPI 查询 NONCLIENTMETRICS.lfMenuFont），
/// 保留系统字体族、字重与 ClearType 渲染，避免自绘菜单出现与系统菜单不同的字形。
unsafe fn make_tray_menu_font(dpi: u32) -> HFONT {
    let mut ncm = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let by_dpi = SystemParametersInfoForDpi(
        SPI_GETNONCLIENTMETRICS.0,
        ncm.cbSize,
        &mut ncm as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void,
        0,
        dpi.max(96),
    ) != 0;
    let loaded = by_dpi
        || SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut NONCLIENTMETRICSW as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
    if loaded {
        let font = CreateFontIndirectW(&ncm.lfMenuFont);
        if !font.0.is_null() {
            return font;
        }
    }
    let px = scale_dip(12.0, dpi).max(10);
    let face = wide("Microsoft YaHei UI");
    CreateFontW(
        -px,
        0,
        0,
        0,
        400,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
        PCWSTR(face.as_ptr()),
    )
}

unsafe fn measure_tray_menu_text(font: HFONT, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let dc = GetDC(None);
    if dc.0.is_null() {
        return text.chars().count() as i32 * 8;
    }
    let old_font = if !font.0.is_null() {
        SelectObject(dc, HGDIOBJ(font.0))
    } else {
        HGDIOBJ::default()
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &units, &mut size);
    if !font.0.is_null() {
        SelectObject(dc, old_font);
    }
    let _ = ReleaseDC(None, dc);
    size.cx
}

unsafe fn store_tray_menu_item(
    label: &str,
    checked: bool,
    submenu: bool,
    _dpi: u32,
    font: HFONT,
) -> usize {
    let (text, hotkey) = tray_menu_item_parts(label);
    let text = translate(text);
    let label_w = measure_tray_menu_text(font, &text);
    let hotkey_w = hotkey.map(|h| measure_tray_menu_text(font, h)).unwrap_or(0);
    let item = Box::new(TrayMenuDrawItem {
        label: text.into_owned(),
        hotkey: hotkey.map(str::to_string),
        checked,
        submenu,
        label_w,
        hotkey_w,
    });
    let ptr = (&*item as *const TrayMenuDrawItem) as usize;
    TRAY_MENU_ITEMS.with(|cell| cell.borrow_mut().push(item));
    ptr
}

unsafe fn append_tray_owner_item(
    menu: HMENU,
    id: usize,
    label: &str,
    checked: bool,
    dpi: u32,
    font: HFONT,
) {
    let ptr = store_tray_menu_item(label, checked, false, dpi, font);
    let flags = MENU_ITEM_FLAGS(MF_OWNERDRAW.0 | if checked { MF_CHECKED.0 } else { 0 });
    let _ = AppendMenuW(menu, flags, id, PCWSTR(ptr as *const u16));
}

unsafe fn append_tray_owner_submenu(
    menu: HMENU,
    sub: HMENU,
    label: &str,
    dpi: u32,
    font: HFONT,
) {
    let ptr = store_tray_menu_item(label, false, true, dpi, font);
    let flags = MENU_ITEM_FLAGS(MF_OWNERDRAW.0 | MF_POPUP.0);
    let _ = AppendMenuW(menu, flags, sub.0 as usize, PCWSTR(ptr as *const u16));
}

unsafe fn draw_tray_menu_stroke(hdc: HDC, color: COLORREF, width: i32, points: &[(i32, i32)]) {
    if points.len() < 2 {
        return;
    }
    let pen = CreatePen(PS_SOLID, width.max(1), color);
    if pen.0.is_null() {
        return;
    }
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = MoveToEx(hdc, points[0].0, points[0].1, None);
    for &(x, y) in &points[1..] {
        let _ = LineTo(hdc, x, y);
    }
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_tray_menu_text(
    hdc: HDC,
    color: COLORREF,
    mut rc: RECT,
    text: &str,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    if text.is_empty() {
        return;
    }
    let old_color = SetTextColor(hdc, color);
    let mut units: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut units, &mut rc, flags);
    let _ = SetTextColor(hdc, old_color);
}

unsafe fn draw_tray_menu_item(ds: &DRAWITEMSTRUCT) {
    if ds.itemData == 0 {
        return;
    }
    let item = &*(ds.itemData as *const TrayMenuDrawItem);
    let dpi = TRAY_MENU_DPI.get().max(96);
    let selected = (ds.itemState.0 & ODS_SELECTED.0) != 0;
    let disabled = (ds.itemState.0 & (ODS_DISABLED.0 | ODS_GRAYED.0)) != 0;
    let colors = tray_menu_colors(TRAY_MENU_LIGHT.get(), TRAY_MENU_ACCENT.get());
    let bg = colorref_rgb(if selected { colors.highlight_bg } else { colors.bg });
    let fg = colorref_rgb(if disabled {
        colors.disabled
    } else if selected {
        colors.highlight_fg
    } else {
        colors.fg
    });
    let hdc = ds.hDC;
    let brush = CreateSolidBrush(bg);
    if !brush.0.is_null() {
        let _ = FillRect(hdc, &ds.rcItem, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }

    let font = HFONT(TRAY_MENU_FONT.get() as *mut core::ffi::c_void);
    let old_font = if !font.0.is_null() {
        SelectObject(hdc, HGDIOBJ(font.0))
    } else {
        HGDIOBJ::default()
    };
    let old_mode = SetBkMode(hdc, TRANSPARENT);
    let old_color = SetTextColor(hdc, fg);
    let mid_y = (ds.rcItem.top + ds.rcItem.bottom) / 2;

    if item.checked {
        let check_color = if selected {
            fg
        } else {
            colorref_rgb(colors.check)
        };
        let cx = ds.rcItem.left + scale_dip(11.0, dpi);
        draw_tray_menu_stroke(
            hdc,
            check_color,
            scale_dip(1.6, dpi).max(1),
            &[
                (cx - scale_dip(3.0, dpi), mid_y),
                (cx - scale_dip(1.0, dpi), mid_y + scale_dip(2.5, dpi)),
                (cx + scale_dip(3.5, dpi), mid_y - scale_dip(2.5, dpi)),
            ],
        );
    }

    let arrow_gutter = if item.submenu {
        scale_dip(TRAY_MENU_ARROW_GUTTER_DIP, dpi)
    } else {
        0
    };
    let right = ds.rcItem.right - scale_dip(TRAY_MENU_RIGHT_PAD_DIP, dpi) - arrow_gutter;
    let mut label_rc = ds.rcItem;
    label_rc.left = ds.rcItem.left + scale_dip(TRAY_MENU_LABEL_INSET_DIP, dpi);
    label_rc.right = match &item.hotkey {
        Some(_) => right - item.hotkey_w - scale_dip(TRAY_MENU_HOTKEY_GAP_DIP, dpi),
        None => right,
    };
    draw_tray_menu_text(
        hdc,
        fg,
        label_rc,
        &item.label,
        DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    if let Some(hotkey) = &item.hotkey {
        let mut hot_rc = ds.rcItem;
        hot_rc.left = right - item.hotkey_w;
        hot_rc.right = right;
        draw_tray_menu_text(
            hdc,
            fg,
            hot_rc,
            hotkey,
            DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX,
        );
    }
    // 带 MF_POPUP 的自绘子菜单项由系统自动绘制右侧三角箭头，这里不再重复自绘箭头。

    if !font.0.is_null() {
        SelectObject(hdc, old_font);
    }
    let _ = SetTextColor(hdc, old_color);
    let _ = SetBkMode(hdc, BACKGROUND_MODE(old_mode as u32));
}

unsafe fn cleanup_tray_menu_resources() {
    TRAY_MENU_ITEMS.with(|cell| cell.borrow_mut().clear());
    TRAY_MENU_SUBCLASSES.with(|cell| cell.borrow_mut().clear());
    TRAY_MENU_REGION_SIZES.with(|cell| cell.borrow_mut().clear());
    TRAY_MENU_BG_COLOR.set(0);
    let raw_font = TRAY_MENU_FONT.replace(0);
    if raw_font != 0 {
        let _ = DeleteObject(HGDIOBJ(raw_font as *mut core::ffi::c_void));
    }
    TRAY_MENU_DPI.set(96);
}

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let state = AWAKE_STATE.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|a| a.lock().unwrap_or_else(|p| p.into_inner()).clone())
                .unwrap_or_default()
        });
        let hotkeys = HOTKEY_CFG.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|h| h.lock().unwrap_or_else(|p| p.into_inner()).clone())
                .unwrap_or_default()
        });
        let dpi = crate::winutil::dpi_for_window(hwnd).max(96);
        TRAY_MENU_DPI.set(dpi);
        let light = craftools_core::system_theme::system_uses_light_theme();
        TRAY_MENU_LIGHT.set(light);
        let accent = craftools_core::system_theme::read_system_accent_rgb();
        TRAY_MENU_ACCENT.set(accent);
        sync_tray_menu_theme(light);
        let colors = tray_menu_colors(light, accent);
        TRAY_MENU_BG_COLOR.set(colorref_rgb(colors.bg).0);
        // 用菜单背景刷填满自绘项之外的项目外框，避免系统浅色菜单底色从 1px 缝隙透出。
        let menu_brush = CreateSolidBrush(colorref_rgb(colors.bg));
        if !menu_brush.0.is_null() {
            let info = MENUINFO {
                cbSize: std::mem::size_of::<MENUINFO>() as u32,
                fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
                hbrBack: menu_brush,
                ..Default::default()
            };
            let _ = SetMenuInfo(menu, &info);
        }
        TRAY_MENU_ITEMS.with(|cell| cell.borrow_mut().clear());
        let font = make_tray_menu_font(dpi);
        TRAY_MENU_FONT.set(if font.0.is_null() { 0 } else { font.0 as isize });

        // 固定项只显示精简名称；搜索与截图附带当前绑定的快捷键列，便于直接查看。
        append_tray_owner_item(
            menu,
            MENU_SEARCH,
            &tray_menu_label_with_hotkey("搜索", &hotkeys.search),
            false,
            dpi,
            font,
        );
        append_tray_owner_item(
            menu,
            MENU_SCREENSHOT,
            &tray_menu_label_with_hotkey("截图", &hotkeys.screenshot),
            false,
            dpi,
            font,
        );
        for (action, label) in tray_menu_optional_items(&state.menu_items) {
            if let Some(id) = tray_menu_action_id(action) {
                if action == "drop" {
                    let text = tray_menu_label_with_hotkey(label, &hotkeys.drop);
                    append_tray_owner_item(
                        menu,
                        id,
                        &text,
                        state.drop_enabled,
                        dpi,
                        font,
                    );
                } else {
                    append_tray_owner_item(menu, id, label, false, dpi, font);
                }
            }
        }

        let awake_menu = CreatePopupMenu();
        let mut awake_choices: Vec<(usize, Option<u32>)> = vec![(MENU_AWAKE_OFF, None)];
        if let Ok(sub) = awake_menu {
            if !menu_brush.0.is_null() {
                let info = MENUINFO {
                    cbSize: std::mem::size_of::<MENUINFO>() as u32,
                    fMask: MIM_BACKGROUND,
                    hbrBack: menu_brush,
                    ..Default::default()
                };
                let _ = SetMenuInfo(sub, &info);
            }
            for minutes in tray_awake_duration_items(&state.options) {
                let id = MENU_AWAKE_OPTION_BASE + awake_choices.len();
                awake_choices.push((id, Some(minutes)));
            }
            awake_choices.push((MENU_AWAKE_ALWAYS, Some(0)));
            for &(id, minutes) in &awake_choices {
                let checked = tray_awake_item_checked(&state, minutes);
                let label = if id == MENU_AWAKE_OFF {
                    "不启用".to_string()
                } else if id == MENU_AWAKE_ALWAYS {
                    "永久".to_string()
                } else {
                    awake_option_label(minutes)
                };
                append_tray_owner_item(sub, id, &label, checked, dpi, font);
            }
            // 非关闭状态时在标题中显示当前选项（位于展开箭头之前），关闭时保持精简标题。
            append_tray_owner_submenu(menu, sub, &tray_awake_menu_label(&state), dpi, font);
        } else {
            append_tray_owner_item(menu, MENU_AWAKE_OFF, "保持唤醒", false, dpi, font);
        }
        append_tray_owner_item(menu, MENU_SETTINGS, "设置", false, dpi, font);
        append_tray_owner_item(menu, MENU_QUIT, "退出", false, dpi, font);

        let _ = SetForegroundWindow(hwnd);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let flags = TRACK_POPUP_MENU_FLAGS(TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY);
        // 线程级 CBT 钩子同步捕获主菜单与后续二级菜单的 #32768 窗口创建，
        // 避免首次显示前系统已经按经典浅灰边框完成绘制。
        let menu_hook = SetWindowsHookExW(
            WH_CBT,
            Some(tray_menu_cbt_hook),
            HINSTANCE::default(),
            GetCurrentThreadId(),
        )
        .ok();
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y, 0, hwnd, None);
        if let Some(hook) = menu_hook {
            let _ = UnhookWindowsHookEx(hook);
        }
        if let Ok(sub) = awake_menu {
            let _ = DestroyMenu(sub);
        }
        let _ = DestroyMenu(menu);
        if !menu_brush.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(menu_brush.0));
        }
        cleanup_tray_menu_resources();
        let id = cmd.0 as usize;
        let ev = if let Some(&(_, minutes)) =
            awake_choices.iter().find(|(choice_id, _)| *choice_id == id)
        {
            Some(AppEvent::SetAwake { minutes })
        } else {
            match id {
                MENU_SEARCH => Some(AppEvent::ToggleSearch),
                MENU_SCREENSHOT => Some(AppEvent::Screenshot),
                MENU_PIN => Some(AppEvent::PinClipboard),
                MENU_RECORD => Some(AppEvent::ToggleRecord),
                MENU_THEME => Some(AppEvent::ToggleTheme),
                MENU_REBUILD => Some(AppEvent::RebuildIndex),
                MENU_UPDATE => Some(AppEvent::CheckUpdate),
                MENU_LOCALSEND => Some(AppEvent::ToggleDrop),
                MENU_SETTINGS => {
                    // 菜单点击时主窗口可能处于隐藏状态，先直接显示并置前，
                    // 再交给 UI 线程切换到设置页（与托盘左键唤起路径一致）。
                    crate::winutil::show_main_window();
                    Some(AppEvent::OpenSettings)
                }
                MENU_QUIT => {
                    // 统一走 AppEvent::Quit：Emitter 会唤醒隐藏窗口执行完整清理并退出，
                    // 不再直接投递 WM_CLOSE（隐藏窗口下不可靠且会绕过录屏收尾/引擎关闭）。
                    Some(AppEvent::Quit)
                }
                _ => None,
            }
        };
        if let Some(ev) = ev {
            emit(ev);
        }
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_MSG => {
            let ev = (lparam.0 as u32) & 0xFFFF;
            match ev {
                WM_LBUTTONUP => {
                    // 托盘左键动作可配置，由 UI 线程按配置决定是否显示主窗口或执行动作。
                    emit(AppEvent::TrayLeftClick);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                NIN_BALLOONUSERCLICK | NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => {
                    let path = BALLOON_REVEAL.with(|cell| {
                        let slot = cell.borrow().clone();
                        slot.map(|slot| {
                            take_balloon_reveal_on_event(&slot, ev)
                        })
                        .unwrap_or(None)
                    });
                    if let Some(path) = path {
                        // explorer 启动与错误日志放到后台线程，避免阻塞托盘消息循环。
                        std::thread::spawn(move || {
                            if let Err(e) = crate::winutil::reveal_in_explorer(&path) {
                                craftools_core::log_warn!("打开文件所在位置失败: {e:#}");
                            }
                        });
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_ENTERMENULOOP | WM_INITMENUPOPUP => {
            let _ = EnumThreadWindows(
                GetCurrentThreadId(),
                Some(theme_tray_menu_window),
                LPARAM(if TRAY_MENU_LIGHT.get() { 1 } else { 0 }),
            );
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TRAY_CLEANUP => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_MEASUREITEM_MSG => {
            if lparam.0 != 0 {
                let mis = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
                if mis.CtlType == ODT_MENU {
                    let dpi = TRAY_MENU_DPI.get().max(96);
                    mis.itemHeight = tray_menu_item_height(dpi) as u32;
                    if mis.itemData != 0 {
                        let item = &*(mis.itemData as *const TrayMenuDrawItem);
                        mis.itemWidth = mis.itemWidth.max(tray_menu_item_width(item, dpi) as u32);
                    }
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM_MSG => {
            if lparam.0 != 0 {
                let ds = &*(lparam.0 as *const DRAWITEMSTRUCT);
                if ds.CtlType == ODT_MENU {
                    draw_tray_menu_item(ds);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicking_saved_file_notification_takes_reveal_path_once() {
        let slot = Mutex::new(Some(PathBuf::from(r"C:\Pictures\shot.png")));
        // 其他托盘事件（左键/右键）不消费保存路径。
        assert!(take_balloon_reveal_on_event(&slot, WM_LBUTTONUP).is_none());
        assert!(take_balloon_reveal_on_event(&slot, WM_RBUTTONUP).is_none());
        assert_eq!(
            take_balloon_reveal_on_event(&slot, NIN_BALLOONUSERCLICK),
            Some(PathBuf::from(r"C:\Pictures\shot.png"))
        );
        // 只消费一次，重复点击同一事件不会再打开。
        assert!(take_balloon_reveal_on_event(&slot, NIN_BALLOONUSERCLICK).is_none());
    }

    #[test]
    fn balloon_timeout_clears_stale_reveal_path() {
        let slot = Mutex::new(Some(PathBuf::from(r"C:\Videos\rec.mp4")));
        assert!(take_balloon_reveal_on_event(&slot, NIN_BALLOONTIMEOUT).is_none());
        assert!(slot.lock().unwrap().is_none());
        // 清空后点击不会误定位到上一条通知的文件。
        assert!(take_balloon_reveal_on_event(&slot, NIN_BALLOONUSERCLICK).is_none());
        *slot.lock().unwrap() = Some(PathBuf::from(r"C:\Videos\rec2.mp4"));
        assert!(take_balloon_reveal_on_event(&slot, NIN_BALLOONHIDE).is_none());
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn tray_menu_colors_follow_system_theme_and_accent() {
        let light = tray_menu_colors(true, Some([12, 34, 56]));
        assert_eq!(light.bg, [243, 243, 243]);
        assert_eq!(light.fg, [26, 26, 26]);
        assert_eq!(light.highlight_bg, [12, 34, 56]);
        assert_eq!(light.highlight_fg, [255, 255, 255]);
        assert_eq!(light.check, [12, 34, 56]);
        // 亮色强调色上改用深色文字保证可读性。
        let pale = tray_menu_colors(true, Some([250, 230, 120]));
        assert_eq!(pale.highlight_fg, [26, 26, 26]);

        let dark = tray_menu_colors(false, Some([12, 34, 56]));
        assert_eq!(dark.bg, [43, 43, 43]);
        assert_eq!(dark.fg, [255, 255, 255]);
        assert_eq!(dark.highlight_bg, [61, 61, 61]);
        assert_eq!(dark.highlight_fg, [255, 255, 255]);
        assert_eq!(dark.check, blend_rgb([12, 34, 56], [255, 255, 255], 0.25));

        // 读不到系统强调色时回退各自的默认强调色，且浅/深色底色明显不同。
        let light_default = tray_menu_colors(true, None);
        let dark_default = tray_menu_colors(false, None);
        assert_eq!(light_default.highlight_bg, [0, 120, 212]);
        assert_eq!(
            dark_default.check,
            blend_rgb([96, 205, 255], [255, 255, 255], 0.25)
        );
        assert_ne!(light_default.bg, dark_default.bg);
        assert_ne!(light_default.fg, dark_default.fg);
    }

    #[test]
    fn awake_state_summary() {
        let mut s = TrayAwakeState::default();
        assert_eq!(s.summary(), "不启用");
        s.on = true;
        s.mode_label = "保持系统与屏幕唤醒".into();
        s.minutes = Some(30);
        assert_eq!(s.summary(), "30 分钟");
        assert_eq!(tray_awake_menu_label(&s), "保持唤醒（30 分钟）");
        s.minutes = Some(300);
        assert_eq!(tray_awake_menu_label(&s), "保持唤醒（5 小时）");
        s.minutes = None;
        assert_eq!(s.summary(), "永久");
        assert_eq!(tray_awake_menu_label(&s), "保持唤醒（永久）");
        s.on = false;
        assert_eq!(tray_awake_menu_label(&s), "保持唤醒");
    }

    #[test]
    fn tray_awake_check_marks_match_settings_choices_and_normalize_permanent() {
        let mut s = TrayAwakeState::default();
        assert!(tray_awake_item_checked(&s, None), "off state checks 关闭");
        assert!(!tray_awake_item_checked(&s, Some(30)));
        s.on = true;
        s.minutes = Some(240);
        assert!(tray_awake_item_checked(&s, Some(240)), "4 小时 must be selectable/checked");
        assert!(!tray_awake_item_checked(&s, None));
        assert!(!tray_awake_item_checked(&s, Some(300)));
        // 设置页/托盘表示永久时可能分别是 None 与 Some(0)，必须归一为同一项。
        s.minutes = None;
        assert!(tray_awake_item_checked(&s, Some(0)));
        s.minutes = Some(0);
        assert!(tray_awake_item_checked(&s, Some(0)));
        for &m in craftools_core::config::DEFAULT_AWAKE_DURATION_MINUTES {
            s.minutes = Some(m);
            assert!(tray_awake_item_checked(&s, Some(m)), "option {m} should map to a tray item");
            let label = awake_option_label(Some(m));
            assert!(
                label.ends_with("分钟") || label.ends_with("小时") || label.ends_with("天"),
                "unexpected duration label: {label}"
            );
        }
    }

    #[test]
    fn awake_option_labels_format_days_hours_and_minutes_compactly() {
        assert_eq!(awake_option_label(Some(1440)), "1 天");
        assert_eq!(awake_option_label(Some(1500)), "1 天 1 小时");
        assert_eq!(awake_option_label(Some(1530)), "1 天 1 小时 30 分钟");
        assert_eq!(awake_option_label(Some(90)), "1 小时 30 分钟");
        assert_eq!(awake_option_label(Some(45)), "45 分钟");
        assert_eq!(awake_option_label(Some(0)), "永久");
        assert_eq!(awake_option_label(None), "永久");
    }

    #[test]
    fn tray_duration_items_drop_disabled_zero_and_duplicate_options() {
        assert_eq!(tray_awake_duration_items(&[30, 0, 30, 1500, 60]), vec![30, 1500, 60]);
        assert!(tray_awake_duration_items(&[]).is_empty());
    }

    #[test]
    fn tray_menu_optional_items_keep_selected_known_actions_in_canonical_order() {
        let selected = vec![
            "update".to_string(),
            "pin".to_string(),
            "unknown".to_string(),
        ];
        assert_eq!(
            tray_menu_optional_items(&selected),
            vec![("pin", "贴图"), ("update", "检查更新")]
        );
        assert!(tray_menu_optional_items(&[]).is_empty());
    }

    #[test]
    fn tray_menu_optional_items_include_localsend_before_other_actions() {
        let selected = vec!["pin".to_string(), "drop".to_string()];
        assert_eq!(
            tray_menu_optional_items(&selected),
            vec![("drop", "LocalSend"), ("pin", "贴图")]
        );
        assert_eq!(tray_menu_action_id("drop"), Some(MENU_LOCALSEND));
    }

    #[test]
    fn localsend_global_hotkey_action_dispatches_direct_toggle() {
        assert_eq!(hotkey_action_label("drop"), "开启/关闭 LocalSend");
        assert!(matches!(hotkey_event("drop"), Some(AppEvent::ToggleDrop)));
    }

    #[test]
    fn tray_menu_labels_show_search_and_screenshot_hotkeys() {
        assert_eq!(tray_menu_label_with_hotkey("搜索", "Alt+Space"), "搜索\tAlt+Space");
        assert_eq!(tray_menu_label_with_hotkey("截图", "F1"), "截图\tF1");
        assert_eq!(tray_menu_label_with_hotkey("搜索", "   "), "搜索");
    }

    #[test]
    fn tray_menu_item_height_stays_compact_and_scales_with_dpi() {
        assert_eq!(tray_menu_item_height(96), 24);
        assert_eq!(tray_menu_item_height(120), 30);
        assert_eq!(tray_menu_item_height(144), 36);
    }

    #[test]
    fn tray_menu_item_parts_splits_hotkey_column_without_changing_labels() {
        assert_eq!(tray_menu_item_parts("搜索\tAlt+Space"), ("搜索", Some("Alt+Space")));
        assert_eq!(tray_menu_item_parts("贴图"), ("贴图", None));
        assert_eq!(tray_menu_item_parts("搜索\t  "), ("搜索", None));
    }

    #[test]
    fn tray_menu_item_width_reserves_check_gutter_hotkey_and_submenu_arrow() {
        let plain = TrayMenuDrawItem {
            label: "设置".into(),
            hotkey: None,
            checked: false,
            submenu: false,
            label_w: 80,
            hotkey_w: 0,
        };
        let with_hotkey = TrayMenuDrawItem {
            label: "搜索".into(),
            hotkey: Some("Alt+Space".into()),
            checked: false,
            submenu: false,
            label_w: 80,
            hotkey_w: 56,
        };
        let with_submenu = TrayMenuDrawItem {
            label: "保持唤醒".into(),
            hotkey: None,
            checked: false,
            submenu: true,
            label_w: 80,
            hotkey_w: 0,
        };
        assert_eq!(tray_menu_item_width(&plain, 96), 114);
        assert_eq!(tray_menu_item_width(&with_hotkey, 96), 186);
        assert_eq!(tray_menu_item_width(&with_submenu, 96), 130);
    }
}
