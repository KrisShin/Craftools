//! 基础控件工具箱（立即模式，显式矩形）：按钮、图标按钮、胶囊、开关、复选、滑块、进度条、
//! 徽章与流式布局计算。
//!
//! 设计取舍：
//! - 控件外观与阶段 1 样式画廊保持同一套材质/字号/圆角口径（按钮 32 高、圆角 10、12.5 半粗体；
//!   徽章 22 高；进度条 6 高），因此旧画廊可直接替换为控件调用而观感不漂移。
//! - 所有可交互控件都经 `Ui::interact`：按下与抬起都落在控件内才算点击；点击非文本控件会在
//!   按下时清除文本编辑器焦点，符合桌面端「点别处即失焦」的预期。
//! - 禁用态不做命中，绘制时通过 `MaterialSpec::faded` 降低存在感；开关/复选/滑块把状态作为
//!   `&mut` 参数传入，调用方无需自建控件状态表。
//! - `flow_layout` 只计算词块/标签换行后的矩形，不涉及绘制，便于 OCR「大爆炸」词块区复用。

use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT;

use crate::color::Color;
use crate::icon::{icon_def, IconSlot};
use crate::input::CursorKind;
use crate::ui::{Rect, Response, TextAlign, Ui, WidgetId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Muted,
    Success,
    Warning,
    Danger,
    Accent,
}

fn semi() -> DWRITE_FONT_WEIGHT {
    DWRITE_FONT_WEIGHT(600)
}

fn normal() -> DWRITE_FONT_WEIGHT {
    DWRITE_FONT_WEIGHT(400)
}

/// 单行文本超宽时按容器宽度截断并加省略号；英文标签比中文长时避免溢出到相邻控件。
fn elide_text(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, max_w: f32) -> String {
    if max_w <= 12.0 || text.is_empty() {
        return String::new();
    }
    if ui.measure_raw(text, size, weight) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut probe: String = chars[..mid].iter().collect();
        probe.push('…');
        if ui.measure_raw(&probe, size, weight) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

/// 流式布局：按 `max_width` 从左到右排列 `items`（逻辑宽高），放不下换行。
/// 返回相对 (0,0) 的矩形列表与总高度；空列表高度为 0。
pub fn flow_layout(items: &[(f32, f32)], max_width: f32, gap_x: f32, gap_y: f32) -> (Vec<Rect>, f32) {
    let max_width = max_width.max(1.0);
    let mut rects = Vec::with_capacity(items.len());
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut row_h = 0.0f32;
    for (i, (w, h)) in items.iter().enumerate() {
        let (w, h) = (*w, *h);
        if i > 0 && x > 0.0 && x + w > max_width + 0.01 {
            x = 0.0;
            y += row_h + gap_y;
            row_h = 0.0;
        }
        rects.push(Rect::new(x, y, w, h));
        x += w + gap_x;
        row_h = row_h.max(h);
    }
    let total_h = if items.is_empty() { 0.0 } else { y + row_h };
    (rects, total_h)
}

impl<'a, 'b> Ui<'a, 'b> {
    fn clear_focus_on_press(&mut self, pressed_this_frame: bool) {
        if pressed_this_frame {
            self.state.focus = None;
        }
    }

    /// 玻璃按钮。`icon` 按 `icon.rs` 统一登记表解析尺寸与语义着色。
    #[allow(clippy::too_many_arguments)]
    pub fn button(
        &mut self,
        id: impl Into<WidgetId>,
        rect: Rect,
        label: &str,
        style: ButtonStyle,
        icon: Option<IconSlot>,
        enabled: bool,
    ) -> Response {
        let id = id.into();
        let it = self.interact(id, rect, enabled);
        self.clear_focus_on_press(it.pressed_this_frame && enabled);
        if it.hovered && enabled {
            self.state.cursor = CursorKind::Hand;
        }
        let p = self.palette;
        let (fg, mut spec) = match style {
            ButtonStyle::Primary => (p.accent_text, Some(p.glass.accent.clone())),
            ButtonStyle::Secondary => (p.text, Some(p.glass.control.clone())),
            ButtonStyle::Ghost => {
                let fg = if it.hovered && enabled { p.text } else { p.text_secondary };
                let spec = (it.hovered && enabled).then(|| p.glass.control.hovered(0.6));
                (fg, spec)
            }
            ButtonStyle::Danger => (p.accent_text, Some(p.glass.danger.clone())),
        };
        if let Some(s) = spec.as_mut() {
            if it.active && enabled {
                *s = s.pressed(1.0);
            } else if it.hovered && enabled && style != ButtonStyle::Primary && style != ButtonStyle::Danger {
                *s = s.hovered(1.0);
            } else if it.hovered && enabled {
                *s = s.hovered(0.5);
            }
            if !enabled {
                *s = s.faded(0.45);
            }
        }
        if let Some(s) = spec.as_ref() {
            let radius = (rect.h * 0.32).clamp(6.0, 10.0);
            self.glass(rect, radius, s);
        }
        let fg = if enabled { fg } else { fg.scale_alpha(0.45) };
        let tw = self.measure(label, 12.5, semi());
        let ic_size = icon.map(|s| icon_def(s).draw_size()).unwrap_or(0.0);
        let gap = if icon.is_some() { 6.0 } else { 0.0 };
        let total = tw + if icon.is_some() { ic_size + gap } else { 0.0 };
        let mut tx = rect.x + ((rect.w - total) * 0.5).max(4.0);
        let (_, cy) = rect.center();
        if let Some(slot) = icon {
            if enabled {
                self.icon_slot(slot, tx + ic_size * 0.5, cy);
            } else {
                let d = icon_def(slot);
                let c = d.color(self.palette).scale_alpha(0.45);
                self.icon(d.icon, tx + ic_size * 0.5, cy, d.draw_size(), c);
            }
            tx += ic_size + gap;
        }
        let ty = Ui::vtop(rect.y, rect.h, 12.5);
        self.text(label, Rect::new(tx, ty, tw + 12.0, 18.0), 12.5, semi(), fg, TextAlign::Leading);
        Response {
            rect,
            hovered: it.hovered && enabled,
            pressed: it.active && enabled,
            clicked: it.clicked && enabled,
            double_clicked: false,
            changed: it.clicked && enabled,
            focused: false,
            enabled,
        }
    }

    /// 方形图标按钮（28×28 基准，传入矩形可更大）。
    pub fn icon_button(&mut self, id: impl Into<WidgetId>, rect: Rect, slot: IconSlot, enabled: bool) -> Response {
        let id = id.into();
        let it = self.interact(id, rect, enabled);
        self.clear_focus_on_press(it.pressed_this_frame && enabled);
        if it.hovered && enabled {
            self.state.cursor = CursorKind::Hand;
        }
        let p = self.palette;
        let mut spec = if it.hovered && enabled {
            p.glass.control.hovered(1.0)
        } else {
            p.glass.control.clone()
        };
        if it.active && enabled {
            spec = spec.pressed(1.0);
        }
        if !enabled {
            spec = spec.faded(0.45);
        }
        let radius = (rect.w.min(rect.h) * 0.32).clamp(6.0, 10.0);
        self.glass(rect, radius, &spec);
        let (cx, cy) = rect.center();
        if enabled {
            self.icon_slot(slot, cx, cy);
        } else {
            let d = icon_def(slot);
            let c = d.color(p).scale_alpha(0.45);
            self.icon(d.icon, cx, cy, d.draw_size(), c);
        }
        Response {
            rect,
            hovered: it.hovered && enabled,
            pressed: it.active && enabled,
            clicked: it.clicked && enabled,
            double_clicked: false,
            changed: it.clicked && enabled,
            focused: false,
            enabled,
        }
    }

    /// 分类胶囊（选中态使用强调材质）。
    #[allow(clippy::too_many_arguments)]
    pub fn pill(
        &mut self,
        id: impl Into<WidgetId>,
        rect: Rect,
        label: &str,
        icon: Option<IconSlot>,
        active: bool,
    ) -> Response {
        self.pill_impl(id, rect, label, icon, active, false)
    }

    /// 不翻译标签的胶囊按钮（用于用户名、笔记标题等内容）。
    #[allow(clippy::too_many_arguments)]
    pub fn pill_raw(
        &mut self,
        id: impl Into<WidgetId>,
        rect: Rect,
        label: &str,
        icon: Option<IconSlot>,
        active: bool,
    ) -> Response {
        self.pill_impl(id, rect, label, icon, active, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn pill_impl(
        &mut self,
        id: impl Into<WidgetId>,
        rect: Rect,
        label: &str,
        icon: Option<IconSlot>,
        active: bool,
        raw: bool,
    ) -> Response {
        let id = id.into();
        let it = self.interact(id, rect, true);
        self.clear_focus_on_press(it.pressed_this_frame);
        if it.hovered {
            self.state.cursor = CursorKind::Hand;
        }
        let p = self.palette;
        // 选中的胶囊/单选按钮使用实心珊瑚橙 → 琥珀金渐变，配暖黑墨色文字与图标。
        let mut spec = if active { p.glass.accent.clone() } else { p.glass.control.clone() };
        if it.hovered && !active {
            spec = spec.hovered(1.0);
        }
        if it.active {
            spec = spec.pressed(1.0);
        }
        self.glass(rect, rect.h * 0.5, &spec);
        let fg = if active { p.accent_text } else { p.text_secondary };
        let tw = if raw { self.measure_raw(label, 12.5, normal()) } else { self.measure(label, 12.5, normal()) };
        let ic_size = icon.map(|s| icon_def(s).draw_size()).unwrap_or(0.0);
        let gap = if icon.is_some() { 5.0 } else { 0.0 };
        let total = tw + if icon.is_some() { ic_size + gap } else { 0.0 };
        let mut tx = rect.x + ((rect.w - total) * 0.5).max(6.0);
        let (_, cy) = rect.center();
        if let Some(slot) = icon {
            // 选中胶囊的图标使用与文字一致的暖黑墨色，保证渐变底上的高对比。
            let d = icon_def(slot);
            let color = if active { p.accent_text } else { d.color(p) };
            self.icon(d.icon, tx + ic_size * 0.5, cy, d.draw_size(), color);
            tx += ic_size + gap;
        }
        let ty = Ui::vtop(rect.y, rect.h, 12.5);
        let weight = if active { semi() } else { normal() };
        if raw {
            self.text_raw(label, Rect::new(tx, ty, tw + 8.0, 18.0), 12.5, weight, fg, TextAlign::Leading);
        } else {
            self.text(label, Rect::new(tx, ty, tw + 8.0, 18.0), 12.5, weight, fg, TextAlign::Leading);
        }
        Response {
            rect,
            hovered: it.hovered,
            pressed: it.active,
            clicked: it.clicked,
            double_clicked: false,
            changed: it.clicked,
            focused: false,
            enabled: true,
        }
    }

    /// 玻璃开关：点击切换 `value`。
    pub fn toggle(&mut self, id: impl Into<WidgetId>, rect: Rect, value: &mut bool) -> Response {
        let id = id.into();
        let it = self.interact(id, rect, true);
        self.clear_focus_on_press(it.pressed_this_frame);
        if it.hovered {
            self.state.cursor = CursorKind::Hand;
        }
        let p = self.palette;
        let mut spec = if *value { p.glass.accent.clone() } else { p.glass.control.clone() };
        if it.hovered {
            spec = spec.hovered(if *value { 0.5 } else { 1.0 });
        }
        if it.active {
            spec = spec.pressed(1.0);
        }
        self.glass(rect, rect.h * 0.5, &spec);
        let kr = (rect.h * 0.32).min(7.0);
        let kx = if *value { rect.right() - rect.h * 0.5 } else { rect.x + rect.h * 0.5 };
        let (_, cy) = rect.center();
        self.ellipse_fill(kx, cy, kr, kr, if *value { p.accent_text } else { p.text_muted });
        let changed = it.clicked;
        if changed {
            *value = !*value;
        }
        Response {
            rect,
            hovered: it.hovered,
            pressed: it.active,
            clicked: it.clicked,
            double_clicked: false,
            changed,
            focused: false,
            enabled: true,
        }
    }

    /// 复选：左侧 16×16 玻璃方框 + 右侧标签，点击整个矩形切换。
    pub fn checkbox(&mut self, id: impl Into<WidgetId>, rect: Rect, value: &mut bool, label: &str) -> Response {
        let id = id.into();
        let it = self.interact(id, rect, true);
        self.clear_focus_on_press(it.pressed_this_frame);
        if it.hovered {
            self.state.cursor = CursorKind::Hand;
        }
        let p = self.palette;
        let (_, cy) = rect.center();
        let box_rect = Rect::new(rect.x, cy - 8.0, 16.0, 16.0);
        let mut spec = if *value { p.glass.accent.clone() } else { p.glass.control.clone() };
        if it.hovered {
            spec = spec.hovered(if *value { 0.5 } else { 1.0 });
        }
        if it.active {
            spec = spec.pressed(1.0);
        }
        self.glass(box_rect, 5.0, &spec);
        if *value {
            let d = icon_def(IconSlot::CheckboxCheck);
            self.icon(d.icon, box_rect.x + 8.0, cy, d.draw_size(), p.accent_text);
        }
        let full = craftools_core::i18n::translate(label);
        let max_w = (rect.w - 22.0).max(0.0);
        let shown = elide_text(self, full.as_ref(), 12.5, normal(), max_w);
        let ty = Ui::vtop(rect.y, rect.h, 12.5);
        if !shown.is_empty() {
            self.text_raw(&shown, Rect::new(rect.x + 22.0, ty, max_w, 18.0), 12.5, normal(), p.text, TextAlign::Leading);
        }
        let changed = it.clicked;
        if changed {
            *value = !*value;
        }
        Response {
            rect,
            hovered: it.hovered,
            pressed: it.active,
            clicked: it.clicked,
            double_clicked: false,
            changed,
            focused: false,
            enabled: true,
        }
    }

    /// 滑块：`rect` 为整体区域（轨道在左侧，`value_label` 文本在右侧预留宽度），支持点击与拖动。
    pub fn slider(&mut self, id: impl Into<WidgetId>, rect: Rect, value: &mut f32, value_label: Option<&str>) -> Response {
        let id = id.into();
        let it = self.interact(id, rect, true);
        self.clear_focus_on_press(it.pressed_this_frame);
        if it.hovered || self.state.active_matches(id) {
            self.state.cursor = CursorKind::Hand;
        }
        let label_w = match value_label {
            Some(l) => self.measure(l, 11.5, normal()) + 8.0,
            None => 0.0,
        };
        let track_x = rect.x + 8.0;
        let track_w = (rect.w - 16.0 - label_w).max(20.0);
        let (_, cy) = rect.center();
        let before = *value;
        let held = it.active || (it.pressed_this_frame && self.state.active_matches(id));
        let dragging = self.state.active_matches(id) && self.input.pointer_down;
        if let Some((px, _)) = it.pointer.filter(|_| held || dragging) {
            let frac = ((px - track_x) / track_w).clamp(0.0, 1.0);
            *value = frac;
        }
        let frac = value.clamp(0.0, 1.0);
        let track = Rect::new(track_x, cy - 3.0, track_w, 6.0);
        let p = self.palette;
        let track_color = crate::color::Color::from_rgba_unmultiplied(p.text_muted.r, p.text_muted.g, p.text_muted.b, 76);
        self.fill_rounded(track, 3.0, track_color);
        let kx = track_x + track_w * frac;
        let fill = Rect::new(track_x, cy - 3.0, (kx - track_x).max(0.0), 6.0);
        if fill.w > 0.5 {
            self.fill_rounded(fill, 3.0, p.accent);
            self.gradient_rounded_h(fill, 3.0, p.accent, p.accent2);
        }
        // 白色滑块 + 珊瑚色外环。
        self.ellipse_fill(kx, cy, 8.0, 8.0, p.accent);
        self.ellipse_fill(kx, cy, 5.2, 5.2, Color::WHITE);
        if let Some(l) = value_label {
            let ty = Ui::vtop(rect.y, rect.h, 11.5);
            let lx = track_x + track_w + 8.0;
            self.text(l, Rect::new(lx, ty, label_w, 18.0), 11.5, normal(), p.text_secondary, TextAlign::Leading);
        }
        let changed = (frac - before).abs() > 1e-5;
        Response {
            rect,
            hovered: it.hovered,
            pressed: it.active || dragging,
            clicked: it.clicked,
            double_clicked: false,
            changed,
            focused: false,
            enabled: true,
        }
    }

    /// 进度条（6 高圆角轨道 + 强调色渐变填充）。
    pub fn progress_bar(&self, rect: Rect, fraction: f32) {
        let p = self.palette;
        let h = rect.h.clamp(2.0, 6.0);
        let y = rect.y + (rect.h - h) * 0.5;
        let track = Rect::new(rect.x, y, rect.w, h);
        let track_color = crate::color::Color::from_rgba_unmultiplied(p.text_muted.r, p.text_muted.g, p.text_muted.b, 64);
        self.fill_rounded(track, h * 0.5, track_color);
        let fw = (rect.w * fraction.clamp(0.0, 1.0)).max(h);
        let fill = Rect::new(rect.x, y, fw.min(rect.w), h);
        self.fill_rounded(fill, h * 0.5, p.accent);
        self.gradient_rounded_h(fill, h * 0.5, p.accent, p.accent2);
    }

    /// 徽章（22 高胶囊），返回占用宽度；高度取 `height`（一般 22）。
    pub fn badge_at(&mut self, x: f32, y: f32, height: f32, text: &str, tone: BadgeTone) -> f32 {
        let p = self.palette;
        let (fg, bg) = match tone {
            BadgeTone::Neutral => (p.text_secondary, p.surface_alt),
            BadgeTone::Muted => (p.text_muted, p.surface_alt),
            BadgeTone::Success => (p.success, p.success_soft),
            BadgeTone::Warning => (p.warning, p.warning_soft),
            BadgeTone::Danger => (p.danger, p.danger_soft),
            BadgeTone::Accent => (p.accent, p.accent_soft),
        };
        let tw = self.measure(text, 11.0, normal());
        let w = tw + 18.0;
        let rect = Rect::new(x, y, w, height);
        self.fill_rounded(rect, (height * 0.32).clamp(5.0, 8.0), bg);
        let ty = Ui::vtop(y, height, 11.0);
        self.text(text, Rect::new(x + 9.0, ty, tw + 6.0, 16.0), 11.0, normal(), fg, TextAlign::Leading);
        w
    }
    /// 状态栏等窄条区域用的紧凑徽章：字号 10、左右内边距各 6，返回占用宽度。
    pub fn badge_compact_at(&mut self, x: f32, y: f32, height: f32, text: &str, tone: BadgeTone) -> f32 {
        let p = self.palette;
        let (fg, bg) = match tone {
            BadgeTone::Neutral => (p.text_secondary, p.surface_alt),
            BadgeTone::Muted => (p.text_muted, p.surface_alt),
            BadgeTone::Success => (p.success, p.success_soft),
            BadgeTone::Warning => (p.warning, p.warning_soft),
            BadgeTone::Danger => (p.danger, p.danger_soft),
            BadgeTone::Accent => (p.accent, p.accent_soft),
        };
        let tw = self.measure(text, 10.0, normal());
        let w = tw + 12.0;
        let rect = Rect::new(x, y, w, height);
        self.fill_rounded(rect, (height * 0.3).clamp(4.0, 6.0), bg);
        let ty = Ui::vtop(y, height, 10.0);
        self.text(text, Rect::new(x + 6.0, ty, tw + 4.0, 14.0), 10.0, normal(), fg, TextAlign::Leading);
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_layout_wraps_items_when_row_width_exceeded() {
        let items = [(100.0, 24.0), (100.0, 24.0), (100.0, 24.0)];
        let (rects, total_h) = flow_layout(&items, 220.0, 10.0, 6.0);
        assert_eq!(rects.len(), 3);
        assert_eq!(rects[0], Rect::new(0.0, 0.0, 100.0, 24.0));
        assert_eq!(rects[1], Rect::new(110.0, 0.0, 100.0, 24.0));
        assert_eq!(rects[2], Rect::new(0.0, 30.0, 100.0, 24.0));
        assert_eq!(total_h, 54.0);
    }

    #[test]
    fn flow_layout_handles_items_wider_than_max_width_and_empty_input() {
        let (rects, h) = flow_layout(&[(300.0, 20.0), (50.0, 20.0)], 200.0, 8.0, 4.0);
        assert_eq!(rects[0], Rect::new(0.0, 0.0, 300.0, 20.0));
        assert_eq!(rects[1], Rect::new(0.0, 24.0, 50.0, 20.0));
        assert_eq!(h, 44.0);
        let (empty, eh) = flow_layout(&[], 200.0, 8.0, 4.0);
        assert!(empty.is_empty());
        assert_eq!(eh, 0.0);
    }
}
