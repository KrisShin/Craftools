//! 阶段 3 OCR 结果窗口集成测试：用 WIC 离屏目标驱动真实 `draw_recognize_window`，
//! 通过合成的 `FrameInput` 模拟键盘、IME、点击、Ctrl/Shift 选择与拖动；不依赖桌面会话。

#![allow(clippy::chunks_exact_to_as_chunks)]

use craftools_ui::editor::{VK_A, VK_BACK};
use craftools_ui::recognize::{
    draw_recognize_window, tokens_scroll_id, RecognizeKind, RecognizeState, DEFAULT_HEIGHT,
    DEFAULT_WIDTH, TOKEN_H,
};
use craftools_ui::{
    Color, FrameInput, GfxDevice, IconCache, InputEvent, Modifiers, Palette, PointerButton, ThemeMode,
    UiState,
};

const W: f32 = DEFAULT_WIDTH;
const H: f32 = DEFAULT_HEIGHT;

struct Harness {
    gfx: GfxDevice,
    palette: Palette,
    icons: IconCache,
    ui: UiState,
    state: RecognizeState,
}

impl Harness {
    fn new(kind: RecognizeKind, text: &str) -> Self {
        Self {
            gfx: GfxDevice::new().expect("D3D11/D2D 设备应可创建"),
            palette: Palette::for_mode(ThemeMode::Dark),
            icons: IconCache::new(),
            ui: UiState::new(),
            state: RecognizeState::new(kind, Some("测试 OCR".to_string()), text.to_string()),
        }
    }

    fn render_size(&mut self, w: f32, h: f32, input: &FrameInput) -> craftools_ui::Offscreen {
        let Harness { gfx, palette, icons, ui, state } = self;
        gfx.render_offscreen(w, h, 1.0, Color::TRANSPARENT, |canvas| {
            draw_recognize_window(canvas, palette, icons, input, ui, state, true);
        })
        .expect("离屏渲染应成功")
    }

    fn frame(&mut self, input: &FrameInput) {
        let _ = self.render_size(W, H, input);
    }

    fn idle(&mut self) {
        self.frame(&FrameInput::default());
    }

    fn down_with(&mut self, x: f32, y: f32, modifiers: Modifiers) {
        self.frame(&FrameInput {
            events: vec![InputEvent::PointerDown { button: PointerButton::Left, x, y, modifiers }],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers,
            focused: true,
        });
    }

    fn up(&mut self, x: f32, y: f32) {
        self.frame(&FrameInput {
            events: vec![InputEvent::PointerUp { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        self.frame(&FrameInput {
            events: vec![InputEvent::PointerMove { x, y }],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn keys(&mut self, events: Vec<InputEvent>) {
        self.frame(&FrameInput {
            events,
            pointer: None,
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn token_texts(&self) -> Vec<&str> {
        self.state.tokens.iter().map(|t| t.text.as_str()).collect()
    }

    fn token_center(&self, i: usize) -> (f32, f32) {
        let r = self.state.token_rects[i];
        r.center()
    }
}

fn key_down(vk: u32, ctrl: bool, shift: bool) -> InputEvent {
    InputEvent::KeyDown { vk, modifiers: Modifiers { ctrl, shift, alt: false } }
}

#[test]
fn offscreen_text_and_qr_windows_render_rich_pixels_for_dark_and_light() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        for kind in [RecognizeKind::Text, RecognizeKind::Qr] {
            let gfx = GfxDevice::new().unwrap();
            let palette = Palette::for_mode(mode);
            let mut icons = IconCache::new();
            let mut ui = UiState::new();
            let (engine, text) = match kind {
                RecognizeKind::Text => (
                    Some("PP-OCRv6".to_string()),
                    "今天天气真好，Hello World!\n识别结果可在此编辑；支持鼠标选区、Ctrl+A 与中文输入法。"
                        .to_string(),
                ),
                RecognizeKind::Qr => (None, "https://example.com/docs?id=42".to_string()),
            };
            let mut state = RecognizeState::new(kind, engine, text);
            state.selected[0] = true;
            let input = FrameInput::default();
            let off = gfx
                .render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
                    draw_recognize_window(canvas, &palette, &mut icons, &input, &mut ui, &mut state, true);
                })
                .unwrap();
            let rgba = off.read_rgba().unwrap();
            let mut set = std::collections::HashSet::new();
            for px in rgba.chunks_exact(4).step_by(53) {
                set.insert([px[0], px[1], px[2], px[3]]);
            }
            assert!(set.len() > 200, "{kind:?}/{mode:?} 识别窗口颜色过少: {}", set.len());
            assert!(rgba.chunks_exact(4).all(|p| p[3] == 255));
            assert!(!state.token_rects.is_empty());
            assert!(state.last_tokens_viewport.h > 100.0);
            if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
                let tag = match kind {
                    RecognizeKind::Text => "text",
                    RecognizeKind::Qr => "qr",
                };
                let path = std::path::Path::new(&dir)
                    .join(format!("recognize_{tag}_{}_660x580@1.0.png", mode.as_str()));
                off.save_png(&path).expect("应写出识别窗口快照");
                assert!(path.is_file());
            }
        }
    }
}

#[test]
fn typing_after_select_all_replaces_text_and_retokenizes_explosion_tokens() {
    let mut h = Harness::new(RecognizeKind::Text, "Hello World");
    h.idle();
    assert_eq!(h.token_texts(), vec!["Hello", "World"]);
    h.keys(vec![key_down(VK_A, true, false)]);
    let chars = "今天天气真好".encode_utf16().map(|ch| InputEvent::Char { ch }).collect();
    h.keys(chars);
    assert_eq!(h.state.editor.text(), "今天天气真好");
    assert_eq!(h.token_texts(), vec!["今天", "天气", "真好"]);
    assert_eq!(h.state.selected_count(), 0, "文本编辑后应重置词块选中");
    assert_eq!(h.state.token_rects.len(), 3, "重分词后词块命中矩形同步更新");

    // 退格与撤销同步触发重分词
    h.keys(vec![key_down(VK_BACK, false, false)]);
    assert_eq!(h.state.editor.text(), "今天天气真");
    assert_eq!(h.token_texts(), vec!["今天", "天气", "真"]);
    h.keys(vec![key_down(0x5A, true, false)]); // Ctrl+Z
    assert_eq!(h.state.editor.text(), "今天天气真好");
    assert_eq!(h.token_texts(), vec!["今天", "天气", "真好"]);
}

#[test]
fn clicking_tokens_supports_single_ctrl_shift_and_drag_selection() {
    let mut h = Harness::new(RecognizeKind::Text, "你好 世界\nHello World");
    h.idle();
    assert_eq!(h.token_texts(), vec!["你好", "世界", "Hello", "World"]);
    assert_eq!(h.state.token_rects.len(), 4);

    // 普通点击第 1 个词块：单选、清除编辑器焦点
    let (x0, y0) = h.token_center(0);
    h.down_with(x0, y0, Modifiers::NONE);
    assert_eq!(h.ui.focus, None, "点击词块应清除编辑器焦点");
    h.up(x0, y0);
    assert_eq!(h.state.selected_count(), 1);
    assert_eq!(h.state.selected_text(), "你好");

    // Ctrl+点击第 4 个词块：加选
    let (x3, y3) = h.token_center(3);
    h.down_with(x3, y3, Modifiers { ctrl: true, shift: false, alt: false });
    h.up(x3, y3);
    assert_eq!(h.state.selected_count(), 2);
    assert_eq!(h.state.selected_text(), "你好World");

    // Shift+点击第 2 个词块：以 last_click(3) 为锚点连选 1..=3
    let (x1, y1) = h.token_center(1);
    h.down_with(x1, y1, Modifiers { ctrl: false, shift: true, alt: false });
    h.up(x1, y1);
    assert_eq!(h.state.selected_count(), 3);
    assert_eq!(h.state.selected_text(), "世界\nHello World");

    // 按下第 1 个词块后拖过第 3 个词块：0..=2 整段选中
    let (x0, y0) = h.token_center(0);
    let (x2, y2) = h.token_center(2);
    h.down_with(x0, y0, Modifiers::NONE);
    h.drag_to(x2, y2);
    assert_eq!(h.state.selected_count(), 3);
    assert_eq!(h.state.selected_text(), "你好 世界\nHello");
    assert!(h.state.drag_anchor.is_some());
    h.up(x2, y2);
    assert!(h.state.drag_anchor.is_none());

    // 点击词块外空白：取消词块拖动状态，不改变选择
    let before = h.state.selected_count();
    h.down_with(W - 30.0, 70.0, Modifiers::NONE);
    h.up(W - 30.0, 70.0);
    assert_eq!(h.state.selected_count(), before);
}

#[test]
fn ime_composition_commits_over_selection_and_retokenizes() {
    let mut h = Harness::new(RecognizeKind::Text, "Hello World");
    h.idle();
    h.keys(vec![key_down(VK_A, true, false)]);
    h.keys(vec![
        InputEvent::ImeStart,
        InputEvent::ImeCompose { text: "ni".to_string(), cursor: 2 },
    ]);
    assert!(h.state.editor.composing_active());
    assert_eq!(h.state.editor.text(), "Hello World");
    assert_eq!(h.token_texts(), vec!["Hello", "World"]);
    h.keys(vec![InputEvent::ImeCommit { text: "你好".to_string() }]);
    assert!(!h.state.editor.composing_active());
    assert_eq!(h.state.editor.text(), "你好");
    assert_eq!(h.token_texts(), vec!["你好"]);
    assert_eq!(h.state.token_rects.len(), 1);
}

#[test]
fn escape_requests_close_but_not_while_ime_composition_is_active() {
    let mut h = Harness::new(RecognizeKind::Text, "Hello World");
    h.idle();
    assert!(!h.state.close_requested);
    // 组合中按 Esc：交给输入法取消组合，不关闭窗口
    h.keys(vec![
        InputEvent::ImeStart,
        InputEvent::ImeCompose { text: "ni".to_string(), cursor: 2 },
        key_down(0x1B, false, false),
    ]);
    assert!(h.state.editor.composing_active());
    assert!(!h.state.close_requested, "IME 组合中按 Esc 不应关闭窗口");
    h.keys(vec![InputEvent::ImeEnd]);
    h.keys(vec![key_down(0x1B, false, false)]);
    assert!(h.state.close_requested, "组合结束后按 Esc 应请求关闭");
}

#[test]
fn scrolled_tokens_keep_wheel_offset_and_click_hit_testing_aligned() {
    let words: Vec<String> = (0..160).map(|i| format!("word{i}")).collect();
    let text = words.join(" ");
    let mut h = Harness::new(RecognizeKind::Text, &text);
    h.idle();
    let vp = h.state.last_tokens_viewport;
    assert_eq!(h.state.token_rects.len(), 160);
    let max_bottom = h
        .state
        .token_rects
        .iter()
        .map(|r| r.bottom())
        .fold(0.0f32, f32::max);
    assert!(max_bottom > vp.bottom(), "词块内容应超出一屏并可滚动");

    let (wx, wy) = vp.center();
    h.frame(&FrameInput {
        events: vec![InputEvent::Wheel { delta: -96.0, x: wx, y: wy, modifiers: Modifiers::NONE }],
        pointer: Some((wx, wy)),
        pointer_down: false,
        modifiers: Modifiers::NONE,
        focused: true,
    });
    let offset = h.ui.scroll_offset(tokens_scroll_id());
    assert!((offset - 96.0).abs() < 0.01, "滚轮应滚动词块区，实际偏移 {offset}");

    // 找一个滚动后完整落在视口内的词块，按屏幕坐标点击应命中同一内容词块。
    let idx = h
        .state
        .token_rects
        .iter()
        .position(|r| r.y - offset >= vp.y + 1.0 && r.bottom() - offset <= vp.bottom() - 1.0)
        .expect("滚动后应有可见词块");
    let r = h.state.token_rects[idx];
    let (sx, sy) = (r.x + r.w * 0.5, r.y + r.h * 0.5 - offset);
    h.down_with(sx, sy, Modifiers::NONE);
    h.up(sx, sy);
    assert_eq!(h.state.selected_count(), 1);
    assert_eq!(h.state.selected_text(), words[idx]);
}

#[test]
fn close_button_requests_close_only_after_release_inside() {
    let mut h = Harness::new(RecognizeKind::Text, "Hello");
    h.idle();
    // 关闭按钮位于标题栏右侧：中心 x = 660 - 14 - 30 + 15 = 631，y ≈ 32
    let cx = W - 14.0 - 15.0;
    let cy = 14.0 + 18.0;
    h.down_with(cx, cy, Modifiers::NONE);
    assert!(!h.state.close_requested, "仅按下关闭按钮不应立即关闭");
    h.up(cx, cy);
    assert!(h.state.close_requested, "在关闭按钮内抬起应请求关闭");
}

#[test]
fn copy_all_button_with_empty_text_reports_error_without_touching_clipboard() {
    let mut h = Harness::new(RecognizeKind::Text, "");
    h.idle();
    assert!(h.state.tokens.is_empty());
    // 操作栏第一枚按钮（复制全文）左对齐于 PAD，垂直位于编辑器下方 10 + 16
    let x = 14.0 + 20.0;
    let y = h.state.last_editor_rect.bottom() + 10.0 + 16.0;
    h.down_with(x, y, Modifiers::NONE);
    h.up(x, y);
    assert!(!h.state.status_ok);
    assert_eq!(h.state.status, "没有可复制的内容");
}

#[test]
fn minimum_and_wide_window_sizes_keep_tokens_area_visible_and_clickable() {
    for (w, h) in [(420.0, 340.0), (660.0, 580.0), (900.0, 700.0)] {
        let mut harness = Harness::new(
            RecognizeKind::Text,
            "今天天气真好 Hello World 识别结果可编辑 大爆炸分词演示 https://example.com",
        );
        harness.idle();
        let off = harness.render_size(w, h, &FrameInput::default());
        assert_eq!(off.size_px(), (w as u32, h as u32));
        let vp = harness.state.last_tokens_viewport;
        assert!(vp.h >= 20.0, "{w}x{h} 词块视口高度过小: {}", vp.h);
        assert!(vp.w >= 100.0, "{w}x{h} 词块视口宽度过小: {}", vp.w);
        assert!(vp.bottom() <= h - 14.0, "{w}x{h} 词块视口越出窗口底部");
        assert!(!harness.state.token_rects.is_empty());
        assert!(harness.state.token_rects.iter().all(|r| (r.h - TOKEN_H).abs() < 0.01));
        // 最小尺寸下第一个词块仍可点击选中
        let (x, y) = harness.token_center(0);
        harness.render_size(w, h, &FrameInput {
            events: vec![InputEvent::PointerDown {
                button: PointerButton::Left,
                x,
                y,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        assert_eq!(harness.state.selected_count(), 1, "{w}x{h} 首词块应可点击选中");
        assert_eq!(harness.state.selected_text(), "今天");
    }
}
