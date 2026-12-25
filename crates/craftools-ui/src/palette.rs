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
            glass,
        }
    }

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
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

    pub fn is_dark(&self) -> bool {
        let c = self.bg;
        (c.r as u32 + c.g as u32 + c.b as u32) / 3 < 128
    }

    pub fn material(&self, m: Material) -> &MaterialSpec {
        self.glass.get(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
