//! 截图浮层自绘控件渲染：在 32bpp BGRA 的 DIB 缓冲上做带抗锯齿的圆角矩形、描边与渐变混合。
//!
//! GDI 的 `RoundRect` 没有抗锯齿，且无法表达玻璃底色/渐变；这里基于圆角矩形 SDF 计算
//! 像素覆盖率后直接混合到截图缓冲，让截图浮层工具条与主界面的圆角玻璃风格保持一致。

use crate::annot::{self, Annotation, AnnotRgb};
use crate::Rect;

/// 非预乘 RGBA 颜色（像素混合按直通 alpha 计算）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn opaque(r: u8, g: u8, b: u8) -> Self {
        Self::new(r, g, b, 255)
    }

    fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let l = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Self::new(
            l(self.r, other.r),
            l(self.g, other.g),
            l(self.b, other.b),
            l(self.a, other.a),
        )
    }
}

/// 带抗锯齿圆角图形绘制的 BGRA 画布。
pub struct Canvas<'a> {
    w: i32,
    h: i32,
    data: &'a mut [u8],
}

/// 在多色标渐变（位置升序）中按 t 取插值颜色。
fn sample_gradient_stops(stops: &[(f32, Rgba)], t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if t <= p1 {
            let k = if (p1 - p0).abs() < f32::EPSILON {
                1.0
            } else {
                (t - p0) / (p1 - p0)
            };
            return c0.lerp(c1, k);
        }
    }
    stops[stops.len() - 1].1
}

/// 圆角矩形有符号距离（< 0 在内部）。
fn sd_round_rect(px: f32, py: f32, rect: Rect, radius: f32) -> f32 {
    let hw = rect.w as f32 * 0.5;
    let hh = rect.h as f32 * 0.5;
    let r = radius.clamp(0.0, hw.min(hh));
    let cx = rect.x as f32 + hw;
    let cy = rect.y as f32 + hh;
    let dx = (px - cx).abs() - (hw - r);
    let dy = (py - cy).abs() - (hh - r);
    let ax = dx.max(0.0);
    let ay = dy.max(0.0);
    (ax * ax + ay * ay).sqrt() + dx.max(dy).min(0.0) - r
}

/// 轴对齐矩形有符号距离（< 0 在内部，直角）。
fn sd_box(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hw = (x1 - x0).abs() * 0.5;
    let hh = (y1 - y0).abs() * 0.5;
    let dx = (px - cx).abs() - hw;
    let dy = (py - cy).abs() - hh;
    let ax = dx.max(0.0);
    let ay = dy.max(0.0);
    (ax * ax + ay * ay).sqrt() + dx.max(dy).min(0.0)
}

/// 点到线段的最短距离。
fn dist_point_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-8 {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// 三角形有符号距离（< 0 在内部）。
fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let cross = |a: (f32, f32), b: (f32, f32), p: (f32, f32)| -> f32 {
        (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
    };
    let p = (px, py);
    let c0 = cross(p0, p1, p);
    let c1 = cross(p1, p2, p);
    let c2 = cross(p2, p0, p);
    let inside = (c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0) || (c0 <= 0.0 && c1 <= 0.0 && c2 <= 0.0);
    let d = dist_point_segment(px, py, p0.0, p0.1, p1.0, p1.1)
        .min(dist_point_segment(px, py, p1.0, p1.1, p2.0, p2.1))
        .min(dist_point_segment(px, py, p2.0, p2.1, p0.0, p0.1));
    if inside {
        -d
    } else {
        d
    }
}

fn annot_rgba(c: AnnotRgb) -> Rgba {
    Rgba::opaque(c.r, c.g, c.b)
}

impl<'a> Canvas<'a> {
    pub fn new(data: &'a mut [u8], w: i32, h: i32) -> Self {
        Self { w, h, data }
    }

    fn blend(&mut self, x: i32, y: i32, c: Rgba, coverage: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let a = (coverage * (c.a as f32 / 255.0)).clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let idx = ((y * self.w + x) * 4) as usize;
        if idx + 3 >= self.data.len() {
            return;
        }
        let inv = 1.0 - a;
        let db = self.data[idx] as f32;
        let dg = self.data[idx + 1] as f32;
        let dr = self.data[idx + 2] as f32;
        self.data[idx] = (c.b as f32 * a + db * inv).round() as u8;
        self.data[idx + 1] = (c.g as f32 * a + dg * inv).round() as u8;
        self.data[idx + 2] = (c.r as f32 * a + dr * inv).round() as u8;
        self.data[idx + 3] = 255;
    }

    /// 填充圆角矩形（抗锯齿）。
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, color: Rgba) {
        if rect.w <= 0 || rect.h <= 0 {
            return;
        }
        let x0 = (rect.x - 1).max(0);
        let y0 = (rect.y - 1).max(0);
        let x1 = (rect.x + rect.w + 1).min(self.w);
        let y1 = (rect.y + rect.h + 1).min(self.h);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let cov = (0.5 - sd_round_rect(px, py, rect, radius)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 填充竖向或横向渐变的圆角矩形（抗锯齿，颜色沿方向从 `from` 过渡到 `to`）。
    pub fn fill_rounded_rect_gradient(
        &mut self,
        rect: Rect,
        radius: f32,
        from: Rgba,
        to: Rgba,
        vertical: bool,
    ) {
        if rect.w <= 0 || rect.h <= 0 {
            return;
        }
        let x0 = (rect.x - 1).max(0);
        let y0 = (rect.y - 1).max(0);
        let x1 = (rect.x + rect.w + 1).min(self.w);
        let y1 = (rect.y + rect.h + 1).min(self.h);
        let span = if vertical { rect.h as f32 } else { rect.w as f32 }.max(1.0);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let cov = (0.5 - sd_round_rect(px, py, rect, radius)).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let t = if vertical {
                    (py - rect.y as f32) / span
                } else {
                    (px - rect.x as f32) / span
                };
                self.blend(x, y, from.lerp(to, t), cov);
            }
        }
    }

    /// 填充带多个色标的横向渐变圆角矩形（抗锯齿），用于截图工具条的色带滑块。
    pub fn fill_rounded_rect_hgradient_stops(
        &mut self,
        rect: Rect,
        radius: f32,
        stops: &[(f32, Rgba)],
    ) {
        if rect.w <= 0 || rect.h <= 0 || stops.is_empty() {
            return;
        }
        let x0 = (rect.x - 1).max(0);
        let y0 = (rect.y - 1).max(0);
        let x1 = (rect.x + rect.w + 1).min(self.w);
        let y1 = (rect.y + rect.h + 1).min(self.h);
        let span = rect.w as f32;
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let cov = (0.5 - sd_round_rect(px, py, rect, radius)).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let t = ((px - rect.x as f32) / span.max(1.0)).clamp(0.0, 1.0);
                self.blend(x, y, sample_gradient_stops(stops, t), cov);
            }
        }
    }

    /// 圆角矩形内描边（抗锯齿），`width` 为向内描边宽度。
    pub fn stroke_rounded_rect(&mut self, rect: Rect, radius: f32, width: f32, color: Rgba) {
        if rect.w <= 0 || rect.h <= 0 || width <= 0.0 {
            return;
        }
        let x0 = (rect.x - 1).max(0);
        let y0 = (rect.y - 1).max(0);
        let x1 = (rect.x + rect.w + 1).min(self.w);
        let y1 = (rect.y + rect.h + 1).min(self.h);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let sd = sd_round_rect(px, py, rect, radius);
                let outer = (0.5 - sd).clamp(0.0, 1.0);
                let inner = (0.5 - (sd + width)).clamp(0.0, 1.0);
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 填充圆（抗锯齿）。
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgba) {
        if radius <= 0.0 {
            return;
        }
        let x0 = ((cx - radius).floor() as i32 - 1).max(0);
        let y0 = ((cy - radius).floor() as i32 - 1).max(0);
        let x1 = ((cx + radius).ceil() as i32 + 1).min(self.w);
        let y1 = ((cy + radius).ceil() as i32 + 1).min(self.h);
        for y in y0..y1 {
            let py = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let px = x as f32 + 0.5 - cx;
                let sd = (px * px + py * py).sqrt() - radius;
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 空心圆描边（抗锯齿），`width` 为描边宽度。
    pub fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, width: f32, color: Rgba) {
        if radius <= 0.0 || width <= 0.0 {
            return;
        }
        let half = width * 0.5;
        let x0 = ((cx - radius - half).floor() as i32 - 1).max(0);
        let y0 = ((cy - radius - half).floor() as i32 - 1).max(0);
        let x1 = ((cx + radius + half).ceil() as i32 + 1).min(self.w);
        let y1 = ((cy + radius + half).ceil() as i32 + 1).min(self.h);
        for y in y0..y1 {
            let py = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let px = x as f32 + 0.5 - cx;
                let sd = (px * px + py * py).sqrt() - radius;
                let cov = (0.5 - (sd.abs() - half)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 轴对齐填充矩形（无抗锯齿，用于 1px 分隔线等）。
    pub fn fill_rect(&mut self, rect: Rect, color: Rgba) {
        let x0 = rect.x.max(0);
        let y0 = rect.y.max(0);
        let x1 = (rect.x + rect.w).min(self.w);
        let y1 = (rect.y + rect.h).min(self.h);
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend(x, y, color, 1.0);
            }
        }
    }

    /// 轴对齐矩形边框（无抗锯齿）。
    pub fn stroke_rect(&mut self, rect: Rect, width: i32, color: Rgba) {
        let w = width.max(1);
        self.fill_rect(Rect { x: rect.x, y: rect.y, w: rect.w, h: w }, color);
        self.fill_rect(Rect { x: rect.x, y: rect.y + rect.h - w, w: rect.w, h: w }, color);
        self.fill_rect(Rect { x: rect.x, y: rect.y, w, h: rect.h }, color);
        self.fill_rect(Rect { x: rect.x + rect.w - w, y: rect.y, w, h: rect.h }, color);
    }

    /// 抗锯齿描边线段（圆头胶囊），用于画笔笔迹与箭头杆。
    pub fn stroke_segment(&mut self, ax: f32, ay: f32, bx: f32, by: f32, width: f32, color: Rgba) {
        if width <= 0.0 {
            return;
        }
        let half = width * 0.5;
        let pad = half + 1.0;
        let x0 = ((ax.min(bx) - pad).floor() as i32).max(0);
        let y0 = ((ay.min(by) - pad).floor() as i32).max(0);
        let x1 = ((ax.max(bx) + pad).ceil() as i32 + 1).min(self.w);
        let y1 = ((ay.max(by) + pad).ceil() as i32 + 1).min(self.h);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let d = dist_point_segment(px, py, ax, ay, bx, by) - half;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 抗锯齿空心矩形描边：中心线沿矩形边界，`width` 为线宽。
    pub fn stroke_rect_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Rgba,
    ) {
        let lx = x0.min(x1);
        let rx = x0.max(x1);
        let ty = y0.min(y1);
        let by = y0.max(y1);
        if rx <= lx || by <= ty || width <= 0.0 {
            return;
        }
        let half = width * 0.5;
        let pad = half + 1.0;
        let px0 = ((lx - pad).floor() as i32).max(0);
        let py0 = ((ty - pad).floor() as i32).max(0);
        let px1 = ((rx + pad).ceil() as i32 + 1).min(self.w);
        let py1 = ((by + pad).ceil() as i32 + 1).min(self.h);
        for y in py0..py1 {
            let py = y as f32 + 0.5;
            for x in px0..px1 {
                let px = x as f32 + 0.5;
                let sd = sd_box(px, py, lx, ty, rx, by).abs() - half;
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 抗锯齿空心椭圆描边：由外接矩形决定中心线，`width` 为线宽。
    pub fn stroke_ellipse_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        width: f32,
        color: Rgba,
    ) {
        let lx = x0.min(x1);
        let rx = x0.max(x1);
        let ty = y0.min(y1);
        let by = y0.max(y1);
        let erx = (rx - lx) * 0.5;
        let ery = (by - ty) * 0.5;
        if erx <= 0.0 || ery <= 0.0 || width <= 0.0 {
            return;
        }
        let cx = lx + erx;
        let cy = ty + ery;
        let half = width * 0.5;
        let pad = half + 1.0;
        let px0 = ((cx - erx - pad).floor() as i32).max(0);
        let py0 = ((cy - ery - pad).floor() as i32).max(0);
        let px1 = ((cx + erx + pad).ceil() as i32 + 1).min(self.w);
        let py1 = ((cy + ery + pad).ceil() as i32 + 1).min(self.h);
        let inv_rx2 = 1.0 / (erx * erx);
        let inv_ry2 = 1.0 / (ery * ery);
        for y in py0..py1 {
            let py = y as f32 + 0.5 - cy;
            for x in px0..px1 {
                let px = x as f32 + 0.5 - cx;
                let ux = px / erx;
                let uy = py / ery;
                let k = (ux * ux + uy * uy).sqrt();
                let g = (px * px * inv_rx2 * inv_rx2 + py * py * inv_ry2 * inv_ry2).sqrt();
                let approx_dist = if g > 1e-6 && k > 1e-6 {
                    (k - 1.0) * k / g
                } else {
                    (k - 1.0) * erx.min(ery)
                };
                let sd = approx_dist.abs() - half;
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 抗锯齿填充三角形（用于箭头头部）。
    pub fn fill_triangle_aa(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        color: Rgba,
    ) {
        let area = (p1.0 - p0.0) * (p2.1 - p0.1) - (p1.1 - p0.1) * (p2.0 - p0.0);
        if area.abs() < 1e-4 {
            return;
        }
        let min_x = p0.0.min(p1.0).min(p2.0);
        let max_x = p0.0.max(p1.0).max(p2.0);
        let min_y = p0.1.min(p1.1).min(p2.1);
        let max_y = p0.1.max(p1.1).max(p2.1);
        let px0 = ((min_x - 1.0).floor() as i32).max(0);
        let py0 = ((min_y - 1.0).floor() as i32).max(0);
        let px1 = ((max_x + 1.0).ceil() as i32 + 1).min(self.w);
        let py1 = ((max_y + 1.0).ceil() as i32 + 1).min(self.h);
        for y in py0..py1 {
            let py = y as f32 + 0.5;
            for x in px0..px1 {
                let px = x as f32 + 0.5;
                let cov = (0.5 - sd_triangle(px, py, p0, p1, p2)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, color, cov);
                }
            }
        }
    }

    /// 把标注坐标下的矩形区域按 `block` 像素方块做马赛克遮挡。
    ///
    /// `src` 为未绘制标注的原始屏幕像素；`dst_origin` 是标注坐标到画布像素的平移
    /// （浮层为 (0,0)，导出为 `(-sel.x, -sel.y)`），`src_off` 是画布像素到源像素的平移
    /// （浮层为 (0,0)，导出为 `(sel.x, sel.y)`）。方块按矩形左上角对齐，块内取源像素
    /// 平均值后整块填充；马赛克始终采样原始截图而不是当前画布，保证浮层预览与导出
    /// 结果一致，且叠在其他标注之上时不会把标注本身一起像素化。
    pub fn apply_mosaic(
        &mut self,
        ann: &Annotation,
        src: &[u8],
        src_w: i32,
        src_h: i32,
        dst_origin: (i32, i32),
        src_off: (i32, i32),
    ) {
        let Annotation::Mosaic { x0, y0, x1, y1, block } = ann else {
            return;
        };
        if src_w <= 0 || src_h <= 0 || src.len() < (src_w as usize) * (src_h as usize) * 4 {
            return;
        }
        let (l, t, r, b) = annot::normalize(*x0, *y0, *x1, *y1);
        let dl = (l + dst_origin.0).max(0);
        let dt = (t + dst_origin.1).max(0);
        let dr = (r + dst_origin.0).min(self.w);
        let db = (b + dst_origin.1).min(self.h);
        if dr <= dl || db <= dt {
            return;
        }
        let block = (*block).max(2);
        let mut by = dt;
        while by < db {
            let y_end = (by + block).min(db);
            let mut bx = dl;
            while bx < dr {
                let x_end = (bx + block).min(dr);
                let mut sums = [0u64; 3];
                let mut count = 0u64;
                for sy in by..y_end {
                    let src_y = (sy + src_off.1).clamp(0, src_h - 1) as usize;
                    for sx in bx..x_end {
                        let src_x = (sx + src_off.0).clamp(0, src_w - 1) as usize;
                        let idx = (src_y * src_w as usize + src_x) * 4;
                        sums[0] += src[idx] as u64;
                        sums[1] += src[idx + 1] as u64;
                        sums[2] += src[idx + 2] as u64;
                        count += 1;
                    }
                }
                let count = count.max(1);
                let avg = [
                    (sums[0] / count) as u8,
                    (sums[1] / count) as u8,
                    (sums[2] / count) as u8,
                    255,
                ];
                for dy in by..y_end {
                    for dx in bx..x_end {
                        let idx = ((dy * self.w + dx) * 4) as usize;
                        if idx + 3 < self.data.len() {
                            self.data[idx..idx + 4].copy_from_slice(&avg);
                        }
                    }
                }
                bx = x_end;
            }
            by = y_end;
        }
    }

    /// 用抗锯齿 SDF 绘制形状标注（矩形、椭圆、箭头、自由画笔）。文本返回 `false`，
    /// 仍由调用方交给 GDI 以复用系统字体抗锯齿渲染。
    pub fn draw_annotation_aa(&mut self, ann: &Annotation, ox: i32, oy: i32, scale: f32) -> bool {
        match ann {
            Annotation::Rect { x0, y0, x1, y1, color, width } => {
                let color = annot_rgba(*color);
                let w = (*width).max(1) as f32;
                let (l, t, r, b) = annot::normalize(*x0 + ox, *y0 + oy, *x1 + ox, *y1 + oy);
                self.stroke_rect_aa(l as f32, t as f32, r as f32, b as f32, w, color);
                true
            }
            Annotation::Circle { x0, y0, x1, y1, color, width } => {
                let color = annot_rgba(*color);
                let w = (*width).max(1) as f32;
                let (l, t, r, b) = annot::normalize(*x0 + ox, *y0 + oy, *x1 + ox, *y1 + oy);
                self.stroke_ellipse_aa(l as f32, t as f32, r as f32, b as f32, w, color);
                true
            }
            Annotation::Arrow { x0, y0, x1, y1, color, width } => {
                let color = annot_rgba(*color);
                let stroke = (*width).max(1) as f32;
                let ax = (*x0 + ox) as f32;
                let ay = (*y0 + oy) as f32;
                let bx = (*x1 + ox) as f32;
                let by = (*y1 + oy) as f32;
                if let Some(g) =
                    annot::arrow_geometry(ax, ay, bx, by, scale, stroke)
                {
                    self.stroke_segment(ax, ay, g.line_end.0, g.line_end.1, stroke, color);
                    self.fill_triangle_aa(g.tip, g.wing_a, g.wing_b, color);
                }
                true
            }
            Annotation::Freehand { points, color, width } => {
                let color = annot_rgba(*color);
                let stroke = (*width).max(1) as f32;
                match points.as_slice() {
                    [] => {}
                    [p] => self.fill_circle(
                        (p.0 + ox) as f32,
                        (p.1 + oy) as f32,
                        (stroke * 0.5).max(1.0),
                        color,
                    ),
                    pts => {
                        for w in pts.windows(2) {
                            self.stroke_segment(
                                (w[0].0 + ox) as f32,
                                (w[0].1 + oy) as f32,
                                (w[1].0 + ox) as f32,
                                (w[1].1 + oy) as f32,
                                stroke,
                                color,
                            );
                        }
                    }
                }
                true
            }
            Annotation::Text { .. } => false,
            Annotation::Mosaic { .. } => true, // 马赛克由 apply_mosaic 直接写底图
            Annotation::Number { x, y, r, color, .. } => {
                let c = annot_rgba(*color);
                let cx = (*x + ox) as f32;
                let cy = (*y + oy) as f32;
                let radius = (*r).max(3) as f32;
                self.fill_circle(cx, cy, radius, c);
                // 浅色圆面加一圈深色细边，避免在浅色截图上边界消失。
                if annot::contrast_text_rgb(*color).r < 128 {
                    self.stroke_circle(
                        cx,
                        cy,
                        radius,
                        (1.0 * scale).max(1.0),
                        Rgba::new(0, 0, 0, 70),
                    );
                }
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(w: i32, h: i32, bg: [u8; 3]) -> Vec<u8> {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for px in data.chunks_exact_mut(4) {
            px[0] = bg[2];
            px[1] = bg[1];
            px[2] = bg[0];
            px[3] = 255;
        }
        data
    }

    fn px(data: &[u8], w: i32, x: i32, y: i32) -> [u8; 3] {
        let i = ((y * w + x) * 4) as usize;
        [data[i + 2], data[i + 1], data[i]]
    }

    #[test]
    fn a_filled_rounded_rect_covers_center_but_not_the_corner() {
        let w = 32;
        let mut data = blank(w, w, [10, 20, 30]);
        let mut c = Canvas::new(&mut data, w, w);
        c.fill_rounded_rect(Rect { x: 0, y: 0, w, h: w }, 12.0, Rgba::opaque(255, 0, 0));
        assert_eq!(px(&data, w, 16, 16), [255, 0, 0]);
        assert_eq!(px(&data, w, 0, 0), [10, 20, 30]);
        assert_eq!(px(&data, w, 31, 31), [10, 20, 30]);
    }

    #[test]
    fn a_vertical_gradient_runs_from_top_to_bottom() {
        let w = 8;
        let mut data = blank(w, w, [0, 0, 0]);
        let mut c = Canvas::new(&mut data, w, w);
        c.fill_rounded_rect_gradient(
            Rect { x: 0, y: 0, w, h: w },
            0.0,
            Rgba::opaque(200, 0, 0),
            Rgba::opaque(0, 0, 200),
            true,
        );
        let top = px(&data, w, 4, 0);
        let bottom = px(&data, w, 4, w - 1);
        assert!(top[0] > 180 && top[2] < 20, "top={top:?}");
        assert!(bottom[2] > 180 && bottom[0] < 20, "bottom={bottom:?}");
    }

    #[test]
    fn a_stroke_leaves_the_interior_untouched() {
        let w = 32;
        let mut data = blank(w, w, [0, 0, 0]);
        let mut c = Canvas::new(&mut data, w, w);
        c.stroke_rounded_rect(
            Rect { x: 2, y: 2, w: 28, h: 28 },
            6.0,
            2.0,
            Rgba::opaque(0, 255, 0),
        );
        assert_eq!(px(&data, w, 16, 16), [0, 0, 0]);
        let edge = px(&data, w, 16, 2);
        assert!(edge[1] > 200, "edge={edge:?}");
    }

    #[test]
    fn annotation_strokes_have_antialiased_edge_pixels() {
        let w = 64;
        let mut data = blank(w, w, [0, 0, 0]);
        let mut c = Canvas::new(&mut data, w, w);
        c.draw_annotation_aa(
            &Annotation::Freehand {
                points: vec![(4, 4), (60, 52)],
                color: AnnotRgb::new(255, 0, 0),
                width: 2,
            },
            0,
            0,
            1.0,
        );
        c.draw_annotation_aa(
            &Annotation::Circle {
                x0: 8,
                y0: 8,
                x1: 50,
                y1: 50,
                color: AnnotRgb::new(0, 255, 0),
                width: 2,
            },
            0,
            0,
            1.0,
        );
        let soft_red = data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[2] > 20 && p[2] < 235 && p[0] == 0 && p[1] == 0)
            .count();
        let soft_green = data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[1] > 20 && p[1] < 235)
            .count();
        assert!(soft_red > 0, "freehand edge should contain partial coverage pixels");
        assert!(soft_green > 0, "ellipse edge should contain partial coverage pixels");
    }

    #[test]
    fn thicker_arrow_draws_a_larger_solid_triangle_head() {
        let count_red = |width: i32| -> usize {
            let w = 160;
            let mut data = blank(w, 100, [0, 0, 0]);
            let mut c = Canvas::new(&mut data, w, 100);
            c.draw_annotation_aa(
                &Annotation::Arrow {
                    x0: 10,
                    y0: 50,
                    x1: 140,
                    y1: 50,
                    color: AnnotRgb::new(255, 0, 0),
                    width,
                },
                0,
                0,
                1.0,
            );
            data.as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(i, p)| (*i % w as usize) >= 95 && p[2] > 200)
                .count()
        };
        let thin = count_red(4);
        let thick = count_red(14);
        assert!(thin > 0, "thin arrow head should be visible");
        assert!(
            thick > thin * 2,
            "thicker stroke should enlarge arrow head: thin={thin} thick={thick}"
        );
    }

    #[test]
    fn text_annotations_are_left_for_gdi_rendering() {
        let w = 8;
        let mut data = blank(w, w, [0, 0, 0]);
        let mut c = Canvas::new(&mut data, w, w);
        let drawn = c.draw_annotation_aa(
            &Annotation::Text {
                x: 0,
                y: 0,
                text: "你好".into(),
                color: AnnotRgb::new(255, 255, 255),
            },
            0,
            0,
            1.0,
        );
        assert!(!drawn);
        assert!(data.as_chunks::<4>().0.iter().all(|p| p[2] == 0));
    }

    #[test]
    fn mosaic_fills_each_block_with_the_average_of_its_own_source_pixels() {
        // 源图左侧 8×8 为纯红、右侧 8×8 为纯蓝；马赛克块 8px 时每块应各自取本块均值。
        let w = 16;
        let mut src = vec![0u8; (w * w * 4) as usize];
        for y in 0..w {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let (b, g, r) = if x < 8 { (0, 0, 200) } else { (200, 0, 0) };
                src[i] = b;
                src[i + 1] = g;
                src[i + 2] = r;
                src[i + 3] = 255;
            }
        }
        let mut dst = src.clone();
        let ann = Annotation::Mosaic { x0: 0, y0: 0, x1: 16, y1: 16, block: 8 };
        let mut c = Canvas::new(&mut dst, w, w);
        c.apply_mosaic(&ann, &src, w, w, (0, 0), (0, 0));
        // 左块整块为红均值，右块整块为蓝均值，块内任意像素相同。
        assert_eq!(px(&dst, w, 0, 0), [200, 0, 0]);
        assert_eq!(px(&dst, w, 7, 7), [200, 0, 0]);
        assert_eq!(px(&dst, w, 8, 0), [0, 0, 200]);
        assert_eq!(px(&dst, w, 15, 15), [0, 0, 200]);

        // 块内混合颜色取平均：4px 块跨红蓝边界时得到 (100,0,100)。
        let mut dst2 = src.clone();
        let ann2 = Annotation::Mosaic { x0: 6, y0: 0, x1: 10, y1: 4, block: 4 };
        let mut c2 = Canvas::new(&mut dst2, w, w);
        c2.apply_mosaic(&ann2, &src, w, w, (0, 0), (0, 0));
        assert_eq!(px(&dst2, w, 6, 1), [100, 0, 100]);
        // 马赛克矩形之外保持原图。
        assert_eq!(px(&dst2, w, 5, 1), [200, 0, 0]);
        assert_eq!(px(&dst2, w, 10, 1), [0, 0, 200]);
    }

    #[test]
    fn exported_mosaic_matches_overlay_preview_at_the_same_screen_position() {
        let (w, h) = (40i32, 30i32);
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                src[i] = (x * 7 % 256) as u8;
                src[i + 1] = (y * 11 % 256) as u8;
                src[i + 2] = ((x + y) * 5 % 256) as u8;
                src[i + 3] = 255;
            }
        }
        let ann = Annotation::Mosaic { x0: 10, y0: 8, x1: 34, y1: 26, block: 5 };
        // 浮层：整屏画布，dst_origin 与 src_off 都是 (0,0)。
        let mut overlay = src.clone();
        Canvas::new(&mut overlay, w, h).apply_mosaic(&ann, &src, w, h, (0, 0), (0, 0));
        // 导出：裁出 sel=(5,5,40,30) 的局部画布，坐标平移后必须得到与浮层一致的像素。
        let sel_x = 5;
        let sel_y = 5;
        let (ew, eh) = (35i32, 25i32);
        let mut export = vec![0u8; (ew * eh * 4) as usize];
        for y in 0..eh {
            for x in 0..ew {
                let s = (((y + sel_y) * w + (x + sel_x)) * 4) as usize;
                let d = ((y * ew + x) * 4) as usize;
                export[d..d + 4].copy_from_slice(&src[s..s + 4]);
            }
        }
        Canvas::new(&mut export, ew, eh).apply_mosaic(
            &ann,
            &src,
            w,
            h,
            (-sel_x, -sel_y),
            (sel_x, sel_y),
        );
        for y in 0..eh {
            for x in 0..ew {
                let sx = x + sel_x;
                let sy = y + sel_y;
                let o = ((sy * w + sx) * 4) as usize;
                let d = ((y * ew + x) * 4) as usize;
                assert_eq!(
                    &export[d..d + 3],
                    &overlay[o..o + 3],
                    "preview/export mismatch at ({sx},{sy})"
                );
            }
        }
    }

    #[test]
    fn number_badge_fills_a_colored_disc_behind_gdi_digits() {
        let w = 40;
        let mut data = blank(w, w, [0, 0, 0]);
        let mut c = Canvas::new(&mut data, w, w);
        let drawn = c.draw_annotation_aa(
            &Annotation::Number { x: 20, y: 20, r: 10, n: 7, color: AnnotRgb::new(255, 0, 0) },
            0,
            0,
            1.0,
        );
        assert!(drawn);
        assert_eq!(px(&data, w, 20, 20), [255, 0, 0]);
        assert_eq!(px(&data, w, 2, 2), [0, 0, 0]);
    }
}
