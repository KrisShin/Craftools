//! 截图浮层自绘控件渲染：在 32bpp BGRA 的 DIB 缓冲上做带抗锯齿的圆角矩形、描边与渐变混合。
//!
//! GDI 的 `RoundRect` 没有抗锯齿，且无法表达玻璃底色/渐变；这里基于圆角矩形 SDF 计算
//! 像素覆盖率后直接混合到截图缓冲，让截图浮层工具条与主界面的圆角玻璃风格保持一致。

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
}
