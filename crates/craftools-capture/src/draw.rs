//! GDI 标注绘制：矩形、箭头、文本。浮层实时预览与最终合成共用同一套函数。

use std::ptr;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;

use crate::annot::{self, Annotation, AnnotRgb};
use crate::wutil::{self, rgb};

fn colorref(c: AnnotRgb) -> COLORREF {
    rgb(c.r, c.g, c.b)
}

/// 在 `hdc` 上绘制一条标注。`(ox, oy)` 为绘制偏移（浮层为 0，导出时为 `-sel.x, -sel.y`）。
/// 颜色与线宽来自标注本身，因此修改画笔颜色/粗细不影响已有标注。
///
/// # Safety
/// `hdc` 必须是有效的 DC；`font` 可为空句柄（此时使用 DC 当前字体）。
pub unsafe fn draw_annotation(hdc: HDC, ann: &Annotation, ox: i32, oy: i32, font: HFONT, scale: f32) {
    match ann {
        Annotation::Rect { x0, y0, x1, y1, color, width } => {
            draw_rect(hdc, *x0 + ox, *y0 + oy, *x1 + ox, *y1 + oy, *width, colorref(*color))
        }
        Annotation::Circle { x0, y0, x1, y1, color, width } => {
            draw_circle(hdc, *x0 + ox, *y0 + oy, *x1 + ox, *y1 + oy, *width, colorref(*color))
        }
        Annotation::Arrow { x0, y0, x1, y1, color, width } => draw_arrow(
            hdc, *x0, *y0, *x1, *y1, ox, oy, *width, colorref(*color), scale,
        ),
        Annotation::Freehand { points, color, width } => {
            draw_freehand(hdc, points, ox, oy, *width, colorref(*color))
        }
        Annotation::Text { x, y, text, color } => {
            draw_text_line(hdc, *x + ox, *y + oy, text, font, colorref(*color))
        }
        Annotation::Mosaic { .. } => {} // 马赛克由像素级处理直接写底图
        Annotation::Number { x, y, r, n, color } => {
            draw_number_badge(hdc, *x + ox, *y + oy, *r, *n, *color)
        }
    }
}

/// 在圆心上绘制序号数字（彩色圆面本身由抗锯齿画布填充），按圆面明暗选对比字色。
///
/// # Safety
/// `hdc` 必须是有效的 DC。
pub unsafe fn draw_number_badge(hdc: HDC, cx: i32, cy: i32, radius: i32, n: u32, fill: AnnotRgb) {
    let px = annot::number_font_px(radius, n);
    let face = wutil::wide("Microsoft YaHei UI");
    let badge_font = CreateFontW(
        -px.max(8),
        0,
        0,
        0,
        FW_BOLD.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
        PCWSTR(face.as_ptr()),
    );
    if badge_font.0.is_null() {
        return;
    }
    let fg = annot::contrast_text_rgb(fill);
    let mut wide: Vec<u16> = n.to_string().encode_utf16().collect();
    let r = radius.max(3);
    let mut rc = RECT { left: cx - r, top: cy - r, right: cx + r + 1, bottom: cy + r + 1 };
    let old_font = SelectObject(hdc, HGDIOBJ(badge_font.0));
    let old_mode = SetBkMode(hdc, TRANSPARENT);
    let old_color = SetTextColor(hdc, colorref(fg));
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
    );
    let _ = SetTextColor(hdc, old_color);
    let _ = SetBkMode(hdc, BACKGROUND_MODE(old_mode as u32));
    SelectObject(hdc, old_font);
    let _ = DeleteObject(HGDIOBJ(badge_font.0));
}

unsafe fn draw_circle(hdc: HDC, ax: i32, ay: i32, bx: i32, by: i32, stroke: i32, color: COLORREF) {
    let left = ax.min(bx);
    let top = ay.min(by);
    let right = ax.max(bx);
    let bottom = ay.max(by);
    if right <= left || bottom <= top {
        return;
    }
    let pen = CreatePen(PS_SOLID, stroke.max(1), color);
    if pen.0.is_null() {
        return;
    }
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    let _ = Ellipse(hdc, left, top, right + 1, bottom + 1);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_freehand(
    hdc: HDC,
    points: &[(i32, i32)],
    ox: i32,
    oy: i32,
    stroke: i32,
    color: COLORREF,
) {
    let stroke = stroke.max(1);
    match points {
        [] => {}
        [(x, y)] => {
            // 单点画笔迹：画一个圆点，避免点一下没有任何反馈。
            let r = (stroke as f32 * 0.5).max(1.0);
            let brush = CreateSolidBrush(color);
            if !brush.0.is_null() {
                let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
                let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                let _ = Ellipse(
                    hdc,
                    *x + ox - r as i32,
                    *y + oy - r as i32,
                    *x + ox + r as i32 + 1,
                    *y + oy + r as i32 + 1,
                );
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
        }
        _ => {
            let pen = CreatePen(PS_SOLID, stroke, color);
            if pen.0.is_null() {
                return;
            }
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let pts: Vec<POINT> = points
                .iter()
                .map(|&(x, y)| POINT { x: x + ox, y: y + oy })
                .collect();
            let _ = Polyline(hdc, &pts);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }
}

unsafe fn draw_rect(hdc: HDC, ax: i32, ay: i32, bx: i32, by: i32, stroke: i32, color: COLORREF) {
    let left = ax.min(bx);
    let top = ay.min(by);
    let right = ax.max(bx);
    let bottom = ay.max(by);
    if right <= left || bottom <= top {
        return;
    }
    let pen = CreatePen(PS_SOLID, stroke.max(1), color);
    if pen.0.is_null() {
        return;
    }
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    // GDI 的 Rectangle 不包含 right/bottom 边界像素，+1 使描边完整。
    let _ = Rectangle(hdc, left, top, right + 1, bottom + 1);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_arrow(
    hdc: HDC,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    ox: i32,
    oy: i32,
    stroke: i32,
    color: COLORREF,
    scale: f32,
) {
    let Some(g) = annot::arrow_geometry(
        x0 as f32,
        y0 as f32,
        x1 as f32,
        y1 as f32,
        scale,
        stroke.max(1) as f32,
    ) else {
        return;
    };
    let pen = CreatePen(PS_SOLID, stroke.max(1), color);
    let brush = CreateSolidBrush(color);
    if pen.0.is_null() || brush.0.is_null() {
        if !pen.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
        if !brush.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
        return;
    }
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let _ = MoveToEx(hdc, x0 + ox, y0 + oy, None);
    let _ = LineTo(hdc, g.line_end.0.round() as i32 + ox, g.line_end.1.round() as i32 + oy);
    // 箭头三角形用无边框实心画刷填充，避免描边把尖端变钝。
    let old_pen2 = SelectObject(hdc, GetStockObject(NULL_PEN));
    let pts = [
        POINT { x: g.tip.0.round() as i32 + ox, y: g.tip.1.round() as i32 + oy },
        POINT { x: g.wing_a.0.round() as i32 + ox, y: g.wing_a.1.round() as i32 + oy },
        POINT { x: g.wing_b.0.round() as i32 + ox, y: g.wing_b.1.round() as i32 + oy },
    ];
    let _ = Polygon(hdc, &pts);
    SelectObject(hdc, old_pen2);
    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

/// 用指定字体与颜色绘制单行文本（透明背景）。
///
/// # Safety
/// `hdc` 必须是有效的 DC；`font` 可为空句柄。
pub unsafe fn draw_text_line(hdc: HDC, x: i32, y: i32, text: &str, font: HFONT, color: COLORREF) {
    if text.is_empty() {
        return;
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let old_font = if !font.0.is_null() {
        SelectObject(hdc, HGDIOBJ(font.0))
    } else {
        HGDIOBJ(ptr::null_mut())
    };
    let old_mode = SetBkMode(hdc, TRANSPARENT);
    let old_color = SetTextColor(hdc, color);
    let _ = TextOutW(hdc, x, y, &wide);
    let _ = SetTextColor(hdc, old_color);
    let _ = SetBkMode(hdc, BACKGROUND_MODE(old_mode as u32));
    if !old_font.0.is_null() {
        SelectObject(hdc, old_font);
    }
}

/// 用 `font` 测量文本宽高（像素）。
///
/// # Safety
/// `hdc` 必须是有效的 DC。
pub unsafe fn measure_text(hdc: HDC, font: HFONT, text: &str) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let old_font = if !font.0.is_null() {
        SelectObject(hdc, HGDIOBJ(font.0))
    } else {
        HGDIOBJ(ptr::null_mut())
    };
    let mut sz = SIZE { cx: 0, cy: 0 };
    let _ = GetTextExtentPoint32W(hdc, &wide, &mut sz);
    if !old_font.0.is_null() {
        SelectObject(hdc, old_font);
    }
    (sz.cx, sz.cy)
}

/// 在当前 DC 上用指定字体、颜色和标志绘制文本（用于工具条/提示）。
///
/// 仅用于界面文案：绘制前按当前界面语言翻译；标注正文等用户文本走 `draw_text_line`。
///
/// # Safety
/// `hdc` 必须是有效的 DC。
pub unsafe fn draw_text_in_rect(hdc: HDC, font: HFONT, color: COLORREF, mut rc: RECT, text: &str, format: DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return;
    }
    let text = craftools_core::i18n::translate(text);
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let old_font = if !font.0.is_null() {
        SelectObject(hdc, HGDIOBJ(font.0))
    } else {
        HGDIOBJ(ptr::null_mut())
    };
    let old_mode = SetBkMode(hdc, TRANSPARENT);
    let old_color = SetTextColor(hdc, color);
    let _ = DrawTextW(hdc, &mut wide, &mut rc, format);
    let _ = SetTextColor(hdc, old_color);
    let _ = SetBkMode(hdc, BACKGROUND_MODE(old_mode as u32));
    if !old_font.0.is_null() {
        SelectObject(hdc, old_font);
    }
}

/// 用纯色填充矩形。
///
/// # Safety
/// `hdc` 必须是有效的 DC。
pub unsafe fn fill_solid_rect(hdc: HDC, rc: RECT, color: COLORREF) {
    let brush = CreateSolidBrush(color);
    if !brush.0.is_null() {
        let _ = FillRect(hdc, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

fn cached_icon(icon: craftools_icons::Icon, px: i32) -> craftools_icons::Bitmap {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<(craftools_icons::Icon, i32), craftools_icons::Bitmap>>> =
        OnceLock::new();
    let mutex = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = mutex.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(b) = guard.get(&(icon, px)) {
        return b.clone();
    }
    let size = px.max(1) as u32;
    // 小尺寸工具条图标用更粗描边（2.8 / 24 viewBox），避免细线抗锯齿后发虚。
    let bmp = craftools_icons::rasterize_with_stroke_width(icon, size, 2.8).unwrap_or(
        craftools_icons::Bitmap {
            width: size,
            height: size,
            rgba: vec![0; (size * size * 4) as usize],
        },
    );
    guard.insert((icon, px), bmp.clone());
    bmp
}

/// 在 `hdc` 上以 AlphaBlend 绘制内置 SVG 图标（白色图标按 `color` 着色）。
/// `x, y, size_px` 为目标物理像素位置与边长。
///
/// # Safety
/// `hdc` 必须是有效的 DC。
pub unsafe fn draw_svg_icon(
    hdc: HDC,
    icon: craftools_icons::Icon,
    x: i32,
    y: i32,
    size_px: i32,
    color: COLORREF,
) {
    let px = size_px.clamp(8, 128);
    let bmp = cached_icon(icon, px);
    let Some(dib) = crate::gdi::Dib::new(px, px) else {
        return;
    };
    let Some(src_dc) = crate::gdi::MemDc::new() else {
        return;
    };
    // COLORREF: 0x00BBGGRR
    let r = (color.0 & 0xFF) as u8;
    let g = ((color.0 >> 8) & 0xFF) as u8;
    let b = ((color.0 >> 16) & 0xFF) as u8;
    let tinted = bmp.tint_bgra(r, g, b);
    if tinted.len() != dib.byte_len() {
        return;
    }
    ptr::copy_nonoverlapping(tinted.as_ptr(), dib.bits, tinted.len());
    let old = SelectObject(src_dc.0, HGDIOBJ(dib.bmp.0));
    let ftn = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = AlphaBlend(hdc, x, y, px, px, src_dc.0, 0, 0, px, px, ftn);
    SelectObject(src_dc.0, old);
}
