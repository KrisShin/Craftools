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
        let mut s = Self {
            window: MaterialSpec {
                top: premul(28, 32, 42, 96),
                bottom: premul(18, 21, 30, 124),
                specular: white_a(14),
                rim_a: white_a(96),
                rim_b: white_a(30),
                inner_glow: white_a(6),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.16,
                sheen_cap: 34.0,
                inset: false,
                glass: true,
            },
            panel: MaterialSpec {
                top: premul(38, 44, 58, 74),
                bottom: premul(26, 31, 44, 98),
                specular: white_a(12),
                rim_a: white_a(82),
                rim_b: white_a(26),
                inner_glow: white_a(6),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 4.0],
                    blur: 16.0,
                    spread: 0.0,
                    color: Color::black_a(30),
                },
                bevel: 1.0,
                sheen_frac: 0.18,
                sheen_cap: 26.0,
                inset: false,
                glass: true,
            },
            floating: MaterialSpec {
                top: premul(46, 52, 66, 136),
                bottom: premul(30, 35, 48, 162),
                specular: white_a(18),
                rim_a: white_a(104),
                rim_b: white_a(32),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 10.0],
                    blur: 26.0,
                    spread: 0.0,
                    color: Color::black_a(66),
                },
                bevel: 1.4,
                sheen_frac: 0.42,
                sheen_cap: 38.0,
                inset: false,
                glass: true,
            },
            accent: MaterialSpec {
                top: premul(64, 126, 255, 232),
                bottom: premul(52, 108, 235, 226),
                specular: white_a(28),
                rim_a: white_a(130),
                rim_b: premul(30, 80, 170, 70),
                inner_glow: white_a(12),
                tint: white_a(8),
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: premul(30, 70, 150, 60),
                },
                bevel: 1.0,
                sheen_frac: 0.35,
                sheen_cap: 16.0,
                inset: false,
                glass: true,
            },
            control: MaterialSpec {
                top: white_a(16),
                bottom: white_a(26),
                specular: white_a(8),
                rim_a: white_a(52),
                rim_b: white_a(22),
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
                top: white_a(34),
                bottom: white_a(46),
                specular: white_a(16),
                rim_a: white_a(92),
                rim_b: white_a(36),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 1.0],
                    blur: 5.0,
                    spread: 0.0,
                    color: Color::black_a(18),
                },
                bevel: 1.0,
                sheen_frac: 0.28,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_active: MaterialSpec {
                top: premul(84, 140, 255, 118),
                bottom: premul(60, 114, 236, 108),
                specular: white_a(34),
                rim_a: white_a(190),
                rim_b: premul(120, 150, 255, 78),
                inner_glow: premul(120, 160, 255, 28),
                tint: premul(110, 150, 255, 20),
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: premul(40, 56, 120, 60),
                },
                bevel: 1.25,
                sheen_frac: 0.48,
                sheen_cap: 22.0,
                inset: false,
                glass: true,
            },
            recessed: MaterialSpec {
                top: Color::black_a(40),
                bottom: Color::black_a(26),
                specular: Color::TRANSPARENT,
                rim_a: white_a(18),
                rim_b: white_a(30),
                inner_glow: Color::black_a(20),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.0,
                sheen_cap: 0.0,
                inset: true,
                glass: true,
            },
            danger: MaterialSpec {
                top: premul(170, 62, 68, 132),
                bottom: premul(120, 40, 46, 142),
                specular: white_a(14),
                rim_a: white_a(90),
                rim_b: white_a(30),
                inner_glow: white_a(6),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: Color::black_a(28),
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
        let mut s = Self {
            window: MaterialSpec {
                top: premul(255, 255, 255, 96),
                bottom: premul(244, 246, 250, 124),
                specular: white_a(16),
                rim_a: white_a(120),
                rim_b: premul(140, 150, 168, 42),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.16,
                sheen_cap: 34.0,
                inset: false,
                glass: true,
            },
            panel: MaterialSpec {
                top: premul(255, 255, 255, 76),
                bottom: premul(248, 250, 253, 100),
                specular: white_a(14),
                rim_a: white_a(112),
                rim_b: premul(140, 150, 168, 46),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 4.0],
                    blur: 16.0,
                    spread: 0.0,
                    color: Color::black_a(20),
                },
                bevel: 1.0,
                sheen_frac: 0.18,
                sheen_cap: 26.0,
                inset: false,
                glass: true,
            },
            floating: MaterialSpec {
                top: premul(255, 255, 255, 138),
                bottom: premul(244, 246, 250, 166),
                specular: white_a(22),
                rim_a: white_a(140),
                rim_b: premul(140, 150, 168, 54),
                inner_glow: white_a(10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 10.0],
                    blur: 26.0,
                    spread: 0.0,
                    color: Color::black_a(42),
                },
                bevel: 1.4,
                sheen_frac: 0.42,
                sheen_cap: 38.0,
                inset: false,
                glass: true,
            },
            accent: MaterialSpec {
                top: premul(40, 112, 245, 232),
                bottom: premul(30, 96, 220, 228),
                specular: white_a(36),
                rim_a: white_a(150),
                rim_b: premul(20, 60, 150, 64),
                inner_glow: white_a(14),
                tint: white_a(8),
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: premul(30, 70, 160, 54),
                },
                bevel: 1.0,
                sheen_frac: 0.35,
                sheen_cap: 16.0,
                inset: false,
                glass: true,
            },
            control: MaterialSpec {
                top: white_a(56),
                bottom: white_a(44),
                specular: white_a(10),
                rim_a: white_a(100),
                rim_b: premul(140, 150, 168, 42),
                inner_glow: white_a(6),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.25,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_hover: MaterialSpec {
                top: white_a(92),
                bottom: white_a(74),
                specular: white_a(16),
                rim_a: white_a(132),
                rim_b: premul(140, 150, 168, 54),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 1.0],
                    blur: 5.0,
                    spread: 0.0,
                    color: Color::black_a(14),
                },
                bevel: 1.0,
                sheen_frac: 0.28,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_active: MaterialSpec {
                top: premul(76, 132, 240, 112),
                bottom: premul(56, 110, 228, 104),
                specular: white_a(36),
                rim_a: white_a(160),
                rim_b: premul(110, 145, 235, 90),
                inner_glow: white_a(26),
                tint: premul(120, 150, 240, 16),
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: premul(60, 90, 180, 42),
                },
                bevel: 1.25,
                sheen_frac: 0.48,
                sheen_cap: 22.0,
                inset: false,
                glass: true,
            },
            recessed: MaterialSpec {
                top: premul(120, 130, 150, 42),
                bottom: premul(255, 255, 255, 48),
                specular: Color::TRANSPARENT,
                rim_a: premul(140, 150, 168, 52),
                rim_b: white_a(96),
                inner_glow: Color::black_a(10),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec::NONE,
                bevel: 1.0,
                sheen_frac: 0.0,
                sheen_cap: 0.0,
                inset: true,
                glass: true,
            },
            danger: MaterialSpec {
                top: premul(236, 72, 80, 156),
                bottom: premul(214, 48, 58, 166),
                specular: white_a(20),
                rim_a: white_a(120),
                rim_b: premul(140, 40, 50, 60),
                inner_glow: white_a(8),
                tint: Color::TRANSPARENT,
                shadow: ShadowSpec {
                    offset: [0.0, 3.0],
                    blur: 10.0,
                    spread: 0.0,
                    color: Color::black_a(20),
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
        let under = if dark { (12u8, 17u8, 28u8) } else { (232u8, 236u8, 244u8) };
        let opaque = |spec: &mut MaterialSpec, alpha: u8, mix: f32| {
            spec.top = solidify(spec.top, under, alpha, mix);
            spec.bottom = solidify(spec.bottom, under, alpha, mix);
            spec.specular = Color::TRANSPARENT;
            spec.inner_glow = if dark { white_a(6) } else { white_a(24) };
            spec.rim_a = if dark { premul(70, 88, 122, 110) } else { white_a(190) };
            spec.rim_b = if dark { premul(50, 64, 92, 80) } else { premul(190, 202, 222, 110) };
            spec.bevel = 1.0;
            spec.glass = false;
            spec.shadow.blur = (spec.shadow.blur - 6.0).max(0.0);
            spec.shadow.color = Color::black_a(spec.shadow.color.a / 2 + 10);
        };
        opaque(&mut self.window, 236, 0.35);
        opaque(&mut self.panel, 220, 0.3);
        opaque(&mut self.floating, 242, 0.36);
        opaque(&mut self.control, 172, 0.3);
        opaque(&mut self.control_hover, 202, 0.3);
        opaque(&mut self.control_active, 210, 0.32);
        opaque(&mut self.recessed, 200, 0.3);
        opaque(&mut self.danger, 224, 0.3);
        self.accent.top = solidify(self.accent.top, (92, 136, 255), 244, 0.0);
        self.accent.bottom = solidify(self.accent.bottom, (110, 92, 240), 244, 0.0);
        self.accent.specular = white_a(12);
        self.accent.rim_a = white_a(90);
        self.accent.rim_b = premul(40, 30, 140, 60);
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
        let (top_a, bottom_a) = if dark { (118, 108) } else { (112, 104) };
        self.control_active.top = premul(a1[0], a1[1], a1[2], top_a);
        self.control_active.bottom = premul(a2[0], a2[1], a2[2], bottom_a);
        self.control_active.rim_b = premul(a2[0], a2[1], a2[2], if dark { 78 } else { 90 });
        self.control_active.inner_glow = premul(a2[0], a2[1], a2[2], if dark { 28 } else { 26 });
        self.control_active.tint = premul(a2[0], a2[1], a2[2], if dark { 20 } else { 16 });
        self.control_active.shadow.color = premul(
            scaled(a2[0], 40),
            scaled(a2[1], 40),
            scaled(a2[2], 40),
            if dark { 60 } else { 42 },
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
        assert_eq!(dark.window.top, premul(28, 32, 42, 96));
        assert_eq!(dark.panel.bottom, premul(26, 31, 44, 98));
        assert!(dark.window.glass);
        let light = GlassSystem::light(true);
        assert_eq!(light.window.top, premul(255, 255, 255, 96));
        assert_eq!(light.window.top.a, dark.window.top.a, "深浅主题窗口底色不透明度应一致");
        assert_eq!(light.floating.shadow.blur, 26.0);
        assert!(light.accent.glass);
    }

    #[test]
    fn frosted_fallback_raises_opacity_and_drops_liquid_highlights() {
        let liquid = GlassSystem::dark(true);
        let frosted = GlassSystem::dark(false);
        assert!(frosted.window.top.a > liquid.window.top.a);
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
        assert_eq!(g.control_active.top, premul(92, 136, 255, 118));
        assert_eq!(g.control_active.bottom, premul(74, 154, 255, 108));
    }
}
