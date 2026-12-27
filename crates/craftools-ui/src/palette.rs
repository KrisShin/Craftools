//! 深色/浅色调色板与主题模式（与 app `theme.rs::Palette` 同值移植）。

use craftools_icons::Icon;

use crate::color::{premul, Color};
use crate::material::{GlassSystem, Material, MaterialSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    /// 与现有 app 配置字符串兼容的大小写不敏感解析（未知值回退深色）。
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Dark => Icon::Moon,
            Self::Light => Icon::Sun,
        }
    }
}

/// 主题调色板；`glass` 为统一的 Liquid Glass 材质系统。
#[derive(Clone, Debug)]
pub struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub surface_alt: Color,
    #[allow(dead_code)]
    pub surface_hover: Color,
    #[allow(dead_code)]
    pub border: Color,
    #[allow(dead_code)]
    pub border_strong: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub accent: Color,
    /// 强调渐变末端色（品牌蓝 → 青紫）。
    pub accent2: Color,
    pub accent_soft: Color,
    pub accent_text: Color,
    pub success: Color,
    pub success_soft: Color,
    pub warning: Color,
    pub warning_soft: Color,
    pub danger: Color,
    pub danger_soft: Color,
    pub icon_folder: Color,
    pub icon_image: Color,
    pub icon_video: Color,
    pub icon_code: Color,
    pub icon_doc: Color,
    pub icon_archive: Color,
    pub icon_app: Color,
    pub icon_file: Color,
    /// 主窗口玻璃底色（预乘 RGBA）
    pub glass_bg: Color,
    /// 卡片/面板玻璃底色（预乘 RGBA）
    pub glass_card: Color,
    /// 卡片与面板的微亮边缘描边
    pub glass_edge: Color,
    /// 玻璃外缘高光
    pub glass_rim: Color,
    /// 液态玻璃镜面高光色
    pub glass_specular: Color,
    /// 弹出层（下拉/提示）底色
    pub glass_popup: Color,
    pub liquid: bool,
    /// 背景不透明度偏好（0–100，50 为默认基准）
    pub glass_opacity: u8,
    /// 背景模糊偏好（0–100，默认 60；叠加在系统背景模糊之上的磨砂层强度）
    pub glass_blur: u8,
    pub glass: GlassSystem,
}

impl Palette {
    pub fn dark() -> Self {
        let accent = Color::from_rgb(92, 136, 255);
        let accent2 = Color::from_rgb(74, 154, 255);
        let glass = GlassSystem::dark(true).with_accent(accent, accent2, true);
        Self {
            bg: Color::from_rgb(12, 17, 29),
            surface: Color::from_rgb(20, 27, 44),
            surface_alt: Color::from_rgb(27, 36, 57),
            surface_hover: Color::from_rgb(36, 48, 74),
            border: Color::from_rgb(40, 53, 78),
            border_strong: Color::from_rgb(64, 84, 122),
            text: Color::from_rgb(238, 244, 255),
            text_secondary: Color::from_rgb(174, 189, 214),
            text_muted: Color::from_rgb(122, 139, 168),
            accent,
            accent2,
            accent_soft: Color::from_rgb(35, 54, 98),
            accent_text: Color::WHITE,
            success: Color::from_rgb(52, 199, 123),
            success_soft: Color::from_rgb(27, 66, 51),
            warning: Color::from_rgb(246, 179, 82),
            warning_soft: Color::from_rgb(78, 57, 30),
            danger: Color::from_rgb(244, 100, 105),
            danger_soft: Color::from_rgb(79, 38, 44),
            icon_folder: Color::from_rgb(250, 190, 88),
            icon_image: Color::from_rgb(96, 200, 190),
            icon_video: Color::from_rgb(192, 132, 252),
            icon_code: Color::from_rgb(112, 168, 255),
            icon_doc: Color::from_rgb(130, 180, 240),
            icon_archive: Color::from_rgb(232, 152, 118),
            icon_app: Color::from_rgb(122, 205, 140),
            icon_file: Color::from_rgb(150, 166, 192),
            glass_bg: glass.window.top,
            glass_card: glass.panel.top,
            glass_edge: premul(150, 180, 230, 90),
            glass_rim: glass.window.rim_a,
            glass_specular: glass.window.specular,
            glass_popup: premul(20, 27, 44, 236),
            liquid: true,
            glass_opacity: 50,
            glass_blur: 60,
            glass,
        }
    }

    pub fn light() -> Self {
        let accent = Color::from_rgb(48, 100, 242);
        let accent2 = Color::from_rgb(60, 140, 250);
        let glass = GlassSystem::light(true).with_accent(accent, accent2, false);
        Self {
            bg: Color::from_rgb(241, 245, 252),
            surface: Color::WHITE,
            surface_alt: Color::from_rgb(247, 250, 255),
            surface_hover: Color::from_rgb(232, 240, 253),
            border: Color::from_rgb(218, 227, 242),
            border_strong: Color::from_rgb(185, 200, 224),
            text: Color::from_rgb(26, 36, 56),
            text_secondary: Color::from_rgb(82, 98, 126),
            text_muted: Color::from_rgb(126, 142, 168),
            accent,
            accent2,
            accent_soft: Color::from_rgb(224, 234, 255),
            accent_text: Color::WHITE,
            success: Color::from_rgb(22, 163, 96),
            success_soft: Color::from_rgb(222, 246, 233),
            warning: Color::from_rgb(202, 130, 22),
            warning_soft: Color::from_rgb(254, 243, 222),
            danger: Color::from_rgb(220, 62, 72),
            danger_soft: Color::from_rgb(254, 232, 234),
            icon_folder: Color::from_rgb(224, 152, 36),
            icon_image: Color::from_rgb(20, 158, 148),
            icon_video: Color::from_rgb(147, 82, 220),
            icon_code: Color::from_rgb(45, 108, 223),
            icon_doc: Color::from_rgb(74, 124, 190),
            icon_archive: Color::from_rgb(205, 113, 72),
            icon_app: Color::from_rgb(34, 150, 78),
            icon_file: Color::from_rgb(120, 136, 162),
            glass_bg: glass.window.top,
            glass_card: glass.panel.top,
            glass_edge: premul(170, 190, 225, 120),
            glass_rim: glass.window.rim_a,
            glass_specular: glass.window.specular,
            glass_popup: premul(247, 249, 253, 248),
            liquid: true,
            glass_opacity: 50,
            glass_blur: 60,
            glass,
        }
    }

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    /// 按主题模式与可选系统强调色构建调色板；强调色缺失时沿用品牌蓝。
    pub fn for_mode_with_accent(mode: ThemeMode, accent: Option<[u8; 3]>) -> Self {
        let palette = Self::for_mode(mode);
        match accent {
            Some(rgb) => palette.with_accent_rgb(rgb),
            None => palette,
        }
    }

    /// 用 Windows 系统强调色覆盖主强调色、渐变末端色、柔和底色与文字对比色。
    pub fn with_accent_rgb(mut self, rgb: [u8; 3]) -> Self {
        let dark = self.is_dark();
        let (a1, a2) = derive_system_accent(rgb, dark);
        self.accent = Color::from_rgb(a1[0], a1[1], a1[2]);
        self.accent2 = Color::from_rgb(a2[0], a2[1], a2[2]);
        self.accent_text = accent_text_for(a1);
        let bg = [self.bg.r, self.bg.g, self.bg.b];
        let soft = mix_rgb(bg, a1, if dark { 0.28 } else { 0.18 });
        self.accent_soft = Color::from_rgb(soft[0], soft[1], soft[2]);
        // 重新生成玻璃材质，让主按钮与选中态同步换成系统强调色。
        let liquid = self.liquid;
        self.with_liquid(liquid)
    }

    /// 切换液态玻璃 / 普通毛玻璃，并同步旧字段（对应 app `Palette::with_liquid`）。
    pub fn with_liquid(mut self, liquid: bool) -> Self {
        let dark = self.is_dark();
        self.liquid = liquid;
        self.glass = if dark {
            GlassSystem::dark(liquid).with_accent(self.accent, self.accent2, true)
        } else {
            GlassSystem::light(liquid).with_accent(self.accent, self.accent2, false)
        };
        self.glass_bg = self.glass.window.top;
        self.glass_card = self.glass.panel.top;
        self.glass_edge = if liquid {
            self.glass.panel.rim_b
        } else if dark {
            Color::from_rgb(40, 53, 78)
        } else {
            Color::from_rgb(218, 227, 242)
        };
        self.glass_rim = self.glass.window.rim_a;
        self.glass_specular = self.glass.window.specular;
        self.glass_popup = if liquid {
            if dark {
                premul(20, 27, 44, 244)
            } else {
                premul(247, 249, 253, 248)
            }
        } else if dark {
            Color::from_rgba_premultiplied(18, 25, 42, 250)
        } else {
            Color::from_rgba_premultiplied(240, 243, 248, 250)
        };
        self
    }

    /// 按偏好缩放背景材质（window/panel/floating/recessed）的预乘 alpha：
    /// 50 为默认基准（完全保持现有材质），0 最通透，100 接近不透明。
    /// 只调整背景底板，不改变强调色、按钮与文字颜色；需在 with_liquid/with_accent 之后调用。
    pub fn with_glass_tuning(mut self, opacity: u8) -> Self {
        let opacity = opacity.min(100);
        self.glass_opacity = opacity;
        let factor = glass_opacity_factor(opacity);
        // 与 Color::scale_alpha 不同，这里允许 alpha 向上缩放（直到 255），
        // 并保持预乘分量不超过新 alpha，确保高不透明度偏好能真正变实。
        let rescale = |c: crate::color::Color, factor: f32| -> crate::color::Color {
            if c.a == 0 || factor <= 0.0 {
                return crate::color::Color::TRANSPARENT;
            }
            let new_a = (c.a as f32 * factor).round().clamp(0.0, 255.0) as u8;
            if new_a == c.a {
                return c;
            }
            let k = new_a as f32 / c.a as f32;
            let comp = |v: u8| (v as f32 * k).round().clamp(0.0, new_a as f32) as u8;
            crate::color::Color::from_rgba_premultiplied(comp(c.r), comp(c.g), comp(c.b), new_a)
        };
        let scale = |spec: &mut crate::material::MaterialSpec, factor: f32| {
            spec.top = rescale(spec.top, factor);
            spec.bottom = rescale(spec.bottom, factor);
            let detail = factor.clamp(0.5, 1.25);
            spec.specular = rescale(spec.specular, detail);
            spec.inner_glow = rescale(spec.inner_glow, detail);
            spec.rim_a = rescale(spec.rim_a, factor.clamp(0.35, 1.15));
            spec.rim_b = rescale(spec.rim_b, factor.clamp(0.35, 1.15));
        };
        scale(&mut self.glass.window, factor);
        scale(&mut self.glass.panel, factor);
        scale(&mut self.glass.floating, factor);
        scale(&mut self.glass.recessed, factor);
        self.glass_bg = self.glass.window.top;
        self.glass_card = self.glass.panel.top;
        self.glass_rim = self.glass.window.rim_a;
        self.glass_specular = self.glass.window.specular;
        self
    }

    /// 当前偏好的背景不透明度缩放系数（供自绘弹窗等复用）。
    pub fn glass_opacity_factor(&self) -> f32 {
        glass_opacity_factor(self.glass_opacity)
    }

    /// 按背景模糊偏好（0–100）在背景材质上叠加逐级增强的冷色磨砂薄雾。
    /// Windows DWM 只提供固定强度的 Acrylic 模糊，无法连续改变模糊半径；
    /// 因此 1–100 统一开启原生模糊，并由这里的磨砂层按百分比连续调整观感，
    /// 避免滑块只在某一档位跳变。只改背景材质，不缩放按钮与文字。
    pub fn with_glass_blur(mut self, blur: u8) -> Self {
        self.glass_blur = blur.min(100);
        let veil = glass_blur_veil(self.glass_blur, self.is_dark());
        apply_blur_veil_spec(&mut self.glass.window, veil);
        apply_blur_veil_spec(&mut self.glass.panel, veil);
        apply_blur_veil_spec(&mut self.glass.floating, veil);
        apply_blur_veil_spec(&mut self.glass.recessed, veil);
        self.glass_bg = self.glass.window.top;
        self.glass_card = self.glass.panel.top;
        self.glass_rim = self.glass.window.rim_a;
        self.glass_specular = self.glass.window.specular;
        self
    }

    /// 把当前 `glass_blur` 对应的磨砂薄雾叠加到单个材质（自绘模态窗等复用）。
    pub fn apply_blur_veil(&self, spec: &mut MaterialSpec) {
        apply_blur_veil_spec(spec, glass_blur_veil(self.glass_blur, self.is_dark()));
    }

    /// 当前背景模糊偏好（0–100）。
    pub fn glass_blur(&self) -> u8 {
        self.glass_blur
    }

    pub fn is_dark(&self) -> bool {
        let c = self.bg;
        (c.r as u32 + c.g as u32 + c.b as u32) / 3 < 128
    }

    pub fn material(&self, m: Material) -> &MaterialSpec {
        self.glass.get(m)
    }
}

fn channel_luma(rgb: [u8; 3]) -> f32 {
    0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2])]
}

fn relative_luminance(rgb: [u8; 3]) -> f32 {
    let lin = |v: u8| {
        let c = v as f32 / 255.0;
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

fn accent_text_for(rgb: [u8; 3]) -> Color {
    let l = relative_luminance(rgb);
    let on_white = 1.05 / (l + 0.05);
    let dark = [20u8, 26, 38];
    let on_dark = (l + 0.05) / (relative_luminance(dark) + 0.05);
    if on_white >= on_dark {
        Color::WHITE
    } else {
        Color::from_rgb(dark[0], dark[1], dark[2])
    }
}

fn adjust_channel_luma(rgb: [u8; 3], target: f32) -> [u8; 3] {
    let l = channel_luma(rgb);
    if (l - target).abs() < 0.5 {
        return rgb;
    }
    if l < target {
        let t = ((target - l) / (255.0 - l).max(1.0)).clamp(0.0, 1.0);
        mix_rgb(rgb, [255, 255, 255], t)
    } else {
        let t = ((l - target) / l.max(1.0)).clamp(0.0, 1.0);
        mix_rgb(rgb, [0, 0, 0], t)
    }
}

fn rgb_to_hsl(rgb: [u8; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(f32::EPSILON);
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0) * 60.0
    } else if max == g {
        ((b - r) / d + 2.0) * 60.0
    } else {
        ((r - g) / d + 4.0) * 60.0
    };
    (h, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    [
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn shift_hue(rgb: [u8; 3], degrees: f32) -> [u8; 3] {
    let (h, s, l) = rgb_to_hsl(rgb);
    hsl_to_rgb(h + degrees, s, l)
}

/// 把系统强调色约束到当前主题可读且适合白色文字的亮度范围，并派生略偏色的渐变末端色。
/// 深色主题下限 96、浅色主题 72–176 为按 Windows 默认蓝 (#0078D4, sRGB luma≈95) 标定的经验值：
/// 过暗在深色背景上看不清，过亮则白字对比度不足（此时 `accent_text_for` 会自动改用深色字）。
pub fn derive_system_accent(rgb: [u8; 3], dark: bool) -> ([u8; 3], [u8; 3]) {
    let luma = channel_luma(rgb);
    let target = if dark { luma.clamp(96.0, 225.0) } else { luma.clamp(72.0, 176.0) };
    let accent = adjust_channel_luma(rgb, target);
    let accent2 = shift_hue(accent, 16.0);
    (accent, accent2)
}

/// 背景不透明度偏好 -> 玻璃底板 alpha 缩放：50 = 1.0（保持当前材质），0 = 0.15，100 = 3.2。
pub fn glass_opacity_factor(opacity: u8) -> f32 {
    let o = opacity.min(100) as f32;
    if o <= 50.0 {
        0.15 + (o / 50.0) * 0.85
    } else {
        1.0 + ((o - 50.0) / 50.0) * 2.2
    }
}

/// 背景模糊偏好 -> 叠加在系统模糊上的磨砂薄雾色（预乘 RGBA）。
/// 0 不叠加；1–100 线性增强（深色冷灰蓝、浅色白雾），每 1% 都产生可区分的 alpha 变化。
fn apply_blur_veil_spec(spec: &mut MaterialSpec, veil: Color) {
    if veil.a == 0 {
        return;
    }
    spec.top = over_premul(spec.top, veil);
    spec.bottom = over_premul(spec.bottom, veil);
}

pub fn glass_blur_veil(blur: u8, dark: bool) -> Color {
    let t = blur.min(100) as f32 / 100.0;
    if t <= 0.0 {
        return Color::TRANSPARENT;
    }
    let (r, g, b, max_a) = if dark {
        (138, 157, 190, 32.0)
    } else {
        (255, 255, 255, 48.0)
    };
    let a = (t * max_a).round().clamp(0.0, 255.0) as u8;
    if a == 0 {
        return Color::TRANSPARENT;
    }
    Color::premul(r, g, b, a)
}

/// 预乘颜色叠加：把 `src` 覆盖在 `dst` 之上，保持各分量不超过 alpha。
fn over_premul(dst: Color, src: Color) -> Color {
    if src.a == 0 {
        return dst;
    }
    let inv = 1.0 - src.a as f32 / 255.0;
    let mix = |s: u8, d: u8| -> u8 {
        (s as f32 + d as f32 * inv).round().clamp(0.0, 255.0) as u8
    };
    let a = mix(src.a, dst.a);
    let r = mix(src.r, dst.r).min(a);
    let g = mix(src.g, dst.g).min(a);
    let b = mix(src.b, dst.b).min(a);
    Color::from_rgba_premultiplied(r, g, b, a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glass_opacity_tuning_scales_background_materials_around_default() {
        let base = Palette::dark();
        let lighter = Palette::dark().with_glass_tuning(25);
        let denser = Palette::dark().with_glass_tuning(80);
        assert_eq!(Palette::dark().with_glass_tuning(50).glass_bg, base.glass_bg);
        assert!(lighter.glass.window.top.a < base.glass.window.top.a);
        assert!(denser.glass.window.top.a > base.glass.window.top.a);
        assert!(denser.glass.panel.top.a > base.glass.panel.top.a);
        // 控件与强调色不随背景不透明度缩放，保证按钮与文字仍可读。
        assert_eq!(denser.glass.accent.top, base.glass.accent.top);
        assert_eq!(lighter.glass.control.top, base.glass.control.top);
        let light = Palette::light().with_glass_tuning(80);
        assert!(light.glass.panel.top.a > Palette::light().glass.panel.top.a);
        assert_eq!(light.glass_opacity, 80);
    }

    #[test]
    fn glass_blur_tuning_produces_continuous_frost_change_for_both_themes() {
        for base in [Palette::dark(), Palette::light()] {
            let mut prev_a = base.glass.window.top.a;
            assert_eq!(base.clone().with_glass_blur(0).glass.window.top.a, prev_a);
            for b in [10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
                let p = base.clone().with_glass_blur(b);
                let a = p.glass.window.top.a;
                assert!(a > prev_a, "blur {b} should raise frost alpha: {a} <= {prev_a}");
                assert!(p.glass.panel.top.a > base.glass.panel.top.a);
                assert_eq!(p.glass.accent.top, base.glass.accent.top);
                assert_eq!(p.glass.control.top, base.glass.control.top);
                prev_a = a;
            }
        }
    }

    #[test]
    fn dark_and_light_palettes_expose_matching_glass_fields() {
        let d = Palette::dark();
        assert!(d.is_dark());
        assert_eq!(d.text, Color::from_rgb(238, 244, 255));
        assert_eq!(d.glass_bg, d.glass.window.top);
        assert_eq!(d.glass.accent.top, premul(92, 136, 255, 236));
        let l = Palette::light();
        assert!(!l.is_dark());
        assert_eq!(l.bg, Color::from_rgb(241, 245, 252));
        assert_eq!(l.material(Material::Window).top, l.glass_bg);
    }

    #[test]
    fn toggling_liquid_off_rebuilds_frosted_materials_and_solid_edges() {
        let d = Palette::dark().with_liquid(false);
        assert!(!d.liquid);
        assert!(!d.glass.window.glass);
        assert_eq!(d.glass_edge, Color::from_rgb(40, 53, 78));
        assert_eq!(d.glass_popup, Color::from_rgba_premultiplied(18, 25, 42, 250));
        let back = d.with_liquid(true);
        assert!(back.glass.window.glass);
    }

    #[test]
    fn theme_mode_round_trips_strings_and_toggles() {
        assert_eq!(ThemeMode::from_str("light"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_str("DARK"), ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.toggle(), ThemeMode::Light);
        assert_eq!(ThemeMode::Light.as_str(), "light");
    }

    #[test]
    fn system_accent_replaces_brand_gradient_and_selected_controls() {
        let light = Palette::for_mode_with_accent(ThemeMode::Light, Some([0, 120, 212]));
        assert_eq!(light.accent, Color::from_rgb(0, 120, 212));
        assert_ne!(light.accent2, light.accent, "渐变末端色应由强调色派生而不是保持品牌蓝");
        assert_ne!(light.glass.control_active.top, Palette::light().glass.control_active.top);
        assert_eq!(light.glass.accent.top, premul(0, 120, 212, 236));
        let dark = Palette::for_mode_with_accent(ThemeMode::Dark, Some([0, 120, 212]));
        let (d1, _) = derive_system_accent([0, 120, 212], true);
        assert_eq!(dark.glass.accent.top, premul(d1[0], d1[1], d1[2], 236));
        assert_eq!(dark.glass.control_active.top, premul(d1[0], d1[1], d1[2], 118));
    }

    #[test]
    fn accent_missing_keeps_brand_palette_and_bright_accent_switches_to_dark_text() {
        assert_eq!(
            Palette::for_mode_with_accent(ThemeMode::Dark, None).accent,
            Palette::dark().accent
        );
        let yellow = Palette::for_mode_with_accent(ThemeMode::Light, Some([255, 255, 0]));
        assert_eq!(yellow.accent_text, Color::from_rgb(20, 26, 38), "亮黄强调色上的文字应改用深色保证对比度");
        let dark_blue = Palette::for_mode_with_accent(ThemeMode::Dark, Some([0, 0, 80]));
        assert!(channel_luma([dark_blue.accent.r, dark_blue.accent.g, dark_blue.accent.b]) >= 95.5);
    }
}
