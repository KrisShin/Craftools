//! 统一视觉主题：Liquid Glass 材质接入、深色/浅色调色板、控件与文件类型配色。
//!
//! 材质参数集中在 `glass` 模块；本模块负责把调色板与材质系统绑定，并对外提供
//! 一致的玻璃卡片、胶囊标签、按钮、开关、输入框、进度条与 Toast 绘制组件，
//! 避免各页面自行拼装透明度与描边。

use eframe::egui;
use egui::{Color32, CornerRadius, Margin, Response, Stroke, Ui};
use craftools_icons::Icon;

use crate::glass::{self, tokens, Material, MaterialSpec};
use crate::icons::IconCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    #[allow(dead_code)]
    pub fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    #[allow(dead_code)]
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


/// 用户主题偏好：跟随系统、固定深色或固定浅色。
///
/// `config.theme` 继续使用字符串保存以兼容旧配置：`dark`/`light` 保持原语义，
/// 新增 `system`（同时接受 `auto`/`follow` 作为手写别名）。真正渲染使用的仍是解析后的
/// [`ThemeMode`]，这样调色板、DWM 亚克力与托盘/热键逻辑不需要关心偏好来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePreference {
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub fn from_config(s: &str) -> Self {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("light") {
            Self::Light
        } else if trimmed.eq_ignore_ascii_case("system")
            || trimmed.eq_ignore_ascii_case("auto")
            || trimmed.eq_ignore_ascii_case("follow")
        {
            Self::System
        } else {
            Self::Dark
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::System => Icon::Sparkles,
            Self::Dark => Icon::Moon,
            Self::Light => Icon::Sun,
        }
    }

    /// 将偏好结合系统当前浅色状态解析成实际渲染主题。
    pub fn resolve(self, system_is_light: bool) -> ThemeMode {
        match self {
            Self::System => {
                if system_is_light {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                }
            }
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Palette {
    pub bg: egui::Color32,
    pub surface: egui::Color32,
    pub surface_alt: egui::Color32,
    #[allow(dead_code)]
    pub surface_hover: egui::Color32,
    #[allow(dead_code)]
    pub border: egui::Color32,
    #[allow(dead_code)]
    pub border_strong: egui::Color32,
    pub text: egui::Color32,
    pub text_secondary: egui::Color32,
    pub text_muted: egui::Color32,
    pub accent: egui::Color32,
    /// 强调渐变末端色（品牌蓝 → 青紫），用于徽标、主按钮与装饰线。
    pub accent2: egui::Color32,
    pub accent_soft: egui::Color32,
    pub accent_text: egui::Color32,
    pub success: egui::Color32,
    pub success_soft: egui::Color32,
    pub warning: egui::Color32,
    pub warning_soft: egui::Color32,
    pub danger: egui::Color32,
    pub danger_soft: egui::Color32,
    pub icon_folder: egui::Color32,
    pub icon_image: egui::Color32,
    pub icon_video: egui::Color32,
    pub icon_code: egui::Color32,
    pub icon_doc: egui::Color32,
    pub icon_archive: egui::Color32,
    pub icon_app: egui::Color32,
    pub icon_file: egui::Color32,
    /// 主窗口玻璃底色（预乘 RGBA，透出 DWM 亚克力背景）
    pub glass_bg: egui::Color32,
    /// 卡片/面板玻璃底色（预乘 RGBA）
    pub glass_card: egui::Color32,
    /// 卡片与面板的微亮边缘描边
    pub glass_edge: egui::Color32,
    /// 玻璃外缘高光（边缘折射亮线）
    pub glass_rim: egui::Color32,
    /// 液态玻璃镜面高光色
    pub glass_specular: egui::Color32,
    /// 弹出层（下拉/提示）底色：比玻璃底更实，保证文字可读
    pub glass_popup: egui::Color32,
    /// 是否启用液态玻璃（关闭则使用普通毛玻璃兜底）
    pub liquid: bool,
    /// 统一的 Liquid Glass 材质系统（五类材质 + 交互态 + 嵌入态）。
    pub glass: glass::GlassSystem,
}

/// 无边框窗口的圆角半径（物理像素，与 `winutil` 窗口区域裁剪保持一致）。
pub const WINDOW_RADIUS: i32 = tokens::RADIUS_WINDOW as i32;

impl Palette {
    pub fn dark() -> Self {
        let accent = Color32::from_rgb(92, 136, 255);
        let accent2 = Color32::from_rgb(74, 154, 255);
        let glass = glass::GlassSystem::dark(true).with_accent(accent, accent2, true);
        Self {
            bg: Color32::from_rgb(12, 17, 29),
            surface: Color32::from_rgb(20, 27, 44),
            surface_alt: Color32::from_rgb(27, 36, 57),
            surface_hover: Color32::from_rgb(36, 48, 74),
            border: Color32::from_rgb(40, 53, 78),
            border_strong: Color32::from_rgb(64, 84, 122),
            text: Color32::from_rgb(238, 244, 255),
            text_secondary: Color32::from_rgb(174, 189, 214),
            text_muted: Color32::from_rgb(122, 139, 168),
            accent,
            accent2,
            accent_soft: Color32::from_rgb(35, 54, 98),
            accent_text: Color32::WHITE,
            success: Color32::from_rgb(52, 199, 123),
            success_soft: Color32::from_rgb(27, 66, 51),
            warning: Color32::from_rgb(246, 179, 82),
            warning_soft: Color32::from_rgb(78, 57, 30),
            danger: Color32::from_rgb(244, 100, 105),
            danger_soft: Color32::from_rgb(79, 38, 44),
            icon_folder: Color32::from_rgb(250, 190, 88),
            icon_image: Color32::from_rgb(96, 200, 190),
            icon_video: Color32::from_rgb(192, 132, 252),
            icon_code: Color32::from_rgb(112, 168, 255),
            icon_doc: Color32::from_rgb(130, 180, 240),
            icon_archive: Color32::from_rgb(232, 152, 118),
            icon_app: Color32::from_rgb(122, 205, 140),
            icon_file: Color32::from_rgb(150, 166, 192),
            glass_bg: glass.window.top,
            glass_card: glass.panel.top,
            glass_edge: glass::premul(150, 180, 230, 90),
            glass_rim: glass.window.rim_a,
            glass_specular: glass.window.specular,
            glass_popup: glass::premul(20, 27, 44, 236),
            liquid: true,
            glass,
        }
    }

    pub fn light() -> Self {
        let accent = Color32::from_rgb(48, 100, 242);
        let accent2 = Color32::from_rgb(60, 140, 250);
        let glass = glass::GlassSystem::light(true).with_accent(accent, accent2, false);
        Self {
            bg: Color32::from_rgb(241, 245, 252),
            surface: Color32::WHITE,
            surface_alt: Color32::from_rgb(247, 250, 255),
            surface_hover: Color32::from_rgb(232, 240, 253),
            border: Color32::from_rgb(218, 227, 242),
            border_strong: Color32::from_rgb(185, 200, 224),
            text: Color32::from_rgb(26, 36, 56),
            text_secondary: Color32::from_rgb(82, 98, 126),
            text_muted: Color32::from_rgb(126, 142, 168),
            accent,
            accent2,
            accent_soft: Color32::from_rgb(224, 234, 255),
            accent_text: Color32::WHITE,
            success: Color32::from_rgb(22, 163, 96),
            success_soft: Color32::from_rgb(222, 246, 233),
            warning: Color32::from_rgb(202, 130, 22),
            warning_soft: Color32::from_rgb(254, 243, 222),
            danger: Color32::from_rgb(220, 62, 72),
            danger_soft: Color32::from_rgb(254, 232, 234),
            icon_folder: Color32::from_rgb(224, 152, 36),
            icon_image: Color32::from_rgb(20, 158, 148),
            icon_video: Color32::from_rgb(147, 82, 220),
            icon_code: Color32::from_rgb(45, 108, 223),
            icon_doc: Color32::from_rgb(74, 124, 190),
            icon_archive: Color32::from_rgb(205, 113, 72),
            icon_app: Color32::from_rgb(34, 150, 78),
            icon_file: Color32::from_rgb(120, 136, 162),
            glass_bg: glass.window.top,
            glass_card: glass.panel.top,
            glass_edge: glass::premul(170, 190, 225, 120),
            glass_rim: glass.window.rim_a,
            glass_specular: glass.window.specular,
            glass_popup: glass::premul(247, 249, 253, 248),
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

    /// 切换液态玻璃 / 普通毛玻璃：前者为通透玻璃 + 方向性高光与折射，后者作为兜底更不透明、低高光。
    pub fn with_liquid(mut self, liquid: bool) -> Self {
        self.liquid = liquid;
        let dark = self.liquid_dark();
        self.glass = if dark {
            glass::GlassSystem::dark(liquid).with_accent(self.accent, self.accent2, true)
        } else {
            glass::GlassSystem::light(liquid).with_accent(self.accent, self.accent2, false)
        };
        // 同步旧字段，保持与既有调试/绘制路径一致。
        self.glass_bg = self.glass.window.top;
        self.glass_card = self.glass.panel.top;
        self.glass_edge = if liquid {
            self.glass.panel.rim_b
        } else if dark {
            Color32::from_rgb(40, 53, 78)
        } else {
            Color32::from_rgb(218, 227, 242)
        };
        self.glass_rim = self.glass.window.rim_a;
        self.glass_specular = self.glass.window.specular;
        self.glass_popup = if liquid {
            if dark {
                glass::premul(20, 27, 44, 244)
            } else {
                glass::premul(247, 249, 253, 248)
            }
        } else if dark {
            Color32::from_rgba_premultiplied(18, 25, 42, 250)
        } else {
            Color32::from_rgba_premultiplied(240, 243, 248, 250)
        };
        self
    }

    fn liquid_dark(&self) -> bool {
        (self.bg.r() as u32 + self.bg.g() as u32 + self.bg.b() as u32) / 3 < 128
    }

    pub fn material(&self, m: Material) -> &MaterialSpec {
        self.glass.get(m)
    }
}

/// 将调色板与 Liquid Glass 圆角/间距/字体层级应用到 egui 全局视觉样式。
pub fn apply(ctx: &egui::Context, p: &Palette) {
    let mut style = (*ctx.style()).clone();
    let lum = (p.bg.r() as u32 + p.bg.g() as u32 + p.bg.b() as u32) / 3;
    let dark = lum < 128;
    style.visuals.dark_mode = dark;
    style.visuals.panel_fill = p.glass_bg;
    style.visuals.window_fill = p.glass_popup;
    style.visuals.faint_bg_color = p.surface_alt;
    style.visuals.extreme_bg_color = p.surface_alt;
    style.visuals.text_edit_bg_color = Some(if dark {
        Color32::from_rgb(16, 22, 38)
    } else {
        Color32::from_rgb(244, 247, 252)
    });
    style.visuals.code_bg_color = p.surface_alt;
    style.visuals.window_corner_radius = CornerRadius::same(tokens::RADIUS_PANEL);
    style.visuals.menu_corner_radius = CornerRadius::same(tokens::RADIUS_CARD);
    style.visuals.window_stroke = Stroke::new(1.0_f32, p.glass_edge);
    style.visuals.widgets.inactive.bg_fill = p.glass.control.bottom;
    style.visuals.widgets.inactive.weak_bg_fill = p.glass.control.bottom;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.glass.control.rim_a);
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_secondary);
    style.visuals.widgets.inactive.corner_radius = CornerRadius::same(tokens::RADIUS_CONTROL);
    style.visuals.widgets.hovered.bg_fill = p.glass.control_hover.bottom;
    style.visuals.widgets.hovered.weak_bg_fill = p.glass.control_hover.bottom;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.glass.control_hover.rim_a);
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    style.visuals.widgets.hovered.corner_radius = CornerRadius::same(tokens::RADIUS_CONTROL);
    style.visuals.widgets.active.bg_fill = p.glass.control_active.bottom;
    style.visuals.widgets.active.weak_bg_fill = p.glass.control_active.bottom;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    style.visuals.widgets.active.corner_radius = CornerRadius::same(tokens::RADIUS_CONTROL);
    style.visuals.widgets.open.bg_fill = p.glass.control_hover.bottom;
    style.visuals.widgets.open.weak_bg_fill = p.glass.control_hover.bottom;
    style.visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, p.glass.control_hover.rim_a);
    style.visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, p.text);
    style.visuals.widgets.open.corner_radius = CornerRadius::same(tokens::RADIUS_CONTROL);
    style.visuals.selection.bg_fill = p.accent_soft;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    style.visuals.warn_fg_color = p.warning;
    style.visuals.error_fg_color = p.danger;
    style.visuals.override_text_color = Some(p.text);
    style.visuals.weak_text_color = Some(p.text_muted);
    // 弹出菜单 / 下拉框 / 工具提示（egui Frame::menu / Frame::popup / Tooltip 共用）：
    // 使用悬浮层投影、圆角与更实的玻璃底色，保证浮在内容之上时的层次与可读性。
    style.visuals.window_shadow = p.glass.floating.shadow;
    style.visuals.popup_shadow = p.glass.floating.shadow;
    style.spacing.menu_margin = Margin::same(6);
    style.spacing.tooltip_width = 360.0;
    style.spacing.item_spacing = egui::vec2(tokens::SPACE_SM, 6.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::proportional(13.0),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::proportional(13.0),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::proportional(11.0),
    );
    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::proportional(19.0),
    );
    ctx.set_style(style);
}

/// 柔和径向光晕（空状态装饰，几层同心半透明圆，开销极低）。
pub fn soft_glow(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: egui::Color32) {
    glass::soft_glow(painter, center, radius, color);
}

/// 竖向圆角渐变矩形。
pub fn gradient_rounded_rect_v(
    painter: &egui::Painter,
    rect: egui::Rect,
    radius: f32,
    from: egui::Color32,
    to: egui::Color32,
) {
    glass::paint_rounded_gradient(painter, rect, radius, from, to, true);
}

/// 在主窗口最底层绘制整窗液态玻璃底板（圆角 + 纵深渐变 + 顶部镜面高光 + 方向性折射亮边）。
/// `opacity` 为窗口出入场淡入淡出系数。
pub fn paint_window_glass(ctx: &egui::Context, p: &Palette, opacity: f32) {
    let rect = ctx.screen_rect();
    let ppp = ctx.pixels_per_point().max(0.1);
    let radius = (WINDOW_RADIUS as f32 / ppp)
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);
    let mut painter = ctx.layer_painter(egui::LayerId::background());
    painter.set_opacity(opacity.clamp(0.0, 1.0));
    let shapes = glass::glass_shapes(rect, radius, &p.glass.window);
    if !shapes.is_empty() {
        painter.add(egui::Shape::Vec(shapes));
    }
}

/// 固定行高的横向居中布局：避免 `ui.horizontal` 以交互高度为基准导致文字、图标与按钮
/// 垂直错位（egui 的固定高度行内容必须显式按中心线对齐）。
pub fn centered_row<R>(
    ui: &mut Ui,
    height: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            add_contents(ui)
        },
    )
    .inner
}

/// 统一的玻璃卡片容器：材质由 `Material` 决定，内容自动排版在玻璃之上。
pub fn glass_card<R>(
    ui: &mut Ui,
    p: &Palette,
    material: Material,
    radius: f32,
    margin: Margin,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    let spec = p.material(material).clone();
    glass::glass_show(ui, &spec, radius, margin, add_contents)
}

/// 对材质各组件的预乘颜色按比例淡化（用于空闲态图标按钮等低存在感控件）。
pub fn fade_spec(spec: &MaterialSpec, k: f32) -> MaterialSpec {
    let mut s = spec.clone();
    s.top = glass::scale_alpha(s.top, k);
    s.bottom = glass::scale_alpha(s.bottom, k);
    s.specular = glass::scale_alpha(s.specular, k);
    s.rim_a = glass::scale_alpha(s.rim_a, k);
    s.rim_b = glass::scale_alpha(s.rim_b, k);
    s.inner_glow = glass::scale_alpha(s.inner_glow, k);
    s.tint = glass::scale_alpha(s.tint, k);
    s.shadow.color = glass::scale_alpha(s.shadow.color, k);
    s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
}

/// 统一的玻璃按钮：主按钮使用强调色玻璃，次按钮/幽灵按钮使用交互控件玻璃。
pub fn button(
    ui: &mut Ui,
    icons: Option<&mut IconCache>,
    icon: Option<Icon>,
    text: &str,
    p: &Palette,
    kind: ButtonKind,
) -> Response {
    button_impl(ui, icons, icon, text, p, kind, true)
}

/// 支持禁用态的玻璃按钮；禁用时淡化材质、不响应点击，仅保留悬停提示。
pub fn button_enabled(
    ui: &mut Ui,
    icons: Option<&mut IconCache>,
    icon: Option<Icon>,
    text: &str,
    p: &Palette,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    button_impl(ui, icons, icon, text, p, kind, enabled)
}

fn button_impl(
    ui: &mut Ui,
    icons: Option<&mut IconCache>,
    icon: Option<Icon>,
    text: &str,
    p: &Palette,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    let ctx = ui.ctx().clone();
    let font = egui::FontId::proportional(13.0);
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_string(), font.clone(), p.text));
    let icon_px = 15.0;
    let icon_gap = if icon.is_some() { 7.0 } else { 0.0 };
    let pad_x = 14.0;
    let height = match kind {
        ButtonKind::Primary => 34.0,
        ButtonKind::Ghost => 28.0,
        _ => 32.0,
    };
    let width = (galley.size().x + pad_x * 2.0 + if icon.is_some() { icon_px + icon_gap } else { 0.0 })
        .max(if icon.is_some() { 64.0 } else { 44.0 });
    let size = egui::vec2(width.round(), height);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let hover_t = if enabled {
        ctx.animate_bool_with_time(resp.id.with("hover"), resp.hovered(), tokens::MOTION_FAST)
    } else {
        0.0
    };
    let press_t = if enabled {
        ctx.animate_bool_with_time(
            resp.id.with("press"),
            resp.is_pointer_button_down_on(),
            tokens::MOTION_FAST * 0.5,
        )
    } else {
        0.0
    };
    let (mut spec, fg, radius) = match kind {
        ButtonKind::Primary => {
            let base = p.glass.accent.clone();
            (base.hovered(hover_t).pressed(press_t), p.accent_text, tokens::RADIUS_CONTROL as f32)
        }
        ButtonKind::Secondary => {
            let base = p.glass.control.clone();
            let hov = p.glass.control_hover.clone();
            (base.mix(&hov, hover_t).pressed(press_t), p.text, tokens::RADIUS_CONTROL as f32)
        }
        ButtonKind::Ghost => {
            let base = fade_spec(&p.glass.control, 0.45);
            let hov = p.glass.control_hover.clone();
            (base.mix(&hov, hover_t).pressed(press_t), p.text_secondary, tokens::RADIUS_SMALL as f32 + 1.0)
        }
    };
    // 主按钮悬停时增加一点镜面强度，但不改变色相。
    if kind == ButtonKind::Primary && hover_t > 0.0 {
        spec = spec.hovered(hover_t * 0.4);
    }
    let fg = if enabled {
        fg
    } else {
        spec = fade_spec(&spec, 0.45);
        p.text_muted
    };
    glass::paint_glass(ui.painter(), rect, radius, &spec);

    let content_w = galley.size().x + icon_gap + if icon.is_some() { icon_px } else { 0.0 };
    let start_x = rect.center().x - content_w * 0.5;
    if let (Some(icons), Some(ic)) = (icons, icon) {
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(start_x + icon_px * 0.5, rect.center().y),
            egui::vec2(icon_px, icon_px),
        );
        icons.image_tinted(&ctx, ic, icon_px, fg).paint_at(ui, icon_rect);
    }
    let text_x = start_x + if icon.is_some() { icon_px + icon_gap } else { 0.0 };
    ui.painter().text(
        egui::pos2(text_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        fg,
    );
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// 强调/次要按钮（保留既有接口）：主按钮用强调色玻璃，次按钮用交互控件玻璃。
pub fn accent_button(
    ui: &mut Ui,
    icons: &mut IconCache,
    icon: Icon,
    text: &str,
    p: &Palette,
    primary: bool,
) -> Response {
    let kind = if primary {
        ButtonKind::Primary
    } else {
        ButtonKind::Secondary
    };
    button(ui, Some(icons), Some(icon), text, p, kind)
}

/// 带禁用态的强调/次要按钮（用于不满足导出条件时置灰并保留提示）。
pub fn accent_button_enabled(
    ui: &mut Ui,
    icons: &mut IconCache,
    icon: Icon,
    text: &str,
    p: &Palette,
    primary: bool,
    enabled: bool,
) -> Response {
    let kind = if primary {
        ButtonKind::Primary
    } else {
        ButtonKind::Secondary
    };
    button_enabled(ui, Some(icons), Some(icon), text, p, kind, enabled)
}

/// 纯文字按钮（次要/危险/幽灵）。
pub fn text_button(ui: &mut Ui, text: &str, p: &Palette, kind: ButtonKind) -> Response {
    button(ui, None, None, text, p, kind)
}

/// 小型图标按钮：空闲态为淡化的玻璃控件，悬停时过渡到悬浮玻璃材质并增强高光。
pub fn icon_button(
    ui: &mut Ui,
    icons: &mut IconCache,
    icon: Icon,
    size: f32,
    p: &Palette,
    hover: &str,
) -> Response {
    let box_size = (size + 15.0).clamp(26.0, 34.0);
    icon_button_sized(ui, icons, icon, size, box_size, p, hover)
}

/// 指定外框尺寸的图标按钮，供顶栏等紧凑区域使用。
pub fn icon_button_sized(
    ui: &mut Ui,
    icons: &mut IconCache,
    icon: Icon,
    size: f32,
    box_size: f32,
    p: &Palette,
    hover: &str,
) -> Response {
    let ctx = ui.ctx().clone();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(box_size, box_size), egui::Sense::click());
    let hover_t = ctx.animate_bool_with_time(resp.id.with("hover"), resp.hovered(), tokens::MOTION_FAST);
    let press_t = ctx.animate_bool_with_time(
        resp.id.with("press"),
        resp.is_pointer_button_down_on(),
        tokens::MOTION_FAST * 0.5,
    );
    let idle = fade_spec(&p.glass.control, 0.55);
    let mut spec = idle.mix(&p.glass.control_hover, hover_t).pressed(press_t);
    if hover_t > 0.0 {
        spec.specular = glass::scale_alpha(spec.specular, 1.0 + hover_t * 0.4);
    }
    glass::paint_glass(ui.painter(), rect, tokens::RADIUS_SMALL as f32 + 1.0, &spec);
    let fg = glass::lerp_color(p.text_secondary, p.text, hover_t);
    let icon_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(size, size));
    icons.image_tinted(&ctx, icon, size, fg).paint_at(ui, icon_rect);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hover)
}

/// 液态玻璃开关：轨道在嵌入玻璃与强调色玻璃之间平滑过渡，圆形玻璃拨钮带投影与顶部高光。
#[allow(dead_code)]
pub fn glass_toggle(ui: &mut Ui, value: &mut bool, p: &Palette) -> Response {
    let ctx = ui.ctx().clone();
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(40.0, 22.0), egui::Sense::click());
    if resp.clicked() {
        *value = !*value;
        resp.mark_changed();
    }
    let t = ctx.animate_bool_with_time(resp.id.with("on"), *value, tokens::MOTION_BASE);
    let hov = if resp.hovered() { 0.45 } else { 0.0 };
    let off = p.glass.recessed.hovered(hov * 0.6);
    let on = p.glass.accent.hovered(hov * 0.5);
    let spec = off.mix(&on, t);
    glass::paint_glass(ui.painter(), rect, 11.0, &spec);

    let ease = 1.0 - (1.0 - t).powi(3);
    let cx = rect.min.x + 11.0 + (rect.width() - 22.0) * ease;
    let cy = rect.center().y;
    let r = 8.0;
    let knob_shadow = egui::Color32::from_black_alpha(56);
    ui.painter().circle_filled(egui::pos2(cx, cy + 1.4), r, knob_shadow);
    let knob = if p.liquid_dark() {
        Color32::from_rgb(246, 248, 255)
    } else {
        Color32::from_rgb(255, 255, 255)
    };
    ui.painter().circle_filled(egui::pos2(cx, cy), r, knob);
    // 顶部镜面高光 + 方向性边缘。
    ui.painter().circle_filled(
        egui::pos2(cx - 2.0, cy - 2.6),
        r * 0.52,
        glass::white_a(170),
    );
    ui.painter().circle_stroke(
        egui::pos2(cx, cy),
        r,
        Stroke::new(1.0_f32, glass::premul(150, 170, 210, 130)),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 带图标的液态玻璃复选行（用于排除规则等需要复用图标缓存的场景）。
pub fn glass_checkbox_with_icon(
    ui: &mut Ui,
    icons: &mut IconCache,
    value: &mut bool,
    text: &str,
    p: &Palette,
) -> Response {
    let ctx = ui.ctx().clone();
    // 先测量并分配，再按响应状态绘制，保证点击区域覆盖整行。
    let font = egui::FontId::proportional(12.0);
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_string(), font.clone(), p.text_secondary));
    let box_size = 18.0;
    let gap = 8.0;
    let width = box_size + gap + galley.size().x;
    let height = 24.0;
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    if resp.clicked() {
        *value = !*value;
        resp.mark_changed();
    }
    let t = ctx.animate_bool_with_time(resp.id.with("on"), *value, tokens::MOTION_BASE);
    let hover_t = ctx.animate_bool_with_time(resp.id.with("hover"), resp.hovered(), tokens::MOTION_FAST);
    let box_rect = egui::Rect::from_min_size(
        egui::pos2(rect.min.x, rect.center().y - box_size * 0.5),
        egui::vec2(box_size, box_size),
    );
    let off = p.glass.control.hovered(hover_t);
    let spec = off.mix(&p.glass.accent, t);
    glass::paint_glass(ui.painter(), box_rect, 6.0, &spec);
    if t > 0.02 {
        let icon_color = Color32::from_rgba_premultiplied(
            (255.0 * t).round() as u8,
            (255.0 * t).round() as u8,
            (255.0 * t).round() as u8,
            (255.0 * t).round() as u8,
        );
        let icon_rect = egui::Rect::from_center_size(box_rect.center(), egui::vec2(12.0, 12.0));
        icons.image_tinted(&ctx, Icon::Check, 12.0, icon_color).paint_at(ui, icon_rect);
    }
    let text_color = glass::lerp_color(p.text_secondary, p.text, t.max(hover_t * 0.6));
    ui.painter().text(
        egui::pos2(box_rect.max.x + gap, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        text_color,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 胶囊选择控件（分类标签、主题/唤醒模式选择）：选中态过渡到强调色玻璃胶囊。
pub fn glass_pill(
    ui: &mut Ui,
    icons: Option<&mut IconCache>,
    icon: Option<Icon>,
    label: &str,
    selected: bool,
    p: &Palette,
    height: f32,
) -> Response {
    let ctx = ui.ctx().clone();
    let font = egui::FontId::proportional(12.5);
    let galley = ui.fonts(|f| f.layout_no_wrap(label.to_string(), font.clone(), p.text));
    let icon_px = 14.0;
    let icon_gap = if icon.is_some() { 7.0 } else { 0.0 };
    let pad_x = 13.0;
    let width = (galley.size().x + pad_x * 2.0 + if icon.is_some() { icon_px + icon_gap } else { 0.0 })
        .max(if icon.is_some() { 56.0 } else { 40.0 });
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let sel_t = ctx.animate_bool_with_time(resp.id.with("sel"), selected, tokens::MOTION_BASE);
    let hover_t = ctx.animate_bool_with_time(resp.id.with("hover"), resp.hovered(), tokens::MOTION_FAST);
    let press_t = ctx.animate_bool_with_time(
        resp.id.with("press"),
        resp.is_pointer_button_down_on(),
        tokens::MOTION_FAST * 0.5,
    );
    let idle = p.glass.control.hovered(hover_t * 0.85);
    let active = p.glass.accent.hovered(hover_t * 0.5);
    let spec = idle.mix(&active, sel_t).pressed(press_t);
    glass::paint_glass(ui.painter(), rect, height * 0.5, &spec);

    let fg = glass::lerp_color(p.text_secondary, p.accent_text, sel_t);
    let content_w =
        galley.size().x + if icon.is_some() { icon_px + icon_gap } else { 0.0 };
    let start_x = rect.center().x - content_w * 0.5;
    if let (Some(icons), Some(ic)) = (icons, icon) {
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(start_x + icon_px * 0.5, rect.center().y),
            egui::vec2(icon_px, icon_px),
        );
        icons.image_tinted(&ctx, ic, icon_px, fg).paint_at(ui, icon_rect);
    }
    let text_x = start_x + if icon.is_some() { icon_px + icon_gap } else { 0.0 };
    ui.painter().text(
        egui::pos2(text_x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 液态玻璃滑块（帧率等数值输入）：嵌入玻璃轨道 + 强调渐变填充 + 圆形玻璃拨钮。
pub fn glass_slider(
    ui: &mut Ui,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    width: f32,
    suffix: &str,
    p: &Palette,
) -> Response {
    let ctx = ui.ctx().clone();
    let (rect, mut resp) =
        ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::click_and_drag());
    let (lo, hi) = (*range.start(), *range.end());
    let span = hi.saturating_sub(lo).max(1) as f32;
    let label_w = 56.0;
    let track_rect = egui::Rect::from_min_size(
        egui::pos2(rect.min.x, rect.center().y - 4.0),
        egui::vec2((width - label_w - 8.0).max(60.0), 8.0),
    );
    if resp.clicked() || resp.dragged() {
        if let Some(pos) = ui.ctx().pointer_interact_pos() {
            let t = ((pos.x - track_rect.min.x) / track_rect.width()).clamp(0.0, 1.0);
            let new_val = (lo as f32 + t * span).round() as u32;
            if new_val != *value {
                *value = new_val.clamp(lo, hi);
                resp.mark_changed();
            }
        }
    }
    let t = (*value).clamp(lo, hi).saturating_sub(lo) as f32 / span;
    let hot = resp.hovered() || resp.dragged();
    let hover_t = ctx.animate_bool_with_time(resp.id.with("hover"), hot, tokens::MOTION_FAST);
    let track_spec = p.glass.recessed.hovered(hover_t * 0.4);
    glass::paint_glass(ui.painter(), track_rect, 4.0, &track_spec);
    let fill_w = (track_rect.width() * t).max(if t > 0.0 { 8.0 } else { 0.0 });
    if fill_w > 0.5 {
        let fill_rect = egui::Rect::from_min_size(
            track_rect.min,
            egui::vec2(fill_w.min(track_rect.width()), 8.0),
        );
        glass::paint_rounded_gradient(
            ui.painter(),
            fill_rect,
            4.0,
            p.glass.accent.top,
            p.glass.accent.bottom,
            false,
        );
    }
    let cx = track_rect.min.x + track_rect.width() * t;
    let cy = track_rect.center().y;
    let r = 6.5 + hover_t * 0.8;
    ui.painter().circle_filled(egui::pos2(cx, cy + 1.4), r, egui::Color32::from_black_alpha(56));
    let knob = if p.liquid_dark() {
        Color32::from_rgb(245, 247, 255)
    } else {
        Color32::WHITE
    };
    ui.painter().circle_filled(egui::pos2(cx, cy), r, knob);
    ui.painter().circle_filled(
        egui::pos2(cx - r * 0.25, cy - r * 0.3),
        r * 0.5,
        glass::white_a(170),
    );
    ui.painter().circle_stroke(
        egui::pos2(cx, cy),
        r,
        Stroke::new(1.5_f32, p.accent),
    );
    ui.painter().text(
        egui::pos2(rect.max.x, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        format!("{}{}", (*value).clamp(lo, hi), suffix),
        egui::FontId::proportional(11.5),
        p.text_secondary,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 液态玻璃进度条：嵌入玻璃轨道 + 强调色渐变填充 + 顶部镜面高光，可选百分比文字。
pub fn progress_bar(ui: &mut Ui, ratio: f32, width: f32, show_percentage: bool, p: &Palette) {
    let ratio = ratio.clamp(0.0, 1.0);
    let height = 18.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let pct_w = if show_percentage { 42.0 } else { 0.0 };
    let bar_w = (width - pct_w).max(8.0);
    let bar_rect = egui::Rect::from_min_size(
        egui::pos2(rect.min.x, rect.center().y - 4.0),
        egui::vec2(bar_w, 8.0),
    );
    let spec = fade_spec(&p.glass.recessed, 1.0);
    glass::paint_glass(ui.painter(), bar_rect, 4.0, &spec);
    let fill_w = (bar_w * ratio).max(if ratio > 0.0 { 8.0 } else { 0.0 });
    if fill_w > 0.5 {
        let fill_rect = egui::Rect::from_min_size(bar_rect.min, egui::vec2(fill_w.min(bar_w), 8.0));
        let accent_spec = p.glass.accent.clone();
        // 使用强调材质的渐变底色 + 简化高光（窄条不做多层边缘）。
        glass::paint_rounded_gradient(
            ui.painter(),
            fill_rect,
            4.0,
            accent_spec.top,
            accent_spec.bottom,
            false,
        );
        let shine = egui::Rect::from_min_size(
            egui::pos2(fill_rect.min.x + 1.5, fill_rect.min.y + 1.0),
            egui::vec2((fill_rect.width() - 3.0).max(0.0), 2.4),
        );
        if shine.width() > 0.5 {
            glass::paint_rounded_gradient(
                ui.painter(),
                shine,
                1.2,
                glass::white_a(70),
                glass::CLEAR,
                false,
            );
        }
    }
    if show_percentage {
        ui.painter().text(
            egui::pos2(rect.max.x, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            format!("{:.0}%", ratio * 100.0),
            egui::FontId::proportional(11.0),
            p.text_secondary,
        );
    }
}

/// 液态玻璃输入框（单行 / 多行）：嵌入玻璃底板、悬停提亮、聚焦时边缘过渡到强调色并带内发光。
/// 返回内部 `TextEdit` 的响应，保留 `changed()` / `lost_focus()` 等既有行为。
pub fn glass_text_edit(
    ui: &mut Ui,
    p: &Palette,
    id_salt: &str,
    value: &mut String,
    hint: &str,
    width: f32,
    rows: usize,
) -> Response {
    let ctx = ui.ctx().clone();
    let id = ui.make_persistent_id(("craftools_glass_edit", id_salt));
    let painter = ui.painter().clone();
    let bg_idx = painter.add(egui::Shape::Noop);
    let margin = Margin::symmetric(10, if rows > 1 { 7 } else { 6 });
    let frame = egui::Frame::default().inner_margin(margin);
    let mut prepared = frame.begin(ui);
    let resp = {
        let child = &mut prepared.content_ui;
        if rows > 1 {
            child.add(
                egui::TextEdit::multiline(value)
                    .id(id)
                    .frame(false)
                    .hint_text(hint)
                    .desired_rows(rows)
                    .desired_width(width),
            )
        } else {
            child.add(
                egui::TextEdit::singleline(value)
                    .id(id)
                    .frame(false)
                    .hint_text(hint)
                    .desired_width(width),
            )
        }
    };
    let content_rect = prepared.content_ui.min_rect();
    let rect = prepared.frame.widget_rect(content_rect);
    let focus_t = ctx.animate_bool_with_time(id.with("focus"), resp.has_focus(), tokens::MOTION_FAST);
    let hover_t = ctx.animate_bool_with_time(id.with("hover"), resp.hovered(), tokens::MOTION_FAST);
    let mut spec = p.glass.recessed.clone();
    if hover_t > 0.0 {
        spec = spec.hovered(hover_t * 0.35);
    }
    if focus_t > 0.0 {
        let accent_rim = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 205);
        let accent_soft = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 90);
        spec.rim_a = glass::lerp_color(spec.rim_a, accent_rim, focus_t);
        spec.rim_b = glass::lerp_color(spec.rim_b, accent_soft, focus_t * 0.85);
        let glow = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 46);
        spec.inner_glow = glass::lerp_color(spec.inner_glow, glow, focus_t * 0.7);
        spec.bevel += 0.5 * focus_t;
    }
    let shapes = glass::glass_shapes(rect, tokens::RADIUS_CONTROL as f32, &spec);
    painter.set(bg_idx, egui::Shape::Vec(shapes));
    let _ = prepared.allocate_space(ui);
    resp
}

/// 圆角胶囊徽章：玻璃胶囊底 + 顶部高光 + 与前景同色的边缘，宽度按实际文字排版计算。
pub fn badge(ui: &mut Ui, text: &str, fg: egui::Color32, bg: egui::Color32) {
    badge_sized(
        ui,
        text,
        fg,
        bg,
        BadgeStyle {
            font_size: 11.0,
            pad_x: 16.0,
            pad_y: 8.0,
            min_h: 20.0,
            max_h: 26.0,
        },
    );
}

/// 紧凑徽章：状态栏/页脚使用，字号与内边距更小。
pub fn badge_small(ui: &mut Ui, text: &str, fg: egui::Color32, bg: egui::Color32) {
    badge_sized(
        ui,
        text,
        fg,
        bg,
        BadgeStyle {
            font_size: 10.0,
            pad_x: 12.0,
            pad_y: 5.0,
            min_h: 17.0,
            max_h: 20.0,
        },
    );
}

struct BadgeStyle {
    font_size: f32,
    pad_x: f32,
    pad_y: f32,
    min_h: f32,
    max_h: f32,
}

fn badge_sized(ui: &mut Ui, text: &str, fg: egui::Color32, bg: egui::Color32, style: BadgeStyle) {
    let BadgeStyle {
        font_size,
        pad_x,
        pad_y,
        min_h,
        max_h,
    } = style;
    let font = egui::FontId::proportional(font_size);
    let galley = ui.fonts(|f| f.layout_no_wrap(text.to_string(), font.clone(), fg));
    let width = (galley.size().x + pad_x * 2.0).max(30.0);
    let height = (galley.size().y + pad_y).clamp(min_h, max_h);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::empty());
    let radius = height * 0.5;
    ui.painter().rect_filled(rect, CornerRadius::same(radius as u8), bg);
    // 顶部柔和镜面高光。
    let top = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), height * 0.52));
    gradient_rounded_rect_v(
        ui.painter(),
        top,
        radius.min(height * 0.26),
        glass::white_a(24),
        glass::CLEAR,
    );
    ui.painter().rect_stroke(
        rect.shrink(0.5),
        CornerRadius::same(radius as u8),
        Stroke::new(1.0_f32, glass::scale_alpha(fg, 0.32)),
        egui::epaint::StrokeKind::Inside,
    );
    ui.painter().galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        fg,
    );
}

/// 分组卡片标题：小型玻璃图标底座 + 标题 + 可选副标题。
pub fn section_header(
    ui: &mut Ui,
    icons: &mut IconCache,
    icon: Icon,
    title: &str,
    subtitle: &str,
    p: &Palette,
) {
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        let (chip, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::empty());
        let spec = p.glass.control_active.clone();
        glass::paint_glass(ui.painter(), chip, 8.0, &spec);
        let icon_rect = egui::Rect::from_center_size(chip.center(), egui::vec2(15.0, 15.0));
        icons.image_tinted(&ctx, icon, 15.0, p.accent).paint_at(ui, icon_rect);
        ui.label(egui::RichText::new(title).strong().size(14.5).color(p.text));
        if !subtitle.is_empty() {
            ui.label(egui::RichText::new(subtitle).size(11.5).color(p.text_muted));
        }
    });
    ui.add_space(tokens::SPACE_XS);
}

/// 依据路径扩展名返回文件类型图标与配色。
pub fn file_icon(path: &std::path::Path, is_dir: bool, p: &Palette) -> (Icon, egui::Color32) {
    if is_dir {
        return (Icon::Folder, p.icon_folder);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "webp" | "tif" | "tiff" | "avif" | "svg" => {
            (Icon::Image, p.icon_image)
        }
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" => {
            (Icon::Video, p.icon_video)
        }
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "iso" => {
            (Icon::Archive, p.icon_archive)
        }
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "cpp" | "c" | "h" | "hpp" | "cs" | "java"
        | "go" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "sql" | "sh"
        | "ps1" | "bat" => (Icon::Code, p.icon_code),
        "txt" | "md" | "doc" | "docx" | "pdf" | "xls" | "xlsx" | "ppt" | "pptx" | "csv" | "log"
        | "ini" | "cfg" => (Icon::Doc, p.icon_doc),
        "exe" | "msi" | "lnk" | "app" | "url" => (Icon::App, p.icon_app),
        _ => (Icon::File, p.icon_file),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquid_glass_is_more_translucent_than_frosted_glass() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let liquid = Palette::for_mode(mode).with_liquid(true);
            let frosted = Palette::for_mode(mode).with_liquid(false);
            assert!(liquid.glass_bg.a() < frosted.glass_bg.a());
            assert!(liquid.glass_card.a() < frosted.glass_card.a());
        }
    }

    #[test]
    fn every_material_layer_has_distinct_visual_weight() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = Palette::for_mode(mode);
            let window = p.material(Material::Window);
            let panel = p.material(Material::Panel);
            let floating = p.material(Material::Floating);
            // 主窗口底板最完整，面板是叠在其上的更轻透明层，悬浮层最实，保证层次与可读性。
            assert!(panel.bottom.a() < window.bottom.a());
            assert!(window.bottom.a() < floating.bottom.a());
            // 悬浮层投影比普通面板更重，用于表达空间高度。
            assert!(floating.shadow.blur > panel.shadow.blur);
            // 嵌入材质使用反向受光（底部亮边），与凸起控件区分。
            assert!(p.material(Material::Recessed).inset);
            assert!(p.material(Material::Recessed).rim_b.a() > p.material(Material::Recessed).rim_a.a());
        }
    }

    #[test]
    fn frosted_fallback_disables_specular_and_opacifies_materials() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let liquid = Palette::for_mode(mode).with_liquid(true);
            let frosted = Palette::for_mode(mode).with_liquid(false);
            for m in [
                Material::Window,
                Material::Panel,
                Material::Floating,
                Material::Control,
                Material::ControlHover,
                Material::ControlActive,
                Material::Recessed,
            ] {
                assert!(liquid.material(m).glass);
                assert!(!frosted.material(m).glass);
                assert_eq!(frosted.material(m).specular.a(), 0);
                assert!(liquid.material(m).bottom.a() < frosted.material(m).bottom.a());
            }
        }
    }

    #[test]
    fn liquid_glass_window_and_panels_stay_translucent_enough_to_reveal_desktop() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let liquid = Palette::for_mode(mode).with_liquid(true);
            let window = liquid.material(Material::Window).bottom.a() as f32 / 255.0;
            let panel = liquid.material(Material::Panel).bottom.a() as f32 / 255.0;
            let floating = liquid.material(Material::Floating).bottom.a() as f32 / 255.0;
            // 提高可读性后主窗口叠加仍保留约 15% 以上透出桌面，避免退化成完全不透明实色面板；
            // 用户反馈“太透看不清”，因此阈值从 0.72 放宽到 0.88，同时窗口底板不高于 0.70。
            let combined = 1.0 - (1.0 - window) * (1.0 - panel);
            assert!(combined < 0.88, "{mode:?}: combined opacity {combined}");
            assert!(window <= 0.70, "{mode:?}: window alpha {window}");
            assert!(
                floating < 0.88,
                "{mode:?}: floating layer should stay glassy, alpha={floating}"
            );
        }
    }

    #[test]
    fn directional_rim_is_brighter_on_the_lit_side_than_the_shadow_side() {
        let p = Palette::dark();
        let panel = p.material(Material::Panel);
        assert!(panel.rim_a.a() > panel.rim_b.a());
        // 悬停提亮只增强高光与受光边缘，不改变 alpha 结构。
        let hovered = panel.hovered(1.0);
        assert!(hovered.rim_a.a() >= panel.rim_a.a());
        assert!(hovered.specular.a() >= panel.specular.a());
        let pressed = hovered.pressed(1.0);
        assert!(pressed.top.r() <= hovered.top.r());
    }

    #[test]
    fn glass_shapes_include_shadow_fill_and_directional_rim() {
        let p = Palette::dark();
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 120.0));
        let shapes = glass::glass_shapes(rect, 14.0, p.material(Material::Floating));
        // 投影 + 渐变底板 + 顶部柔和镜面高光 + 内缘柔光 + 方向性亮边（已去掉夸张的镜头反光条）。
        assert_eq!(shapes.len(), 5, "shapes={}", shapes.len());
        let tiny = glass::glass_shapes(
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(0.0, 0.0)),
            14.0,
            p.material(Material::Panel),
        );
        assert!(tiny.is_empty());
    }

    #[test]
    fn popups_menus_and_tooltips_inherit_floating_liquid_glass_style() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = Palette::for_mode(mode);
            let ctx = egui::Context::default();
            apply(&ctx, &p);
            let style = ctx.style();
            // 弹层底色比悬浮玻璃更实，保证菜单/工具提示在内容之上可读。
            assert!(p.glass_popup.a() > p.material(Material::Floating).bottom.a());
            assert_eq!(style.visuals.window_fill, p.glass_popup);
            // 弹出层投影与悬浮玻璃一致，圆角使用卡片 Token。
            assert_eq!(style.visuals.popup_shadow.blur, p.glass.floating.shadow.blur);
            assert_eq!(style.visuals.popup_shadow.offset, p.glass.floating.shadow.offset);
            assert_eq!(style.visuals.menu_corner_radius, CornerRadius::same(tokens::RADIUS_CARD));
            assert_eq!(style.visuals.window_stroke, Stroke::new(1.0_f32, p.glass_edge));
        }
    }
}

#[cfg(test)]
mod preference_tests {
    use super::*;

    #[test]
    fn theme_preference_parses_legacy_and_system_values() {
        assert_eq!(ThemePreference::from_config("dark"), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_config("DARK"), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_config("light"), ThemePreference::Light);
        assert_eq!(ThemePreference::from_config(" Light "), ThemePreference::Light);
        assert_eq!(ThemePreference::from_config("system"), ThemePreference::System);
        assert_eq!(ThemePreference::from_config("auto"), ThemePreference::System);
        assert_eq!(ThemePreference::from_config("follow"), ThemePreference::System);
        assert_eq!(ThemePreference::from_config(""), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_config("unknown"), ThemePreference::Dark);
    }

    #[test]
    fn system_preference_resolves_to_registry_theme_while_explicit_stays_fixed() {
        assert_eq!(ThemePreference::System.resolve(true), ThemeMode::Light);
        assert_eq!(ThemePreference::System.resolve(false), ThemeMode::Dark);
        assert_eq!(ThemePreference::Dark.resolve(true), ThemeMode::Dark);
        assert_eq!(ThemePreference::Light.resolve(false), ThemeMode::Light);
    }

    #[test]
    fn theme_preference_strings_round_trip() {
        for pref in [
            ThemePreference::System,
            ThemePreference::Dark,
            ThemePreference::Light,
        ] {
            assert_eq!(ThemePreference::from_config(pref.as_str()), pref);
        }
    }
}
