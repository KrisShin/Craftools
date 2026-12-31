//! 无边框透明窗口宿主：D3D11/D2D + WinRT Composition 呈现（底层 HostBackdrop 实时背景模糊）、
//! DWM 圆角与 Win10 圆角降级、
//! 每显示器 DPI v2 与窗口消息调度。
//!
//! 设计取舍：
//! - 窗口以 `WS_POPUP` + `WS_EX_NOREDIRECTIONBITMAP` 创建，内容全部由 DComp visual 合成；
//!   隐藏创建、初始化完设备与用户数据后再显示，避免首帧 `WM_PAINT` 访问未就绪状态（原型探针
//!   曾在此处因空指针崩溃）。
//! - `WindowHandler` 只暴露 DIP 坐标的 `paint` 与可选消息拦截；窗口生命周期、DPI、命中测试
//!   与呈现同步全部由宿主负责，后续控件层直接复用。
//! - 不再启用 DWM 原生背景材质（Acrylic/Mica）：系统背板不透明度固定且不可调，
//!   0→1 会让窗口从低不透明度着色透明瞬间跳到不透明磨砂，并让不透明度滑块失去意义；
//!   实时模糊改由窗口最底层 WinRT HostBackdrop 视觉按模糊/不透明度偏好连续显影，
//!   D2D 只负责着色玻璃与界面内容；系统背板仍保持 `DWMSBT_NONE`。
//!   DWM 圆角属性不可用时退回 `SetWindowRgn` 圆角区域，保证旧系统仍有圆角观感。
//! - 回调通过 `GWLP_USERDATA` 取回 `WindowInner`；`CreateWindowExW` 期间以及销毁后指针为空时
//!   一律转交 `DefWindowProcW`。

use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Once;

use anyhow::{Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, InvalidateRect, ScreenToClient, SetWindowRgn, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow, COMPOSITIONFORM,
    CFS_POINT, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, ISC_SHOWUICOMPOSITIONWINDOW, IME_COMPOSITION_STRING,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_F4, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, GetSystemMetrics,
    LoadCursorW, LoadIconW, PeekMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, DLGC_WANTALLKEYS, DLGC_WANTARROWS,
    DLGC_WANTCHARS, GWLP_USERDATA, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION,
    HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, ICON_BIG, ICON_SMALL, IDC_ARROW,
    MA_NOACTIVATE,
    IDC_HAND, IDC_IBEAM, IDC_SIZEWE, IDC_SIZEALL, MINMAXINFO, MSG, PM_REMOVE, SM_CXSCREEN,
    SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNA, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_GETDLGCODE, WM_GETMINMAXINFO, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_QUIT,
    WM_MOUSEACTIVATE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN,
    WM_SETCURSOR, WM_SETICON, WM_SIZE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_THICKFRAME,
};

use crate::gfx::{Canvas, GfxDevice, WindowSurface};
use crate::input::{CursorKind, FrameInput, InputEvent, InputQueue, Modifiers, PointerButton};

/// 窗口宿主 DWM 属性应用结果，用于诊断与降级验证。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DwmState {
    /// 系统背景材质（Acrylic/Mica）是否生效；当前统一关闭，恒为 false。
    pub backdrop_applied: bool,
    /// 深色标题栏/系统控件偏好是否生效。
    pub dark_applied: bool,
    /// DWM 圆角偏好是否生效；未生效时退回 `SetWindowRgn` 圆角。
    pub corner_applied: bool,
    /// 是否使用了 Win10 的 `SetWindowRgn` 圆角降级。
    pub region_fallback: bool,
}

/// 窗口创建选项（尺寸为逻辑 DIP，位置为物理屏幕像素）。
#[derive(Clone, Debug)]
pub struct WindowOptions {
    pub title: String,
    pub width: f32,
    pub height: f32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub visible: bool,
    pub always_on_top: bool,
    pub dark: bool,
    /// 保留的玻璃主题开关；系统背景材质已关闭，实时模糊由底层 WinRT HostBackdrop 层承担。
    pub backdrop: bool,
    /// 背景不透明度偏好（0–100，默认 50），与模糊偏好共同控制最底层背景层显影强度。
    pub backdrop_opacity: u8,
    /// 背景模糊强度偏好（0–100，默认 60）：0 不显影模糊层，1–100 连续增强实时背景模糊。
    pub backdrop_blur: u8,
    pub no_activate: bool,
    pub tool_window: bool,
    pub resizable: bool,
    /// 顶部可拖拽标题带高度（DIP）；0 关闭。
    pub drag_band: f32,
    /// 标题带右侧不参与拖动（留给关闭/操作按钮）的宽度（DIP）。
    pub drag_exclude_right: f32,
    /// 窗口最小逻辑宽度/高度（DIP）；0 表示不限制。
    pub min_width: f32,
    pub min_height: f32,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            title: "Craftools".to_string(),
            width: 860.0,
            height: 580.0,
            x: None,
            y: None,
            visible: true,
            always_on_top: false,
            dark: true,
            backdrop: true,
            backdrop_opacity: 50,
            backdrop_blur: 60,
            no_activate: false,
            tool_window: false,
            resizable: false,
            drag_band: 48.0,
            drag_exclude_right: 0.0,
            min_width: 0.0,
            min_height: 0.0,
        }
    }
}

/// 窗口内容回调：绘制在 UI 线程完成，`paint` 中坐标为 DIP，`input` 为本帧输入事件快照。
pub trait WindowHandler {
    fn paint(&mut self, canvas: &mut Canvas<'_>, input: &FrameInput);
    /// 拦截宿主未处理的消息；返回 `Some` 表示已处理。
    fn on_message(&mut self, _hwnd: HWND, _msg: u32, _wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        None
    }
    fn on_resize(&mut self, _width_dip: f32, _height_dip: f32) {}
    fn on_dpi_changed(&mut self, _scale: f32) {}
    /// 文本输入光标位置（窗口客户区 DIP），用于定位 IME 组合窗/候选窗；无编辑焦点时返回 None。
    fn ime_caret(&self) -> Option<(f32, f32)> {
        None
    }
    /// 当前期望的鼠标指针样式（由 `WM_SETCURSOR` 应用）。
    fn cursor(&self) -> CursorKind {
        CursorKind::Arrow
    }
    /// 返回 true 时宿主消息循环结束并销毁窗口（用于界面内关闭按钮/Esc）。
    fn should_close(&self) -> bool {
        false
    }
    /// 后台异步资源（如 Shell 图标）尚未就绪时返回 true，窗口循环据此请求重绘直至结果落地。
    fn wants_repaint(&self) -> bool {
        false
    }
    /// 窗口隐藏且宿主即将释放图形设备前回调：界面状态应清空 D2D 位图/文本布局等缓存。
    fn on_hidden(&mut self) {}
}

/// 通过裸指针访问窗口状态：窗口对象仅在 UI 线程创建与使用，`wnd_proc` 也经由
/// `GWLP_USERDATA` 取得同一指针，因此调用方必须保证不持有跨越消息派发的 `&mut` 借用。
unsafe fn inner_ref<'a>(ptr: *mut WindowInner) -> &'a mut WindowInner {
    &mut *ptr
}

struct WindowInner {
    hwnd: HWND,
    /// 延迟创建的图形设备与呈现目标：首次显示时才初始化，隐藏启动不占用 D3D/DComp 资源。
    surface: Option<WindowSurface>,
    gfx: Option<Rc<GfxDevice>>,
    handler: Box<dyn WindowHandler>,
    scale: f32,
    width_dip: f32,
    height_dip: f32,
    drag_band: f32,
    drag_exclude_right: f32,
    min_width: f32,
    min_height: f32,
    resizable: bool,
    no_activate: bool,
    destroyed: bool,
    dwm: DwmState,
    frames: u64,
    dark_pref: bool,
    backdrop_pref: bool,
    backdrop_opacity_pref: u8,
    backdrop_blur_pref: u8,
    input: InputQueue,
}

impl WindowInner {
    fn render_frame(&mut self) -> Result<()> {
        if self.destroyed {
            return Ok(());
        }
        let Some(gfx) = self.gfx.as_ref().cloned() else {
            return Ok(());
        };
        let Some(surface) = self.surface.as_mut() else {
            return Ok(());
        };
        let (w_px, h_px) = surface.size_px();
        if w_px == 0 || h_px == 0 {
            return Ok(());
        }
        let frame_input = self.input.take_frame();
        unsafe {
            surface.context().BeginDraw();
            surface.context().Clear(Some(&crate::color::Color::TRANSPARENT.to_d2d_premultiplied()));
        }
        {
            let mut canvas = Canvas {
                device: &gfx,
                rt: surface.render_target(),
                width: self.width_dip,
                height: self.height_dip,
                dpi: self.scale,
            };
            self.handler.paint(&mut canvas, &frame_input);
        }
        unsafe { surface.context().EndDraw(None, None) }.context("窗口 EndDraw 失败")?;
        surface.present()?;
        self.frames += 1;
        Ok(())
    }

    /// 首次显示前创建 D3D/D2D 设备与 DComp 呈现目标；已创建时直接返回。
    fn ensure_surface(&mut self) -> Result<()> {
        if self.surface.is_some() {
            return Ok(());
        }
        let gfx = Rc::new(GfxDevice::new()?);
        let mut rect = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut rect) };
        let w = (rect.right - rect.left).max(1) as u32;
        let h = (rect.bottom - rect.top).max(1) as u32;
        let surface = gfx.create_window_surface(self.hwnd, w, h)?;
        surface.set_dpi((self.scale * 96.0).round().max(96.0));
        let _ = surface.set_backdrop_tuning(self.backdrop_opacity_pref, self.effective_backdrop_blur());
        self.width_dip = w as f32 / self.scale.max(0.1);
        self.height_dip = h as f32 / self.scale.max(0.1);
        self.surface = Some(surface);
        self.gfx = Some(gfx);
        self.update_region_fallback();
        Ok(())
    }

    fn effective_backdrop_blur(&self) -> u8 {
        if self.backdrop_pref { self.backdrop_blur_pref } else { 0 }
    }

    fn sync_backdrop_tuning(&self) {
        if let Some(surface) = self.surface.as_ref() {
            let _ = surface.set_backdrop_tuning(self.backdrop_opacity_pref, self.effective_backdrop_blur());
        }
    }

    fn update_region_fallback(&self) {
        if self.dwm.corner_applied || !self.dwm.region_fallback {
            return;
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect) }.is_err() {
            return;
        }
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        let d = ((crate::tokens::RADIUS_WINDOW * self.scale).round() as i32 * 2).max(2);
        let rgn = unsafe { CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d) };
        if !rgn.is_invalid() {
            unsafe {
                let _ = SetWindowRgn(self.hwnd, rgn, true);
            }
        }
    }

    fn apply_dwm(&mut self) {
        let dark = self.dark_pref;
        let want_backdrop = self.backdrop_pref;
        self.dwm = apply_dwm(self.hwnd, dark, want_backdrop, self.backdrop_blur_pref);
        self.sync_backdrop_tuning();
        self.update_region_fallback();
    }
}

fn apply_dwm(hwnd: HWND, dark: bool, want_backdrop: bool, blur: u8) -> DwmState {
    unsafe fn set_i32(hwnd: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, value: i32) -> bool {
        DwmSetWindowAttribute(
            hwnd,
            attr,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
    let wanted = backdrop_type_value_for_blur(if want_backdrop { blur } else { 0 });
    // 始终写回 NONE：即使曾由旧版本/外部设置过系统背板，也要确保切换主题后
    // 不会再叠加一层固定不透明度的系统材质。
    let _ = unsafe { set_i32(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, wanted) };
    let backdrop_applied = false;
    let dark_applied = unsafe { set_i32(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, if dark { 1 } else { 0 }) };
    let corner_applied = unsafe { set_i32(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0) };
    DwmState {
        backdrop_applied,
        dark_applied,
        corner_applied,
        region_fallback: !corner_applied,
    }
}

/// 模糊强度偏好（0–100）到 DWM 背景类型：原生 Acrylic/Mica 材质不透明度固定，
/// 0 与 1% 之间会产生透明→不透明的断崖，因此统一关闭系统背板；实时模糊由
/// `gfx::WindowSurface` 的最底层 WinRT HostBackdrop 视觉按百分比连续显影。
fn backdrop_type_value_for_blur(_blur: u8) -> i32 {
    DWMSBT_NONE.0
}

static DPI_INIT: Once = Once::new();

/// 进程级 Per-Monitor v2 DPI 感知；必须在创建任何窗口前调用（已由清单设置时忽略失败）。
pub fn init_dpi_awareness() {
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

fn register_class() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe {
        let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("CraftoolsUiHostWindow"),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

/// 从后台线程（热键/托盘/启动器线程）强制把窗口带到前台并取得键盘焦点。
/// Windows 前台锁会拒绝非前台进程直接调用 `SetForegroundWindow`，此处沿用 winutil 的
/// 临时挂接当前前台线程输入队列做法，随后立即解除挂接。
fn force_foreground(hwnd: HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, BOOL(1)).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, BOOL(0));
        }
    }
}

/// 原生窗口宿主；持有窗口句柄、共享设备引用、呈现目标与用户回调。
pub struct WindowHost {
    inner: *mut WindowInner,
}

impl WindowHost {
    /// 创建宿主并立即初始化图形设备（既有探针/示例与离屏使用；隐藏常驻窗口请用 WindowHost::new_auto）。
    pub fn new(gfx: Rc<GfxDevice>, options: WindowOptions, handler: Box<dyn WindowHandler>) -> Result<Self> {
        Self::build(Some(gfx), options, handler)
    }

    /// 延迟创建设备：窗口创建时只建立 Win32 窗口与 DWM 属性，首次显示时才初始化
    /// D3D11/D2D/DComp 呈现目标；隐藏状态的常驻窗口线程因此不占用图形设备内存。
    pub fn new_auto(options: WindowOptions, handler: Box<dyn WindowHandler>) -> Result<Self> {
        Self::build(None, options, handler)
    }

    fn build(
        gfx: Option<Rc<GfxDevice>>,
        options: WindowOptions,
        handler: Box<dyn WindowHandler>,
    ) -> Result<Self> {
        init_dpi_awareness();
        register_class();
        let hinst = unsafe { GetModuleHandleW(PCWSTR::null()) }.context("GetModuleHandleW 失败")?;
        let sys_scale = {
            let dpi = unsafe { GetDpiForSystem() };
            if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
        };
        let width_px = (options.width * sys_scale).round().max(1.0) as i32;
        let height_px = (options.height * sys_scale).round().max(1.0) as i32;
        let x = options.x.unwrap_or_else(|| {
            (unsafe { GetSystemMetrics(SM_CXSCREEN) } - width_px) / 2
        });
        let y = options.y.unwrap_or_else(|| {
            (unsafe { GetSystemMetrics(SM_CYSCREEN) } - height_px) / 2
        });
        let mut ex = WS_EX_NOREDIRECTIONBITMAP;
        if options.tool_window {
            ex |= WS_EX_TOOLWINDOW;
        }
        if options.always_on_top {
            ex |= WS_EX_TOPMOST;
        }
        if options.no_activate {
            ex |= WS_EX_NOACTIVATE;
        }
        let mut style = WS_POPUP;
        if options.resizable {
            style |= WS_THICKFRAME;
        }
        let title_text = craftools_core::i18n::translate(&options.title);
        let title: Vec<u16> = title_text.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                w!("CraftoolsUiHostWindow"),
                PCWSTR(title.as_ptr()),
                style,
                x,
                y,
                width_px,
                height_px,
                None,
                None,
                hinst,
                None,
            )
        }
        .context("CreateWindowExW 失败")?;
        // 进程 exe 若内嵌应用图标（资源 ID 1），同步到标题栏与任务栏；测试/示例无资源时忽略。
        if let Ok(icon) = unsafe {
            let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
            LoadIconW(windows::Win32::Foundation::HINSTANCE(hinst.0), res_id)
        } {
            unsafe {
                SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(icon.0 as isize));
                SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
            }
        }
        let dpi = {
            let d = unsafe { GetDpiForWindow(hwnd) };
            if d == 0 { (sys_scale * 96.0).round() as u32 } else { d }
        };
        let scale = dpi as f32 / 96.0;
        let width_dip = width_px as f32 / scale;
        let height_dip = height_px as f32 / scale;
        let surface = match gfx.as_ref() {
            Some(g) => match g.create_window_surface(hwnd, width_px as u32, height_px as u32) {
                Ok(s) => {
                    s.set_dpi(dpi as f32);
                    let effective_blur = if options.backdrop && options.backdrop_blur > 0 {
                        options.backdrop_blur.min(100)
                    } else {
                        0
                    };
                    let _ = s.set_backdrop_tuning(options.backdrop_opacity, effective_blur);
                    Some(s)
                }
                Err(e) => {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return Err(e);
                }
            },
            None => None,
        };
        let dwm = apply_dwm(hwnd, options.dark, options.backdrop, options.backdrop_blur);
        let inner = Box::new(WindowInner {
            hwnd,
            gfx,
            surface,
            handler,
            scale,
            width_dip,
            height_dip,
            drag_band: options.drag_band,
            drag_exclude_right: options.drag_exclude_right.max(0.0),
            min_width: options.min_width.max(0.0),
            min_height: options.min_height.max(0.0),
            resizable: options.resizable,
            no_activate: options.no_activate,
            destroyed: false,
            dwm,
            frames: 0,
            dark_pref: options.dark,
            backdrop_pref: options.backdrop && options.backdrop_blur > 0,
            backdrop_opacity_pref: options.backdrop_opacity.min(100),
            backdrop_blur_pref: if options.backdrop { options.backdrop_blur.min(100) } else { 0 },
            input: InputQueue::default(),
        });
        let inner = Box::into_raw(inner);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, inner as isize);
        }
        let host = Self { inner };
        unsafe { inner_ref(host.inner) }.update_region_fallback();
        if unsafe { inner_ref(host.inner) }.surface.is_some() {
            if let Err(e) = host.render_now() {
                drop(host);
                return Err(e);
            }
        }
        if options.visible {
            if let Err(e) = unsafe { inner_ref(host.inner) }.ensure_surface() {
                drop(host);
                return Err(e);
            }
            host.show();
        }
        Ok(host)
    }

    pub fn hwnd(&self) -> HWND {
        unsafe { inner_ref(self.inner) }.hwnd
    }

    /// 当前窗口是否为系统前台窗口（用于独立窗口在失焦时请求隐藏）。
    pub fn is_foreground(&self) -> bool {
        let hwnd = unsafe { inner_ref(self.inner) }.hwnd;
        unsafe { GetForegroundWindow() == hwnd }
    }

    pub fn dpi(&self) -> u32 {
        (unsafe { inner_ref(self.inner) }.scale * 96.0).round() as u32
    }

    pub fn scale(&self) -> f32 {
        unsafe { inner_ref(self.inner) }.scale
    }

    pub fn size_dip(&self) -> (f32, f32) {
        let inner = unsafe { inner_ref(self.inner) };
        (inner.width_dip, inner.height_dip)
    }

    pub fn size_px(&self) -> (u32, u32) {
        unsafe { inner_ref(self.inner) }
            .surface
            .as_ref()
            .map(|s| s.size_px())
            .unwrap_or((0, 0))
    }

    pub fn dwm(&self) -> DwmState {
        unsafe { inner_ref(self.inner) }.dwm
    }

    pub fn backdrop_applied(&self) -> bool {
        unsafe { inner_ref(self.inner) }.dwm.backdrop_applied
    }

    pub fn frame_count(&self) -> u64 {
        unsafe { inner_ref(self.inner) }.frames
    }

    pub fn show(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed || inner.ensure_surface().is_err() {
            return;
        }
        unsafe {
            let _ = ShowWindow(inner.hwnd, SW_SHOW);
        }
        force_foreground(inner.hwnd);
        self.request_repaint();
    }

    /// 显示但不抢焦点（用于置顶引导/预览等）。
    pub fn show_no_activate(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed || inner.ensure_surface().is_err() {
            return;
        }
        unsafe {
            let _ = ShowWindow(inner.hwnd, SW_SHOWNA);
        }
        self.request_repaint();
    }

    pub fn hide(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if !inner.destroyed {
            unsafe {
                let _ = ShowWindow(inner.hwnd, SW_HIDE);
            }
            // 隐藏常驻窗口不再持有 D3D/D2D/DComp 交换链与位图缓存：先通知界面释放缓存，
            // 再丢弃设备；下次显示时由 ensure_surface 按需重建，避免长期使用后内存不回收。
            inner.handler.on_hidden();
            inner.surface = None;
            inner.gfx = None;
        }
    }

    pub fn focus(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed {
            return;
        }
        force_foreground(inner.hwnd);
    }

    /// 当前窗口在屏幕上的物理像素矩形 `(x, y, w, h)`。
    pub fn bounds_px(&self) -> (i32, i32, i32, i32) {
        let inner = unsafe { inner_ref(self.inner) };
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(inner.hwnd, &mut rect) }.is_err() {
            return (0, 0, 0, 0);
        }
        (
            rect.left,
            rect.top,
            (rect.right - rect.left).max(0),
            (rect.bottom - rect.top).max(0),
        )
    }

    /// 以当前窗口中心为锚点，计算指定逻辑尺寸窗口的物理像素位置，并限制在虚拟屏幕内。
    pub fn centered_bounds_px(&self, width_dip: f32, height_dip: f32) -> (i32, i32, i32, i32) {
        let inner = unsafe { inner_ref(self.inner) };
        let scale = inner.scale.max(0.1);
        let w = (width_dip * scale).round().max(1.0) as i32;
        let h = (height_dip * scale).round().max(1.0) as i32;
        let (cx0, cy0, cw, ch) = self.bounds_px();
        let cx = cx0 + cw / 2;
        let cy = cy0 + ch / 2;
        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(w);
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(h);
        let x = (cx - w / 2).clamp(vx, vx + vw - w);
        let y = (cy - h / 2).clamp(vy, vy + vh - h);
        (x, y, w, h)
    }

    /// 设置窗口最小跟踪尺寸（DIP）；设为 0 可临时解除最小尺寸限制（例如接收模态收缩为紧凑小窗），
    /// 否则 `WM_GETMINMAXINFO` 会把 `SetWindowPos` 夹回设置页最小尺寸。
    pub fn set_min_size(&self, width_dip: f32, height_dip: f32) {
        let inner = unsafe { inner_ref(self.inner) };
        inner.min_width = width_dip.max(0.0);
        inner.min_height = height_dip.max(0.0);
    }

    /// 以物理像素设置窗口位置与尺寸（预览窗口按启动器位置动态摆放使用）。
    pub fn set_bounds_px(&self, x: i32, y: i32, w: i32, h: i32) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed || w <= 0 || h <= 0 {
            return;
        }
        let _ = unsafe { SetWindowPos(inner.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
        inner.width_dip = w as f32 / inner.scale.max(0.1);
        inner.height_dip = h as f32 / inner.scale.max(0.1);
        if let Some(surface) = inner.surface.as_mut() {
            let _ = surface.resize(w as u32, h as u32);
        }
        inner.update_region_fallback();
        self.request_repaint();
    }

    /// 切换深色偏好、背景开关、不透明度与模糊强度（0–100），立刻重应用 DWM 属性、
    /// 更新最底层背景模糊层并重绘。
    pub fn set_dwm(&self, dark: bool, backdrop: bool, opacity: u8, blur: u8) {
        let inner = unsafe { inner_ref(self.inner) };
        inner.dark_pref = dark;
        let blur = blur.min(100);
        inner.backdrop_pref = backdrop && blur > 0;
        inner.backdrop_opacity_pref = opacity.min(100);
        inner.backdrop_blur_pref = if backdrop { blur } else { 0 };
        inner.apply_dwm();
        self.request_repaint();
    }

    pub fn request_repaint(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed {
            return;
        }
        unsafe {
            let _ = InvalidateRect(inner.hwnd, None, false);
        }
    }

    /// 界面是否已请求关闭（关闭按钮/Esc）；消息循环据此结束并销毁窗口。
    pub fn should_close(&self) -> bool {
        unsafe { inner_ref(self.inner) }.handler.should_close()
    }

    /// 内容层是否在等待异步资源就绪（用于驱动窗口循环重绘）。
    pub fn wants_repaint(&self) -> bool {
        let inner = unsafe { inner_ref(self.inner) };
        !inner.destroyed && inner.handler.wants_repaint()
    }

    /// 立即绘制并提交一帧。
    pub fn render_now(&self) -> Result<()> {
        unsafe { inner_ref(self.inner) }.render_frame()
    }

    /// 处理当前线程所有待处理消息；遇到 `WM_QUIT` 或窗口已销毁返回 `false`。
    pub fn pump_messages(&self) -> bool {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return false;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        !unsafe { inner_ref(self.inner) }.destroyed
    }
}

impl Drop for WindowHost {
    fn drop(&mut self) {
        unsafe {
            if !self.inner.is_null() {
                let inner = &mut *self.inner;
                if !inner.destroyed {
                    let hwnd = inner.hwnd;
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                drop(Box::from_raw(self.inner));
                self.inner = std::ptr::null_mut();
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowInner;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let inner = &mut *ptr;
        match msg {
            WM_MOUSEACTIVATE => {
                if inner.no_activate {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DESTROY => {
                inner.destroyed = true;
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let _ = inner.render_frame();
                let _ = ValidateRect(hwnd, None);
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_SIZE => {
                let w = (lp.0 & 0xFFFF) as u32;
                let h = ((lp.0 >> 16) & 0xFFFF) as u32;
                if w > 0 && h > 0 {
                    inner.width_dip = w as f32 / inner.scale;
                    inner.height_dip = h as f32 / inner.scale;
                    if let Some(surface) = inner.surface.as_mut() {
                        let _ = surface.resize(w, h);
                    }
                    inner.handler.on_resize(inner.width_dip, inner.height_dip);
                    inner.update_region_fallback();
                    let _ = inner.render_frame();
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let dpi = ((wp.0 >> 16) & 0xFFFF) as u32;
                if dpi > 0 {
                    inner.scale = dpi as f32 / 96.0;
                    if let Some(surface) = inner.surface.as_mut() {
                        surface.set_dpi(dpi as f32);
                    }
                    if lp.0 != 0 {
                        let suggested = &*(lp.0 as *const RECT);
                        let sw = (suggested.right - suggested.left).max(1);
                        let sh = (suggested.bottom - suggested.top).max(1);
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            suggested.left,
                            suggested.top,
                            sw,
                            sh,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        if let Some(surface) = inner.surface.as_mut() {
                            let _ = surface.resize(sw as u32, sh as u32);
                        }
                        inner.width_dip = sw as f32 / inner.scale;
                        inner.height_dip = sh as f32 / inner.scale;
                        inner.update_region_fallback();
                    }
                    inner.handler.on_dpi_changed(inner.scale);
                    inner.handler.on_resize(inner.width_dip, inner.height_dip);
                    let _ = inner.render_frame();
                }
                LRESULT(0)
            }
            WM_NCCALCSIZE => {
                // `WS_POPUP | WS_THICKFRAME` 默认仍会保留约 7px 系统边框，导致客户区比窗口小一圈：
                // DComp 画面铺满整个窗口，而鼠标坐标以客户区原点为准会整体偏移、IME 光标也错位。
                // 返回 0 且不改 rgrc[0] 即把整个窗口矩形作为客户区，同时保留 WS_THICKFRAME 的
                // 缩放边框命中（WM_NCHITTEST 自行返回 HTLEFT/HTTOP 等）。
                if wp.0 != 0 {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            WM_NCHITTEST => {
                let mut pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let (w_dip, h_dip) = (inner.width_dip, inner.height_dip);
                let x = pt.x as f32 / inner.scale;
                let y = pt.y as f32 / inner.scale;
                if inner.resizable {
                    let border = 6.0f32;
                    let left = x < border;
                    let right = x > w_dip - border;
                    let top = y < border;
                    let bottom = y > h_dip - border;
                    let hit = match (left, right, top, bottom) {
                        (true, _, true, _) => HTTOPLEFT,
                        (_, true, true, _) => HTTOPRIGHT,
                        (true, _, _, true) => HTBOTTOMLEFT,
                        (_, true, _, true) => HTBOTTOMRIGHT,
                        (true, _, _, _) => HTLEFT,
                        (_, true, _, _) => HTRIGHT,
                        (_, _, true, _) => HTTOP,
                        (_, _, _, true) => HTBOTTOM,
                        _ => 0,
                    };
                    if hit != 0 {
                        return LRESULT(hit as isize);
                    }
                }
                if inner.drag_band > 0.0
                    && y < inner.drag_band
                    && x < w_dip - inner.drag_exclude_right
                {
                    return LRESULT(HTCAPTION as isize);
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_GETMINMAXINFO => {
                if lp.0 != 0 {
                    // 先让系统补齐默认最大化尺寸/位置，再覆盖最小跟踪尺寸。
                    DefWindowProcW(hwnd, msg, wp, lp);
                    let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                    if inner.min_width > 0.0 {
                        mmi.ptMinTrackSize.x = (inner.min_width * inner.scale).round().max(1.0) as i32;
                    }
                    if inner.min_height > 0.0 {
                        mmi.ptMinTrackSize.y = (inner.min_height * inner.scale).round().max(1.0) as i32;
                    }
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_GETDLGCODE => LRESULT((DLGC_WANTALLKEYS | DLGC_WANTCHARS | DLGC_WANTARROWS) as isize),
            WM_SETFOCUS => {
                inner.input.push(InputEvent::Focus(true));
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                inner.input.push(InputEvent::Focus(false));
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let hit = (lp.0 & 0xFFFF) as u32;
                if hit == HTCLIENT {
                    let id = match inner.handler.cursor() {
                        CursorKind::IBeam => IDC_IBEAM,
                        CursorKind::Hand => IDC_HAND,
                        CursorKind::ResizeHorizontal => IDC_SIZEWE,
                        CursorKind::SizeAll => IDC_SIZEALL,
                        CursorKind::Arrow => IDC_ARROW,
                    };
                    if let Ok(cur) = LoadCursorW(None, id) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MOUSEMOVE => {
                let (x, y) = client_dip(lp, inner.scale);
                inner.input.push(InputEvent::PointerMove { x, y });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if !inner.no_activate {
                    let _ = SetFocus(hwnd);
                }
                let (x, y) = client_dip(lp, inner.scale);
                inner.input.push(InputEvent::PointerDown {
                    button: PointerButton::Left,
                    x,
                    y,
                    modifiers: current_modifiers(),
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = client_dip(lp, inner.scale);
                inner.input.push(InputEvent::PointerUp {
                    button: PointerButton::Left,
                    x,
                    y,
                    modifiers: current_modifiers(),
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            // 右键按下/抬起只作为输入事件转发，不弹系统窗口菜单（由界面按条目自行弹出）。
            WM_RBUTTONDOWN => {
                if !inner.no_activate {
                    let _ = SetFocus(hwnd);
                }
                let (x, y) = client_dip(lp, inner.scale);
                inner.input.push(InputEvent::PointerDown {
                    button: PointerButton::Right,
                    x,
                    y,
                    modifiers: current_modifiers(),
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let (x, y) = client_dip(lp, inner.scale);
                inner.input.push(InputEvent::PointerUp {
                    button: PointerButton::Right,
                    x,
                    y,
                    modifiers: current_modifiers(),
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let units = ((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                let x = pt.x as f32 / inner.scale;
                let y = pt.y as f32 / inner.scale;
                inner.input.push(InputEvent::Wheel {
                    delta: units * 48.0,
                    x,
                    y,
                    modifiers: current_modifiers(),
                });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp.0 as u32;
                // 修饰键单独按住时的系统自动重复事件丢弃：否则录制「连按 3 次修饰键」手势时
                // 一次长按会被误判为连续多次按键；普通字符/导航键的自动重复保持原样。
                let is_repeat = (lp.0 as u32 & (1 << 30)) != 0;
                if is_repeat
                    && matches!(
                        vk,
                        0x10 | 0x11 | 0x12 | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5
                    )
                {
                    return LRESULT(0);
                }
                // 按住 Alt 的任何按键（如 Alt+F1 录制快捷键）由系统投递 WM_SYSKEYDOWN 而非
                // WM_KEYDOWN；除 Alt+F4 保留关闭窗口语义外，与普通按键一样作为 KeyDown 消费。
                if msg == WM_SYSKEYDOWN && vk == VK_F4.0 as u32 && current_modifiers().alt {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                inner.input.push(InputEvent::KeyDown { vk, modifiers: current_modifiers() });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_CHAR => {
                inner.input.push(InputEvent::Char { ch: wp.0 as u16 });
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_IME_SETCONTEXT => {
                // 隐藏系统默认组合窗（组合串由编辑器内联绘制），候选窗口保留。
                let masked = lp.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize);
                DefWindowProcW(hwnd, msg, wp, LPARAM(masked))
            }
            WM_IME_STARTCOMPOSITION => {
                inner.input.push(InputEvent::ImeStart);
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_IME_COMPOSITION => {
                handle_ime_composition(hwnd, inner, lp.0 as u32);
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_IME_ENDCOMPOSITION => {
                inner.input.push(InputEvent::ImeEnd);
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            _ => {
                if let Some(result) = inner.handler.on_message(hwnd, msg, wp, lp) {
                    return result;
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
        }
    }
}

/// 客户区像素坐标（LPARAM 低/高 16 位有符号）→ 逻辑 DIP。
fn client_dip(lp: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let s = if scale > 0.0 { scale } else { 1.0 };
    (x / s, y / s)
}

fn current_modifiers() -> Modifiers {
    unsafe {
        Modifiers {
            ctrl: GetKeyState(VK_CONTROL.0 as i32) < 0,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: GetKeyState(VK_MENU.0 as i32) < 0,
        }
    }
}

fn read_ime_string(himc: windows::Win32::UI::Input::Ime::HIMC, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let bytes = ImmGetCompositionStringW(himc, kind, None, 0);
        if bytes <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let got = ImmGetCompositionStringW(himc, kind, Some(buf.as_mut_ptr() as *mut c_void), bytes as u32);
        if got <= 0 {
            return String::new();
        }
        buf.truncate(got as usize / 2);
        String::from_utf16_lossy(&buf)
    }
}

/// 读取 IMM32 组合串/提交串并转为输入事件；组合期间把候选窗定位到文本光标处。
unsafe fn handle_ime_composition(hwnd: HWND, inner: &mut WindowInner, flags: u32) {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return;
        }
        let mut committed = false;
        if flags & GCS_RESULTSTR.0 != 0 {
            let result = read_ime_string(himc, GCS_RESULTSTR);
            inner.input.push(InputEvent::ImeCommit { text: result });
            committed = true;
        }
        if !committed && flags & GCS_COMPSTR.0 != 0 {
            let comp = read_ime_string(himc, GCS_COMPSTR);
            if comp.is_empty() {
                inner.input.push(InputEvent::ImeEnd);
            } else {
                let cp = ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0);
                let cursor = if cp >= 0 { cp as usize } else { comp.encode_utf16().count() };
                inner.input.push(InputEvent::ImeCompose { text: comp, cursor });
                if let Some((cx, cy)) = inner.handler.ime_caret() {
                    let cf = COMPOSITIONFORM {
                        dwStyle: CFS_POINT,
                        ptCurrentPos: POINT {
                            x: (cx * inner.scale).round() as i32,
                            y: (cy * inner.scale).round() as i32,
                        },
                        rcArea: RECT::default(),
                    };
                    let _ = ImmSetCompositionWindow(himc, &cf);
                }
            }
        }
        let _ = ImmReleaseContext(hwnd, himc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_backdrop_is_disabled_at_every_blur_value_to_avoid_opacity_cliff() {
        for blur in [0u8, 1, 20, 39, 40, 60, 100, 150] {
            assert_eq!(backdrop_type_value_for_blur(blur), DWMSBT_NONE.0);
        }
    }

    struct NoopHandler;

    impl WindowHandler for NoopHandler {
        fn paint(&mut self, _canvas: &mut Canvas<'_>, _input: &FrameInput) {}
    }

    #[test]
    fn hidden_auto_host_defers_graphics_device_until_surface_is_created() {
        let options = WindowOptions {
            title: "Craftools · 延迟设备测试".to_string(),
            visible: false,
            ..Default::default()
        };
        let host = WindowHost::new_auto(options, Box::new(NoopHandler)).expect("创建隐藏宿主");
        assert_eq!(host.size_px(), (0, 0), "隐藏宿主不应提前创建设备与呈现目标");
        assert_eq!(host.frame_count(), 0);
        unsafe { inner_ref(host.inner) }
            .ensure_surface()
            .expect("首次显示前创建设备与呈现目标");
        assert!(host.size_px().0 > 0 && host.size_px().1 > 0);
        host.hide();
        assert_eq!(host.size_px(), (0, 0), "隐藏后应释放呈现目标");
        assert!(unsafe { inner_ref(host.inner) }.gfx.is_none(), "隐藏后应释放 D3D/D2D 设备");
        unsafe { inner_ref(host.inner) }
            .ensure_surface()
            .expect("再次显示时重建图形设备");
        assert!(host.size_px().0 > 0 && host.size_px().1 > 0);
    }

    #[test]
    fn backdrop_layer_opacity_follows_opacity_and_blur_preferences() {
        let options = WindowOptions {
            title: "Craftools · 背景层测试".to_string(),
            visible: false,
            backdrop: true,
            backdrop_opacity: 50,
            backdrop_blur: 60,
            ..Default::default()
        };
        let host = WindowHost::new_auto(options, Box::new(NoopHandler)).expect("创建隐藏宿主");
        unsafe { inner_ref(host.inner) }.ensure_surface().expect("创建设备与呈现目标");
        let layer_opacity = |host: &WindowHost| -> f32 {
            let inner = unsafe { inner_ref(host.inner) };
            inner
                .surface
                .as_ref()
                .expect("呈现目标应存在")
                .backdrop_layer_opacity()
                .expect("读取底层模糊层不透明度")
        };
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(
            approx(layer_opacity(&host), crate::palette::backdrop_layer_opacity(50, 60)),
            "初始背景模糊层应使用窗口选项中的不透明度与模糊偏好"
        );
        host.set_dwm(true, true, 0, 60);
        assert!(
            approx(layer_opacity(&host), crate::palette::backdrop_layer_opacity(0, 60)),
            "不透明度偏好应作用于最底层背景模糊层"
        );
        host.set_dwm(true, true, 100, 100);
        assert!(approx(layer_opacity(&host), 1.0), "100% 模糊应完全显影底层模糊层");
        host.set_dwm(true, true, 100, 0);
        assert_eq!(layer_opacity(&host), 0.0, "模糊 0% 应完全隐藏底层模糊层");
        host.set_dwm(true, false, 100, 100);
        assert_eq!(layer_opacity(&host), 0.0, "关闭背景开关后底层模糊层应隐藏");
    }

    #[test]
    fn compact_bounds_require_clearing_min_track_size_first() {
        let options = WindowOptions {
            title: "Craftools · 最小尺寸测试".to_string(),
            width: 980.0,
            height: 680.0,
            visible: false,
            resizable: true,
            min_width: 760.0,
            min_height: 520.0,
            ..Default::default()
        };
        let host = WindowHost::new_auto(options, Box::new(NoopHandler)).expect("创建隐藏宿主");
        host.set_bounds_px(100, 100, 640, 289);
        let _ = host.pump_messages();
        let clamped = host.bounds_px();
        assert!(
            clamped.2 >= 760 && clamped.3 >= 520,
            "最小跟踪尺寸应把 SetWindowPos 夹回设置页最小尺寸，实际 {}x{}",
            clamped.2,
            clamped.3
        );
        host.set_min_size(0.0, 0.0);
        host.set_bounds_px(100, 100, 640, 289);
        let _ = host.pump_messages();
        let compact = host.bounds_px();
        assert_eq!((compact.2, compact.3), (640, 289), "解除最小尺寸后应能收缩为紧凑模态");
        host.set_min_size(760.0, 520.0);
        host.set_bounds_px(100, 100, 640, 289);
        let _ = host.pump_messages();
        let restored = host.bounds_px();
        assert!(restored.2 >= 760 && restored.3 >= 520, "恢复最小尺寸后应再次限制");
    }
}
