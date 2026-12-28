//! 预乘 RGBA 颜色与常用混色运算。
//!
//! 与 `egui::Color32` 相同，字段是预乘字节（RGB ≤ A）。D2D 笔刷与渐变停靠点需要直通 alpha，
//! 因此 `to_d2d()` 负责还原为直通颜色；`to_d2d_premultiplied()` 仅用于 `Clear` 或直接写
//! 预乘位图。这样从 app 的 `glass.rs` 迁移数值时可保持逐字节一致。

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

/// 预乘 RGBA 颜色。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self { r: 0, g: 0, b: 0, a: 0 };
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255, a: 255 };
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0, a: 255 };

    /// 不透明颜色。
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    /// 直接指定预乘字节。
    pub const fn from_rgba_premultiplied(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// 非预乘 RGB + alpha 字节 → 预乘颜色（与 egui `Color32::from_rgba_unmultiplied` 同口径）。
    pub fn from_rgba_unmultiplied(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::premul(r, g, b, a)
    }

    /// 非预乘 RGB → 预乘颜色（四舍五入）。
    pub const fn premul(r: u8, g: u8, b: u8, a: u8) -> Self {
        const fn p(c: u8, a: u8) -> u8 {
            ((c as u16 * a as u16 + 127) / 255) as u8
        }
        Self { r: p(r, a), g: p(g, a), b: p(b, a), a }
    }

    pub const fn white_a(a: u8) -> Self {
        Self { r: a, g: a, b: a, a }
    }

    pub const fn black_a(a: u8) -> Self {
        Self { r: 0, g: 0, b: 0, a }
    }

    /// 还原为直通 alpha 的 RGB（a=0 时为 0）。
    pub fn straight_rgb(self) -> (u8, u8, u8) {
        if self.a == 0 {
            return (0, 0, 0);
        }
        let s = |c: u8| ((c as u32 * 255 + self.a as u32 / 2) / self.a as u32).min(255) as u8;
        (s(self.r), s(self.g), s(self.b))
    }

    /// 直通颜色 → 预乘字节。
    pub fn from_straight(rgb: (u8, u8, u8), a: u8) -> Self {
        Self::premul(rgb.0, rgb.1, rgb.2, a)
    }

    pub fn with_alpha_premul(self, a: u8) -> Self {
        if self.a == 0 || a == 0 {
            return Self::TRANSPARENT;
        }
        let k = (a as u32 * 255 + self.a as u32 / 2) / self.a as u32;
        let s = |c: u8| ((c as u32 * k) / 255).min(a as u32) as u8;
        Self { r: s(self.r), g: s(self.g), b: s(self.b), a }
    }

    /// D2D 笔刷/渐变停靠点用：直通 alpha。
    pub fn to_d2d(self) -> D2D1_COLOR_F {
        if self.a == 0 {
            return D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        }
        let (r, g, b) = self.straight_rgb();
        D2D1_COLOR_F {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a: self.a as f32 / 255.0,
        }
    }

    /// D2D `Clear` 与预乘位图直接写入用：预乘浮点。
    pub fn to_d2d_premultiplied(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r as f32 / 255.0,
            g: self.g as f32 / 255.0,
            b: self.b as f32 / 255.0,
            a: self.a as f32 / 255.0,
        }
    }

    /// 输出直通 RGBA 字节（PNG 用）。
    pub fn to_rgba8(self) -> [u8; 4] {
        let (r, g, b) = self.straight_rgb();
        [r, g, b, self.a]
    }

    pub fn opacity(self, k: f32) -> Self {
        self.scale_alpha(k)
    }

    /// 线性插值（预乘空间）。
    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        Self::from_rgba_premultiplied(l(a.r, b.r), l(a.g, b.g), l(a.b, b.b), l(a.a, b.a))
    }

    /// 向同透明度白色提亮（预乘空间）。
    pub fn lighten(self, amount: f32) -> Self {
        let a = self.a as f32;
        let l = |v: u8| (v as f32 + (a - v as f32) * amount.clamp(0.0, 1.0)).clamp(0.0, 255.0).round() as u8;
        Self::from_rgba_premultiplied(l(self.r), l(self.g), l(self.b), self.a)
    }

    /// 压暗（降低 RGB，保持不透明度）。
    pub fn darken(self, amount: f32) -> Self {
        let k = 1.0 - amount.clamp(0.0, 1.0);
        let l = |v: u8| (v as f32 * k).round() as u8;
        Self::from_rgba_premultiplied(l(self.r), l(self.g), l(self.b), self.a)
    }

    /// 按比例缩放 alpha（不超过 255，与 app 的 `scale_alpha` 一致）。
    pub fn scale_alpha(self, factor: f32) -> Self {
        if self.a == 0 || factor <= 0.0 {
            return Self::TRANSPARENT;
        }
        let k = factor.min(255.0 / self.a as f32);
        let l = |v: u8| (v as f32 * k).min(255.0).round() as u8;
        Self::from_rgba_premultiplied(l(self.r), l(self.g), l(self.b), self.a)
    }
}

pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    Color::lerp(a, b, t)
}

pub fn premul(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::premul(r, g, b, a)
}

pub fn white_a(a: u8) -> Color {
    Color::white_a(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_round_trip_preserves_straight_color() {
        let c = Color::premul(200, 100, 50, 128);
        assert_eq!(c, Color { r: 100, g: 50, b: 25, a: 128 });
        let (r, g, b) = c.straight_rgb();
        assert!((r as i32 - 200).abs() <= 1);
        assert!((g as i32 - 100).abs() <= 1);
        assert!((b as i32 - 50).abs() <= 1);
    }

    #[test]
    fn d2d_brush_color_is_straight_alpha_but_clear_color_is_premultiplied() {
        let c = Color::from_rgba_premultiplied(128, 0, 0, 128);
        let brush = c.to_d2d();
        assert!((brush.r - 1.0).abs() < 0.02, "straight red should be ~1.0, got {}", brush.r);
        assert!((brush.a - 0.502).abs() < 0.01);
        let clear = c.to_d2d_premultiplied();
        assert!((clear.r - 0.502).abs() < 0.01);
    }

    #[test]
    fn scale_alpha_adjusts_rgb_brightness_without_exceeding_alpha() {
        // 与 app `glass::scale_alpha` 同口径：按系数缩放 RGB，钳制到不超过现有 alpha。
        let c = Color::from_rgba_premultiplied(100, 50, 20, 100);
        let brightened = c.scale_alpha(2.0);
        assert_eq!(brightened.a, 100);
        assert_eq!(brightened, Color::from_rgba_premultiplied(200, 100, 40, 100));
        let faded = c.scale_alpha(0.5);
        assert_eq!(faded.a, 100);
        assert_eq!(faded, Color::from_rgba_premultiplied(50, 25, 10, 100));
        assert!(faded.r <= faded.a && faded.g <= faded.a && faded.b <= faded.a);
        assert_eq!(Color::TRANSPARENT.scale_alpha(10.0), Color::TRANSPARENT);
        assert_eq!(Color::WHITE.scale_alpha(0.0), Color::TRANSPARENT);
    }

    #[test]
    fn lighten_and_darken_keep_glass_premultiplied_invariants() {
        let c = Color::premul(40, 60, 90, 120);
        let l = c.lighten(0.25);
        let d = c.darken(0.3);
        assert!(l.r >= c.r && l.r <= c.a);
        assert!(d.r <= c.r);
        assert_eq!(l.a, c.a);
        assert_eq!(d.a, c.a);
    }

    #[test]
    fn lerp_midpoint_matches_rounded_average() {
        let a = Color::from_rgb(0, 100, 200);
        let b = Color::from_rgb(255, 200, 0);
        let m = Color::lerp(a, b, 0.5);
        assert_eq!(m, Color::from_rgb(128, 150, 100));
    }
}
