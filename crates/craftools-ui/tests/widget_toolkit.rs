//! 阶段 2 控件工具箱集成测试：无桌面会话依赖，用 WIC 离屏目标驱动真实 `Ui` 控件与文本编辑器，
//! 通过合成的 `FrameInput` 模拟点击、拖动、滚轮、键盘与 IME 组合输入。

#![allow(clippy::chunks_exact_to_as_chunks)]

use craftools_ui::controls::{
    draw_widget_gallery, list_scroll_id, multi_editor_id, single_editor_id, ControlsState, SAMPLE_ROWS, SAMPLE_TOKENS,
};
use craftools_ui::editor::{VK_BACK, VK_Y, VK_Z};
use craftools_ui::{
    Color, FrameInput, GfxDevice, IconCache, InputEvent, Modifiers, Palette, PointerButton, TextEditor,
    ThemeMode, UiState,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_NORMAL;

const W: f32 = 760.0;
const H: f32 = 580.0;

struct Harness {
    gfx: GfxDevice,
    palette: Palette,
    icons: IconCache,
    ui: UiState,
    ctl: ControlsState,
}

impl Harness {
    fn new() -> Self {
        Self {
            gfx: GfxDevice::new().expect("D3D11/D2D 设备应可创建"),
            palette: Palette::for_mode(ThemeMode::Dark),
            icons: IconCache::new(),
            ui: UiState::new(),
            ctl: ControlsState::default(),
        }
    }

    fn frame(&mut self, input: &FrameInput) {
        let Harness { gfx, palette, icons, ui, ctl } = self;
        gfx.render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
            draw_widget_gallery(canvas, palette, icons, input, ui, ctl, true);
        })
        .expect("离屏渲染应成功");
    }

    fn down(&mut self, x: f32, y: f32) {
        let input = FrameInput {
            events: vec![InputEvent::PointerDown { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE }],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        };
        self.frame(&input);
    }

    fn up(&mut self, x: f32, y: f32) {
        let input = FrameInput {
            events: vec![InputEvent::PointerUp { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        };
        self.frame(&input);
    }

    fn click(&mut self, x: f32, y: f32) {
        self.down(x, y);
        self.up(x, y);
    }

    fn move_with_button(&mut self, x: f32, y: f32) {
        let input = FrameInput {
            events: vec![InputEvent::PointerMove { x, y }],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        };
        self.frame(&input);
    }

    fn keys(&mut self, events: Vec<InputEvent>) {
        let input = FrameInput {
            events,
            pointer: None,
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        };
        self.frame(&input);
    }

    fn chars(&mut self, s: &str) {
        let events = s.encode_utf16().map(|ch| InputEvent::Char { ch }).collect();
        self.keys(events);
    }
}

fn key_down(vk: u32, ctrl: bool, shift: bool) -> InputEvent {
    InputEvent::KeyDown { vk, modifiers: Modifiers { ctrl, shift, alt: false } }
}

fn wheel(delta: f32, x: f32, y: f32) -> FrameInput {
    FrameInput {
        events: vec![InputEvent::Wheel { delta, x, y, modifiers: Modifiers::NONE }],
        pointer: Some((x, y)),
        pointer_down: false,
        modifiers: Modifiers::NONE,
        focused: true,
    }
}

#[test]
fn primary_button_reports_click_only_after_press_and_release_inside() {
    let mut h = Harness::new();
    // 复制全文按钮中心 (74, 85)
    h.down(74.0, 85.0);
    assert!(h.ctl.last_action.is_empty(), "仅按下不应触发点击");
    h.up(74.0, 85.0);
    assert!(h.ctl.last_action.contains("复制全文"), "松开在按钮内才触发: {}", h.ctl.last_action);

    // 次要按钮（撤销）：按下在按钮内、松开在别处不触发
    h.ctl.last_action.clear();
    h.down(187.0, 85.0);
    h.up(187.0, 300.0);
    assert!(h.ctl.last_action.is_empty(), "松开在控件外不应点击: {}", h.ctl.last_action);

    // 禁用按钮不响应
    h.down(600.0, 85.0);
    h.up(600.0, 85.0);
    assert!(h.ctl.last_action.is_empty(), "禁用按钮不应触发点击");
}

#[test]
fn toggle_checkbox_and_slider_update_state_and_report_changes() {
    let mut h = Harness::new();
    assert!(h.ctl.toggle_on);
    h.click(34.0, 170.0);
    assert!(!h.ctl.toggle_on, "点击开关应切换状态");
    assert!(h.ctl.last_action.contains("开关"));
    h.click(34.0, 170.0);
    assert!(h.ctl.toggle_on);

    assert!(h.ctl.checkbox_on);
    h.click(80.0, 170.0);
    assert!(!h.ctl.checkbox_on);
    assert!(h.ctl.last_action.contains("排除 build 目录"));

    // 滑块：轨道从 248 开始，宽度 = 230 - 16 - 标签宽；按比例点击并拖动
    let before = h.ctl.slider_value;
    h.down(260.0, 170.0);
    let after_press = h.ctl.slider_value;
    assert!(after_press < before, "点击轨道左侧应降低数值: {before} -> {after_press}");
    h.move_with_button(400.0, 170.0);
    assert!(h.ctl.slider_value > 0.6, "向右拖动应提高数值: {}", h.ctl.slider_value);
    let dragged = h.ctl.slider_value;
    h.move_with_button(500.0, 170.0);
    assert!(h.ctl.slider_value > dragged, "继续拖动应继续提高数值");
    h.up(500.0, 170.0);
    assert!(h.ctl.last_action.contains("滑块"));
}

#[test]
fn text_editor_accepts_click_typing_backspace_and_undo_redo_through_frames() {
    let mut h = Harness::new();
    // 点击单行输入框（中心 186, 243）
    h.click(60.0, 243.0);
    assert_eq!(h.ui.focus, Some(single_editor_id()), "点击编辑器应获得焦点");
    h.chars("abc");
    assert_eq!(h.ctl.single_editor.text(), "abc");
    h.keys(vec![key_down(VK_BACK, false, false)]);
    assert_eq!(h.ctl.single_editor.text(), "ab");
    h.keys(vec![key_down(VK_Z, true, false)]);
    assert_eq!(h.ctl.single_editor.text(), "abc", "Ctrl+Z 撤销退格");
    h.keys(vec![key_down(VK_Z, true, false)]);
    assert_eq!(h.ctl.single_editor.text(), "ab", "再次撤销撤销输入");
    h.keys(vec![key_down(VK_Y, true, false)]);
    assert_eq!(h.ctl.single_editor.text(), "abc", "Ctrl+Y 重做");
    assert!(h.ui.ime_caret.is_some(), "聚焦编辑器应给出 IME 光标位置");
}

#[test]
fn text_editor_mouse_drag_selects_text_and_ime_commit_replaces_selection() {
    let mut h = Harness::new();
    h.ctl.multi_editor = TextEditor::with_text("Hello World");
    // 多行编辑器内容区起点约 (26, 300)，第一行文字行高约 19
    h.down(28.0, 308.0);
    assert_eq!(h.ui.focus, Some(multi_editor_id()));
    h.move_with_button(120.0, 308.0);
    h.move_with_button(400.0, 308.0);
    h.up(400.0, 308.0);
    let selected = h.ctl.multi_editor.selected_text().unwrap_or_default();
    assert_eq!(selected, "Hello World", "拖动应选中整行文本");

    // IME 组合：显示组合串但不改正文
    h.keys(vec![
        InputEvent::ImeStart,
        InputEvent::ImeCompose { text: "ni".to_string(), cursor: 2 },
    ]);
    assert!(h.ctl.multi_editor.composing_active());
    assert_eq!(h.ctl.multi_editor.text(), "Hello World");
    // 提交替换选区
    h.keys(vec![InputEvent::ImeCommit { text: "你".to_string() }]);
    assert!(!h.ctl.multi_editor.composing_active());
    assert_eq!(h.ctl.multi_editor.text(), "你");
    // 提交是一步可撤销编辑
    h.keys(vec![key_down(VK_Z, true, false)]);
    assert_eq!(h.ctl.multi_editor.text(), "Hello World");
    // 组合串对显示布局透明：无组合时编辑正常
    h.keys(vec![InputEvent::ImeCompose { text: "hao".to_string(), cursor: 3 }, InputEvent::ImeEnd]);
    assert!(!h.ctl.multi_editor.composing_active());
}

#[test]
fn clicking_empty_area_or_other_widget_clears_editor_focus() {
    let mut h = Harness::new();
    h.click(60.0, 243.0);
    assert_eq!(h.ui.focus, Some(single_editor_id()));
    // 空白区域（编辑器与底部卡片之间的空隙）
    h.click(700.0, 402.0);
    assert_eq!(h.ui.focus, None, "点击空白应清除文本焦点");
    // 再聚焦后点击开关，也应在按下时失焦
    h.click(60.0, 243.0);
    assert_eq!(h.ui.focus, Some(single_editor_id()));
    h.down(34.0, 170.0);
    assert_eq!(h.ui.focus, None, "点击其他控件应清除文本焦点");
    h.up(34.0, 170.0);
}

#[test]
fn scroll_area_wheel_scrolls_clamps_and_rows_hit_test_in_content_space() {
    let mut h = Harness::new();
    let id = list_scroll_id();
    // 滚轮向下滚动 2 格（96 DIP）
    h.frame(&wheel(-96.0, 76.0, 490.0));
    assert!((h.ui.scroll_offset(id) - 96.0).abs() < 0.01, "偏移应为 96，实际 {}", h.ui.scroll_offset(id));
    // 超出内容范围时钳制到最大值：14*28+4 - 116 = 280
    h.frame(&wheel(-1000.0, 76.0, 490.0));
    let max_scroll = SAMPLE_ROWS as f32 * 28.0 + 4.0 - 116.0;
    assert!((h.ui.scroll_offset(id) - max_scroll).abs() < 0.01);
    // 向上滚动 50
    h.frame(&wheel(50.0, 76.0, 490.0));
    assert!((h.ui.scroll_offset(id) - (max_scroll - 50.0)).abs() < 0.01);
    // 指针不在滚动区域时滚轮不改变偏移
    let before = h.ui.scroll_offset(id);
    h.frame(&wheel(-48.0, 700.0, 60.0));
    assert_eq!(h.ui.scroll_offset(id), before);

    // 偏移 96 时点击可视区域第 5 行（内容索引 4）：内容 y = 440+2+4*28 = 554 → 屏幕 y = 458
    h.ui.set_scroll_offset(id, 96.0);
    let content_y = 440.0 + 2.0 + 4.0 * 28.0;
    let screen_y = content_y - 96.0 + 13.0;
    h.click(80.0, screen_y);
    assert_eq!(h.ctl.selected_row, 4, "滚动后点击应按内容坐标命中第 5 行");
    assert!(h.ctl.last_action.contains("05"));
}

#[test]
fn token_flow_click_toggles_selection_and_updates_action_text() {
    let mut h = Harness::new();
    let selected_before = h.ctl.selected_tokens.iter().filter(|v| **v).count();
    assert!(h.ctl.selected_tokens[3] && h.ctl.selected_tokens[4]);
    // "今天" 词块位于 tokens 区域左上角（390, 440），28 高
    h.click(402.0, 454.0);
    assert_eq!(h.ctl.selected_tokens.iter().filter(|v| **v).count(), selected_before + 1);
    assert!(h.ctl.selected_tokens[0]);
    assert!(h.ctl.last_action.contains("今天"));
    h.click(402.0, 454.0);
    assert!(!h.ctl.selected_tokens[0]);
    assert_eq!(h.ctl.last_action.matches(" ").count() + 1, 2, "默认已选 Hello World 两个词");
    assert_eq!(SAMPLE_TOKENS[0], "今天");
}

#[test]
fn home_end_and_vertical_arrows_move_caret_across_lines() {
    let gfx = GfxDevice::new().unwrap();
    let fmt = craftools_ui::draw::format_leading(&gfx.dwrite, 13.5, DWRITE_FONT_WEIGHT_NORMAL).unwrap();
    let mut editor = TextEditor::with_text("line1\nlonger line2");
    let layout = craftools_ui::draw::create_layout(&gfx.dwrite, "line1\nlonger line2", &fmt, 300.0, 200.0);
    let layout = layout.expect("布局应成功");
    editor.set_selection(0, 0);
    editor.move_end(false, false, Some(&layout));
    assert_eq!(editor.caret(), 5, "End 应停在第一行末");
    editor.move_home(false, false, Some(&layout));
    assert_eq!(editor.caret(), 0);
    editor.move_end(false, false, Some(&layout));
    editor.move_vertical(true, false, &layout);
    assert!(editor.caret() > 6, "下移应进入第二行: {}", editor.caret());
    editor.move_home(false, false, Some(&layout));
    assert_eq!(editor.caret(), 6, "第二行 Home 应停在换行符后");
    editor.move_end(false, false, Some(&layout));
    assert_eq!(editor.caret(), "line1\nlonger line2".len());
    editor.move_vertical(false, false, &layout);
    assert!(editor.caret() <= 5, "上移应回到第一行: {}", editor.caret());
    // Ctrl+Home/End 跨越全文
    editor.move_home(false, true, Some(&layout));
    assert_eq!(editor.caret(), 0);
    editor.move_end(false, true, Some(&layout));
    assert_eq!(editor.caret(), "line1\nlonger line2".len());
}

#[test]
fn offscreen_controls_gallery_renders_rich_pixels_for_dark_and_light() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let gfx = GfxDevice::new().unwrap();
        let palette = Palette::for_mode(mode);
        let mut icons = IconCache::new();
        let mut ui = UiState::new();
        let mut ctl = ControlsState::default();
        ui.focus = Some(multi_editor_id());
        ctl.multi_editor.set_selection(0, 7);
        let input = FrameInput::default();
        let off = gfx
            .render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
                draw_widget_gallery(canvas, &palette, &mut icons, &input, &mut ui, &mut ctl, true);
            })
            .unwrap();
        let rgba = off.read_rgba().unwrap();
        let mut set = std::collections::HashSet::new();
        for px in rgba.chunks_exact(4).step_by(53) {
            set.insert([px[0], px[1], px[2], px[3]]);
        }
        assert!(set.len() > 200, "{mode:?} 控件画廊颜色过少: {}", set.len());
        assert!(rgba.chunks_exact(4).all(|p| p[3] == 255));
        if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir).join(format!("widgets_{}_760x580@1.0.png", mode.as_str()));
            off.save_png(&path).expect("应写出控件画廊快照");
            assert!(path.is_file());
        }
    }
}

#[test]
fn nested_scroll_area_follows_outer_scroll_and_wheel_scrolls_inner_first() {
    use craftools_ui::ui::Rect;
    use craftools_ui::{Ui, WidgetId};

    let outer = WidgetId::new("nested_test_outer");
    let inner = WidgetId::new("nested_test_inner");
    let gfx = GfxDevice::new().unwrap();
    let palette = Palette::for_mode(ThemeMode::Dark);
    let mut icons = IconCache::new();
    let mut ui_state = UiState::new();
    let render = |ui_state: &mut UiState, icons: &mut IconCache, input: &FrameInput| {
        gfx.render_offscreen(200.0, 200.0, 1.0, Color::TRANSPARENT, |canvas| {
            let mut ui = Ui::new(canvas, &palette, icons, input, ui_state);
            ui.scroll_area(outer, Rect::new(0.0, 0.0, 200.0, 200.0), 400.0, |ui, _| {
                ui.scroll_area(inner, Rect::new(20.0, 100.0, 100.0, 60.0), 120.0, |ui, vp| {
                    ui.fill_rect(
                        Rect::new(vp.x + 10.0, vp.y + 40.0, 40.0, 10.0),
                        Color::from_rgba_unmultiplied(255, 0, 0, 255),
                    );
                });
            });
            ui.end_frame();
        })
        .unwrap()
    };
    let red_at = |off: &craftools_ui::Offscreen, x: usize, y: usize| {
        let px = off.read_rgba().unwrap();
        let i = (y * 200 + x) * 4;
        px[i] > 200 && px[i + 1] < 50 && px[i + 2] < 50
    };

    // 外层滚动 50 DIP 后，内层内容（位于外层内容 y=140）应绘制在屏幕 y=90..100，
    // 而不是脱离外层滚动停在被裁剪的位置。
    ui_state.set_scroll_offset(outer, 50.0);
    let off = render(&mut ui_state, &mut icons, &FrameInput::default());
    assert!(red_at(&off, 35, 95), "内层内容应随外层滚动上移到屏幕 y≈95");
    assert!(!red_at(&off, 35, 145), "内层内容不应停留在未滚动的位置");

    // 指针在内层列表上滚轮时只滚动内层，外层保持不动。
    let wheel = FrameInput {
        events: vec![InputEvent::Wheel { delta: -20.0, x: 25.0, y: 70.0, modifiers: Modifiers::NONE }],
        pointer: Some((25.0, 70.0)),
        pointer_down: false,
        modifiers: Modifiers::NONE,
        focused: true,
    };
    let _ = render(&mut ui_state, &mut icons, &wheel);
    let off = render(&mut ui_state, &mut icons, &FrameInput::default());
    assert_eq!(ui_state.scroll_offset(inner), 20.0);
    assert_eq!(ui_state.scroll_offset(outer), 50.0);
    assert!(red_at(&off, 35, 75), "内层内容应在自身滚动后继续上移到屏幕 y≈75");

    // 指针移出内层后滚轮交给外层。
    let wheel_outer = FrameInput {
        events: vec![InputEvent::Wheel { delta: -20.0, x: 180.0, y: 180.0, modifiers: Modifiers::NONE }],
        pointer: Some((180.0, 180.0)),
        pointer_down: false,
        modifiers: Modifiers::NONE,
        focused: true,
    };
    let _ = render(&mut ui_state, &mut icons, &wheel_outer);
    let off = render(&mut ui_state, &mut icons, &FrameInput::default());
    assert_eq!(ui_state.scroll_offset(outer), 70.0);
    assert_eq!(ui_state.scroll_offset(inner), 20.0);
    assert!(red_at(&off, 35, 55), "外层滚动后内层内容应继续上移到屏幕 y≈55");
}
