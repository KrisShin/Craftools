//! Liquid Glass 的 Direct2D 绘制：纵向渐变底板、顶部镜面高光、内缘柔光、方向性折射描边、
//! 多层软阴影、毛玻璃兜底与同心圆柔光。
//!
//! 与 app `glass.rs` 的 egui 网格实现对照：
//! - 底板/高光/内缘柔光/毛玻璃描边按几何等价方式绘制（内缘与描边采用内收路径，避免居中描边
//!   向外溢出半个线宽导致两套实现边缘亮线宽度不一致）。
//! - 方向性描边 egui 使用逐顶点网格按 `lit = 0.18 + (1-u)*0.37 + (1-v)*0.45` 着色；D2D 用
//!   左上到右下的线性渐变停靠点拟合同一光照曲线（对角采样 5 个停靠点），观感接近但非逐像素一致。
//! - 阴影 egui 使用 epaint 的模糊矩形；D2D 以 7 层外扩圆角矩形近似高斯衰减，避免引入额外模糊
//!   效果位图与显存开销（与原型探针同策略，层数略增使边缘更平滑）。

use windows::Win32::Graphics::Direct2D::Common::{D2D1_GRADIENT_STOP, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{ID2D1RenderTarget, D2D1_ROUNDED_RECT};

use crate::color::Color;
use crate::draw::{self, rounded_rect};
use crate::material::MaterialSpec;

/// egui 方向性描边的光照曲线（`u`/`v` 为矩形内归一化坐标）。
pub fn rim_lit_t(u: f32, v: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let lit = (0.18 + (1.0 - u) * 0.37 + (1.0 - v) * 0.45).clamp(0.0, 1.0);
    lit.powf(1.8)
}

/// 按 egui 光照公式在矩形坐标 (u,v) 处混出的描边颜色。
pub fn rim_color_at(u: f32, v: f32, rim_a: Color, rim_b: Color) -> Color {
    Color::lerp(rim_b, rim_a, rim_lit_t(u, v))
}

/// 对角线方向线性渐变停靠点（5 个采样拟合 egui 的 rim 光照）。
pub fn rim_diagonal_stops(rim_a: Color, rim_b: Color) -> [D2D1_GRADIENT_STOP; 5] {
    let samples = [0.0f32, 0.25, 0.5, 0.75, 1.0];
    let mut out = [D2D1_GRADIENT_STOP { position: 0.0, color: Color::TRANSPARENT.to_d2d() }; 5];
    for (i, s) in samples.iter().enumerate() {
        let lit = ((1.0 - 0.82 * s).clamp(0.0, 1.0)).powf(1.8);
        let c = Color::lerp(rim_b, rim_a, lit);
        out[i] = D2D1_GRADIENT_STOP { position: *s, color: c.to_d2d() };
    }
    out
}

/// 软阴影：多层外扩圆角矩形叠加衰减。
pub unsafe fn draw_shadow(rt: &ID2D1RenderTarget, bounds: D2D_RECT_F, radius: f32, spec: &MaterialSpec) {
    let shadow = &spec.shadow;
    if shadow.color.a == 0 || shadow.blur <= 0.0 {
        return;
    }
    const LAYERS: usize = 7;
    for i in 0..LAYERS {
        let t = (i as f32 + 1.0) / LAYERS as f32;
        let expand = shadow.spread + shadow.blur * t * 0.8;
        let k = 0.24 * (1.0 - 0.45 * t);
        let c = shadow.color;
        let layer = Color::from_rgba_premultiplied(
            (c.r as f32 * k).round() as u8,
            (c.g as f32 * k).round() as u8,
            (c.b as f32 * k).round() as u8,
            (c.a as f32 * k).round() as u8,
        );
        let rr = rounded_rect(
            bounds.left - expand + shadow.offset[0],
            bounds.top - expand + shadow.offset[1],
            bounds.right + expand + shadow.offset[0],
            bounds.bottom + expand + shadow.offset[1],
            radius + expand,
        );
        draw::fill_rounded(rt, &rr, layer);
    }
}

/// 绘制完整玻璃材质（先于内容调用）：
/// 投影 → 纵向渐变底板 → 顶部镜面高光 → 内缘柔光 → 方向性描边 → 色调叠加。
pub unsafe fn draw_glass(rt: &ID2D1RenderTarget, rr: &D2D1_ROUNDED_RECT, spec: &MaterialSpec) {
    let r = rr.rect;
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w <= 0.5 || h <= 0.5 {
        return;
    }
    let radius = rr.radiusX.max(0.0).min(w * 0.5).min(h * 0.5);

    draw_shadow(rt, r, radius, spec);

    // 底板：低对比度纵向渐变
    draw::fill_rr_gradient_v(rt, rr, spec.top, spec.bottom);

    if spec.glass {
        // 顶部镜面高光带（egui 用圆角半径 min(radius, sheen_h/2) 的独立圆角矩形）
        if !spec.inset && spec.specular.a > 0 && spec.sheen_cap > 0.0 {
            let sheen_h = (h * spec.sheen_frac).min(spec.sheen_cap);
            if sheen_h > 1.0 {
                let top_rr = rounded_rect(r.left, r.top, r.right, r.top + sheen_h, radius.min(sheen_h * 0.5));
                draw::fill_rr_gradient_v(rt, &top_rr, spec.specular, Color::TRANSPARENT);
            }
        }
        // 内缘柔光：内收路径，线宽 bevel*2 落在 [1.5, 1.5+bevel*2] 内
        if spec.inner_glow.a > 0 && spec.bevel > 0.0 {
            let inset = 1.5 + spec.bevel;
            let inner = rounded_rect(
                r.left + inset,
                r.top + inset,
                r.right - inset,
                r.bottom - inset,
                (radius - inset).max(0.0),
            );
            draw::stroke_rounded(rt, &inner, spec.inner_glow, spec.bevel * 2.0, None);
        }
        // 方向性镜面描边：内收 bevel/2，使描边落在 [0, bevel] 内
        let half = (spec.bevel * 0.5).max(0.0);
        let rim_path = rounded_rect(
            r.left + half,
            r.top + half,
            r.right - half,
            r.bottom - half,
            (radius - half).max(0.0),
        );
        let stops = rim_diagonal_stops(spec.rim_a, spec.rim_b);
        if let Ok(brush) = draw::linear_gradient(rt, r.left, r.top, r.right, r.bottom, &stops) {
            rt.DrawRoundedRectangle(&rim_path, &brush, spec.bevel.max(0.5), None);
        }
    } else {
        // 毛玻璃兜底：柔和细描边，无镜面高光与折射
        let inset = 1.0;
        let path = rounded_rect(
            r.left + inset,
            r.top + inset,
            r.right - inset,
            r.bottom - inset,
            (radius - inset).max(0.0),
        );
        draw::stroke_rounded(rt, &path, spec.rim_a, 1.0, None);
    }

    if spec.tint.a > 0 {
        draw::fill_rounded(rt, rr, spec.tint);
    }
}

/// 直接在矩形区域绘制玻璃材质（满足 `RenderTarget` 上最常用的调用方式）。
pub unsafe fn draw_glass_rect(
    rt: &ID2D1RenderTarget,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
    spec: &MaterialSpec,
) {
    let rr = rounded_rect(left, top, right, bottom, radius);
    draw_glass(rt, &rr, spec);
}

/// 低开销柔和径向光晕：与 egui `soft_glow` 相同的 5 层同心圆叠加。
pub unsafe fn soft_glow(rt: &ID2D1RenderTarget, cx: f32, cy: f32, radius: f32, color: Color) {
    if color.a == 0 || radius <= 0.0 {
        return;
    }
    let base_a = color.a.max(1) as f32;
    for step in (1..=5).rev() {
        let r = radius * step as f32 / 5.0;
        let alpha = (color.a as f32 * (6 - step) as f32 / 18.0).round().clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            continue;
        }
        let k = alpha as f32 / base_a;
        let c = Color::from_rgba_premultiplied(
            (color.r as f32 * k).round().clamp(0.0, 255.0) as u8,
            (color.g as f32 * k).round().clamp(0.0, 255.0) as u8,
            (color.b as f32 * k).round().clamp(0.0, 255.0) as u8,
            alpha,
        );
        if let Ok(brush) = draw::solid_brush(rt, c) {
            let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: cx, y: cy },
                radiusX: r,
                radiusY: r,
            };
            rt.FillEllipse(&ellipse, &brush);
        }
    }
}

/// 圆角渐变矩形（对应 app `paint_rounded_gradient`）。
pub unsafe fn paint_rounded_gradient(
    rt: &ID2D1RenderTarget,
    rr: &D2D1_ROUNDED_RECT,
    from: Color,
    to: Color,
    vertical: bool,
) {
    if vertical {
        draw::fill_rr_gradient_v(rt, rr, from, to);
    } else {
        draw::fill_rr_gradient_h(rt, rr, from, to);
    }
}

/// 供外部复用：把阴影色按 egui 的 `Shadow` 视觉权重缩放（测试用）。
#[allow(dead_code)]
pub fn shadow_layer_color(base: Color, t: f32) -> Color {
    let k = 0.24 * (1.0 - 0.45 * t.clamp(0.0, 1.0));
    Color::from_rgba_premultiplied(
        (base.r as f32 * k).round() as u8,
        (base.g as f32 * k).round() as u8,
        (base.b as f32 * k).round() as u8,
        (base.a as f32 * k).round() as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material::GlassSystem;

    #[test]
    fn rim_lighting_is_brightest_top_left_and_dim_passes_to_rim_b() {
        let a = Color::WHITE;
        let b = Color::from_rgb(40, 60, 120);
        let tl = rim_color_at(0.0, 0.0, a, b);
        let br = rim_color_at(1.0, 1.0, a, b);
        let tr = rim_color_at(1.0, 0.0, a, b);
        let bl = rim_color_at(0.0, 1.0, a, b);
        assert_eq!(tl, a);
        assert!(tl.r > tr.r && tr.r > br.r);
        assert!(tl.r > bl.r && bl.r > br.r);
        assert_eq!(rim_lit_t(0.0, 0.0), 1.0);
    }

    #[test]
    fn rim_gradient_stops_are_sorted_and_monotonic_brightness() {
        let stops = rim_diagonal_stops(Color::WHITE, Color::from_rgb(30, 40, 80));
        for w in stops.windows(2) {
            assert!(w[0].position < w[1].position);
            assert!(w[0].color.r >= w[1].color.r, "diagonal rim should fade from top-left to bottom-right");
        }
        assert_eq!(stops[0].position, 0.0);
        assert_eq!(stops[4].position, 1.0);
    }

    #[test]
    fn glass_shape_clamps_oversized_radius_to_half_short_side() {
        let rr = rounded_rect(10.0, 20.0, 110.0, 60.0, 999.0);
        assert_eq!(rr.radiusX, 20.0);
        assert_eq!(rr.radiusY, 20.0);
        let empty = rounded_rect(10.0, 20.0, 10.0, 20.0, 8.0);
        assert_eq!(empty.radiusX, 0.0);
    }

    #[test]
    fn shadow_layers_scale_alpha_down_with_distance() {
        let base = Color::black_a(120);
        let near = shadow_layer_color(base, 1.0 / 7.0);
        let far = shadow_layer_color(base, 1.0);
        assert!(near.a > far.a);
        assert!(far.a > 0);
        assert!(near.r <= near.a);
    }

    #[test]
    fn dark_and_light_panel_materials_still_satisfy_draw_preconditions() {
        // 只验证纯函数前置条件：材质可读且规格在绘制前已被钳制。
        for system in [GlassSystem::dark(true), GlassSystem::dark(false), GlassSystem::light(true)] {
            let rr = rounded_rect(0.0, 0.0, 200.0, 80.0, 14.0);
            assert!(rr.rect.right - rr.rect.left > 0.5);
            assert!(system.panel.bevel > 0.0);
        }
    }
}
