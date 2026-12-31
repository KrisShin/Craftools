//! 区域截图浮层：冻结屏幕截图、拖拽选区、工具条、矩形/圆形/箭头/自由画笔/文字/马赛克/序号标注、
//! 标注完成后选中修改、复制/保存/贴图/区域录屏/OCR。

use std::cell::Cell;
use std::path::PathBuf;
use std::ptr;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, GetLastError, SetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM, WIN32_ERROR};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::Ime::{ImmAssociateContext, HIMC};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, ReleaseCapture, SendInput, SetCapture, SetFocus, TrackMouseEvent,
    INPUT, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::annot::{self, AnnotRgb, Annotation, PRESET_COLORS};
use crate::bgra::ImageBuf;
use crate::clipboard;
use crate::draw;
use crate::gdi::{self, Dib, MemDc};
use crate::ocr;
use crate::paint::{Canvas, Rgba};
use crate::pin;
use crate::qr;
use crate::save;
use crate::scrollshot::{self, ScrollAppend, ScrollStitcher};
use crate::winpick;
use crate::wutil::{self, rgb};
use crate::{CaptureAction, CaptureOptions, Rect};
use craftools_icons::Icon;

const OVERLAY_CLASS: &str = "CraftoolsCaptureOverlayWnd";
const LONG_HUD_CLASS: &str = "CraftoolsLongShotHudWnd";
const LONG_POLL_TIMER_ID: usize = 3;
const LONG_POLL_INTERVAL_MS: u32 = 140;
/// 重叠区域高度缩放跟随动画的定时器（约 60fps），只更新分层覆盖窗位置/尺寸。
const LONG_OVERLAP_TIMER_ID: usize = 4;
const LONG_OVERLAP_ANIM_MS: u32 = 16;
/// 「上一屏已有」遮罩与分界线的绿色玻璃风格颜色/透明度（与蓝色选区边框区分）。
const LONG_OVERLAP_TINT_ALPHA: u8 = 70;
const LONG_OVERLAP_LINE_ALPHA: u8 = 236;
const LONG_OVERLAP_LABEL_ALPHA: u8 = 240;
const WM_APP_LONG_FINISH: u32 = WM_APP + 41;
const WM_APP_LONG_CANCEL: u32 = WM_APP + 42;
/// 低层鼠标滚轮钩子把滚轮增量投递回浮层窗口，用于即时抓帧与预期位移提示。
const WM_APP_LONG_WHEEL: u32 = WM_APP + 43;
/// 点击长截图 HUD 的「自动/暂停/继续」按钮。
const WM_APP_LONG_AUTO: u32 = WM_APP + 44;
/// 自动滚动期间检测到用户键盘/鼠标输入（在钩子线程投递，wparam 为 VK，0 表示鼠标）。
const WM_APP_LONG_USER_INPUT: u32 = WM_APP + 45;
/// 取色模式下低层键盘钩子拦截 Shift 后投递格式切换（避免输入法借 Shift 切换中英文）。
const WM_APP_PICK_SHIFT_FORMAT: u32 = WM_APP + 46;
/// 每次自动滚动完成后等待画面稳定再发下一次滚轮。
const AUTO_SCROLL_NEXT_DELAY: Duration = Duration::from_millis(140);
/// 发送自动滚轮后等待目标应用开始滚动的超时；超时视为本次未滚动。
const AUTO_SCROLL_RESPONSE_TIMEOUT: Duration = Duration::from_millis(950);
/// 连续未检测到画面变化的次数达到该值即判定已触底/无法继续。
const AUTO_SCROLL_MAX_NO_CHANGE: u8 = 2;
/// 自动滚动单次发送的滚轮增量（120 为一格）上下限，避免极端估算产生无效输入。
const AUTO_SCROLL_MIN_UNITS: f32 = 24.0;
const AUTO_SCROLL_MAX_UNITS: f32 = 120.0 * 16.0;
/// 自动滚动目标位移 = 选区高度 / 3（早期按 1/2 估算，滚轮格数换算偏差会直接越过重叠区）。
const AUTO_SCROLL_TARGET_DIVISOR: f32 = 3.0;
/// 未校准时按每格滚轮保守估算像素位移：每行 36px、每格至少 96px（浏览器等按 3 行约 100px），
/// 宁可首轮少滚一些也不要一次滚出重叠区，实测后由 `auto_px_per_unit` 校准到目标位移。
const AUTO_SCROLL_ASSUMED_LINE_PX: f32 = 36.0;
const AUTO_SCROLL_MIN_NOTCH_PX: f32 = 96.0;
/// `Win32_UI_Controls` feature 未启用时 Windows crate 不导出该常量；值取自 WinUser.h。
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;
const OVERLAY_TITLE: &str = "Craftools 截图";
const RECORD_SELECT_TITLE: &str = "Craftools 录屏选区";
/// 标注线宽（逻辑像素）范围与默认值；工具条用滑动条调整，鼠标滚轮联动。
const MIN_STROKE_LOGICAL: f32 = 1.0;
const MAX_STROKE_LOGICAL: f32 = 24.0;
const DEFAULT_STROKE_LOGICAL: f32 = 4.0;
/// 截图工具条首次悬停多久后弹出文字提示（毫秒）；触发后进入提示激活状态。
const HOVER_TOOLTIP_DELAY_MS: u32 = 1000;
/// 提示激活状态下，光标离开所有按钮多久后退出激活（毫秒）；退出后需重新悬停触发。
const HOVER_DISARM_DELAY_MS: u32 = 3000;
const HOVER_TIMER_ID: usize = 1;
const HOVER_DISARM_TIMER_ID: usize = 2;
/// 鼠标按键抬起后短时间内忽略扫描码为 0 的合成复制快捷键（Ctrl+C / Enter）。
/// 部分全局自动化/宏工具会在任意一次鼠标拖拽（框选、绘制/移动/缩放标注、拖动滑杆）
/// 抬起后注入无扫描码的 Ctrl+C，若立即处理会直接复制并关闭截图浮层；
/// 真实键盘按键带硬件扫描码，不受该保护影响。
const SYNTHETIC_COPY_GUARD: Duration = Duration::from_millis(1500);
/// 撤销/重做历史最多保留的标注快照数。
const MAX_HISTORY: usize = 64;
/// 色带滑块渐变色标：包含纯黑与纯白端点，中间依次经过红/黄/绿/青/蓝/品红。
const COLOR_BAND_STOPS: &[(f32, AnnotRgb)] = &[
    (0.0, AnnotRgb::new(0, 0, 0)),
    (0.16, AnnotRgb::new(255, 0, 0)),
    (0.32, AnnotRgb::new(255, 255, 0)),
    (0.48, AnnotRgb::new(0, 255, 0)),
    (0.62, AnnotRgb::new(0, 255, 255)),
    (0.76, AnnotRgb::new(0, 0, 255)),
    (0.88, AnnotRgb::new(255, 0, 255)),
    (1.0, AnnotRgb::new(255, 255, 255)),
];
const COLOR_BAND_RGBA_STOPS: &[(f32, Rgba)] = &[
    (0.0, Rgba::new(0, 0, 0, 255)),
    (0.16, Rgba::new(255, 0, 0, 255)),
    (0.32, Rgba::new(255, 255, 0, 255)),
    (0.48, Rgba::new(0, 255, 0, 255)),
    (0.62, Rgba::new(0, 255, 255, 255)),
    (0.76, Rgba::new(0, 0, 255, 255)),
    (0.88, Rgba::new(255, 0, 255, 255)),
    (1.0, Rgba::new(255, 255, 255, 255)),
];

/// 色带位置 t (0..=1) 对应的任意标注颜色；0 为黑、1 为白。
fn color_band_rgb(t: f32) -> AnnotRgb {
    let t = t.clamp(0.0, 1.0);
    if t <= COLOR_BAND_STOPS[0].0 {
        return COLOR_BAND_STOPS[0].1;
    }
    for pair in COLOR_BAND_STOPS.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if t <= p1 {
            let k = if (p1 - p0).abs() < f32::EPSILON {
                1.0
            } else {
                (t - p0) / (p1 - p0)
            };
            let l = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * k).round() as u8;
            return AnnotRgb::new(l(c0.r, c1.r), l(c0.g, c1.g), l(c0.b, c1.b));
        }
    }
    COLOR_BAND_STOPS[COLOR_BAND_STOPS.len() - 1].1
}

/// 给定颜色在色带上最接近的位置，用于让滑块手柄跟随当前颜色（包括从标注或最近颜色选择）。
fn nearest_color_band_pos(color: AnnotRgb) -> f32 {
    // 色标本身（黑/红/黄/绿/青/蓝/品红/白）精确落在色标位置。
    if let Some((pos, _)) = COLOR_BAND_STOPS.iter().find(|(_, c)| *c == color) {
        return *pos;
    }
    let mut best_t = 0.0f32;
    let mut best_d = u32::MAX;
    const SAMPLES: u32 = 512;
    for i in 0..=SAMPLES {
        let t = i as f32 / SAMPLES as f32;
        let c = color_band_rgb(t);
        let dr = c.r as i32 - color.r as i32;
        let dg = c.g as i32 - color.g as i32;
        let db = c.b as i32 - color.b as i32;
        let d = (dr * dr + dg * dg + db * db) as u32;
        if d < best_d {
            best_d = d;
            best_t = t;
            if d == 0 {
                break;
            }
        }
    }
    best_t
}

/// 维护最近使用的 3 个颜色（最新在前、去重）。
fn record_recent_color(recent: &mut Vec<AnnotRgb>, color: AnnotRgb) {
    recent.retain(|c| *c != color);
    recent.insert(0, color);
    recent.truncate(3);
}

/// 判断当前 Ctrl+C / Enter 是否为选区刚结束时由外部注入的无扫描码合成按键。
fn synthetic_copy_shortcut_ignored(scan_code: u8, since_release: Option<Duration>) -> bool {
    scan_code == 0 && since_release.is_some_and(|elapsed| elapsed < SYNTHETIC_COPY_GUARD)
}

fn shift_down() -> bool {
    unsafe { (GetKeyState(0x10) & (0x8000u16 as i16)) != 0 }
}

fn ctrl_down() -> bool {
    unsafe { (GetKeyState(0x11) & (0x8000u16 as i16)) != 0 }
}

fn alt_down() -> bool {
    unsafe { (GetKeyState(0x12) & (0x8000u16 as i16)) != 0 }
}

/// 虚拟屏幕截图（32 位 BGRA，自上而下，与虚拟屏幕左上角对齐）。
pub struct CapturedScreen {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

/// 用 GDI BitBlt 抓取整个虚拟桌面（一次性的，不做逐帧抓屏）。
pub fn capture_screen() -> Result<CapturedScreen> {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 || w > 32768 || h > 32768 {
            bail!("无法获取虚拟屏幕尺寸 ({w}x{h})");
        }
        let screen_dc = GetDC(HWND::default());
        if screen_dc.0.is_null() {
            bail!("GetDC 失败");
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            ReleaseDC(HWND::default(), screen_dc);
            bail!("CreateCompatibleDC 失败");
        }
        let Some(dib) = Dib::new(w, h) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);
            bail!("CreateDIBSection 失败");
        };
        let Some(old) = gdi::select_object(mem_dc, HGDIOBJ(dib.bmp.0)) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);
            bail!("SelectObject 失败");
        };
        let res = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT);
        let _ = GdiFlush();
        gdi::restore_object(mem_dc, old);
        let mut data = vec![0u8; dib.byte_len()];
        if res.is_ok() {
            data.copy_from_slice(dib.as_slice());
        }
        drop(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(HWND::default(), screen_dc);
        res.map_err(|e| anyhow!("BitBlt 截图失败: {e}"))?;
        for px in data.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Ok(CapturedScreen { origin_x: x, origin_y: y, width: w, height: h, bgra: data })
    }
}

/// 抓取虚拟屏幕上的指定矩形（物理像素，BGRA 自上而下）。
/// 长截图滚动时按选区逐帧调用；提示窗通过 `WDA_EXCLUDEFROMCAPTURE` 从抓屏排除
/// （Windows 11 DWM 下只省略 `CAPTUREBLT` 仍可能抓到置顶分层窗）。
fn capture_region_bgra(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 || w > 32768 || h > 32768 {
        return None;
    }
    unsafe {
        let screen_dc = GetDC(HWND::default());
        if screen_dc.0.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            ReleaseDC(HWND::default(), screen_dc);
            return None;
        }
        let Some(dib) = Dib::new(w, h) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);
            return None;
        };
        let Some(old) = gdi::select_object(mem_dc, HGDIOBJ(dib.bmp.0)) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);
            return None;
        };
        let res = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY);
        let _ = GdiFlush();
        gdi::restore_object(mem_dc, old);
        let mut data = vec![0u8; dib.byte_len()];
        if res.is_ok() {
            data.copy_from_slice(dib.as_slice());
        }
        drop(dib);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(HWND::default(), screen_dc);
        res.ok()?;
        for px in data.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Some(data)
    }
}

fn frame_fingerprint(data: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for chunk in data.chunks_exact(8) {
        let v = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        hash ^= v;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

// ---------------------------------------------------------------------------
// 几何辅助
// ---------------------------------------------------------------------------

fn rect_contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w).max(b.x + b.w);
    let y1 = (a.y + a.h).max(b.y + b.h);
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

fn inflate_rect(r: Rect, d: i32) -> Rect {
    Rect { x: r.x - d, y: r.y - d, w: r.w + 2 * d, h: r.h + 2 * d }
}

fn clamp_rect_to_screen(r: Rect, w: i32, h: i32) -> Rect {
    let x0 = r.x.clamp(0, w);
    let y0 = r.y.clamp(0, h);
    let x1 = (r.x + r.w).clamp(0, w);
    let y1 = (r.y + r.h).clamp(0, h);
    Rect { x: x0, y: y0, w: (x1 - x0).max(0), h: (y1 - y0).max(0) }
}

/// 把虚拟屏幕坐标的窗口矩形换算为浮层客户区坐标，并裁剪到浮层范围内。
fn overlay_window_rect(r: Rect, ox: i32, oy: i32, w: i32, h: i32) -> Option<Rect> {
    let local = clamp_rect_to_screen(Rect { x: r.x - ox, y: r.y - oy, w: r.w, h: r.h }, w, h);
    (local.w >= 2 && local.h >= 2).then_some(local)
}

fn rect_from_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
    let (l, t, r, b) = annot::normalize(x0, y0, x1, y1);
    Rect { x: l, y: t, w: r - l, h: b - t }
}

fn clamp_point_to_rect(r: Rect, x: i32, y: i32) -> (i32, i32) {
    (x.clamp(r.x, (r.x + r.w - 1).max(r.x)), y.clamp(r.y, (r.y + r.h - 1).max(r.y)))
}

// ---------------------------------------------------------------------------
// 取色：纯逻辑（格式、像素采样、放大镜布局）
// ---------------------------------------------------------------------------

/// 放大镜采样网格边长（奇数，光标像素位于中心格）。
const LOUPE_GRID_N: i32 = 9;
const LOUPE_HALF: i32 = LOUPE_GRID_N / 2;

/// 取色主格式：大写十六进制 `#RRGGBB`。
fn format_hex(rgb: (u8, u8, u8)) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb.0, rgb.1, rgb.2)
}

/// 取色次格式：小写 CSS `rgb(r, g, b)`。
fn format_rgb(rgb: (u8, u8, u8)) -> String {
    format!("rgb({}, {}, {})", rgb.0, rgb.1, rgb.2)
}

/// 取色模式下显示与复制的色号格式：按 Shift 在十六进制与 RGB 之间切换。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickFormat {
    Hex,
    Rgb,
}

impl PickFormat {
    fn toggled(self) -> Self {
        match self {
            PickFormat::Hex => PickFormat::Rgb,
            PickFormat::Rgb => PickFormat::Hex,
        }
    }

    fn format(self, rgb: (u8, u8, u8)) -> String {
        match self {
            PickFormat::Hex => format_hex(rgb),
            PickFormat::Rgb => format_rgb(rgb),
        }
    }
}

/// 放大镜标签第二行快捷键提示（中文源文案，绘制前经 i18n 翻译）。
const PICK_HINT_TEXT: &str = "Shift 切换格式 · C 复制";

/// 非工具条左键是否应路由给取色逻辑（取色激活时不创建/选中标注、不拖拽选区）。
fn routes_click_to_eyedropper(tool: Tool, has_selection: bool, prev_tool: Option<Tool>) -> bool {
    tool == Tool::PickColor && has_selection && prev_tool.is_some()
}

/// 取色采样结果：光标客户区坐标与该处 `(r, g, b)`。
type PickSample = ((i32, i32), (u8, u8, u8));

/// 从冻结的原始截屏 BGRA 缓冲采样指定客户区像素；越界/缓冲不足返回 None。
fn sample_screen_pixel(screen: &[u8], w: i32, h: i32, x: i32, y: i32) -> Option<(u8, u8, u8)> {
    if w <= 0 || h <= 0 || x < 0 || y < 0 || x >= w || y >= h {
        return None;
    }
    let off = ((y as usize) * (w as usize) + x as usize) * 4;
    if off + 4 > screen.len() {
        return None;
    }
    // BGRA：字节序 b, g, r, a。
    Some((screen[off + 2], screen[off + 1], screen[off]))
}

/// 放大镜几何布局（浮层客户区坐标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoupeLayout {
    /// 放大镜外框（含边框）。
    frame: Rect,
    /// 颜色文本底板。
    label: Rect,
    cell: i32,
    border: i32,
    pad_x: i32,
    pad_y: i32,
    line_h: i32,
    line_gap: i32,
}

impl LoupeLayout {
    /// 网格内区左上角。
    fn inner_origin(&self) -> (i32, i32) {
        (self.frame.x + self.border, self.frame.y + self.border)
    }
}

/// 计算放大镜与配色标签的位置：优先放在光标右下，放不下翻到左上，
/// 最终整体夹取在窗口 `[0, win_w] × [0, win_h]` 内。
/// `label_line_h` / `label_line_gap` 为两行颜色文本的行高与行距（由调用方按字体测量）。
fn loupe_layout(
    cursor: (i32, i32),
    win_w: i32,
    win_h: i32,
    scale: f32,
    label_w: i32,
    label_line_h: i32,
    label_line_gap: i32,
) -> LoupeLayout {
    let cell = ((11.0 * scale).round() as i32).max(6);
    let border = (2.0 * scale).round().max(1.0) as i32;
    let pad_x = (8.0 * scale).round().max(4.0) as i32;
    let pad_y = (5.0 * scale).round().max(3.0) as i32;
    let gap = (4.0 * scale).round().max(2.0) as i32;
    let offset = (18.0 * scale).round().max(8.0) as i32;
    let box_side = cell * LOUPE_GRID_N + border * 2;
    let label_box_w = (label_w + pad_x * 2).max(box_side);
    let label_box_h = label_line_h * 2 + label_line_gap + pad_y * 2;
    let total_h = box_side + gap + label_box_h;

    let mut gx = cursor.0 + offset;
    if gx + box_side > win_w - 2 {
        gx = cursor.0 - offset - box_side;
    }
    let mut gy = cursor.1 + offset;
    if gy + total_h > win_h - 2 {
        gy = cursor.1 - offset - total_h;
    }
    let gx = gx.clamp(0, (win_w - box_side).max(0));
    let gy = gy.clamp(0, (win_h - total_h).max(0));

    let frame = Rect { x: gx, y: gy, w: box_side, h: box_side };
    let lx = (gx + (box_side - label_box_w) / 2).clamp(0, (win_w - label_box_w).max(0));
    let mut ly = gy + box_side + gap;
    if ly + label_box_h > win_h {
        ly = gy - gap - label_box_h;
    }
    let ly = ly.clamp(0, (win_h - label_box_h).max(0));
    let label = Rect { x: lx, y: ly, w: label_box_w, h: label_box_h };
    LoupeLayout {
        frame,
        label,
        cell,
        border,
        pad_x,
        pad_y,
        line_h: label_line_h.max(1),
        line_gap: label_line_gap.max(0),
    }
}

fn bounds_to_rect(b: (i32, i32, i32, i32)) -> Rect {
    Rect { x: b.0, y: b.1, w: b.2 - b.0, h: b.3 - b.1 }
}

// ---------------------------------------------------------------------------
// 浮层状态
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Rect,
    Circle,
    Arrow,
    Freehand,
    Text,
    Mosaic,
    Number,
    PickColor,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ButtonAction {
    Tool(Tool),
    Color(usize),
    ColorSlider,
    WidthSlider,
    Undo,
    Redo,
    Copy,
    Save,
    Pin,
    LongShot,
    Record,
    Ocr,
    Qr,
    Cancel,
}

impl ButtonAction {
    fn icon(self) -> Option<Icon> {
        Some(match self {
            ButtonAction::Tool(Tool::Rect) => Icon::Rect,
            ButtonAction::Tool(Tool::Circle) => Icon::Circle,
            ButtonAction::Tool(Tool::Arrow) => Icon::Arrow,
            ButtonAction::Tool(Tool::Freehand) => Icon::Pen,
            ButtonAction::Tool(Tool::Text) => Icon::Text,
            ButtonAction::Tool(Tool::Mosaic) => Icon::Mosaic,
            ButtonAction::Tool(Tool::Number) => Icon::Number,
            ButtonAction::Tool(Tool::PickColor) => Icon::Eyedropper,
            ButtonAction::Undo => Icon::Undo,
            ButtonAction::Redo => Icon::Redo,
            ButtonAction::Copy => Icon::Check,
            ButtonAction::Save => Icon::Save,
            ButtonAction::Pin => Icon::Pin,
            ButtonAction::LongShot => Icon::LongScreenshot,
            ButtonAction::Record => Icon::Video,
            ButtonAction::Ocr => Icon::Scan,
            ButtonAction::Qr => Icon::QrCode,
            ButtonAction::Cancel => Icon::Close,
            ButtonAction::Color(_) | ButtonAction::ColorSlider | ButtonAction::WidthSlider => {
                return None
            }
        })
    }
}

#[derive(Clone)]
struct ToolButton {
    action: ButtonAction,
    label: &'static str,
    rect: Rect,
    icon_px: i32,
    swatch: Option<AnnotRgb>,
    slider: bool,
    color_slider: bool,
}

struct TextInput {
    x: i32,
    y: i32,
    text: String,
    color: AnnotRgb,
    /// 正在修改已有文字标注时的下标；`None` 表示新建文字。
    editing_index: Option<usize>,
}

/// 拖动已有标注时的起始快照。
struct MoveDrag {
    index: usize,
    start_x: i32,
    start_y: i32,
    original: Annotation,
    history_pushed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Corner {
    Nw,
    Ne,
    Sw,
    Se,
}

impl Corner {
    fn cursor(self) -> PCWSTR {
        match self {
            Corner::Nw | Corner::Se => IDC_SIZENWSE,
            Corner::Ne | Corner::Sw => IDC_SIZENESW,
        }
    }
}

/// 拖动选中标注角手柄时的起始快照（原始标注与选中框）。
struct ResizeDrag {
    index: usize,
    handle: Corner,
    original: Annotation,
    orig_frame: Rect,
    history_pushed: bool,
}

/// 根据拖动的角、光标位置与修饰键计算新的选中框。
/// alt_center 以原始框中心为锚点对称缩放；keep_aspect 保持原始宽高比（Shift）。
fn resize_frame(
    orig: Rect,
    handle: Corner,
    cx: i32,
    cy: i32,
    alt_center: bool,
    keep_aspect: bool,
) -> Rect {
    const MIN: f32 = 8.0;
    let l = orig.x as f32;
    let t = orig.y as f32;
    let w = orig.w.max(1) as f32;
    let h = orig.h.max(1) as f32;
    let px = cx as f32;
    let py = cy as f32;
    if alt_center {
        let ccx = l + w * 0.5;
        let ccy = t + h * 0.5;
        let mut hw = (px - ccx).abs().max(MIN * 0.5);
        let mut hh = (py - ccy).abs().max(MIN * 0.5);
        if keep_aspect {
            let s = (hw / (w * 0.5)).max(hh / (h * 0.5));
            hw = (w * 0.5 * s).max(MIN * 0.5);
            hh = (h * 0.5 * s).max(MIN * 0.5);
        }
        let nw = (hw * 2.0).round().max(MIN);
        let nh = (hh * 2.0).round().max(MIN);
        return Rect {
            x: (ccx - nw * 0.5).round() as i32,
            y: (ccy - nh * 0.5).round() as i32,
            w: nw as i32,
            h: nh as i32,
        };
    }
    let (fx, fy) = match handle {
        Corner::Nw => (l + w, t + h),
        Corner::Ne => (l, t + h),
        Corner::Sw => (l + w, t),
        Corner::Se => (l, t),
    };
    let mut nw = (px - fx).abs().max(MIN);
    let mut nh = (py - fy).abs().max(MIN);
    if keep_aspect {
        let s = (nw / w).max(nh / h);
        nw = (w * s).max(MIN);
        nh = (h * s).max(MIN);
    }
    nw = nw.round().max(MIN);
    nh = nh.round().max(MIN);
    let x = if matches!(handle, Corner::Nw | Corner::Sw) {
        fx - nw
    } else {
        fx
    };
    let y = if matches!(handle, Corner::Nw | Corner::Ne) {
        fy - nh
    } else {
        fy
    };
    Rect {
        x: x.round() as i32,
        y: y.round() as i32,
        w: nw as i32,
        h: nh as i32,
    }
}

/// 选区可拖拽修改的边/角手柄。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SelHandle {
    N,
    S,
    W,
    E,
    Nw,
    Ne,
    Sw,
    Se,
}

impl SelHandle {
    fn cursor(self) -> PCWSTR {
        match self {
            SelHandle::N | SelHandle::S => IDC_SIZENS,
            SelHandle::W | SelHandle::E => IDC_SIZEWE,
            SelHandle::Nw | SelHandle::Se => IDC_SIZENWSE,
            SelHandle::Ne | SelHandle::Sw => IDC_SIZENESW,
        }
    }
}

/// 记录一次选区边缘/角拖拽的起始选区与手柄。
#[derive(Clone, Copy)]
struct SelectionResizeDrag {
    handle: SelHandle,
    orig: Rect,
}

/// 选区边缘/角命中测试：四角优先级高于边；只作用于已建立选区且未在框选/文字编辑时。
fn selection_handle_at(sel: Rect, x: i32, y: i32, scale: f32) -> Option<SelHandle> {
    let s = scale.max(0.5);
    let corner_tol = (12.0 * s).round().max(8.0) as i32;
    let edge_tol = (7.0 * s).round().max(5.0) as i32;
    let near_left = (x - sel.x).abs() <= corner_tol;
    let near_right = (x - (sel.x + sel.w)).abs() <= corner_tol;
    let near_top = (y - sel.y).abs() <= corner_tol;
    let near_bottom = (y - (sel.y + sel.h)).abs() <= corner_tol;
    if near_left && near_top {
        return Some(SelHandle::Nw);
    }
    if near_right && near_top {
        return Some(SelHandle::Ne);
    }
    if near_left && near_bottom {
        return Some(SelHandle::Sw);
    }
    if near_right && near_bottom {
        return Some(SelHandle::Se);
    }
    let within_y = y >= sel.y - edge_tol && y <= sel.y + sel.h + edge_tol;
    let within_x = x >= sel.x - edge_tol && x <= sel.x + sel.w + edge_tol;
    if within_y && (x - sel.x).abs() <= edge_tol {
        return Some(SelHandle::W);
    }
    if within_y && (x - (sel.x + sel.w)).abs() <= edge_tol {
        return Some(SelHandle::E);
    }
    if within_x && (y - sel.y).abs() <= edge_tol {
        return Some(SelHandle::N);
    }
    if within_x && (y - (sel.y + sel.h)).abs() <= edge_tol {
        return Some(SelHandle::S);
    }
    None
}

/// 按手柄拖拽计算新选区：限制在浮层/屏幕范围内并保持至少 `MIN_SEL_SIZE` 像素。
fn resize_selection_rect(
    orig: Rect,
    handle: SelHandle,
    x: i32,
    y: i32,
    screen_w: i32,
    screen_h: i32,
) -> Rect {
    const MIN_SEL_SIZE: i32 = 4;
    let orig_r = orig.x + orig.w;
    let orig_b = orig.y + orig.h;
    let screen_w = screen_w.max(MIN_SEL_SIZE);
    let screen_h = screen_h.max(MIN_SEL_SIZE);
    let mut l = orig.x.clamp(0, screen_w - MIN_SEL_SIZE);
    let mut t = orig.y.clamp(0, screen_h - MIN_SEL_SIZE);
    let mut r = orig_r.clamp(MIN_SEL_SIZE, screen_w);
    let mut b = orig_b.clamp(MIN_SEL_SIZE, screen_h);
    if r < l + MIN_SEL_SIZE {
        r = (l + MIN_SEL_SIZE).min(screen_w);
    }
    if b < t + MIN_SEL_SIZE {
        b = (t + MIN_SEL_SIZE).min(screen_h);
    }
    match handle {
        SelHandle::N => {
            t = y.clamp(0, b - MIN_SEL_SIZE);
        }
        SelHandle::S => {
            b = y.clamp(t + MIN_SEL_SIZE, screen_h);
        }
        SelHandle::W => {
            l = x.clamp(0, r - MIN_SEL_SIZE);
        }
        SelHandle::E => {
            r = x.clamp(l + MIN_SEL_SIZE, screen_w);
        }
        SelHandle::Nw => {
            t = y.clamp(0, b - MIN_SEL_SIZE);
            l = x.clamp(0, r - MIN_SEL_SIZE);
        }
        SelHandle::Ne => {
            t = y.clamp(0, b - MIN_SEL_SIZE);
            r = x.clamp(l + MIN_SEL_SIZE, screen_w);
        }
        SelHandle::Sw => {
            b = y.clamp(t + MIN_SEL_SIZE, screen_h);
            l = x.clamp(0, r - MIN_SEL_SIZE);
        }
        SelHandle::Se => {
            b = y.clamp(t + MIN_SEL_SIZE, screen_h);
            r = x.clamp(l + MIN_SEL_SIZE, screen_w);
        }
    }
    Rect {
        x: l,
        y: t,
        w: (r - l).max(MIN_SEL_SIZE),
        h: (b - t).max(MIN_SEL_SIZE),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LongHudButton {
    Auto,
    Finish,
    Cancel,
}

/// 长截图自动滚动状态：尚未开始 / 自动滚动中 / 被用户中断可继续 / 触底或达上限不可继续。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AutoScrollState {
    Idle,
    Running,
    Paused,
    Finished,
}

impl AutoScrollState {
    fn label(self) -> &'static str {
        match self {
            AutoScrollState::Idle => "自动",
            AutoScrollState::Running => "暂停",
            AutoScrollState::Paused => "继续",
            AutoScrollState::Finished => "已停止",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LongHudLayout {
    width: i32,
    height: i32,
    status: Rect,
    auto_scroll: Rect,
    finish: Rect,
    cancel: Rect,
}

/// 长截图模式中悬浮在选区外的玻璃控制条布局（逻辑像素按 scale 缩放）。
fn long_hud_layout(scale: f32) -> LongHudLayout {
    let s = scale.max(0.5);
    let margin = (4.0 * s).round().max(2.0) as i32;
    let btn_h = (24.0 * s).round().max(18.0) as i32;
    let gap = (3.0 * s).round().max(2.0) as i32;
    let status_w = (170.0 * s).round() as i32;
    let auto_w = (50.0 * s).round() as i32;
    let btn_w = (46.0 * s).round() as i32;
    let height = btn_h + margin * 2;
    let y = margin;
    let status = Rect { x: margin, y, w: status_w, h: btn_h };
    let auto_scroll = Rect {
        x: status.x + status.w + gap * 2,
        y,
        w: auto_w,
        h: btn_h,
    };
    let finish = Rect {
        x: auto_scroll.x + auto_scroll.w + gap,
        y,
        w: btn_w,
        h: btn_h,
    };
    let cancel = Rect { x: finish.x + finish.w + gap, y, w: btn_w, h: btn_h };
    LongHudLayout {
        width: cancel.x + cancel.w + margin,
        height,
        status,
        auto_scroll,
        finish,
        cancel,
    }
}

/// 截图工具条的放置矩形：靠近选区鼠标释放点（`anchor`）。
/// - 小选区沿释放点所在的上/下半边优先放在选区外侧（下方/上方），水平方向贴近释放点并钳制在屏幕内；
/// - 选区较大（面积 ≥ 屏幕一半）或外侧都放不下且选区内部能容纳时，放在选区内部靠近释放点的
///   位置（优先释放点下方/上方，再回退到对应角落，并内缩 8 逻辑像素）；
/// - 工具条只绘制在浮层上，最终合成仍从原始截屏裁剪，不会进入保存的图片。
fn toolbar_layout_rect(
    sel: Rect,
    anchor: (i32, i32),
    total_w: i32,
    total_h: i32,
    screen_w: i32,
    screen_h: i32,
    scale: f32,
) -> Rect {
    const SCREEN_MARGIN: i32 = 4;
    let offset = (6.0 * scale).round() as i32;
    let inset = (8.0 * scale).round() as i32;
    let ax = anchor.0.clamp(sel.x, sel.x + sel.w);
    let ay = anchor.1.clamp(sel.y, sel.y + sel.h);
    let release_lower = ay >= sel.y + sel.h / 2;
    let area = sel.w as i64 * sel.h as i64;
    let screen_area = (screen_w as i64 * screen_h as i64).max(1);
    let large = area * 2 >= screen_area;
    let fits_below = sel.y + sel.h + offset + total_h <= screen_h - SCREEN_MARGIN;
    let fits_above = sel.y - offset - total_h >= SCREEN_MARGIN;
    let fits_inside = sel.w >= total_w + inset * 2 && sel.h >= total_h + inset * 2;
    let outside_y = if release_lower {
        if fits_below {
            Some(sel.y + sel.h + offset)
        } else if fits_above {
            Some(sel.y - total_h - offset)
        } else {
            None
        }
    } else if fits_above {
        Some(sel.y - total_h - offset)
    } else if fits_below {
        Some(sel.y + sel.h + offset)
    } else {
        None
    };
    let place_inside = fits_inside && (large || outside_y.is_none());
    let preferred_x = ax - total_w / 2;
    let (mut x, mut y) = if place_inside {
        let min_x = sel.x + inset;
        let max_x = sel.x + sel.w - total_w - inset;
        let min_y = sel.y + inset;
        let max_y = sel.y + sel.h - total_h - inset;
        let x = preferred_x.clamp(min_x, max_x.max(min_x));
        let below_y = ay + offset;
        let above_y = ay - offset - total_h;
        let y = if below_y >= min_y && below_y <= max_y {
            below_y
        } else if above_y >= min_y && above_y <= max_y {
            above_y
        } else if release_lower {
            max_y
        } else {
            min_y
        };
        (x, y)
    } else {
        let y = outside_y.unwrap_or(sel.y + sel.h + offset);
        (preferred_x, y)
    };
    if !place_inside {
        if x + total_w > screen_w - SCREEN_MARGIN {
            x = screen_w - total_w - SCREEN_MARGIN;
        }
        if y + total_h > screen_h - SCREEN_MARGIN {
            y = screen_h - total_h - SCREEN_MARGIN;
        }
    }
    x = x.clamp(
        SCREEN_MARGIN,
        (screen_w - total_w - SCREEN_MARGIN).max(SCREEN_MARGIN),
    );
    y = y.clamp(
        SCREEN_MARGIN,
        (screen_h - total_h - SCREEN_MARGIN).max(SCREEN_MARGIN),
    );
    Rect {
        x,
        y,
        w: total_w,
        h: total_h,
    }
}

/// 工具条最终位置：首次按选区与释放点计算；一旦记录过 `fixed_origin`（选区完成后），
/// 调整选区大小等后续重排都沿用该左上角，避免工具条跟着选区边缘来回跳动。
#[allow(clippy::too_many_arguments)]
fn toolbar_place_rect(
    sel: Rect,
    anchor: (i32, i32),
    fixed_origin: Option<(i32, i32)>,
    total_w: i32,
    total_h: i32,
    screen_w: i32,
    screen_h: i32,
    scale: f32,
) -> Rect {
    if let Some((x, y)) = fixed_origin {
        return Rect { x, y, w: total_w, h: total_h };
    }
    toolbar_layout_rect(sel, anchor, total_w, total_h, screen_w, screen_h, scale)
}

/// 长截图模式选区外侧的四条边框（本地坐标，位于选区之外，不进入抓屏矩形）。
fn long_border_strips(sel: Rect, border: i32) -> [Rect; 4] {
    [
        Rect { x: sel.x - border, y: sel.y - border, w: sel.w + border * 2, h: border },
        Rect { x: sel.x - border, y: sel.y + sel.h, w: sel.w + border * 2, h: border },
        Rect { x: sel.x - border, y: sel.y, w: border, h: sel.h },
        Rect { x: sel.x + sel.w, y: sel.y, w: border, h: sel.h },
    ]
}

/// 长截图选区四角 L 形标记尺寸：`(arm, thickness)`，按 DPI 缩放。
fn long_corner_metrics(scale: f32) -> (i32, i32) {
    let s = scale.max(0.5);
    let thickness = (4.0 * s).round().max(3.0) as i32;
    let arm = (16.0 * s).round().max(10.0) as i32;
    (arm, thickness)
}

/// 四角标记的窗口矩形（位于选区外侧，不覆盖选区内容；窗口内再用 L 形区域裁剪）。
fn long_corner_rects(sel: Rect, scale: f32) -> [(Corner, Rect); 4] {
    let (arm, t) = long_corner_metrics(scale);
    let size = arm + t;
    [
        (Corner::Nw, Rect { x: sel.x - t, y: sel.y - t, w: size, h: size }),
        (Corner::Ne, Rect { x: sel.x + sel.w - arm, y: sel.y - t, w: size, h: size }),
        (Corner::Sw, Rect { x: sel.x - t, y: sel.y + sel.h - arm, w: size, h: size }),
        (Corner::Se, Rect { x: sel.x + sel.w - arm, y: sel.y + sel.h - arm, w: size, h: size }),
    ]
}

/// L 形区域的两条臂（窗口本地坐标）：水平臂 + 垂直臂。
fn long_corner_arm_rects(corner: Corner, arm: i32, t: i32) -> (Rect, Rect) {
    let size = arm + t;
    match corner {
        Corner::Nw => (
            Rect { x: 0, y: 0, w: size, h: t },
            Rect { x: 0, y: 0, w: t, h: size },
        ),
        Corner::Ne => (
            Rect { x: 0, y: 0, w: size, h: t },
            Rect { x: arm, y: 0, w: t, h: size },
        ),
        Corner::Sw => (
            Rect { x: 0, y: arm, w: size, h: t },
            Rect { x: 0, y: 0, w: t, h: size },
        ),
        Corner::Se => (
            Rect { x: 0, y: arm, w: size, h: t },
            Rect { x: arm, y: 0, w: t, h: size },
        ),
    }
}

/// 长截图提示窗只给用户看，不能进入抓屏结果：`WDA_EXCLUDEFROMCAPTURE` 让 DWM 在
/// BitBlt/PrintWindow 等捕获通道中排除该窗口（显示底层真实页面内容），同时屏幕上照常可见。
/// 仅依赖「BitBlt 不带 CAPTUREBLT」在 Windows 11 DWM 下仍会抓到分层置顶窗，导致
/// 「上一屏已有」绿色遮罩被拼进最终长图；此调用失败时返回 false 由调用方兜底。
unsafe fn exclude_overlay_from_capture(hwnd: HWND) -> bool {
    !hwnd.0.is_null() && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok()
}

/// 创建长截图用的分层可穿透覆盖窗口（初始隐藏；区域/位置由浮层在长截图期间更新）。
unsafe fn create_long_overlay_window(
    class_name: &[u16],
    hinstance: HINSTANCE,
    alpha: u8,
    click_through: bool,
) -> Option<HWND> {
    // 重叠覆盖窗只做提示，必须穿透鼠标；四角/边缘需要接收拖拽改选区的鼠标消息，不能穿透。
    let mut ex_style =
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE;
    if click_through {
        ex_style |= WS_EX_TRANSPARENT;
    }
    let hwnd = CreateWindowExW(
        ex_style,
        PCWSTR(class_name.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        10,
        10,
        None,
        None,
        hinstance,
        None,
    )
    .ok()?;
    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    let _ = exclude_overlay_from_capture(hwnd);
    Some(hwnd)
}

/// 每次滚轮刻度（120）对应多少行由系统设置决定；WHEEL_PAGESCROLL / 0 表示整页/不滚动。
fn wheel_scroll_lines() -> u32 {
    unsafe {
        let mut lines: u32 = 3;
        let ok = SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some(&mut lines as *mut u32 as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if ok && lines > 0 {
            lines
        } else {
            3
        }
    }
}

/// 用滚轮增量估算页面纵向位移（物理像素）：不同应用行高/平滑滚动策略不同，
/// 该值只作为候选位移的预期提示，最终仍由选区像素行匹配确认。
fn estimate_wheel_shift_px(delta_abs: i32, scale: f32, selection_h: i32) -> u32 {
    estimate_wheel_shift_from_lines(delta_abs, scale, selection_h, wheel_scroll_lines())
}

fn estimate_wheel_shift_from_lines(
    delta_abs: i32,
    scale: f32,
    selection_h: i32,
    lines: u32,
) -> u32 {
    let notches = (delta_abs as f32 / 120.0).max(0.25);
    if lines == u32::MAX {
        return ((selection_h as f32 * 0.9).round().max(1.0)) as u32;
    }
    let lines = lines.max(1) as f32;
    let line_px = 20.0 * scale.max(0.5);
    ((notches * lines * line_px).round().max(1.0)) as u32
}

/// 自动滚动每次向下翻选区高度的约 1/3（至少 1px）。
/// 1/2 目标在部分应用实际每格像素大于估算时会一次性滚过可见区、失去重叠；
/// 1/3 目标在估算偏差与平滑滚动下仍保留足够重叠，实测后再由校准值收敛到该高度。
fn auto_scroll_target_shift(selection_h: i32) -> u32 {
    ((selection_h.max(1) as f32) / AUTO_SCROLL_TARGET_DIVISOR)
        .round()
        .max(1.0) as u32
}

/// 未校准时按系统滚轮行数/DPI 保守估算滚动目标像素所需的 wheel 增量（120 为一格）。
fn auto_scroll_initial_wheel_units(
    target_px: u32,
    scale: f32,
    selection_h: i32,
    lines: u32,
) -> f32 {
    let target = target_px.max(1) as f32;
    let s = scale.max(0.5);
    let units = if lines == u32::MAX {
        let page_px = (selection_h.max(1) as f32 * 0.9).max(1.0);
        target / page_px * 120.0
    } else {
        let px_per_notch = (lines.max(1) as f32 * AUTO_SCROLL_ASSUMED_LINE_PX * s)
            .max(AUTO_SCROLL_MIN_NOTCH_PX * s);
        target / px_per_notch * 120.0
    };
    units.clamp(AUTO_SCROLL_MIN_UNITS, AUTO_SCROLL_MAX_UNITS)
}

/// 计算自动滚动发送的 wheel 增量：有像素匹配实测的校准值（每 wheel 单位对应物理像素）
/// 时按校准值换算，否则按系统滚轮估算；不同应用滚动步长差异由校准自动收敛。
fn auto_scroll_wheel_units(
    target_px: u32,
    scale: f32,
    selection_h: i32,
    calibrated_px_per_unit: Option<f32>,
    lines: u32,
) -> f32 {
    if let Some(px_per_unit) = calibrated_px_per_unit.filter(|v| *v > 0.001) {
        return (target_px.max(1) as f32 / px_per_unit)
            .clamp(AUTO_SCROLL_MIN_UNITS, AUTO_SCROLL_MAX_UNITS);
    }
    auto_scroll_initial_wheel_units(target_px, scale, selection_h, lines)
}

/// 重叠覆盖区单帧高度演进：指数阻尼跟随目标，不瞬跳也不越过目标。
fn advance_overlap_rows(current: f32, target: f32, dt: f32) -> f32 {
    if (target - current).abs() <= 0.35 {
        return target;
    }
    let k = 1.0 - (-dt.clamp(0.001, 0.05) * 18.0).exp();
    current + (target - current) * k
}

/// 向系统注入纵向滚轮输入（负值向下滚动），位置取当前光标所在窗口。
/// 按每格 120 拆分为多次滚轮事件，避免单次超大 delta 被部分应用截断/忽略。
fn send_mouse_wheel(delta: i32) {
    let mut remaining = delta.unsigned_abs().min(120 * 40) as i32;
    let sign = delta.signum();
    let mut inputs = Vec::with_capacity((remaining / 120 + 1) as usize);
    while remaining > 0 {
        let chunk = remaining.min(120);
        inputs.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: (sign * chunk) as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        remaining -= chunk;
    }
    if !inputs.is_empty() {
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

struct LongShotState {
    stitcher: ScrollStitcher,
    screen_x: i32,
    screen_y: i32,
    width: i32,
    height: i32,
    last_poll_frame: Vec<u8>,
    last_poll_hash: u64,
    last_poll_sig: scrollshot::FrameSig,
    stable_polls: u8,
    last_attempt_hash: u64,
    /// 当前相对上一张已拼接帧的重叠行数（选区顶部「上一屏已有」区域）；None 表示未滚动或未匹配。
    overlap_rows: Option<i32>,
    /// 最近一次滚轮事件估算的预期位移（时间 + 物理像素），仅作为候选位移提示。
    wheel_hint: Option<(Instant, u32)>,
    status: String,
    status_ok: bool,
    esc_was_down: bool,
    hud_hover: Option<LongHudButton>,
    auto_state: AutoScrollState,
    /// 已发送自动滚轮时记录 (发送时间, 实际发送的 wheel 增量)，等待画面滚动并稳定后拼接。
    auto_sent: Option<(Instant, f32)>,
    /// 下一次允许发送自动滚轮的时间；None 表示当前等待响应中。
    auto_next_scroll_at: Option<Instant>,
    /// 连续未检测到滚动画面的次数；达到上限判定触底。
    auto_no_change_rounds: u8,
    /// 由像素匹配实测校准的位移：每 wheel 单位（delta=1）对应物理像素。
    auto_px_per_unit: Option<f32>,
    /// 点击「自动/继续」后短暂忽略鼠标输入，避免启动点击的抬起事件立刻把自动滚动暂停。
    auto_input_grace_until: Option<Instant>,
}

thread_local! {
    static LONG_HUD_PTR: Cell<*mut Overlay> = const { Cell::new(ptr::null_mut()) };
    /// 长截图低层鼠标滚轮/键盘钩子投递事件的浮层窗口句柄（0 表示未启用）。
    static LONG_WHEEL_TARGET: Cell<isize> = const { Cell::new(0) };
    /// 自动滚动进行中：钩子据此把任意用户键盘/鼠标输入投递为中断事件。
    static LONG_AUTO_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// 取色模式低层键盘钩子拦截 Shift 的浮层窗口句柄（0 表示未启用）。
    static PICK_SHIFT_TARGET: Cell<isize> = const { Cell::new(0) };
    /// 取色模式 Shift 是否已按下：只在首次按下时投递一次格式切换。
    static PICK_SHIFT_DOWN: Cell<bool> = const { Cell::new(false) };
}

/// 是否为 Shift 虚拟键（通用 Shift 与左右 Shift）。
fn is_shift_vk(vk: u32) -> bool {
    matches!(vk, 0x10 | 0xA0 | 0xA1)
}

/// 取色模式低层键盘钩子：在输入法之前吞掉 Shift 的按下/抬起，阻止输入法借 Shift 切换
/// 中英文；首次按下时投递格式切换消息。仅在浮层位于前台时拦截，避免影响其它程序。
unsafe extern "system" fn pick_keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let target = PICK_SHIFT_TARGET.with(|c| c.get());
        if target != 0 {
            let msg = wparam.0 as u32;
            if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
                let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                if is_shift_vk(info.vkCode) {
                    let fg = GetForegroundWindow();
                    if fg.0 as isize == target {
                        let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                        let was_down = PICK_SHIFT_DOWN.with(|c| c.replace(down));
                        if down && !was_down {
                            let _ = PostMessageW(
                                HWND(target as _),
                                WM_APP_PICK_SHIFT_FORMAT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        return LRESULT(1);
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// 低层鼠标钩子：滚轮增量投递给浮层用于即时抓帧/预期位移；自动滚动期间把真实鼠标输入
/// 投递为中断事件（忽略 SendInput 注入的自动滚轮），回调内只做 PostMessage，不做耗时操作。
unsafe extern "system" fn long_mouse_wheel_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let target = LONG_WHEEL_TARGET.with(|c| c.get());
        if target != 0 {
            let injected = info.flags & LLMHF_INJECTED != 0;
            if !injected
                && LONG_AUTO_ACTIVE.with(|c| c.get())
                && matches!(
                    msg,
                    WM_MOUSEMOVE
                        | WM_LBUTTONDOWN
                        | WM_LBUTTONUP
                        | WM_RBUTTONDOWN
                        | WM_RBUTTONUP
                        | WM_MBUTTONDOWN
                        | WM_MBUTTONUP
                        | WM_MOUSEWHEEL
                        | WM_MOUSEHWHEEL
                )
            {
                let _ = PostMessageW(
                    HWND(target as _),
                    WM_APP_LONG_USER_INPUT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            if msg == WM_MOUSEWHEEL {
                let delta = ((info.mouseData >> 16) & 0xFFFF) as i16 as i32;
                if delta != 0 {
                    let _ = PostMessageW(
                        HWND(target as _),
                        WM_APP_LONG_WHEEL,
                        WPARAM(delta as i16 as u16 as usize),
                        LPARAM(0),
                    );
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// 低层键盘钩子：自动滚动期间任意真实按键（非注入）都投递中断事件并立即返回。
unsafe extern "system" fn long_keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && LONG_AUTO_ACTIVE.with(|c| c.get()) {
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let injected = (info.flags.0 & LLKHF_INJECTED.0) != 0;
            if !injected {
                let target = LONG_WHEEL_TARGET.with(|c| c.get());
                if target != 0 {
                    let _ = PostMessageW(
                        HWND(target as _),
                        WM_APP_LONG_USER_INPUT,
                        WPARAM(info.vkCode as usize),
                        LPARAM(0),
                    );
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

struct Overlay {
    hwnd: HWND,
    opts: CaptureOptions,
    /// 录屏选区模式：不显示标注工具条，拖拽完成后直接回传选区并关闭。
    select_for_record: bool,
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    screen: Vec<u8>,
    // 字段声明顺序即 Drop 顺序：先释放 DC，再释放 DIB。
    back_dc: MemDc,
    back_dib: Dib,
    old_back_obj: HGDIOBJ,
    font: HFONT,
    ui_font: HFONT,
    ui_font_bold: HFONT,
    scale: f32,
    font_px: i32,
    sel: Option<Rect>,
    selecting: bool,
    sel_anchor: (i32, i32),
    tool: Tool,
    /// 进入取色模式前的工具；Some 表示取色模式激活，右键 / Esc 退出时恢复该工具。
    pick_prev_tool: Option<Tool>,
    /// 取色模式下光标在浮层客户区的采样位置；None 表示光标在窗口外/离开，不显示放大镜。
    pick_cursor: Option<(i32, i32)>,
    /// 取色模式 Shift 拦截用低层键盘钩子；进入取色时安装，退出 / 关闭时卸载。
    pick_key_hook: Option<HHOOK>,
    /// 进入取色模式前的输入法上下文；Some 表示取色期间已解除窗口的输入法绑定。
    pick_ime_context: Option<HIMC>,
    /// 取色模式当前色号格式（Shift 切换）：放大镜显示该格式，C / 左键复制该格式。
    pick_format: PickFormat,
    current_color: AnnotRgb,
    color_band_pos: f32,
    /// 最近使用的 3 个颜色（最新在前）。
    recent_colors: Vec<AnnotRgb>,
    stroke_logical: f32,
    annotations: Vec<Annotation>,
    undo_stack: Vec<Vec<Annotation>>,
    redo_stack: Vec<Vec<Annotation>>,
    draft: Option<Annotation>,
    text_input: Option<TextInput>,
    selected_ann: Option<usize>,
    move_drag: Option<MoveDrag>,
    resize_drag: Option<ResizeDrag>,
    /// 正在拖拽选区边缘/角修改选区（普通截图与长截图各自独立字段）。
    sel_resize_drag: Option<SelectionResizeDrag>,
    long_sel_resize: Option<SelectionResizeDrag>,
    slider_dragging: bool,
    color_slider_dragging: bool,
    ocr_available: bool,
    toolbar: Vec<ToolButton>,
    toolbar_dividers: Vec<Rect>,
    toolbar_bounds: Option<Rect>,
    hover: Option<ButtonAction>,
    /// 提示是否处于激活状态：首次悬停满 1 秒激活，此后所有按钮悬停立即提示；
    /// 光标离开按钮区域满 3 秒后退回未激活，需要重新悬停 1 秒触发。
    tooltip_armed: bool,
    /// 当前显示的按钮文字提示。
    tooltip_action: Option<ButtonAction>,
    /// 光标下可点选的窗口矩形（浮层客户区坐标，仅在尚未建立选区时存在）。
    hover_window: Option<Rect>,
    /// 按下鼠标时暂存的候选窗口：抬起前未发生拖动则选中整个窗口。
    pending_window: Option<Rect>,
    /// 本次框选开始时缓存的可见窗口矩形，用于拖动端点吸附到窗口边缘。
    snap_windows: Vec<Rect>,
    /// 本次框选按下时的原始光标位置，用于区分点击窗口与拖拽选区。
    click_origin: (i32, i32),
    /// 截图选区完成的时间，用于过滤紧随其后的合成复制快捷键。
    pointer_released_at: Option<Instant>,
    /// 截图选区完成时鼠标释放点（浮层客户区坐标），工具条据此贴近释放位置出现。
    sel_release: Option<(i32, i32)>,
    /// 工具条首次放置后锁定的左上角坐标（浮层客户区）：选区完成后再次调整选区大小时
    /// 工具条保持不动，只有重新框选新选区才清除并重新定位。
    toolbar_fixed_origin: Option<(i32, i32)>,
    /// 当前光标在浮层客户区的位置（用于线宽/颜色变化时即时刷新自定义画笔光标）。
    cursor: Option<(i32, i32)>,
    /// 缓存的自定义画笔光标（十字 + 中心笔画预览圆），键变化时重建并销毁旧光标。
    brush_cursor: Option<(BrushCursorKey, HCURSOR)>,
    /// 长截图模式使用的独立小型玻璃控制条窗口（独立窗口类，不进入冻结浮层绘制）。
    long_hud: HWND,
    /// 长截图模式显示在选区外侧的可穿透边框（4 条独立分层窗口，不拦截目标窗口鼠标）。
    long_borders: Vec<HWND>,
    /// 长截图选区四角 L 形框选标记（位于选区外侧，可穿透、不进入抓屏）。
    long_corners: Vec<HWND>,
    /// 长截图滚动时标记选区顶部「上一屏已有」区域的半透明遮罩窗口。
    long_overlap_tint: HWND,
    /// 「上一屏已有」区域底部的分界线窗口。
    long_overlap_line: HWND,
    /// 分界线旁的“上一屏已有”小标签窗口。
    long_overlap_label: HWND,
    /// 重叠区域高度动画：当前显示行数、目标行数、上一帧时间与是否已显示。
    long_overlap_anim_rows: f32,
    long_overlap_anim_target: f32,
    long_overlap_anim_last: Option<Instant>,
    long_overlap_visible: bool,
    long_overlap_rendered_rows: f32,
    /// 长截图期间安装的低层鼠标滚轮钩子；停止长截图时卸载。
    long_wheel_hook: Option<HHOOK>,
    /// 长截图期间安装的低层键盘钩子（自动滚动时拦截任意按键）；停止长截图时卸载。
    long_keyboard_hook: Option<HHOOK>,
    /// 正在进行的滚动长截图状态；None 表示普通截图模式。
    long_shot: Option<LongShotState>,
}

/// 把原图整屏写入后台缓冲并压暗（选区外遮罩）；直接复用背景缓冲，避免长期保留第三份全屏内存。
fn dim_screen_into(back: &mut [u8], screen: &[u8]) {
    let n = back.len().min(screen.len()) & !3;
    for off in (0..n).step_by(4) {
        let src = &screen[off..off + 4];
        back[off] = (src[0] as u32 * 118 / 255) as u8;
        back[off + 1] = (src[1] as u32 * 118 / 255) as u8;
        back[off + 2] = (src[2] as u32 * 126 / 255) as u8;
        back[off + 3] = 255;
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            if let Some(hook) = self.long_wheel_hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
            if let Some(hook) = self.long_keyboard_hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
            LONG_AUTO_ACTIVE.with(|c| c.set(false));
            LONG_WHEEL_TARGET.with(|c| c.set(0));
            if let Some(hook) = self.pick_key_hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
            PICK_SHIFT_TARGET.with(|c| c.set(0));
            PICK_SHIFT_DOWN.with(|c| c.set(false));
            if !self.long_hud.0.is_null() {
                let _ = DestroyWindow(self.long_hud);
                self.long_hud = HWND::default();
            }
            for h in [
                self.long_overlap_tint,
                self.long_overlap_line,
                self.long_overlap_label,
            ] {
                if !h.0.is_null() {
                    let _ = DestroyWindow(h);
                }
            }
            self.long_overlap_tint = HWND::default();
            self.long_overlap_line = HWND::default();
            self.long_overlap_label = HWND::default();
            for h in self.long_borders.drain(..).chain(self.long_corners.drain(..)) {
                if !h.0.is_null() {
                    let _ = DestroyWindow(h);
                }
            }
            if let Some((_, c)) = self.brush_cursor.take() {
                if !c.0.is_null() {
                    let _ = DestroyCursor(c);
                }
            }
            LONG_HUD_PTR.with(|c| c.set(ptr::null_mut()));
            gdi::restore_object(self.back_dc.0, self.old_back_obj);
            for f in [self.font, self.ui_font, self.ui_font_bold] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
    }
}

/// 自定义画笔光标缓存键：线宽、DPI 与当前颜色任一变化都需重建光标位图。
#[derive(Clone, Copy, PartialEq, Eq)]
struct BrushCursorKey {
    stroke_px: i32,
    scale_milli: i32,
    color: AnnotRgb,
}

/// 在预乘 BGRA 缓冲上叠加一个抗锯齿像素。
fn brush_cursor_blend(data: &mut [u8], size: i32, x: i32, y: i32, color: Rgba, cov: f32) {
    if x < 0 || y < 0 || x >= size || y >= size {
        return;
    }
    let a = (cov.clamp(0.0, 1.0) * (color.a as f32 / 255.0)).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let idx = ((y * size + x) * 4) as usize;
    let inv = 1.0 - a;
    data[idx] = (color.b as f32 * a + data[idx] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    data[idx + 1] = (color.g as f32 * a + data[idx + 1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    data[idx + 2] = (color.r as f32 * a + data[idx + 2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    data[idx + 3] = (a * 255.0 + data[idx + 3] as f32 * inv).round().clamp(0.0, 255.0) as u8;
}

fn brush_cursor_fill_rect(data: &mut [u8], size: i32, x0: f32, y0: f32, x1: f32, y1: f32, color: Rgba) {
    let px0 = (x0.floor() as i32 - 1).max(0);
    let py0 = (y0.floor() as i32 - 1).max(0);
    let px1 = (x1.ceil() as i32 + 1).min(size);
    let py1 = (y1.ceil() as i32 + 1).min(size);
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = (x1 - x0).abs() * 0.5;
    let hy = (y1 - y0).abs() * 0.5;
    for y in py0..py1 {
        let py = y as f32 + 0.5 - cy;
        for x in px0..px1 {
            let px = x as f32 + 0.5 - cx;
            let qx = px.abs() - hx;
            let qy = py.abs() - hy;
            let sd = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0);
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                brush_cursor_blend(data, size, x, y, color, cov);
            }
        }
    }
}

fn brush_cursor_fill_circle(data: &mut [u8], size: i32, cx: f32, cy: f32, radius: f32, color: Rgba) {
    if radius <= 0.0 {
        return;
    }
    let x0 = ((cx - radius).floor() as i32 - 1).max(0);
    let y0 = ((cy - radius).floor() as i32 - 1).max(0);
    let x1 = ((cx + radius).ceil() as i32 + 1).min(size);
    let y1 = ((cy + radius).ceil() as i32 + 1).min(size);
    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        for x in x0..x1 {
            let px = x as f32 + 0.5 - cx;
            let sd = (px * px + py * py).sqrt() - radius;
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov > 0.0 {
                brush_cursor_blend(data, size, x, y, color, cov);
            }
        }
    }
}

fn brush_cursor_stroke_circle(
    data: &mut [u8],
    size: i32,
    cx: f32,
    cy: f32,
    radius: f32,
    width: f32,
    color: Rgba,
) {
    if radius <= 0.0 || width <= 0.0 {
        return;
    }
    let half = width * 0.5;
    let x0 = ((cx - radius - half).floor() as i32 - 1).max(0);
    let y0 = ((cy - radius - half).floor() as i32 - 1).max(0);
    let x1 = ((cx + radius + half).ceil() as i32 + 1).min(size);
    let y1 = ((cy + radius + half).ceil() as i32 + 1).min(size);
    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        for x in x0..x1 {
            let px = x as f32 + 0.5 - cx;
            let sd = (px * px + py * py).sqrt() - radius;
            let cov = (0.5 - (sd.abs() - half)).clamp(0.0, 1.0);
            if cov > 0.0 {
                brush_cursor_blend(data, size, x, y, color, cov);
            }
        }
    }
}

/// 生成画笔预览光标位图（预乘 BGRA）与热点坐标。
///
/// 之前把预览圆画在浮层缓冲上由系统 IDC_CROSS 叠在最上层：系统十字对底图做反相，
/// 红圆与十字重合处会变成绿色，且圆只能跟随 WM_MOUSEMOVE 重绘而滞后于硬件光标。
/// 现在把白色十字（带深色描边）与当前粗细/颜色的圆合成到同一个光标位图：
/// 圆后绘制、覆盖在十字之上，由系统光标通道绘制，位置与十字严格同步且不反色。
fn render_brush_cursor_image(stroke_px: f32, scale: f32, color: AnnotRgb) -> (i32, i32, Vec<u8>) {
    let s = scale.max(0.5);
    let r = (stroke_px * 0.5).max(1.0);
    let ring_pad = (1.25 * s).max(1.0);
    let arm = (16.0 * s).max(r + ring_pad + 8.0 * s);
    let half = ((arm + 2.0 * s + 2.0).ceil() as i32).clamp(16, 126);
    let size = half * 2 + 1;
    let mut data = vec![0u8; (size as usize) * (size as usize) * 4];
    let cx = half as f32 + 0.5;
    let cy = half as f32 + 0.5;
    let core_w = (1.0 * s).max(1.0);
    let outline_w = (1.0 * s).max(1.0);
    let outline = Rgba::new(12, 14, 20, 235);
    let white = Rgba::opaque(255, 255, 255);
    let cross_w = core_w + 2.0 * outline_w;
    // 十字先画（深色描边垫底，白色十字芯叠上）。
    brush_cursor_fill_rect(
        &mut data,
        size,
        cx - arm - outline_w,
        cy - cross_w * 0.5,
        cx + arm + outline_w,
        cy + cross_w * 0.5,
        outline,
    );
    brush_cursor_fill_rect(
        &mut data,
        size,
        cx - cross_w * 0.5,
        cy - arm - outline_w,
        cx + cross_w * 0.5,
        cy + arm + outline_w,
        outline,
    );
    brush_cursor_fill_rect(&mut data, size, cx - arm, cy - core_w * 0.5, cx + arm, cy + core_w * 0.5, white);
    brush_cursor_fill_rect(&mut data, size, cx - core_w * 0.5, cy - arm, cx + core_w * 0.5, cy + arm, white);
    // 圆最后绘制，整圆填充当前画笔颜色，覆盖十字中心；边缘按底色明暗作对比描边。
    let lum = 299 * color.r as u32 + 587 * color.g as u32 + 114 * color.b as u32;
    let ring = if lum > 150_000 {
        Rgba::new(20, 24, 32, 235)
    } else {
        Rgba::new(255, 255, 255, 240)
    };
    brush_cursor_fill_circle(&mut data, size, cx, cy, r + ring_pad, Rgba::new(0, 0, 0, 165));
    brush_cursor_fill_circle(&mut data, size, cx, cy, r, Rgba::opaque(color.r, color.g, color.b));
    brush_cursor_stroke_circle(&mut data, size, cx, cy, r, ring_pad, ring);
    (size, half, data)
}

/// 由像素缓冲创建透明度光标；热点位于位图中心（半宽/半高取整像素）。
unsafe fn create_brush_cursor(stroke_px: f32, scale: f32, color: AnnotRgb) -> Option<HCURSOR> {
    let (size, hotspot, pixels) = render_brush_cursor_image(stroke_px, scale, color);
    let mut dib = Dib::new(size, size)?;
    dib.as_mut_slice().copy_from_slice(&pixels);
    // 1bpp 掩码全 0：现代 Windows 以 32bpp 颜色位图的 alpha 通道做透明混合，掩码只需合法存在。
    let mask_stride = (size as usize).div_ceil(16) * 2;
    let mask_bits = vec![0u8; mask_stride * size as usize];
    let mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr().cast()));
    if mask.0.is_null() {
        return None;
    }
    let info = ICONINFO {
        fIcon: false.into(),
        xHotspot: hotspot as u32,
        yHotspot: hotspot as u32,
        hbmMask: mask,
        hbmColor: dib.bmp,
    };
    let icon = CreateIconIndirect(&info);
    let _ = DeleteObject(HGDIOBJ(mask.0));
    match icon {
        Ok(h) if !h.0.is_null() => Some(HCURSOR(h.0)),
        _ => None,
    }
}

unsafe fn make_font(px: i32, weight: i32) -> HFONT {
    let face = wutil::wide("Microsoft YaHei UI");
    CreateFontW(
        -px.max(8),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
        PCWSTR(face.as_ptr()),
    )
}

/// 把整屏 BGRA 上 `sel` 区域裁剪出来，并用 GDI 在临时 DIBSection 上合成全部标注（输出 alpha=255）。
///
/// 标注坐标与 `sel` 同为浮层客户区坐标。
#[allow(clippy::too_many_arguments)]
pub(crate) fn compose_annotated_region(
    screen: &[u8],
    screen_w: i32,
    screen_h: i32,
    sel: Rect,
    annotations: &[Annotation],
    font: HFONT,
    stroke: i32,
    scale: f32,
) -> Option<ImageBuf> {
    let _ = stroke; // 兼容旧签名：线宽现由每条标注自身携带。
    if sel.w <= 0 || sel.h <= 0 || screen_w <= 0 || screen_h <= 0 {
        return None;
    }
    let w = sel.w;
    let h = sel.h;
    if screen.len() < (screen_w as usize) * (screen_h as usize) * 4 {
        return None;
    }
    let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
    {
        let src_stride = (screen_w as usize) * 4;
        let dst_stride = (w as usize) * 4;
        let sx = sel.x.max(0);
        let ex = (sel.x + w).min(screen_w);
        if ex > sx {
            let copy_bytes = (ex - sx) as usize * 4;
            for row in 0..h {
                let sy = sel.y + row;
                if sy < 0 || sy >= screen_h {
                    continue;
                }
                let src_off = (sy as usize) * src_stride + (sx as usize) * 4;
                let dst_off = (row as usize) * dst_stride + ((sx - sel.x) as usize) * 4;
                data[dst_off..dst_off + copy_bytes].copy_from_slice(&screen[src_off..src_off + copy_bytes]);
            }
        }
    }
    if !annotations.is_empty() {
        // 形状标注用自绘抗锯齿 SDF 画布合成，避免 GDI 折线/椭圆/多边形的明显锯齿；
        // 文本标注仍交给 GDI（系统字体抗锯齿 + 复杂字形排版）。
        {
            let mut canvas = Canvas::new(&mut data, w, h);
            for a in annotations {
                if matches!(a, Annotation::Mosaic { .. }) {
                    canvas.apply_mosaic(a, screen, screen_w, screen_h, (-sel.x, -sel.y), (sel.x, sel.y));
                } else {
                    canvas.draw_annotation_aa(a, -sel.x, -sel.y, scale);
                }
            }
        }
        let has_text = annotations
            .iter()
            .any(|a| matches!(a, Annotation::Text { .. } | Annotation::Number { .. }));
        if has_text {
            if let Some(mut dib) = Dib::new(w, h) {
                if let Some(dc) = MemDc::new() {
                    if let Some(old) = gdi::select_object(dc.0, HGDIOBJ(dib.bmp.0)) {
                        unsafe {
                            dib.as_mut_slice().copy_from_slice(&data);
                            for a in annotations {
                                if matches!(a, Annotation::Text { .. } | Annotation::Number { .. }) {
                                    draw::draw_annotation(dc.0, a, -sel.x, -sel.y, font, scale);
                                }
                            }
                            let _ = GdiFlush();
                            data.copy_from_slice(dib.as_slice());
                            gdi::restore_object(dc.0, old);
                        }
                    }
                }
            }
        }
    }
    for px in data.chunks_exact_mut(4) {
        px[3] = 255;
    }
    ImageBuf::from_bgra(data, w as u32, h as u32).ok()
}

impl Overlay {
    /// 批注工具（非文字、未在拖拽/缩放/移动、非录屏选区）且选区已建立时显示画笔预览圆。
    fn brush_preview_enabled(&self) -> bool {
        !self.selecting
            && !self.select_for_record
            && !self.toolbar.is_empty()
            && self.text_input.is_none()
            && matches!(
                self.tool,
                Tool::Rect | Tool::Circle | Tool::Arrow | Tool::Freehand
            )
            && self.move_drag.is_none()
            && self.resize_drag.is_none()
            && !self.slider_dragging
            && !self.color_slider_dragging
    }

    /// 光标位于选区内、避开工具条/缩放手柄/已有标注时，返回预览圆需要重绘的包围盒。
    fn brush_preview_rect_at(&self, cx: i32, cy: i32) -> Option<Rect> {
        if !self.brush_preview_enabled() {
            return None;
        }
        let sel = self.sel?;
        if !rect_contains(sel, cx, cy) {
            return None;
        }
        if self.toolbar_hit(cx, cy).is_some() {
            return None;
        }
        if self.handle_hit(cx, cy).is_some() {
            return None;
        }
        if self.hit_annotation(cx, cy).is_some() {
            return None;
        }
        let pad = (self.stroke() as f32 * 0.5 + 4.0 * self.scale.max(0.5) + 2.0).ceil() as i32;
        Some(Rect {
            x: cx - pad,
            y: cy - pad,
            w: pad * 2 + 1,
            h: pad * 2 + 1,
        })
    }

    /// 线宽/颜色/工具变化后立即用新参数重建并应用当前光标位置的自定义画笔光标，无需移动鼠标。
    fn invalidate_brush_preview(&mut self) {
        if let Some((cx, cy)) = self.cursor {
            let _ = self.apply_cursor(cx, cy);
        }
    }

    fn new(hwnd: HWND, screen: CapturedScreen, opts: CaptureOptions, select_for_record: bool) -> Option<Overlay> {
        if screen.width <= 0 || screen.height <= 0 {
            return None;
        }
        let scale = wutil::dpi_scale_for_window(hwnd);
        let back_dc = MemDc::new()?;
        let back_dib = Dib::new(screen.width, screen.height)?;
        let old_back_obj = gdi::select_object(back_dc.0, HGDIOBJ(back_dib.bmp.0))?;
        let font_px = ((18.0 * scale).round() as i32).max(10);
        let ui_px = ((14.0 * scale).round() as i32).max(10);
        let (font, ui_font, ui_font_bold) = unsafe {
            (
                make_font(font_px, FW_NORMAL.0 as i32),
                make_font(ui_px, FW_BOLD.0 as i32),
                make_font(ui_px, FW_HEAVY.0 as i32),
            )
        };
        Some(Overlay {
            hwnd,
            opts,
            select_for_record,
            ox: screen.origin_x,
            oy: screen.origin_y,
            w: screen.width,
            h: screen.height,
            screen: screen.bgra,
            back_dc,
            back_dib,
            old_back_obj,
            font,
            ui_font,
            ui_font_bold,
            scale,
            font_px,
            sel: None,
            selecting: false,
            sel_anchor: (0, 0),
            tool: Tool::Rect,
            pick_prev_tool: None,
            pick_cursor: None,
            pick_format: PickFormat::Hex,
            pick_key_hook: None,
            pick_ime_context: None,
            current_color: PRESET_COLORS[0],
            color_band_pos: nearest_color_band_pos(PRESET_COLORS[0]),
            recent_colors: vec![PRESET_COLORS[0], PRESET_COLORS[1], PRESET_COLORS[2]],
            stroke_logical: DEFAULT_STROKE_LOGICAL,
            annotations: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            draft: None,
            text_input: None,
            selected_ann: None,
            move_drag: None,
            resize_drag: None,
            sel_resize_drag: None,
            long_sel_resize: None,
            slider_dragging: false,
            color_slider_dragging: false,
            ocr_available: !select_for_record && ocr::is_available(),
            toolbar: Vec::new(),
            toolbar_dividers: Vec::new(),
            toolbar_bounds: None,
            hover: None,
            tooltip_armed: false,
            tooltip_action: None,
            hover_window: None,
            pending_window: None,
            snap_windows: Vec::new(),
            click_origin: (0, 0),
            pointer_released_at: None,
            sel_release: None,
            toolbar_fixed_origin: None,
            cursor: None,
            brush_cursor: None,
            long_hud: HWND::default(),
            long_borders: Vec::new(),
            long_corners: Vec::new(),
            long_overlap_tint: HWND::default(),
            long_overlap_line: HWND::default(),
            long_overlap_label: HWND::default(),
            long_overlap_anim_rows: 0.0,
            long_overlap_anim_target: 0.0,
            long_overlap_anim_last: None,
            long_overlap_visible: false,
            long_overlap_rendered_rows: 0.0,
            long_wheel_hook: None,
            long_keyboard_hook: None,
            long_shot: None,
        })
    }

    fn stroke(&self) -> i32 {
        let s = self.scale.max(0.5);
        (self.stroke_logical * s).round().clamp(1.0, 128.0) as i32
    }

    fn current_color(&self) -> AnnotRgb {
        self.current_color
    }

    fn action_active(&self, action: ButtonAction) -> bool {
        match action {
            ButtonAction::Tool(t) => t == self.tool,
            ButtonAction::Color(i) => {
                self.recent_colors.get(i).copied() == Some(self.current_color)
            }
            _ => false,
        }
    }

    fn button_disabled(&self, action: ButtonAction) -> bool {
        match action {
            ButtonAction::Undo => self.undo_stack.is_empty(),
            ButtonAction::Redo => self.redo_stack.is_empty(),
            _ => false,
        }
    }

    // ----- 取色模式 -----------------------------------------------------

    /// 取色模式是否激活：已建立选区且当前工具为取色（进入时记录了待恢复的工具）。
    fn is_picking(&self) -> bool {
        routes_click_to_eyedropper(self.tool, self.sel.is_some(), self.pick_prev_tool)
    }

    /// 切入取色模式：记录原工具，清除选中/拖拽/文字输入状态，按当前光标初始化放大镜。
    fn enter_pick_mode(&mut self) {
        if self.sel.is_none() {
            return;
        }
        if self.tool != Tool::PickColor {
            self.pick_prev_tool = Some(self.tool);
        }
        self.tool = Tool::PickColor;
        self.pick_format = PickFormat::Hex;
        self.select_annotation(None);
        self.draft = None;
        self.move_drag = None;
        self.resize_drag = None;
        self.sel_resize_drag = None;
        self.slider_dragging = false;
        self.color_slider_dragging = false;
        let (sx, sy) = wutil::cursor_pos();
        let (cx, cy) = (sx - self.ox, sy - self.oy);
        self.cursor = Some((cx, cy));
        self.pick_cursor = (cx >= 0 && cy >= 0 && cx < self.w && cy < self.h).then_some((cx, cy));
        self.invalidate(None);
        self.invalidate_toolbar();
        self.set_pick_shift_intercept(true);
        let _ = self.apply_cursor(cx, cy);
    }

    /// 退出取色模式并恢复进入前的工具（右键 / Esc / 切换其它工具时调用），不关闭浮层。
    fn exit_pick_mode(&mut self) {
        if self.tool != Tool::PickColor && self.pick_prev_tool.is_none() {
            return;
        }
        self.set_pick_shift_intercept(false);
        self.tool = self.pick_prev_tool.take().unwrap_or(Tool::Rect);
        self.pick_cursor = None;
        self.invalidate(None);
        self.invalidate_toolbar();
        if let Some((cx, cy)) = self.cursor {
            let _ = self.apply_cursor(cx, cy);
        }
    }

    /// 取色模式开启/关闭 Shift 拦截：解除窗口输入法上下文（防止 Shift 切换中英文），
    /// 并安装低层键盘钩子吞掉 Shift 按下/抬起（防止输入法在消息到达前就切换）。
    fn set_pick_shift_intercept(&mut self, enable: bool) {
        if enable {
            if self.pick_ime_context.is_none() {
                let prev = unsafe { ImmAssociateContext(self.hwnd, HIMC(ptr::null_mut())) };
                self.pick_ime_context = Some(prev);
            }
            PICK_SHIFT_TARGET.with(|c| c.set(self.hwnd.0 as isize));
            PICK_SHIFT_DOWN.with(|c| c.set(false));
            if self.pick_key_hook.is_none() {
                let hinstance = wutil::module_instance();
                if let Ok(hook) = unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(pick_keyboard_hook), hinstance, 0)
                } {
                    self.pick_key_hook = Some(hook);
                }
            }
        } else {
            PICK_SHIFT_TARGET.with(|c| c.set(0));
            PICK_SHIFT_DOWN.with(|c| c.set(false));
            if let Some(hook) = self.pick_key_hook.take() {
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
            }
            if let Some(prev) = self.pick_ime_context.take() {
                unsafe {
                    let _ = ImmAssociateContext(self.hwnd, prev);
                }
            }
        }
    }

    /// 当前取色采样位置与颜色（始终读冻结原始截屏 `self.screen`，不是压暗后的缓冲）。
    fn pick_sample(&self) -> Option<PickSample> {
        let cursor = self.pick_cursor?;
        let rgb = sample_screen_pixel(&self.screen, self.w, self.h, cursor.0, cursor.1)?;
        Some((cursor, rgb))
    }

    /// 按当前 DPI、当前格式色号与快捷键提示尺寸计算放大镜与标签布局。
    fn loupe_layout_for(&self, cursor: (i32, i32), rgb: (u8, u8, u8)) -> LoupeLayout {
        let value = self.pick_format.format(rgb);
        let hint = craftools_core::i18n::translate(PICK_HINT_TEXT);
        let (w1, h1) = unsafe { draw::measure_text(self.back_dc.0, self.ui_font, &value) };
        let (w2, h2) = unsafe { draw::measure_text(self.back_dc.0, self.ui_font, &hint) };
        let line_h = if h1.max(h2) > 0 {
            h1.max(h2)
        } else {
            (14.0 * self.scale).round().max(10.0) as i32
        };
        let line_gap = (2.0 * self.scale).round().max(1.0) as i32;
        let label_w = w1.max(w2).max(1);
        loupe_layout(cursor, self.w, self.h, self.scale, label_w, line_h, line_gap)
    }

    /// Shift 切换取色格式（十六进制 ↔ RGB），并只重绘放大镜区域。
    fn toggle_pick_format(&mut self) {
        self.pick_format = self.pick_format.toggled();
        if let Some((cursor, rgb)) = self.pick_sample() {
            let layout = self.loupe_layout_for(cursor, rgb);
            let area = inflate_rect(union_rect(layout.frame, layout.label), 6);
            self.invalidate_clamped(area);
        }
    }

    /// 更新取色采样位置，并只失效旧/新放大镜覆盖区。
    fn set_pick_cursor(&mut self, pos: Option<(i32, i32)>) {
        if self.pick_cursor == pos {
            return;
        }
        let old = self.pick_cursor;
        self.pick_cursor = pos;
        let mut dirty: Option<Rect> = None;
        for p in [old, pos].into_iter().flatten() {
            if let Some(rgb) = sample_screen_pixel(&self.screen, self.w, self.h, p.0, p.1) {
                let layout = self.loupe_layout_for(p, rgb);
                let area = inflate_rect(union_rect(layout.frame, layout.label), 6);
                dirty = Some(match dirty {
                    Some(u) => union_rect(u, area),
                    None => area,
                });
            }
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(d);
        }
    }

    /// 取色模式下左键 / C 键：从冻结截屏采样光标像素并按当前格式（Shift 切换）复制色号。
    /// 取色后保持取色工具激活，不退出浮层、不复制截图。
    fn pick_color_at(&mut self, cx: i32, cy: i32) {
        let Some(rgb) = sample_screen_pixel(&self.screen, self.w, self.h, cx, cy) else {
            return;
        };
        let text = self.pick_format.format(rgb);
        match clipboard::copy_text_to_clipboard(self.hwnd, &text) {
            Ok(()) => {
                let msg = format!("已复制 {text}");
                self.notify_action(true, &msg);
            }
            Err(e) => {
                let msg = format!("复制颜色失败: {e:#}");
                self.notify_action(false, &msg);
            }
        }
        self.pointer_released_at = Some(Instant::now());
    }

    /// 取色模式下按 C：复制当前采样位置按当前格式显示的色号。
    fn copy_picked_color(&mut self) {
        if let Some((cursor, _)) = self.pick_sample() {
            self.pick_color_at(cursor.0, cursor.1);
        }
    }

    /// 在抗锯齿画布上绘制放大镜（9×9 原始像素放大 + 网格 + 中心十字）与玻璃标签底板。
    fn paint_loupe(&self, c: &mut Canvas, layout: &LoupeLayout, cursor: (i32, i32)) {
        let s = self.scale;
        let f = layout.frame;
        let radius = (7.0 * s).min(f.w as f32 * 0.5);
        c.fill_rounded_rect(
            Rect { x: f.x, y: f.y + (2.0 * s).round() as i32, ..f },
            radius,
            Rgba::new(0, 0, 0, 80),
        );
        c.fill_rounded_rect(f, radius, Rgba::new(20, 25, 38, 246));
        let (ix, iy) = layout.inner_origin();
        for row in 0..LOUPE_GRID_N {
            for col in 0..LOUPE_GRID_N {
                let sx = cursor.0 + col - LOUPE_HALF;
                let sy = cursor.1 + row - LOUPE_HALF;
                let color = match sample_screen_pixel(&self.screen, self.w, self.h, sx, sy) {
                    Some((r, g, b)) => Rgba::opaque(r, g, b),
                    None => Rgba::new(74, 82, 98, 255),
                };
                c.fill_rect(
                    Rect {
                        x: ix + col * layout.cell,
                        y: iy + row * layout.cell,
                        w: layout.cell,
                        h: layout.cell,
                    },
                    color,
                );
            }
        }
        let inner_side = layout.cell * LOUPE_GRID_N;
        let grid_line = Rgba::new(255, 255, 255, 34);
        for i in 1..LOUPE_GRID_N {
            let lx = ix + i * layout.cell;
            c.fill_rect(Rect { x: lx, y: iy, w: 1, h: inner_side }, grid_line);
            let ly = iy + i * layout.cell;
            c.fill_rect(Rect { x: ix, y: ly, w: inner_side, h: 1 }, grid_line);
        }
        // 中心采样格：白色外框 + 强调色内框 + 十字线。
        let center = Rect {
            x: ix + LOUPE_HALF * layout.cell,
            y: iy + LOUPE_HALF * layout.cell,
            w: layout.cell,
            h: layout.cell,
        };
        let frame_line = (1.5 * s).round().max(1.0) as i32;
        c.stroke_rect(inflate_rect(center, 1), frame_line, Rgba::new(255, 255, 255, 230));
        c.stroke_rect(center, frame_line, Rgba::new(104, 150, 255, 255));
        let cx = center.x as f32 + layout.cell as f32 * 0.5;
        let cy = center.y as f32 + layout.cell as f32 * 0.5;
        let half = layout.cell as f32 * 0.5;
        c.stroke_segment(cx - half, cy, cx + half, cy, 1.0, Rgba::new(255, 255, 255, 200));
        c.stroke_segment(cx, cy - half, cx, cy + half, 1.0, Rgba::new(255, 255, 255, 200));
        c.stroke_rounded_rect(f, radius, (1.0 * s).max(1.0), Rgba::new(255, 255, 255, 110));
        self.paint_glass_pill(c, layout.label);
    }

    /// 在放大镜标签上用 GDI 绘制当前格式的色号（第一行）与快捷键提示（第二行）。
    fn draw_loupe_content(&self, hdc: HDC) {
        let Some(((cx, cy), sampled)) = self.pick_sample() else {
            return;
        };
        let layout = self.loupe_layout_for((cx, cy), sampled);
        let value = self.pick_format.format(sampled);
        let hint = craftools_core::i18n::translate(PICK_HINT_TEXT);
        unsafe {
            let x = layout.label.x + layout.pad_x;
            let y1 = layout.label.y + layout.pad_y;
            draw::draw_text_line(hdc, x, y1, &value, self.ui_font, rgb(255, 255, 255));
            let y2 = y1 + layout.line_h + layout.line_gap;
            draw::draw_text_line(hdc, x, y2, &hint, self.ui_font, rgb(176, 190, 212));
        }
    }

    // ----- 绘制 ---------------------------------------------------------

    fn paint(&mut self, hwnd: HWND) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                self.compose_back();
                let _ = BitBlt(hdc, 0, 0, self.w, self.h, self.back_dc.0, 0, 0, SRCCOPY);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// 把整帧合成到后台 DIB（暗色遮罩 + 选区亮图 + 标注 + 圆角玻璃控件）。
    fn compose_back(&self) {
        let w = self.w as usize;
        let back_ptr = self.back_dib.bits;
        let back_len = self.back_dib.byte_len();
        unsafe {
            // 先冲刷上一帧的 GDI 批处理，再直接写 DIB 内存。
            let _ = GdiFlush();
            {
                let back = std::slice::from_raw_parts_mut(back_ptr, back_len);
                dim_screen_into(back, &self.screen);
                if let Some(sel) = self.sel {
                    let sx = sel.x.clamp(0, self.w) as usize;
                    let sy = sel.y.clamp(0, self.h) as usize;
                    let ex = (sel.x + sel.w).clamp(0, self.w) as usize;
                    let ey = (sel.y + sel.h).clamp(0, self.h) as usize;
                    if ex > sx && ey > sy {
                        let row_bytes = (ex - sx) * 4;
                        for row in sy..ey {
                            let off = (row * w + sx) * 4;
                            back[off..off + row_bytes]
                                .copy_from_slice(&self.screen[off..off + row_bytes]);
                        }
                    }
                }
            }

            // 形状标注用自绘抗锯齿画布直接写入 DIB 内存；文本标注仍用 GDI 叠在其上，
            // 正在编辑的文字由输入框接管绘制，避免重影。
            let editing = self.text_input.as_ref().and_then(|t| t.editing_index);
            {
                let back = std::slice::from_raw_parts_mut(back_ptr, back_len);
                let mut canvas = Canvas::new(back, self.w, self.h);
                for (i, a) in self.annotations.iter().enumerate() {
                    if editing == Some(i) || matches!(a, Annotation::Text { .. }) {
                        continue;
                    }
                    if matches!(a, Annotation::Mosaic { .. }) {
                        canvas.apply_mosaic(a, &self.screen, self.w, self.h, (0, 0), (0, 0));
                    } else {
                        canvas.draw_annotation_aa(a, 0, 0, self.scale);
                    }
                }
                if let Some(d) = &self.draft {
                    if !matches!(d, Annotation::Text { .. }) {
                        if matches!(d, Annotation::Mosaic { .. }) {
                            canvas.apply_mosaic(d, &self.screen, self.w, self.h, (0, 0), (0, 0));
                        } else {
                            canvas.draw_annotation_aa(d, 0, 0, self.scale);
                        }
                    }
                }
            }
            let hdc = self.back_dc.0;
            for (i, a) in self.annotations.iter().enumerate() {
                if editing == Some(i)
                    || !matches!(a, Annotation::Text { .. } | Annotation::Number { .. })
                {
                    continue;
                }
                draw::draw_annotation(hdc, a, 0, 0, self.font, self.scale);
            }
            if let Some(d) = &self.draft {
                if matches!(d, Annotation::Text { .. } | Annotation::Number { .. }) {
                    draw::draw_annotation(hdc, d, 0, 0, self.font, self.scale);
                }
            }
            let _ = GdiFlush();

            // 再用自绘抗锯齿画布绘制玻璃风格控件底板（选区框、手柄、提示胶囊、输入框、工具条）。
            {
                let back = std::slice::from_raw_parts_mut(back_ptr, back_len);
                let mut canvas = Canvas::new(back, self.w, self.h);
                self.paint_chrome(&mut canvas);
            }

            // 文字、图标与光标用 GDI 叠在底板上。
            if let Some(t) = &self.text_input {
                self.draw_text_input_content(hdc, t);
            }
            if let Some(sel) = self.sel {
                self.draw_size_hint_text(hdc, sel);
                if !self.selecting && !self.toolbar.is_empty() {
                    self.draw_toolbar_content(hdc);
                }
            } else {
                self.draw_hint_text(hdc);
            }
            // 取色放大镜的两行颜色文本叠在放大镜底板之上。
            self.draw_loupe_content(hdc);
            let _ = GdiFlush();
        }
    }

    /// 悬浮胶囊玻璃（尺寸提示/操作提示）：与主界面共享 Liquid Glass 材质语言。
    fn paint_glass_pill(&self, c: &mut Canvas, rect: Rect) {
        let radius = (rect.h as f32 * 0.5).max(6.0);
        let s = self.scale.max(1.0);
        // 柔和落影
        c.fill_rounded_rect(
            Rect { x: rect.x, y: rect.y + (1.5 * s).round() as i32, ..rect },
            radius,
            Rgba::new(0, 0, 0, 28),
        );
        // 低对比度纵向渐变底板
        c.fill_rounded_rect_gradient(
            rect,
            radius,
            Rgba::new(46, 58, 90, 226),
            Rgba::new(22, 30, 52, 236),
            true,
        );
        // 顶部镜面高光带
        let top_h = ((rect.h as f32) * 0.55).max(1.0) as i32;
        c.fill_rounded_rect_gradient(
            Rect { x: rect.x + 1, y: rect.y + 1, w: rect.w - 2, h: top_h },
            (radius - 1.0).max(1.0),
            Rgba::new(255, 255, 255, 34),
            Rgba::new(255, 255, 255, 0),
            true,
        );
        // 左上方向性镜头高光条
        let streak_w = ((rect.w as f32) * 0.34).clamp(8.0, 120.0) as i32;
        let streak = Rect {
            x: rect.x + radius as i32 + 4,
            y: rect.y + 1,
            w: streak_w,
            h: (1.5 * s).round().max(1.0) as i32,
        };
        if streak.x + streak.w < rect.x + rect.w - 6 && rect.w > 40 {
            c.fill_rounded_rect_gradient(
                streak,
                1.0,
                Rgba::new(255, 255, 255, 120),
                Rgba::new(255, 255, 255, 0),
                false,
            );
        }
        // 冷色环境折射边 + 内侧柔亮边
        c.stroke_rounded_rect(rect, radius, 1.0, Rgba::new(150, 182, 238, 96));
        c.stroke_rounded_rect(rect, radius, 1.0, Rgba::new(255, 255, 255, 46));
    }

    /// 自绘全部控件底板（圆角玻璃风格，与主界面统一）。
    fn slider_track_rect(&self, b: &ToolButton) -> Rect {
        let pad = (7.0 * self.scale).round() as i32;
        let val_w = (26.0 * self.scale).round() as i32;
        let h = (5.0 * self.scale).round().max(3.0) as i32;
        Rect {
            x: b.rect.x + pad,
            y: b.rect.y + (b.rect.h - h) / 2,
            w: (b.rect.w - pad - val_w).max(12),
            h,
        }
    }

    fn paint_width_slider(&self, c: &mut Canvas, b: &ToolButton) {
        let track = self.slider_track_rect(b);
        let radius = track.h as f32 * 0.5;
        c.fill_rounded_rect(track, radius, Rgba::new(255, 255, 255, 48));
        let t = ((self.stroke_logical - MIN_STROKE_LOGICAL)
            / (MAX_STROKE_LOGICAL - MIN_STROKE_LOGICAL))
            .clamp(0.0, 1.0);
        let fill_w = ((track.w as f32) * t).round() as i32;
        if fill_w > 0 {
            c.fill_rounded_rect(
                Rect { w: fill_w.max(track.h), ..track },
                radius,
                Rgba::new(104, 150, 255, 238),
            );
        }
        let kx = track.x as f32 + track.w as f32 * t;
        let ky = track.y as f32 + track.h as f32 * 0.5;
        let kr = (6.0 * self.scale).round().max(5.0);
        c.fill_circle(kx, ky + 1.0, kr + 1.0, Rgba::new(0, 0, 0, 46));
        c.fill_circle(kx, ky, kr, Rgba::opaque(104, 150, 255));
        c.fill_circle(kx, ky, (kr * 0.55).max(2.0), Rgba::opaque(248, 251, 255));
    }

    fn color_slider_track_rect(&self, b: &ToolButton) -> Rect {
        let pad = (7.0 * self.scale).round() as i32;
        let h = (10.0 * self.scale).round().max(6.0) as i32;
        Rect {
            x: b.rect.x + pad,
            y: b.rect.y + (b.rect.h - h) / 2,
            w: (b.rect.w - pad * 2).max(16),
            h,
        }
    }

    fn paint_color_slider(&self, c: &mut Canvas, b: &ToolButton) {
        let track = self.color_slider_track_rect(b);
        let radius = track.h as f32 * 0.5;
        // 外圈浅色轮廓 + 内部黑→彩色→白多色标渐变，让黑白两端在深色工具条上也清晰可见。
        c.stroke_rounded_rect(
            inflate_rect(track, 1),
            radius + 1.0,
            1.0,
            Rgba::new(255, 255, 255, 58),
        );
        c.fill_rounded_rect_hgradient_stops(track, radius, COLOR_BAND_RGBA_STOPS);
        let t = self.color_band_pos.clamp(0.0, 1.0);
        let kx = track.x as f32 + track.w as f32 * t;
        let ky = track.y as f32 + track.h as f32 * 0.5;
        let kr = (6.5 * self.scale).round().max(5.0);
        let cur = self.current_color;
        c.fill_circle(kx, ky + 1.0, kr + 1.5, Rgba::new(0, 0, 0, 70));
        c.fill_circle(kx, ky, kr, Rgba::opaque(cur.r, cur.g, cur.b));
        c.stroke_circle(kx, ky, kr, (1.6 * self.scale).max(1.2), Rgba::new(255, 255, 255, 235));
    }

    fn paint_chrome(&self, c: &mut Canvas) {
        let s = self.scale;
        let Some(sel) = self.sel else {
            // 未框选时高亮光标下的顶层窗口，单击即可选中整个窗口。
            if let Some(hw) = self.hover_window {
                let bw = (2.0 * s).round().max(2.0) as i32;
                c.fill_rect(hw, Rgba::new(104, 150, 255, 26));
                c.stroke_rect(inflate_rect(hw, 2), 1, Rgba::new(92, 136, 255, 42));
                c.stroke_rect(inflate_rect(hw, 1), 1, Rgba::new(104, 150, 255, 96));
                c.stroke_rect(hw, bw, Rgba::new(104, 150, 255, 255));
                let inner = inflate_rect(hw, -bw);
                if inner.w > 2 && inner.h > 2 {
                    c.stroke_rect(inner, 1, Rgba::new(255, 255, 255, 64));
                }
            }
            if let Some(rect) = self.hint_pill_rect() {
                self.paint_glass_pill(c, rect);
            }
            return;
        };

        // 选区：外发光 + 强调色描边 + 内侧柔光细线。
        let bw = (2.0 * s).round().max(2.0) as i32;
        c.stroke_rect(inflate_rect(sel, 2), 1, Rgba::new(92, 136, 255, 42));
        c.stroke_rect(inflate_rect(sel, 1), 1, Rgba::new(104, 150, 255, 96));
        c.stroke_rect(sel, bw, Rgba::new(104, 150, 255, 255));
        let inner = inflate_rect(sel, -(bw - 1));
        if inner.w > 2 && inner.h > 2 {
            c.stroke_rect(inner, 1, Rgba::new(255, 255, 255, 72));
        }
        // 四角手柄：强调色外圈 + 白色内芯 + 轻微落影。
        let hr = (5.5 * s).round().max(4.0);
        for (px, py) in [
            (sel.x as f32, sel.y as f32),
            ((sel.x + sel.w) as f32, sel.y as f32),
            (sel.x as f32, (sel.y + sel.h) as f32),
            ((sel.x + sel.w) as f32, (sel.y + sel.h) as f32),
        ] {
            c.fill_circle(px, py + 1.0, hr, Rgba::new(0, 0, 0, 40));
            c.fill_circle(px, py, hr, Rgba::new(104, 150, 255, 242));
            c.fill_circle(px, py, (hr * 0.58).max(2.0), Rgba::opaque(248, 251, 255));
        }

        if let Some(sb) = self.selection_frame() {
            // 选中标注：细强调色外框；可缩放标注显示四角手柄（文本仅移动，不显示缩放手柄）。
            let line = (1.0 * s).round().max(1.0) as i32;
            c.stroke_rect(sb, line, Rgba::new(104, 150, 255, 210));
            if self.selected_resizable() {
                let hs = (6.0 * s).round().max(4.0) as i32;
                let centers = [
                    (sb.x, sb.y),
                    (sb.x + sb.w, sb.y),
                    (sb.x, sb.y + sb.h),
                    (sb.x + sb.w, sb.y + sb.h),
                ];
                for (px, py) in centers {
                    let hr = Rect { x: px - hs / 2, y: py - hs / 2, w: hs, h: hs };
                    c.fill_rect(inflate_rect(hr, 1), Rgba::new(104, 150, 255, 235));
                    c.fill_rect(hr, Rgba::opaque(248, 251, 255));
                }
            }
        }

        if let Some(rect) = self.size_hint_rect(sel) {
            self.paint_glass_pill(c, rect);
        }
        if let Some(t) = &self.text_input {
            let rc = self.text_edit_rect(t);
            let radius = 10.0 * s;
            // 嵌入玻璃输入框：顶部内阴影、底部受光、聚焦强调边缘。
            c.fill_rounded_rect(rc, radius, Rgba::new(0, 0, 0, 36));
            c.fill_rounded_rect_gradient(
                rc,
                radius,
                Rgba::new(18, 25, 42, 232),
                Rgba::new(30, 40, 64, 224),
                true,
            );
            c.stroke_rounded_rect(rc, radius, (1.5 * s).max(1.0), Rgba::new(104, 150, 255, 210));
            c.stroke_rounded_rect(
                inflate_rect(rc, -1),
                (radius - 1.0).max(1.0),
                1.0,
                Rgba::new(255, 255, 255, 34),
            );
        }
        if self.selecting || self.toolbar.is_empty() {
            return;
        }
        let Some(tb) = self.toolbar_bounds else {
            return;
        };
        let tb_radius = (10.0 * s).min(tb.h as f32 * 0.5);
        // 单层柔和落影 + 干净的半透明深色底板，不加高光条与渐变彩虹边。
        c.fill_rounded_rect(
            Rect { x: tb.x, y: tb.y + (2.0 * s).round() as i32, ..tb },
            tb_radius,
            Rgba::new(0, 0, 0, 56),
        );
        c.fill_rounded_rect_gradient(
            tb,
            tb_radius,
            Rgba::new(34, 38, 48, 232),
            Rgba::new(24, 28, 36, 240),
            true,
        );
        c.stroke_rounded_rect(tb, tb_radius, 1.0, Rgba::new(255, 255, 255, 38));

        for d in &self.toolbar_dividers {
            c.fill_rect(*d, Rgba::new(255, 255, 255, 32));
        }
        for b in &self.toolbar {
            let active = self.action_active(b.action);
            let disabled = self.button_disabled(b.action);
            let hovered = self.hover == Some(b.action);
            let radius = (7.0 * s).min(b.rect.h as f32 * 0.5);
            if let Some(sw) = b.swatch {
                let cx = b.rect.x as f32 + b.rect.w as f32 * 0.5;
                let cy = b.rect.y as f32 + b.rect.h as f32 * 0.5;
                let r = (b.rect.h as f32 * 0.30).max(4.0);
                if active {
                    c.fill_circle(cx, cy, r + 3.0 * s, Rgba::new(255, 255, 255, 62));
                    c.stroke_circle(cx, cy, r + 1.8 * s, 1.4 * s, Rgba::new(255, 255, 255, 225));
                } else if hovered {
                    c.fill_circle(cx, cy, r + 2.5 * s, Rgba::new(255, 255, 255, 36));
                }
                // 深色轮廓让白色/黑色色点在任意截图上都可见。
                c.fill_circle(cx, cy, r + 1.0 * s, Rgba::new(0, 0, 0, 72));
                c.fill_circle(cx, cy, r, Rgba::opaque(sw.r, sw.g, sw.b));
                if sw.r > 235 && sw.g > 235 && sw.b > 235 {
                    c.stroke_circle(cx, cy, r, 1.0 * s, Rgba::new(0, 0, 0, 96));
                }
                continue;
            }
            if b.color_slider {
                self.paint_color_slider(c, b);
                continue;
            }
            if b.slider {
                self.paint_width_slider(c, b);
                continue;
            }
            if disabled {
                // 不可用：透明底板 + 弱化前景。
            } else if active {
                c.fill_rounded_rect(b.rect, radius, Rgba::new(72, 132, 255, 238));
                c.stroke_rounded_rect(b.rect, radius, 1.0, Rgba::new(255, 255, 255, 74));
            } else if matches!(b.action, ButtonAction::Cancel) {
                if hovered {
                    c.fill_rounded_rect(b.rect, radius, Rgba::new(255, 255, 255, 38));
                    c.stroke_rounded_rect(b.rect, radius, 1.0, Rgba::new(255, 255, 255, 66));
                }
            } else if hovered {
                c.fill_rounded_rect(b.rect, radius, Rgba::new(255, 255, 255, 38));
                c.stroke_rounded_rect(b.rect, radius, 1.0, Rgba::new(255, 255, 255, 66));
            }
        }
        if let Some(rect) = self.tooltip_rect() {
            self.paint_glass_pill(c, rect);
        }
        // 取色放大镜置顶绘制（含光标附近采样网格与玻璃标签底板）。
        if let Some((cursor, rgb)) = self.pick_sample() {
            let layout = self.loupe_layout_for(cursor, rgb);
            self.paint_loupe(c, &layout, cursor);
        }
    }

    fn size_hint_rect(&self, sel: Rect) -> Option<Rect> {
        let label = format!("{} × {}", sel.w, sel.h);
        let (tw, th) = unsafe { draw::measure_text(self.back_dc.0, self.ui_font, &label) };
        if tw <= 0 || th <= 0 {
            return None;
        }
        let pad_x = (12.0 * self.scale).round() as i32;
        let pad_y = (5.0 * self.scale).round() as i32;
        let bw = tw + pad_x * 2;
        let bh = (th + pad_y * 2).max((24.0 * self.scale).round() as i32);
        let gap = (8.0 * self.scale).round() as i32;
        let mut bx = sel.x;
        let mut by = sel.y - bh - gap;
        if by < 4 {
            by = sel.y + gap;
        }
        if by + bh > self.h - 4 {
            by = (self.h - bh - 4).max(4);
        }
        bx = bx.clamp(4, (self.w - bw - 4).max(4));
        Some(Rect { x: bx, y: by, w: bw, h: bh })
    }

    fn draw_size_hint_text(&self, hdc: HDC, sel: Rect) {
        let Some(rect) = self.size_hint_rect(sel) else {
            return;
        };
        let label = format!("{} × {}", sel.w, sel.h);
        let rc = RECT {
            left: rect.x,
            top: rect.y,
            right: rect.x + rect.w,
            bottom: rect.y + rect.h,
        };
        unsafe {
            draw::draw_text_in_rect(
                hdc,
                self.ui_font,
                rgb(238, 244, 255),
                rc,
                &label,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            );
        }
    }

    fn hint_label(&self) -> &'static str {
        if self.select_for_record {
            "单击选中窗口 · 拖拽选择录屏区域 · Esc / 右键取消"
        } else {
            "单击选中窗口 · 拖拽选择区域 · Esc / 右键取消"
        }
    }

    fn hint_pill_rect(&self) -> Option<Rect> {
        let label = craftools_core::i18n::translate(self.hint_label());
        let label = label.as_ref();
        let (tw, th) = unsafe { draw::measure_text(self.back_dc.0, self.ui_font, label) };
        if tw <= 0 || th <= 0 {
            return None;
        }
        let pad_x = (16.0 * self.scale).round() as i32;
        let pad_y = (7.0 * self.scale).round() as i32;
        let bw = tw + pad_x * 2;
        let bh = (th + pad_y * 2).max((26.0 * self.scale).round() as i32);
        let bx = ((self.w - bw) / 2).max(4);
        let by = (28.0 * self.scale).round() as i32;
        Some(Rect { x: bx, y: by, w: bw, h: bh })
    }

    fn draw_hint_text(&self, hdc: HDC) {
        let Some(rect) = self.hint_pill_rect() else {
            return;
        };
        let rc = RECT {
            left: rect.x,
            top: rect.y,
            right: rect.x + rect.w,
            bottom: rect.y + rect.h,
        };
        unsafe {
            draw::draw_text_in_rect(
                hdc,
                self.ui_font,
                rgb(232, 240, 252),
                rc,
                self.hint_label(),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            );
        }
    }

    fn draw_text_input_content(&self, hdc: HDC, t: &TextInput) {
        unsafe {
            let (tw, th) = draw::measure_text(hdc, self.font, &t.text);
            let font_h = if th > 0 { th } else { self.font_px };
            let c = t.color;
            draw::draw_text_line(hdc, t.x, t.y, &t.text, self.font, rgb(c.r, c.g, c.b));
            // 光标
            let caret = RECT {
                left: t.x + tw + 1,
                top: t.y + 1,
                right: t.x + tw + 3,
                bottom: t.y + font_h,
            };
            draw::fill_solid_rect(hdc, caret, rgb(120, 165, 255));
        }
    }

    /// 悬停满 3 秒后的按钮文字提示气泡位置（位于按钮下方，放不下时移到上方）。
    fn tooltip_rect(&self) -> Option<Rect> {
        let action = self.tooltip_action?;
        let b = self
            .toolbar
            .iter()
            .find(|b| b.action == action && !b.label.is_empty())?;
        let tw = self.measure_ui_bold(b.label);
        if tw <= 0 {
            return None;
        }
        let pad_x = (11.0 * self.scale).round().max(7.0) as i32;
        let bw = tw + pad_x * 2;
        let th = (28.0 * self.scale).round().max(22.0) as i32;
        let gap = (4.0 * self.scale).round().max(3.0) as i32;
        let mut x = b.rect.x + (b.rect.w - bw) / 2;
        x = x.clamp(4, (self.w - bw - 4).max(4));
        let mut y = b.rect.y + b.rect.h + gap;
        if y + th > self.h - 4 {
            y = b.rect.y - th - gap;
        }
        y = y.clamp(4, (self.h - th - 4).max(4));
        Some(Rect { x, y, w: bw, h: th })
    }

    fn draw_toolbar_content(&self, hdc: HDC) {
        for b in &self.toolbar {
            if b.swatch.is_some() || b.color_slider {
                continue; // 色点、色带与滑块由抗锯齿画布直接绘制。
            }
            let active = self.action_active(b.action);
            let disabled = self.button_disabled(b.action);
            let hovered = self.hover == Some(b.action);
            let fg = if disabled {
                rgb(128, 145, 174)
            } else if matches!(b.action, ButtonAction::Copy) {
                rgb(86, 222, 131)
            } else if matches!(b.action, ButtonAction::Cancel) {
                rgb(255, 96, 104)
            } else if active || hovered {
                rgb(255, 255, 255)
            } else {
                rgb(238, 243, 252)
            };
            unsafe {
                if b.slider {
                    // 滑动条右侧显示当前线宽数值；轨道与滑块由抗锯齿画布绘制。
                    let val_w = (26.0 * self.scale).round() as i32;
                    let rc = RECT {
                        left: b.rect.x + b.rect.w - val_w,
                        top: b.rect.y,
                        right: b.rect.x + b.rect.w,
                        bottom: b.rect.y + b.rect.h,
                    };
                    let val = format!("{}", self.stroke_logical.round().max(1.0) as i32);
                    draw::draw_text_in_rect(
                        hdc,
                        self.ui_font,
                        rgb(238, 244, 255),
                        rc,
                        &val,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                    );
                    continue;
                }
                if b.icon_px > 0 {
                    if let Some(icon) = b.action.icon() {
                        let x_icon = b.rect.x + (b.rect.w - b.icon_px) / 2;
                        let y_icon = b.rect.y + (b.rect.h - b.icon_px) / 2;
                        draw::draw_svg_icon(hdc, icon, x_icon, y_icon, b.icon_px, fg);
                    }
                } else if !b.label.is_empty() {
                    draw::draw_text_in_rect(
                        hdc,
                        if active { self.ui_font_bold } else { self.ui_font },
                        fg,
                        RECT {
                            left: b.rect.x,
                            top: b.rect.y,
                            right: b.rect.x + b.rect.w,
                            bottom: b.rect.y + b.rect.h,
                        },
                        b.label,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                    );
                }
            }
        }
        // 悬停满 3 秒后弹出的按钮文字提示。
        if let Some(rect) = self.tooltip_rect() {
            if let Some(b) = self
                .tooltip_action
                .and_then(|a| self.toolbar.iter().find(|b| b.action == a && !b.label.is_empty()))
            {
                let rc = RECT {
                    left: rect.x,
                    top: rect.y,
                    right: rect.x + rect.w,
                    bottom: rect.y + rect.h,
                };
                unsafe {
                    draw::draw_text_in_rect(
                        hdc,
                        self.ui_font_bold,
                        rgb(255, 255, 255),
                        rc,
                        b.label,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                    );
                }
            }
        }
    }

    // ----- 工具条布局与命中 -----------------------------------------------

    fn measure_ui_bold(&self, text: &str) -> i32 {
        let text = craftools_core::i18n::translate(text);
        unsafe { draw::measure_text(self.back_dc.0, self.ui_font_bold, &text).0 }
    }

    /// 失效并隐藏当前可见提示（不改变提示是否已激活）。
    fn hide_tooltip(&mut self) {
        if let Some(rect) = self.tooltip_rect() {
            self.invalidate_clamped(inflate_rect(rect, 3));
        }
        if self.tooltip_action.take().is_some() {
            self.invalidate_toolbar();
        }
    }

    fn kill_hover_timers(&self) {
        unsafe {
            let _ = KillTimer(self.hwnd, HOVER_TIMER_ID);
            let _ = KillTimer(self.hwnd, HOVER_DISARM_TIMER_ID);
        }
    }

    /// 完全重置悬停提示状态（布局重建、关闭浮层等场景）。
    fn reset_hover_state(&mut self) {
        self.hide_tooltip();
        self.hover = None;
        self.tooltip_armed = false;
        self.kill_hover_timers();
    }

    /// 立即显示指定按钮的提示并失效工具条与气泡区域。
    fn show_tooltip_now(&mut self, action: ButtonAction) {
        if self.tooltip_action != Some(action) {
            self.hide_tooltip();
            self.tooltip_action = Some(action);
        }
        self.invalidate_toolbar();
        if let Some(r) = self.tooltip_rect() {
            self.invalidate_clamped(inflate_rect(r, 3));
        }
    }

    fn update_toolbar(&mut self) {
        self.reset_hover_state();
        if self.select_for_record {
            self.toolbar.clear();
            self.toolbar_dividers.clear();
            self.toolbar_bounds = None;
            return;
        }
        let Some(sel) = self.sel else {
            self.toolbar.clear();
            self.toolbar_dividers.clear();
            self.toolbar_bounds = None;
            return;
        };
        // 按功能分组，组间用细分隔线隔开：工具 / 最近颜色+色带 / 粗细 / 撤销重做 / 输出 / 取消。
        // 按钮默认只显示图标，文字在悬停满 1 秒（已激活后立即）以气泡提示弹出；屏幕较窄时自动换行。
        let gap = (3.0 * self.scale).round() as i32;
        let divider_w = (8.0 * self.scale).round() as i32;
        let icon_px = (15.0 * self.scale).round().clamp(11.0, 40.0) as i32;
        let btn_h = (24.0 * self.scale).round().max(18.0) as i32;
        let margin = (4.0 * self.scale).round().max(2.0) as i32;
        // 图标按钮仅保留很窄的横向内边距，整体更紧凑。
        let icon_btn_w = btn_h + (2.0 * self.scale).round() as i32;

        // (action, label, swatch, width, width_slider, color_slider)
        type Btn = (ButtonAction, &'static str, Option<AnnotRgb>, i32, bool, bool);
        let mut groups: Vec<Vec<Btn>> = Vec::new();

        let mut tools: Vec<Btn> = Vec::new();
        for (tool, label) in [
            (Tool::Rect, "矩形"),
            (Tool::Circle, "圆"),
            (Tool::Arrow, "箭头"),
            (Tool::Freehand, "画笔"),
            (Tool::Text, "文字"),
            (Tool::Mosaic, "马赛克"),
            (Tool::Number, "序号"),
            (Tool::PickColor, "取色"),
        ] {
            tools.push((ButtonAction::Tool(tool), label, None, icon_btn_w, false, false));
        }
        groups.push(tools);

        let mut colors: Vec<Btn> = Vec::new();
        for (i, c) in self.recent_colors.iter().enumerate() {
            colors.push((ButtonAction::Color(i), "最近颜色", Some(*c), btn_h, false, false));
        }
        let color_slider_w = (112.0 * self.scale).round().max(88.0) as i32;
        colors.push((ButtonAction::ColorSlider, "自由选色", None, color_slider_w, false, true));
        groups.push(colors);

        let slider_w = (112.0 * self.scale).round().max(88.0) as i32;
        groups.push(vec![(ButtonAction::WidthSlider, "线宽", None, slider_w, true, false)]);

        groups.push(vec![
            (ButtonAction::Undo, "撤销 (Ctrl+Z)", None, icon_btn_w, false, false),
            (ButtonAction::Redo, "重做 (Ctrl+Y)", None, icon_btn_w, false, false),
        ]);

        let mut output: Vec<Btn> = Vec::new();
        for (action, label) in [
            (ButtonAction::Copy, "复制 (Enter / Ctrl+C)"),
            (ButtonAction::Save, "保存"),
        ] {
            output.push((action, label, None, icon_btn_w, false, false));
        }
        if self.opts.allow_pin {
            output.push((ButtonAction::Pin, "贴图", None, icon_btn_w, false, false));
        }
        output.push((ButtonAction::LongShot, "长截图", None, icon_btn_w, false, false));
        output.push((ButtonAction::Record, "录屏", None, icon_btn_w, false, false));
        if self.ocr_available {
            output.push((ButtonAction::Ocr, "识别", None, icon_btn_w, false, false));
        }
        output.push((ButtonAction::Qr, "二维码", None, icon_btn_w, false, false));
        groups.push(output);
        groups.push(vec![(ButtonAction::Cancel, "取消 (Esc)", None, icon_btn_w, false, false)]);

        let group_w: Vec<i32> = groups
            .iter()
            .map(|g| g.iter().map(|it| it.3).sum::<i32>() + gap * (g.len() as i32 - 1))
            .collect();
        let max_content_w = (self.w - margin * 2 - 8).max(btn_h * 4);
        let mut rows: Vec<Vec<usize>> = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        let mut cur_w = 0i32;
        for (gi, gw) in group_w.iter().enumerate() {
            let add = if current.is_empty() { *gw } else { divider_w + *gw };
            if !current.is_empty() && cur_w + add > max_content_w {
                rows.push(std::mem::take(&mut current));
                cur_w = *gw;
                current.push(gi);
            } else {
                cur_w += add;
                current.push(gi);
            }
        }
        if !current.is_empty() {
            rows.push(current);
        }
        let row_inner_w = |r: &Vec<usize>| -> i32 {
            r.iter()
                .enumerate()
                .map(|(i, gi)| group_w[*gi] + if i > 0 { divider_w } else { 0 })
                .sum()
        };
        let max_row_w = rows.iter().map(row_inner_w).max().unwrap_or(0);
        let total_w = max_row_w + margin * 2;
        let total_h = margin * 2
            + btn_h * rows.len() as i32
            + gap.max((3.0 * self.scale).round() as i32) * (rows.len() as i32 - 1).max(0);

        let anchor = self
            .sel_release
            .unwrap_or((sel.x + sel.w, sel.y + sel.h));
        let tb = toolbar_place_rect(
            sel,
            anchor,
            self.toolbar_fixed_origin,
            total_w,
            total_h,
            self.w,
            self.h,
            self.scale,
        );
        if self.toolbar_fixed_origin.is_none() {
            self.toolbar_fixed_origin = Some((tb.x, tb.y));
        }
        let (x, y) = (tb.x, tb.y);
        self.toolbar_bounds = Some(tb);
        self.toolbar.clear();
        self.toolbar_dividers.clear();

        let row_gap = gap.max((3.0 * self.scale).round() as i32);
        let mut row_y = y + margin;
        for row in &rows {
            let mut cursor = x + margin;
            for (ri, gi) in row.iter().enumerate() {
                if ri > 0 {
                    let dx = cursor + divider_w / 2;
                    let dh = (13.0 * self.scale).round().max(8.0) as i32;
                    self.toolbar_dividers.push(Rect {
                        x: dx,
                        y: row_y + (btn_h - dh) / 2,
                        w: 1,
                        h: dh,
                    });
                    cursor += divider_w;
                }
                for (bi, (action, label, swatch, bw, slider, color_slider)) in groups[*gi].iter().enumerate() {
                    if bi > 0 {
                        cursor += gap;
                    }
                    let icon_px_for_button = if swatch.is_some()
                        || *slider
                        || *color_slider
                        || action.icon().is_none()
                    {
                        0
                    } else {
                        icon_px
                    };
                    self.toolbar.push(ToolButton {
                        action: *action,
                        label,
                        rect: Rect { x: cursor, y: row_y, w: *bw, h: btn_h },
                        icon_px: icon_px_for_button,
                        swatch: *swatch,
                        slider: *slider,
                        color_slider: *color_slider,
                    });
                    cursor += *bw;
                }
            }
            row_y += btn_h + row_gap;
        }
    }

    fn toolbar_hit(&self, x: i32, y: i32) -> Option<ButtonAction> {
        if self.sel.is_none() || self.selecting {
            return None;
        }
        self.toolbar.iter().find(|b| rect_contains(b.rect, x, y)).map(|b| b.action)
    }

    // ----- 标注选择 / 编辑辅助 ---------------------------------------------

    fn annotation_rect(&self, a: &Annotation) -> Rect {
        match a {
            Annotation::Text { x, y, text, .. } => {
                let (tw, th) = unsafe { draw::measure_text(self.back_dc.0, self.font, text) };
                let w = if tw > 0 { tw } else { annot::text_width_estimate(text, self.font_px) };
                let h = if th > 0 { th } else { self.font_px };
                Rect { x: x - 2, y: y - 2, w: w + 4, h: h + 4 }
            }
            _ => bounds_to_rect(a.bounds(self.font_px, self.scale)),
        }
    }

    /// 标注实际几何内容的外接矩形（不含重绘留白），用于选中框与缩放映射。
    fn annotation_core_rect(&self, a: &Annotation) -> Rect {
        match a {
            Annotation::Text { .. } => self.annotation_rect(a),
            Annotation::Rect { x0, y0, x1, y1, .. }
            | Annotation::Circle { x0, y0, x1, y1, .. }
            | Annotation::Mosaic { x0, y0, x1, y1, .. } => {
                let (l, t, r, b) = annot::normalize(*x0, *y0, *x1, *y1);
                Rect { x: l, y: t, w: r - l, h: b - t }
            }
            Annotation::Number { x, y, r, .. } => {
                Rect { x: x - r, y: y - r, w: r * 2, h: r * 2 }
            }
            Annotation::Arrow { x0, y0, x1, y1, .. } => Rect {
                x: (*x0).min(*x1),
                y: (*y0).min(*y1),
                w: (*x0 - *x1).abs(),
                h: (*y0 - *y1).abs(),
            },
            Annotation::Freehand { points, .. } => {
                if points.is_empty() {
                    return Rect { x: 0, y: 0, w: 0, h: 0 };
                }
                let (mut l, mut t, mut r, mut b) = (points[0].0, points[0].1, points[0].0, points[0].1);
                for &(px, py) in points.iter().skip(1) {
                    l = l.min(px);
                    t = t.min(py);
                    r = r.max(px);
                    b = b.max(py);
                }
                Rect { x: l, y: t, w: r - l, h: b - t }
            }
        }
    }

    /// 选中标注的可见外框：内容外接矩形 + 少量内边距，最小尺寸保证手柄可抓取。
    fn selection_frame(&self) -> Option<Rect> {
        let idx = self.selected_ann?;
        if self.text_input.as_ref().and_then(|t| t.editing_index) == Some(idx) {
            return None;
        }
        let a = self.annotations.get(idx)?;
        let pad = (4.0 * self.scale).round().max(3.0) as i32;
        let mut f = inflate_rect(self.annotation_core_rect(a), pad);
        let min_dim = (12.0 * self.scale).round().max(10.0) as i32;
        if f.w < min_dim {
            let cx = f.x + f.w / 2;
            f.x = cx - min_dim / 2;
            f.w = min_dim;
        }
        if f.h < min_dim {
            let cy = f.y + f.h / 2;
            f.y = cy - min_dim / 2;
            f.h = min_dim;
        }
        Some(f)
    }

    fn selected_resizable(&self) -> bool {
        self.selected_ann
            .and_then(|i| self.annotations.get(i))
            .is_some_and(|a| !matches!(a, Annotation::Text { .. }))
    }

    /// 命中选中标注的四个缩放手柄（只对可缩放标注有效）。
    fn handle_hit(&self, x: i32, y: i32) -> Option<Corner> {
        if !self.selected_resizable() {
            return None;
        }
        let f = self.selection_frame()?;
        let hs = (6.0 * self.scale).round().max(4.0) as i32;
        let r = hs / 2 + (5.0 * self.scale).round().max(4.0) as i32;
        let corners = [
            (Corner::Nw, f.x, f.y),
            (Corner::Ne, f.x + f.w, f.y),
            (Corner::Sw, f.x, f.y + f.h),
            (Corner::Se, f.x + f.w, f.y + f.h),
        ];
        corners
            .into_iter()
            .find(|&(_, px, py)| (x - px).abs() <= r && (y - py).abs() <= r)
            .map(|(c, _, _)| c)
    }

    /// 命中选区自身边缘/角手柄（用于拖拽修改选区）。
    fn sel_handle_hit(&self, x: i32, y: i32) -> Option<SelHandle> {
        if self.selecting || self.select_for_record || self.text_input.is_some() {
            return None;
        }
        let sel = self.sel?;
        selection_handle_at(sel, x, y, self.scale)
    }

    /// 当前光标位置应显示的鼠标指针：手柄显示对角缩放，可拖动标注显示十字箭头。
    fn cursor_at(&self, x: i32, y: i32) -> PCWSTR {
        if let Some(drag) = &self.sel_resize_drag {
            return drag.handle.cursor();
        }
        if let Some(drag) = &self.resize_drag {
            return drag.handle.cursor();
        }
        if self.toolbar_hit(x, y).is_some() {
            return IDC_ARROW;
        }
        if self.tool == Tool::PickColor {
            return IDC_CROSS;
        }
        if let Some(c) = self.handle_hit(x, y) {
            return c.cursor();
        }
        if let Some(h) = self.sel_handle_hit(x, y) {
            return h.cursor();
        }
        if self.text_input.is_some() {
            return IDC_IBEAM;
        }
        let inside_sel = self.sel.map(|s| rect_contains(s, x, y)).unwrap_or(false);
        if !self.selecting && inside_sel && self.hit_annotation(x, y).is_some() {
            return IDC_SIZEALL;
        }
        if self.selecting || inside_sel || self.sel.is_none() {
            IDC_CROSS
        } else {
            IDC_ARROW
        }
    }

    /// 返回当前坐标可用的自定义画笔光标；键（线宽/颜色/DPI）变化时重建并释放旧光标。
    fn brush_cursor_handle(&mut self, x: i32, y: i32) -> Option<HCURSOR> {
        self.brush_preview_rect_at(x, y)?;
        let key = BrushCursorKey {
            stroke_px: self.stroke(),
            scale_milli: (self.scale * 1000.0).round() as i32,
            color: self.current_color,
        };
        if let Some((cached_key, handle)) = self.brush_cursor {
            if cached_key == key && !handle.0.is_null() {
                return Some(handle);
            }
        }
        let created = unsafe { create_brush_cursor(key.stroke_px as f32, self.scale, key.color) }?;
        if let Some((_, old)) = self.brush_cursor.replace((key, created)) {
            unsafe {
                // 先把新光标设为当前光标再销毁旧句柄，避免销毁正在使用的光标。
                let _ = SetCursor(created);
                if !old.0.is_null() {
                    let _ = DestroyCursor(old);
                }
            }
        }
        Some(created)
    }

    fn apply_cursor(&mut self, x: i32, y: i32) -> bool {
        if let Some(c) = self.brush_cursor_handle(x, y) {
            unsafe {
                let _ = SetCursor(c);
            }
            return true;
        }
        unsafe {
            if let Ok(c) = LoadCursorW(HINSTANCE(ptr::null_mut()), self.cursor_at(x, y)) {
                let _ = SetCursor(c);
                return true;
            }
        }
        false
    }

    fn hit_annotation(&self, x: i32, y: i32) -> Option<usize> {
        let tol = (6.0 * self.scale).round().max(4.0) as i32;
        let editing = self.text_input.as_ref().and_then(|t| t.editing_index);
        for (i, a) in self.annotations.iter().enumerate().rev() {
            if editing == Some(i) {
                continue;
            }
            if a.hit_test(x, y, tol, self.font_px) {
                return Some(i);
            }
        }
        None
    }

    fn select_annotation(&mut self, idx: Option<usize>) {
        if self.selected_ann == idx {
            return;
        }
        let old = self.selected_ann.and_then(|i| self.annotations.get(i)).map(|a| self.annotation_rect(a));
        self.selected_ann = idx;
        if let Some(a) = idx.and_then(|i| self.annotations.get(i)) {
            if let Some(c) = a.color() {
                self.current_color = c;
                self.color_band_pos = nearest_color_band_pos(c);
            }
            if let Some(w) = a.stroke_width() {
                let logical = (w as f32 / self.scale.max(0.5))
                    .clamp(MIN_STROKE_LOGICAL, MAX_STROKE_LOGICAL);
                self.stroke_logical = (logical * 2.0).round() / 2.0;
            }
        }
        let new = idx.and_then(|i| self.annotations.get(i)).map(|a| self.annotation_rect(a));
        let mut dirty: Option<Rect> = None;
        for r in [old, new].into_iter().flatten() {
            let r = inflate_rect(r, 8);
            dirty = Some(match dirty {
                Some(u) => union_rect(u, r),
                None => r,
            });
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(d);
        }
        self.invalidate_toolbar();
        self.invalidate_brush_preview();
    }

    fn stroke_target_selected(&self) -> bool {
        self.selected_ann
            .and_then(|i| self.annotations.get(i))
            .is_some_and(|a| a.stroke_width().is_some() || matches!(a, Annotation::Number { .. }))
    }

    fn color_target_active(&self) -> bool {
        self.selected_ann.is_some()
            || self
                .text_input
                .as_ref()
                .is_some_and(|t| t.editing_index.is_some())
    }

    fn set_stroke_logical(&mut self, value: f32, record_undo: bool) {
        let v = ((value.clamp(MIN_STROKE_LOGICAL, MAX_STROKE_LOGICAL) * 2.0).round() / 2.0)
            .clamp(MIN_STROKE_LOGICAL, MAX_STROKE_LOGICAL);
        if (v - self.stroke_logical).abs() < 0.01 {
            return;
        }
        if record_undo && self.stroke_target_selected() {
            self.push_undo();
        }
        self.stroke_logical = v;
        let width = self.stroke();
        let mut dirty: Option<Rect> = None;
        if let Some(i) = self.selected_ann {
            let scale = self.scale;
            if let Some(a) = self.annotations.get_mut(i) {
                if a.stroke_width().is_some() {
                    a.set_width(width);
                } else if let Annotation::Number { r, .. } = a {
                    *r = annot::number_radius(width, scale);
                }
            }
            dirty = self.annotations.get(i).map(|a| self.annotation_rect(a));
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(inflate_rect(d, 8));
        }
        self.invalidate_toolbar();
        self.invalidate_brush_preview();
    }

    fn update_stroke_from_x(&mut self, x: i32) {
        let Some(b) = self.toolbar.iter().find(|b| b.slider) else {
            return;
        };
        let track = self.slider_track_rect(b);
        let t = ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0);
        let val = MIN_STROKE_LOGICAL + t * (MAX_STROKE_LOGICAL - MIN_STROKE_LOGICAL);
        self.set_stroke_logical(val, false);
    }

    fn update_color_from_x(&mut self, x: i32) {
        let Some(b) = self.toolbar.iter().find(|b| b.color_slider) else {
            return;
        };
        let track = self.color_slider_track_rect(b);
        let t = ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0);
        self.current_color = color_band_rgb(t);
        self.color_band_pos = t;
        self.apply_color_to_selection(false);
        self.invalidate_toolbar();
        self.invalidate_brush_preview();
    }

    fn on_mouse_wheel(&mut self, steps: f32) {
        if self.is_picking() || self.sel.is_none() || self.selecting || steps == 0.0 {
            return;
        }
        // 滚轮与粗细滑动条联动：每格 1 逻辑像素，高精度滚轮按比例增减。
        let delta = if steps.abs() < 0.5 { steps.signum() * 0.5 } else { steps };
        self.set_stroke_logical(self.stroke_logical + delta, true);
    }

    fn delete_selected(&mut self) -> bool {
        let Some(idx) = self.selected_ann else {
            return false;
        };
        if idx >= self.annotations.len() {
            self.selected_ann = None;
            return false;
        }
        self.push_undo();
        let rect = self.annotation_rect(&self.annotations[idx]);
        self.annotations.remove(idx);
        self.selected_ann = None;
        self.move_drag = None;
        self.resize_drag = None;
        if let Some(t) = self.text_input.as_mut() {
            match t.editing_index {
                Some(e) if e == idx => self.text_input = None,
                Some(e) if e > idx => t.editing_index = Some(e - 1),
                _ => {}
            }
        }
        self.invalidate_clamped(inflate_rect(rect, 10));
        self.invalidate_toolbar();
        true
    }

    /// 下一个序号（取现有最大编号 + 1，见 [`annot::next_number`]）。
    fn next_number(&self) -> u32 {
        annot::next_number(&self.annotations)
    }

    /// 记录一次操作前的标注快照，并清空重做栈。
    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.annotations.clone());
        self.redo_stack.clear();
    }

    /// 撤销/重做切换标注快照后清理瞬态选中与拖拽状态并刷新选区。
    fn reset_after_history_change(&mut self) {
        self.selected_ann = None;
        self.move_drag = None;
        self.resize_drag = None;
        self.draft = None;
        if self.text_input.as_ref().is_some_and(|t| t.editing_index.is_some()) {
            self.text_input = None;
        }
        if let Some(s) = self.sel {
            self.invalidate_clamped(inflate_rect(s, 4));
        }
        self.invalidate_toolbar();
    }

    fn undo_last(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            let current = std::mem::replace(&mut self.annotations, prev);
            if self.redo_stack.len() >= MAX_HISTORY {
                self.redo_stack.remove(0);
            }
            self.redo_stack.push(current);
            self.reset_after_history_change();
        }
    }

    fn redo_last(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            let current = std::mem::replace(&mut self.annotations, next);
            if self.undo_stack.len() >= MAX_HISTORY {
                self.undo_stack.remove(0);
            }
            self.undo_stack.push(current);
            self.reset_after_history_change();
        }
    }

    fn select_recent_color(&mut self, idx: usize) {
        let Some(color) = self.recent_colors.get(idx).copied() else {
            return;
        };
        record_recent_color(&mut self.recent_colors, color);
        self.current_color = color;
        self.color_band_pos = nearest_color_band_pos(color);
        self.apply_color_to_selection(true);
        // 最近颜色顺序变化后重建工具条色点，保证显示的三个色点与最近使用一致。
        self.update_toolbar();
        self.invalidate_brush_preview();
    }

    fn apply_color_to_selection(&mut self, record_undo: bool) {
        let c = self.current_color;
        let selected_changed = self
            .selected_ann
            .and_then(|i| self.annotations.get(i))
            .and_then(|a| a.color())
            .is_some_and(|c0| c0 != c);
        let editing_changed = self
            .text_input
            .as_ref()
            .is_some_and(|t| t.editing_index.is_some() && t.color != c);
        if record_undo && (selected_changed || editing_changed) {
            self.push_undo();
        }
        let mut edit_changed = false;
        if let Some(t) = self.text_input.as_mut() {
            if t.editing_index.is_some() {
                t.color = c;
                edit_changed = true;
            }
        }
        let mut dirty: Option<Rect> = None;
        if let Some(i) = self.selected_ann {
            if let Some(a) = self.annotations.get_mut(i) {
                a.set_color(c);
            }
            dirty = self.annotations.get(i).map(|a| self.annotation_rect(a));
        }
        if edit_changed {
            if let Some(t) = &self.text_input {
                let r = self.text_edit_rect(t);
                dirty = Some(match dirty {
                    Some(d) => union_rect(d, r),
                    None => r,
                });
            }
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(inflate_rect(d, 8));
        }
        self.invalidate_toolbar();
        self.invalidate_brush_preview();
    }

    // ----- 失效区 ---------------------------------------------------------

    fn invalidate(&self, r: Option<Rect>) {
        unsafe {
            match r {
                Some(r) => {
                    let rc = RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h };
                    let _ = InvalidateRect(self.hwnd, Some(&rc), false);
                }
                None => {
                    let _ = InvalidateRect(self.hwnd, None, false);
                }
            }
        }
    }

    fn invalidate_clamped(&self, r: Rect) {
        let c = clamp_rect_to_screen(r, self.w, self.h);
        if c.w > 0 && c.h > 0 {
            self.invalidate(Some(c));
        }
    }

    fn hint_area(&self, sel: Rect) -> Rect {
        let up = (52.0 * self.scale).round() as i32;
        let wide = (280.0 * self.scale).round() as i32 + 120;
        let tall = (110.0 * self.scale).round() as i32 + 60;
        Rect { x: sel.x - 4, y: sel.y - up, w: wide, h: tall }
    }

    fn invalidate_selection_change(&self, old: Option<Rect>, new: Option<Rect>) {
        let mut dirty: Option<Rect> = None;
        let pad = 4 + self.stroke();
        for r in [old, new].into_iter().flatten() {
            for area in [inflate_rect(r, pad), self.hint_area(r)] {
                let a = clamp_rect_to_screen(area, self.w, self.h);
                if a.w <= 0 || a.h <= 0 {
                    continue;
                }
                dirty = Some(match dirty {
                    Some(u) => union_rect(u, a),
                    None => a,
                });
            }
        }
        if let Some(d) = dirty {
            self.invalidate(Some(d));
        }
    }

    fn text_edit_rect(&self, t: &TextInput) -> Rect {
        let (tw, th) = unsafe { draw::measure_text(self.back_dc.0, self.font, &t.text) };
        let font_h = if th > 0 { th } else { self.font_px };
        let pad = (6.0 * self.scale).round() as i32 + 6;
        Rect { x: t.x - pad, y: t.y - pad, w: tw.max((16.0 * self.scale) as i32) + pad * 2 + 8, h: font_h + pad * 2 }
    }

    fn invalidate_toolbar(&self) {
        if let Some(tb) = self.toolbar_bounds {
            self.invalidate(Some(inflate_rect(tb, 2)));
        }
    }

    // ----- 鼠标/键盘事件 ---------------------------------------------------

    fn start_text_edit(&mut self, idx: usize) {
        let Some(Annotation::Text { x, y, text, color }) = self.annotations.get(idx).cloned() else {
            return;
        };
        self.select_annotation(Some(idx));
        self.text_input = Some(TextInput { x, y, text, color, editing_index: Some(idx) });
        self.invalidate(None);
    }

    fn handle_toolbar_press(&mut self, action: ButtonAction, cx: i32) {
        self.hide_tooltip();
        unsafe {
            let _ = KillTimer(self.hwnd, HOVER_TIMER_ID);
        }
        match action {
            ButtonAction::WidthSlider => {
                self.slider_dragging = true;
                if self.stroke_target_selected() {
                    self.push_undo();
                }
                self.update_stroke_from_x(cx);
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            ButtonAction::ColorSlider => {
                self.color_slider_dragging = true;
                if self.color_target_active() {
                    self.push_undo();
                }
                self.update_color_from_x(cx);
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            _ => self.on_toolbar(action),
        }
    }

    fn on_lbutton_down(&mut self, cx: i32, cy: i32) {
        // 正在编辑文字：点击其它位置视为提交并失去焦点；点工具条则提交后继续执行对应动作。
        if self.text_input.is_some() {
            if let Some(action) = self.toolbar_hit(cx, cy) {
                self.commit_text();
                self.handle_toolbar_press(action, cx);
            } else {
                self.commit_text();
                self.select_annotation(None);
            }
            return;
        }
        // 工具条
        if let Some(action) = self.toolbar_hit(cx, cy) {
            self.handle_toolbar_press(action, cx);
            return;
        }
        // 取色模式：左键按当前格式复制光标处颜色，不创建/选中标注、不拖拽选区。
        if self.is_picking() {
            self.pick_color_at(cx, cy);
            return;
        }
        // 选区边缘/四角：拖拽修改当前选区（工具条与选中标注手柄优先）。
        if self.handle_hit(cx, cy).is_none() {
            if let Some(handle) = self.sel_handle_hit(cx, cy) {
                if let Some(orig) = self.sel {
                    self.select_annotation(None);
                    self.hide_tooltip();
                    self.sel_resize_drag = Some(SelectionResizeDrag { handle, orig });
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    return;
                }
            }
        }
        // 选区内：选中已有标注或开始新标注
        if let Some(sel) = self.sel {
            if !self.selecting && !self.select_for_record && rect_contains(sel, cx, cy) {
                if let Some(handle) = self.handle_hit(cx, cy) {
                    if let (Some(idx), Some(orig_frame)) = (self.selected_ann, self.selection_frame()) {
                        if let Some(original) = self.annotations.get(idx).cloned() {
                            self.resize_drag = Some(ResizeDrag {
                                index: idx,
                                handle,
                                original,
                                orig_frame,
                                history_pushed: false,
                            });
                            unsafe {
                                SetCapture(self.hwnd);
                            }
                            self.invalidate(None);
                            return;
                        }
                    }
                }
                if let Some(idx) = self.hit_annotation(cx, cy) {
                    if self.tool == Tool::Text
                        && matches!(self.annotations.get(idx), Some(Annotation::Text { .. }))
                    {
                        self.start_text_edit(idx);
                        return;
                    }
                    self.select_annotation(Some(idx));
                    if let Some(original) = self.annotations.get(idx).cloned() {
                        self.move_drag = Some(MoveDrag {
                            index: idx,
                            start_x: cx,
                            start_y: cy,
                            original,
                            history_pushed: false,
                        });
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    }
                    return;
                }
                self.select_annotation(None);
                match self.tool {
                    Tool::Text => {
                        let (px, py) = clamp_point_to_rect(sel, cx, cy);
                        self.text_input = Some(TextInput {
                            x: px,
                            y: py,
                            text: String::new(),
                            color: self.current_color(),
                            editing_index: None,
                        });
                        self.invalidate(None);
                    }
                    Tool::Number => {
                        // 序号单击即放置：圆心夹在选区内，序号取当前最大编号 + 1。
                        let (px, py) = clamp_point_to_rect(sel, cx, cy);
                        let n = self.next_number();
                        self.push_undo();
                        self.annotations.push(Annotation::Number {
                            x: px,
                            y: py,
                            r: annot::number_radius(self.stroke(), self.scale),
                            n,
                            color: self.current_color(),
                        });
                        let idx = self.annotations.len() - 1;
                        self.select_annotation(Some(idx));
                        let bounds = self.annotation_rect(&self.annotations[idx]);
                        self.invalidate_clamped(inflate_rect(bounds, 8));
                        self.invalidate_toolbar();
                    }
                    Tool::Rect | Tool::Circle | Tool::Arrow | Tool::Freehand | Tool::Mosaic => {
                        let (px, py) = clamp_point_to_rect(sel, cx, cy);
                        let color = self.current_color();
                        let width = self.stroke();
                        self.draft = Some(match self.tool {
                            Tool::Rect => Annotation::Rect { x0: px, y0: py, x1: px, y1: py, color, width },
                            Tool::Circle => Annotation::Circle { x0: px, y0: py, x1: px, y1: py, color, width },
                            Tool::Arrow => Annotation::Arrow { x0: px, y0: py, x1: px, y1: py, color, width },
                            Tool::Freehand => Annotation::Freehand { points: vec![(px, py)], color, width },
                            Tool::Mosaic => Annotation::Mosaic { x0: px, y0: py, x1: px, y1: py, block: width },
                            Tool::Text | Tool::Number | Tool::PickColor => unreachable!(),
                        });
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    }
                    // 取色模式在上方已提前返回，这里仅为穷尽匹配。
                    Tool::PickColor => {}
                }
                return;
            }
        }
        // 其它位置：开始新的选区
        self.select_annotation(None);
        self.text_input = None;
        self.move_drag = None;
        self.resize_drag = None;
        self.slider_dragging = false;
        self.color_slider_dragging = false;
        let raw_px = cx.clamp(0, self.w - 1);
        let raw_py = cy.clamp(0, self.h - 1);
        // 缓存当前可见窗口边界：拖动时端点吸附到窗口边缘，未拖动直接抬起则选中整个窗口。
        self.snap_windows = winpick::visible_windows(self.hwnd)
            .into_iter()
            .filter_map(|r| overlay_window_rect(r, self.ox, self.oy, self.w, self.h))
            .collect();
        let threshold = (6.0 * self.scale).round().max(4.0) as i32;
        let (snap_x, snap_y) = winpick::snap_point_to_edges(raw_px, raw_py, &self.snap_windows, threshold);
        let px = snap_x.clamp(0, self.w - 1);
        let py = snap_y.clamp(0, self.h - 1);
        self.click_origin = (raw_px, raw_py);
        self.pending_window = self.hover_window.take();
        self.sel_anchor = (px, py);
        self.selecting = true;
        self.draft = None;
        self.pointer_released_at = None;
        self.annotations.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.selected_ann = None;
        self.toolbar.clear();
        self.toolbar_dividers.clear();
        self.toolbar_bounds = None;
        self.reset_hover_state();
        self.sel = Some(Rect { x: px, y: py, w: 0, h: 0 });
        self.sel_release = None;
        self.toolbar_fixed_origin = None;
        unsafe {
            SetCapture(self.hwnd);
        }
        self.invalidate(None);
    }

    /// 光标位置下的顶层窗口（浮层客户区坐标）。
    fn window_under(&self, cx: i32, cy: i32) -> Option<Rect> {
        let sx = cx.clamp(0, self.w - 1) + self.ox;
        let sy = cy.clamp(0, self.h - 1) + self.oy;
        let remote = winpick::pick_window_at(&winpick::visible_windows(self.hwnd), sx, sy)?;
        overlay_window_rect(remote, self.ox, self.oy, self.w, self.h)
    }

    /// 切换工具条悬停按钮：未激活时悬停满 1 秒触发提示并进入激活状态；
    /// 激活后所有按钮悬停立即提示，离开所有按钮满 3 秒退出激活。
    fn set_hover_action(&mut self, hit: Option<ButtonAction>) {
        unsafe {
            let _ = KillTimer(self.hwnd, HOVER_TIMER_ID);
        }
        let Some(action) = hit else {
            self.hide_tooltip();
            self.hover = None;
            if self.tooltip_armed {
                unsafe {
                    SetTimer(self.hwnd, HOVER_DISARM_TIMER_ID, HOVER_DISARM_DELAY_MS, None);
                }
            }
            self.invalidate_toolbar();
            return;
        };
        unsafe {
            let _ = KillTimer(self.hwnd, HOVER_DISARM_TIMER_ID);
        }
        let has_label = self
            .toolbar
            .iter()
            .any(|b| b.action == action && !b.label.is_empty());
        if self.hover != Some(action) {
            self.hide_tooltip();
        }
        self.hover = Some(action);
        if has_label {
            if self.tooltip_armed {
                self.show_tooltip_now(action);
            } else {
                self.invalidate_toolbar();
                unsafe {
                    SetTimer(self.hwnd, HOVER_TIMER_ID, HOVER_TOOLTIP_DELAY_MS, None);
                }
            }
        } else {
            self.invalidate_toolbar();
        }
    }

    fn update_hover_window(&mut self, cx: i32, cy: i32) {
        if self.sel.is_some() || self.selecting {
            return;
        }
        let new_hover = self.window_under(cx, cy);
        if new_hover == self.hover_window {
            return;
        }
        let old = self.hover_window;
        self.hover_window = new_hover;
        let mut dirty: Option<Rect> = None;
        for r in [old, new_hover].into_iter().flatten() {
            let r = inflate_rect(r, 4);
            dirty = Some(match dirty {
                Some(u) => union_rect(u, r),
                None => r,
            });
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(d);
        }
    }

    fn on_mouse_move(&mut self, cx: i32, cy: i32) {
        self.cursor = Some((cx, cy));
        if self.slider_dragging {
            self.update_stroke_from_x(cx);
            return;
        }
        if self.color_slider_dragging {
            self.update_color_from_x(cx);
            return;
        }
        // 取色模式：只更新放大镜采样位置与工具条悬停，不拖拽选区、不选中/移动标注。
        if self.is_picking() {
            let inside = cx >= 0 && cy >= 0 && cx < self.w && cy < self.h;
            self.set_pick_cursor(inside.then_some((cx, cy)));
            unsafe {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            let hit = self.toolbar_hit(cx, cy);
            if hit != self.hover {
                self.set_hover_action(hit);
            }
            let _ = self.apply_cursor(cx, cy);
            return;
        }
        let _ = self.apply_cursor(cx, cy);
        if let Some(drag) = self.sel_resize_drag {
            let new_sel = resize_selection_rect(
                drag.orig,
                drag.handle,
                cx.clamp(0, self.w),
                cy.clamp(0, self.h),
                self.w,
                self.h,
            );
            let old = self.sel;
            if old != Some(new_sel) {
                self.sel = Some(new_sel);
                // 调整选区大小时工具条保持原位，不跟随选区边缘或鼠标位置重排。
                self.invalidate_selection_change(old, Some(new_sel));
            }
            return;
        }
        if let Some(mut drag) = self.resize_drag.take() {
            let (mut px, mut py) = (cx, cy);
            if let Some(sel) = self.sel {
                let (qx, qy) = clamp_point_to_rect(sel, px, py);
                px = qx;
                py = qy;
            }
            let new_frame = resize_frame(
                drag.orig_frame,
                drag.handle,
                px,
                py,
                alt_down(),
                shift_down(),
            );
            if new_frame != drag.orig_frame {
                if !drag.history_pushed {
                    self.push_undo();
                    drag.history_pushed = true;
                }
                let old_rect = self.annotations.get(drag.index).map(|a| self.annotation_rect(a));
                let old_bounds = (
                    drag.orig_frame.x as f32,
                    drag.orig_frame.y as f32,
                    (drag.orig_frame.x + drag.orig_frame.w) as f32,
                    (drag.orig_frame.y + drag.orig_frame.h) as f32,
                );
                let new_bounds = (
                    new_frame.x as f32,
                    new_frame.y as f32,
                    (new_frame.x + new_frame.w) as f32,
                    (new_frame.y + new_frame.h) as f32,
                );
                let mut resized = drag.original.clone();
                resized.scale_between(old_bounds, new_bounds);
                if let Some(slot) = self.annotations.get_mut(drag.index) {
                    *slot = resized;
                }
                let new_rect = self.annotations.get(drag.index).map(|a| self.annotation_rect(a));
                let mut dirty: Option<Rect> = None;
                for r in [old_rect, new_rect].into_iter().flatten() {
                    let r = inflate_rect(r, 10);
                    dirty = Some(match dirty {
                        Some(u) => union_rect(u, r),
                        None => r,
                    });
                }
                if let Some(d) = dirty {
                    self.invalidate_clamped(d);
                }
            }
            self.resize_drag = Some(drag);
            return;
        }
        if !self.selecting && self.draft.is_none() && self.move_drag.is_none() {
            self.update_hover_window(cx, cy);
            let hit = self.toolbar_hit(cx, cy);
            if hit != self.hover {
                self.set_hover_action(hit);
            }
        }
        if self.selecting {
            let old = self.sel;
            let raw_px = cx.clamp(0, self.w - 1);
            let raw_py = cy.clamp(0, self.h - 1);
            let moved = (raw_px - self.click_origin.0).abs() > 4
                || (raw_py - self.click_origin.1).abs() > 4;
            if moved {
                // 一旦明显拖动就转为自由框选，不再把整窗作为候选。
                self.pending_window = None;
            }
            let threshold = (6.0 * self.scale).round().max(4.0) as i32;
            let (snap_x, snap_y) =
                winpick::snap_point_to_edges(raw_px, raw_py, &self.snap_windows, threshold);
            let px = snap_x.clamp(0, self.w - 1);
            let py = snap_y.clamp(0, self.h - 1);
            let new = rect_from_points(self.sel_anchor.0, self.sel_anchor.1, px, py);
            let changed = old.is_none_or(|o| o.x != new.x || o.y != new.y || o.w != new.w || o.h != new.h);
            if changed {
                self.sel = Some(new);
                self.invalidate_selection_change(old, Some(new));
            }
            return;
        }
        if let Some(mut drag) = self.move_drag.take() {
            let dx = cx - drag.start_x;
            let dy = cy - drag.start_y;
            if dx != 0 || dy != 0 {
                if !drag.history_pushed {
                    self.push_undo();
                    drag.history_pushed = true;
                }
                let old_rect = self.annotations.get(drag.index).map(|a| self.annotation_rect(a));
                let mut moved = drag.original.clone();
                moved.translate(dx, dy);
                if let Some(slot) = self.annotations.get_mut(drag.index) {
                    *slot = moved;
                }
                let new_rect = self.annotations.get(drag.index).map(|a| self.annotation_rect(a));
                let mut dirty: Option<Rect> = None;
                for r in [old_rect, new_rect].into_iter().flatten() {
                    let r = inflate_rect(r, 8);
                    dirty = Some(match dirty {
                        Some(u) => union_rect(u, r),
                        None => r,
                    });
                }
                if let Some(d) = dirty {
                    self.invalidate_clamped(d);
                }
            }
            self.move_drag = Some(drag);
            return;
        }
        let Some(sel) = self.sel else {
            return;
        };
        if self.draft.is_none() {
            return;
        }
        let (px, py) = clamp_point_to_rect(sel, cx, cy);
        let shift = shift_down();
        let old_bounds = self.draft.as_ref().map(|d| bounds_to_rect(d.bounds(self.font_px, self.scale)));
        if let Some(d) = self.draft.as_mut() {
            match d {
                Annotation::Rect { x1, y1, .. }
                | Annotation::Arrow { x1, y1, .. }
                | Annotation::Mosaic { x1, y1, .. } => {
                    *x1 = px;
                    *y1 = py;
                }
                Annotation::Circle { x0, y0, x1, y1, .. } => {
                    if shift {
                        // Shift 约束为正圆：取横纵位移较大值作为边长并保持拖拽方向。
                        let dx = px - *x0;
                        let dy = py - *y0;
                        let side = dx.abs().max(dy.abs());
                        *x1 = *x0 + if dx < 0 { -side } else { side };
                        *y1 = *y0 + if dy < 0 { -side } else { side };
                    } else {
                        *x1 = px;
                        *y1 = py;
                    }
                }
                Annotation::Freehand { points, .. } => {
                    let start = points.first().copied().unwrap_or((px, py));
                    if shift {
                        // 自由画笔按住 Shift：退化为从起点到当前点的直线。
                        points.clear();
                        points.push(start);
                        points.push((px, py));
                    } else if points
                        .last()
                        .is_none_or(|&(lx, ly)| (lx - px).abs() + (ly - py).abs() >= 2)
                    {
                        points.push((px, py));
                    }
                }
                Annotation::Text { .. } | Annotation::Number { .. } => {}
            }
        }
        let new_bounds = self.draft.as_ref().map(|d| bounds_to_rect(d.bounds(self.font_px, self.scale)));
        let pad = 6 + self.stroke();
        let mut dirty = new_bounds.map(|b| inflate_rect(b, pad));
        if let Some(ob) = old_bounds {
            let ob = inflate_rect(ob, pad);
            dirty = Some(match dirty {
                Some(d) => union_rect(d, ob),
                None => ob,
            });
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(d);
        }
    }

    fn on_lbutton_up(&mut self, cx: i32, cy: i32) {
        // 任何一次鼠标抬起（框选、绘制/移动/缩放标注、拖动滑杆）后都重新计时，
        // 以便忽略紧随其后由全局自动化工具注入的无扫描码 Ctrl+C / Enter。
        self.pointer_released_at = Some(Instant::now());
        if self.slider_dragging {
            self.slider_dragging = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        if self.color_slider_dragging {
            self.color_slider_dragging = false;
            record_recent_color(&mut self.recent_colors, self.current_color);
            unsafe {
                let _ = ReleaseCapture();
            }
            self.update_toolbar();
            return;
        }
        // 取色模式：抬起只结束按压，不提交标注或移动，保持取色工具激活。
        if self.is_picking() {
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        if self.sel_resize_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            // 选区调整结束不改写释放点、不重排工具条，保持位置稳定。
            self.invalidate(None);
            return;
        }
        if self.resize_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(sel) = self.sel {
                self.invalidate_clamped(inflate_rect(sel, 4));
            }
            return;
        }
        if self.move_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        if self.selecting {
            self.selecting = false;
            let px = cx.clamp(0, self.w - 1);
            let py = cy.clamp(0, self.h - 1);
            let moved = (px - self.click_origin.0).abs() > 4
                || (py - self.click_origin.1).abs() > 4;
            let window_pick = if moved { None } else { self.pending_window.take() };
            self.pending_window = None;
            self.snap_windows.clear();
            unsafe {
                let _ = ReleaseCapture();
            }
            if let Some(win) = window_pick {
                // 单击（未明显拖动）：选中光标下的整个窗口。
                self.sel = Some(win);
                self.sel_release = Some((px, py));
                self.complete_selection();
                return;
            }
            let sel = rect_from_points(self.sel_anchor.0, self.sel_anchor.1, px, py);
            if sel.w < 3 || sel.h < 3 {
                // 太小视为误触：取消选区
                self.sel = None;
                self.sel_release = None;
                self.toolbar_fixed_origin = None;
                self.selected_ann = None;
                self.toolbar.clear();
                self.toolbar_dividers.clear();
                self.toolbar_bounds = None;
                self.reset_hover_state();
                self.invalidate(None);
                return;
            }
            self.sel = Some(sel);
            self.sel_release = Some((px, py));
            self.complete_selection();
            return;
        }
        if let Some(draft) = self.draft.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            let keep = match &draft {
                Annotation::Rect { x0, y0, x1, y1, .. }
                | Annotation::Circle { x0, y0, x1, y1, .. }
                | Annotation::Mosaic { x0, y0, x1, y1, .. } => {
                    (x1 - x0).abs() >= 2 && (y1 - y0).abs() >= 2
                }
                Annotation::Arrow { x0, y0, x1, y1, .. } => {
                    let dx = (x1 - x0) as f64;
                    let dy = (y1 - y0) as f64;
                    dx * dx + dy * dy >= 16.0
                }
                Annotation::Freehand { points, .. } => points.len() >= 2,
                Annotation::Text { .. } | Annotation::Number { .. } => true,
            };
            let bounds = bounds_to_rect(draft.bounds(self.font_px, self.scale));
            let count_before = self.annotations.len();
            if keep {
                self.push_undo();
                self.annotations.push(draft);
                let idx = self.annotations.len() - 1;
                self.select_annotation(Some(idx));
            }
            self.invalidate_clamped(inflate_rect(bounds, 8 + self.stroke()));
            if self.annotations.len() != count_before {
                self.invalidate_toolbar();
            }
        }
    }

    /// 选区确定后的统一收尾：录屏选区回传矩形并关闭；截图选区初始化标注工具条并处理自动复制。
    fn complete_selection(&mut self) {
        let Some(sel) = self.sel else {
            return;
        };
        self.hover_window = None;
        self.pending_window = None;
        self.snap_windows.clear();
        if self.select_for_record {
            let rect = Rect {
                x: sel.x + self.ox,
                y: sel.y + self.oy,
                w: sel.w,
                h: sel.h,
            };
            if let Some(cb) = &self.opts.on_action {
                cb(CaptureAction::Record(rect));
            }
            self.close();
            return;
        }
        self.annotations.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.selected_ann = None;
        self.draft = None;
        self.text_input = None;
        // 新选区重新开始：清理取色状态并回到默认工具。
        self.set_pick_shift_intercept(false);
        self.pick_cursor = None;
        self.pick_prev_tool = None;
        if self.tool == Tool::PickColor {
            self.tool = Tool::Rect;
        }
        self.pointer_released_at = Some(Instant::now());
        self.toolbar_fixed_origin = None;
        self.update_toolbar();
        self.invalidate(None);
        if self.opts.auto_copy {
            if let Some(img) = self.composite() {
                let _ = clipboard::copy_image_to_clipboard(self.hwnd, &img);
            }
        }
    }

    /// 复制当前选区（含标注）到剪贴板；成功后关闭截图浮层。
    fn copy_selection_and_close(&mut self) {
        if let Some(img) = self.composite() {
            match clipboard::copy_image_to_clipboard(self.hwnd, &img) {
                Ok(()) => self.close(),
                Err(e) => self.show_error("复制失败", &e.to_string()),
            }
        }
    }

    fn on_capture_changed(&mut self) {
        // 意外丢失鼠标捕获（如 Alt+Tab）时按抬起处理。
        if self.color_slider_dragging {
            record_recent_color(&mut self.recent_colors, self.current_color);
            self.update_toolbar();
        }
        self.slider_dragging = false;
        self.color_slider_dragging = false;
        self.move_drag = None;
        self.resize_drag = None;
        if self.sel_resize_drag.take().is_some() {
            self.invalidate(None);
        }
        if self.long_sel_resize.take().is_some() {
            let _ = unsafe { ReleaseCapture() };
        }
        if self.selecting || self.draft.is_some() {
            let (sx, sy) = wutil::cursor_pos();
            self.on_lbutton_up(sx - self.ox, sy - self.oy);
        }
    }

    fn on_rbutton_down(&mut self) {
        // 取色模式：右键只退出取色并恢复原工具，不关闭浮层。
        if self.is_picking() {
            self.exit_pick_mode();
            return;
        }
        if self.text_input.is_some() {
            self.cancel_text();
            return;
        }
        self.close();
    }

    /// 关闭浮层：先清理拖拽状态，避免 DestroyWindow 释放鼠标捕获时触发 WM_CAPTURECHANGED 误提交选区。
    fn close(&mut self) {
        self.set_pick_shift_intercept(false);
        self.stop_long_shot();
        self.selecting = false;
        self.pick_cursor = None;
        self.pick_prev_tool = None;
        self.draft = None;
        self.text_input = None;
        self.selected_ann = None;
        self.move_drag = None;
        self.resize_drag = None;
        self.sel_resize_drag = None;
        self.long_sel_resize = None;
        self.toolbar_fixed_origin = None;
        self.slider_dragging = false;
        self.color_slider_dragging = false;
        self.hover = None;
        self.tooltip_armed = false;
        self.tooltip_action = None;
        self.kill_hover_timers();
        self.pointer_released_at = None;
        self.hover_window = None;
        self.pending_window = None;
        self.snap_windows.clear();
        LONG_HUD_PTR.with(|c| c.set(ptr::null_mut()));
        let mut long_windows = Vec::new();
        if !self.long_hud.0.is_null() {
            long_windows.push(self.long_hud);
            self.long_hud = HWND::default();
        }
        long_windows.append(&mut self.long_borders);
        long_windows.append(&mut self.long_corners);
        for slot in [
            &mut self.long_overlap_tint,
            &mut self.long_overlap_line,
            &mut self.long_overlap_label,
        ] {
            if !slot.0.is_null() {
                long_windows.push(*slot);
                *slot = HWND::default();
            }
        }
        unsafe {
            for h in long_windows {
                if !h.0.is_null() {
                    let _ = DestroyWindow(h);
                }
            }
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn copy_shortcut_ready(&self) -> bool {
        !self.select_for_record && self.sel.is_some() && !self.selecting && !self.is_picking()
    }

    fn on_key_down(&mut self, vk: u16, scan_code: u8, repeat: bool) {
        const VK_ESCAPE_U: u16 = 0x1B;
        const VK_RETURN_U: u16 = 0x0D;
        const VK_BACK_U: u16 = 0x08;
        const VK_DELETE_U: u16 = 0x2E;
        const VK_C_U: u16 = 0x43;
        const VK_Y_U: u16 = 0x59;
        const VK_Z_U: u16 = 0x5A;
        let copy_shortcut_allowed = !synthetic_copy_shortcut_ignored(
            scan_code,
            self.pointer_released_at.map(|at| at.elapsed()),
        );
        // 取色模式：Esc 退出取色并恢复原工具（不关闭浮层）；Shift 切换色号格式（RGB / 十六进制）；
        // C 复制当前格式色号。其余快捷键忽略，避免误触发复制截图/删除/撤销标注。
        if self.is_picking() {
            const VK_ESCAPE_U: u16 = 0x1B;
            if vk == VK_ESCAPE_U {
                self.exit_pick_mode();
            } else if is_shift_vk(vk as u32) {
                if !repeat {
                    self.toggle_pick_format();
                }
            } else if vk == VK_C_U && !repeat {
                self.copy_picked_color();
            }
            return;
        }
        if vk == VK_ESCAPE_U {
            if self.text_input.is_some() {
                self.cancel_text();
            } else {
                // Esc 与工具条「取消」联动。
                self.on_toolbar(ButtonAction::Cancel);
            }
        } else if self.text_input.is_some() {
            if vk == VK_RETURN_U {
                self.commit_text();
            }
        } else if vk == VK_RETURN_U {
            // Enter 与 Ctrl+C 均联动工具条「复制」：复制并退出截图浮层。
            if copy_shortcut_allowed && self.copy_shortcut_ready() {
                self.on_toolbar(ButtonAction::Copy);
            }
        } else if ctrl_down() && vk == VK_C_U {
            if copy_shortcut_allowed && self.copy_shortcut_ready() {
                self.on_toolbar(ButtonAction::Copy);
            }
        } else if vk == VK_DELETE_U || vk == VK_BACK_U {
            self.delete_selected();
        } else if ctrl_down() && vk == VK_Z_U {
            if shift_down() {
                self.redo_last();
            } else {
                self.undo_last();
            }
        } else if ctrl_down() && vk == VK_Y_U {
            self.redo_last();
        }
    }

    fn on_char(&mut self, code: u32) {
        if self.text_input.is_none() {
            return;
        }
        match code {
            0x0D | 0x0A => {
                self.commit_text();
                return;
            }
            0x1B => {
                self.cancel_text();
                return;
            }
            0x08 => {
                let mut changed = false;
                if let Some(t) = self.text_input.as_mut() {
                    changed = t.text.pop().is_some();
                }
                if changed {
                    if let Some(t) = &self.text_input {
                        let r = self.text_edit_rect(t);
                        self.invalidate_clamped(r);
                    }
                }
                return;
            }
            _ => {}
        }
        if code < 0x20 || code == 0x7F {
            return;
        }
        let Some(ch) = char::from_u32(code) else {
            return;
        };
        let mut changed = false;
        if let Some(t) = self.text_input.as_mut() {
            if t.text.chars().count() < 256 {
                t.text.push(ch);
                changed = true;
            }
        }
        if changed {
            if let Some(t) = &self.text_input {
                let r = self.text_edit_rect(t);
                self.invalidate_clamped(r);
            }
        }
    }

    fn commit_text(&mut self) {
        let Some(t) = self.text_input.take() else {
            return;
        };
        let edit_rect = self.text_edit_rect(&t);
        let trimmed = t.text.trim().to_string();
        match t.editing_index {
            Some(idx) if idx < self.annotations.len() => {
                if trimmed.is_empty() {
                    self.push_undo();
                    self.annotations.remove(idx);
                    self.selected_ann = None;
                } else {
                    self.push_undo();
                    if let Some(Annotation::Text { x, y, text, color }) = self.annotations.get_mut(idx) {
                        *x = t.x;
                        *y = t.y;
                        *text = trimmed;
                        *color = t.color;
                    }
                    self.selected_ann = Some(idx);
                }
                self.invalidate_clamped(inflate_rect(edit_rect, 8));
                self.invalidate_toolbar();
            }
            _ => {
                if !trimmed.is_empty() {
                    self.push_undo();
                    self.annotations.push(Annotation::Text {
                        x: t.x,
                        y: t.y,
                        text: trimmed,
                        color: t.color,
                    });
                    self.selected_ann = Some(self.annotations.len() - 1);
                    self.invalidate_toolbar();
                } else {
                    self.selected_ann = None;
                }
                self.invalidate_clamped(inflate_rect(edit_rect, 8));
            }
        }
    }

    fn cancel_text(&mut self) {
        let Some(t) = self.text_input.take() else {
            return;
        };
        let edit_rect = self.text_edit_rect(&t);
        self.invalidate_clamped(inflate_rect(edit_rect, 4));
    }

    fn notify_action(&self, ok: bool, text: &str) {
        self.notify_action_reveal(ok, text, None);
    }

    /// 发送操作结果提示，并携带可在系统通知点击后定位的文件路径。
    fn notify_action_reveal(&self, ok: bool, text: &str, reveal: Option<PathBuf>) {
        if let Some(cb) = &self.opts.on_action {
            cb(CaptureAction::Notice { ok, text: text.to_string(), reveal });
        }
    }

    fn composite_plain(&self) -> Option<ImageBuf> {
        let sel = self.sel?;
        compose_annotated_region(
            &self.screen,
            self.w,
            self.h,
            sel,
            &[],
            self.font,
            0,
            self.scale,
        )
    }

    fn run_ocr(&mut self) {
        let Some(img) = self.composite_plain() else {
            self.notify_action(false, "无法生成选区图像");
            return;
        };
        match ocr::recognize_with_engine(&img) {
            Ok((text, engine)) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    self.notify_action(false, "未识别到文字");
                    self.show_error("文字识别", "未识别到文字");
                } else {
                    // 不再直接复制到剪贴板：把清理过分隔空格的文本交给前台识别结果窗口，
                    // 用户可在可编辑文本域中修改、按大爆炸分词点选后再选择复制。
                    if let Some(cb) = &self.opts.on_action {
                        cb(CaptureAction::TextRecognized {
                            text: trimmed.to_string(),
                            engine: engine.to_string(),
                        });
                    }
                    self.close();
                }
            }
            Err(e) => {
                let msg = format!("文字识别失败: {e:#}");
                self.notify_action(false, &msg);
                self.show_error("文字识别失败", &msg);
            }
        }
    }

    fn run_qr(&mut self) {
        let Some(img) = self.composite_plain() else {
            self.notify_action(false, "无法生成选区图像");
            return;
        };
        match qr::decode(&img) {
            Ok(Some(text)) => {
                if let Some(cb) = &self.opts.on_action {
                    cb(CaptureAction::QrDecoded { text });
                }
                self.close();
            }
            Ok(None) => {
                self.notify_action(false, "未识别到二维码");
                self.show_error("二维码识别", "未识别到二维码");
            }
            Err(e) => {
                let msg = format!("二维码识别失败: {e:#}");
                self.notify_action(false, &msg);
                self.show_error("二维码识别失败", &msg);
            }
        }
    }

    fn on_toolbar(&mut self, action: ButtonAction) {
        match action {
            ButtonAction::Tool(t) => {
                if t == Tool::PickColor {
                    self.enter_pick_mode();
                } else {
                    if self.tool == Tool::PickColor || self.pick_prev_tool.is_some() {
                        self.exit_pick_mode();
                    }
                    self.tool = t;
                }
                self.invalidate_toolbar();
                self.invalidate_brush_preview();
            }
            ButtonAction::Color(i) => self.select_recent_color(i),
            ButtonAction::ColorSlider => {}
            ButtonAction::WidthSlider => {}
            ButtonAction::Undo => self.undo_last(),
            ButtonAction::Redo => self.redo_last(),
            ButtonAction::Copy => self.copy_selection_and_close(),
            ButtonAction::Save => {
                if let Some(img) = self.composite() {
                    let stem = save::screenshot_stem(&save::now_parts());
                    match save::save_png(&self.opts.save_dir, &stem, &img) {
                        Ok(path) => {
                            let text = format!("截图已保存到 {}", path.display());
                            self.notify_action_reveal(true, &text, Some(path));
                            self.close();
                        }
                        Err(e) => self.show_error("保存失败", &e.to_string()),
                    }
                }
            }
            ButtonAction::Pin => {
                if let Some(sel) = self.sel {
                    if let Some(img) = self.composite() {
                        // 贴图窗口出现在截图选区原位置（屏幕坐标左上角），不跟随鼠标位置。
                        match pin::spawn_pin_window_at(img, (sel.x + self.ox, sel.y + self.oy)) {
                            Ok(()) => self.close(),
                            Err(e) => self.show_error("贴图失败", &e.to_string()),
                        }
                    }
                }
            }
            ButtonAction::LongShot => self.start_long_shot(),
            ButtonAction::Record => {
                if let Some(sel) = self.sel {
                    let rect = Rect {
                        x: sel.x + self.ox,
                        y: sel.y + self.oy,
                        w: sel.w,
                        h: sel.h,
                    };
                    if let Some(cb) = &self.opts.on_action {
                        cb(CaptureAction::Record(rect));
                    }
                    self.close();
                }
            }
            ButtonAction::Ocr => self.run_ocr(),
            ButtonAction::Qr => self.run_qr(),
            ButtonAction::Cancel => self.close(),
        }
    }

    fn restore_overlay_after_long_failure(&mut self) {
        self.stop_long_shot();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(self.hwnd);
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn stop_long_shot(&mut self) {
        LONG_AUTO_ACTIVE.with(|c| c.set(false));
        LONG_WHEEL_TARGET.with(|c| c.set(0));
        if let Some(hook) = self.long_wheel_hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
        if let Some(hook) = self.long_keyboard_hook.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
        unsafe {
            let _ = KillTimer(self.hwnd, LONG_POLL_TIMER_ID);
            let _ = KillTimer(self.hwnd, LONG_OVERLAP_TIMER_ID);
            if !self.long_hud.0.is_null() {
                let _ = ShowWindow(self.long_hud, SW_HIDE);
            }
            for h in self.long_borders.iter().chain(self.long_corners.iter()) {
                if !h.0.is_null() {
                    let _ = ShowWindow(*h, SW_HIDE);
                }
            }
        }
        self.reset_long_overlap_animation();
        if self.long_sel_resize.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.long_shot = None;
    }

    fn set_long_status(&mut self, text: &str, ok: bool) {
        let mut changed = false;
        if let Some(st) = self.long_shot.as_mut() {
            if st.status != text || st.status_ok != ok {
                st.status = text.to_string();
                st.status_ok = ok;
                changed = true;
            }
        }
        if changed && !self.long_hud.0.is_null() {
            unsafe {
                let _ = InvalidateRect(self.long_hud, None, false);
            }
        }
    }

    /// 进入滚动长截图模式：隐藏冻结浮层，只保留选区外可穿透边框与玻璃控制条，
    /// 目标窗口保持可见并可正常接收滚轮；抓取首帧后按稳定帧自动拼接。
    fn start_long_shot(&mut self) {
        let Some(sel) = self.sel else {
            return;
        };
        if self.select_for_record || sel.w < 8 || sel.h < 8 {
            return;
        }
        if self.long_hud.0.is_null() {
            self.show_error("长截图不可用", "无法创建长截图控制条");
            return;
        }
        let screen_x = self.ox + sel.x;
        let screen_y = self.oy + sel.y;
        self.reset_hover_state();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DwmFlush();
        }
        // 等待 DWM 完成隐藏合成，避免首帧抓进冻结浮层残影。
        std::thread::sleep(Duration::from_millis(70));
        let Some(first) = capture_region_bgra(screen_x, screen_y, sel.w, sel.h) else {
            self.show_error("长截图失败", "无法抓取选区画面");
            self.restore_overlay_after_long_failure();
            return;
        };
        let max_height = scrollshot::max_scrollshot_height(sel.w as u32, sel.h as u32);
        let Some(stitcher) = ScrollStitcher::new(sel.w as u32, sel.h as u32, max_height, &first) else {
            self.show_error("长截图失败", "选区尺寸无效");
            self.restore_overlay_after_long_failure();
            return;
        };
        let Some(first_sig) = scrollshot::analyze_frame(&first, sel.w as usize, sel.h as usize) else {
            self.show_error("长截图失败", "选区尺寸无效");
            self.restore_overlay_after_long_failure();
            return;
        };
        let hash = frame_fingerprint(&first);
        let esc_down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) & (0x8000u16 as i16)) != 0 };
        self.reset_long_overlap_animation();
        self.long_shot = Some(LongShotState {
            stitcher,
            screen_x,
            screen_y,
            width: sel.w,
            height: sel.h,
            last_poll_frame: first,
            last_poll_hash: hash,
            last_poll_sig: first_sig,
            stable_polls: 2,
            last_attempt_hash: hash,
            overlap_rows: None,
            wheel_hint: None,
            status: "滚动页面开始截取".to_string(),
            status_ok: true,
            esc_was_down: esc_down,
            hud_hover: None,
            auto_state: AutoScrollState::Idle,
            auto_sent: None,
            auto_next_scroll_at: None,
            auto_no_change_rounds: 0,
            auto_px_per_unit: None,
            auto_input_grace_until: None,
        });
        self.position_long_hud();
        // 低层滚轮/键盘钩子：滚动时即时触发抓帧更新“上一屏已有”标记，自动滚动时捕获用户中断；
        // 任一安装失败不阻塞，仍由 140ms 轮询兜底。
        LONG_WHEEL_TARGET.with(|c| c.set(self.hwnd.0 as isize));
        if self.long_wheel_hook.is_none() {
            let hinstance = wutil::module_instance();
            if let Ok(hook) =
                unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(long_mouse_wheel_hook), hinstance, 0) }
            {
                self.long_wheel_hook = Some(hook);
            }
        }
        if self.long_keyboard_hook.is_none() {
            let hinstance = wutil::module_instance();
            if let Ok(hook) =
                unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(long_keyboard_hook), hinstance, 0) }
            {
                self.long_keyboard_hook = Some(hook);
            }
        }
        unsafe {
            for h in self.long_borders.iter().chain(self.long_corners.iter()) {
                if !h.0.is_null() {
                    let _ = ShowWindow(*h, SW_SHOWNOACTIVATE);
                    let _ = InvalidateRect(*h, None, false);
                }
            }
            let _ = ShowWindow(self.long_hud, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(self.long_hud, None, false);
            let _ = SetTimer(self.hwnd, LONG_POLL_TIMER_ID, LONG_POLL_INTERVAL_MS, None);
            let _ = SetTimer(
                self.hwnd,
                LONG_OVERLAP_TIMER_ID,
                LONG_OVERLAP_ANIM_MS,
                None,
            );
        }
    }

    fn position_long_hud(&self) {
        let Some(sel) = self.sel else {
            return;
        };
        if !self.long_hud.0.is_null() {
            let layout = long_hud_layout(self.scale);
            let s = self.scale.max(0.5);
            let offset = (8.0 * s).round() as i32;
            let mut x = sel.x;
            if x + layout.width > self.w - 4 {
                x = self.w - layout.width - 4;
            }
            x = x.clamp(4, (self.w - layout.width - 4).max(4));
            let mut y = sel.y + sel.h + offset;
            if y + layout.height > self.h - 4 {
                y = sel.y - layout.height - offset;
            }
            y = y.clamp(4, (self.h - layout.height - 4).max(4));
            unsafe {
                let _ = SetWindowPos(
                    self.long_hud,
                    None,
                    self.ox + x,
                    self.oy + y,
                    layout.width,
                    layout.height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let radius = (10.0 * s).round().max(4.0) as i32;
                let radius = radius.min(layout.height / 2).max(1);
                let rgn = CreateRoundRectRgn(0, 0, layout.width + 1, layout.height + 1, radius * 2, radius * 2);
                if !rgn.0.is_null() && SetWindowRgn(self.long_hud, rgn, true) == 0 {
                    let _ = DeleteObject(HGDIOBJ(rgn.0));
                }
            }
        }
        if !self.long_borders.is_empty() {
            let s = self.scale.max(0.5);
            let border = (4.0 * s).round().max(2.0) as i32;
            let strips = long_border_strips(sel, border);
            unsafe {
                for (hwnd, strip) in self.long_borders.iter().zip(strips) {
                    if hwnd.0.is_null() {
                        continue;
                    }
                    let _ = SetWindowPos(
                        *hwnd,
                        None,
                        self.ox + strip.x,
                        self.oy + strip.y,
                        strip.w.max(1),
                        strip.h.max(1),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        if !self.long_corners.is_empty() {
            let (arm, thickness) = long_corner_metrics(self.scale);
            let rects = long_corner_rects(sel, self.scale);
            unsafe {
                for (hwnd, (corner, rect)) in self.long_corners.iter().zip(rects) {
                    if hwnd.0.is_null() {
                        continue;
                    }
                    let _ = SetWindowPos(
                        *hwnd,
                        None,
                        self.ox + rect.x,
                        self.oy + rect.y,
                        rect.w.max(1),
                        rect.h.max(1),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    let (h_arm, v_arm) = long_corner_arm_rects(corner, arm, thickness);
                    let hr = CreateRectRgn(h_arm.x, h_arm.y, h_arm.x + h_arm.w, h_arm.y + h_arm.h);
                    let vr = CreateRectRgn(v_arm.x, v_arm.y, v_arm.x + v_arm.w, v_arm.y + v_arm.h);
                    if !hr.0.is_null() && !vr.0.is_null() {
                        let rgn = CreateRectRgn(0, 0, 0, 0);
                        if !rgn.0.is_null() {
                            let _ = CombineRgn(rgn, hr, vr, RGN_OR);
                            if SetWindowRgn(*hwnd, rgn, true) == 0 {
                                let _ = DeleteObject(HGDIOBJ(rgn.0));
                            }
                        }
                        let _ = DeleteObject(HGDIOBJ(hr.0));
                        let _ = DeleteObject(HGDIOBJ(vr.0));
                    }
                }
            }
        }
    }

    fn hide_long_overlap_windows(&self) {
        unsafe {
            for h in [
                self.long_overlap_tint,
                self.long_overlap_line,
                self.long_overlap_label,
            ] {
                if !h.0.is_null() {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
        }
    }

    fn reset_long_overlap_animation(&mut self) {
        self.long_overlap_anim_rows = 0.0;
        self.long_overlap_anim_target = 0.0;
        self.long_overlap_anim_last = None;
        self.long_overlap_visible = false;
        self.long_overlap_rendered_rows = 0.0;
        self.hide_long_overlap_windows();
    }

    /// 更新「上一屏已有」覆盖区的目标重叠行数；实际显示高度由 16ms 定时器做缩放跟随动画，
    /// 覆盖窗一旦出现就保持常亮不随每次拼接隐藏/重显，避免自动滚动过程中闪烁。
    fn update_long_overlap_windows(&mut self, overlap_rows: Option<i32>) {
        let Some(sel) = self.sel else {
            return;
        };
        if let Some(rows) = overlap_rows.filter(|&r| r > 0 && r < sel.h) {
            self.long_overlap_anim_target = rows as f32;
            self.long_overlap_anim_last = None;
            self.step_long_overlap_animation();
        }
    }

    /// 推进重叠覆盖区高度动画并更新分层窗；只改尺寸/位置，不反复隐藏或无效化整个窗口。
    fn step_long_overlap_animation(&mut self) {
        let Some(sel) = self.sel else {
            return;
        };
        if self.long_overlap_tint.0.is_null()
            || self.long_overlap_line.0.is_null()
            || self.long_overlap_label.0.is_null()
        {
            return;
        }
        let target = self
            .long_overlap_anim_target
            .clamp(0.0, (sel.h - 1).max(0) as f32);
        if !self.long_overlap_visible && target <= 0.5 {
            self.long_overlap_anim_last = None;
            return;
        }
        let now = Instant::now();
        let dt = self
            .long_overlap_anim_last
            .map(|last| now.duration_since(last).as_secs_f32())
            .unwrap_or(LONG_OVERLAP_ANIM_MS as f32 / 1000.0)
            .clamp(0.001, 0.05);
        self.long_overlap_anim_last = Some(now);
        let diff = target - self.long_overlap_anim_rows;
        self.long_overlap_anim_rows = advance_overlap_rows(self.long_overlap_anim_rows, target, dt);
        if diff.abs() <= 0.35 {
            self.long_overlap_anim_rows = target;
        }
        let rows = self
            .long_overlap_anim_rows
            .clamp(0.0, (sel.h - 1).max(0) as f32);
        if !self.long_overlap_visible && rows < 1.0 {
            return;
        }
        if self.long_overlap_visible
            && (rows - self.long_overlap_rendered_rows).abs() < 0.05
            && (rows - target).abs() < 0.5
        {
            return;
        }
        self.long_overlap_rendered_rows = rows;
        let display_rows = rows.round().max(1.0) as i32;
        let s = self.scale.max(0.5);
        let line_h = (2.0 * s).round().max(2.0) as i32;
        let tint = Rect {
            x: sel.x,
            y: sel.y,
            w: sel.w,
            h: display_rows.max(line_h).min(sel.h),
        };
        let line_y = (sel.y + display_rows - line_h)
            .clamp(sel.y, (sel.y + sel.h - line_h).max(sel.y));
        let line = Rect {
            x: sel.x,
            y: line_y,
            w: sel.w,
            h: line_h,
        };
        let label_text = "上一屏已有";
        let pad_x = (10.0 * s).round().max(6.0) as i32;
        let gap = (4.0 * s).round().max(3.0) as i32;
        let edge = (8.0 * s).round().max(4.0) as i32;
        let label_w = (self.measure_ui_bold(label_text) + pad_x * 2).max((48.0 * s).round() as i32);
        let label_h = (22.0 * s).round().max(18.0) as i32;
        let label_x = (sel.x + sel.w - label_w - edge)
            .clamp(sel.x + gap, (sel.x + sel.w - label_w - gap).max(sel.x + gap));
        let mut label_y = line.y - gap - label_h;
        if label_y < sel.y + gap {
            label_y = (line.y + line_h + gap)
                .min(sel.y + sel.h - label_h - gap)
                .max(sel.y + gap);
        }
        let label = Rect {
            x: label_x,
            y: label_y,
            w: label_w.max(1),
            h: label_h.max(1),
        };
        unsafe {
            let _ = SetWindowPos(
                self.long_overlap_tint,
                None,
                self.ox + tint.x,
                self.oy + tint.y,
                tint.w.max(1),
                tint.h.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.long_overlap_line,
                None,
                self.ox + line.x,
                self.oy + line.y,
                line.w.max(1),
                line.h.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.long_overlap_label,
                None,
                self.ox + label.x,
                self.oy + label.y,
                label.w,
                label.h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if !self.long_overlap_visible {
                let radius = (label.h as f32 * 0.5).round().max(2.0) as i32;
                let rgn = CreateRoundRectRgn(0, 0, label.w + 1, label.h + 1, radius * 2, radius * 2);
                if !rgn.0.is_null() && SetWindowRgn(self.long_overlap_label, rgn, true) == 0 {
                    let _ = DeleteObject(HGDIOBJ(rgn.0));
                }
                for h in [
                    self.long_overlap_tint,
                    self.long_overlap_line,
                    self.long_overlap_label,
                ] {
                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                    let _ = InvalidateRect(h, None, false);
                }
                self.long_overlap_visible = true;
            }
        }
    }

    /// 暂停自动滚动（用户中断或点击暂停），保留已有结果，用户可点击继续或手动滚动。
    fn pause_auto_scroll(&mut self) {
        let mut paused = false;
        if let Some(st) = self.long_shot.as_mut() {
            if st.auto_state == AutoScrollState::Running {
                st.auto_state = AutoScrollState::Paused;
                st.auto_sent = None;
                st.auto_next_scroll_at = None;
                st.auto_no_change_rounds = 0;
                st.status = "已暂停，可继续或手动滚动".to_string();
                st.status_ok = true;
                paused = true;
            }
        }
        if paused {
            LONG_AUTO_ACTIVE.with(|c| c.set(false));
            if !self.long_hud.0.is_null() {
                unsafe {
                    let _ = InvalidateRect(self.long_hud, None, false);
                }
            }
        }
    }

    /// 点击「自动/继续」：把光标移到选区中心保证滚轮落在选区内容上，随后由轮询发送滚轮。
    fn start_or_resume_auto_scroll(&mut self) {
        let Some(st) = self.long_shot.as_ref() else {
            return;
        };
        if matches!(st.auto_state, AutoScrollState::Running | AutoScrollState::Finished) {
            return;
        }
        let center_x = st.screen_x + st.width / 2;
        let center_y = st.screen_y + st.height / 2;
        unsafe {
            // 选区外框/四角/重叠标记均为 WS_EX_TRANSPARENT，光标在选区中心时滚轮直达目标窗口。
            let _ = SetCursorPos(center_x, center_y);
        }
        if let Some(st) = self.long_shot.as_mut() {
            st.auto_state = AutoScrollState::Running;
            st.auto_sent = None;
            st.auto_no_change_rounds = 0;
            st.auto_next_scroll_at = Some(Instant::now() + Duration::from_millis(120));
            st.auto_input_grace_until = Some(Instant::now() + Duration::from_millis(260));
            st.status = "自动滚动中…".to_string();
            st.status_ok = true;
        }
        LONG_AUTO_ACTIVE.with(|c| c.set(true));
        if !self.long_hud.0.is_null() {
            unsafe {
                let _ = InvalidateRect(self.long_hud, None, false);
            }
        }
        self.on_long_poll();
    }

    fn toggle_auto_scroll(&mut self) {
        let state = self
            .long_shot
            .as_ref()
            .map(|st| st.auto_state)
            .unwrap_or(AutoScrollState::Finished);
        match state {
            AutoScrollState::Running => self.pause_auto_scroll(),
            AutoScrollState::Idle | AutoScrollState::Paused => self.start_or_resume_auto_scroll(),
            AutoScrollState::Finished => {}
        }
    }

    /// 自动滚动期间的任意真实键盘/鼠标输入：暂停自动滚动，保留结果可继续。
    fn on_long_user_input(&mut self, vk_code: usize) {
        // 启动自动滚动的点击其抬起事件与光标归位可能紧随其后，短暂宽限内忽略鼠标事件。
        if vk_code == 0 {
            if let Some(st) = self.long_shot.as_ref() {
                if st.auto_input_grace_until.is_some_and(|until| Instant::now() < until) {
                    return;
                }
            }
        }
        if vk_code == VK_ESCAPE.0 as usize {
            if let Some(st) = self.long_shot.as_mut() {
                if st.auto_state == AutoScrollState::Running {
                    st.esc_was_down = true;
                }
            }
        }
        self.pause_auto_scroll();
    }

    /// 发送下一次自动滚动滚轮：目标位移固定为选区高度的一半，滚轮增量由实测像素位移校准。
    fn send_auto_scroll_step(&mut self) {
        let Some(st) = self.long_shot.as_ref() else {
            return;
        };
        if st.auto_state != AutoScrollState::Running || st.auto_sent.is_some() {
            return;
        }
        let target_shift = auto_scroll_target_shift(st.height);
        let lines = wheel_scroll_lines();
        let units = auto_scroll_wheel_units(
            target_shift,
            self.scale,
            st.height,
            st.auto_px_per_unit,
            lines,
        );
        let send_units = units.round().clamp(AUTO_SCROLL_MIN_UNITS, AUTO_SCROLL_MAX_UNITS) as i32;
        if send_units <= 0 {
            return;
        }
        if let Some(st) = self.long_shot.as_mut() {
            st.auto_sent = Some((Instant::now(), send_units as f32));
            st.auto_next_scroll_at = None;
            // 自动滚动直接以目标位移作为候选提示，不让系统行高估算覆盖已校准的增量。
            st.wheel_hint = Some((Instant::now(), target_shift));
        }
        send_mouse_wheel(-send_units);
    }

    /// 滚轮事件：立即抓一帧并重置轮询计时，滚动过程中及时刷新重叠标记；
    /// 向下滚动时按系统滚轮行数估算预期位移，作为候选位移提示交给像素行匹配确认。
    fn on_long_wheel(&mut self, delta: i32) {
        let Some((height, scale)) = self
            .long_shot
            .as_ref()
            .map(|st| (st.height, self.scale))
        else {
            return;
        };
        let hint = if delta < 0 {
            Some(estimate_wheel_shift_px(-delta, scale, height))
        } else {
            None
        };
        let auto_state = self
            .long_shot
            .as_ref()
            .map(|st| st.auto_state)
            .unwrap_or(AutoScrollState::Idle);
        if auto_state == AutoScrollState::Running {
            // 自动滚动自己注入的滚轮（用户手动滚轮会先投递 USER_INPUT 暂停自动滚动）：
            // 目标位移提示已在校准后设置，分段注入的事件无需逐个触发整帧抓取，交给轮询即可。
            return;
        }
        if let Some(st) = self.long_shot.as_mut() {
            st.wheel_hint = hint.map(|px| (Instant::now(), px));
        }
        self.on_long_poll();
        unsafe {
            let _ = KillTimer(self.hwnd, LONG_POLL_TIMER_ID);
            let _ = SetTimer(self.hwnd, LONG_POLL_TIMER_ID, LONG_POLL_INTERVAL_MS, None);
        }
    }

    fn on_long_poll(&mut self) {
        let Some(st) = self.long_shot.as_ref() else {
            return;
        };
        let (sx, sy, sw, sh) = (st.screen_x, st.screen_y, st.width, st.height);
        let esc_down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) & (0x8000u16 as i16)) != 0 };
        let (esc_pressed, auto_running) = {
            let Some(st) = self.long_shot.as_mut() else {
                return;
            };
            let pressed = esc_down && !st.esc_was_down;
            st.esc_was_down = esc_down;
            (pressed, st.auto_state == AutoScrollState::Running)
        };
        if esc_pressed {
            // 自动滚动中第一次 Esc 仅暂停自动滚动（仍可继续）；未自动滚动时 Esc 取消长截图。
            if auto_running {
                self.pause_auto_scroll();
                return;
            }
            self.cancel_long_shot();
            return;
        }
        // 正在拖拽边缘/四角调整选区：暂停抓帧拼接，等松手后按新选区重启。
        if self.long_sel_resize.is_some() {
            return;
        }
        let Some(frame) = capture_region_bgra(sx, sy, sw, sh) else {
            return;
        };
        let Some(sig) = scrollshot::analyze_frame(&frame, sw as usize, sh as usize) else {
            return;
        };
        let hint = self.long_shot.as_ref().and_then(|st| {
            st.wheel_hint
                .filter(|(at, _)| at.elapsed() < Duration::from_millis(1500))
                .map(|(_, px)| px)
        });
        let mut changed = false;
        let mut overlap_changed = false;
        {
            let Some(st) = self.long_shot.as_mut() else {
                return;
            };
            // 稳定帧判定不再要求整帧完全相等：动图/视频区域持续变化时，只要其余内容行
            // 仍在原位置就视为画面稳定，避免动图永久打断「重复帧」判定。
            let mostly_same = frame == st.last_poll_frame
                || scrollshot::frames_mostly_same(&st.last_poll_sig, &sig);
            if mostly_same {
                if st.stable_polls < 2 {
                    st.stable_polls += 1;
                }
            } else {
                st.stable_polls = 0;
            }
            st.last_poll_hash = frame_fingerprint(&frame);
            st.last_poll_frame = frame;
            st.last_poll_sig = sig.clone();
            let static_to_base = st.stitcher.is_same_position_as_base(&sig);
            let overlap = if static_to_base {
                None
            } else {
                st.stitcher.overlap_preview(&sig, hint)
            };
            let overlap_rows = overlap.map(|v| v as i32);
            if overlap_rows != st.overlap_rows {
                st.overlap_rows = overlap_rows;
                overlap_changed = true;
            }
            if st.auto_state == AutoScrollState::Running {
                if let Some((sent_at, _)) = st.auto_sent {
                    if static_to_base
                        && Instant::now().duration_since(sent_at) >= AUTO_SCROLL_RESPONSE_TIMEOUT
                    {
                        st.auto_sent = None;
                        st.auto_no_change_rounds = st.auto_no_change_rounds.saturating_add(1);
                        if st.auto_no_change_rounds >= AUTO_SCROLL_MAX_NO_CHANGE {
                            st.auto_state = AutoScrollState::Finished;
                            st.auto_next_scroll_at = None;
                            st.status = "已滚动到底部，自动滚动已停止".to_string();
                            st.status_ok = true;
                            changed = true;
                        } else {
                            st.auto_next_scroll_at = Some(Instant::now());
                        }
                    }
                }
            }
            if st.stable_polls >= 2 && st.last_poll_hash != st.last_attempt_hash && !static_to_base {
                st.last_attempt_hash = st.last_poll_hash;
                let outcome = st.stitcher.push_frame_with_sig(&st.last_poll_frame, sig, hint);
                match outcome {
                    ScrollAppend::Unchanged | ScrollAppend::InvalidFrame => {}
                    ScrollAppend::Appended { shift, total_height } => {
                        if let Some((_, sent_units)) = st.auto_sent.take() {
                            if sent_units > 0.5 {
                                let observed = shift as f32 / sent_units;
                                let target_shift = auto_scroll_target_shift(st.height) as f32;
                                let merged = if (shift as f32) > target_shift * 1.25 {
                                    // 本轮明显超过目标（初始估算偏小或应用步长变大）：
                                    // 直接以实测值并再保守放大 8%，让下一轮立即缩小滚轮量。
                                    observed * 1.08
                                } else {
                                    st.auto_px_per_unit
                                        .map_or(observed, |old| old * 0.3 + observed * 0.7)
                                };
                                st.auto_px_per_unit = Some(merged.clamp(0.01, 100.0));
                            }
                            st.auto_no_change_rounds = 0;
                            st.auto_next_scroll_at =
                                Some(Instant::now() + AUTO_SCROLL_NEXT_DELAY);
                        }
                        st.status = match st.auto_state {
                            AutoScrollState::Running => {
                                format!("自动滚动中 · {total_height} px")
                            }
                            AutoScrollState::Paused => format!("已暂停 · {total_height} px"),
                            _ => format!("已截取 {total_height} px"),
                        };
                        st.status_ok = true;
                        changed = true;
                        if st.overlap_rows.take().is_some() {
                            overlap_changed = true;
                        }
                        st.wheel_hint = None;
                    }
                    ScrollAppend::DirectConcat { total_height } => {
                        let sent = st.auto_sent.take();
                        if st.auto_state == AutoScrollState::Running {
                            st.auto_state = AutoScrollState::Paused;
                            st.auto_next_scroll_at = None;
                            st.auto_no_change_rounds = 0;
                            if let Some((_, sent_units)) = sent {
                                if sent_units > 0.5 {
                                    let nominal =
                                        auto_scroll_target_shift(st.height) as f32 / sent_units;
                                    let current = st.auto_px_per_unit.unwrap_or(nominal).max(0.01);
                                    st.auto_px_per_unit = Some((current * 1.6).min(100.0));
                                }
                            }
                        }
                        st.status = format!("无重叠，已首尾直连 · {total_height} px");
                        st.status_ok = true;
                        changed = true;
                        if st.overlap_rows.take().is_some() {
                            overlap_changed = true;
                        }
                        st.wheel_hint = None;
                    }
                    ScrollAppend::NoOverlap => {
                        let sent = st.auto_sent.take();
                        if st.auto_state == AutoScrollState::Running {
                            st.auto_state = AutoScrollState::Paused;
                            st.auto_next_scroll_at = None;
                            st.auto_no_change_rounds = 0;
                            if let Some((_, sent_units)) = sent {
                                if sent_units > 0.5 {
                                    // 位移过大导致无重叠：提高每单位像素估计，下次继续时减小步长。
                                    let nominal =
                                        auto_scroll_target_shift(st.height) as f32 / sent_units;
                                    let current = st.auto_px_per_unit.unwrap_or(nominal).max(0.01);
                                    st.auto_px_per_unit = Some((current * 1.6).min(100.0));
                                }
                            }
                        }
                        st.status = "未找到重叠，请小幅滚动".to_string();
                        st.status_ok = false;
                        changed = true;
                    }
                    ScrollAppend::HeightLimit => {
                        st.auto_sent = None;
                        st.auto_next_scroll_at = None;
                        st.auto_state = AutoScrollState::Finished;
                        st.status = format!("已达最大高度 {} px，请完成", st.stitcher.max_height());
                        st.status_ok = false;
                        changed = true;
                    }
                }
            }
        }
        if overlap_changed {
            let rows = self.long_shot.as_ref().and_then(|st| st.overlap_rows);
            self.update_long_overlap_windows(rows);
        }
        LONG_AUTO_ACTIVE.with(|c| {
            c.set(
                self.long_shot
                    .as_ref()
                    .is_some_and(|st| st.auto_state == AutoScrollState::Running),
            )
        });
        let send_due = self.long_shot.as_ref().is_some_and(|st| {
            st.auto_state == AutoScrollState::Running
                && st.auto_sent.is_none()
                && st.stable_polls >= 2
                && st.auto_next_scroll_at.is_none_or(|at| Instant::now() >= at)
        });
        if send_due {
            self.send_auto_scroll_step();
        }
        if changed && !self.long_hud.0.is_null() {
            unsafe {
                let _ = InvalidateRect(self.long_hud, None, false);
            }
        }
    }

    fn cancel_long_shot(&mut self) {
        self.stop_long_shot();
        self.close();
    }

    fn finish_long_shot(&mut self) {
        let Some(st) = self.long_shot.as_ref() else {
            return;
        };
        let width = st.stitcher.width();
        let height = st.stitcher.total_height();
        let data = st.stitcher.data().to_vec();
        let img = match ImageBuf::from_bgra(data, width, height) {
            Ok(img) => img,
            Err(e) => {
                self.show_error("长截图失败", &format!("生成图像失败: {e:#}"));
                return;
            }
        };
        let stem = save::long_screenshot_stem(&save::now_parts());
        let save_res = save::save_png(&self.opts.save_dir, &stem, &img);
        let clip_res = clipboard::copy_image_to_clipboard(self.hwnd, &img);
        let dims = format!("{width}×{height}");
        match (save_res, clip_res) {
            (Ok(path), Ok(())) => {
                let text = format!("长截图已保存并复制到剪贴板（{dims}）：{}", path.display());
                self.stop_long_shot();
                self.notify_action_reveal(true, &text, Some(path));
                self.close();
            }
            (Ok(path), Err(e)) => {
                let text = format!("长截图已保存到 {}，但复制失败: {e:#}", path.display());
                self.stop_long_shot();
                self.notify_action_reveal(false, &text, Some(path));
                self.close();
            }
            (Err(e), Ok(())) => {
                let text = format!("长截图已复制到剪贴板，但保存失败: {e:#}");
                self.stop_long_shot();
                self.notify_action(false, &text);
                self.close();
            }
            (Err(save_err), Err(clip_err)) => {
                let msg = format!("保存失败: {save_err:#}\n复制失败: {clip_err:#}");
                self.show_error("长截图失败", &msg);
                self.set_long_status("保存并复制失败，可重试", false);
            }
        }
    }

    fn paint_long_hud(&mut self, hwnd: HWND) {
        let layout = long_hud_layout(self.scale);
        let (w, h) = (layout.width, layout.height);
        let s = self.scale.max(0.5);
        let hover = self.long_shot.as_ref().and_then(|st| st.hud_hover);
        let status = self
            .long_shot
            .as_ref()
            .map(|st| st.status.clone())
            .unwrap_or_default();
        let status_ok = self.long_shot.as_ref().is_none_or(|st| st.status_ok);
        let auto_state = self
            .long_shot
            .as_ref()
            .map(|st| st.auto_state)
            .unwrap_or(AutoScrollState::Finished);
        let auto_label = auto_state.label();
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                {
                    let back = std::slice::from_raw_parts_mut(self.back_dib.bits, self.back_dib.byte_len());
                    let mut c = Canvas::new(back, self.w, self.h);
                    let card = Rect { x: 0, y: 0, w, h };
                    let radius = (10.0 * s).min(h as f32 * 0.5);
                    c.fill_rounded_rect_gradient(
                        card,
                        radius,
                        Rgba::new(34, 38, 48, 255),
                        Rgba::new(24, 28, 36, 255),
                        true,
                    );
                    c.stroke_rounded_rect(card, radius, 1.0, Rgba::new(255, 255, 255, 38));
                    let btn_radius = (7.0 * s).min(layout.finish.h as f32 * 0.5);
                    let auto_hover =
                        hover == Some(LongHudButton::Auto) && auto_state != AutoScrollState::Finished;
                    match auto_state {
                        AutoScrollState::Running => {
                            let fill = if auto_hover {
                                Rgba::new(58, 174, 136, 255)
                            } else {
                                Rgba::new(42, 148, 114, 255)
                            };
                            c.fill_rounded_rect(layout.auto_scroll, btn_radius, fill);
                            c.stroke_rounded_rect(
                                layout.auto_scroll,
                                btn_radius,
                                1.0,
                                Rgba::new(255, 255, 255, 88),
                            );
                        }
                        AutoScrollState::Paused => {
                            let fill = if auto_hover {
                                Rgba::new(210, 142, 62, 255)
                            } else {
                                Rgba::new(188, 124, 50, 255)
                            };
                            c.fill_rounded_rect(layout.auto_scroll, btn_radius, fill);
                            c.stroke_rounded_rect(
                                layout.auto_scroll,
                                btn_radius,
                                1.0,
                                Rgba::new(255, 255, 255, 82),
                            );
                        }
                        AutoScrollState::Idle => {
                            if auto_hover {
                                c.fill_rounded_rect(
                                    layout.auto_scroll,
                                    btn_radius,
                                    Rgba::new(255, 255, 255, 36),
                                );
                            }
                            c.stroke_rounded_rect(
                                layout.auto_scroll,
                                btn_radius,
                                1.0,
                                Rgba::new(255, 255, 255, if auto_hover { 72 } else { 38 }),
                            );
                        }
                        AutoScrollState::Finished => {
                            c.fill_rounded_rect(
                                layout.auto_scroll,
                                btn_radius,
                                Rgba::new(255, 255, 255, 8),
                            );
                        }
                    }
                    let finish_fill = if hover == Some(LongHudButton::Finish) {
                        Rgba::new(92, 150, 255, 255)
                    } else {
                        Rgba::new(72, 132, 255, 255)
                    };
                    c.fill_rounded_rect(layout.finish, btn_radius, finish_fill);
                    c.stroke_rounded_rect(layout.finish, btn_radius, 1.0, Rgba::new(255, 255, 255, 74));
                    if hover == Some(LongHudButton::Cancel) {
                        c.fill_rounded_rect(layout.cancel, btn_radius, Rgba::new(255, 255, 255, 38));
                        c.stroke_rounded_rect(layout.cancel, btn_radius, 1.0, Rgba::new(255, 255, 255, 66));
                    }
                }
                let _ = GdiFlush();
                let _ = BitBlt(hdc, 0, 0, w, h, self.back_dc.0, 0, 0, SRCCOPY);
                let to_rc = |r: Rect| RECT {
                    left: r.x,
                    top: r.y,
                    right: r.x + r.w,
                    bottom: r.y + r.h,
                };
                let status_color = if status_ok { rgb(238, 243, 252) } else { rgb(255, 176, 128) };
                draw::draw_text_in_rect(
                    hdc,
                    self.ui_font,
                    status_color,
                    to_rc(layout.status),
                    &status,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOCLIP,
                );
                let auto_color = if auto_state == AutoScrollState::Finished {
                    rgb(142, 150, 164)
                } else {
                    rgb(255, 255, 255)
                };
                draw::draw_text_in_rect(
                    hdc,
                    self.ui_font_bold,
                    auto_color,
                    to_rc(layout.auto_scroll),
                    auto_label,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                );
                draw::draw_text_in_rect(
                    hdc,
                    self.ui_font_bold,
                    rgb(255, 255, 255),
                    to_rc(layout.finish),
                    "完成",
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                );
                draw::draw_text_in_rect(
                    hdc,
                    self.ui_font,
                    rgb(255, 96, 104),
                    to_rc(layout.cancel),
                    "取消",
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                );
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    unsafe fn paint_long_border(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !hdc.0.is_null() {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(rgb(104, 150, 255));
            if !brush.0.is_null() {
                let _ = FillRect(hdc, &rc, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }

    unsafe fn paint_long_overlap_fill(&self, hwnd: HWND, color: COLORREF) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !hdc.0.is_null() {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(color);
            if !brush.0.is_null() {
                let _ = FillRect(hdc, &rc, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }

    fn paint_long_overlap_label(&self, hwnd: HWND) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let brush = CreateSolidBrush(rgb(26, 122, 92));
                if !brush.0.is_null() {
                    let _ = FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
                draw::draw_text_in_rect(
                    hdc,
                    self.ui_font_bold,
                    rgb(255, 255, 255),
                    rc,
                    "上一屏已有",
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                );
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    /// 长截图模式下边缘/四角窗口对应的缩放句柄；顺序与创建顺序一致：
    /// `long_borders = [上, 下, 左, 右]`，`long_corners = [左上, 右上, 左下, 右下]`。
    fn long_handle_for_hwnd(&self, hwnd: HWND) -> Option<SelHandle> {
        for (i, h) in self.long_borders.iter().enumerate() {
            if h.0 == hwnd.0 {
                return match i {
                    0 => Some(SelHandle::N),
                    1 => Some(SelHandle::S),
                    2 => Some(SelHandle::W),
                    3 => Some(SelHandle::E),
                    _ => None,
                };
            }
        }
        for (i, h) in self.long_corners.iter().enumerate() {
            if h.0 == hwnd.0 {
                return match i {
                    0 => Some(SelHandle::Nw),
                    1 => Some(SelHandle::Ne),
                    2 => Some(SelHandle::Sw),
                    3 => Some(SelHandle::Se),
                    _ => None,
                };
            }
        }
        None
    }

    /// 长截图拖拽结束（鼠标抬起或捕获被系统收回）：选区确实变化时用新选区重新抓首帧，
    /// 旧拼接结果按旧宽高生成已失效，直接重启长截图。
    fn finish_long_selection_drag(&mut self) {
        let Some(drag) = self.long_sel_resize.take() else {
            return;
        };
        let changed = self.sel != Some(drag.orig);
        if changed {
            if let Some(sel) = self.sel {
                self.sel_release = Some((sel.x + sel.w / 2, sel.y + sel.h / 2));
            }
            if self.long_shot.is_some() {
                self.stop_long_shot();
                self.start_long_shot();
            }
        }
    }

    fn handle_long_hud(&mut self, hwnd: HWND, msg: u32, _wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        if self.long_borders.iter().any(|h| h.0 == hwnd.0)
            || self.long_corners.iter().any(|h| h.0 == hwnd.0)
        {
            return match msg {
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_PAINT => {
                    unsafe {
                        self.paint_long_border(hwnd);
                    }
                    Some(LRESULT(0))
                }
                WM_SETCURSOR => {
                    // 拖拽中光标以已抓取句柄为准，避免光标移出细边框时闪回箭头。
                    let handle = self
                        .long_sel_resize
                        .map(|d| d.handle)
                        .or_else(|| self.long_handle_for_hwnd(hwnd));
                    if let Some(handle) = handle {
                        if let Ok(cursor) = unsafe { LoadCursorW(HINSTANCE(ptr::null_mut()), handle.cursor()) } {
                            unsafe {
                                SetCursor(cursor);
                            }
                        }
                    }
                    Some(LRESULT(1))
                }
                WM_LBUTTONDOWN => {
                    if self.long_shot.is_some() && self.long_sel_resize.is_none() {
                        if let (Some(handle), Some(orig)) =
                            (self.long_handle_for_hwnd(hwnd), self.sel)
                        {
                            self.reset_long_overlap_animation();
                            self.long_sel_resize = Some(SelectionResizeDrag { handle, orig });
                            unsafe {
                                SetCapture(hwnd);
                            }
                        }
                    }
                    Some(LRESULT(0))
                }
                WM_MOUSEMOVE => {
                    if let Some(drag) = self.long_sel_resize {
                        let (sx, sy) = wutil::cursor_pos();
                        let cx = sx - self.ox;
                        let cy = sy - self.oy;
                        let next = resize_selection_rect(
                            drag.orig, drag.handle, cx, cy, self.w, self.h,
                        );
                        if self.sel != Some(next) {
                            self.sel = Some(next);
                            self.position_long_hud();
                        }
                        // 鼠标被捕获期间系统不一定再发 WM_SETCURSOR，主动维持缩放光标。
                        if let Ok(cursor) =
                            unsafe { LoadCursorW(HINSTANCE(ptr::null_mut()), drag.handle.cursor()) }
                        {
                            unsafe {
                                SetCursor(cursor);
                            }
                        }
                    }
                    Some(LRESULT(0))
                }
                WM_LBUTTONUP => {
                    if self.long_sel_resize.is_some() {
                        self.finish_long_selection_drag();
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                    Some(LRESULT(0))
                }
                WM_CAPTURECHANGED => {
                    self.finish_long_selection_drag();
                    Some(LRESULT(0))
                }
                _ => None,
            };
        }
        if !self.long_overlap_tint.0.is_null() && hwnd.0 == self.long_overlap_tint.0 {
            return match msg {
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_PAINT => {
                    unsafe {
                        self.paint_long_overlap_fill(hwnd, rgb(72, 204, 148));
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            };
        }
        if !self.long_overlap_line.0.is_null() && hwnd.0 == self.long_overlap_line.0 {
            return match msg {
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_PAINT => {
                    unsafe {
                        self.paint_long_overlap_fill(hwnd, rgb(132, 242, 192));
                    }
                    Some(LRESULT(0))
                }
                _ => None,
            };
        }
        if !self.long_overlap_label.0.is_null() && hwnd.0 == self.long_overlap_label.0 {
            return match msg {
                WM_ERASEBKGND => Some(LRESULT(1)),
                WM_PAINT => {
                    self.paint_long_overlap_label(hwnd);
                    Some(LRESULT(0))
                }
                _ => None,
            };
        }
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                self.paint_long_hud(hwnd);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                let (x, y) = wutil::lparam_xy(lparam);
                let layout = long_hud_layout(self.scale);
                let auto_enabled = self
                    .long_shot
                    .as_ref()
                    .is_some_and(|st| st.auto_state != AutoScrollState::Finished);
                let hover = if auto_enabled && rect_contains(layout.auto_scroll, x, y) {
                    Some(LongHudButton::Auto)
                } else if rect_contains(layout.finish, x, y) {
                    Some(LongHudButton::Finish)
                } else if rect_contains(layout.cancel, x, y) {
                    Some(LongHudButton::Cancel)
                } else {
                    None
                };
                let mut changed = false;
                if let Some(st) = self.long_shot.as_mut() {
                    if st.hud_hover != hover {
                        st.hud_hover = hover;
                        changed = true;
                    }
                }
                unsafe {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    if changed {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE_MSG => {
                let mut changed = false;
                if let Some(st) = self.long_shot.as_mut() {
                    if st.hud_hover.take().is_some() {
                        changed = true;
                    }
                }
                if changed {
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = wutil::lparam_xy(lparam);
                let layout = long_hud_layout(self.scale);
                let auto_enabled = self
                    .long_shot
                    .as_ref()
                    .is_some_and(|st| st.auto_state != AutoScrollState::Finished);
                if auto_enabled && rect_contains(layout.auto_scroll, x, y) {
                    unsafe {
                        let _ = PostMessageW(self.hwnd, WM_APP_LONG_AUTO, WPARAM(0), LPARAM(0));
                    }
                } else if rect_contains(layout.finish, x, y) {
                    unsafe {
                        let _ = PostMessageW(self.hwnd, WM_APP_LONG_FINISH, WPARAM(0), LPARAM(0));
                    }
                } else if rect_contains(layout.cancel, x, y) {
                    unsafe {
                        let _ = PostMessageW(self.hwnd, WM_APP_LONG_CANCEL, WPARAM(0), LPARAM(0));
                    }
                }
                Some(LRESULT(0))
            }
            WM_SETCURSOR => {
                if (lparam.0 as usize & 0xFFFF) as u32 == HTCLIENT {
                    unsafe {
                        if let Ok(c) = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_ARROW) {
                            SetCursor(c);
                            return Some(LRESULT(1));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn show_error(&self, title: &str, msg: &str) {
        let title = craftools_core::i18n::translate(title);
        let caption = wutil::wide(&craftools_core::i18n::translate(&format!("Craftools 截图 - {title}")));
        let text = wutil::wide(&craftools_core::i18n::translate(msg));
        unsafe {
            let _ = MessageBoxW(
                self.hwnd,
                PCWSTR(text.as_ptr()),
                PCWSTR(caption.as_ptr()),
                MB_OK | MB_ICONERROR | MB_TOPMOST,
            );
        }
    }

    /// 合成选区内的最终图像（底图裁剪 + 全部标注，alpha 置 255）。
    fn composite(&self) -> Option<ImageBuf> {
        let sel = self.sel?;
        compose_annotated_region(
            &self.screen,
            self.w,
            self.h,
            sel,
            &self.annotations,
            self.font,
            self.stroke(),
            self.scale,
        )
    }

    // ----- 消息分发 -------------------------------------------------------

    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                self.paint(hwnd);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = wutil::lparam_xy(lparam);
                self.on_lbutton_down(x, y);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                let (x, y) = wutil::lparam_xy(lparam);
                self.on_mouse_move(x, y);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE_MSG => {
                // 光标离开浮层：隐藏取色放大镜。
                if self.is_picking() {
                    self.set_pick_cursor(None);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = wutil::lparam_xy(lparam);
                self.on_lbutton_up(x, y);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                let delta = (((wparam.0 as u32) >> 16) as u16 as i16) as f32;
                self.on_mouse_wheel(delta / 120.0);
                Some(LRESULT(0))
            }
            WM_RBUTTONDOWN => {
                self.on_rbutton_down();
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                self.on_capture_changed();
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let scan_code = ((lparam.0 >> 16) & 0xFF) as u8;
                let repeat = ((lparam.0 as u64) & (1 << 30)) != 0;
                self.on_key_down(wparam.0 as u16, scan_code, repeat);
                Some(LRESULT(0))
            }
            // 取色模式吞掉按键抬起与系统按键（Alt+Shift 等），不让 DefWindowProc/输入法处理 Shift。
            WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                if self.is_picking() {
                    Some(LRESULT(0))
                } else {
                    None
                }
            }
            // 取色模式忽略输入法/键盘布局切换请求。
            WM_INPUTLANGCHANGEREQUEST => {
                if self.is_picking() {
                    Some(LRESULT(0))
                } else {
                    None
                }
            }
            WM_APP_PICK_SHIFT_FORMAT => {
                self.toggle_pick_format();
                Some(LRESULT(0))
            }
            WM_CHAR => {
                self.on_char(wparam.0 as u32);
                Some(LRESULT(0))
            }
            WM_SETCURSOR => {
                let hit = (lparam.0 as u64 & 0xFFFF) as u32;
                if hit == HTCLIENT {
                    let (sx, sy) = wutil::cursor_pos();
                    let (cx, cy) = (sx - self.ox, sy - self.oy);
                    if self.apply_cursor(cx, cy) {
                        return Some(LRESULT(1));
                    }
                }
                None
            }
            WM_TIMER => {
                if wparam.0 == HOVER_TIMER_ID {
                    unsafe {
                        let _ = KillTimer(hwnd, HOVER_TIMER_ID);
                    }
                    if let Some(action) = self.hover {
                        let has_label = self
                            .toolbar
                            .iter()
                            .any(|b| b.action == action && !b.label.is_empty());
                        if has_label {
                            self.tooltip_armed = true;
                            self.show_tooltip_now(action);
                        }
                    }
                    Some(LRESULT(0))
                } else if wparam.0 == HOVER_DISARM_TIMER_ID {
                    unsafe {
                        let _ = KillTimer(hwnd, HOVER_DISARM_TIMER_ID);
                    }
                    self.tooltip_armed = false;
                    self.hide_tooltip();
                    Some(LRESULT(0))
                } else if wparam.0 == LONG_POLL_TIMER_ID {
                    self.on_long_poll();
                    Some(LRESULT(0))
                } else if wparam.0 == LONG_OVERLAP_TIMER_ID {
                    self.step_long_overlap_animation();
                    Some(LRESULT(0))
                } else {
                    None
                }
            }
            WM_APP_LONG_FINISH => {
                self.finish_long_shot();
                Some(LRESULT(0))
            }
            WM_APP_LONG_CANCEL => {
                self.cancel_long_shot();
                Some(LRESULT(0))
            }
            WM_APP_LONG_WHEEL => {
                self.on_long_wheel(wparam.0 as i16 as i32);
                Some(LRESULT(0))
            }
            WM_APP_LONG_AUTO => {
                self.toggle_auto_scroll();
                Some(LRESULT(0))
            }
            WM_APP_LONG_USER_INPUT => {
                self.on_long_user_input(wparam.0);
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                self.close();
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

unsafe extern "system" fn overlay_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
        if !ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Overlay;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    // 避免任何意外 panic 穿过 extern "system" 边界。
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let ov = &mut *ptr;
        ov.handle(hwnd, msg, wparam, lparam)
    }));
    match result {
        Ok(Some(v)) => v,
        Ok(None) | Err(_) => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn long_hud_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = LONG_HUD_PTR.with(|c| c.get());
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let ov = &mut *ptr;
        ov.handle_long_hud(hwnd, msg, wparam, lparam)
    }));
    match result {
        Ok(Some(v)) => v,
        Ok(None) | Err(_) => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 在独立线程中运行浮层窗口与消息循环（阻塞直到窗口关闭）。
pub fn run_overlay(screen: CapturedScreen, opts: CaptureOptions, select_for_record: bool) {
    wutil::ensure_dpi_aware();
    let hinstance = wutil::module_instance();
    let class_name = wutil::wide(OVERLAY_CLASS);
    let hud_class_name = wutil::wide(LONG_HUD_CLASS);
    let title = wutil::wide(&craftools_core::i18n::translate(if select_for_record { RECORD_SELECT_TITLE } else { OVERLAY_TITLE }));
    unsafe {
        let cursor = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_CROSS).unwrap_or(HCURSOR(ptr::null_mut()));
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0),
            lpfnWndProc: Some(overlay_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: HICON(ptr::null_mut()),
            hCursor: cursor,
            hbrBackground: HBRUSH(ptr::null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            hIconSm: HICON(ptr::null_mut()),
        };
        // 类已注册时返回 0（ERROR_CLASS_ALREADY_EXISTS），忽略即可。
        RegisterClassExW(&wc);
        let hud_cursor = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_ARROW).unwrap_or(HCURSOR(ptr::null_mut()));
        let hud_wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0),
            lpfnWndProc: Some(long_hud_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: HICON(ptr::null_mut()),
            hCursor: hud_cursor,
            hbrBackground: HBRUSH(ptr::null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(hud_class_name.as_ptr()),
            hIconSm: HICON(ptr::null_mut()),
        };
        RegisterClassExW(&hud_wc);

        let hwnd = match CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            screen.origin_x,
            screen.origin_y,
            screen.width,
            screen.height,
            HWND::default(),
            HMENU(ptr::null_mut()),
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let Some(overlay) = Overlay::new(hwnd, screen, opts, select_for_record) else {
            let _ = DestroyWindow(hwnd);
            return;
        };
        let raw = Box::into_raw(Box::new(overlay));
        SetLastError(WIN32_ERROR(0));
        let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        if prev == 0 && GetLastError().0 != 0 {
            drop(Box::from_raw(raw));
            let _ = DestroyWindow(hwnd);
            return;
        }
        LONG_HUD_PTR.with(|c| c.set(raw));
        if let Ok(hud) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            PCWSTR(hud_class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            hinstance,
            None,
        ) {
            let _ = SetLayeredWindowAttributes(hud, COLORREF(0), 252, LWA_ALPHA);
            let _ = exclude_overlay_from_capture(hud);
            (*raw).long_hud = hud;
        }
        for _ in 0..4 {
            if let Ok(border) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                PCWSTR(hud_class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                hinstance,
                None,
            ) {
                let _ = SetLayeredWindowAttributes(border, COLORREF(0), 242, LWA_ALPHA);
                let _ = exclude_overlay_from_capture(border);
                (*raw).long_borders.push(border);
            }
        }
        for _ in 0..4 {
            if let Some(corner) = create_long_overlay_window(&hud_class_name, hinstance, 255, false)
            {
                (*raw).long_corners.push(corner);
            }
        }
        (*raw).long_overlap_tint =
            create_long_overlay_window(&hud_class_name, hinstance, LONG_OVERLAP_TINT_ALPHA, true)
                .unwrap_or_default();
        (*raw).long_overlap_line =
            create_long_overlay_window(&hud_class_name, hinstance, LONG_OVERLAP_LINE_ALPHA, true)
                .unwrap_or_default();
        (*raw).long_overlap_label = create_long_overlay_window(
            &hud_class_name,
            hinstance,
            LONG_OVERLAP_LABEL_ALPHA,
            true,
        )
        .unwrap_or_default();

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
        let _ = UpdateWindow(hwnd);
        // 浮层刚出现时光标通常没有移动事件：立即按当前光标位置高亮一次窗口。
        {
            let ov = &mut *raw;
            let (sx, sy) = wutil::cursor_pos();
            ov.on_mouse_move(sx - ov.ox, sy - ov.oy);
        }

        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, HWND::default(), 0, 0);
            if r.0 <= 0 {
                break;
            }
            // 取色模式跳过 TranslateMessage，避免输入法经消息转换收到 Shift 而切换中英文。
            if PICK_SHIFT_TARGET.with(|c| c.get()) == 0 {
                let _ = TranslateMessage(&msg);
            }
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annot::{AnnotRgb, RED};

    #[test]
    fn circle_and_freehand_annotations_are_rasterized_into_composite_while_circle_stays_hollow() {
        let (w, h) = (140i32, 100i32);
        let screen = ImageBuf::new_filled(w as u32, h as u32, [255, 255, 255, 255]).data;
        let sel = Rect { x: 0, y: 0, w, h };
        let anns = vec![
            Annotation::Circle { x0: 10, y0: 10, x1: 60, y1: 60, color: RED, width: 4 },
            Annotation::Freehand {
                points: vec![(75, 15), (95, 45), (115, 80)],
                color: AnnotRgb::new(10, 132, 255),
                width: 4,
            },
        ];
        let img = compose_annotated_region(
            &screen,
            w,
            h,
            sel,
            &anns,
            HFONT::default(),
            4,
            1.0,
        )
        .expect("composite");
        assert_eq!((img.width, img.height), (w as u32, h as u32));
        let pixel = |x: i32, y: i32| -> [u8; 4] {
            let i = ((y * w + x) * 4) as usize;
            [img.data[i], img.data[i + 1], img.data[i + 2], img.data[i + 3]]
        };
        // 圆心内部保持透明背景（空心圆）。
        assert_eq!(pixel(35, 35), [255, 255, 255, 255]);
        // 圆周上出现红色像素（BGRA: B 低、R 高）。
        let on_circle = pixel(35, 10);
        assert!(on_circle[2] > 180 && on_circle[0] < 120, "circle pixel={on_circle:?}");
        // 自由画笔折线路径上出现蓝色像素。
        let on_line = pixel(85, 30);
        assert!(on_line[0] > 150 && on_line[2] < 120, "freehand pixel={on_line:?}");
    }
    #[test]
    fn brush_cursor_ring_covers_crosshair_and_matches_stroke_width() {
        let (size, hotspot, data) = render_brush_cursor_image(20.0, 1.0, RED);
        assert_eq!(size, hotspot * 2 + 1);
        let pixel = |x: i32, y: i32| -> [u8; 4] {
            let i = ((y * size + x) * 4) as usize;
            [data[i], data[i + 1], data[i + 2], data[i + 3]]
        };
        // 圆心与十字重合处必须是当前画笔红色（不透明覆盖十字，而不是白色或反相的绿色）。
        let center = pixel(hotspot, hotspot);
        assert_eq!(center[3], 255);
        assert!(
            center[2] > 180 && center[0] < 120,
            "center must be covered by current brush color: {center:?}"
        );
        let inner = pixel(hotspot + 7, hotspot);
        assert_eq!(inner[3], 255);
        assert!(
            inner[2] > 180 && inner[0] < 120,
            "whole preview circle should be filled with brush color: {inner:?}"
        );
        // 圆外的十字横臂仍为白色（不透明白色，带描边）。
        let arm = pixel(hotspot + 12, hotspot);
        assert_eq!(arm, [255, 255, 255, 255]);
        // 圆边界外侧透明，不遮挡底图。
        let outside = pixel(0, 0);
        assert_eq!(outside[3], 0);
    }

    #[test]
    fn brush_cursor_creation_returns_valid_handle_for_thin_and_thick_strokes() {
        for stroke in [1.0f32, 4.0, 24.0] {
            let cursor = unsafe { create_brush_cursor(stroke, 1.0, RED) }
                .unwrap_or_else(|| panic!("create cursor for stroke {stroke}"));
            assert!(!cursor.0.is_null());
            unsafe {
                let _ = DestroyCursor(cursor);
            }
        }
    }

    #[test]
    fn overlay_buffer_reuses_dimmed_pixels_without_extra_fullscreen_copy() {
        let screen = [10u8, 20, 30, 0, 200, 100, 50, 128];
        let mut back = [0u8; 8];
        dim_screen_into(&mut back, &screen);
        assert_eq!(back[0], (10u32 * 118 / 255) as u8);
        assert_eq!(back[1], (20u32 * 118 / 255) as u8);
        assert_eq!(back[2], (30u32 * 126 / 255) as u8);
        assert_eq!(back[3], 255);
        assert_eq!(back[4], (200u32 * 118 / 255) as u8);
        assert_eq!(back[7], 255);
    }

    #[test]
    fn handle_resize_supports_corner_alt_center_and_shift_aspect() {
        let orig = Rect { x: 10, y: 10, w: 100, h: 50 };
        let free = resize_frame(orig, Corner::Se, 210, 120, false, false);
        assert_eq!(free, Rect { x: 10, y: 10, w: 200, h: 110 });
        let centered = resize_frame(orig, Corner::Se, 210, 120, true, false);
        assert_eq!(centered, Rect { x: -90, y: -50, w: 300, h: 170 });
        let aspect = resize_frame(orig, Corner::Se, 210, 120, false, true);
        assert_eq!(aspect.w * orig.h, aspect.h * orig.w);
        assert_eq!(aspect, Rect { x: 10, y: 10, w: 220, h: 110 });
        let nw = resize_frame(orig, Corner::Nw, 10, 10, false, false);
        assert_eq!(nw, Rect { x: 10, y: 10, w: 100, h: 50 });
        let bigger = resize_frame(orig, Corner::Nw, 0, 0, false, false);
        assert_eq!(bigger, Rect { x: 0, y: 0, w: 110, h: 60 });
    }

    #[test]
    fn color_band_includes_pure_black_and_white_endpoints() {
        assert_eq!(color_band_rgb(0.0), AnnotRgb::new(0, 0, 0));
        assert_eq!(color_band_rgb(1.0), AnnotRgb::new(255, 255, 255));
        assert_eq!(color_band_rgb(0.16), AnnotRgb::new(255, 0, 0));
        assert_ne!(color_band_rgb(0.32), color_band_rgb(0.48));
    }

    #[test]
    fn recent_colors_keep_three_most_recent_unique_entries() {
        let mut recent = vec![
            AnnotRgb::new(255, 59, 48),
            AnnotRgb::new(255, 204, 0),
            AnnotRgb::new(52, 199, 89),
        ];
        let blue = AnnotRgb::new(10, 132, 255);
        record_recent_color(&mut recent, blue);
        assert_eq!(recent, vec![blue, AnnotRgb::new(255, 59, 48), AnnotRgb::new(255, 204, 0)]);
        record_recent_color(&mut recent, AnnotRgb::new(255, 59, 48));
        assert_eq!(recent, vec![AnnotRgb::new(255, 59, 48), blue, AnnotRgb::new(255, 204, 0)]);
        assert_eq!(recent.len(), 3);
    }

    #[test]
    fn nearest_color_band_pos_round_trips_sampled_colors() {
        for t in [0.0f32, 0.16, 0.32, 0.48, 0.62, 0.76, 0.88, 1.0] {
            let c = color_band_rgb(t);
            let pos = nearest_color_band_pos(c);
            assert_eq!(color_band_rgb(pos), c, "t={t} pos={pos}");
        }
    }

    #[test]
    fn overlay_window_rect_translates_to_client_coordinates_and_clamps_to_screen() {
        let remote = Rect { x: 110, y: 80, w: 100, h: 60 };
        assert_eq!(
            overlay_window_rect(remote, 100, 50, 800, 600),
            Some(Rect { x: 10, y: 30, w: 100, h: 60 })
        );
        // 部分伸出屏幕的窗口裁剪到浮层范围内。
        let offscreen = Rect { x: 40, y: 20, w: 100, h: 80 };
        assert_eq!(
            overlay_window_rect(offscreen, 100, 50, 800, 600),
            Some(Rect { x: 0, y: 0, w: 40, h: 50 })
        );
        // 完全在屏幕外或裁剪后不足 2px 时丢弃。
        assert_eq!(overlay_window_rect(Rect { x: 0, y: 0, w: 50, h: 50 }, 100, 50, 800, 600), None);
        assert_eq!(overlay_window_rect(Rect { x: 101, y: 51, w: 1, h: 1 }, 100, 50, 800, 600), None);
    }

    #[test]
    fn synthetic_copy_shortcut_without_scan_code_is_ignored_right_after_pointer_release() {
        // 外部注入的 Ctrl+C 常把扫描码置 0（keybd_event/SendInput 未填扫描码），
        // 在鼠标抬起后的保护窗口内必须忽略，否则绘制批注/移动标注后也会复制并关闭截图浮层。
        assert!(synthetic_copy_shortcut_ignored(0, Some(Duration::from_millis(300))));
        assert!(!synthetic_copy_shortcut_ignored(0, Some(Duration::from_millis(2000))));
        assert!(!synthetic_copy_shortcut_ignored(0, None));
        // 真实键盘 Enter（0x1C）/ Ctrl+C（0x2E）即使落在保护窗口内也应正常复制并退出。
        assert!(!synthetic_copy_shortcut_ignored(0x1C, Some(Duration::from_millis(300))));
        assert!(!synthetic_copy_shortcut_ignored(0x2E, Some(Duration::from_millis(100))));
    }

    #[test]
    fn long_border_strips_sit_outside_the_captured_selection() {
        let sel = Rect { x: 100, y: 80, w: 400, h: 300 };
        let strips = long_border_strips(sel, 3);
        assert_eq!(strips[0], Rect { x: 97, y: 77, w: 406, h: 3 });
        assert_eq!(strips[1], Rect { x: 97, y: 380, w: 406, h: 3 });
        assert_eq!(strips[2], Rect { x: 97, y: 80, w: 3, h: 300 });
        assert_eq!(strips[3], Rect { x: 500, y: 80, w: 3, h: 300 });
        for s in strips {
            let separate = s.x + s.w <= sel.x
                || s.x >= sel.x + sel.w
                || s.y + s.h <= sel.y
                || s.y >= sel.y + sel.h;
            assert!(separate, "border strip {s:?} overlaps capture region {sel:?}");
        }
    }

    #[test]
    fn toolbar_stays_fixed_when_selection_is_resized_after_completion() {
        let sel = Rect { x: 100, y: 100, w: 400, h: 300 };
        let first = toolbar_place_rect(sel, (500, 400), None, 260, 32, 1920, 1080, 1.0);
        let fixed = Some((first.x, first.y));
        // 从右下角把选区拉大并改到下边缘释放，工具条仍沿用首次定位的坐标。
        let resized = Rect { x: 100, y: 100, w: 900, h: 700 };
        let after = toolbar_place_rect(resized, (1000, 800), fixed, 260, 32, 1920, 1080, 1.0);
        assert_eq!(after, first);
        // 若未锁定，新选区会把工具条挪到完全不同的位置（验证锁定确实生效）。
        let unlocked = toolbar_place_rect(resized, (1000, 800), None, 260, 32, 1920, 1080, 1.0);
        assert_ne!(unlocked, first);
    }

    #[test]
    fn small_selection_keeps_toolbar_outside_below_near_release_point() {
        let sel = Rect { x: 100, y: 100, w: 400, h: 300 };
        let anchor = (500, 400);
        let tb = toolbar_layout_rect(sel, anchor, 260, 32, 1920, 1080, 1.0);
        assert_eq!(tb.y, sel.y + sel.h + 6);
        // 水平方向以释放点为中心（不被选区左右边界拉走）。
        assert_eq!(tb.x + tb.w / 2, anchor.0);
    }

    #[test]
    fn release_in_upper_half_places_toolbar_above_selection() {
        let sel = Rect { x: 100, y: 100, w: 400, h: 300 };
        let tb = toolbar_layout_rect(sel, (100, 100), 260, 32, 1920, 1080, 1.0);
        assert_eq!(tb.y, sel.y - 6 - 32);
        assert!(tb.y + tb.h <= sel.y);
        // 靠近左边界时钳制到屏幕边距，仍贴近释放点。
        assert_eq!(tb.x, 4);
    }

    #[test]
    fn selection_at_bottom_edge_flips_toolbar_above() {
        let sel = Rect { x: 100, y: 700, w: 400, h: 360 };
        let tb = toolbar_layout_rect(sel, (500, 1060), 260, 32, 1920, 1080, 1.0);
        assert_eq!(tb.y, 700 - 6 - 32);
        assert!(tb.y + tb.h <= sel.y);
    }

    #[test]
    fn large_selection_places_toolbar_inside_near_bottom_right_release() {
        let sel = Rect { x: 40, y: 40, w: 1800, h: 1000 };
        let tb = toolbar_layout_rect(sel, (1840, 1040), 900, 32, 1920, 1080, 1.0);
        assert!(tb.x >= sel.x && tb.y >= sel.y);
        assert!(tb.x + tb.w <= sel.x + sel.w && tb.y + tb.h <= sel.y + sel.h);
        // 右下角内缩 8px，贴近右下角释放点。
        assert_eq!(tb.x + tb.w, sel.x + sel.w - 8);
        assert_eq!(tb.y + tb.h, sel.y + sel.h - 8);
    }

    #[test]
    fn large_selection_places_toolbar_inside_near_top_left_release() {
        let sel = Rect { x: 40, y: 40, w: 1800, h: 1000 };
        let tb = toolbar_layout_rect(sel, (40, 40), 900, 32, 1920, 1080, 1.0);
        assert!(tb.x >= sel.x && tb.y >= sel.y);
        assert!(tb.x + tb.w <= sel.x + sel.w && tb.y + tb.h <= sel.y + sel.h);
        // 从左上向右下反向框选时，工具条出现在左上角附近而不是固定在右下角。
        assert_eq!(tb.x, sel.x + 8);
        assert_eq!(tb.y, sel.y + 8);
    }

    #[test]
    fn fullscreen_selection_keeps_toolbar_inside_and_on_screen() {
        let sel = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let tb = toolbar_layout_rect(sel, (960, 540), 1000, 64, 1920, 1080, 1.5);
        assert!(tb.x >= 4 && tb.y >= 4);
        assert!(tb.x + tb.w <= 1916 && tb.y + tb.h <= 1076);
        assert!(tb.x >= sel.x && tb.y >= sel.y);
        assert!(tb.x + tb.w <= sel.x + sel.w && tb.y + tb.h <= sel.y + sel.h);
        // 工具条靠近释放点而不是贴在屏幕角落。
        assert!(tb.x <= 960 && 960 <= tb.x + tb.w);
        assert!(tb.y - 540 <= 16);
    }

    #[test]
    fn long_hud_layout_keeps_status_and_buttons_inside_card_without_overlap() {
        let layout = long_hud_layout(1.0);
        let inside = |r: Rect| {
            r.x >= 0 && r.y >= 0 && r.x + r.w <= layout.width && r.y + r.h <= layout.height
        };
        assert!(
            inside(layout.status)
                && inside(layout.auto_scroll)
                && inside(layout.finish)
                && inside(layout.cancel)
        );
        assert!(layout.status.x + layout.status.w <= layout.auto_scroll.x);
        assert!(layout.auto_scroll.x + layout.auto_scroll.w <= layout.finish.x);
        assert!(layout.finish.x + layout.finish.w <= layout.cancel.x);
        assert_eq!(layout.auto_scroll.h, layout.finish.h);
        assert_eq!(layout.finish.h, layout.cancel.h);
    }

    #[test]
    fn auto_scroll_target_shift_is_third_selection_height_to_keep_overlap() {
        assert_eq!(auto_scroll_target_shift(800), 267);
        assert_eq!(auto_scroll_target_shift(101), 34);
        assert_eq!(auto_scroll_target_shift(1), 1);
        assert_eq!(auto_scroll_target_shift(0), 1);
    }

    #[test]
    fn auto_scroll_wheel_units_follow_lines_dpi_and_calibration() {
        // 未校准：目标 267px、3 行/格，保守按每行 36px（每格 108px）→ 267/108 格 × 120。
        let initial = auto_scroll_initial_wheel_units(267, 1.0, 800, 3);
        assert!(
            (initial - (267.0 / 108.0 * 120.0)).abs() < 0.01,
            "initial={initial}"
        );
        assert!(initial < 360.0, "initial step should be under 3 wheel notches");
        // 已校准时按“每 wheel 单位像素数”换算，忽略系统行高估算。
        let calibrated = auto_scroll_wheel_units(267, 1.0, 800, Some(2.0), 3);
        assert!((calibrated - 133.5).abs() < 0.01, "calibrated={calibrated}");
        // 整页滚动模式：一格滚轮约 0.9×选区高度。
        let page = auto_scroll_wheel_units(267, 1.0, 800, None, u32::MAX);
        assert!(
            (page - (267.0 / 720.0 * 120.0)).abs() < 0.01,
            "page={page}"
        );
        // 极端估算夹取到上下限，避免无效输入。
        let min_units = auto_scroll_wheel_units(1, 0.5, 100, None, 1);
        assert!((min_units - AUTO_SCROLL_MIN_UNITS).abs() < 0.01);
        let max_units = auto_scroll_wheel_units(10_000, 1.0, 100, Some(0.0011), 3);
        assert!((max_units - AUTO_SCROLL_MAX_UNITS).abs() < 0.01);
    }

    #[test]
    fn overlap_height_animation_follows_target_without_jumping_or_overshooting() {
        let first = advance_overlap_rows(0.0, 400.0, 0.016);
        assert!(first > 0.0 && first < 200.0, "first={first}");
        let mut rows = first;
        for _ in 0..40 {
            rows = advance_overlap_rows(rows, 400.0, 0.016);
            assert!(rows <= 400.0);
        }
        assert!((rows - 400.0).abs() <= 0.35, "settled={rows}");
        // 目标缩小时平滑回退，不越过目标。
        let shrinking = advance_overlap_rows(400.0, 150.0, 0.016);
        assert!(shrinking > 150.0 && shrinking < 400.0);
    }

    #[test]
    fn auto_scroll_button_labels_reflect_state() {
        assert_eq!(AutoScrollState::Idle.label(), "自动");
        assert_eq!(AutoScrollState::Running.label(), "暂停");
        assert_eq!(AutoScrollState::Paused.label(), "继续");
        assert_eq!(AutoScrollState::Finished.label(), "已停止");
    }

    #[test]
    fn long_corner_markers_paint_l_shapes_outside_selection_corners() {
        let sel = Rect { x: 100, y: 80, w: 400, h: 300 };
        let (arm, t) = long_corner_metrics(1.0);
        let rects = long_corner_rects(sel, 1.0);
        for (corner, win) in rects {
            let (h_arm, v_arm) = long_corner_arm_rects(corner, arm, t);
            // 两条臂都在各自窗口内。
            for arm_rect in [h_arm, v_arm] {
                assert!(arm_rect.x >= 0 && arm_rect.y >= 0);
                assert!(arm_rect.x + arm_rect.w <= win.w);
                assert!(arm_rect.y + arm_rect.h <= win.h);
            }
            // 映射到选区坐标后，每条臂都完全位于选区之外，不会进入抓屏矩形。
            for arm_rect in [h_arm, v_arm] {
                let screen = Rect {
                    x: win.x + arm_rect.x,
                    y: win.y + arm_rect.y,
                    w: arm_rect.w,
                    h: arm_rect.h,
                };
                let separate = screen.x + screen.w <= sel.x
                    || screen.x >= sel.x + sel.w
                    || screen.y + screen.h <= sel.y
                    || screen.y >= sel.y + sel.h;
                assert!(
                    separate,
                    "{corner:?} arm {screen:?} overlaps capture region {sel:?}"
                );
            }
            // 两条臂在窗口内只重合成一个厚度×厚度的角，保持 L 形。
            let overlap_w = (h_arm.x + h_arm.w).min(v_arm.x + v_arm.w) - h_arm.x.max(v_arm.x);
            let overlap_h = (h_arm.y + h_arm.h).min(v_arm.y + v_arm.h) - h_arm.y.max(v_arm.y);
            assert_eq!((overlap_w, overlap_h), (t, t), "{corner:?}");
        }
    }

    #[test]
    fn wheel_shift_estimate_uses_lines_dpi_and_page_scroll() {
        // 一格滚轮（120）× 3 行 × 20px × 1.0 = 60px。
        assert_eq!(estimate_wheel_shift_from_lines(120, 1.0, 800, 3), 60);
        assert_eq!(estimate_wheel_shift_from_lines(240, 1.0, 800, 3), 120);
        // DPI 缩放影响行高，但最低按 0.5 倍估算。
        assert_eq!(estimate_wheel_shift_from_lines(120, 1.5, 800, 3), 90);
        assert_eq!(estimate_wheel_shift_from_lines(120, 0.2, 800, 3), 30);
        // 整页滚动（WHEEL_PAGESCROLL）按选区高度的 90% 估算。
        assert_eq!(estimate_wheel_shift_from_lines(120, 1.0, 800, u32::MAX), 720);
        // 不足一格的高精度滚轮增量也至少估算 1px。
        assert_eq!(estimate_wheel_shift_from_lines(1, 1.0, 800, 3), 15);
    }

    #[test]
    fn selection_edges_and_corners_offer_resize_handles() {
        let sel = Rect { x: 100, y: 100, w: 200, h: 150 };
        assert_eq!(selection_handle_at(sel, 100, 100, 1.0), Some(SelHandle::Nw));
        assert_eq!(selection_handle_at(sel, 300, 100, 1.0), Some(SelHandle::Ne));
        assert_eq!(selection_handle_at(sel, 100, 250, 1.0), Some(SelHandle::Sw));
        assert_eq!(selection_handle_at(sel, 300, 250, 1.0), Some(SelHandle::Se));
        assert_eq!(selection_handle_at(sel, 200, 100, 1.0), Some(SelHandle::N));
        assert_eq!(selection_handle_at(sel, 200, 250, 1.0), Some(SelHandle::S));
        assert_eq!(selection_handle_at(sel, 100, 175, 1.0), Some(SelHandle::W));
        assert_eq!(selection_handle_at(sel, 300, 175, 1.0), Some(SelHandle::E));
        assert_eq!(selection_handle_at(sel, 200, 175, 1.0), None);
        assert_eq!(selection_handle_at(sel, 50, 50, 1.0), None);
        // 高 DPI 下角手柄判定范围随缩放放宽。
        assert_eq!(selection_handle_at(sel, 80, 80, 2.0), Some(SelHandle::Nw));
    }

    #[test]
    fn dragging_one_selection_edge_moves_only_that_edge() {
        let sel = Rect { x: 100, y: 100, w: 200, h: 150 };
        assert_eq!(
            resize_selection_rect(sel, SelHandle::N, 200, 80, 500, 400),
            Rect { x: 100, y: 80, w: 200, h: 170 }
        );
        assert_eq!(
            resize_selection_rect(sel, SelHandle::S, 200, 300, 500, 400),
            Rect { x: 100, y: 100, w: 200, h: 200 }
        );
        assert_eq!(
            resize_selection_rect(sel, SelHandle::W, 60, 175, 500, 400),
            Rect { x: 60, y: 100, w: 240, h: 150 }
        );
        assert_eq!(
            resize_selection_rect(sel, SelHandle::E, 350, 175, 500, 400),
            Rect { x: 100, y: 100, w: 250, h: 150 }
        );
    }

    #[test]
    fn resizing_selection_clamps_to_screen_and_keeps_minimum_size() {
        let sel = Rect { x: 100, y: 100, w: 200, h: 150 };
        // 右下角反向拖过左上角：不翻转，保持 4px 最小尺寸。
        assert_eq!(
            resize_selection_rect(sel, SelHandle::Se, -50, -50, 500, 400),
            Rect { x: 100, y: 100, w: 4, h: 4 }
        );
        // 左上角反向拖过右下角：同样保持最小尺寸。
        assert_eq!(
            resize_selection_rect(sel, SelHandle::Nw, 499, 399, 500, 400),
            Rect { x: 296, y: 246, w: 4, h: 4 }
        );
        // 拖出屏幕边界时限制在屏幕内。
        assert_eq!(
            resize_selection_rect(sel, SelHandle::Se, 999, 999, 500, 400),
            Rect { x: 100, y: 100, w: 400, h: 300 }
        );
        assert_eq!(
            resize_selection_rect(sel, SelHandle::Nw, -20, -20, 500, 400),
            Rect { x: 0, y: 0, w: 300, h: 250 }
        );
    }

    #[test]
    fn eyedropper_formats_hex_and_rgb_and_samples_frozen_screen_pixel() {
        assert_eq!(format_hex((255, 128, 0)), "#FF8000");
        assert_eq!(format_hex((0, 0, 0)), "#000000");
        assert_eq!(format_hex((10, 11, 12)), "#0A0B0C");
        assert_eq!(format_rgb((255, 128, 0)), "rgb(255, 128, 0)");
        assert_eq!(format_rgb((0, 0, 0)), "rgb(0, 0, 0)");
        // 取色模式按 Shift 在十六进制与 CSS rgb() 之间切换当前显示/复制格式。
        assert_eq!(PickFormat::Hex.format((255, 128, 0)), "#FF8000");
        assert_eq!(PickFormat::Rgb.format((255, 128, 0)), "rgb(255, 128, 0)");
        assert_eq!(PickFormat::Hex.toggled(), PickFormat::Rgb);
        assert_eq!(PickFormat::Rgb.toggled(), PickFormat::Hex);
        assert_eq!(PickFormat::Hex.toggled().toggled(), PickFormat::Hex);

        // BGRA 缓冲：像素 (1,1) 的字节序为 b=30, g=20, r=10，采样必须还原为 (r,g,b)。
        let (w, h) = (3i32, 2i32);
        let mut screen = vec![0u8; (w * h * 4) as usize];
        let off = ((w + 1) * 4) as usize;
        screen[off..off + 4].copy_from_slice(&[30, 20, 10, 255]);
        assert_eq!(sample_screen_pixel(&screen, w, h, 1, 1), Some((10, 20, 30)));
        assert_eq!(sample_screen_pixel(&screen, w, h, 0, 0), Some((0, 0, 0)));
        // 越界或缓冲不足一律返回 None（painting 以中性灰格显示）。
        assert_eq!(sample_screen_pixel(&screen, w, h, -1, 0), None);
        assert_eq!(sample_screen_pixel(&screen, w, h, 3, 0), None);
        assert_eq!(sample_screen_pixel(&screen, w, h, 0, 2), None);
        assert_eq!(sample_screen_pixel(&screen[..off], w, h, 1, 1), None);
        assert_eq!(sample_screen_pixel(&screen, 0, 2, 0, 0), None);
    }

    #[test]
    fn pick_mode_shift_intercept_recognizes_generic_and_left_right_shift_only() {
        assert!(is_shift_vk(0x10));
        assert!(is_shift_vk(0xA0));
        assert!(is_shift_vk(0xA1));
        assert!(!is_shift_vk(0x43));
        assert!(!is_shift_vk(0x1B));
        assert!(!is_shift_vk(0x11));
    }

    #[test]
    fn eyedropper_loupe_layout_flips_and_clamps_inside_window_bounds() {
        let (win_w, win_h) = (800, 600);
        let inside = |layout: &LoupeLayout| {
            for r in [layout.frame, layout.label] {
                assert!(r.x >= 0 && r.y >= 0, "rect {r:?} negative");
                assert!(r.x + r.w <= win_w, "rect {r:?} exceeds width");
                assert!(r.y + r.h <= win_h, "rect {r:?} exceeds height");
            }
        };
        // 光标在左上：放大镜与标签默认放在光标右下。
        let top_left = loupe_layout((100, 100), win_w, win_h, 1.0, 120, 16, 2);
        inside(&top_left);
        assert!(top_left.frame.x > 100 && top_left.frame.y > 100);
        assert!(top_left.label.y >= top_left.frame.y + top_left.frame.h);
        assert_eq!(top_left.frame.w, top_left.cell * LOUPE_GRID_N + top_left.border * 2);
        // 9×9 网格中心格对应光标像素：内区中心即光标格中心。
        let (ix, iy) = top_left.inner_origin();
        let center_cell = (
            ix + LOUPE_HALF * top_left.cell,
            iy + LOUPE_HALF * top_left.cell,
        );
        assert_eq!(
            center_cell,
            (top_left.frame.x + top_left.border + LOUPE_HALF * top_left.cell,
             top_left.frame.y + top_left.border + LOUPE_HALF * top_left.cell)
        );

        // 贴着右边/下边：翻到光标左上并夹在窗口内。
        let bottom_right = loupe_layout((790, 590), win_w, win_h, 1.0, 120, 16, 2);
        inside(&bottom_right);
        assert!(bottom_right.frame.x + bottom_right.frame.w <= 790);
        assert!(bottom_right.label.y + bottom_right.label.h <= 590);

        // 贴着左上角与极小窗口：整体夹取，不越出窗口。
        let corner = loupe_layout((2, 2), win_w, win_h, 1.0, 120, 16, 2);
        inside(&corner);
        let tiny = loupe_layout((190, 140), 200, 150, 1.0, 60, 16, 2);
        for r in [tiny.frame, tiny.label] {
            assert!(r.x >= 0 && r.y >= 0);
            assert!(r.x + r.w <= 200 && r.y + r.h <= 150);
        }
        // 高 DPI 下放大镜按缩放放大且仍夹在窗口内。
        let hidpi = loupe_layout((500, 400), win_w, win_h, 2.0, 200, 24, 3);
        inside(&hidpi);
        assert!(hidpi.cell > top_left.cell);
    }

    #[test]
    fn eyedropper_mode_intercepts_clicks_instead_of_creating_annotations() {
        // 取色激活：非工具条左键路由给取色（不创建/选中标注、不拖拽选区）。
        assert!(routes_click_to_eyedropper(Tool::PickColor, true, Some(Tool::Rect)));
        // 无选区或未记录原工具时不进入取色。
        assert!(!routes_click_to_eyedropper(Tool::PickColor, false, Some(Tool::Rect)));
        assert!(!routes_click_to_eyedropper(Tool::PickColor, true, None));
        // 其它工具照常创建标注。
        assert!(!routes_click_to_eyedropper(Tool::Rect, true, None));
        assert!(!routes_click_to_eyedropper(Tool::Mosaic, true, Some(Tool::Rect)));
        // 取色工具使用独立吸管图标。
        assert_eq!(ButtonAction::Tool(Tool::PickColor).icon(), Some(Icon::Eyedropper));
    }

    #[test]
    fn clipboard_text_encoding_is_null_terminated_utf16le() {
        let bytes = clipboard::utf16_clipboard_bytes("#FF8000");
        // 7 个 ASCII 字符 + 结尾 NUL，UTF-16LE 每字符 2 字节。
        assert_eq!(bytes.len(), (7 + 1) * 2);
        assert_eq!(&bytes[0..2], &[b'#', 0]);
        assert_eq!(&bytes[2..4], &[b'F', 0]);
        assert_eq!(&bytes[bytes.len() - 2..], &[0, 0]);
        let cn = clipboard::utf16_clipboard_bytes("已");
        assert_eq!(&cn[..], &[0xF2, 0x5D, 0x00, 0x00]);
    }
}
