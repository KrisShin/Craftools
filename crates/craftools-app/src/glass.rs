//! Liquid Glass 材质系统：统一的设计 Token、五类玻璃材质与方向性镜面高光/折射渲染。
//!
//! 设计意图：
//! - 所有界面（启动器、设置、预览、Toast、截图工具条）共用同一套材质参数，避免各自实现
//!   半透明底板导致风格漂移。
//! - 玻璃不是"半透明背景 + 白色描边"：底板为低对比度的纵向渐变，轮廓由沿圆周方向变化的
//!   方向性镜面亮边（左上受光、右下环境冷色折射）与顶部的柔和镜面高光带界定；内部用
//!   低强度的内缘柔光模拟光线在玻璃内部的扩散，常态下不使用大面积高饱和渐变。
//! - 性能：全部为静态参数与每帧少量矢量网格（单块玻璃约 100 个顶点），不创建纹理、
//!   不做全屏采样、不引入第三方依赖；窗口级模糊仍由 DWM 亚克力在 GPU 侧完成。
//! - 降级：系统不支持 DWM 亚克力或用户关闭液态玻璃时，`frost` 会把材质转为更不透明、
//!   低高光的毛玻璃，保持轮廓与可读性。

use eframe::egui;
use egui::{
    epaint::{RectShape, Shadow, StrokeKind, Vertex, WHITE_UV},
    pos2, vec2, Color32, CornerRadius, InnerResponse, Margin, Mesh, Painter, Pos2, Rect, Shape,
    Stroke, Ui,
};

/// 全局设计 Token：颜色由 `Palette` 承载，这里定义与主题无关的几何、间距与动效常量。
#[allow(dead_code)]
pub mod tokens {
    /// 主窗口圆角（物理像素，与 `winutil::apply_round_region` 共用）。
    pub const RADIUS_WINDOW: u8 = 16;
    /// 次级面板/卡片圆角。
    pub const RADIUS_PANEL: u8 = 14;
    /// 卡片内部子块圆角。
    pub const RADIUS_CARD: u8 = 12;
    /// 按钮、输入框等控件圆角。
    pub const RADIUS_CONTROL: u8 = 10;
    /// 小尺寸图标按钮/键帽圆角。
    pub const RADIUS_SMALL: u8 = 8;

    pub const SPACE_XS: f32 = 4.0;
    pub const SPACE_SM: f32 = 8.0;
    pub const SPACE_MD: f32 = 12.0;
    pub const SPACE_LG: f32 = 16.0;
    pub const SPACE_XL: f32 = 24.0;

    /// 悬停/按压等高频率反馈时长（秒）。
    pub const MOTION_FAST: f32 = 0.12;
    /// 选中、焦点、页面切换时长（秒）。
    pub const MOTION_BASE: f32 = 0.18;
    /// 窗口/浮层出现消失时长（秒）。
    pub const MOTION_SLOW: f32 = 0.28;
}

/// 线性插值的预乘颜色。
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

/// 非预乘 RGBA 构造为 egui 预乘颜色。
pub fn premul(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let p = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(p(r), p(g), p(b), a)
}

/// 白色半透明（预乘）。
pub fn white_a(a: u8) -> Color32 {
    Color32::from_white_alpha(a)
}

/// 透明色。
pub const CLEAR: Color32 = Color32::TRANSPARENT;

/// 预乘颜色向同透明度白色提亮。
pub fn lighten(c: Color32, amount: f32) -> Color32 {
    let a = c.a() as f32;
    let l = |v: u8| (v as f32 + (a - v as f32) * amount.clamp(0.0, 1.0)).clamp(0.0, 255.0).round() as u8;
    Color32::from_rgba_premultiplied(l(c.r()), l(c.g()), l(c.b()), c.a())
}

/// 预乘颜色压暗（降低 RGB，保持不透明度）。
pub fn darken(c: Color32, amount: f32) -> Color32 {
    let k = 1.0 - amount.clamp(0.0, 1.0);
    let l = |v: u8| (v as f32 * k).round() as u8;
    Color32::from_rgba_premultiplied(l(c.r()), l(c.g()), l(c.b()), c.a())
}

/// 按比例缩放预乘颜色的 alpha（不超过 255）。
pub fn scale_alpha(c: Color32, factor: f32) -> Color32 {
    if c.a() == 0 || factor <= 0.0 {
        return CLEAR;
    }
    let k = factor.min(255.0 / c.a() as f32);
    let l = |v: u8| (v as f32 * k).min(255.0).round() as u8;
    Color32::from_rgba_premultiplied(l(c.r()), l(c.g()), l(c.b()), l(c.a()))
}

/// 独立于主题的五类材质（主窗口 / 次级面板 / 悬浮层 / 强调色 / 交互控件），
/// 以及控件交互态与嵌入式材质。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// 单种玻璃材质的完整参数：底色、高光、方向性边缘、内缘折射/阴影、投影与高光比例。
#[derive(Clone, Debug)]
pub struct MaterialSpec {
    /// 顶部底色（预乘）。
    pub top: Color32,
    /// 底部底色（预乘）。
    pub bottom: Color32,
    /// 顶部镜面高光带颜色（预乘半透明白）。
    pub specular: Color32,
    /// 左上受光边缘的镜面亮线颜色。
    pub rim_a: Color32,
    /// 右下背光边缘的环境折射颜色（略带冷色/品牌色）。
    pub rim_b: Color32,
    /// 内缘柔光（或嵌入材质的内阴影）颜色。
    pub inner_glow: Color32,
    /// 玻璃内部的冷色扩散色调（低强度）。
    pub tint: Color32,
    /// 外投影；不需要时 blur=0 且颜色透明。
    pub shadow: Shadow,
    /// 方向性边缘宽度（逻辑像素）。
    pub bevel: f32,
    /// 顶部高光带占高度的比例与上限（逻辑像素）。
    pub sheen_frac: f32,
    pub sheen_cap: f32,
    /// 嵌入材质（搜索框、输入框）：顶部内阴影、底部边缘受光。
    pub inset: bool,
    /// 是否启用液态玻璃的镜面/折射效果（false = 毛玻璃兜底）。
    pub glass: bool,
}

impl MaterialSpec {
    /// 悬停提亮：增强镜面与受光边缘，底色轻微提亮（克制，不产生塑料高光）。
    pub fn hovered(&self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return self.clone();
        }
        let mut s = self.clone();
        s.top = lighten(self.top, 0.10 * t);
        s.bottom = lighten(self.bottom, 0.06 * t);
        s.specular = scale_alpha(self.specular, 1.0 + 0.5 * t);
        s.rim_a = lighten(self.rim_a, 0.20 * t);
        s.inner_glow = scale_alpha(self.inner_glow, 1.0 + 0.25 * t);
        s
    }

    /// 按下反馈：整体轻微压暗并收敛高光，形成"实体被按入"的质感。
    pub fn pressed(&self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return self.clone();
        }
        let mut s = self.clone();
        s.top = darken(self.top, 0.16 * t);
        s.bottom = darken(self.bottom, 0.12 * t);
        s.specular = scale_alpha(self.specular, 1.0 - 0.35 * t);
        s.rim_a = scale_alpha(self.rim_a, 1.0 - 0.2 * t);
        s
    }

    /// 两种材质线性混合（用于悬停/选中过渡动画）。
    pub fn mix(&self, other: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return self.clone();
        }
        if t >= 1.0 {
            return other.clone();
        }
        let mut s = self.clone();
        s.top = lerp_color(self.top, other.top, t);
        s.bottom = lerp_color(self.bottom, other.bottom, t);
        s.specular = lerp_color(self.specular, other.specular, t);
        s.rim_a = lerp_color(self.rim_a, other.rim_a, t);
        s.rim_b = lerp_color(self.rim_b, other.rim_b, t);
        s.inner_glow = lerp_color(self.inner_glow, other.inner_glow, t);
        s.tint = lerp_color(self.tint, other.tint, t);
        s.shadow = Shadow {
            offset: [
                lerp_i8(self.shadow.offset[0], other.shadow.offset[0], t),
                lerp_i8(self.shadow.offset[1], other.shadow.offset[1], t),
            ],
            blur: lerp_u8(self.shadow.blur, other.shadow.blur, t),
            spread: lerp_u8(self.shadow.spread, other.shadow.spread, t),
            color: lerp_color(self.shadow.color, other.shadow.color, t),
        };
        s.bevel = self.bevel + (other.bevel - self.bevel) * t;
        s.sheen_frac = self.sheen_frac + (other.sheen_frac - self.sheen_frac) * t;
        s.sheen_cap = self.sheen_cap + (other.sheen_cap - self.sheen_cap) * t;
        s.inset = if t < 0.5 { self.inset } else { other.inset };
        s.glass = if t < 0.5 { self.glass } else { other.glass };
        s
    }
}

fn lerp_i8(a: i8, b: i8, t: f32) -> i8 {
    (a as f32 + (b as f32 - a as f32) * t).round() as i8
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round() as u8
}

/// 一套主题对应的全部玻璃材质。
#[derive(Clone, Debug)]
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

    /// 深色主题材质：低明度蓝黑玻璃，靠高光与冷色边缘折射勾勒轮廓。
    pub fn dark(liquid: bool) -> Self {
        let mut s = Self {
            window: MaterialSpec {
                top: premul(28, 32, 42, 112),
                bottom: premul(18, 21, 30, 142),
                specular: white_a(14),
                rim_a: white_a(96),
                rim_b: white_a(30),
                inner_glow: white_a(6),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 0],
                    blur: 0,
                    spread: 0,
                    color: CLEAR,
                },
                bevel: 1.0,
                sheen_frac: 0.16,
                sheen_cap: 34.0,
                inset: false,
                glass: true,
            },
            panel: MaterialSpec {
                top: premul(38, 44, 58, 90),
                bottom: premul(26, 31, 44, 112),
                specular: white_a(12),
                rim_a: white_a(82),
                rim_b: white_a(26),
                inner_glow: white_a(6),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 4],
                    blur: 16,
                    spread: 0,
                    color: Color32::from_black_alpha(30),
                },
                bevel: 1.0,
                sheen_frac: 0.18,
                sheen_cap: 26.0,
                inset: false,
                glass: true,
            },
            floating: MaterialSpec {
                top: premul(46, 52, 66, 160),
                bottom: premul(30, 35, 48, 186),
                specular: white_a(18),
                rim_a: white_a(104),
                rim_b: white_a(32),
                inner_glow: white_a(8),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 10],
                    blur: 26,
                    spread: 0,
                    color: Color32::from_black_alpha(66),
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
                shadow: Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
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
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 0],
                    blur: 0,
                    spread: 0,
                    color: CLEAR,
                },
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
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 1],
                    blur: 5,
                    spread: 0,
                    color: Color32::from_black_alpha(18),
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
                shadow: Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: premul(40, 56, 120, 60),
                },
                bevel: 1.25,
                sheen_frac: 0.48,
                sheen_cap: 22.0,
                inset: false,
                glass: true,
            },
            recessed: MaterialSpec {
                top: Color32::from_black_alpha(50),
                bottom: Color32::from_black_alpha(32),
                specular: CLEAR,
                rim_a: white_a(18),
                rim_b: white_a(30),
                inner_glow: Color32::from_black_alpha(20),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 0],
                    blur: 0,
                    spread: 0,
                    color: CLEAR,
                },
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
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: Color32::from_black_alpha(28),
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

    /// 浅色主题材质：高亮乳白玻璃，边缘用冷灰折射避免"白框"发糊。
    pub fn light(liquid: bool) -> Self {
        let mut s = Self {
            window: MaterialSpec {
                top: premul(255, 255, 255, 142),
                bottom: premul(244, 246, 250, 164),
                specular: white_a(26),
                rim_a: white_a(190),
                rim_b: premul(140, 150, 168, 42),
                inner_glow: white_a(16),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 0],
                    blur: 0,
                    spread: 0,
                    color: CLEAR,
                },
                bevel: 1.0,
                sheen_frac: 0.16,
                sheen_cap: 34.0,
                inset: false,
                glass: true,
            },
            panel: MaterialSpec {
                top: premul(255, 255, 255, 112),
                bottom: premul(248, 250, 253, 132),
                specular: white_a(20),
                rim_a: white_a(170),
                rim_b: premul(140, 150, 168, 46),
                inner_glow: white_a(12),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 4],
                    blur: 16,
                    spread: 0,
                    color: Color32::from_black_alpha(20),
                },
                bevel: 1.0,
                sheen_frac: 0.18,
                sheen_cap: 26.0,
                inset: false,
                glass: true,
            },
            floating: MaterialSpec {
                top: premul(255, 255, 255, 190),
                bottom: premul(244, 246, 250, 214),
                specular: white_a(40),
                rim_a: white_a(210),
                rim_b: premul(140, 150, 168, 54),
                inner_glow: white_a(20),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 10],
                    blur: 26,
                    spread: 0,
                    color: Color32::from_black_alpha(42),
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
                shadow: Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: premul(30, 70, 160, 54),
                },
                bevel: 1.0,
                sheen_frac: 0.35,
                sheen_cap: 16.0,
                inset: false,
                glass: true,
            },
            control: MaterialSpec {
                top: white_a(110),
                bottom: white_a(92),
                specular: white_a(16),
                rim_a: white_a(170),
                rim_b: premul(140, 150, 168, 42),
                inner_glow: white_a(10),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 0],
                    blur: 0,
                    spread: 0,
                    color: CLEAR,
                },
                bevel: 1.0,
                sheen_frac: 0.25,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_hover: MaterialSpec {
                top: white_a(156),
                bottom: white_a(138),
                specular: white_a(28),
                rim_a: white_a(210),
                rim_b: premul(140, 150, 168, 54),
                inner_glow: white_a(14),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 1],
                    blur: 5,
                    spread: 0,
                    color: Color32::from_black_alpha(14),
                },
                bevel: 1.0,
                sheen_frac: 0.28,
                sheen_cap: 12.0,
                inset: false,
                glass: true,
            },
            control_active: MaterialSpec {
                top: premul(76, 132, 240, 138),
                bottom: premul(56, 110, 228, 132),
                specular: white_a(64),
                rim_a: white_a(255),
                rim_b: premul(110, 145, 235, 106),
                inner_glow: white_a(52),
                tint: premul(120, 150, 240, 16),
                shadow: Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: premul(60, 90, 180, 42),
                },
                bevel: 1.25,
                sheen_frac: 0.48,
                sheen_cap: 22.0,
                inset: false,
                glass: true,
            },
            recessed: MaterialSpec {
                top: premul(120, 130, 150, 54),
                bottom: premul(255, 255, 255, 76),
                specular: CLEAR,
                rim_a: premul(140, 150, 168, 60),
                rim_b: white_a(140),
                inner_glow: Color32::from_black_alpha(12),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 0],
                    blur: 0,
                    spread: 0,
                    color: CLEAR,
                },
                bevel: 1.0,
                sheen_frac: 0.0,
                sheen_cap: 0.0,
                inset: true,
                glass: true,
            },
            danger: MaterialSpec {
                top: premul(236, 72, 80, 190),
                bottom: premul(214, 48, 58, 198),
                specular: white_a(28),
                rim_a: white_a(150),
                rim_b: premul(140, 40, 50, 60),
                inner_glow: white_a(10),
                tint: CLEAR,
                shadow: Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: Color32::from_black_alpha(20),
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

    /// 毛玻璃兜底：提高不透明度、压低高光与边缘亮线，退化为系统/旧版观感但仍保持统一圆角与层次。
    fn frost(&mut self, dark: bool) {
        let under = if dark {
            (12u8, 17u8, 28u8)
        } else {
            (232u8, 236u8, 244u8)
        };
        let opaque = |spec: &mut MaterialSpec, alpha: u8, mix: f32| {
            spec.top = solidify(spec.top, under, alpha, mix);
            spec.bottom = solidify(spec.bottom, under, alpha, mix);
            spec.specular = CLEAR;
            spec.inner_glow = if dark { white_a(6) } else { white_a(24) };
            spec.rim_a = if dark {
                premul(70, 88, 122, 110)
            } else {
                white_a(190)
            };
            spec.rim_b = if dark {
                premul(50, 64, 92, 80)
            } else {
                premul(190, 202, 222, 110)
            };
            spec.bevel = 1.0;
            spec.glass = false;
            spec.shadow.blur = spec.shadow.blur.saturating_sub(6);
            spec.shadow.color = Color32::from_black_alpha(spec.shadow.color.a() / 2 + 10);
        };
        opaque(&mut self.window, 236, 0.35);
        opaque(&mut self.panel, 220, 0.3);
        opaque(&mut self.floating, 242, 0.36);
        opaque(&mut self.control, 172, 0.3);
        opaque(&mut self.control_hover, 202, 0.3);
        opaque(&mut self.control_active, 210, 0.32);
        opaque(&mut self.recessed, 200, 0.3);
        opaque(&mut self.danger, 224, 0.3);
        // 强调色在毛玻璃下保持品牌色，但降低镜面高光。
        self.accent.top = solidify(self.accent.top, (92, 136, 255), 244, 0.0);
        self.accent.bottom = solidify(self.accent.bottom, (110, 92, 240), 244, 0.0);
        self.accent.specular = white_a(12);
        self.accent.rim_a = white_a(90);
        self.accent.rim_b = premul(40, 30, 140, 60);
        self.accent.glass = false;
    }

    /// 以任意调色板颜色覆盖强调材质（用于主题化强调色）。
    pub fn with_accent(mut self, accent: Color32, accent2: Color32, dark: bool) -> Self {
        let a1 = accent;
        let a2 = accent2;
        self.accent.top = premul(a1.r(), a1.g(), a1.b(), 236);
        self.accent.bottom = premul(a2.r(), a2.g(), a2.b(), 232);
        if dark {
            self.accent.rim_b = premul(
                (a2.r() as u16 * 70 / 100) as u8,
                (a2.g() as u16 * 70 / 100) as u8,
                (a2.b() as u16 * 70 / 100) as u8,
                96,
            );
        }
        self
    }
}

/// 把半透明预乘颜色压到 `under` 上并提升到至少 `alpha` 不透明度，得到毛玻璃底色。
fn solidify(c: Color32, under: (u8, u8, u8), alpha: u8, mix_under: f32) -> Color32 {
    let a = c.a().max(1) as f32;
    let un_r = (c.r() as f32 * 255.0 / a).clamp(0.0, 255.0);
    let un_g = (c.g() as f32 * 255.0 / a).clamp(0.0, 255.0);
    let un_b = (c.b() as f32 * 255.0 / a).clamp(0.0, 255.0);
    let m = mix_under.clamp(0.0, 1.0);
    let r = un_r + (under.0 as f32 - un_r) * m;
    let g = un_g + (under.1 as f32 - un_g) * m;
    let b = un_b + (under.2 as f32 - un_b) * m;
    premul(r as u8, g as u8, b as u8, alpha)
}

// ---------------------------------------------------------------------------
// 矢量网格：圆角渐变、方向性镜面边缘
// ---------------------------------------------------------------------------

/// 抗锯齿羽化宽度（逻辑像素）。自定义 `Mesh` 不经过 epaint 的圆角描边羽化，
/// 直接按几何边界输出会在斜边/圆角处产生阶梯锯齿；沿轮廓外扩一圈透明顶点做 1px 渐变即得到平滑边缘。
const EDGE_FEATHER: f32 = 0.85;

/// 按圆角半径自适应采样圆弧段数：小圆角（按钮/徽章）至少 8 段，卡片/窗口圆角最多 32 段，
/// 避免固定 6 段在 12–16px 圆角上出现可见的多边形折线。
fn corner_segments(radius: f32) -> usize {
    ((radius * 1.6).ceil() as usize).clamp(8, 32)
}

fn rounded_rect_perimeter(rect: Rect, radius: f32, seg: usize) -> Vec<Pos2> {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let seg = seg.max(1);
    let mut pts = Vec::with_capacity((seg + 1) * 4);
    let corners = [
        (rect.min.x + r, rect.min.y + r, std::f32::consts::PI, 1.5 * std::f32::consts::PI),
        (rect.max.x - r, rect.min.y + r, 1.5 * std::f32::consts::PI, 2.0 * std::f32::consts::PI),
        (rect.max.x - r, rect.max.y - r, 0.0, 0.5 * std::f32::consts::PI),
        (rect.min.x + r, rect.max.y - r, 0.5 * std::f32::consts::PI, std::f32::consts::PI),
    ];
    for (cx, cy, a0, a1) in corners {
        for k in 0..=seg {
            let a = a0 + (a1 - a0) * (k as f32 / seg as f32);
            pts.push(pos2(cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    pts
}

fn gradient_shape(rect: Rect, radius: f32, from: Color32, to: Color32, vertical: bool) -> Shape {
    let radius = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let seg = corner_segments(radius);
    let pts = rounded_rect_perimeter(rect, radius, seg);
    let fringe = rounded_rect_perimeter(rect.expand(EDGE_FEATHER), radius + EDGE_FEATHER, seg);
    let span = if vertical { rect.height() } else { rect.width() }.max(1.0);
    let color_at = |p: Pos2| -> Color32 {
        let t = if vertical {
            (p.y - rect.min.y) / span
        } else {
            (p.x - rect.min.x) / span
        };
        lerp_color(from, to, t)
    };
    let center = rect.center();
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: center,
        uv: WHITE_UV,
        color: color_at(center),
    });
    for pt in &pts {
        mesh.vertices.push(Vertex {
            pos: *pt,
            uv: WHITE_UV,
            color: color_at(*pt),
        });
    }
    for pt in &fringe {
        mesh.vertices.push(Vertex {
            pos: *pt,
            uv: WHITE_UV,
            color: CLEAR,
        });
    }
    let n = pts.len() as u32;
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.add_triangle(0, 1 + i, 1 + j);
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let bi = 1 + i;
        let bj = 1 + j;
        let fi = 1 + n + i;
        let fj = 1 + n + j;
        mesh.add_triangle(bi, bj, fi);
        mesh.add_triangle(bj, fj, fi);
    }
    Shape::mesh(mesh)
}

/// 方向性镜面亮边：沿圆周从左上受光面的 `rim_a` 渐变到右下背光面的 `rim_b`，
/// 并向玻璃内部柔和衰减（三层同心环），外缘再加一圈透明羽化环消除圆角锯齿。
fn rim_shape(rect: Rect, radius: f32, width: f32, rim_a: Color32, rim_b: Color32) -> Shape {
    let radius = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let width = width.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.5);
    let seg = corner_segments(radius);
    let outer_aa = rounded_rect_perimeter(rect.expand(EDGE_FEATHER), radius + EDGE_FEATHER, seg);
    let outer = rounded_rect_perimeter(rect, radius, seg);
    let mid = rounded_rect_perimeter(rect.shrink(width * 0.5), (radius - width * 0.5).max(0.0), seg);
    let inner = rounded_rect_perimeter(rect.shrink(width), (radius - width).max(0.0), seg);
    let n = outer.len();
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let color_at = |p: Pos2| -> Color32 {
        let u = ((p.x - rect.min.x) / w).clamp(0.0, 1.0);
        let v = ((p.y - rect.min.y) / h).clamp(0.0, 1.0);
        // 主光源在左上方；顶部与左侧边缘都受光，右下角最弱。
        let lit = (0.18 + (1.0 - u) * 0.37 + (1.0 - v) * 0.45).clamp(0.0, 1.0);
        lerp_color(rim_b, rim_a, lit.powf(1.8))
    };
    let mut mesh = Mesh::default();
    // 每条采样射线 4 个顶点：外羽化(透明) -> 外缘亮线 -> 柔和衰减层 -> 内缘(透明)。
    for i in 0..n {
        let c = color_at(outer[i]);
        mesh.vertices.push(Vertex {
            pos: outer_aa[i],
            uv: WHITE_UV,
            color: CLEAR,
        });
        mesh.vertices.push(Vertex {
            pos: outer[i],
            uv: WHITE_UV,
            color: c,
        });
        mesh.vertices.push(Vertex {
            pos: mid[i],
            uv: WHITE_UV,
            color: scale_alpha(c, 0.42),
        });
        mesh.vertices.push(Vertex {
            pos: inner[i],
            uv: WHITE_UV,
            color: CLEAR,
        });
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let a = (i * 4) as u32;
        let b = (j * 4) as u32;
        for ring in 0..3u32 {
            mesh.add_triangle(a + ring, b + ring, a + ring + 1);
            mesh.add_triangle(b + ring, b + ring + 1, a + ring + 1);
        }
    }
    Shape::mesh(mesh)
}

/// 生成一块玻璃材质的全部形状（投影、渐变底板、镜面高光、镜头反光条、内缘柔光、方向性亮边）。
/// 返回的 `Vec<Shape>` 可作为一个 `Shape::Vec` 一次性插入到内容之前。
pub fn glass_shapes(rect: Rect, radius: f32, spec: &MaterialSpec) -> Vec<Shape> {
    if rect.width() <= 0.5 || rect.height() <= 0.5 {
        return Vec::new();
    }
    let radius = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let cr = CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8);
    let mut shapes: Vec<Shape> = Vec::with_capacity(8);

    if spec.shadow.color.a() > 0 {
        shapes.push(Shape::Rect(spec.shadow.as_shape(rect, cr)));
    }
    // 底板：低对比度纵向渐变。
    shapes.push(gradient_shape(rect, radius, spec.top, spec.bottom, true));

    if spec.glass {
        // 顶部镜面高光带：模拟受光面在玻璃表面的柔和漫反射。
        if !spec.inset && spec.specular.a() > 0 && spec.sheen_cap > 0.0 {
            let h = (rect.height() * spec.sheen_frac).min(spec.sheen_cap);
            if h > 1.0 {
                let top_rect = Rect::from_min_size(rect.min, vec2(rect.width(), h));
                shapes.push(gradient_shape(
                    top_rect,
                    radius.min(h * 0.5),
                    spec.specular,
                    CLEAR,
                    true,
                ));
            }
        }
        // 内缘柔光/内阴影：液态玻璃为内部扩散柔光，嵌入材质为顶部内阴影。
        if spec.inner_glow.a() > 0 {
            let inset = 1.5;
            let w = (radius - inset).max(0.0);
            shapes.push(Shape::Rect(RectShape::new(
                rect.shrink(inset),
                CornerRadius::same(w.round().clamp(0.0, 255.0) as u8),
                CLEAR,
                Stroke::new(spec.bevel * 2.0, spec.inner_glow),
                StrokeKind::Inside,
            )));
        }
        // 方向性镜面/折射边缘。
        shapes.push(rim_shape(rect, radius, spec.bevel, spec.rim_a, spec.rim_b));
    } else {
        // 毛玻璃兜底：柔和细描边，无镜面高光与折射。
        shapes.push(Shape::Rect(RectShape::new(
            rect.shrink(0.5),
            CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8),
            CLEAR,
            Stroke::new(1.0_f32, spec.rim_a),
            StrokeKind::Inside,
        )));
    }
    shapes
}

/// 直接在指定矩形上绘制玻璃材质（内容绘制之前调用）。
pub fn paint_glass(painter: &Painter, rect: Rect, radius: f32, spec: &MaterialSpec) {
    let shapes = glass_shapes(rect, radius, spec);
    if !shapes.is_empty() {
        painter.add(Shape::Vec(shapes));
    }
}

/// 透明 Frame 包装：先分配布局并绘制内容，再把玻璃材质插入到内容背后的预留层。
/// 这样渐变与高光不会覆盖文字/图标，同时卡片高度仍由内容自动撑开。
pub fn glass_show<R>(
    ui: &mut Ui,
    spec: &MaterialSpec,
    radius: f32,
    margin: Margin,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    let painter = ui.painter().clone();
    let bg_idx = painter.add(Shape::Noop);
    let frame = egui::Frame::default().inner_margin(margin);
    let mut prepared = frame.begin(ui);
    let ret = add_contents(&mut prepared.content_ui);
    let content_rect = prepared.content_ui.min_rect();
    let rect = prepared.frame.widget_rect(content_rect);
    if ui.is_rect_visible(rect) {
        let shapes = glass_shapes(rect, radius, spec);
        if shapes.is_empty() {
            painter.set(bg_idx, Shape::Noop);
        } else {
            painter.set(bg_idx, Shape::Vec(shapes));
        }
    } else {
        painter.set(bg_idx, Shape::Noop);
    }
    let response = prepared.allocate_space(ui);
    InnerResponse::new(ret, response)
}

/// 低开销柔和径向光晕：若干同心半透明圆（预乘颜色按比例衰减），仅用于空状态/强调装饰。
pub fn soft_glow(painter: &Painter, center: Pos2, radius: f32, color: Color32) {
    let base_a = color.a().max(1) as f32;
    for step in (1..=5).rev() {
        let r = radius * step as f32 / 5.0;
        let alpha = (color.a() as f32 * (6 - step) as f32 / 18.0)
            .round()
            .clamp(0.0, 255.0) as u8;
        let k = alpha as f32 / base_a;
        let c = Color32::from_rgba_premultiplied(
            (color.r() as f32 * k).round() as u8,
            (color.g() as f32 * k).round() as u8,
            (color.b() as f32 * k).round() as u8,
            alpha,
        );
        painter.circle_filled(center, r, c);
    }
}

/// 供主题模块使用：把一个颜色画到矩形内的水平/垂直渐变（圆角）。
pub fn paint_rounded_gradient(
    painter: &Painter,
    rect: Rect,
    radius: f32,
    from: Color32,
    to: Color32,
    vertical: bool,
) {
    painter.add(gradient_shape(rect, radius, from, to, vertical));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_perimeter_uses_dense_segments_for_smooth_corners() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 120.0));
        let radius = 14.0;
        let pts = rounded_rect_perimeter(rect, radius, corner_segments(radius));
        assert!(
            pts.len() >= 4 * 20,
            "large card radius should use >=20 arc segments per corner, got {} points",
            pts.len()
        );
        let mut max_chord = 0.0f32;
        let per_corner = pts.len() / 4;
        for corner in 0..4 {
            let base = corner * per_corner;
            for k in 0..per_corner - 1 {
                max_chord = max_chord.max(pts[base + k].distance(pts[base + k + 1]));
            }
        }
        assert!(
            max_chord < 1.0,
            "arc chord {max_chord:.2}px is too coarse for a smooth 14px rounded corner"
        );
    }

    #[test]
    fn glass_shapes_include_transparent_feather_fringe_for_antialiasing() {
        let spec = GlassSystem::dark(true).panel;
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(320.0, 180.0));
        let shapes = glass_shapes(rect, 14.0, &spec);
        let mut feathered_meshes = 0;
        for shape in &shapes {
            if let Shape::Mesh(mesh) = shape {
                let has_clear = mesh.vertices.iter().any(|v| v.color.a() == 0);
                let has_opaque_like = mesh.vertices.iter().any(|v| v.color.a() > 0);
                if has_clear && has_opaque_like {
                    feathered_meshes += 1;
                }
            }
        }
        assert!(
            feathered_meshes >= 2,
            "gradient fill and directional rim should both carry an alpha feather fringe, got {feathered_meshes}"
        );
    }
}
