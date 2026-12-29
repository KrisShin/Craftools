//! 置顶贴图窗口：显示剪贴板/合成图像，可拖动、滚轮缩放、右键菜单、Esc/双击关闭。

use std::ptr;

use anyhow::{anyhow, bail, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, SetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_C, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::bgra::ImageBuf;
use crate::clipboard;
use crate::gdi::{self, Dib, MemDc};
use crate::paint::{Canvas, Rgba};
use crate::save;
use crate::wutil;

const PIN_CLASS: &str = "CraftoolsPinWindowWnd";
const PIN_TITLE: &str = "Craftools 贴图";
const ZOOM_MIN: f64 = 0.25;
const ZOOM_MAX: f64 = 4.0;

/// 读取剪贴板图片（同步解析，失败立即返回 Err）并在独立线程创建置顶贴图窗口。
pub fn pin_image_from_clipboard() -> Result<()> {
    wutil::ensure_dpi_aware();
    let img = clipboard::read_image_from_clipboard()?;
    spawn_pin_window(img)
}

/// 启动一个独立的贴图窗口线程并立即返回（初始位置以光标居中，用于剪贴板贴图）。
pub fn spawn_pin_window(img: ImageBuf) -> Result<()> {
    spawn_pin_window_with_origin(img, None)
}

/// 在指定屏幕坐标（左上角）创建贴图窗口，用于截图选区原位贴图，不跟随鼠标位置。
pub fn spawn_pin_window_at(img: ImageBuf, origin: (i32, i32)) -> Result<()> {
    spawn_pin_window_with_origin(img, Some(origin))
}

fn spawn_pin_window_with_origin(mut img: ImageBuf, origin: Option<(i32, i32)>) -> Result<()> {
    if img.width == 0 || img.height == 0 {
        bail!("图片为空");
    }
    if img.width > 16384 || img.height > 16384 {
        bail!("图片过大: {}x{}", img.width, img.height);
    }
    if img.has_transparency() {
        // GDI 不做逐像素 alpha 合成，透明图先混合到白底再显示/复制。
        img.flatten_on_white();
    }
    std::thread::Builder::new()
        .name("craftools-capture-pin".to_string())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_pin(img, origin)));
            if r.is_err() {
                eprintln!("[craftools-capture] 贴图窗口线程异常退出");
            }
        })
        .map_err(|e| anyhow!("无法创建贴图线程: {e}"))?;
    Ok(())
}

/// 用原始 BGRA 像素创建贴图窗口（`bgra.len()` 必须等于 `width * height * 4`）。
pub fn pin_image_bytes(bgra: &[u8], width: u32, height: u32) -> Result<()> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("图片尺寸溢出"))?;
    if bgra.len() != expected {
        bail!("像素数据长度不匹配: 期望 {expected}，实际 {}", bgra.len());
    }
    let img = ImageBuf::from_bgra(bgra.to_vec(), width, height)?;
    spawn_pin_window(img)
}

fn monitor_work_area(x: i32, y: i32) -> RECT {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() {
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                rcMonitor: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                rcWork: RECT { left: 0, top: 0, right: 0, bottom: 0 },
                dwFlags: 0,
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                return mi.rcWork;
            }
        }
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left: vx,
            top: vy,
            right: vx + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: vy + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

struct Pin {
    hwnd: HWND,
    img: ImageBuf,
    zoom: f64,
    win_x: i32,
    win_y: i32,
    win_w: i32,
    win_h: i32,
    // 字段声明顺序即 Drop 顺序：先 DC 后 DIB。
    src_dc: MemDc,
    src_dib: Dib,
    dst_dc: MemDc,
    dst_dib: Dib,
    old_src_obj: HGDIOBJ,
    old_dst_obj: HGDIOBJ,
    dragging: bool,
    drag_dx: i32,
    drag_dy: i32,
    cursor_arrow: HCURSOR,
    cursor_move: HCURSOR,
}

impl Drop for Pin {
    fn drop(&mut self) {
        unsafe {
            gdi::restore_object(self.dst_dc.0, self.old_dst_obj);
            gdi::restore_object(self.src_dc.0, self.old_src_obj);
        }
    }
}

impl Pin {
    #[allow(clippy::too_many_arguments)]
    fn new(
        hwnd: HWND,
        img: ImageBuf,
        zoom: f64,
        win_x: i32,
        win_y: i32,
        win_w: i32,
        win_h: i32,
        cursor_arrow: HCURSOR,
        cursor_move: HCURSOR,
    ) -> Option<Pin> {
        unsafe {
            // 局部变量按声明逆序释放：DIB 先声明、DC 后声明，确保 DC 先释放。
            let mut src_dib = Dib::new(img.width as i32, img.height as i32)?;
            let src_dc = MemDc::new()?;
            src_dib.as_mut_slice().copy_from_slice(&img.data);
            let old_src_obj = gdi::select_object(src_dc.0, HGDIOBJ(src_dib.bmp.0))?;

            let dst_dib = Dib::new(win_w, win_h)?;
            let dst_dc = MemDc::new()?;
            let old_dst_obj = gdi::select_object(dst_dc.0, HGDIOBJ(dst_dib.bmp.0))?;

            let mut pin = Pin {
                hwnd,
                img,
                zoom,
                win_x,
                win_y,
                win_w,
                win_h,
                src_dc,
                src_dib,
                dst_dc,
                dst_dib,
                old_src_obj,
                old_dst_obj,
                dragging: false,
                drag_dx: 0,
                drag_dy: 0,
                cursor_arrow,
                cursor_move,
            };
            pin.render_scaled();
            Some(pin)
        }
    }

    /// 把原图缩放到 dst DIBSection（HALFTONE 双线性近似），并绘制统一的液态玻璃边缘。
    fn render_scaled(&mut self) {
        unsafe {
            let _ = SetStretchBltMode(self.dst_dc.0, HALFTONE);
            let _ = SetBrushOrgEx(self.dst_dc.0, 0, 0, None);
            let _ = StretchBlt(
                self.dst_dc.0,
                0,
                0,
                self.dst_dib.width,
                self.dst_dib.height,
                self.src_dc.0,
                0,
                0,
                self.src_dib.width,
                self.src_dib.height,
                SRCCOPY,
            );
            // 液态玻璃边缘：与主界面/截图工具条一致，左上受光高光、右下冷色折射细边；
            // 只覆盖最外 1~2px，不干扰图片主体内容。
            let w = self.dst_dib.width;
            let h = self.dst_dib.height;
            if w >= 4 && h >= 4 {
                paint_pin_chrome(self.dst_dib.as_mut_slice(), w, h);
            }
            let _ = GdiFlush();
        }
    }

    /// 改变显示尺寸并重新缩放。
    fn resize_surface(&mut self, new_w: i32, new_h: i32) -> bool {
        if new_w == self.win_w && new_h == self.win_h {
            return true;
        }
        let Some(new_dib) = Dib::new(new_w, new_h) else {
            return false;
        };
        let Some(new_dc) = MemDc::new() else {
            return false;
        };
        let Some(new_old_obj) = gdi::select_object(new_dc.0, HGDIOBJ(new_dib.bmp.0)) else {
            return false;
        };
        // 先从旧 DC 恢复原对象，再替换 DC/DIB，避免旧 DIB 仍被选中而无法释放。
        unsafe { gdi::restore_object(self.dst_dc.0, self.old_dst_obj) };
        self.dst_dc = new_dc;
        self.dst_dib = new_dib;
        self.old_dst_obj = new_old_obj;
        self.win_w = new_w;
        self.win_h = new_h;
        self.render_scaled();
        true
    }

    fn paint(&mut self, hwnd: HWND) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                let _ = BitBlt(hdc, 0, 0, self.win_w, self.win_h, self.dst_dc.0, 0, 0, SRCCOPY);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn on_lbutton_down(&mut self) {
        let (cx, cy) = wutil::cursor_pos();
        self.drag_dx = cx - self.win_x;
        self.drag_dy = cy - self.win_y;
        self.dragging = true;
        unsafe {
            SetCapture(self.hwnd);
            let _ = SetFocus(self.hwnd);
        }
    }

    fn on_mouse_move(&mut self) {
        if !self.dragging {
            return;
        }
        let (cx, cy) = wutil::cursor_pos();
        let nx = cx - self.drag_dx;
        let ny = cy - self.drag_dy;
        if nx == self.win_x && ny == self.win_y {
            return;
        }
        self.win_x = nx;
        self.win_y = ny;
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND::default(), nx, ny, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn on_lbutton_up(&mut self) {
        if self.dragging {
            self.dragging = false;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn on_mouse_wheel(&mut self, wparam: WPARAM, lparam: LPARAM) {
        let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
        if delta == 0 {
            return;
        }
        let steps = delta as f64 / 120.0;
        // 按图片尺寸限制最大缩放，避免放大时尝试分配超大 DIB。
        let max_zoom = (16384.0 / self.img.width.max(self.img.height) as f64).clamp(ZOOM_MIN, ZOOM_MAX);
        let new_zoom = (self.zoom * 1.1f64.powf(steps)).clamp(ZOOM_MIN, max_zoom);
        if (new_zoom - self.zoom).abs() < 1e-9 {
            return;
        }
        let (cx, cy) = wutil::lparam_xy(lparam);
        let new_w = ((self.img.width as f64 * new_zoom).round() as i32).max(1);
        let new_h = ((self.img.height as f64 * new_zoom).round() as i32).max(1);
        // 以光标为中心缩放：保持光标下的图像点不动。
        let rel_x = (cx - self.win_x) as f64 / self.win_w.max(1) as f64;
        let rel_y = (cy - self.win_y) as f64 / self.win_h.max(1) as f64;
        let new_x = cx - (rel_x * new_w as f64).round() as i32;
        let new_y = cy - (rel_y * new_h as f64).round() as i32;
        if !self.resize_surface(new_w, new_h) {
            return;
        }
        self.zoom = new_zoom;
        self.win_x = new_x;
        self.win_y = new_y;
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND::default(), new_x, new_y, new_w, new_h, SWP_NOZORDER | SWP_NOACTIVATE);
            let _ = InvalidateRect(self.hwnd, None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }

    fn on_key_down(&mut self, vk: u16) {
        if vk == VK_ESCAPE.0 {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            return;
        }
        if vk == VK_C.0 && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
            self.copy_to_clipboard();
        }
    }

    fn copy_to_clipboard(&self) {
        let _ = clipboard::copy_image_to_clipboard(self.hwnd, &self.img);
    }

    fn save_to_file(&self) {
        if let Err(e) = save::save_pin_png(&self.img) {
            let caption = wutil::wide(&craftools_core::i18n::translate("Craftools 贴图"));
            let text = wutil::wide(&craftools_core::i18n::translate(&format!("保存 PNG 失败: {e}")));
            unsafe {
                let _ = MessageBoxW(
                    self.hwnd,
                    PCWSTR(text.as_ptr()),
                    PCWSTR(caption.as_ptr()),
                    MB_OK | MB_ICONERROR | MB_TOPMOST,
                );
            }
        }
    }

    fn show_context_menu(&mut self) {
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        let item_copy = wutil::wide(&craftools_core::i18n::translate("复制"));
        let item_save = wutil::wide(&craftools_core::i18n::translate("保存 PNG…"));
        let item_close = wutil::wide(&craftools_core::i18n::translate("关闭"));
        let (cx, cy) = wutil::cursor_pos();
        let cmd = unsafe {
            let _ = AppendMenuW(menu, MF_STRING, 1, PCWSTR(item_copy.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, 2, PCWSTR(item_save.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(item_close.as_ptr()));
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_NONOTIFY,
                cx,
                cy,
                0,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            cmd.0
        };
        match cmd {
            1 => self.copy_to_clipboard(),
            2 => self.save_to_file(),
            3 => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }

    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                self.paint(hwnd);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.on_lbutton_down();
                Some(LRESULT(0))
            }
            WM_LBUTTONDBLCLK => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                self.on_mouse_move();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                self.on_lbutton_up();
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                self.dragging = false;
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                self.on_mouse_wheel(wparam, lparam);
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                self.on_key_down(wparam.0 as u16);
                Some(LRESULT(0))
            }
            WM_SIZE => {
                apply_pin_region(hwnd);
                Some(LRESULT(0))
            }
            WM_RBUTTONUP => {
                self.show_context_menu();
                Some(LRESULT(0))
            }
            WM_SETCURSOR => {
                let hit = (lparam.0 as u64 & 0xFFFF) as u32;
                if hit == HTCLIENT {
                    let cur = if self.dragging { self.cursor_move } else { self.cursor_arrow };
                    if !cur.0.is_null() {
                        unsafe {
                            SetCursor(cur);
                            return Some(LRESULT(1));
                        }
                    }
                }
                None
            }
            WM_CLOSE => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Some(LRESULT(0))
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

unsafe extern "system" fn pin_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Pin;
        if !ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Pin;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let pin = &mut *ptr;
        pin.handle(hwnd, msg, wparam, lparam)
    }));
    match result {
        Ok(Some(v)) => v,
        Ok(None) | Err(_) => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 在贴图 DIB 缓冲最外圈绘制液态玻璃边缘：方向性受光（左上亮、右下冷色折射），
/// 与主界面 `craftools-app::glass` 及截图浮层的玻璃语言保持一致。
fn paint_pin_chrome(data: &mut [u8], w: i32, h: i32) {
    if w < 4 || h < 4 {
        return;
    }
    let mut c = Canvas::new(data, w, h);
    let radius = 10.0f32.min(w as f32 * 0.5).min(h as f32 * 0.5);
    c.stroke_rounded_rect(
        crate::Rect { x: 0, y: 0, w, h },
        radius,
        1.4,
        Rgba::new(255, 255, 255, 58),
    );
    c.fill_rounded_rect_gradient(
        crate::Rect { x: 1, y: 1, w: w - 2, h: 1 },
        0.5,
        Rgba::new(255, 255, 255, 116),
        Rgba::new(255, 255, 255, 22),
        false,
    );
    c.fill_rounded_rect_gradient(
        crate::Rect { x: 1, y: 1, w: 1, h: h - 2 },
        0.5,
        Rgba::new(255, 255, 255, 96),
        Rgba::new(255, 255, 255, 14),
        true,
    );
    c.fill_rect(
        crate::Rect { x: 1, y: h - 2, w: w - 2, h: 1 },
        Rgba::new(150, 180, 225, 42),
    );
    c.fill_rect(
        crate::Rect { x: w - 2, y: 1, w: 1, h: h - 2 },
        Rgba::new(150, 180, 225, 42),
    );
}

/// 给贴图窗口设置圆角区域，与主窗口（16px）及工具条/悬浮层圆角语言保持一致。
/// 圆角在缩放后由 WM_SIZE 重新应用；Win10/Win11 均可用，不依赖 DWM 圆角偏好。
fn apply_pin_region(hwnd: HWND) {
    unsafe {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 2 || h <= 2 {
            return;
        }
        let radius = 10.min(w / 2).min(h / 2);
        let hrgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius * 2, radius * 2);
        if hrgn.0.is_null() {
            return;
        }
        if SetWindowRgn(hwnd, hrgn, true) == 0 {
            let _ = DeleteObject(HGDIOBJ(hrgn.0));
        }
    }
}

/// 计算贴图窗口的初始位置、尺寸与缩放。
/// `origin = Some((x, y))` 时左上角对齐该屏幕坐标（截图原位贴图），超出工作区时夹回工作区；
/// `origin = None` 时以光标为中心放置（剪贴板贴图）。
/// 两种方式都按目标显示器工作区 80% 等比缩小超大图像，缩放后保持锚点不变。
fn initial_pin_layout(
    img_w: i32,
    img_h: i32,
    cursor: (i32, i32),
    origin: Option<(i32, i32)>,
    work: RECT,
) -> (i32, i32, i32, i32, f64) {
    let work_w = (work.right - work.left).max(1) as f64;
    let work_h = (work.bottom - work.top).max(1) as f64;
    let fit = ((work_w * 0.8) / img_w as f64)
        .min((work_h * 0.8) / img_h as f64)
        .min(1.0);
    let zoom = fit.max(0.01);
    let win_w = ((img_w as f64 * zoom).round() as i32).max(1);
    let win_h = ((img_h as f64 * zoom).round() as i32).max(1);
    let (anchor_x, anchor_y) = origin.unwrap_or(cursor);
    let (raw_x, raw_y) = if origin.is_some() {
        (anchor_x, anchor_y)
    } else {
        (anchor_x - win_w / 2, anchor_y - win_h / 2)
    };
    let win_x = raw_x.clamp(work.left, (work.right - win_w).max(work.left));
    let win_y = raw_y.clamp(work.top, (work.bottom - win_h).max(work.top));
    (win_x, win_y, win_w, win_h, zoom)
}

fn run_pin(img: ImageBuf, origin: Option<(i32, i32)>) {
    wutil::ensure_dpi_aware();
    unsafe {
        // 初始尺寸：原始尺寸；若超过目标显示器工作区的 80% 则等比缩小。
        // 截图贴图按选区原位左上角对齐，剪贴板贴图以光标为中心。
        let cursor = wutil::cursor_pos();
        let (anchor_x, anchor_y) = origin.unwrap_or(cursor);
        let work = monitor_work_area(anchor_x, anchor_y);
        let (win_x, win_y, win_w, win_h, zoom) =
            initial_pin_layout(img.width as i32, img.height as i32, cursor, origin, work);

        let hinstance = wutil::module_instance();
        let class_name = wutil::wide(PIN_CLASS);
        let title = wutil::wide(&craftools_core::i18n::translate(PIN_TITLE));
        let cursor_arrow = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_ARROW).unwrap_or(HCURSOR(ptr::null_mut()));
        let cursor_move = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_SIZEALL).unwrap_or(cursor_arrow);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(CS_DBLCLKS.0 | CS_HREDRAW.0 | CS_VREDRAW.0),
            lpfnWndProc: Some(pin_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: HICON(ptr::null_mut()),
            hCursor: cursor_arrow,
            hbrBackground: HBRUSH(ptr::null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            hIconSm: HICON(ptr::null_mut()),
        };
        RegisterClassExW(&wc);

        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            win_x,
            win_y,
            win_w,
            win_h,
            HWND::default(),
            HMENU(ptr::null_mut()),
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let Some(pin) = Pin::new(hwnd, img, zoom, win_x, win_y, win_w, win_h, cursor_arrow, cursor_move) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let raw = Box::into_raw(Box::new(pin));
        SetLastError(WIN32_ERROR(0));
        let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        if prev == 0 && GetLastError().0 != 0 {
            drop(Box::from_raw(raw));
            let _ = DestroyWindow(hwnd);
            return;
        }

        let _ = ShowWindow(hwnd, SW_SHOW);
        apply_pin_region(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
        let _ = UpdateWindow(hwnd);

        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, HWND::default(), 0, 0);
            if r.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_bgra(w: i32, h: i32) -> Vec<u8> {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for px in data.chunks_exact_mut(4) {
            px[0] = 20;
            px[1] = 20;
            px[2] = 20;
            px[3] = 255;
        }
        data
    }

    fn px(data: &[u8], w: i32, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [data[i], data[i + 1], data[i + 2], data[i + 3]]
    }

    fn work(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    #[test]
    fn pin_at_selection_origin_appears_where_screenshot_was_taken() {
        let area = work(0, 0, 1920, 1080);
        let (x, y, w, h, zoom) =
            initial_pin_layout(200, 100, (900, 700), Some((300, 200)), area);
        assert_eq!((x, y, w, h), (300, 200, 200, 100));
        assert!((zoom - 1.0).abs() < 1e-9);
    }

    #[test]
    fn clipboard_pin_without_origin_stays_centered_on_cursor() {
        let area = work(0, 0, 1920, 1080);
        let (x, y, w, h, _) = initial_pin_layout(200, 100, (500, 400), None, area);
        assert_eq!((x, y, w, h), (400, 350, 200, 100));
    }

    #[test]
    fn oversized_pin_at_origin_shrinks_into_work_area_anchored_at_selection() {
        let area = work(0, 0, 1000, 1000);
        let (x, y, w, h, zoom) = initial_pin_layout(2000, 1000, (10, 10), Some((50, 60)), area);
        assert_eq!((x, y, w, h), (50, 60, 800, 400));
        assert!((zoom - 0.4).abs() < 1e-9);
    }

    #[test]
    fn pin_chrome_highlights_top_left_without_touching_image_interior() {
        let (w, h) = (64, 48);
        let mut data = blank_bgra(w, h);
        paint_pin_chrome(&mut data, w, h);
        assert_eq!(px(&data, w, w / 2 - 8, h / 2 - 8), [20, 20, 20, 255]);
        let top = px(&data, w, w / 2, 1);
        let left = px(&data, w, 1, h / 2);
        assert!(top[2] > 20 && left[2] > 20, "top={top:?} left={left:?}");
        // 左上受光强于底部/右侧，圆角外区域保持原像素以便窗口圆角裁剪。
        assert!(top[2] > px(&data, w, w / 2, h - 2)[0]);
        assert_eq!(px(&data, w, 0, 0), [20, 20, 20, 255]);
    }

    #[test]
    fn pin_chrome_ignores_degenerate_buffers() {
        let mut tiny = vec![0u8; 16];
        paint_pin_chrome(&mut tiny, 2, 2);
        assert!(tiny.iter().all(|&b| b == 0));
    }
}
