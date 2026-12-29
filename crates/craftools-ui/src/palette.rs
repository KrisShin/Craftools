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
    /// 强调渐变末端色（珊瑚橙 → 琥珀金）。
    pub accent2: Color,
    pub accent_soft: Color,
    pub accent_text: Color,
    /// 柔和选中态（淡色玻璃底板）上的文字色：深色主题用浅色字，浅色主题用深墨色字。
    pub selection_text: Color,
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
    /// 背景模糊偏好（0–100，默认 60；最底层实时背景模糊层的显影强度）
    pub glass_blur: u8,
    pub glass: GlassSystem,
}

impl Palette {
    pub fn dark() -> Self {
        // Ember · 余烬玻璃：紫黑曜石底板 + 珊瑚橙 → 琥珀金渐变强调色。
        let accent = Color::from_rgb(255, 112, 80);
        let accent2 = Color::from_rgb(255, 186, 80);
        let glass = GlassSystem::dark(true).with_accent(accent, accent2, true);
        Self {
            bg: Color::from_rgb(18, 16, 24),
            surface: Color::from_rgb(28, 24, 36),
            surface_alt: Color::from_rgb(40, 34, 50),
            surface_hover: Color::from_rgb(54, 46, 64),
            border: Color::from_rgb(68, 58, 80),
            border_strong: Color::from_rgb(104, 88, 118),
            text: Color::from_rgb(255, 247, 238),
            text_secondary: Color::from_rgb(216, 202, 192),
            text_muted: Color::from_rgb(156, 140, 142),
            accent,
            accent2,
            accent_soft: Color::from_rgb(74, 38, 30),
            accent_text: Color::from_rgb(30, 18, 12),
            selection_text: Color::from_rgb(255, 247, 238),
            success: Color::from_rgb(94, 226, 160),
            success_soft: Color::from_rgb(22, 60, 46),
            warning: Color::from_rgb(255, 200, 87),
            warning_soft: Color::from_rgb(72, 52, 18),
            danger: Color::from_rgb(255, 106, 128),
            danger_soft: Color::from_rgb(78, 26, 40),
            icon_folder: Color::from_rgb(255, 186, 80),
            icon_image: Color::from_rgb(255, 130, 160),
            icon_video: Color::from_rgb(167, 139, 250),
            icon_code: Color::from_rgb(255, 150, 105),
            icon_doc: Color::from_rgb(255, 206, 120),
            icon_archive: Color::from_rgb(255, 146, 86),
            icon_app: Color::from_rgb(255, 112, 80),
            icon_file: Color::from_rgb(156, 140, 142),
            glass_bg: glass.window.top,
            glass_card: glass.panel.top,
            glass_edge: premul(255, 214, 190, 70),
            glass_rim: glass.window.rim_a,
            glass_specular: glass.window.specular,
            glass_popup: premul(34, 28, 42, 244),
            liquid: true,
            glass_opacity: 50,
            glass_blur: 60,
            glass,
        }
    }

    pub fn light() -> Self {
        // 浅色 Ember 用暖象牙白层次，共享同一套珊瑚橙 → 琥珀金强调色。
        let accent = Color::from_rgb(255, 112, 80);
        let accent2 = Color::from_rgb(255, 186, 80);
        let glass = GlassSystem::light(true).with_accent(accent, accent2, false);
        Self {
            bg: Color::from_rgb(250, 246, 240),
            surface: Color::WHITE,
            surface_alt: Color::from_rgb(244, 238, 231),
            surface_hover: Color::from_rgb(237, 228, 220),
            border: Color::from_rgb(228, 216, 205),
            border_strong: Color::from_rgb(196, 176, 160),
            text: Color::from_rgb(38, 24, 18),
            text_secondary: Color::from_rgb(100, 78, 66),
            text_muted: Color::from_rgb(150, 128, 114),
            accent,
            accent2,
            accent_soft: Color::from_rgb(255, 231, 220),
            accent_text: Color::from_rgb(30, 18, 12),
            selection_text: Color::from_rgb(32, 18, 12),
            success: Color::from_rgb(5, 150, 105),
            success_soft: Color::from_rgb(219, 251, 236),
            warning: Color::from_rgb(217, 119, 6),
            warning_soft: Color::from_rgb(255, 243, 214),
            danger: Color::from_rgb(225, 29, 72),
            danger_soft: Color::from_rgb(255, 228, 236),
            icon_folder: Color::from_rgb(217, 119, 6),
            icon_image: Color::from_rgb(219, 39, 119),
            icon_video: Color::from_rgb(124, 92, 240),
            icon_code: Color::from_rgb(234, 88, 12),
            icon_doc: Color::from_rgb(202, 138, 4),
            icon_archive: Color::from_rgb(234, 88, 12),
            icon_app: Color::from_rgb(234, 88, 12),
            icon_file: Color::from_rgb(150, 128, 114),
            glass_bg: glass.window.top,
            glass_card: glass.panel.top,
            glass_edge: premul(235, 205, 180, 96),
            glass_rim: glass.window.rim_a,
            glass_specular: glass.window.specular,
            glass_popup: premul(255, 250, 244, 250),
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
        self.selection_text = if dark { Color::from_rgb(255, 247, 238) } else { Color::from_rgb(32, 18, 12) };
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
            Color::from_rgb(68, 58, 80)
        } else {
            Color::from_rgb(228, 216, 205)
        };
        self.glass_rim = self.glass.window.rim_a;
        self.glass_specular = self.glass.window.specular;
        self.glass_popup = if liquid {
            if dark {
                premul(34, 28, 42, 244)
            } else {
                premul(255, 250, 244, 250)
            }
        } else if dark {
            Color::from_rgba_premultiplied(32, 27, 40, 250)
        } else {
            Color::from_rgba_premultiplied(252, 247, 240, 250)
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

    /// 记录背景模糊偏好（0–100）。真正的模糊由窗口最底层 WinRT HostBackdrop 图层
    /// 按 [`backdrop_layer_opacity`] 调整视觉不透明度呈现，不再在 D2D 材质上叠加白色磨砂层
    /// （那只会发白而不会模糊被遮挡内容）。
    pub fn with_glass_blur(mut self, blur: u8) -> Self {
        self.glass_blur = blur.min(100);
        self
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

/// 背景不透明度与模糊偏好 -> 最底层 HostBackdrop 模糊层 SpriteVisual 的视觉不透明度。
/// Windows HostBackdropBrush 只提供固定半径模糊，无法直接调节模糊半径；这里让模糊层
/// 从全透明逐渐显影到完整模糊背景：0% 为原低不透明度着色玻璃（清晰但有色），1% 仅
/// 轻微叠加（不再出现透明到不透明断崖），60% 已明显模糊，100% 达到完整模糊；同时乘以
/// 不透明度缩放系数，让两个滑块共同作用于同一底层背景层，而不是在 D2D 材质上叠白雾。
pub fn backdrop_layer_opacity(opacity: u8, blur: u8) -> f32 {
    let t = blur.min(100) as f32 / 100.0;
    if t <= 0.0 {
        return 0.0;
    }
    let reveal = 1.0 - (1.0 - t).powi(2);
    let gate = glass_opacity_factor(opacity).clamp(0.0, 1.0);
    (reveal * gate).clamp(0.0, 1.0)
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
        assert_eq!(denser.glass.window.top.a, base.glass.window.top.a, "默认不透明度已是纯色不透明，再调高保持不透明");
        assert!(denser.glass.panel.top.a > base.glass.panel.top.a);
        // 控件与强调色不随背景不透明度缩放，保证按钮与文字仍可读。
        assert_eq!(denser.glass.accent.top, base.glass.accent.top);
        assert_eq!(lighter.glass.control.top, base.glass.control.top);
        let light = Palette::light().with_glass_tuning(80);
        assert!(light.glass.panel.top.a > Palette::light().glass.panel.top.a);
        assert_eq!(light.glass_opacity, 80);
    }

    #[test]
    fn backdrop_blur_layer_reveals_real_blur_gradually_without_opacity_cliff() {
        assert_eq!(backdrop_layer_opacity(50, 0), 0.0, "0% 不启用底层模糊");
        let one = backdrop_layer_opacity(50, 1);
        assert!(one > 0.0 && one < 0.05, "1% 只能轻微显影模糊层：{one}");
        let mut prev = one;
        for b in 2u8..=100 {
            let v = backdrop_layer_opacity(50, b);
            assert!(v >= prev, "blur {b} should not drop layer opacity: {v} < {prev}");
            prev = v;
        }
        let mid = backdrop_layer_opacity(50, 60);
        let full = backdrop_layer_opacity(50, 100);
        assert!((0.75..=0.9).contains(&mid), "60% 应明显显影模糊层：{mid}");
        assert!((full - 1.0).abs() < f32::EPSILON, "100% 应完全显示模糊层：{full}");
        // 不透明度同样控制底层背景层：0% 几乎不显影，50% 完整，100% 不继续放大。
        assert!(backdrop_layer_opacity(0, 60) < mid * 0.25);
        assert_eq!(backdrop_layer_opacity(100, 60), mid);
        // 模糊不再通过给 D2D 玻璃叠白雾实现：不同 blur 下底色不应被抬高。
        for base in [Palette::dark(), Palette::light()] {
            let zero = base.glass.window.top;
            let full_palette = base.clone().with_glass_blur(100);
            assert_eq!(full_palette.glass.window.top, zero);
            assert_eq!(full_palette.glass_blur, 100);
            assert_eq!(base.glass_blur, 60);
        }
    }
    #[test]
    fn dark_and_light_palettes_expose_matching_glass_fields() {
        let d = Palette::dark();
        assert!(d.is_dark());
        assert_eq!(d.text, Color::from_rgb(255, 247, 238));
        assert_eq!(d.glass_bg, d.glass.window.top);
        assert_eq!(d.glass.accent.top, premul(255, 112, 80, 236));
        assert_eq!(d.accent_text, Color::from_rgb(30, 18, 12), "明亮珊瑚橙上的文字应使用暖黑墨色");
        assert_eq!(d.selection_text, Color::from_rgb(255, 247, 238), "深色主题柔和选中态应使用浅色文字");
        let l = Palette::light();
        assert!(!l.is_dark());
        assert_eq!(l.bg, Color::from_rgb(250, 246, 240));
        assert_eq!(l.selection_text, Color::from_rgb(32, 18, 12), "浅色主题柔和选中态应使用深墨色文字");
        assert_eq!(l.material(Material::Window).top, l.glass_bg);
    }

    #[test]
    fn toggling_liquid_off_rebuilds_frosted_materials_and_solid_edges() {
        let d = Palette::dark().with_liquid(false);
        assert!(!d.liquid);
        assert!(!d.glass.window.glass);
        assert_eq!(d.glass_edge, Color::from_rgb(68, 58, 80));
        assert_eq!(d.glass_popup, Color::from_rgba_premultiplied(32, 27, 40, 250));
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
        assert_eq!(dark.glass.control_active.top, premul(d1[0], d1[1], d1[2], 78));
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
