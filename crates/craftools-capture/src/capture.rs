//! 区域截图浮层：冻结屏幕截图、拖拽选区、工具条、矩形/圆形/箭头/自由画笔/文字标注、
//! 标注完成后选中修改、复制/保存/贴图/区域录屏/OCR。

use std::ptr;

use anyhow::{anyhow, bail, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, SetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::annot::{self, AnnotRgb, Annotation, PRESET_COLORS};
use crate::bgra::ImageBuf;
use crate::clipboard;
use crate::draw;
use crate::gdi::{self, Dib, MemDc};
use crate::ocr;
use crate::paint::{Canvas, Rgba};
use crate::pin;
use crate::save;
use crate::winpick;
use crate::wutil::{self, rgb};
use crate::{CaptureAction, CaptureOptions, Rect};
use craftools_icons::Icon;

const OVERLAY_CLASS: &str = "CraftoolsCaptureOverlayWnd";
const OVERLAY_TITLE: &str = "Craftools 截图";
const RECORD_SELECT_TITLE: &str = "Craftools 录屏选区";
/// 标注线宽（逻辑像素）范围与默认值；工具条用滑动条调整，鼠标滚轮联动。
const MIN_STROKE_LOGICAL: f32 = 1.0;
const MAX_STROKE_LOGICAL: f32 = 24.0;
const DEFAULT_STROKE_LOGICAL: f32 = 4.0;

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
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ButtonAction {
    Tool(Tool),
    Color(usize),
    WidthSlider,
    Undo,
    Copy,
    Save,
    Pin,
    Record,
    Ocr,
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
            ButtonAction::Undo => Icon::Undo,
            ButtonAction::Copy => Icon::Copy,
            ButtonAction::Save => Icon::Save,
            ButtonAction::Pin => Icon::Pin,
            ButtonAction::Record => Icon::Video,
            ButtonAction::Ocr => Icon::Scan,
            ButtonAction::Cancel => Icon::Close,
            ButtonAction::Color(_) | ButtonAction::WidthSlider => return None,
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
    dark: Vec<u8>,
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
    color_idx: usize,
    stroke_logical: f32,
    annotations: Vec<Annotation>,
    draft: Option<Annotation>,
    text_input: Option<TextInput>,
    selected_ann: Option<usize>,
    move_drag: Option<MoveDrag>,
    resize_drag: Option<ResizeDrag>,
    slider_dragging: bool,
    ocr_available: bool,
    toolbar: Vec<ToolButton>,
    toolbar_dividers: Vec<Rect>,
    toolbar_bounds: Option<Rect>,
    hover: Option<ButtonAction>,
    /// 光标下可点选的窗口矩形（浮层客户区坐标，仅在尚未建立选区时存在）。
    hover_window: Option<Rect>,
    /// 按下鼠标时暂存的候选窗口：抬起前未发生拖动则选中整个窗口。
    pending_window: Option<Rect>,
    /// 本次框选开始时缓存的可见窗口矩形，用于拖动端点吸附到窗口边缘。
    snap_windows: Vec<Rect>,
    /// 本次框选按下时的原始光标位置，用于区分点击窗口与拖拽选区。
    click_origin: (i32, i32),
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            gdi::restore_object(self.back_dc.0, self.old_back_obj);
            for f in [self.font, self.ui_font, self.ui_font_bold] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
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
        // 用临时 DIBSection + 内存 DC 以与浮层预览相同的 GDI 绘制函数合成标注。
        if let Some(mut dib) = Dib::new(w, h) {
            if let Some(dc) = MemDc::new() {
                if let Some(old) = gdi::select_object(dc.0, HGDIOBJ(dib.bmp.0)) {
                    unsafe {
                        dib.as_mut_slice().copy_from_slice(&data);
                        for a in annotations {
                            draw::draw_annotation(dc.0, a, -sel.x, -sel.y, font, scale);
                        }
                        let _ = GdiFlush();
                        data.copy_from_slice(dib.as_slice());
                        gdi::restore_object(dc.0, old);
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
    fn new(hwnd: HWND, screen: CapturedScreen, opts: CaptureOptions, select_for_record: bool) -> Option<Overlay> {
        if screen.width <= 0 || screen.height <= 0 {
            return None;
        }
        let scale = wutil::dpi_scale_for_window(hwnd);
        let back_dc = MemDc::new()?;
        let back_dib = Dib::new(screen.width, screen.height)?;
        let old_back_obj = gdi::select_object(back_dc.0, HGDIOBJ(back_dib.bmp.0))?;
        let font_px = ((18.0 * scale).round() as i32).max(10);
        let ui_px = ((12.0 * scale).round() as i32).max(9);
        let (font, ui_font, ui_font_bold) = unsafe {
            (
                make_font(font_px, FW_NORMAL.0 as i32),
                make_font(ui_px, FW_NORMAL.0 as i32),
                make_font(ui_px, FW_SEMIBOLD.0 as i32),
            )
        };
        // 预计算变暗版整屏（只做一次），拖动时直接 memcpy。
        let mut dark = screen.bgra.clone();
        for px in dark.chunks_exact_mut(4) {
            px[0] = (px[0] as u32 * 118 / 255) as u8;
            px[1] = (px[1] as u32 * 118 / 255) as u8;
            px[2] = (px[2] as u32 * 126 / 255) as u8;
            px[3] = 255;
        }
        Some(Overlay {
            hwnd,
            opts,
            select_for_record,
            ox: screen.origin_x,
            oy: screen.origin_y,
            w: screen.width,
            h: screen.height,
            screen: screen.bgra,
            dark,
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
            color_idx: 0,
            stroke_logical: DEFAULT_STROKE_LOGICAL,
            annotations: Vec::new(),
            draft: None,
            text_input: None,
            selected_ann: None,
            move_drag: None,
            resize_drag: None,
            slider_dragging: false,
            ocr_available: !select_for_record && ocr::is_available(),
            toolbar: Vec::new(),
            toolbar_dividers: Vec::new(),
            toolbar_bounds: None,
            hover: None,
            hover_window: None,
            pending_window: None,
            snap_windows: Vec::new(),
            click_origin: (0, 0),
        })
    }

    fn stroke(&self) -> i32 {
        let s = self.scale.max(0.5);
        (self.stroke_logical * s).round().clamp(1.0, 128.0) as i32
    }

    fn current_color(&self) -> AnnotRgb {
        PRESET_COLORS[self.color_idx.min(PRESET_COLORS.len() - 1)]
    }

    fn action_active(&self, action: ButtonAction) -> bool {
        match action {
            ButtonAction::Tool(t) => t == self.tool,
            ButtonAction::Color(i) => i == self.color_idx,
            _ => false,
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
                back.copy_from_slice(&self.dark);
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

            // 标注先用 GDI 画在底图之上；正在编辑的文字由输入框接管绘制，避免重影。
            let hdc = self.back_dc.0;
            let editing = self.text_input.as_ref().and_then(|t| t.editing_index);
            for (i, a) in self.annotations.iter().enumerate() {
                if editing == Some(i) {
                    continue;
                }
                draw::draw_annotation(hdc, a, 0, 0, self.font, self.scale);
            }
            if let Some(d) = &self.draft {
                draw::draw_annotation(hdc, d, 0, 0, self.font, self.scale);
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
            let disabled = matches!(b.action, ButtonAction::Undo) && self.annotations.is_empty();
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
                // 深色轮廓让白色色点在浅色截图上也可见。
                c.fill_circle(cx, cy, r + 1.0 * s, Rgba::new(0, 0, 0, 72));
                c.fill_circle(cx, cy, r, Rgba::opaque(sw.r, sw.g, sw.b));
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
                    c.fill_rounded_rect(b.rect, radius, Rgba::new(214, 68, 78, 232));
                    c.stroke_rounded_rect(b.rect, radius, 1.0, Rgba::new(255, 255, 255, 70));
                }
            } else if hovered {
                c.fill_rounded_rect(b.rect, radius, Rgba::new(255, 255, 255, 38));
                c.stroke_rounded_rect(b.rect, radius, 1.0, Rgba::new(255, 255, 255, 66));
            }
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
            "拖拽选择录屏区域 · Esc / 右键取消"
        } else {
            "拖拽选择区域 · Esc / 右键取消"
        }
    }

    fn hint_pill_rect(&self) -> Option<Rect> {
        let label = self.hint_label();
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

    fn draw_toolbar_content(&self, hdc: HDC) {
        for b in &self.toolbar {
            if b.swatch.is_some() {
                continue; // 色点与选中环由抗锯齿画布直接绘制。
            }
            let active = self.action_active(b.action);
            let disabled = matches!(b.action, ButtonAction::Undo) && self.annotations.is_empty();
            let hovered = self.hover == Some(b.action);
            let fg = if disabled {
                rgb(122, 139, 168)
            } else if matches!(b.action, ButtonAction::Cancel) {
                if hovered { rgb(255, 255, 255) } else { rgb(244, 138, 142) }
            } else if active || hovered {
                rgb(255, 255, 255)
            } else {
                rgb(226, 232, 242)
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
                if b.icon_px <= 0 {
                    // 纯文字按钮：整块居中。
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
                    continue;
                }
                let Some(icon) = b.action.icon() else {
                    continue;
                };
                let tw = self.measure_ui(b.label);
                let gap_ic = (4.0 * self.scale).round() as i32;
                let content_w = b.icon_px + gap_ic + tw;
                let x_icon = b.rect.x + ((b.rect.w - content_w) / 2).max(0);
                let y_icon = b.rect.y + (b.rect.h - b.icon_px) / 2;
                draw::draw_svg_icon(hdc, icon, x_icon, y_icon, b.icon_px, fg);
                let text_rc = RECT {
                    left: x_icon + b.icon_px + gap_ic,
                    top: b.rect.y,
                    right: b.rect.x + b.rect.w,
                    bottom: b.rect.y + b.rect.h,
                };
                draw::draw_text_in_rect(
                    hdc,
                    if active || hovered { self.ui_font_bold } else { self.ui_font },
                    fg,
                    text_rc,
                    b.label,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
                );
            }
        }
    }

    // ----- 工具条布局与命中 -----------------------------------------------

    fn measure_ui(&self, text: &str) -> i32 {
        unsafe { draw::measure_text(self.back_dc.0, self.ui_font, text).0 }
    }

    fn update_toolbar(&mut self) {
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
            self.hover = None;
            return;
        };
        // 按功能分组，组间用细分隔线隔开：工具 / 颜色 / 粗细滑动条 / 撤销 / 输出(含录屏/OCR) / 取消。
        // 屏幕较窄时自动换行，避免工具条超出画面。
        let pad_x = (7.0 * self.scale).round() as i32;
        let gap = (3.0 * self.scale).round() as i32;
        let divider_w = (8.0 * self.scale).round() as i32;
        let icon_px = (13.0 * self.scale).round().clamp(11.0, 40.0) as i32;
        let icon_gap = (4.0 * self.scale).round() as i32;
        let btn_h = (26.0 * self.scale).round().max(20.0) as i32;
        let margin = (4.0 * self.scale).round().max(2.0) as i32;
        let text_w = |label: &str| self.measure_ui(label);
        let icon_btn_w = |label: &str| (icon_px + icon_gap + text_w(label) + pad_x * 2).max(btn_h + 8);

        // (action, label, swatch, width, slider)
        type Btn = (ButtonAction, &'static str, Option<AnnotRgb>, i32, bool);
        let mut groups: Vec<Vec<Btn>> = Vec::new();

        let mut tools: Vec<Btn> = Vec::new();
        for (tool, label) in [
            (Tool::Rect, "矩形"),
            (Tool::Circle, "圆"),
            (Tool::Arrow, "箭头"),
            (Tool::Freehand, "画笔"),
            (Tool::Text, "文字"),
        ] {
            tools.push((ButtonAction::Tool(tool), label, None, icon_btn_w(label), false));
        }
        groups.push(tools);

        let mut colors: Vec<Btn> = Vec::new();
        for (i, c) in PRESET_COLORS.iter().enumerate() {
            colors.push((ButtonAction::Color(i), "", Some(*c), btn_h, false));
        }
        groups.push(colors);

        let slider_w = (132.0 * self.scale).round().max(96.0) as i32;
        groups.push(vec![(ButtonAction::WidthSlider, "", None, slider_w, true)]);

        groups.push(vec![(ButtonAction::Undo, "撤销", None, icon_btn_w("撤销"), false)]);

        let mut output: Vec<Btn> = Vec::new();
        for (action, label) in [
            (ButtonAction::Copy, "复制"),
            (ButtonAction::Save, "保存"),
        ] {
            output.push((action, label, None, icon_btn_w(label), false));
        }
        if self.opts.allow_pin {
            output.push((ButtonAction::Pin, "贴图", None, icon_btn_w("贴图"), false));
        }
        output.push((ButtonAction::Record, "录屏", None, icon_btn_w("录屏"), false));
        if self.ocr_available {
            output.push((ButtonAction::Ocr, "识别", None, icon_btn_w("识别"), false));
        }
        groups.push(output);
        groups.push(vec![(ButtonAction::Cancel, "取消", None, icon_btn_w("取消"), false)]);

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

        let offset = (6.0 * self.scale).round() as i32;
        let mut y = sel.y + sel.h + offset;
        if y + total_h > self.h - 4 {
            y = sel.y - total_h - offset;
        }
        y = y.clamp(4, (self.h - total_h - 4).max(4));
        let mut x = sel.x;
        if x + total_w > self.w - 4 {
            x = self.w - total_w - 4;
        }
        x = x.clamp(4, (self.w - total_w - 4).max(4));
        self.toolbar_bounds = Some(Rect { x, y, w: total_w, h: total_h });
        self.toolbar.clear();
        self.toolbar_dividers.clear();
        self.hover = None;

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
                for (bi, (action, label, swatch, bw, slider)) in groups[*gi].iter().enumerate() {
                    if bi > 0 {
                        cursor += gap;
                    }
                    let icon_px_for_button = if swatch.is_some() || *slider || action.icon().is_none() {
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
            | Annotation::Circle { x0, y0, x1, y1, .. } => {
                let (l, t, r, b) = annot::normalize(*x0, *y0, *x1, *y1);
                Rect { x: l, y: t, w: r - l, h: b - t }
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

    /// 当前光标位置应显示的鼠标指针：手柄显示对角缩放，可拖动标注显示十字箭头。
    fn cursor_at(&self, x: i32, y: i32) -> PCWSTR {
        if let Some(drag) = &self.resize_drag {
            return drag.handle.cursor();
        }
        if self.toolbar_hit(x, y).is_some() {
            return IDC_ARROW;
        }
        if let Some(c) = self.handle_hit(x, y) {
            return c.cursor();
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

    fn apply_cursor(&self, x: i32, y: i32) {
        unsafe {
            if let Ok(c) = LoadCursorW(HINSTANCE(ptr::null_mut()), self.cursor_at(x, y)) {
                SetCursor(c);
            }
        }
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
            if let Some(ci) = PRESET_COLORS.iter().position(|c| *c == a.color()) {
                self.color_idx = ci;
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
    }

    fn set_stroke_logical(&mut self, value: f32) {
        let v = ((value.clamp(MIN_STROKE_LOGICAL, MAX_STROKE_LOGICAL) * 2.0).round() / 2.0)
            .clamp(MIN_STROKE_LOGICAL, MAX_STROKE_LOGICAL);
        if (v - self.stroke_logical).abs() < 0.01 {
            return;
        }
        self.stroke_logical = v;
        let width = self.stroke();
        let mut dirty: Option<Rect> = None;
        if let Some(i) = self.selected_ann {
            if let Some(a) = self.annotations.get_mut(i) {
                if a.stroke_width().is_some() {
                    a.set_width(width);
                }
            }
            dirty = self.annotations.get(i).map(|a| self.annotation_rect(a));
        }
        if let Some(d) = dirty {
            self.invalidate_clamped(inflate_rect(d, 8));
        }
        self.invalidate_toolbar();
    }

    fn update_stroke_from_x(&mut self, x: i32) {
        let Some(b) = self.toolbar.iter().find(|b| b.slider) else {
            return;
        };
        let track = self.slider_track_rect(b);
        let t = ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0);
        let val = MIN_STROKE_LOGICAL + t * (MAX_STROKE_LOGICAL - MIN_STROKE_LOGICAL);
        self.set_stroke_logical(val);
    }

    fn on_mouse_wheel(&mut self, steps: f32) {
        if self.sel.is_none() || self.selecting || steps == 0.0 {
            return;
        }
        // 滚轮与粗细滑动条联动：每格 1 逻辑像素，高精度滚轮按比例增减。
        let delta = if steps.abs() < 0.5 { steps.signum() * 0.5 } else { steps };
        self.set_stroke_logical(self.stroke_logical + delta);
    }

    fn delete_selected(&mut self) -> bool {
        let Some(idx) = self.selected_ann else {
            return false;
        };
        if idx >= self.annotations.len() {
            self.selected_ann = None;
            return false;
        }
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

    fn undo_last(&mut self) {
        if self.annotations.pop().is_some() {
            let sel = self.sel;
            self.selected_ann = None;
            self.move_drag = None;
            self.resize_drag = None;
            if self.text_input.as_ref().is_some_and(|t| t.editing_index.is_some()) {
                self.text_input = None;
            }
            if let Some(s) = sel {
                self.invalidate_clamped(inflate_rect(s, 4));
            }
            self.invalidate_toolbar();
        }
    }

    fn apply_color_to_selection(&mut self) {
        let c = self.current_color();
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

    fn on_lbutton_down(&mut self, cx: i32, cy: i32) {
        // 正在编辑文字：点击其它位置视为提交并失去焦点；点工具条则提交后继续执行对应动作。
        if self.text_input.is_some() {
            if let Some(action) = self.toolbar_hit(cx, cy) {
                self.commit_text();
                if action == ButtonAction::WidthSlider {
                    self.slider_dragging = true;
                    self.update_stroke_from_x(cx);
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                } else {
                    self.on_toolbar(action);
                }
            } else {
                self.commit_text();
                self.select_annotation(None);
            }
            return;
        }
        // 工具条
        if let Some(action) = self.toolbar_hit(cx, cy) {
            if action == ButtonAction::WidthSlider {
                self.slider_dragging = true;
                self.update_stroke_from_x(cx);
                unsafe {
                    SetCapture(self.hwnd);
                }
            } else {
                self.on_toolbar(action);
            }
            return;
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
                    Tool::Rect | Tool::Circle | Tool::Arrow | Tool::Freehand => {
                        let (px, py) = clamp_point_to_rect(sel, cx, cy);
                        let color = self.current_color();
                        let width = self.stroke();
                        self.draft = Some(match self.tool {
                            Tool::Rect => Annotation::Rect { x0: px, y0: py, x1: px, y1: py, color, width },
                            Tool::Circle => Annotation::Circle { x0: px, y0: py, x1: px, y1: py, color, width },
                            Tool::Arrow => Annotation::Arrow { x0: px, y0: py, x1: px, y1: py, color, width },
                            Tool::Freehand => Annotation::Freehand { points: vec![(px, py)], color, width },
                            Tool::Text => unreachable!(),
                        });
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    }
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
        self.annotations.clear();
        self.selected_ann = None;
        self.toolbar.clear();
        self.toolbar_dividers.clear();
        self.toolbar_bounds = None;
        self.hover = None;
        self.sel = Some(Rect { x: px, y: py, w: 0, h: 0 });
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
        if self.slider_dragging {
            self.update_stroke_from_x(cx);
            return;
        }
        self.apply_cursor(cx, cy);
        if let Some(drag) = self.resize_drag.take() {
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
                self.hover = hit;
                self.invalidate_toolbar();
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
        if let Some(drag) = self.move_drag.take() {
            let dx = cx - drag.start_x;
            let dy = cy - drag.start_y;
            if dx != 0 || dy != 0 {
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
                Annotation::Rect { x1, y1, .. } | Annotation::Arrow { x1, y1, .. } => {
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
                Annotation::Text { .. } => {}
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
        if self.slider_dragging {
            self.slider_dragging = false;
            unsafe {
                let _ = ReleaseCapture();
            }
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
                self.complete_selection();
                return;
            }
            let sel = rect_from_points(self.sel_anchor.0, self.sel_anchor.1, px, py);
            if sel.w < 3 || sel.h < 3 {
                // 太小视为误触：取消选区
                self.sel = None;
                self.selected_ann = None;
                self.toolbar.clear();
                self.toolbar_dividers.clear();
                self.toolbar_bounds = None;
                self.hover = None;
                self.invalidate(None);
                return;
            }
            self.sel = Some(sel);
            self.complete_selection();
            return;
        }
        if let Some(draft) = self.draft.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            let keep = match &draft {
                Annotation::Rect { x0, y0, x1, y1, .. }
                | Annotation::Circle { x0, y0, x1, y1, .. } => {
                    (x1 - x0).abs() >= 2 && (y1 - y0).abs() >= 2
                }
                Annotation::Arrow { x0, y0, x1, y1, .. } => {
                    let dx = (x1 - x0) as f64;
                    let dy = (y1 - y0) as f64;
                    dx * dx + dy * dy >= 16.0
                }
                Annotation::Freehand { points, .. } => points.len() >= 2,
                Annotation::Text { .. } => true,
            };
            let bounds = bounds_to_rect(draft.bounds(self.font_px, self.scale));
            let count_before = self.annotations.len();
            if keep {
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
        self.selected_ann = None;
        self.draft = None;
        self.text_input = None;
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
        self.slider_dragging = false;
        self.move_drag = None;
        self.resize_drag = None;
        if self.selecting || self.draft.is_some() {
            let (sx, sy) = wutil::cursor_pos();
            self.on_lbutton_up(sx - self.ox, sy - self.oy);
        }
    }

    fn on_rbutton_down(&mut self) {
        if self.text_input.is_some() {
            self.cancel_text();
            return;
        }
        self.close();
    }

    /// 关闭浮层：先清理拖拽状态，避免 DestroyWindow 释放鼠标捕获时触发 WM_CAPTURECHANGED 误提交选区。
    fn close(&mut self) {
        self.selecting = false;
        self.draft = None;
        self.text_input = None;
        self.selected_ann = None;
        self.move_drag = None;
        self.resize_drag = None;
        self.slider_dragging = false;
        self.hover_window = None;
        self.pending_window = None;
        self.snap_windows.clear();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn on_key_down(&mut self, vk: u16) {
        const VK_ESCAPE_U: u16 = 0x1B;
        const VK_RETURN_U: u16 = 0x0D;
        const VK_BACK_U: u16 = 0x08;
        const VK_DELETE_U: u16 = 0x2E;
        const VK_C_U: u16 = 0x43;
        if vk == VK_ESCAPE_U {
            if self.text_input.is_some() {
                self.cancel_text();
            } else {
                self.close();
            }
        } else if vk == VK_RETURN_U && self.text_input.is_some() {
            self.commit_text();
        } else if self.text_input.is_none() {
            if ctrl_down() && vk == VK_C_U {
                // Ctrl+C：与工具条“复制”一致，把选区合成图写入剪贴板后退出截图浮层。
                if !self.select_for_record && self.sel.is_some() && !self.selecting {
                    self.copy_selection_and_close();
                }
            } else if vk == VK_DELETE_U || vk == VK_BACK_U {
                self.delete_selected();
            } else if ctrl_down() && vk == 0x5A {
                // Ctrl+Z 撤销最近一条标注。
                self.undo_last();
            }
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
                    self.annotations.remove(idx);
                    self.selected_ann = None;
                } else {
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
        if let Some(cb) = &self.opts.on_action {
            cb(CaptureAction::Notice { ok, text: text.to_string() });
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
        match ocr::recognize(&img) {
            Ok(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    self.notify_action(false, "未识别到可复制文字");
                    self.show_error("文字识别", "未识别到可复制文字");
                } else {
                    match clipboard::copy_text_to_clipboard(self.hwnd, trimmed) {
                        Ok(()) => {
                            let msg = format!("已识别 {} 字并复制到剪贴板", trimmed.chars().count());
                            self.notify_action(true, &msg);
                            self.close();
                        }
                        Err(e) => {
                            self.notify_action(false, &format!("复制识别文字失败: {e:#}"));
                            self.show_error("复制失败", &e.to_string());
                        }
                    }
                }
            }
            Err(e) => {
                let msg = format!("文字识别失败: {e:#}");
                self.notify_action(false, &msg);
                self.show_error("文字识别失败", &msg);
            }
        }
    }

    fn on_toolbar(&mut self, action: ButtonAction) {
        match action {
            ButtonAction::Tool(t) => {
                self.tool = t;
                self.invalidate_toolbar();
            }
            ButtonAction::Color(i) => {
                self.color_idx = i.min(PRESET_COLORS.len() - 1);
                self.apply_color_to_selection();
            }
            ButtonAction::WidthSlider => {}
            ButtonAction::Undo => self.undo_last(),
            ButtonAction::Copy => self.copy_selection_and_close(),
            ButtonAction::Save => {
                if let Some(img) = self.composite() {
                    let stem = save::screenshot_stem(&save::now_parts());
                    match save::save_png(&self.opts.save_dir, &stem, &img) {
                        Ok(_) => self.close(),
                        Err(e) => self.show_error("保存失败", &e.to_string()),
                    }
                }
            }
            ButtonAction::Pin => {
                if let Some(img) = self.composite() {
                    match pin::spawn_pin_window(img) {
                        Ok(()) => self.close(),
                        Err(e) => self.show_error("贴图失败", &e.to_string()),
                    }
                }
            }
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
            ButtonAction::Cancel => self.close(),
        }
    }

    fn show_error(&self, title: &str, msg: &str) {
        let caption = wutil::wide(&format!("Craftools 截图 - {title}"));
        let text = wutil::wide(msg);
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
                self.on_key_down(wparam.0 as u16);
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
                    let id = self.cursor_at(cx, cy);
                    unsafe {
                        if let Ok(c) = LoadCursorW(HINSTANCE(ptr::null_mut()), id) {
                            SetCursor(c);
                            return Some(LRESULT(1));
                        }
                    }
                }
                None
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

/// 在独立线程中运行浮层窗口与消息循环（阻塞直到窗口关闭）。
pub fn run_overlay(screen: CapturedScreen, opts: CaptureOptions, select_for_record: bool) {
    wutil::ensure_dpi_aware();
    let hinstance = wutil::module_instance();
    let class_name = wutil::wide(OVERLAY_CLASS);
    let title = wutil::wide(if select_for_record { RECORD_SELECT_TITLE } else { OVERLAY_TITLE });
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
            let _ = TranslateMessage(&msg);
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

}
