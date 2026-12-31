//! 标注数据模型与纯几何计算（箭头三角形、包围盒、颜色）。

/// 标注颜色（sRGB）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnnotRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl AnnotRgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// 默认标注红色。
pub const RED: AnnotRgb = AnnotRgb::new(255, 59, 48);
/// 预设标注颜色：红、黄、绿、蓝、白。
pub const PRESET_COLORS: [AnnotRgb; 5] = [
    RED,
    AnnotRgb::new(255, 204, 0),
    AnnotRgb::new(52, 199, 89),
    AnnotRgb::new(10, 132, 255),
    AnnotRgb::new(255, 255, 255),
];

/// 一笔标注。坐标均为浮层窗口客户区坐标（物理像素）；颜色与线宽随标注保存，
/// 修改画笔不会改变已绘制标注（便于撤销/重绘与合成一致）。
#[derive(Clone, Debug, PartialEq)]
pub enum Annotation {
    /// 空心矩形（对角点）。
    Rect { x0: i32, y0: i32, x1: i32, y1: i32, color: AnnotRgb, width: i32 },
    /// 空心椭圆/圆形，由拖拽外接矩形决定（Shift 可约束为正圆）。
    Circle { x0: i32, y0: i32, x1: i32, y1: i32, color: AnnotRgb, width: i32 },
    /// 直线箭头：起点 -> 箭头尖端。
    Arrow { x0: i32, y0: i32, x1: i32, y1: i32, color: AnnotRgb, width: i32 },
    /// 自由画笔笔迹；按住 Shift 绘制时退化为起点到当前点的直线（两点）。
    Freehand { points: Vec<(i32, i32)>, color: AnnotRgb, width: i32 },
    /// 单行文本，(x, y) 为文本左上角。
    Text { x: i32, y: i32, text: String, color: AnnotRgb },
    /// 马赛克遮挡：矩形区域按 `block` 像素方块做平均值化（格子越大越模糊）。
    Mosaic { x0: i32, y0: i32, x1: i32, y1: i32, block: i32 },
    /// 序号圆标：圆心 (x, y)、半径 r、序号 n，圆面填充色为 color。
    Number { x: i32, y: i32, r: i32, n: u32, color: AnnotRgb },
}

/// 点到线段的欧氏距离。
fn point_segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= f32::EPSILON {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// 估算单行文本宽度（中日韩等宽字符按 1em，ASCII 按约 0.58em），用于无 DC 的命中测试与包围盒。
pub fn text_width_estimate(text: &str, font_px: i32) -> i32 {
    let f = font_px.max(8) as f32;
    let mut w = 0.0f32;
    for ch in text.chars() {
        w += if ch.is_ascii() { f * 0.58 } else { f };
    }
    w.ceil() as i32
}

/// 序号圆标的基准半径（物理像素）：随笔刷线宽等比缩放，细笔刷下仍保留最低可读半径，
/// 粗笔刷下同步放大（DPI 缩放已包含在 `scale` 中）。
pub fn number_radius(stroke_px: i32, scale: f32) -> i32 {
    let s = if scale > 0.0 { scale } else { 1.0 };
    let r = stroke_px.max(1) as f32 * 1.5 + 6.0 * s;
    let min = (8.0 * s).round().max(4.0);
    let max = (64.0 * s).round().max(min);
    r.round().clamp(min, max) as i32
}

/// 序号数字的绘制字号：位数越多字号越小，保证 1–3 位数字都落在圆内。
pub fn number_font_px(radius: i32, n: u32) -> i32 {
    let r = radius.max(6) as f32;
    let k = if n < 10 {
        1.25
    } else if n < 100 {
        0.98
    } else {
        0.78
    };
    (r * k).round().max(8.0) as i32
}

/// 在圆标填充色上对比清晰的数字前景色（浅色底用深字，深色底用白字）。
pub fn contrast_text_rgb(fill: AnnotRgb) -> AnnotRgb {
    let lum = 299 * fill.r as u32 + 587 * fill.g as u32 + 114 * fill.b as u32;
    if lum > 150_000 {
        AnnotRgb::new(20, 24, 32)
    } else {
        AnnotRgb::new(255, 255, 255)
    }
}

/// 下一个序号：取现有序号标注的最大值 + 1；删除中间某个序号后不复用旧号，全部清空后从 1 重新开始。
pub fn next_number(annotations: &[Annotation]) -> u32 {
    annotations
        .iter()
        .filter_map(|a| match a {
            Annotation::Number { n, .. } => Some(*n),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        + 1
}

/// 把任意两个对角点规范化为 (left, top, right, bottom)，right >= left。
pub fn normalize(x0: i32, y0: i32, x1: i32, y1: i32) -> (i32, i32, i32, i32) {
    (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
}

/// 箭头几何：尖端、两翼、以及线段终点（箭头底边中点，避免粗线穿出尖端）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArrowGeom {
    pub tip: (f32, f32),
    pub wing_a: (f32, f32),
    pub wing_b: (f32, f32),
    pub line_end: (f32, f32),
}

/// 默认箭头线宽基准（逻辑像素）：箭头三角形以该线宽为 1 倍基准，随线宽整体等比缩放。
pub const DEFAULT_ARROW_STROKE_LOGICAL: f32 = 4.0;

/// 计算箭头三角形。线段过短（< 2 px）返回 None。
/// `stroke_width` 为标注当前物理线宽；三角形长度/宽度随线宽相对默认线宽等比缩放，
/// 这样加粗时箭头头部与线条一起变大，而不是只变粗线条。
pub fn arrow_geometry(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    scale: f32,
    stroke_width: f32,
) -> Option<ArrowGeom> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 2.0 {
        return None;
    }
    let ux = dx / len;
    let uy = dy / len;
    let base_stroke = (DEFAULT_ARROW_STROKE_LOGICAL * scale).max(1.0);
    let stroke = if stroke_width.is_finite() && stroke_width > 0.0 {
        stroke_width
    } else {
        base_stroke
    };
    let thickness = (stroke / base_stroke).clamp(0.6, 6.0);
    let head_len = (len * 0.30)
        .clamp(9.0 * scale * thickness, 22.0 * scale * thickness)
        .min(len * 0.6);
    let half_w = head_len * 0.42;
    let bx = x1 - ux * head_len;
    let by = y1 - uy * head_len;
    let px = -uy;
    let py = ux;
    Some(ArrowGeom {
        tip: (x1, y1),
        wing_a: (bx + px * half_w, by + py * half_w),
        wing_b: (bx - px * half_w, by - py * half_w),
        line_end: (bx, by),
    })
}

impl Annotation {
    /// 标注自身的颜色；马赛克不携带画笔颜色，返回 `None`。
    pub fn color(&self) -> Option<AnnotRgb> {
        Some(match self {
            Annotation::Rect { color, .. }
            | Annotation::Circle { color, .. }
            | Annotation::Arrow { color, .. }
            | Annotation::Freehand { color, .. }
            | Annotation::Text { color, .. }
            | Annotation::Number { color, .. } => *color,
            Annotation::Mosaic { .. } => return None,
        })
    }

    /// 标注线宽（文本与序号没有线宽，返回 `None`；马赛克的线宽即格子大小）。
    pub fn stroke_width(&self) -> Option<i32> {
        match self {
            Annotation::Rect { width, .. }
            | Annotation::Circle { width, .. }
            | Annotation::Arrow { width, .. }
            | Annotation::Freehand { width, .. } => Some(*width),
            Annotation::Mosaic { block, .. } => Some(*block),
            Annotation::Text { .. } | Annotation::Number { .. } => None,
        }
    }

    pub fn set_color(&mut self, c: AnnotRgb) {
        match self {
            Annotation::Rect { color, .. }
            | Annotation::Circle { color, .. }
            | Annotation::Arrow { color, .. }
            | Annotation::Freehand { color, .. }
            | Annotation::Text { color, .. }
            | Annotation::Number { color, .. } => *color = c,
            Annotation::Mosaic { .. } => {}
        }
    }

    pub fn set_width(&mut self, w: i32) {
        let w = w.max(1);
        match self {
            Annotation::Rect { width, .. }
            | Annotation::Circle { width, .. }
            | Annotation::Arrow { width, .. }
            | Annotation::Freehand { width, .. } => *width = w,
            Annotation::Mosaic { block, .. } => *block = w,
            Annotation::Text { .. } | Annotation::Number { .. } => {}
        }
    }

    pub fn translate(&mut self, dx: i32, dy: i32) {
        match self {
            Annotation::Rect { x0, y0, x1, y1, .. }
            | Annotation::Circle { x0, y0, x1, y1, .. }
            | Annotation::Arrow { x0, y0, x1, y1, .. }
            | Annotation::Mosaic { x0, y0, x1, y1, .. } => {
                *x0 += dx;
                *y0 += dy;
                *x1 += dx;
                *y1 += dy;
            }
            Annotation::Freehand { points, .. } => {
                for p in points.iter_mut() {
                    p.0 += dx;
                    p.1 += dy;
                }
            }
            Annotation::Text { x, y, .. } | Annotation::Number { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
        }
    }

    /// 按包围框映射缩放（用于拖动角手柄调整大小，旧框 -> 新框）；文本仅平移到新框左上角。
    /// 框格式为 (left, top, right, bottom)，宽高退化时至少按 1 像素映射避免除零。
    pub fn scale_between(&mut self, old: (f32, f32, f32, f32), new: (f32, f32, f32, f32)) {
        let ow = (old.2 - old.0).max(1.0);
        let oh = (old.3 - old.1).max(1.0);
        let map = |x: i32, y: i32| -> (i32, i32) {
            let nx = new.0 + (x as f32 - old.0) * (new.2 - new.0) / ow;
            let ny = new.1 + (y as f32 - old.1) * (new.3 - new.1) / oh;
            (nx.round() as i32, ny.round() as i32)
        };
        match self {
            Annotation::Rect { x0, y0, x1, y1, .. }
            | Annotation::Circle { x0, y0, x1, y1, .. }
            | Annotation::Arrow { x0, y0, x1, y1, .. }
            | Annotation::Mosaic { x0, y0, x1, y1, .. } => {
                let (ax, ay) = map(*x0, *y0);
                let (bx, by) = map(*x1, *y1);
                *x0 = ax;
                *y0 = ay;
                *x1 = bx;
                *y1 = by;
            }
            Annotation::Freehand { points, .. } => {
                for p in points.iter_mut() {
                    let (nx, ny) = map(p.0, p.1);
                    *p = (nx, ny);
                }
            }
            Annotation::Text { x, y, .. } => {
                let (nx, ny) = map(*x, *y);
                *x = nx;
                *y = ny;
            }
            Annotation::Number { x, y, r, .. } => {
                let (nx, ny) = map(*x, *y);
                let factor =
                    (((new.2 - new.0) / ow).abs() + ((new.3 - new.1) / oh).abs()) * 0.5;
                *x = nx;
                *y = ny;
                *r = ((*r as f32 * factor).round() as i32).max(5);
            }
        }
    }

    /// 命中测试：判断点 `(x, y)` 是否落在该标注上（用于点击选中/编辑/拖动）。
    pub fn hit_test(&self, x: i32, y: i32, tol: i32, font_px: i32) -> bool {
        let tol = tol.max(4) as f32;
        let (px, py) = (x as f32, y as f32);
        match self {
            Annotation::Rect { x0, y0, x1, y1, width, .. } => {
                let (l, t, r, b) = normalize(*x0, *y0, *x1, *y1);
                let m = tol + *width as f32 * 0.5;
                let (l, t, r, b) = (l as f32, t as f32, r as f32, b as f32);
                if px < l - m || px > r + m || py < t - m || py > b + m {
                    return false;
                }
                let inside_x = px > l + m && px < r - m;
                let inside_y = py > t + m && py < b - m;
                !(inside_x && inside_y)
            }
            Annotation::Circle { x0, y0, x1, y1, width, .. } => {
                let (l, t, r, b) = normalize(*x0, *y0, *x1, *y1);
                let (rx, ry) = ((r - l) as f32 * 0.5, (b - t) as f32 * 0.5);
                if rx <= 0.5 || ry <= 0.5 {
                    return (px - l as f32).abs() <= tol && (py - t as f32).abs() <= tol;
                }
                let cx = l as f32 + rx;
                let cy = t as f32 + ry;
                let dx = (px - cx) / rx;
                let dy = (py - cy) / ry;
                let d = (dx * dx + dy * dy).sqrt();
                let tol_norm = (tol + *width as f32 * 0.5) / rx.min(ry);
                (d - 1.0).abs() <= tol_norm.max(0.12)
            }
            Annotation::Arrow { x0, y0, x1, y1, width, .. } => {
                let head_tol = *width as f32 * 2.4;
                point_segment_distance(
                    px,
                    py,
                    *x0 as f32,
                    *y0 as f32,
                    *x1 as f32,
                    *y1 as f32,
                ) <= tol + *width as f32 * 0.5 + head_tol + 2.0
            }
            Annotation::Freehand { points, width, .. } => {
                let m = tol + *width as f32 * 0.5;
                match points.as_slice() {
                    [] => false,
                    [p] => ((px - p.0 as f32).powi(2) + (py - p.1 as f32).powi(2)).sqrt() <= m,
                    pts => pts.windows(2).any(|w| {
                        point_segment_distance(
                            px,
                            py,
                            w[0].0 as f32,
                            w[0].1 as f32,
                            w[1].0 as f32,
                            w[1].1 as f32,
                        ) <= m
                    }),
                }
            }
            Annotation::Text { x, y, text, .. } => {
                let f = font_px.max(8);
                let w = text_width_estimate(text, f);
                px >= *x as f32 - tol
                    && px <= (*x + w) as f32 + tol
                    && py >= *y as f32 - tol
                    && py <= (*y + f) as f32 + tol
            }
            Annotation::Mosaic { x0, y0, x1, y1, .. } => {
                let (l, t, r, b) = normalize(*x0, *y0, *x1, *y1);
                px >= l as f32 && px <= r as f32 && py >= t as f32 && py <= b as f32
            }
            Annotation::Number { x, y, r, .. } => {
                ((px - *x as f32).powi(2) + (py - *y as f32).powi(2)).sqrt() <= *r as f32 + tol
            }
        }
    }

    /// 保守的包围盒 (left, top, right, bottom)，用于局部重绘。
    pub fn bounds(&self, font_px: i32, scale: f32) -> (i32, i32, i32, i32) {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let base_margin = (6.0 * scale).ceil() as i32 + 4;
        match self {
            Annotation::Rect { x0, y0, x1, y1, width, .. }
            | Annotation::Circle { x0, y0, x1, y1, width, .. } => {
                let margin = base_margin + width / 2;
                let (l, t, r, b) = normalize(*x0, *y0, *x1, *y1);
                (l - margin, t - margin, r + margin, b + margin)
            }
            Annotation::Arrow { x0, y0, x1, y1, width, .. } => {
                let margin = base_margin + width / 2;
                let l = (*x0).min(*x1);
                let t = (*y0).min(*y1);
                let r = (*x0).max(*x1);
                let b = (*y0).max(*y1);
                // 箭头头部随线宽放大（最粗可达基准线宽的 6 倍），按线宽留足重绘边界。
                let head = (24.0 * scale).ceil() as i32 + margin + width.saturating_mul(4);
                (l - head, t - head, r + head, b + head)
            }
            Annotation::Freehand { points, width, .. } => {
                let margin = base_margin + width / 2;
                if points.is_empty() {
                    return (0, 0, 0, 0);
                }
                let mut l = points[0].0;
                let mut t = points[0].1;
                let mut r = l;
                let mut b = t;
                for &(px, py) in points.iter().skip(1) {
                    l = l.min(px);
                    t = t.min(py);
                    r = r.max(px);
                    b = b.max(py);
                }
                (l - margin, t - margin, r + margin, b + margin)
            }
            Annotation::Text { x, y, text, .. } => {
                let w = text_width_estimate(text, font_px);
                (x - base_margin, y - base_margin, x + w + base_margin, y + font_px.max(8) + base_margin)
            }
            Annotation::Mosaic { x0, y0, x1, y1, .. } => {
                let (l, t, r, b) = normalize(*x0, *y0, *x1, *y1);
                (l - base_margin, t - base_margin, r + base_margin, b + base_margin)
            }
            Annotation::Number { x, y, r, .. } => (
                x - r - base_margin,
                y - r - base_margin,
                x + r + base_margin,
                y + r + base_margin,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_works() {
        assert_eq!(normalize(10, 20, 3, 5), (3, 5, 10, 20));
        assert_eq!(normalize(-5, 7, -1, 2), (-5, 2, -1, 7));
    }

    #[test]
    fn arrow_horizontal() {
        let g = arrow_geometry(0.0, 0.0, 100.0, 0.0, 1.0, 4.0).unwrap();
        // head_len = clamp(30, 9, 22) = 22
        assert!((g.tip.0 - 100.0).abs() < 1e-4);
        assert!((g.tip.1 - 0.0).abs() < 1e-4);
        assert!((g.line_end.0 - 78.0).abs() < 1e-3);
        assert!((g.line_end.1 - 0.0).abs() < 1e-3);
        // 两翼在 x=78 左右，y = ± 22*0.42
        assert!((g.wing_a.0 - 78.0).abs() < 1e-3);
        assert!((g.wing_b.0 - 78.0).abs() < 1e-3);
        assert!((g.wing_a.1.abs() - 22.0 * 0.42).abs() < 1e-3);
        assert!((g.wing_a.1 + g.wing_b.1).abs() < 1e-4);
    }

    #[test]
    fn arrow_vertical_and_short() {
        let g = arrow_geometry(10.0, 10.0, 10.0, 110.0, 1.0, 4.0).unwrap();
        assert!((g.line_end.1 - 88.0).abs() < 1e-3);
        // 竖直箭头：两翼水平分布在底边中点两侧 ±22*0.42
        assert!(((g.wing_a.0 - 10.0).abs() - 22.0 * 0.42).abs() < 1e-3);
        assert!(((g.wing_b.0 - 10.0).abs() - 22.0 * 0.42).abs() < 1e-3);
        assert!((g.wing_a.0 + g.wing_b.0 - 20.0).abs() < 1e-3);
        assert!(((g.wing_a.1 - 88.0).abs() < 1e-3) && ((g.wing_b.1 - 88.0).abs() < 1e-3));
        // 极短线段返回 None
        assert!(arrow_geometry(0.0, 0.0, 1.0, 0.0, 1.0, 4.0).is_none());
        // 短线段：箭头长度不超过线段长度的 60%
        let s = arrow_geometry(0.0, 0.0, 0.0, 6.0, 1.0, 4.0).unwrap();
        assert!((s.line_end.1 - 6.0 * 0.4).abs() < 1e-3);
    }

    #[test]
    fn arrow_head_scales_with_stroke_width_instead_of_only_growing_the_shaft() {
        let thin = arrow_geometry(0.0, 0.0, 400.0, 0.0, 1.0, 4.0).unwrap();
        let thick = arrow_geometry(0.0, 0.0, 400.0, 0.0, 1.0, 12.0).unwrap();
        let thin_head = 400.0 - thin.line_end.0;
        let thick_head = 400.0 - thick.line_end.0;
        assert!(
            (thick_head / thin_head - 3.0).abs() < 0.05,
            "head length should triple with 3x stroke: {thin_head} -> {thick_head}"
        );
        let thin_half = (thin.wing_a.1 - thin.line_end.1).abs();
        let thick_half = (thick.wing_a.1 - thick.line_end.1).abs();
        assert!(
            (thick_half / thin_half - 3.0).abs() < 0.05,
            "head width should triple with 3x stroke: {thin_half} -> {thick_half}"
        );
        // 缩放倍率按默认 4 逻辑像素线宽归一：DPI 2x 时 8px 线宽仍为 1 倍基准头部。
        let hdpi = arrow_geometry(0.0, 0.0, 400.0, 0.0, 2.0, 8.0).unwrap();
        assert!((400.0 - hdpi.line_end.0 - thin_head * 2.0).abs() < 0.5);
    }

    #[test]
    fn bounds_are_generous() {
        let b = Annotation::Rect {
            x0: 50, y0: 40, x1: 10, y1: 20,
            color: RED, width: 2,
        }.bounds(18, 1.0);
        assert!(b.0 < 10 && b.1 < 20 && b.2 > 50 && b.3 > 40);
        let t = Annotation::Text { x: 5, y: 5, text: "你好ab".into(), color: RED }.bounds(18, 1.0);
        assert!(t.2 >= 5 + text_width_estimate("你好ab", 18));
        assert!(t.3 >= 5 + 18);
    }

    #[test]
    fn hit_test_selects_each_annotation_kind_on_its_stroke_but_not_empty_interior() {
        let rect = Annotation::Rect { x0: 10, y0: 10, x1: 110, y1: 80, color: RED, width: 4 };
        assert!(rect.hit_test(10, 40, 4, 18));
        assert!(rect.hit_test(110, 80, 4, 18));
        assert!(!rect.hit_test(60, 45, 4, 18));

        let circle = Annotation::Circle { x0: 0, y0: 0, x1: 100, y1: 100, color: RED, width: 2 };
        assert!(circle.hit_test(100, 50, 4, 18));
        assert!(circle.hit_test(50, 0, 4, 18));
        assert!(!circle.hit_test(50, 50, 4, 18));

        let arrow = Annotation::Arrow { x0: 0, y0: 0, x1: 100, y1: 100, color: RED, width: 2 };
        assert!(arrow.hit_test(50, 50, 4, 18));
        assert!(!arrow.hit_test(90, 10, 4, 18));

        let free = Annotation::Freehand {
            points: vec![(0, 0), (40, 0), (40, 40)],
            color: RED,
            width: 3,
        };
        assert!(free.hit_test(20, 2, 4, 18));
        assert!(free.hit_test(42, 25, 4, 18));
        assert!(!free.hit_test(10, 30, 4, 18));

        let text = Annotation::Text { x: 20, y: 20, text: "你好ab".into(), color: RED };
        assert!(text.hit_test(30, 30, 4, 18));
        assert!(!text.hit_test(5, 5, 4, 18));
    }

    #[test]
    fn annotations_can_be_translated_recolored_and_rewidthed_after_creation() {
        let mut a = Annotation::Rect { x0: 10, y0: 10, x1: 60, y1: 40, color: RED, width: 4 };
        a.translate(5, -3);
        a.set_color(AnnotRgb::new(10, 132, 255));
        a.set_width(9);
        assert_eq!(a.color(), Some(AnnotRgb::new(10, 132, 255)));
        assert_eq!(a.stroke_width(), Some(9));
        assert_eq!(a.bounds(18, 1.0).0, 1);
        let mut f = Annotation::Freehand { points: vec![(1, 2), (3, 4)], color: RED, width: 2 };
        f.translate(10, 20);
        assert_eq!(f.bounds(18, 1.0), (0, 11, 24, 35));
        let mut t = Annotation::Text { x: 5, y: 6, text: "a".into(), color: RED };
        t.translate(1, 2);
        t.set_width(99);
        assert_eq!(t.stroke_width(), None);
        assert!(matches!(t, Annotation::Text { x: 6, y: 8, .. }));
    }

    #[test]
    fn annotations_scale_between_bounding_frames_for_handle_resize() {
        let old = (10.0, 20.0, 110.0, 70.0);
        let new = (0.0, 0.0, 200.0, 100.0);
        let mut r = Annotation::Rect { x0: 10, y0: 20, x1: 110, y1: 70, color: RED, width: 4 };
        r.scale_between(old, new);
        assert_eq!(r, Annotation::Rect { x0: 0, y0: 0, x1: 200, y1: 100, color: RED, width: 4 });
        let mut f = Annotation::Freehand { points: vec![(10, 20), (60, 45)], color: RED, width: 2 };
        f.scale_between(old, new);
        assert_eq!(f, Annotation::Freehand { points: vec![(0, 0), (100, 50)], color: RED, width: 2 });
        let mut a = Annotation::Arrow { x0: 10, y0: 70, x1: 110, y1: 20, color: RED, width: 2 };
        a.scale_between(old, new);
        assert_eq!(a, Annotation::Arrow { x0: 0, y0: 100, x1: 200, y1: 0, color: RED, width: 2 });
    }

    #[test]
    fn preset_colors_are_distinct_and_cover_red_yellow_green_blue_white() {
        assert_eq!(PRESET_COLORS.len(), 5);
        assert_eq!(PRESET_COLORS[0], RED);
        for (i, a) in PRESET_COLORS.iter().enumerate() {
            for b in PRESET_COLORS.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn mosaic_hits_its_whole_area_and_scales_block_size_and_rect() {
        let mut m = Annotation::Mosaic { x0: 60, y0: 40, x1: 10, y1: 20, block: 8 };
        // 马赛克是实心遮挡：内部任一点都可点选，范围外不命中。
        assert!(m.hit_test(35, 30, 4, 18));
        assert!(m.hit_test(10, 20, 4, 18));
        assert!(!m.hit_test(5, 30, 4, 18));
        // 不携带画笔颜色，但线宽即格子大小。
        assert_eq!(m.color(), None);
        assert_eq!(m.stroke_width(), Some(8));
        m.translate(5, -5);
        assert_eq!(m, Annotation::Mosaic { x0: 65, y0: 35, x1: 15, y1: 15, block: 8 });
        m.set_width(14);
        assert_eq!(m.stroke_width(), Some(14));
        m.set_color(AnnotRgb::new(10, 132, 255));
        assert_eq!(m.color(), None);
        m.scale_between((15.0, 15.0, 65.0, 35.0), (0.0, 0.0, 100.0, 40.0));
        assert_eq!(m, Annotation::Mosaic { x0: 100, y0: 40, x1: 0, y1: 0, block: 14 });
        let b = m.bounds(18, 1.0);
        assert!(b.0 < 0 && b.1 < 0 && b.2 > 100 && b.3 > 40);
    }

    #[test]
    fn number_badge_round_hits_scales_radius_and_keeps_readable_contrast() {
        let mut n = Annotation::Number { x: 50, y: 50, r: 12, n: 1, color: RED };
        assert!(n.hit_test(50, 50, 4, 18));
        assert!(n.hit_test(63, 50, 4, 18));
        assert!(!n.hit_test(80, 50, 4, 18));
        assert_eq!(n.color(), Some(RED));
        assert_eq!(n.stroke_width(), None);
        n.translate(10, -5);
        assert_eq!(n, Annotation::Number { x: 60, y: 45, r: 12, n: 1, color: RED });
        // 宽 24→48、高不变：圆心保持 (60,45)，半径按平均缩放 1.5 倍放大到 18。
        n.scale_between((48.0, 33.0, 72.0, 57.0), (36.0, 33.0, 84.0, 57.0));
        assert!(n.hit_test(60, 45, 4, 18));
        let Annotation::Number { x, y, r, .. } = n else { panic!("still number") };
        assert_eq!((x, y), (60, 45));
        assert_eq!(r, 18);
        n.set_width(99);
        assert_eq!(n.stroke_width(), None);
        // 深色底用白字，浅色/黄色底用深字。
        assert_eq!(contrast_text_rgb(RED), AnnotRgb::new(255, 255, 255));
        assert_eq!(contrast_text_rgb(AnnotRgb::new(255, 204, 0)), AnnotRgb::new(20, 24, 32));
        // 位数越多字号越小，避免多位数溢出圆面。
        assert!(number_font_px(12, 9) > number_font_px(12, 10));
        assert!(number_font_px(12, 99) > number_font_px(12, 100));
    }

    #[test]
    fn number_badge_radius_grows_with_brush_stroke_and_dpi_scale() {
        assert_eq!(number_radius(4, 1.0), 12);
        assert!(number_radius(1, 1.0) >= 8);
        assert!(number_radius(16, 1.0) > number_radius(4, 1.0));
        assert!(number_radius(6, 1.5) > number_radius(4, 1.0));
        assert!(number_radius(500, 1.0) <= 64);
    }

    #[test]
    fn next_number_continues_from_highest_existing_badge() {
        assert_eq!(next_number(&[]), 1);
        let text = Annotation::Text { x: 0, y: 0, text: "a".into(), color: RED };
        let n1 = Annotation::Number { x: 0, y: 0, r: 10, n: 1, color: RED };
        let n3 = Annotation::Number { x: 0, y: 0, r: 10, n: 3, color: RED };
        assert_eq!(next_number(&[text.clone(), n1.clone(), n3.clone()]), 4);
        // 删掉中间序号后不复用旧号。
        assert_eq!(next_number(&[n1.clone(), n3]), 4);
        assert_eq!(next_number(&[text]), 1);
    }
}
