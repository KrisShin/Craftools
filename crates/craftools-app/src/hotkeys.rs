//! 全局热键 + 系统托盘线程。
//!
//! 独立线程创建 Win32 message-only 窗口并运行自己的 `GetMessageW` 消息循环：
//! - 动态注册 4 个可自定义全局热键（配置变更时通过 `WM_TRAY_RELOAD_HOTKEYS` 热更新）；
//! - `Shell_NotifyIconW` 添加托盘图标，左键唤起主界面，右键弹出菜单及「保持唤醒」二级菜单；
//! - 事件通过 `std::sync::mpsc` 发给 UI 线程，并用 `egui::Context::request_repaint()` 唤醒界面。

use eframe::egui;
use std::cell::RefCell;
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

const TPM_RETURNCMD: u32 = 0x0100;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_NONOTIFY: u32 = 0x0080;

// 热键注册 ID 为 1..=10，与 craftools_core::hotkeys::HOTKEY_ACTIONS 顺序一致，
// 支持全部功能自定义全局快捷键（见 `hotkey_id`）。

const MENU_SEARCH: usize = 101;
const MENU_SCREENSHOT: usize = 102;
const MENU_PIN: usize = 103;
const MENU_RECORD: usize = 104;
const MENU_SETTINGS: usize = 105;
const MENU_QUIT: usize = 106;
const MENU_AWAKE_OFF: usize = 201;
const MENU_AWAKE_30M: usize = 202;
const MENU_AWAKE_1H: usize = 203;
const MENU_AWAKE_2H: usize = 204;
const MENU_AWAKE_5H: usize = 205;
const MENU_AWAKE_ALWAYS: usize = 206;

/// 托盘菜单展示的保持唤醒策略快照。
#[derive(Clone, Debug, Default)]
pub struct TrayAwakeState {
    pub on: bool,
    /// 模式名，如 `系统与屏幕唤醒` / `仅系统唤醒`。
    pub mode_label: String,
    /// `None`=无限期；`Some(m)`=定时分钟数（仅在 `on` 时有意义）。
    pub minutes: Option<u32>,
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

/// 保持唤醒时长的菜单选项名（与托盘二级菜单项一致）。
pub fn awake_option_label(minutes: Option<u32>) -> String {
    match minutes {
        None | Some(0) => "永久".to_string(),
        Some(30) => "30 分钟".to_string(),
        Some(60) => "1 小时".to_string(),
        Some(120) => "2 小时".to_string(),
        Some(300) => "5 小时".to_string(),
        Some(m) if m % 60 == 0 => format!("{} 小时", m / 60),
        Some(m) => format!("{m} 分钟"),
    }
}

/// 托盘一级菜单「保持唤醒」的标题：非关闭状态时在展开箭头前显示当前选项。
pub fn tray_awake_menu_label(state: &TrayAwakeState) -> String {
    if !state.on {
        return "保持唤醒".to_string();
    }
    format!("保持唤醒（{}）", awake_option_label(state.minutes))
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
}

#[derive(Clone)]
pub struct Emitter {
    tx: Sender<AppEvent>,
    ctx: egui::Context,
}

impl Emitter {
    pub fn new(ctx: egui::Context) -> (Self, Receiver<AppEvent>) {
        let (tx, rx) = channel::<AppEvent>();
        (Self { tx, ctx }, rx)
    }

    pub fn send(&self, ev: AppEvent) {
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
        // 隐藏窗口收不到普通重绘，投递 WM_PAINT 主动唤醒 eframe 处理事件。
        crate::winutil::wake_main_window();
    }
}

thread_local! {
    static EMITTER: RefCell<Option<Emitter>> = const { RefCell::new(None) };
    static AWAKE_STATE: RefCell<Option<Arc<Mutex<TrayAwakeState>>>> = const { RefCell::new(None) };
    static HOTKEY_CFG: RefCell<Option<Arc<Mutex<HotkeyConfig>>>> = const { RefCell::new(None) };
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
        let Some(h) = *self.hwnd.lock().unwrap_or_else(|p| p.into_inner()) else {
            return;
        };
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
    let stop = Arc::new(AtomicBool::new(false));
    let control = TrayControl {
        hwnd: Arc::clone(&hwnd_slot),
        hotkeys: Arc::clone(&hotkeys),
    };
    let stop_flag = Arc::clone(&stop);
    let join = std::thread::Builder::new()
        .name("craftools-tray-hotkeys".to_string())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_tray_thread(emitter.clone(), hwnd_slot, hotkeys, awake_state, stop_flag)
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
    stop: Arc<AtomicBool>,
) {
    EMITTER.with(|cell| *cell.borrow_mut() = Some(emitter.clone()));
    AWAKE_STATE.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&awake_state)));
    HOTKEY_CFG.with(|cell| *cell.borrow_mut() = Some(Arc::clone(&hotkeys)));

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

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let cfg = hotkeys_label();
        let item = |name: &str, binding: &str| {
            if binding.trim().is_empty() {
                name.to_string()
            } else {
                format!("{name}\t{binding}")
            }
        };
        let s0 = wide(&item("搜索", &cfg.0));
        let s1 = wide(&item("截图", &cfg.1));
        let s2 = wide(&item("贴图", &cfg.2));
        let s3 = wide(&item("开始/停止录屏", &cfg.3));
        let _ = AppendMenuW(menu, MF_STRING, MENU_SEARCH, PCWSTR(s0.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_SCREENSHOT, PCWSTR(s1.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_PIN, PCWSTR(s2.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_RECORD, PCWSTR(s3.as_ptr()));

        let state = AWAKE_STATE.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|a| a.lock().unwrap_or_else(|p| p.into_inner()).clone())
                .unwrap_or_default()
        });
        let awake_menu = CreatePopupMenu();
        if let Ok(sub) = awake_menu {
            let items: [(usize, &str, Option<u32>); 6] = [
                (MENU_AWAKE_OFF, "关闭", None),
                (MENU_AWAKE_30M, "30 分钟", Some(30)),
                (MENU_AWAKE_1H, "1 小时", Some(60)),
                (MENU_AWAKE_2H, "2 小时", Some(120)),
                (MENU_AWAKE_5H, "5 小时", Some(300)),
                (MENU_AWAKE_ALWAYS, "永久", Some(0)),
            ];
            for (id, label, minutes) in items {
                let checked = if !state.on {
                    minutes.is_none()
                } else {
                    state.minutes == minutes && minutes.is_some()
                };
                let flags = MENU_ITEM_FLAGS(MF_STRING.0 | if checked { MF_CHECKED.0 } else { 0 });
                let t = wide(label);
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
        let ev = match id {
            MENU_SEARCH => Some(AppEvent::ToggleSearch),
            MENU_SCREENSHOT => Some(AppEvent::Screenshot),
            MENU_PIN => Some(AppEvent::PinClipboard),
            MENU_RECORD => Some(AppEvent::ToggleRecord),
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
            MENU_AWAKE_OFF => Some(AppEvent::SetAwake { minutes: None }),
            MENU_AWAKE_30M => Some(AppEvent::SetAwake { minutes: Some(30) }),
            MENU_AWAKE_1H => Some(AppEvent::SetAwake { minutes: Some(60) }),
            MENU_AWAKE_2H => Some(AppEvent::SetAwake { minutes: Some(120) }),
            MENU_AWAKE_5H => Some(AppEvent::SetAwake { minutes: Some(300) }),
            MENU_AWAKE_ALWAYS => Some(AppEvent::SetAwake { minutes: Some(0) }),
            _ => None,
        };
        if let Some(ev) = ev {
            emit(ev);
        }
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn hotkeys_label() -> (String, String, String, String) {
    HOTKEY_CFG.with(|cell| {
        let cfg = cell
            .borrow()
            .as_ref()
            .map(|a| a.lock().unwrap_or_else(|p| p.into_inner()).clone())
            .unwrap_or_default();
        (cfg.search, cfg.screenshot, cfg.pin, cfg.record)
    })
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
}
