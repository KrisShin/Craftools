//! 无边框透明窗口宿主：D3D11/D2D + DirectComposition 呈现、DWM 亚克力与 Win10 圆角降级、
//! 每显示器 DPI v2 与窗口消息调度。
//!
//! 设计取舍：
//! - 窗口以 `WS_POPUP` + `WS_EX_NOREDIRECTIONBITMAP` 创建，内容全部由 DComp visual 合成；
//!   隐藏创建、初始化完设备与用户数据后再显示，避免首帧 `WM_PAINT` 访问未就绪状态（原型探针
//!   曾在此处因空指针崩溃）。
//! - `WindowHandler` 只暴露 DIP 坐标的 `paint` 与可选消息拦截；窗口生命周期、DPI、命中测试
//!   与呈现同步全部由宿主负责，后续控件层直接复用。
//! - DWM 系统背景材质仅在「深色 + 请求亚克力」且 `DwmSetWindowAttribute` 成功时启用
//!   （`DWMSBT_TRANSIENTWINDOW`，与现有 `winutil::apply_glass_backdrop` 同口径）；Win10 1809–21H2
//!   不支持该属性时会自动失败，此时仅保留逐像素透明 + 主题玻璃底板，并在 DWM 圆角属性不可用时
//!   退回 `SetWindowRgn` 圆角区域，保证旧系统仍有圆角观感。
//! - 回调通过 `GWLP_USERDATA` 取回 `WindowInner`；`CreateWindowExW` 期间以及销毁后指针为空时
//!   一律转交 `DefWindowProcW`。

use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Once;

use anyhow::{Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, InvalidateRect, ScreenToClient, SetWindowRgn, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowLongPtrW,
    GetWindowRect, GetSystemMetrics, LoadCursorW, PeekMessageW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT,
    HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, MSG, PM_REMOVE, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNA, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_NCHITTEST, WM_PAINT, WM_QUIT, WM_SIZE, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_THICKFRAME,
};

use crate::gfx::{Canvas, GfxDevice, WindowSurface};

/// 窗口宿主 DWM 属性应用结果，用于诊断与降级验证。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DwmState {
    /// 系统亚克力背景材质（`DWMSBT_TRANSIENTWINDOW`）是否生效。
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
    /// 请求系统亚克力（仅深色且系统支持时生效）。
    pub backdrop: bool,
    pub no_activate: bool,
    pub tool_window: bool,
    pub resizable: bool,
    /// 顶部可拖拽标题带高度（DIP）；0 关闭。
    pub drag_band: f32,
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
            no_activate: false,
            tool_window: false,
            resizable: false,
            drag_band: 48.0,
        }
    }
}

/// 窗口内容回调：绘制在 UI 线程完成，`paint` 中坐标为 DIP。
pub trait WindowHandler {
    fn paint(&mut self, canvas: &mut Canvas<'_>);
    /// 拦截宿主未处理的消息；返回 `Some` 表示已处理。
    fn on_message(&mut self, _hwnd: HWND, _msg: u32, _wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        None
    }
    fn on_resize(&mut self, _width_dip: f32, _height_dip: f32) {}
    fn on_dpi_changed(&mut self, _scale: f32) {}
}

/// 通过裸指针访问窗口状态：窗口对象仅在 UI 线程创建与使用，`wnd_proc` 也经由
/// `GWLP_USERDATA` 取得同一指针，因此调用方必须保证不持有跨越消息派发的 `&mut` 借用。
unsafe fn inner_ref<'a>(ptr: *mut WindowInner) -> &'a mut WindowInner {
    &mut *ptr
}

struct WindowInner {
    hwnd: HWND,
    gfx: Rc<GfxDevice>,
    surface: WindowSurface,
    handler: Box<dyn WindowHandler>,
    scale: f32,
    width_dip: f32,
    height_dip: f32,
    drag_band: f32,
    resizable: bool,
    destroyed: bool,
    dwm: DwmState,
    frames: u64,
    dark_pref: bool,
    backdrop_pref: bool,
}

impl WindowInner {
    fn render_frame(&mut self) -> Result<()> {
        if self.destroyed {
            return Ok(());
        }
        let (w_px, h_px) = self.surface.size_px();
        if w_px == 0 || h_px == 0 {
            return Ok(());
        }
        unsafe {
            self.surface.context().BeginDraw();
            self.surface.context().Clear(Some(&crate::color::Color::TRANSPARENT.to_d2d_premultiplied()));
        }
        {
            let mut canvas = Canvas {
                device: &self.gfx,
                rt: self.surface.render_target(),
                width: self.width_dip,
                height: self.height_dip,
                dpi: self.scale,
            };
            self.handler.paint(&mut canvas);
        }
        unsafe { self.surface.context().EndDraw(None, None) }.context("窗口 EndDraw 失败")?;
        self.surface.present()?;
        self.frames += 1;
        Ok(())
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
        self.dwm = apply_dwm(self.hwnd, dark, want_backdrop);
        self.update_region_fallback();
    }
}

fn apply_dwm(hwnd: HWND, dark: bool, want_backdrop: bool) -> DwmState {
    unsafe fn set_i32(hwnd: HWND, attr: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE, value: i32) -> bool {
        DwmSetWindowAttribute(
            hwnd,
            attr,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
    let backdrop_value = if want_backdrop && dark {
        DWMSBT_TRANSIENTWINDOW.0
    } else {
        DWMSBT_NONE.0
    };
    let backdrop_applied = unsafe { set_i32(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop_value) };
    let dark_applied = unsafe { set_i32(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, if dark { 1 } else { 0 }) };
    let corner_applied = unsafe { set_i32(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0) };
    DwmState {
        backdrop_applied,
        dark_applied,
        corner_applied,
        region_fallback: !corner_applied,
    }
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

/// 原生窗口宿主；持有窗口句柄、共享设备引用、呈现目标与用户回调。
pub struct WindowHost {
    inner: *mut WindowInner,
}

impl WindowHost {
    pub fn new(gfx: Rc<GfxDevice>, options: WindowOptions, handler: Box<dyn WindowHandler>) -> Result<Self> {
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
        let title: Vec<u16> = options.title.encode_utf16().chain(std::iter::once(0)).collect();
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
        let dpi = {
            let d = unsafe { GetDpiForWindow(hwnd) };
            if d == 0 { (sys_scale * 96.0).round() as u32 } else { d }
        };
        let scale = dpi as f32 / 96.0;
        let width_dip = width_px as f32 / scale;
        let height_dip = height_px as f32 / scale;
        let surface = match gfx.create_window_surface(hwnd, width_px as u32, height_px as u32) {
            Ok(s) => s,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        surface.set_dpi(dpi as f32);
        let dwm = apply_dwm(hwnd, options.dark, options.backdrop);
        let inner = Box::new(WindowInner {
            hwnd,
            gfx,
            surface,
            handler,
            scale,
            width_dip,
            height_dip,
            drag_band: options.drag_band,
            resizable: options.resizable,
            destroyed: false,
            dwm,
            frames: 0,
            dark_pref: options.dark,
            backdrop_pref: options.backdrop,
        });
        let inner = Box::into_raw(inner);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, inner as isize);
        }
        let host = Self { inner };
        unsafe { inner_ref(host.inner) }.update_region_fallback();
        if let Err(e) = host.render_now() {
            drop(host);
            return Err(e);
        }
        if options.visible {
            host.show();
        }
        Ok(host)
    }

    pub fn hwnd(&self) -> HWND {
        unsafe { inner_ref(self.inner) }.hwnd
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
        unsafe { inner_ref(self.inner) }.surface.size_px()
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
        if inner.destroyed {
            return;
        }
        unsafe {
            let _ = ShowWindow(inner.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(inner.hwnd);
            let _ = SetFocus(inner.hwnd);
        }
        self.request_repaint();
    }

    /// 显示但不抢焦点（用于置顶引导/预览等）。
    pub fn show_no_activate(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed {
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
        }
    }

    pub fn focus(&self) {
        let inner = unsafe { inner_ref(self.inner) };
        if inner.destroyed {
            return;
        }
        unsafe {
            let _ = SetForegroundWindow(inner.hwnd);
            let _ = SetFocus(inner.hwnd);
        }
    }

    /// 切换深色偏好与亚克力请求，立刻重应用 DWM 属性并重绘。
    pub fn set_dwm(&self, dark: bool, backdrop: bool) {
        let inner = unsafe { inner_ref(self.inner) };
        inner.dark_pref = dark;
        inner.backdrop_pref = backdrop;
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
                if w > 0 && h > 0 && inner.surface.resize(w, h).is_ok() {
                    inner.width_dip = w as f32 / inner.scale;
                    inner.height_dip = h as f32 / inner.scale;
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
                    inner.surface.set_dpi(dpi as f32);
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
                        let _ = inner.surface.resize(sw as u32, sh as u32);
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
                if inner.drag_band > 0.0 && y < inner.drag_band {
                    return LRESULT(HTCAPTION as isize);
                }
                LRESULT(HTCLIENT as isize)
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
