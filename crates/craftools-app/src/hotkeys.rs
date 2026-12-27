//! 全局热键 + 系统托盘线程。
//!
//! 独立线程创建 Win32 message-only 窗口并运行自己的 `GetMessageW` 消息循环：
//! - 动态注册 4 个可自定义全局热键（配置变更时通过 `WM_TRAY_RELOAD_HOTKEYS` 热更新）；
//! - `Shell_NotifyIconW` 添加托盘图标，左键唤起主界面，右键弹出菜单及「保持唤醒」二级菜单；
//! - 事件通过 `std::sync::mpsc` 发给主循环，并用线程消息唤醒主循环的等待。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use craftools_core::hotkeys::{HotkeyConfig, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, TrackPopupMenu, TranslateMessage, IDI_APPLICATION,
    MENU_ITEM_FLAGS, MF_CHECKED, MF_POPUP, MF_STRING, MSG,
    TRACK_POPUP_MENU_FLAGS, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
};

const WM_NULL: u32 = 0x0000;
const WM_HOTKEY: u32 = 0x0312;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;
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

// 热键注册 ID 为 1..=11，与 craftools_core::hotkeys::HOTKEY_ACTIONS 顺序一致，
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
    format!("保持唤醒（{}）", awake_option_label(state.minutes))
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
            return "关闭".to_string();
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
    static BALLOON_REVEAL: RefCell<Option<Arc<Mutex<Option<PathBuf>>>>> = const { RefCell::new(None) };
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
    /// 当前显示的气泡通知对应的待定位文件；用户点击气泡时由托盘线程取走。
    balloon_reveal: Arc<Mutex<Option<PathBuf>>>,
}

impl TrayControl {
    pub fn reload_hotkeys(&self, cfg: HotkeyConfig) {
        *self.hotkeys.lock().unwrap_or_else(|p| p.into_inner()) = cfg;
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
) -> TrayHandle {
    let hwnd_slot: Arc<Mutex<Option<isize>>> = Arc::new(Mutex::new(None));
    let hotkeys = Arc::new(Mutex::new(config));
    let balloon_reveal: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let control = TrayControl {
        hwnd: Arc::clone(&hwnd_slot),
        hotkeys: Arc::clone(&hotkeys),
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
        "theme" => "切换深色/浅色主题",
        "drop" => "开启/关闭 LocalSend",
        "rebuild" => "重建搜索索引",
        "update" => "检查更新",
        "quit" => "退出 Craftools",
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
        "theme" => Some(AppEvent::ToggleTheme),
        "drop" => Some(AppEvent::ToggleDrop),
        "rebuild" => Some(AppEvent::RebuildIndex),
        "update" => Some(AppEvent::CheckUpdate),
        "quit" => Some(AppEvent::Quit),
        _ => None,
    }
}

fn register_hotkeys(cfg: &HotkeyConfig) -> Vec<String> {
    let mut failed = Vec::new();
    for (idx, action) in craftools_core::hotkeys::HOTKEY_ACTIONS.iter().enumerate() {
        let label = cfg.binding(action);
        if label.trim().is_empty() {
            continue;
        }
        let Some((mods, vk)) = craftools_core::hotkeys::parse(label) else {
            failed.push(format!("{} {label}（格式无效）", hotkey_action_label(action)));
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
            failed.push(format!("{} {label}（可能被占用）", hotkey_action_label(action)));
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
    stop: Arc<AtomicBool>,
) {
    EMITTER.with(|cell| *cell.borrow_mut() = Some(emitter.clone()));
    AWAKE_STATE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&awake_state)));
    HOTKEY_CFG.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&hotkeys)));
    BALLOON_REVEAL.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&balloon_reveal)));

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
        let failed = register_hotkeys(&cfg);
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
                    let failed = register_hotkeys(&cfg);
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
        // 固定项只显示精简名称；搜索与截图附带当前绑定的快捷键列，便于直接查看。
        let add = |id: usize, label: &str| {
            let t = wide(label);
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(t.as_ptr()));
        };
        add(MENU_SEARCH, &tray_menu_label_with_hotkey("搜索", &hotkeys.search));
        add(
            MENU_SCREENSHOT,
            &tray_menu_label_with_hotkey("截图", &hotkeys.screenshot),
        );
        for (action, label) in tray_menu_optional_items(&state.menu_items) {
            if let Some(id) = tray_menu_action_id(action) {
                if action == "drop" {
                    // LocalSend 项始终显示并勾选当前开启状态，点击直接切换，不要求先打开设置页。
                    let text = tray_menu_label_with_hotkey(label, &hotkeys.drop);
                    let t = wide(&text);
                    let flags = MENU_ITEM_FLAGS(
                        MF_STRING.0 | if state.drop_enabled { MF_CHECKED.0 } else { 0 },
                    );
                    let _ = AppendMenuW(menu, flags, id, PCWSTR(t.as_ptr()));
                } else {
                    add(id, label);
                }
            }
        }

        let awake_menu = CreatePopupMenu();
        let mut awake_choices: Vec<(usize, Option<u32>)> = vec![(MENU_AWAKE_OFF, None)];
        if let Ok(sub) = awake_menu {
            for minutes in tray_awake_duration_items(&state.options) {
                let id = MENU_AWAKE_OPTION_BASE + awake_choices.len();
                awake_choices.push((id, Some(minutes)));
            }
            awake_choices.push((MENU_AWAKE_ALWAYS, Some(0)));
            for &(id, minutes) in &awake_choices {
                let checked = tray_awake_item_checked(&state, minutes);
                let flags = MENU_ITEM_FLAGS(MF_STRING.0 | if checked { MF_CHECKED.0 } else { 0 });
                let label = if id == MENU_AWAKE_OFF {
                    "关闭".to_string()
                } else if id == MENU_AWAKE_ALWAYS {
                    "永久".to_string()
                } else {
                    awake_option_label(minutes)
                };
                let t = wide(&label);
                let _ = AppendMenuW(sub, flags, id, PCWSTR(t.as_ptr()));
            }
            // 非关闭状态时在标题中显示当前选项（位于展开箭头之前），关闭时保持精简标题。
            let label = wide(&tray_awake_menu_label(&state));
            let _ = AppendMenuW(
                menu,
                MENU_ITEM_FLAGS(MF_STRING.0 | MF_POPUP.0),
                sub.0 as usize,
                PCWSTR(label.as_ptr()),
            );
        } else {
            let _ = AppendMenuW(menu, MF_STRING, MENU_AWAKE_OFF, w!("保持唤醒"));
        }
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("设置"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("退出"));

        let _ = SetForegroundWindow(hwnd);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let flags = TRACK_POPUP_MENU_FLAGS(TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY);
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y, 0, hwnd, None);
        if let Ok(sub) = awake_menu {
            let _ = DestroyMenu(sub);
        }
        let _ = DestroyMenu(menu);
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
        WM_TRAY_CLEANUP => {
            PostQuitMessage(0);
            LRESULT(0)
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
    fn awake_state_summary() {
        let mut s = TrayAwakeState::default();
        assert_eq!(s.summary(), "关闭");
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
    fn tray_menu_labels_show_search_and_screenshot_hotkeys() {
        assert_eq!(tray_menu_label_with_hotkey("搜索", "Alt+Space"), "搜索\tAlt+Space");
        assert_eq!(tray_menu_label_with_hotkey("截图", "F1"), "截图\tF1");
        assert_eq!(tray_menu_label_with_hotkey("搜索", "   "), "搜索");
    }
}
