//! Liquid Glass 材质系统：移植自 app `glass.rs` 的五类基础材质、交互态与毛玻璃降级。
//!
//! 数值口径与现有 egui 主题一致（预乘颜色），方便用金样对比观感；D2D 渲染时由
//! `glass.rs` 还原为直通 alpha 再交给笔刷。毛玻璃（`liquid=false`）通过 `frost()`
//! 把半透明底色压到不透明背景上并压暗高光/亮边，作为 DWM 亚克力或液态玻璃关闭时的降级。

use crate::color::{premul, white_a, Color};

/// 独立于主题的材质类别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum Material {
    Window,
    Panel,
    Floating,
    Accent,
    Control,
    ControlHover,
    ControlActive,
    Recessed,
    Danger,
}

impl Material {
    pub const ALL: [Material; 9] = [
        Material::Window,
        Material::Panel,
        Material::Floating,
        Material::Accent,
        Material::Control,
        Material::ControlHover,
        Material::ControlActive,
        Material::Recessed,
        Material::Danger,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Material::Window => "Window 窗口",
            Material::Panel => "Panel 面板",
            Material::Floating => "Floating 浮层",
            Material::Accent => "Accent 强调",
            Material::Control => "Control 控件",
            Material::ControlHover => "ControlHover 悬停",
            Material::ControlActive => "ControlActive 选中",
            Material::Recessed => "Recessed 嵌入",
            Material::Danger => "Danger 危险",
        }
    }
}

/// 玻璃投影参数（对应 egui `epaint::Shadow`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSpec {
    pub offset: [f32; 2],
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

impl ShadowSpec {
    pub const NONE: Self = Self {
        offset: [0.0, 0.0],
        blur: 0.0,
        spread: 0.0,
        color: Color::TRANSPARENT,
    };
}

/// 单种玻璃材质的完整参数（字段含义同 app `MaterialSpec`）。
#[derive(Clone, Debug, PartialEq)]
pub struct MaterialSpec {
    pub top: Color,
    pub bottom: Color,
    pub specular: Color,
    pub rim_a: Color,
    pub rim_b: Color,
    pub inner_glow: Color,
    pub tint: Color,
    pub shadow: ShadowSpec,
    pub bevel: f32,
    pub sheen_frac: f32,
    pub sheen_cap: f32,
    pub inset: bool,
    pub glass: bool,
}

impl MaterialSpec {
    /// 悬停提亮（与 app 同公式，t 为 0..1 过渡系数）。
    pub fn hovered(&self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return self.clone();
        }
        let mut s = self.clone();
        s.top = self.top.lighten(0.10 * t);
        s.bottom = self.bottom.lighten(0.06 * t);
        s.specular = self.specular.scale_alpha(1.0 + 0.5 * t);
        s.rim_a = self.rim_a.lighten(0.20 * t);
        s.inner_glow = self.inner_glow.scale_alpha(1.0 + 0.25 * t);
        s
    }

    /// 按下反馈。
    pub fn pressed(&self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return self.clone();
        }
        let mut s = self.clone();
        s.top = self.top.darken(0.16 * t);
        s.bottom = self.bottom.darken(0.12 * t);
        s.specular = self.specular.scale_alpha(1.0 - 0.35 * t);
        s.rim_a = self.rim_a.scale_alpha(1.0 - 0.2 * t);
        s
    }

    /// 两种材质线性混合（悬停/选中过渡动画）。
    pub fn mix(&self, other: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return self.clone();
        }
        if t >= 1.0 {
            return other.clone();
        }
        let lf = |a: f32, b: f32| a + (b - a) * t;
        Self {
            top: Color::lerp(self.top, other.top, t),
            bottom: Color::lerp(self.bottom, other.bottom, t),
            specular: Color::lerp(self.specular, other.specular, t),
            rim_a: Color::lerp(self.rim_a, other.rim_a, t),
            rim_b: Color::lerp(self.rim_b, other.rim_b, t),
            inner_glow: Color::lerp(self.inner_glow, other.inner_glow, t),
            tint: Color::lerp(self.tint, other.tint, t),
            shadow: ShadowSpec {
                offset: [
                    lf(self.shadow.offset[0], other.shadow.offset[0]),
                    lf(self.shadow.offset[1], other.shadow.offset[1]),
                ],
                blur: lf(self.shadow.blur, other.shadow.blur),
                spread: lf(self.shadow.spread, other.shadow.spread),
                color: Color::lerp(self.shadow.color, other.shadow.color, t),
            },
            bevel: lf(self.bevel, other.bevel),
            sheen_frac: lf(self.sheen_frac, other.sheen_frac),
            sheen_cap: lf(self.sheen_cap, other.sheen_cap),
            inset: if t < 0.5 { self.inset } else { other.inset },
            glass: if t < 0.5 { self.glass } else { other.glass },
        }
    }

    /// 按比例淡化全部图层（禁用态/低存在感按钮，对应 app `theme::fade_spec`）。
    pub fn faded(&self, k: f32) -> Self {
        let mut s = self.clone();
        s.top = s.top.scale_alpha(k);
        s.bottom = s.bottom.scale_alpha(k);
        s.specular = s.specular.scale_alpha(k);
        s.rim_a = s.rim_a.scale_alpha(k);
        s.rim_b = s.rim_b.scale_alpha(k);
        s.inner_glow = s.inner_glow.scale_alpha(k);
        s.tint = s.tint.scale_alpha(k);
        s.shadow.color = s.shadow.color.scale_alpha(k);
        s
    }
}

/// 一套主题对应的全部玻璃材质。
#[derive(Clone, Debug, PartialEq)]
pub struct GlassSystem {
    pub window: MaterialSpec,
    pub panel: MaterialSpec,
    pub floating: MaterialSpec,
    pub accent: MaterialSpec,
    pub control: MaterialSpec,
    pub control_hover: MaterialSpec,
    pub control_active: MaterialSpec,
    pub recessed: MaterialSpec,
    pub danger: MaterialSpec,
}

impl GlassSystem {
    pub fn get(&self, m: Material) -> &MaterialSpec {
        match m {
            Material::Window => &self.window,
            Material::Panel => &self.panel,
            Material::Floating => &self.floating,
            Material::Accent => &self.accent,
            Material::Control => &self.control,
            Material::ControlHover => &self.control_hover,
            Material::ControlActive => &self.control_active,
            Material::Recessed => &self.recessed,
            Material::Danger => &self.danger,
        }
    }

    pub fn dark(liquid: bool) -> Self {
        // Ember 深色玻璃：紫黑曜石纯色底板 + 暖金细描边与轻微高光，卡片为更实的暖炭色半透明叠层。
        let mut s = Self {
            window: MaterialSpec {
                top: premul(18, 16, 24, 255),
                bottom: premul(18, 16, 24, 255),
                specular: white_a(18),
                rim_a: premul(255, 226, 206, 110),
                rim_b: premul(255, 158, 112, 34),
                inner_glow: premul(255, 182, 130, 10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.16,
                sheen_cap: 34.0,
                inset: false,
                glass: true,
            },
            panel: MaterialSpec {
                top: premul(38, 32, 48, 188),
                bottom: premul(25, 21, 33, 214),
                specular: white_a(12),
                rim_a: premul(255, 224, 202, 92),
                rim_b: premul(255, 160, 112, 30),
                inner_glow: premul(255, 186, 132, 8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 5.0],
                    blur: 18.0,
                    spread: 0.0,
                    color: premul(8, 4, 12, 46),
                },
                bevel: 1.0,
                sheen_frac: 0.18,
                sheen_cap: 26.0,
                inset: false,
                glass: true,
            },
            floating: MaterialSpec {
                top: premul(46, 39, 58, 228),
                bottom: premul(29, 24, 39, 240),
                specular: white_a(20),
                rim_a: premul(255, 228, 208, 124),
                rim_b: premul(255, 165, 116, 36),
                inner_glow: premul(255, 186, 132, 10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 10.0],
                    blur: 26.0,
                    spread: 0.0,
                    color: premul(6, 2, 10, 72),
                },
                bevel: 1.4,
                sheen_frac: 0.42,
                sheen_cap: 38.0,
                inset: false,
                glass: true,
            },
            accent: MaterialSpec {
                top: premul(255, 112, 80, 244),
                bottom: premul(255, 184, 78, 240),
                specular: white_a(34),
                rim_a: white_a(150),
                rim_b: premul(196, 80, 40, 78),
                inner_glow: white_a(16),
                tint: white_a(8),
                shadow: ShadowSpec {
                    offset: [0.0, 4.0],
                    blur: 12.0,
                    spread: 0.0,
                    color: premul(172, 54, 20, 66),
                },
                bevel: 1.0,
                sheen_frac: 0.35,
                sheen_cap: 16.0,
                inset: false,
                glass: true,
            },
            control: MaterialSpec {
                top: white_a(14),
                bottom: white_a(20),
                specular: white_a(10),
                rim_a: premul(255, 222, 204, 58),
                rim_b: white_a(18),
                inner_glow: white_a(4),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.25,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_hover: MaterialSpec {
                top: white_a(32),
                bottom: white_a(42),
                specular: white_a(18),
                rim_a: premul(255, 224, 206, 104),
                rim_b: white_a(32),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 1.0],
                    blur: 5.0,
                    spread: 0.0,
                    color: Color::black_a(16),
                },
                bevel: 1.0,
                sheen_frac: 0.28,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_active: MaterialSpec {
                top: premul(255, 126, 86, 78),
                bottom: premul(255, 174, 90, 64),
                specular: white_a(12),
                rim_a: premul(255, 226, 204, 104),
                rim_b: premul(255, 148, 96, 58),
                inner_glow: premul(255, 170, 104, 12),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 2.0],
                    blur: 8.0,
                    spread: 0.0,
                    color: premul(110, 38, 18, 26),
                },
                bevel: 1.1,
                sheen_frac: 0.4,
                sheen_cap: 18.0,
                inset: false,
                glass: true,
            },
            recessed: MaterialSpec {
                top: premul(8, 6, 12, 96),
                bottom: premul(14, 11, 20, 62),
                specular: Color::TRANSPARENT,
                rim_a: premul(255, 220, 198, 30),
                rim_b: premul(255, 200, 170, 38),
                inner_glow: Color::black_a(14),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.0,
                sheen_cap: 0.0,
                inset: true,
                glass: true,
            },
            danger: MaterialSpec {
                top: premul(255, 96, 118, 224),
                bottom: premul(230, 56, 88, 230),
                specular: white_a(20),
                rim_a: white_a(110),
                rim_b: premul(220, 86, 114, 54),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: premul(120, 24, 44, 44),
                },
                bevel: 1.15,
                sheen_frac: 0.4,
                sheen_cap: 22.0,
                inset: false,
                glass: true,
            },
        };
        if !liquid {
            s.frost(true);
        }
        s
    }

    pub fn light(liquid: bool) -> Self {
        // Ember 浅色玻璃：暖象牙白纯色底板 + 奶白卡片与暖棕细描边，共享珊瑚橙 → 琥珀金强调色。
        let mut s = Self {
            window: MaterialSpec {
                top: premul(250, 246, 240, 255),
                bottom: premul(250, 246, 240, 255),
                specular: white_a(24),
                rim_a: white_a(172),
                rim_b: premul(232, 180, 138, 44),
                inner_glow: white_a(12),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.16,
                sheen_cap: 34.0,
                inset: false,
                glass: true,
            },
            panel: MaterialSpec {
                top: premul(255, 255, 255, 214),
                bottom: premul(252, 244, 234, 232),
                specular: white_a(18),
                rim_a: white_a(168),
                rim_b: premul(228, 180, 142, 46),
                inner_glow: white_a(10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 5.0],
                    blur: 18.0,
                    spread: 0.0,
                    color: premul(96, 52, 24, 28),
                },
                bevel: 1.0,
                sheen_frac: 0.18,
                sheen_cap: 26.0,
                inset: false,
                glass: true,
            },
            floating: MaterialSpec {
                top: premul(255, 255, 255, 238),
                bottom: premul(252, 245, 236, 246),
                specular: white_a(24),
                rim_a: white_a(180),
                rim_b: premul(228, 180, 142, 54),
                inner_glow: white_a(12),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 10.0],
                    blur: 26.0,
                    spread: 0.0,
                    color: premul(96, 52, 24, 48),
                },
                bevel: 1.4,
                sheen_frac: 0.42,
                sheen_cap: 38.0,
                inset: false,
                glass: true,
            },
            accent: MaterialSpec {
                top: premul(255, 112, 80, 244),
                bottom: premul(255, 184, 78, 240),
                specular: white_a(40),
                rim_a: white_a(164),
                rim_b: premul(190, 80, 40, 70),
                inner_glow: white_a(18),
                tint: white_a(8),
                shadow: ShadowSpec {
                    offset: [0.0, 4.0],
                    blur: 12.0,
                    spread: 0.0,
                    color: premul(170, 58, 24, 52),
                },
                bevel: 1.0,
                sheen_frac: 0.35,
                sheen_cap: 16.0,
                inset: false,
                glass: true,
            },
            control: MaterialSpec {
                top: white_a(120),
                bottom: white_a(96),
                specular: white_a(14),
                rim_a: white_a(158),
                rim_b: premul(228, 180, 142, 44),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.25,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_hover: MaterialSpec {
                top: white_a(164),
                bottom: white_a(132),
                specular: white_a(20),
                rim_a: white_a(178),
                rim_b: premul(228, 180, 142, 54),
                inner_glow: white_a(10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 1.0],
                    blur: 5.0,
                    spread: 0.0,
                    color: premul(96, 52, 24, 18),
                },
                bevel: 1.0,
                sheen_frac: 0.28,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_active: MaterialSpec {
                top: premul(255, 136, 96, 88),
                bottom: premul(255, 182, 92, 74),
                specular: white_a(20),
                rim_a: white_a(152),
                rim_b: premul(255, 150, 96, 76),
                inner_glow: white_a(14),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 2.0],
                    blur: 8.0,
                    spread: 0.0,
                    color: premul(150, 60, 24, 22),
                },
                bevel: 1.1,
                sheen_frac: 0.4,
                sheen_cap: 18.0,
                inset: false,
                glass: true,
            },
            recessed: MaterialSpec {
                top: premul(238, 226, 214, 56),
                bottom: premul(255, 255, 255, 88),
                specular: Color::TRANSPARENT,
                rim_a: premul(212, 182, 160, 56),
                rim_b: white_a(124),
                inner_glow: Color::black_a(6),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.0,
                sheen_cap: 0.0,
                inset: true,
                glass: true,
            },
            danger: MaterialSpec {
                top: premul(244, 86, 112, 224),
                bottom: premul(225, 50, 86, 230),
                specular: white_a(24),
                rim_a: white_a(134),
                rim_b: premul(190, 70, 100, 60),
                inner_glow: white_a(10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: premul(150, 60, 90, 26),
                },
                bevel: 1.15,
                sheen_frac: 0.4,
                sheen_cap: 22.0,
                inset: false,
                glass: true,
            },
        };
        if !liquid {
            s.frost(false);
        }
        s
    }

    /// 毛玻璃兜底：提高不透明度、压低高光与边缘亮线。
    fn frost(&mut self, dark: bool) {
        let under = if dark { (18u8, 16u8, 24u8) } else { (250u8, 246u8, 240u8) };
        let opaque = |spec: &mut MaterialSpec, alpha: u8, mix: f32| {
            spec.top = solidify(spec.top, under, alpha, mix);
            spec.bottom = solidify(spec.bottom, under, alpha, mix);
            spec.specular = Color::TRANSPARENT;
            spec.inner_glow = if dark { white_a(6) } else { white_a(24) };
            spec.rim_a = if dark { premul(120, 92, 96, 110) } else { white_a(190) };
            spec.rim_b = if dark { premul(90, 64, 70, 80) } else { premul(214, 186, 160, 110) };
            spec.bevel = 1.0;
            spec.glass = false;
            spec.shadow.blur = (spec.shadow.blur - 6.0).max(0.0);
            spec.shadow.color = Color::black_a(spec.shadow.color.a / 2 + 10);
        };
        // 窗口底板为纯色不透明玻璃：桌面壁纸不会透出成彩色渐变，只有用户把背景不透明度
        // 调到 50% 以下时才显露出底层背景模糊；面板/浮动层仍在纯色底板上做半透明叠加。
        opaque(&mut self.window, 255, 0.0);
        opaque(&mut self.panel, 220, 0.3);
        opaque(&mut self.floating, 242, 0.36);
        opaque(&mut self.control, 172, 0.3);
        opaque(&mut self.control_hover, 202, 0.3);
        opaque(&mut self.control_active, 210, 0.32);
        opaque(&mut self.recessed, 200, 0.3);
        opaque(&mut self.danger, 224, 0.3);
        self.accent.top = solidify(self.accent.top, (255, 112, 80), 244, 0.0);
        self.accent.bottom = solidify(self.accent.bottom, (255, 184, 78), 244, 0.0);
        self.accent.specular = white_a(12);
        self.accent.rim_a = white_a(90);
        self.accent.rim_b = premul(150, 66, 30, 60);
        self.accent.glass = false;
    }

    /// 用调色板强调色覆盖 Accent 与选中态材质：Windows 系统强调色变化时，主按钮、
    /// 选中胶囊/列表项的高亮底板与投影都会同步换色，而不是只换主按钮还残留品牌蓝。
    pub fn with_accent(mut self, accent: Color, accent2: Color, dark: bool) -> Self {
        let a1 = accent.to_rgba8();
        let a2 = accent2.to_rgba8();
        let scaled = |c: u8, pct: u16| ((c as u16 * pct + 50) / 100) as u8;
        self.accent.top = premul(a1[0], a1[1], a1[2], 236);
        self.accent.bottom = premul(a2[0], a2[1], a2[2], 232);
        self.accent.rim_b = premul(scaled(a2[0], 70), scaled(a2[1], 70), scaled(a2[2], 70), 96);
        self.accent.shadow.color = premul(
            scaled(a2[0], 45),
            scaled(a2[1], 45),
            scaled(a2[2], 45),
            if dark { 60 } else { 54 },
        );
        // 选中态用低饱和、低不透明的暖色淡玻璃：大面积选中行保留轻微暖色抬升与细边缘，
        // 深浅主题分别配浅色/深墨色文字保证对比度；小面积高亮胶囊/开关另行使用实心渐变。
        let (top_a, bottom_a) = if dark { (78, 64) } else { (88, 74) };
        self.control_active.top = premul(a1[0], a1[1], a1[2], top_a);
        self.control_active.bottom = premul(a2[0], a2[1], a2[2], bottom_a);
        self.control_active.rim_b = premul(a2[0], a2[1], a2[2], if dark { 50 } else { 66 });
        self.control_active.inner_glow = premul(a2[0], a2[1], a2[2], if dark { 10 } else { 14 });
        self.control_active.tint = Color::TRANSPARENT;
        self.control_active.shadow.color = premul(
            scaled(a2[0], 40),
            scaled(a2[1], 40),
            scaled(a2[2], 40),
            if dark { 26 } else { 22 },
        );
        self
    }
}

/// 把半透明预乘颜色压到 `under` 上并提升到至少 `alpha` 不透明度。
fn solidify(c: Color, under: (u8, u8, u8), alpha: u8, mix_under: f32) -> Color {
    let (un_r, un_g, un_b) = c.straight_rgb();
    let m = mix_under.clamp(0.0, 1.0);
    let f = |u: u8, target: u8| (u as f32 + (target as f32 - u as f32) * m).round() as u8;
    premul(
        f(un_r, under.0),
        f(un_g, under.1),
        f(un_b, under.2),
        alpha,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_light_liquid_presets_match_app_glass_values() {
        let dark = GlassSystem::dark(true);
        assert_eq!(dark.window.top, premul(18, 16, 24, 255));
        assert_eq!(dark.window.top, dark.window.bottom, "窗口背景应为纯色不透明玻璃底板");
        assert_eq!(dark.panel.bottom, premul(25, 21, 33, 214));
        assert!(dark.window.glass);
        assert_eq!(dark.accent.top, premul(255, 112, 80, 244));
        assert_eq!(dark.accent.bottom, premul(255, 184, 78, 240));
        let light = GlassSystem::light(true);
        assert_eq!(light.window.top, premul(250, 246, 240, 255));
        assert_eq!(light.window.top.a, dark.window.top.a, "深浅主题窗口底色不透明度应一致");
        assert_eq!(light.floating.shadow.blur, 26.0);
        assert!(light.accent.glass);
    }

    #[test]
    fn frosted_fallback_keeps_opaque_window_and_drops_liquid_highlights() {
        let liquid = GlassSystem::dark(true);
        let frosted = GlassSystem::dark(false);
        assert_eq!(liquid.window.top.a, 255, "液态窗口底板应为不透明纯色");
        assert_eq!(frosted.window.top.a, 255, "毛玻璃兜底也应保持不透明纯色窗口底板");
        assert!(frosted.panel.top.a >= 210);
        assert_eq!(frosted.window.specular, Color::TRANSPARENT);
        assert!(!frosted.window.glass);
        assert!(!frosted.accent.glass);
        assert_eq!(frosted.accent.top.a, 244);
    }

    #[test]
    fn hovered_and_pressed_adjust_specular_and_keep_premultiplied_bounds() {
        let base = GlassSystem::dark(true).control;
        let hover = base.hovered(1.0);
        assert!(hover.top.a >= base.top.a);
        assert!(hover.rim_a.r >= base.rim_a.r);
        assert!(hover.top.r <= hover.top.a);
        let pressed = base.pressed(1.0);
        assert!(pressed.top.r <= base.top.r);
        assert!(pressed.specular.a <= base.specular.a);
    }

    #[test]
    fn mixing_two_materials_at_halfway_interpolates_colors_and_geometry() {
        let a = GlassSystem::dark(true);
        let mixed = a.control.mix(&a.control_hover, 0.5);
        assert_eq!(mixed.top, Color::lerp(a.control.top, a.control_hover.top, 0.5));
        assert_eq!(mixed.bevel, 1.0);
        assert_eq!(a.control.mix(&a.control_hover, 0.0), a.control);
        assert_eq!(a.control.mix(&a.control_hover, 1.0), a.control_hover);
    }

    #[test]
    fn accent_override_replaces_brand_gradient_colors() {
        let accent = Color::from_rgb(92, 136, 255);
        let accent2 = Color::from_rgb(74, 154, 255);
        let g = GlassSystem::dark(true).with_accent(accent, accent2, true);
        assert_eq!(g.accent.top, premul(92, 136, 255, 236));
        assert_eq!(g.accent.bottom, premul(74, 154, 255, 232));
        assert_eq!(g.get(Material::Accent).top, g.accent.top);
        assert_eq!(g.control_active.top, premul(92, 136, 255, 78));
        assert_eq!(g.control_active.bottom, premul(74, 154, 255, 64));
    }
}
