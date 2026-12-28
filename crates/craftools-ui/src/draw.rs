//! Direct2D 基础绘制辅助：纯色/渐变圆角矩形、圆角几何、线段与 DirectWrite 文本。
//!
//! 所有颜色参数使用预乘 `Color`，写入 D2D 笔刷时经 `Color::to_d2d()` 转为直通 alpha。

use windows::core::w;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1LinearGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP,
};

use crate::color::Color;

/// 圆角矩形（半径自动钳制到短边一半），防止传入过大半径导致 D2D 几何异常。
pub fn rounded_rect(l: f32, t: f32, r: f32, b: f32, radius: f32) -> D2D1_ROUNDED_RECT {
    let w = (r - l).max(0.0);
    let h = (b - t).max(0.0);
    let rad = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: l, top: t, right: r, bottom: b },
        radiusX: rad,
        radiusY: rad,
    }
}

pub fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub unsafe fn solid_brush(
    rt: &ID2D1RenderTarget,
    color: Color,
) -> windows::core::Result<ID2D1SolidColorBrush> {
    rt.CreateSolidColorBrush(&color.to_d2d(), None)
}

pub unsafe fn fill_rect(rt: &ID2D1RenderTarget, r: D2D_RECT_F, color: Color) {
    if let Ok(brush) = solid_brush(rt, color) {
        rt.FillRectangle(&r, &brush);
    }
}

pub unsafe fn fill_rounded(rt: &ID2D1RenderTarget, rr: &D2D1_ROUNDED_RECT, color: Color) {
    if let Ok(brush) = solid_brush(rt, color) {
        rt.FillRoundedRectangle(rr, &brush);
    }
}

pub unsafe fn stroke_rounded(
    rt: &ID2D1RenderTarget,
    rr: &D2D1_ROUNDED_RECT,
    color: Color,
    width: f32,
    style: Option<&ID2D1StrokeStyle>,
) {
    if let Ok(brush) = solid_brush(rt, color) {
        rt.DrawRoundedRectangle(rr, &brush, width, style);
    }
}

pub unsafe fn draw_line(
    rt: &ID2D1RenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: Color,
    width: f32,
) {
    if let Ok(brush) = solid_brush(rt, color) {
        rt.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x1, y: y1 }, &brush, width, None);
    }
}

/// 线性渐变笔刷；起止点与进程内共享的渐变集合由 D2D 管理。
pub unsafe fn linear_gradient(
    rt: &ID2D1RenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stops: &[D2D1_GRADIENT_STOP],
) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let collection = rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        startPoint: D2D_POINT_2F { x: x0, y: y0 },
        endPoint: D2D_POINT_2F { x: x1, y: y1 },
    };
    rt.CreateLinearGradientBrush(&props, None, &collection)
}

fn stop(position: f32, color: Color) -> D2D1_GRADIENT_STOP {
    D2D1_GRADIENT_STOP { position, color: color.to_d2d() }
}

/// 圆角矩形纵向渐变（top → bottom）。
pub unsafe fn fill_rr_gradient_v(rt: &ID2D1RenderTarget, rr: &D2D1_ROUNDED_RECT, top: Color, bottom: Color) {
    let r = rr.rect;
    if let Ok(brush) = linear_gradient(
        rt,
        r.left,
        r.top,
        r.left,
        r.bottom,
        &[stop(0.0, top), stop(1.0, bottom)],
    ) {
        rt.FillRoundedRectangle(rr, &brush);
    }
}

/// 圆角矩形横向渐变（left → right）。
pub unsafe fn fill_rr_gradient_h(rt: &ID2D1RenderTarget, rr: &D2D1_ROUNDED_RECT, left: Color, right: Color) {
    let r = rr.rect;
    if let Ok(brush) = linear_gradient(
        rt,
        r.left,
        r.top,
        r.right,
        r.top,
        &[stop(0.0, left), stop(1.0, right)],
    ) {
        rt.FillRoundedRectangle(rr, &brush);
    }
}

/// 直角矩形横向渐变。
pub unsafe fn fill_rect_gradient_h(rt: &ID2D1RenderTarget, r: D2D_RECT_F, left: Color, right: Color) {
    if let Ok(brush) = linear_gradient(
        rt,
        r.left,
        r.top,
        r.right,
        r.top,
        &[stop(0.0, left), stop(1.0, right)],
    ) {
        rt.FillRectangle(&r, &brush);
    }
}

/// 直角矩形纵向渐变。
pub unsafe fn fill_rect_gradient_v(rt: &ID2D1RenderTarget, r: D2D_RECT_F, top: Color, bottom: Color) {
    if let Ok(brush) = linear_gradient(
        rt,
        r.left,
        r.top,
        r.left,
        r.bottom,
        &[stop(0.0, top), stop(1.0, bottom)],
    ) {
        rt.FillRectangle(&r, &brush);
    }
}

/// 构造微软雅黑 UI 文本格式（对齐方式可指定；段落对齐默认靠上）。
pub fn make_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
) -> windows::core::Result<IDWriteTextFormat> {
    let fmt = unsafe {
        dwrite.CreateTextFormat(
            w!("Microsoft YaHei UI"),
            None::<&IDWriteFontCollection>,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-cn"),
        )?
    };
    let _ = unsafe { fmt.SetTextAlignment(align) };
    let _ = unsafe { fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR) };
    let _ = unsafe { fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) };
    Ok(fmt)
}

pub fn format_leading(dwrite: &IDWriteFactory, size: f32, weight: DWRITE_FONT_WEIGHT) -> windows::core::Result<IDWriteTextFormat> {
    make_text_format(dwrite, size, weight, DWRITE_TEXT_ALIGNMENT_LEADING)
}

pub fn format_center(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    make_text_format(dwrite, size, weight, DWRITE_TEXT_ALIGNMENT_CENTER)
}

pub fn format_trailing(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    make_text_format(dwrite, size, weight, DWRITE_TEXT_ALIGNMENT_TRAILING)
}

pub fn normal_weight() -> DWRITE_FONT_WEIGHT {
    DWRITE_FONT_WEIGHT_NORMAL
}

pub fn create_layout(
    dwrite: &IDWriteFactory,
    text: &str,
    fmt: &IDWriteTextFormat,
    width: f32,
    height: f32,
) -> windows::core::Result<IDWriteTextLayout> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let units = if units.is_empty() { vec![0x20] } else { units };
    unsafe { dwrite.CreateTextLayout(&units, fmt, width.max(1.0), height.max(1.0)) }
}

/// 在矩形内绘制单行/自动换行文本（按格式的对齐方式）。
pub unsafe fn draw_text(rt: &ID2D1RenderTarget, text: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: Color) {
    let Ok(brush) = solid_brush(rt, color) else {
        return;
    };
    let wide: Vec<u16> = text.encode_utf16().collect();
    rt.DrawText(&wide, fmt, &r, &brush, windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE, windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL);
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn draw_text_at(
    rt: &ID2D1RenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: Color,
) {
    draw_text(rt, text, fmt, rect(x, y, x + w, y + h), color);
}

pub unsafe fn draw_layout(rt: &ID2D1RenderTarget, layout: &IDWriteTextLayout, x: f32, y: f32, color: Color) {
    if let Ok(brush) = solid_brush(rt, color) {
        rt.DrawTextLayout(D2D_POINT_2F { x, y }, layout, &brush, windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE);
    }
}
