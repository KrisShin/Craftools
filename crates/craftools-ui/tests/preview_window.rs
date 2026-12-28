//! 阶段 6 原生独立预览窗口离屏集成测试：用 WIC 离屏目标驱动真实 `draw_preview_window`，
//! 覆盖图片/文本/Markdown/目录信息在暗亮主题下的出图、关闭按钮、外部打开按钮与滚动偏移。

#![allow(clippy::chunks_exact_to_as_chunks)]

use std::path::PathBuf;

use craftools_ui::image::BgraImage;
use craftools_ui::input::Modifiers;
use craftools_ui::preview::{
    draw_preview_window, PreviewCommand, PreviewContent, PreviewModel, PreviewState,
};
use craftools_ui::{
    Color, FrameInput, GfxDevice, IconCache, IconSlot, InputEvent, Offscreen, Palette, PointerButton,
    ThemeMode, UiState, WidgetId,
};

const W: f32 = 640.0;
const H: f32 = 560.0;

struct Harness {
    gfx: GfxDevice,
    palette: Palette,
    icons: IconCache,
    ui: UiState,
    state: PreviewState,
    model: PreviewModel,
}

impl Harness {
    fn new(model: PreviewModel) -> Self {
        Self::with_theme(model, ThemeMode::Dark)
    }

    fn with_theme(model: PreviewModel, mode: ThemeMode) -> Self {
        Self {
            gfx: GfxDevice::new().expect("D3D11/D2D 设备应可创建"),
            palette: Palette::for_mode(mode).with_liquid(true),
            icons: IconCache::new(),
            ui: UiState::new(),
            state: PreviewState::new(),
            model,
        }
    }

    fn render(&mut self, input: &FrameInput) -> Option<PreviewCommand> {
        let Harness { gfx, palette, icons, ui, state, model } = self;
        let mut command = None;
        let _ = gfx
            .render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
                command = draw_preview_window(canvas, palette, icons, input, ui, state, model, true);
            })
            .expect("离屏渲染应成功");
        command
    }

    fn render_offscreen(&mut self, input: &FrameInput) -> Offscreen {
        let Harness { gfx, palette, icons, ui, state, model } = self;
        gfx.render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
            let _ = draw_preview_window(canvas, palette, icons, input, ui, state, model, true);
        })
        .expect("离屏渲染应成功")
    }

    fn click(&mut self, x: f32, y: f32) -> Option<PreviewCommand> {
        let down = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x, y },
                InputEvent::PointerDown {
                    button: PointerButton::Left,
                    x,
                    y,
                    modifiers: Modifiers::NONE,
                },
            ],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        if down.is_some() {
            return down;
        }
        self.render(&FrameInput {
            events: vec![InputEvent::PointerUp {
                button: PointerButton::Left,
                x,
                y,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        })
    }

    fn wheel(&mut self, x: f32, y: f32, delta: f32) {
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::Wheel {
                delta,
                x,
                y,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }
}

fn gradient_image(id: u64, w: u32, h: u32) -> BgraImage {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255 / w.max(1)) as u8).min(230);
            let g = ((y * 255 / h.max(1)) as u8).min(220);
            let b = 180u8.wrapping_add((x + y) as u8 / 2);
            data.extend_from_slice(&[b, g, r, 255]);
        }
    }
    BgraImage::new(id, w, h, data).expect("非空位图")
}

fn rich_markdown() -> String {
    let mut s = String::from(
        "# Craftools 预览\n\n段落包含 **粗体**、*斜体*、`行内代码`、~~删除线~~ 与 [链接](https://example.com)。\n\n> 引用块展示主题强调色。\n\n- 项目一\n- [x] 已完成任务\n1. 有序一\n2. 有序二\n\n| 名称 | 数量 |\n| :--- | ---: |\n| A | 12 |\n| B | 34 |\n\n```rust\nfn main() { println!(\"hello\"); }\n```\n\n---\n\n",
    );
    for i in 0..40 {
        s.push_str(&format!("长段落 {i}：用于验证预览内容在固定窗口高度内可以滚动而不溢出。\n\n"));
    }
    s
}

fn model_with(name: &str, path: &str, content: PreviewContent) -> PreviewModel {
    PreviewModel {
        item_name: name.to_string(),
        path: Some(PathBuf::from(path)),
        icon: IconSlot::PreviewDoc,
        content,
    }
}

#[test]
fn offscreen_preview_renders_image_text_markdown_and_info_in_dark_and_light() {
    let snapshot_dir = std::env::var_os("CRAFTOOLS_D2D_SNAPSHOT_DIR").map(PathBuf::from);
    let cases: Vec<(&str, PreviewModel)> = vec![
        (
            "image",
            model_with(
                "Liquid Glass 设计稿.png",
                "D:\\WorkSpace\\Design\\Liquid Glass 设计稿.png",
                PreviewContent::Image {
                    image: Some(gradient_image(1, 96, 64)),
                    info: "图片 · 96 × 64 像素 · 24.0 KB\n修改时间: 2026-12-20 10:00".to_string(),
                    error: None,
                    openable: true,
                },
            ),
        ),
        (
            "text",
            model_with(
                "说明.txt",
                "D:\\WorkSpace\\docs\\说明.txt",
                PreviewContent::Text {
                    content: (0..80)
                        .map(|i| format!("第 {i:02} 行：这是一段用于验证等宽文本预览与滚动条行为的示例内容。"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    truncated: false,
                    omitted: 0,
                    info: "文本预览 · 6.4 KB\n修改时间: 2026-12-20 10:00".to_string(),
                    error: None,
                    openable: true,
                },
            ),
        ),
        (
            "markdown",
            model_with(
                "README.md",
                "D:\\WorkSpace\\Craftools\\README.md",
                PreviewContent::Markdown {
                    content: rich_markdown(),
                    truncated: false,
                    omitted: 0,
                    info: "Markdown 预览 · 8.0 KB\n修改时间: 2026-12-20 10:00".to_string(),
                    error: None,
                    openable: true,
                },
            ),
        ),
        (
            "info",
            model_with(
                "Craftools",
                "D:\\WorkSpace\\Craftools",
                PreviewContent::Info {
                    info: "目录\n类型: 文件夹\n修改时间: 2026-12-20 10:00\n路径: D:\\WorkSpace\\Craftools"
                        .to_string(),
                },
            ),
        ),
        (
            "empty",
            PreviewModel::default(),
        ),
    ];
    for (mode_name, mode) in [("dark", ThemeMode::Dark), ("light", ThemeMode::Light)] {
        for (name, model) in &cases {
            let mut h = Harness::with_theme(model.clone(), mode);
            let input = FrameInput::default();
            let off = h.render_offscreen(&input);
            let (ow, oh) = off.size_px();
            assert_eq!((ow, oh), (W as u32, H as u32));
            let rgba = off.read_rgba().expect("读取离屏像素失败");
            let mut min_l = 255u8;
            let mut max_l = 0u8;
            for px in rgba.as_chunks::<4>().0.iter().step_by(37) {
                let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
                min_l = min_l.min(l);
                max_l = max_l.max(l);
            }
            assert!(
                max_l.saturating_sub(min_l) > 40,
                "{mode_name}/{name}: contrast too flat (min={min_l}, max={max_l})"
            );
            if let Some(dir) = &snapshot_dir {
                let path = dir.join(format!("preview_{name}_{mode_name}.png"));
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                off.save_png(&path).expect("应写出预览窗口快照");
            }
        }
    }
}

#[test]
fn clicking_close_button_reports_close_command() {
    let mut h = Harness::new(model_with(
        "README.md",
        "D:\\WorkSpace\\Craftools\\README.md",
        PreviewContent::Info { info: "说明".to_string() },
    ));
    let _ = h.render(&FrameInput::default());
    // 关闭按钮位于右上角：x = W - PAD_X(16) - CLOSE_SIZE(28)，y = PAD_TOP(10) + 4。
    let cmd = h.click(W - 30.0, 28.0);
    assert_eq!(cmd, Some(PreviewCommand::Close));
}

#[test]
fn info_open_button_reports_open_path_command() {
    let path = PathBuf::from("D:\\WorkSpace\\Craftools");
    let mut h = Harness::new(model_with(
        "Craftools",
        "D:\\WorkSpace\\Craftools",
        PreviewContent::Info { info: "目录".to_string() },
    ));
    let _ = h.render(&FrameInput::default());
    let cmd = h.click(70.0, 94.0);
    assert_eq!(cmd, Some(PreviewCommand::OpenPath(path)));
}

#[test]
fn scrolling_inside_text_preview_moves_its_scroll_offset() {
    let mut h = Harness::new(model_with(
        "说明.txt",
        "D:\\WorkSpace\\docs\\说明.txt",
        PreviewContent::Text {
            content: (0..80)
                .map(|i| format!("第 {i:02} 行：用于验证滚动偏移会随滚轮变化。"))
                .collect::<Vec<_>>()
                .join("\n"),
            truncated: false,
            omitted: 0,
            info: "文本预览 · 4 KB".to_string(),
            error: None,
            openable: false,
        },
    ));
    let _ = h.render(&FrameInput::default());
    h.wheel(300.0, 320.0, -120.0);
    let id = WidgetId::new("preview_text_scroll");
    assert!(
        h.ui.scroll_offset(id) > 0.0,
        "wheel down should scroll text preview, offset={}",
        h.ui.scroll_offset(id)
    );
}

#[test]
fn scrolling_inside_markdown_preview_moves_its_scroll_offset() {
    let mut h = Harness::new(model_with(
        "README.md",
        "D:\\WorkSpace\\README.md",
        PreviewContent::Markdown {
            content: rich_markdown(),
            truncated: false,
            omitted: 0,
            info: "Markdown 预览 · 8 KB".to_string(),
            error: None,
            openable: false,
        },
    ));
    let _ = h.render(&FrameInput::default());
    let _ = h.render(&FrameInput::default());
    h.wheel(300.0, 320.0, -120.0);
    let id = WidgetId::new("preview_md_scroll");
    assert!(
        h.ui.scroll_offset(id) > 0.0,
        "wheel down should scroll markdown preview, offset={}",
        h.ui.scroll_offset(id)
    );
}
