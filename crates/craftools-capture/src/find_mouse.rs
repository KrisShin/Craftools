//! 「找鼠标」：在光标所在显示器上覆盖一层鼠标穿透的置顶分层窗，全屏柔和压暗并在光标位置
//! 留出亮圆 + 强调色圆环；聚光灯由大到小收缩（非线性缓动）后停留，鼠标移动时平滑跟随约
//! 0.5 秒后进入非线性淡出退出动画，淡出期间聚光灯继续紧贴光标跟随，直到遮罩完全消失才停止；
//! 点击或按 Esc 立即进入同样的淡出退出动画。
//!
//! 为什么用单窗 `UpdateLayeredWindowIndirect` 而不是「压暗窗 + 小圆环窗」两层：
//! 聚光灯需要在压暗层上挖出真正透明的圆洞（露出底层实时画面），两层的 alpha 叠加做不到。
//! 为避免每帧重算/上传整屏，底图只填充一次，动画阶段仅重绘圆环 bbox 内像素并只提交脏矩形；
//! 淡出阶段不重绘像素，只调整 `BLENDFUNCTION.SourceConstantAlpha`。覆盖范围限定为光标所在
//! 显示器（多屏时只压暗当前屏），避免为整个虚拟桌面分配 4 字节/像素的位图。

use std::cell::RefCell;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::wutil;
use anyhow::{bail, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromPoint, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO,
    BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HDC, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostQuitMessage, RegisterClassW, SetTimer, SetWindowDisplayAffinity, ShowWindow,
    TranslateMessage, UpdateLayeredWindowIndirect, UPDATELAYEREDWINDOWINFO, WDA_EXCLUDEFROMCAPTURE,
    WM_DESTROY, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, SW_SHOWNOACTIVATE, ULW_ALPHA,
};

const CLASS_NAME: &str = "CraftoolsFindMouseSpotlight";
const TIMER_ID: usize = 1;
const TICK_MS: u32 = 16;

/// 压暗层不透明度（0–255）。
const DIM_ALPHA: u8 = 150;
/// 聚光灯半径（DIP）：出现时较大，随后收缩到最终大小。
const RADIUS_START_DIP: f32 = 180.0;
const RADIUS_END_DIP: f32 = 72.0;
/// 圆洞边缘羽化宽度（DIP）。
const FEATHER_DIP: f32 = 10.0;
/// 强调色圆环线宽（DIP）。
const RING_WIDTH_DIP: f32 = 3.0;
/// 出现阶段时长（毫秒）：遮罩淡入与聚光灯收缩同时进行，采用非线性缓动。
const APPEAR_MS: u64 = 520;
/// 无操作时出现后的停留时长（毫秒），之后进入退出淡出。
const HOLD_MS: u64 = 1000;
/// 检测到鼠标移动后继续跟随的最长时间（毫秒），之后进入退出淡出。
const FOLLOW_MS: u64 = 500;
/// 退出淡出时长（毫秒）。
const EXIT_MS: u64 = 420;
/// 跟随光标的平滑时间常数（毫秒）：越大越滞后，调小让聚光灯更紧贴光标。
const FOLLOW_TAU_MS: f32 = 10.0;
/// 光标相对触发点移动超过该距离（DIP）视为开始移动并启动 0.5 秒跟随倒计时。
const MOVE_DETECT_DIP: f32 = 10.0;

/// 默认圆环颜色（读不到系统强调色时的回退）。
const DEFAULT_RING_RGB: [u8; 3] = [76, 154, 255];

static ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static SPOT: RefCell<Option<SpotOverlay>> = const { RefCell::new(None) };
}

/// 启动找鼠标浮层并在独立线程运行动画，立即返回。
/// 动画进行中重复触发会被忽略；失败只记录日志，不打断主程序。
pub fn find_mouse() -> Result<()> {
    wutil::ensure_dpi_aware();
    if ACTIVE.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let spawned = std::thread::Builder::new()
        .name("craftools-find-mouse".to_string())
        .spawn(|| {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_overlay));
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) => craftools_core::log_warn!("找鼠标浮层失败: {e:#}"),
                Err(_) => craftools_core::log_warn!("找鼠标线程异常终止"),
            }
            ACTIVE.store(false, Ordering::SeqCst);
        });
    if let Err(e) = spawned {
        ACTIVE.store(false, Ordering::SeqCst);
        bail!("无法创建找鼠标线程: {e}");
    }
    Ok(())
}

/// 单帧动画状态。
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameState {
    radius_px: f32,
    overlay_alpha: u8,
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// 出现阶段单帧：遮罩整体透明度以 ease-in-out 柔和淡入，聚光灯半径以 ease-out 收缩到终值。
fn appear_frame(elapsed_ms: u64, scale: f32) -> FrameState {
    let t = (elapsed_ms as f32 / APPEAR_MS as f32).clamp(0.0, 1.0);
    let radius_dip = RADIUS_START_DIP + (RADIUS_END_DIP - RADIUS_START_DIP) * ease_out_cubic(t);
    FrameState {
        radius_px: radius_dip * scale,
        overlay_alpha: (255.0 * ease_in_out_cubic(t)).round().clamp(0.0, 255.0) as u8,
    }
}

/// 退出阶段单帧：从 `from_alpha` 以 ease-in-out 淡出到 0；超过 `EXIT_MS` 返回 `None`。
fn exit_frame(exit_elapsed_ms: u64, from_alpha: u8) -> Option<u8> {
    if exit_elapsed_ms >= EXIT_MS {
        return None;
    }
    let t = exit_elapsed_ms as f32 / EXIT_MS as f32;
    let remain = 1.0 - ease_in_out_cubic(t);
    Some((from_alpha as f32 * remain).round().clamp(0.0, 255.0) as u8)
}

/// 一帧内向目标位置指数平滑靠近（不越过目标），让聚光灯柔和地跟随光标。
fn follow_step(current: (f32, f32), target: (f32, f32), dt_ms: u64) -> (f32, f32) {
    let dt = (dt_ms as f32).clamp(0.0, 64.0);
    let k = 1.0 - (-dt / FOLLOW_TAU_MS).exp();
    (
        current.0 + (target.0 - current.0) * k,
        current.1 + (target.1 - current.1) * k,
    )
}

/// 圆环与羽化边缘覆盖的脏矩形（右/下开区间）。
fn spotlight_bbox(center: (f32, f32), radius: f32, feather: f32, ring_w: f32) -> (i32, i32, i32, i32) {
    let extent = radius + feather * 0.5 + ring_w * 0.5 + 2.0;
    (
        (center.0 - extent).floor() as i32,
        (center.1 - extent).floor() as i32,
        (center.0 + extent).ceil() as i32 + 1,
        (center.1 + extent).ceil() as i32 + 1,
    )
}

fn union_rect(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))
}

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 先把整张缓冲填成纯黑压暗底图（预乘 alpha，BGR 全 0）。
fn fill_dim(buf: &mut [u8], dim_alpha: u8) {
    for px in buf.chunks_exact_mut(4) {
        px[0] = 0;
        px[1] = 0;
        px[2] = 0;
        px[3] = dim_alpha;
    }
}

/// 只重绘 `rect` 内像素：圆洞透明、边缘羽化回压暗底色、圆环叠加强调色（预乘 BGRA）。
#[allow(clippy::too_many_arguments)]
fn paint_spotlight_region(
    buf: &mut [u8],
    width: i32,
    height: i32,
    rect: (i32, i32, i32, i32),
    center: (f32, f32),
    radius: f32,
    feather: f32,
    ring_w: f32,
    dim_alpha: u8,
    ring_rgb: [u8; 3],
) {
    let x0 = rect.0.max(0);
    let y0 = rect.1.max(0);
    let x1 = rect.2.min(width);
    let y1 = rect.3.min(height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let inner = radius - feather * 0.5;
    let outer = radius + feather * 0.5;
    let feather_w = (outer - inner).max(0.001);
    let ring_half = ring_w * 0.5;
    let dim = dim_alpha as f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let dx = (x as f32 + 0.5) - center.0;
            let dy = (y as f32 + 0.5) - center.1;
            let d = (dx * dx + dy * dy).sqrt();
            let hole_t = if d <= inner {
                0.0
            } else if d >= outer {
                1.0
            } else {
                smoothstep((d - inner) / feather_w)
            };
            let dim_a = dim * hole_t;
            let ring_cov = (ring_half + 0.5 - (d - radius).abs()).clamp(0.0, 1.0);
            let ring_a = 255.0 * ring_cov;
            let out_a = ring_a + dim_a * (255.0 - ring_a) / 255.0;
            let pr = ring_rgb[0] as f32 * ring_a / 255.0;
            let pg = ring_rgb[1] as f32 * ring_a / 255.0;
            let pb = ring_rgb[2] as f32 * ring_a / 255.0;
            let i = ((y * width + x) * 4) as usize;
            buf[i] = pb.round().clamp(0.0, 255.0) as u8;
            buf[i + 1] = pg.round().clamp(0.0, 255.0) as u8;
            buf[i + 2] = pr.round().clamp(0.0, 255.0) as u8;
            buf[i + 3] = out_a.round().clamp(0.0, 255.0) as u8;
        }
    }
}

struct SpotOverlay {
    hwnd: HWND,
    screen_dc: HDC,
    mem_dc: HDC,
    bmp: isize,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
    start_cursor: (i32, i32),
    monitor_origin: (i32, i32),
    start: Instant,
    last_tick: Instant,
    first_move_at: Option<Instant>,
    exiting_since: Option<Instant>,
    exit_from_alpha: u8,
    scale: f32,
    center: (f32, f32),
    feather: f32,
    ring_w: f32,
    ring_rgb: [u8; 3],
    last_radius: f32,
    last_alpha: u8,
    last_bbox: Option<(i32, i32, i32, i32)>,
}

impl Drop for SpotOverlay {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.0.is_null() {
                if !self.old_obj.0.is_null() {
                    let _ = SelectObject(self.mem_dc, self.old_obj);
                }
                let _ = DeleteDC(self.mem_dc);
            }
            if self.bmp != 0 {
                let _ = DeleteObject(HGDIOBJ(self.bmp as *mut core::ffi::c_void));
            }
            if !self.screen_dc.0.is_null() {
                let _ = ReleaseDC(None, self.screen_dc);
            }
        }
    }
}

impl SpotOverlay {
    fn buffer_len(&self) -> usize {
        (self.w as usize) * (self.h as usize) * 4
    }

    /// # Safety
    /// 仅在浮层线程持有 `&mut self` 时调用，且位图生命周期由 `Drop` 管理。
    unsafe fn buffer_mut(&mut self) -> &mut [u8] {
        std::slice::from_raw_parts_mut(self.bits, self.buffer_len())
    }

    unsafe fn present(&self, constant_alpha: u8, dirty: Option<(i32, i32, i32, i32)>) -> bool {
        let size = SIZE {
            cx: self.w,
            cy: self.h,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: constant_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let dirty_rect = dirty.map(|(l, t, r, b)| RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        });
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: self.screen_dc,
            pptDst: ptr::null(),
            psize: &size,
            hdcSrc: self.mem_dc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: dirty_rect
                .as_ref()
                .map(|r| r as *const RECT)
                .unwrap_or(ptr::null()),
        };
        UpdateLayeredWindowIndirect(self.hwnd, &info).as_bool()
    }

    fn begin_exit(&mut self) {
        if self.exiting_since.is_none() {
            self.exiting_since = Some(Instant::now());
            self.exit_from_alpha = self.last_alpha;
        }
    }

    /// 向光标位置平滑靠近一帧，返回聚光灯中心是否明显移动。
    fn follow_cursor(&mut self, cursor: (i32, i32), dt_ms: u64) -> bool {
        let target = (
            (cursor.0 - self.monitor_origin.0) as f32,
            (cursor.1 - self.monitor_origin.1) as f32,
        );
        let new_center = follow_step(self.center, target, dt_ms);
        let moved = (new_center.0 - self.center.0).abs() > 0.05
            || (new_center.1 - self.center.1).abs() > 0.05;
        self.center = new_center;
        moved
    }

    /// 按当前中心与新半径重绘聚光灯脏区域（旧圆与新圆的并集），返回本次脏矩形。
    fn repaint_spotlight(&mut self, radius: f32) -> (i32, i32, i32, i32) {
        let new_bbox = spotlight_bbox(self.center, radius, self.feather, self.ring_w);
        let dirty = match self.last_bbox {
            Some(old) => union_rect(old, new_bbox),
            None => new_bbox,
        };
        let (w, h, center, feather, ring_w, ring_rgb) = (
            self.w,
            self.h,
            self.center,
            self.feather,
            self.ring_w,
            self.ring_rgb,
        );
        unsafe {
            paint_spotlight_region(
                self.buffer_mut(),
                w,
                h,
                dirty,
                center,
                radius,
                feather,
                ring_w,
                DIM_ALPHA,
                ring_rgb,
            );
        }
        self.last_radius = radius;
        self.last_bbox = Some(new_bbox);
        dirty
    }

    /// 返回 false 表示退出淡出已结束，应关闭窗口。
    fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt_ms = now.saturating_duration_since(self.last_tick).as_millis() as u64;
        self.last_tick = now;
        if let Some(exit_start) = self.exiting_since {
            let exit_ms = now.saturating_duration_since(exit_start).as_millis() as u64;
            let Some(alpha) = exit_frame(exit_ms, self.exit_from_alpha) else {
                return false;
            };
            // 淡出期间继续跟随光标，遮罩完全消失后才停止。
            let center_moved = self.follow_cursor(wutil::cursor_pos(), dt_ms);
            if center_moved {
                let radius = self.last_radius;
                let _ = self.repaint_spotlight(radius);
            }
            if alpha != self.last_alpha || center_moved {
                self.last_alpha = alpha;
                unsafe {
                    let _ = self.present(alpha, None);
                }
            }
            return true;
        }
        if cancel_input_down() {
            self.begin_exit();
            return true;
        }
        let elapsed = self.start.elapsed().as_millis() as u64;
        let cursor = wutil::cursor_pos();
        // 首次明显移动后开始 0.5 秒跟随倒计时。
        let threshold = MOVE_DETECT_DIP * self.scale;
        let dx = (cursor.0 - self.start_cursor.0) as f32;
        let dy = (cursor.1 - self.start_cursor.1) as f32;
        if self.first_move_at.is_none() && dx * dx + dy * dy > threshold * threshold {
            self.first_move_at = Some(now);
        }
        let center_moved = self.follow_cursor(cursor, dt_ms);
        let should_exit = match self.first_move_at {
            Some(t0) => now.saturating_duration_since(t0).as_millis() as u64 >= FOLLOW_MS,
            None => elapsed >= APPEAR_MS + HOLD_MS,
        };
        if should_exit {
            self.begin_exit();
            return true;
        }
        let state = appear_frame(elapsed, self.scale);
        let radius_changed = (state.radius_px - self.last_radius).abs() > 0.25;
        let geometry_changed = center_moved || radius_changed;
        let mut dirty_for_present: Option<(i32, i32, i32, i32)> = None;
        if geometry_changed {
            dirty_for_present = Some(self.repaint_spotlight(state.radius_px));
        }
        let alpha_changed = state.overlay_alpha != self.last_alpha;
        if alpha_changed {
            self.last_alpha = state.overlay_alpha;
        }
        if geometry_changed || alpha_changed {
            // 整体不透明度变化作用于整个表面，必须提交完整更新；仅几何变化时只提交脏矩形。
            let dirty = if alpha_changed {
                None
            } else {
                dirty_for_present
            };
            unsafe {
                let _ = self.present(state.overlay_alpha, dirty);
            }
        }
        true
    }
}

fn cancel_input_down() -> bool {
    let pressed = |vk: i32| unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };
    pressed(VK_LBUTTON.0 as i32)
        || pressed(VK_RBUTTON.0 as i32)
        || pressed(VK_MBUTTON.0 as i32)
        || pressed(VK_ESCAPE.0 as i32)
}

unsafe extern "system" fn spot_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == TIMER_ID => {
            let keep = SPOT.with(|cell| {
                cell.borrow_mut()
                    .as_mut()
                    .map(|ov| ov.tick())
                    .unwrap_or(false)
            });
            if !keep {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn build_overlay(hwnd: HWND, cursor: (i32, i32), mon: RECT, scale: f32) -> Result<SpotOverlay> {
    let w = mon.right - mon.left;
    let h = mon.bottom - mon.top;
    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.0.is_null() {
        bail!("GetDC 失败");
    }
    let mem_dc = unsafe { CreateCompatibleDC(HDC(ptr::null_mut())) };
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; // 负值 = 自上而下
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut core::ffi::c_void = ptr::null_mut();
    let bmp = unsafe {
        CreateDIBSection(
            HDC(ptr::null_mut()),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            windows::Win32::Foundation::HANDLE(ptr::null_mut()),
            0,
        )
    };
    let bmp = match bmp {
        Ok(b) if !b.0.is_null() && !bits.is_null() && !mem_dc.0.is_null() => b,
        _ => {
            unsafe {
                if !mem_dc.0.is_null() {
                    let _ = DeleteDC(mem_dc);
                }
                let _ = ReleaseDC(None, screen_dc);
            }
            bail!("CreateDIBSection/CreateCompatibleDC 失败");
        }
    };
    let old_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(bmp.0)) };
    if old_obj.0.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
        }
        bail!("SelectObject 失败");
    }
    let ring_rgb =
        craftools_core::system_theme::read_system_accent_rgb().unwrap_or(DEFAULT_RING_RGB);
    Ok(SpotOverlay {
        hwnd,
        screen_dc,
        mem_dc,
        bmp: bmp.0 as isize,
        old_obj,
        bits: bits as *mut u8,
        w,
        h,
        start_cursor: cursor,
        monitor_origin: (mon.left, mon.top),
        start: Instant::now(),
        last_tick: Instant::now(),
        first_move_at: None,
        exiting_since: None,
        exit_from_alpha: 0,
        scale,
        center: ((cursor.0 - mon.left) as f32, (cursor.1 - mon.top) as f32),
        feather: FEATHER_DIP * scale,
        ring_w: RING_WIDTH_DIP * scale,
        ring_rgb,
        last_radius: RADIUS_START_DIP * scale,
        // 出现阶段从完全透明淡入，首帧以 0 不透明度提交。
        last_alpha: 0,
        last_bbox: None,
    })
}

fn run_overlay() -> Result<()> {
    let cursor = wutil::cursor_pos();
    let hmon = unsafe {
        MonitorFromPoint(
            POINT {
                x: cursor.0,
                y: cursor.1,
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    let mut mon_info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmon, &mut mon_info) }.as_bool() {
        bail!("GetMonitorInfoW 失败");
    }
    let mon = mon_info.rcMonitor;
    let (mx, my, mw, mh) = (mon.left, mon.top, mon.right - mon.left, mon.bottom - mon.top);

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }.map(Into::into).unwrap_or_default();
    let class: Vec<u16> = CLASS_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(spot_wndproc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    unsafe {
        // 同一进程多次触发时注册类会返回 ERROR_CLASS_ALREADY_EXISTS，可忽略。
        let _ = RegisterClassW(&wc);
    }
    let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            mx,
            my,
            mw,
            mh,
            None,
            None,
            hinstance,
            None,
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => bail!("创建找鼠标窗口失败: {e}"),
    };
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    let scale = wutil::dpi_scale_for_window(hwnd);
    let mut overlay = match build_overlay(hwnd, cursor, mon, scale) {
        Ok(o) => o,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(e);
        }
    };
    let state0 = appear_frame(0, scale);
    let (w, h, center, feather, ring_w, ring_rgb) = (
        overlay.w,
        overlay.h,
        overlay.center,
        overlay.feather,
        overlay.ring_w,
        overlay.ring_rgb,
    );
    let bbox = spotlight_bbox(center, state0.radius_px, feather, ring_w);
    unsafe {
        let buf = overlay.buffer_mut();
        fill_dim(buf, DIM_ALPHA);
        paint_spotlight_region(
            buf,
            w,
            h,
            bbox,
            center,
            state0.radius_px,
            feather,
            ring_w,
            DIM_ALPHA,
            ring_rgb,
        );
    }
    overlay.last_radius = state0.radius_px;
    overlay.last_alpha = state0.overlay_alpha;
    overlay.last_bbox = Some(bbox);
    if !unsafe { overlay.present(state0.overlay_alpha, None) } {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        bail!("UpdateLayeredWindowIndirect 失败");
    }
    SPOT.with(|cell| *cell.borrow_mut() = Some(overlay));
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, TIMER_ID, TICK_MS, None);
    }
    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    SPOT.with(|cell| {
        let _ = cell.borrow_mut().take();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appear_fades_in_non_linearly_and_exit_fades_out_to_none() {
        let start = appear_frame(0, 1.0);
        assert_eq!(start.radius_px, RADIUS_START_DIP);
        assert_eq!(start.overlay_alpha, 0);
        // ease-in-out 前半段更慢：四分之一处进度远小于 25%，中点恰为 50%。
        let quarter = appear_frame(APPEAR_MS / 4, 1.0);
        let half = appear_frame(APPEAR_MS / 2, 1.0);
        assert!(quarter.overlay_alpha < 64);
        assert!(quarter.overlay_alpha < half.overlay_alpha);
        assert_eq!(half.overlay_alpha, 128);
        let done = appear_frame(APPEAR_MS, 1.0);
        assert_eq!(done.overlay_alpha, 255);
        assert!((done.radius_px - RADIUS_END_DIP).abs() < 0.001);
        let after = appear_frame(APPEAR_MS + 100, 2.0);
        assert!((after.radius_px - RADIUS_END_DIP * 2.0).abs() < 0.001);
        assert_eq!(after.overlay_alpha, 255);

        assert_eq!(exit_frame(0, 200), Some(200));
        let mid = exit_frame(EXIT_MS / 2, 200).unwrap();
        assert!(mid > 0 && mid < 200);
        assert!(exit_frame(EXIT_MS - 1, 200).unwrap() < 10);
        assert_eq!(exit_frame(EXIT_MS, 200), None);
    }

    #[test]
    fn follow_step_approaches_cursor_smoothly_without_overshooting() {
        let mut cur = (0.0, 0.0);
        let target = (100.0, -50.0);
        let first = follow_step(cur, target, 16);
        assert!(first.0 > 70.0 && first.0 < target.0, "first step catches up quickly toward cursor");
        cur = first;
        for _ in 0..30 {
            cur = follow_step(cur, target, 16);
            assert!(cur.0 <= target.0 && cur.1 >= target.1, "never overshoots");
        }
        let dist = ((cur.0 - target.0).powi(2) + (cur.1 - target.1).powi(2)).sqrt();
        assert!(dist < 5.0, "converges to cursor, dist={dist}");
    }

    #[test]
    fn spotlight_render_clears_hole_and_draws_accent_ring_on_dim_background() {
        let (w, h) = (200i32, 200i32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        fill_dim(&mut buf, DIM_ALPHA);
        let center = (100.0f32, 100.0f32);
        let radius = 40.0f32;
        let bbox = spotlight_bbox(center, radius, 6.0, 4.0);
        paint_spotlight_region(
            &mut buf,
            w,
            h,
            bbox,
            center,
            radius,
            6.0,
            4.0,
            DIM_ALPHA,
            [10, 20, 30],
        );
        let px = |x: i32, y: i32| {
            let i = ((y * w + x) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        };
        // 圆心区域完全透明，露出底层画面。
        assert_eq!(px(100, 100)[3], 0);
        // 远处只剩压暗底色（预乘黑色）。
        assert_eq!(px(2, 2), [0, 0, 0, DIM_ALPHA]);
        // 圆环上为强调色且不透明（B、G、R 预乘后即原色）。
        let ring = px(140, 100);
        assert_eq!(ring[3], 255);
        assert_eq!(&ring[..3], &[30, 20, 10]);
        // 圆环外侧回到压暗底色。
        assert_eq!(px(160, 100)[3], DIM_ALPHA);
    }

    #[test]
    fn spotlight_bbox_contains_ring_and_feather_and_union_covers_both() {
        let a = spotlight_bbox((100.0, 100.0), 40.0, 6.0, 4.0);
        assert!(a.0 <= 100 - 40 - 4 && a.2 >= 100 + 40 + 4);
        let b = spotlight_bbox((100.0, 100.0), 20.0, 6.0, 4.0);
        let u = union_rect(a, b);
        assert_eq!(u, a);
    }
}
