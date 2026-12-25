//! 阶段 2 控件工具箱画廊：用 `Ui` 立即模式控件重画一页可交互界面，覆盖按钮、图标按钮、
//! 胶囊、开关、复选、滑块、进度条、徽章、单/多行文本编辑器、滚动列表与流式词块。
//!
//! 取舍：
//! - 与阶段 1 样式画廊同尺寸（默认 760×580 逻辑 DIP）与同一套 Liquid Glass 材质，离屏出图
//!   可直接对照；可交互状态全部放在 `ControlsState`，`UiState` 只保存焦点/捕获/滚动等
//!   框架状态，便于示例窗口与离屏测试共用同一绘制函数。
//! - 列表与词块演示直接调用 `Ui::interact` 完成命中测试，验证滚动偏移下内容坐标命中换算；
//!   正式 OCR「大爆炸」词块区在阶段 3 按同样模式实现。

use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT;

use crate::editor::{EditorOptions, TextEditor};
use crate::gallery::draw_wallpaper_bitmap;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{IconCache, IconSlot};
use crate::input::{CursorKind, FrameInput};
use crate::material::Material;
use crate::palette::Palette;
use crate::tokens;
use crate::ui::{Rect, TextAlign, Ui, UiState, WidgetId};
use crate::widgets::{flow_layout, BadgeTone, ButtonStyle};

const NORMAL: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(400);
const SEMI: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(600);

/// 大爆炸词块演示数据。
pub const SAMPLE_TOKENS: &[&str] = &["今天", "天气", "真好", "Hello", "World", "Craftools", "OCR", "识别", "结果", "可编辑"];

/// 滚动列表演示行数。
pub const SAMPLE_ROWS: usize = 14;

pub fn single_editor_id() -> WidgetId {
    WidgetId::new("widget_single_editor")
}

pub fn multi_editor_id() -> WidgetId {
    WidgetId::new("widget_multi_editor")
}

pub fn list_scroll_id() -> WidgetId {
    WidgetId::new("widget_list_scroll")
}

pub fn token_id(i: usize) -> WidgetId {
    WidgetId::new(&format!("widget_token_{i}"))
}

/// 控件画廊的全部可交互业务状态。
pub struct ControlsState {
    pub single_editor: TextEditor,
    pub multi_editor: TextEditor,
    pub toggle_on: bool,
    pub checkbox_on: bool,
    pub slider_value: f32,
    pub last_action: String,
    pub selected_row: usize,
    pub selected_tokens: Vec<bool>,
}

impl Default for ControlsState {
    fn default() -> Self {
        let mut selected_tokens = vec![false; SAMPLE_TOKENS.len()];
        if selected_tokens.len() > 4 {
            selected_tokens[3] = true;
            selected_tokens[4] = true;
        }
        Self {
            single_editor: TextEditor::new(),
            multi_editor: TextEditor::with_text(
                "今天天气真好，Hello World!\n识别结果可在此编辑；支持鼠标选区、Ctrl+A/C/V/X/Z/Y 与中文输入法组合。",
            ),
            toggle_on: true,
            checkbox_on: true,
            slider_value: 0.72,
            last_action: String::new(),
            selected_row: 0,
            selected_tokens,
        }
    }
}

/// 按钮/图标/开关/滑块/编辑器的固定布局（逻辑 DIP），测试与示例可引用。
pub mod layout {
    use crate::ui::Rect;

    pub const BUTTON_Y: f32 = 68.0;
    pub const BUTTON_H: f32 = 34.0;
    pub const COPY_BUTTON: Rect = Rect::new(16.0, BUTTON_Y, 116.0, BUTTON_H);
    pub const UNDO_BUTTON: Rect = Rect::new(140.0, BUTTON_Y, 94.0, BUTTON_H);
    pub const REDO_BUTTON: Rect = Rect::new(242.0, BUTTON_Y, 94.0, BUTTON_H);
    pub const GHOST_BUTTON: Rect = Rect::new(344.0, BUTTON_Y, 96.0, BUTTON_H);
    pub const DELETE_BUTTON: Rect = Rect::new(448.0, BUTTON_Y, 94.0, BUTTON_H);
    pub const DISABLED_BUTTON: Rect = Rect::new(550.0, BUTTON_Y, 100.0, BUTTON_H);

    pub const ICON_BUTTON_Y: f32 = 114.0;
    pub const TOGGLE: Rect = Rect::new(16.0, 160.0, 36.0, 20.0);
    pub const CHECKBOX: Rect = Rect::new(68.0, 158.0, 164.0, 24.0);
    pub const SLIDER: Rect = Rect::new(240.0, 158.0, 230.0, 24.0);
    pub const PROGRESS: Rect = Rect::new(488.0, 167.0, 120.0, 6.0);

    pub const SINGLE_EDITOR: Rect = Rect::new(16.0, 224.0, 340.0, 38.0);
    pub const MULTI_EDITOR: Rect = Rect::new(16.0, 292.0, 728.0, 104.0);

    pub const LIST_CARD: Rect = Rect::new(16.0, 410.0, 350.0, 156.0);
    pub const LIST_VIEWPORT: Rect = Rect::new(26.0, 440.0, 330.0, 116.0);
    pub const TOKENS_CARD: Rect = Rect::new(378.0, 410.0, 366.0, 156.0);
    pub const TOKENS_AREA: Rect = Rect::new(390.0, 440.0, 342.0, 116.0);
}

/// 绘制并处理整页控件画廊。
#[allow(clippy::too_many_arguments)]
pub fn draw_widget_gallery(
    canvas: &mut Canvas<'_>,
    palette: &Palette,
    icons: &mut IconCache,
    input: &FrameInput,
    ui_state: &mut UiState,
    state: &mut ControlsState,
    draw_wallpaper: bool,
) {
    let width = canvas.width;
    let height = canvas.height;
    let dpi = canvas.dpi;
    unsafe {
        if draw_wallpaper {
            draw_wallpaper_bitmap(canvas);
        }
        let win_radius = (tokens::RADIUS_WINDOW / dpi.max(0.1))
            .min(width * 0.5)
            .min(height * 0.5)
            .max(0.0);
        glass::draw_glass_rect(canvas.rt, 0.0, 0.0, width, height, win_radius, &palette.glass.window);
    }

    let p = palette;
    let mut ui = Ui::new(canvas, p, icons, input, ui_state);

    // 标题区
    let logo = Rect::new(16.0, 14.0, 36.0, 36.0);
    ui.glass(logo, 10.0, &p.glass.accent);
    ui.icon_slot(IconSlot::BrandLogo, logo.x + 18.0, logo.y + 18.0);
    ui.text_row("控件工具箱", 62.0, 12.0, 260.0, 26.0, 16.0, SEMI, p.text, TextAlign::Leading);
    ui.text_row(
        "阶段 2 · 按钮 / 开关 / 滑块 / 编辑器 / 滚动区域 / 词块流式布局",
        62.0,
        38.0,
        460.0,
        16.0,
        11.5,
        NORMAL,
        p.text_muted,
        TextAlign::Leading,
    );
    let status = if state.last_action.is_empty() { "尚未操作".to_string() } else { state.last_action.clone() };
    ui.text_row(&status, width - 16.0 - 240.0, 38.0, 240.0, 16.0, 11.5, NORMAL, p.text_secondary, TextAlign::Trailing);

    // 按钮行
    {
        let r = ui.button("btn_copy", layout::COPY_BUTTON, "复制全文", ButtonStyle::Primary, Some(IconSlot::ButtonCopy), true);
        if r.clicked {
            state.last_action = "点击：复制全文（Primary）".to_string();
        }
        let r = ui.button("btn_undo", layout::UNDO_BUTTON, "撤销", ButtonStyle::Secondary, Some(IconSlot::ButtonUndo), true);
        if r.clicked {
            state.last_action = "点击：撤销（Secondary）".to_string();
        }
        let r = ui.button("btn_redo", layout::REDO_BUTTON, "重做", ButtonStyle::Secondary, Some(IconSlot::ButtonRedo), true);
        if r.clicked {
            state.last_action = "点击：重做（Secondary）".to_string();
        }
        let r = ui.button("btn_ghost", layout::GHOST_BUTTON, "幽灵按钮", ButtonStyle::Ghost, None, true);
        if r.clicked {
            state.last_action = "点击：幽灵按钮（Ghost）".to_string();
        }
        let r = ui.button("btn_delete", layout::DELETE_BUTTON, "清空", ButtonStyle::Danger, Some(IconSlot::ButtonDelete), true);
        if r.clicked {
            state.last_action = "点击：清空（Danger）".to_string();
        }
        let _ = ui.button("btn_disabled", layout::DISABLED_BUTTON, "已禁用", ButtonStyle::Primary, Some(IconSlot::ButtonSave), false);
    }

    // 图标按钮 + 徽章
    let icon_slots = [
        (IconSlot::TopCapture, "截图"),
        (IconSlot::TopSettings, "设置"),
        (IconSlot::TopThemeDark, "深色"),
        (IconSlot::TopLiquid, "液态玻璃"),
    ];
    let mut ix = 16.0;
    for (i, (slot, label)) in icon_slots.into_iter().enumerate() {
        let rect = Rect::new(ix, layout::ICON_BUTTON_Y, 30.0, 30.0);
        let r = ui.icon_button(WidgetId::new(&format!("icon_btn_{i}")), rect, slot, true);
        if r.clicked {
            state.last_action = format!("点击图标按钮：{label}");
        }
        ix += 38.0;
    }
    let mut bx = ix + 10.0;
    let badge_y = layout::ICON_BUTTON_Y + 4.0;
    for (text, tone) in [
        ("索引就绪", BadgeTone::Success),
        ("运行中", BadgeTone::Accent),
        ("已排除 12 条", BadgeTone::Warning),
        ("失败", BadgeTone::Danger),
        ("中性", BadgeTone::Neutral),
    ] {
        bx += ui.badge_at(bx, badge_y, 22.0, text, tone) + 6.0;
    }

    // 开关 / 复选 / 滑块 / 进度条
    if ui.toggle("ctl_toggle", layout::TOGGLE, &mut state.toggle_on).changed {
        state.last_action = format!("开关：{}", if state.toggle_on { "开" } else { "关" });
    }
    if ui.checkbox("ctl_checkbox", layout::CHECKBOX, &mut state.checkbox_on, "排除 build 目录").changed {
        state.last_action = format!("排除 build 目录：{}", if state.checkbox_on { "开" } else { "关" });
    }
    let slider_label = format!("{:.0} fps", 15.0 + state.slider_value * 45.0);
    if ui.slider("ctl_slider", layout::SLIDER, &mut state.slider_value, Some(&slider_label)).changed {
        state.last_action = format!("滑块：{:.0}%", state.slider_value * 100.0);
    }
    ui.progress_bar(layout::PROGRESS, 0.62);
    ui.text_row("62%", layout::PROGRESS.right() + 8.0, 158.0, 44.0, 24.0, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);

    // 编辑器区
    ui.text_row("单行输入", 16.0, 202.0, 120.0, 16.0, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    let single = ui.text_editor(
        single_editor_id(),
        &mut state.single_editor,
        layout::SINGLE_EDITOR,
        EditorOptions::single_line("搜索或输入内容…"),
    );
    if single.changed {
        state.last_action = format!("单行输入：{} 字", state.single_editor.text().chars().count());
    }

    // 最近操作卡片
    let info = Rect::new(372.0, 204.0, 372.0, 58.0);
    ui.glass(info, tokens::RADIUS_CARD, p.material(Material::Panel));
    ui.text_row("最近操作", info.x + 12.0, info.y + 8.0, 120.0, 16.0, 10.5, NORMAL, p.text_muted, TextAlign::Leading);
    let action = if state.last_action.is_empty() { "尚未操作".to_string() } else { state.last_action.clone() };
    ui.text_row(&action, info.x + 12.0, info.y + 28.0, info.w - 24.0, 18.0, 12.5, NORMAL, p.text, TextAlign::Leading);

    ui.text_row(
        "多行编辑器（支持选区、撤销/重做、剪贴板与 IME 组合输入）",
        16.0,
        270.0,
        480.0,
        16.0,
        11.5,
        NORMAL,
        p.text_secondary,
        TextAlign::Leading,
    );
    let multi = ui.text_editor(
        multi_editor_id(),
        &mut state.multi_editor,
        layout::MULTI_EDITOR,
        EditorOptions::multiline("在此编辑识别结果…"),
    );
    if multi.changed {
        state.last_action = format!("多行编辑：{} 字", state.multi_editor.text().chars().count());
    }

    // 底部两张卡片：滚动列表 + 大爆炸词块
    ui.glass(layout::LIST_CARD, tokens::RADIUS_PANEL, p.material(Material::Panel));
    ui.text_row("滚动列表 · 滚轮/滚动条", layout::LIST_CARD.x + 12.0, layout::LIST_CARD.y + 8.0, 240.0, 18.0, 12.5, SEMI, p.text, TextAlign::Leading);
    let viewport = layout::LIST_VIEWPORT;
    let row_h = 28.0;
    let content_h = SAMPLE_ROWS as f32 * row_h + 4.0;
    let list_id = list_scroll_id();
    ui.scroll_area(list_id, viewport, content_h, |ui, _content| {
        for i in 0..SAMPLE_ROWS {
            let ry = viewport.y + 2.0 + i as f32 * row_h;
            let row = Rect::new(viewport.x, ry, viewport.w - 8.0, 26.0);
            let it = ui.interact(WidgetId::new(&format!("widget_row_{i}")), row, true);
            if it.hovered {
                ui.state.cursor = CursorKind::Hand;
            }
            let selected = state.selected_row == i;
            let row_rect = row;
            if it.clicked {
                state.selected_row = i;
                state.last_action = format!("选择列表行：{:02}", i + 1);
            }
            let spec = if selected {
                Some(p.glass.control_active.clone())
            } else if it.hovered {
                Some(p.glass.control_hover.clone())
            } else {
                None
            };
            if let Some(spec) = spec.as_ref() {
                ui.glass(row_rect, 8.0, spec);
            }
            ui.icon_slot(IconSlot::RowDoc, row.x + 16.0, ry + 13.0);
            let fg = if selected { p.accent_text } else { p.text };
            ui.text_row(
                &format!("项目文件-{:02}.md", i + 1),
                row.x + 32.0,
                ry,
                180.0,
                26.0,
                12.0,
                NORMAL,
                fg,
                TextAlign::Leading,
            );
            let size_txt = format!("{} KB", 640 + i * 37);
            ui.text_row(&size_txt, row.right() - 68.0, ry, 60.0, 26.0, 11.0, NORMAL, if selected { p.accent_text } else { p.text_muted }, TextAlign::Trailing);
        }
    });

    ui.glass(layout::TOKENS_CARD, tokens::RADIUS_PANEL, p.material(Material::Panel));
    ui.text_row("大爆炸词块 · flow_layout", layout::TOKENS_CARD.x + 12.0, layout::TOKENS_CARD.y + 8.0, 240.0, 18.0, 12.5, SEMI, p.text, TextAlign::Leading);
    let area = layout::TOKENS_AREA;
    let widths: Vec<(f32, f32)> = SAMPLE_TOKENS
        .iter()
        .map(|t| (ui.measure(t, 13.0, NORMAL) + 18.0, 28.0))
        .collect();
    let (rects, _total_h) = flow_layout(&widths, area.w, 6.0, 6.0);
    if state.selected_tokens.len() != SAMPLE_TOKENS.len() {
        state.selected_tokens.resize(SAMPLE_TOKENS.len(), false);
    }
    for (i, tok) in SAMPLE_TOKENS.iter().enumerate() {
        let r = rects[i];
        let rect = Rect::new(area.x + r.x, area.y + r.y, r.w, r.h);
        let it = ui.interact(token_id(i), rect, true);
        if it.hovered {
            ui.state.cursor = CursorKind::Hand;
        }
        if it.clicked {
            state.selected_tokens[i] = !state.selected_tokens[i];
            let picked: Vec<&str> = SAMPLE_TOKENS.iter().enumerate().filter(|(k, _)| state.selected_tokens[*k]).map(|(_, t)| *t).collect();
            state.last_action = format!("已选词块（{}）：{}", picked.len(), picked.join(" "));
        }
        let selected = state.selected_tokens[i];
        let fill = if selected {
            p.accent
        } else if it.hovered {
            p.surface_hover
        } else {
            p.surface_alt
        };
        let stroke = if selected { p.accent } else { p.border };
        ui.fill_rounded(rect, 6.0, fill);
        ui.stroke_rounded(rect, 6.0, stroke, 1.0);
        let tw = ui.measure(tok, 13.0, NORMAL);
        let fg = if selected { p.accent_text } else { p.text };
        let ty = Ui::vtop(rect.y, rect.h, 13.0);
        ui.text(tok, Rect::new(rect.x + (rect.w - tw) * 0.5, ty, tw + 8.0, 18.0), 13.0, NORMAL, fg, TextAlign::Leading);
    }

    ui.end_frame();
}
