//! 阶段 5 原生设置窗口（含视频编辑页）离屏集成测试：用 WIC 离屏目标驱动真实
//! `draw_settings_window`，覆盖九个页签暗/亮出图、页签导航、文本编辑与失焦保存、
//! 快捷键录制、视频时间轴拖动裁剪/换序/定位与播放控制命令。

#![allow(clippy::chunks_exact_to_as_chunks)]

use craftools_ui::image::BgraImage;
use craftools_ui::input::Modifiers;
use craftools_ui::settings::{
    draw_settings_window, transfer_dialog_size, AwakeModeOption, AwakeOptionView, AwakeView,
    BookmarkView, DropDeviceView, DropFileView, DropIncomingView, DropPinPromptView,
    DropProgressView, DropResultView, DropStatusTone, DropTransferView, DropView, DurationChoice,
    FilmstripView, HotkeyRowView, IndexView, PackStatusView,
    PackView, RuleView, SettingsCommand,
    SettingsModel, SettingsNoteView, SettingsState, SettingsTab, ThemeOption, TrayChoiceView,
    TrayMenuOptionView, UpdateView, VideoClipView, VideoEditorView,
};
use craftools_ui::{
    Color, FrameInput, GfxDevice, IconCache, InputEvent, Offscreen, Palette, PointerButton,
    ThemeMode, UiState,
};

const W: f32 = craftools_ui::settings::DEFAULT_WIDTH;
const H: f32 = craftools_ui::settings::DEFAULT_HEIGHT;

struct Harness {
    gfx: GfxDevice,
    palette: Palette,
    icons: IconCache,
    ui: UiState,
    state: SettingsState,
    model: SettingsModel,
}

impl Harness {
    fn new(model: SettingsModel) -> Self {
        Self::with_theme(model, ThemeMode::Dark)
    }

    fn with_theme(model: SettingsModel, mode: ThemeMode) -> Self {
        Self {
            gfx: GfxDevice::new().expect("D3D11/D2D 设备应可创建"),
            palette: Palette::for_mode(mode).with_liquid(true),
            icons: IconCache::new(),
            ui: UiState::new(),
            state: SettingsState::new(),
            model,
        }
    }

    fn render(&mut self, input: &FrameInput) -> Offscreen {
        self.render_sized(W, H, input)
    }

    fn render_sized(&mut self, w: f32, h: f32, input: &FrameInput) -> Offscreen {
        let Harness { gfx, palette, icons, ui, state, model } = self;
        gfx.render_offscreen(w, h, 1.0, Color::TRANSPARENT, |canvas| {
            draw_settings_window(canvas, palette, icons, input, ui, state, model, true);
        })
        .expect("离屏渲染应成功")
    }

    fn idle(&mut self) {
        let _ = self.render(&FrameInput::default());
    }

    fn keys(&mut self, events: Vec<InputEvent>) {
        let _ = self.render(&FrameInput {
            events,
            pointer: None,
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn click(&mut self, x: f32, y: f32) {
        let _ = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x, y },
                InputEvent::PointerDown { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE },
            ],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::PointerUp { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn pointer_down(&mut self, x: f32, y: f32) {
        let _ = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x, y },
                InputEvent::PointerDown { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE },
            ],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn pointer_move(&mut self, x: f32, y: f32) {
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::PointerMove { x, y }],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn pointer_up(&mut self, x: f32, y: f32) {
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::PointerUp { button: PointerButton::Left, x, y, modifiers: Modifiers::NONE }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn wheel(&mut self, x: f32, y: f32, delta: f32) {
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::Wheel { delta, x, y, modifiers: Modifiers::NONE }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn take_commands(&mut self) -> Vec<SettingsCommand> {
        self.state.take_commands()
    }
}

fn gradient_image(id: u64, w: u32, h: u32) -> BgraImage {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let b = (40 + (x * 160 / w.max(1))) as u8;
            let g = (70 + (y * 120 / h.max(1))) as u8;
            let r = (90 + ((x + y) * 100 / (w + h).max(1))) as u8;
            data.extend_from_slice(&[b, g, r, 255]);
        }
    }
    BgraImage::new(id, w, h, data).expect("合成图像尺寸合法")
}

fn sample_video() -> VideoEditorView {
    let a = gradient_image(1001, 320, 180);
    let frame_a1 = gradient_image(1002, 160, 90);
    let frame_a2 = gradient_image(1003, 160, 90);
    let frame_b1 = gradient_image(1004, 160, 90);
    VideoEditorView {
        clips: vec![
            VideoClipView {
                id: 1,
                name: "demo-a.mp4".to_string(),
                path: r"D:\Videos\demo-a.mp4".to_string(),
                info_duration: 4.0,
                source_in: 0.2,
                source_out: 2.7,
            },
            VideoClipView {
                id: 2,
                name: "demo-b.mp4".to_string(),
                path: r"D:\Videos\demo-b.mp4".to_string(),
                info_duration: 3.5,
                source_in: 0.0,
                source_out: 3.0,
            },
        ],
        format_gif: false,
        quality: 78,
        gif_fps: 12,
        include_audio: true,
        info_width: 1920,
        info_height: 1080,
        info_duration: 5.5,
        info_fps: 30.0,
        info_has_audio: true,
        play_time: 1.2,
        playing: false,
        can_split: true,
        export_secs: 5.5,
        gif_too_long: false,
        exporting: false,
        last_output: None,
        error: None,
        preview: Some(a),
        filmstrips: vec![
            FilmstripView { path: r"D:\Videos\demo-a.mp4".to_string(), frames: vec![frame_a1, frame_a2] },
            FilmstripView { path: r"D:\Videos\demo-b.mp4".to_string(), frames: vec![frame_b1] },
        ],
    }
}

fn base_model(tab: SettingsTab) -> SettingsModel {
    let rules = vec![
        RuleView { id: "node_modules".to_string(), pattern: "node_modules".to_string(), kind_label: "目录名".to_string(), enabled: true },
        RuleView { id: "appdata".to_string(), pattern: r"C:\Users\*\AppData".to_string(), kind_label: "路径前缀".to_string(), enabled: false },
    ];
    SettingsModel {
        version: "0.9.6".to_string(),
        tab,
        tab_nonce: 1,
        status: Some(craftools_ui::settings::SettingsStatus { text: "设置已保存".to_string(), ok: true }),
        theme_pref: ThemeOption::System,
        system_light: false,
        resolved_theme_light: false,
        ui_language: "system".to_string(),
        ui_language_choices: vec![
            TrayChoiceView { value: "system".to_string(), label: "跟随系统".to_string() },
            TrayChoiceView { value: "zh-CN".to_string(), label: "简体中文".to_string() },
            TrayChoiceView { value: "en-US".to_string(), label: "English".to_string() },
        ],
        notifications_enabled: true,
        background_opacity: 50,
        background_blur: 60,
        start_with_windows: true,
        packaged: false,
        keep_last_results: true,
        launcher_show_frequent: true,
        launcher_show_recent: true,
        bookmarks: vec![
            BookmarkView { name: "项目文档".to_string(), url: "https://toputils.top/docs".to_string() },
            BookmarkView { name: "工作台".to_string(), url: "https://toputils.top/work".to_string() },
        ],
        notes: vec![
            SettingsNoteView { id: 11, summary: "买牛奶".to_string(), detail: "周末采购".to_string(), pinned: true, has_desc: true },
            SettingsNoteView { id: 12, summary: "会议纪要".to_string(), detail: "阶段 5 迁移".to_string(), pinned: false, has_desc: false },
        ],
        note_edit: None,
        text_sync_nonce: 1,
        awake_input_nonce: 0,
        index: IndexView {
            engine_error: None,
            entries: 832_676,
            files: 805_123,
            dirs: 27_553,
            cache_bytes: 36_700_000,
            scanning: false,
            progress_scanned: 0,
            progress_total: 0,
            excluded_entries: 1_286,
            rules,
            extra_exclusions: "node_modules\n.cache".to_string(),
            whitelist: r"D:\WorkSpace".to_string(),
        },
        screenshot_dir: r"C:\Users\Kris\Pictures\Craftools".to_string(),
        screenshot_default: r"C:\Users\Kris\Pictures\Craftools\Screenshots".to_string(),
        recording_dir: r"C:\Users\Kris\Videos\Craftools".to_string(),
        recording_default: r"C:\Users\Kris\Videos\Craftools\Recordings".to_string(),
        fps: 30,
        has_record_manager: true,
        video: Some(sample_video()),
        video_error: None,
        awake: AwakeView {
            mode: AwakeModeOption::SystemAndDisplay,
            minutes: Some(60),
            duration_choices: vec![
                DurationChoice { minutes: None, label: "无限期".to_string() },
                DurationChoice { minutes: Some(30), label: "30 分钟".to_string() },
                DurationChoice { minutes: Some(60), label: "1 小时".to_string() },
                DurationChoice { minutes: Some(120), label: "2 小时".to_string() },
            ],
            options: vec![
                AwakeOptionView { minutes: 30, label: "30 分钟".to_string(), enabled: true },
                AwakeOptionView { minutes: 60, label: "1 小时".to_string(), enabled: true },
            ],
            status_on: true,
            status_supported: true,
            status_mode_label: "系统与屏幕唤醒".to_string(),
            status_duration_label: "空闲 60 分钟后自动关闭".to_string(),
        },
        packs: vec![PackView {
            id: "ppocr-v6".to_string(),
            name: "PP-OCRv6 运行时".to_string(),
            version: "1.2.0".to_string(),
            kind: "ocr".to_string(),
            size_label: "86.4 MB".to_string(),
            description: "包含 PP-OCRv6 模型与 ONNX Runtime，截图文字识别自动优先使用。".to_string(),
            status: PackStatusView::Installed { version: "1.2.0".to_string(), size_label: "86.4 MB".to_string() },
        }],
        tray_click_action: "launcher".to_string(),
        tray_click_actions: vec![
            TrayChoiceView { value: "launcher".to_string(), label: "启动器".to_string() },
            TrayChoiceView { value: "settings".to_string(), label: "设置".to_string() },
            TrayChoiceView { value: "screenshot".to_string(), label: "截图".to_string() },
        ],
        tray_menu_options: vec![
            TrayMenuOptionView { value: "pin".to_string(), menu_label: "贴图".to_string(), desc: "剪贴板贴图".to_string(), selected: false },
            TrayMenuOptionView { value: "record".to_string(), menu_label: "录屏".to_string(), desc: "开始/停止录屏".to_string(), selected: true },
        ],
        find_mouse_enabled: true,
        find_mouse_ignore_fullscreen: true,
        hotkeys: vec![
            HotkeyRowView { action: "toggle_search".to_string(), label: "显示/隐藏启动器".to_string(), binding: "Alt+Space".to_string(), recording: false, can_clear: true },
            HotkeyRowView { action: "screenshot".to_string(), label: "区域截图".to_string(), binding: "Ctrl+Shift+A".to_string(), recording: false, can_clear: true },
            HotkeyRowView { action: "record".to_string(), label: "开始/停止录屏".to_string(), binding: String::new().to_string(), recording: false, can_clear: true },
            HotkeyRowView { action: "find_mouse".to_string(), label: "找鼠标".to_string(), binding: "Ctrl×3".to_string(), recording: false, can_clear: false },
        ],
        drop: Default::default(),
        data_dir: r"C:\Users\Kris\AppData\Local\Craftools".to_string(),
        log_file: r"C:\Users\Kris\AppData\Local\Craftools\logs\craftools.log".to_string(),
        update: UpdateView::Available { latest: "0.9.0".to_string(), notes: "原生设置窗口与视频编辑器迁移。".to_string() },
    }
}

#[test]
fn all_tabs_render_dark_and_light_with_rich_content() {
    let snapshot_dir = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR").ok();
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        for tab in SettingsTab::ALL {
            let mut h = Harness::with_theme(base_model(tab), mode);
            h.idle();
            let off = h.render(&FrameInput::default());
            let (ow, oh) = off.size_px();
            assert_eq!((ow, oh), (W as u32, H as u32));
            let rgba = off.read_rgba().expect("读取像素");
            let mut min_l = 255u8;
            let mut max_l = 0u8;
            for px in rgba.as_chunks::<4>().0.iter().step_by(29) {
                let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
                min_l = min_l.min(l);
                max_l = max_l.max(l);
            }
            assert!(max_l.saturating_sub(min_l) > 40, "{tab:?}/{mode:?} 画面层次不足");
            if let Some(dir) = &snapshot_dir {
                let path = std::path::Path::new(dir)
                    .join(format!("settings_{tab:?}_{}_980x680@1.0.png", mode.as_str()).to_lowercase());
                off.save_png(&path).expect("应写出设置窗口快照");
                assert!(path.is_file());
            }
        }
    }
}

#[test]
fn packs_tab_renders_bundled_packs_without_install_or_uninstall_controls() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let mut model = base_model(SettingsTab::Packs);
        model.packs = vec![
            PackView {
                id: "onnxruntime-cpu".to_string(),
                name: "ONNX Runtime (CPU)".to_string(),
                version: "1.20.1".to_string(),
                kind: "runtime".to_string(),
                size_label: "11.4 MB".to_string(),
                description: "随安装包内置的推理运行时。".to_string(),
                status: PackStatusView::Bundled {
                    version: "1.20.1".to_string(),
                    size_label: "11.4 MB".to_string(),
                },
            },
            PackView {
                id: "ppocr-mobile".to_string(),
                name: "PP-OCRv6 Mobile 模型".to_string(),
                version: "6.0.0".to_string(),
                kind: "ocr-model".to_string(),
                size_label: "29.7 MB".to_string(),
                description: "随安装包内置的 OCR 模型。".to_string(),
                status: PackStatusView::Bundled {
                    version: "6.0.0".to_string(),
                    size_label: "29.7 MB".to_string(),
                },
            },
        ];
        let mut h = Harness::with_theme(model, mode);
        h.idle();
        let off = h.render(&FrameInput::default());
        let rgba = off.read_rgba().expect("读取像素");
        let mut min_l = 255u8;
        let mut max_l = 0u8;
        for px in rgba.as_chunks::<4>().0.iter().step_by(29) {
            let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
        assert!(max_l.saturating_sub(min_l) > 40, "{mode:?} 内置组件页面层次不足");
        assert!(h.take_commands().is_empty(), "仅渲染内置组件页不应产生命令");
    }
}

#[test]
fn clicking_navigation_items_switches_tab_and_reports_tab_changed() {
    let mut h = Harness::new(base_model(SettingsTab::Index));
    h.idle();
    let rects = h.state.last_nav_rects.clone();
    assert_eq!(rects.len(), SettingsTab::ALL.len());
    let (_, capture_r) = rects.iter().find(|(t, _)| *t == SettingsTab::Capture).copied().expect("截图页签");
    h.click(capture_r.x + capture_r.w * 0.5, capture_r.y + capture_r.h * 0.5);
    assert_eq!(h.state.tab, SettingsTab::Capture);
    assert_eq!(h.take_commands(), vec![SettingsCommand::TabChanged(SettingsTab::Capture)]);
    // 再次点击当前页签不重复上报。
    h.click(capture_r.x + capture_r.w * 0.5, capture_r.y + capture_r.h * 0.5);
    assert!(h.take_commands().is_empty());
}

#[test]
fn model_tab_nonce_forces_ui_to_switch_requested_tab() {
    let mut h = Harness::new(base_model(SettingsTab::Index));
    h.idle();
    assert_eq!(h.state.tab, SettingsTab::Index);
    h.model.tab = SettingsTab::VideoEditor;
    h.model.tab_nonce += 1;
    h.idle();
    assert_eq!(h.state.tab, SettingsTab::VideoEditor);
}

#[test]
fn capture_directory_editor_keeps_typed_text_until_focus_loss_then_saves() {
    let mut h = Harness::new(base_model(SettingsTab::Capture));
    h.idle();
    // 截图目录输入框位于内容区第一张卡片顶部（content_x + CARD_PAD, scroll_top + CARD_PAD + 28 + 10 + 18 + 6）。
    let ex = craftools_ui::settings::PAD + craftools_ui::settings::NAV_W + 10.0;
    let cy_top = 8.0 + craftools_ui::settings::TOP_BAR_H + 8.0 + 36.0;
    let ix = ex + 14.0;
    let dir_y = cy_top + 14.0 + 28.0 + 10.0 + 18.0 + 6.0;
    h.click(ix + 30.0, dir_y + 17.0);
    assert!(h.take_commands().is_empty(), "聚焦编辑框不应立即上报保存");
    // 选中全部后输入新路径。
    h.keys(vec![InputEvent::KeyDown { vk: 0x41, modifiers: Modifiers { ctrl: true, shift: false, alt: false } }]);
    let mut events: Vec<InputEvent> = vec![
        InputEvent::KeyDown { vk: 0x41, modifiers: Modifiers { ctrl: true, shift: false, alt: false } },
    ];
    for ch in "D:\\Shots".encode_utf16() {
        events.push(InputEvent::Char { ch });
    }
    h.keys(events);
    // 点击空白区域使编辑器失焦，应上报包含新路径的 SaveDirs。
    h.click(ix + 300.0, cy_top + 430.0);
    let cmds = h.take_commands();
    let saved = cmds.iter().find_map(|c| match c {
        SettingsCommand::SaveDirs { screenshot_dir, explicit, .. } => Some((screenshot_dir.clone(), *explicit)),
        _ => None,
    });
    assert_eq!(saved, Some(("D:\\Shots".to_string(), false)), "失焦保存应携带输入的新目录且非显式保存: {cmds:?}");
}

#[test]
fn shortcuts_content_stays_inside_card_when_tray_actions_wrap() {
    let mut model = base_model(SettingsTab::Shortcuts);
    model.tray_click_actions = (0..12)
        .map(|i| TrayChoiceView {
            value: format!("action{i}"),
            label: format!("托盘动作 {i} 带一段较长名称"),
        })
        .collect();
    let mut h = Harness::new(model);
    h.idle();
    let content_bottom = h.state.last_shortcuts_content_bottom;
    let card_bottom = h.state.last_shortcuts_card_bottom;
    assert!(content_bottom > 0.0 && card_bottom > 0.0, "快捷键页应完成布局");
    assert!(
        content_bottom <= card_bottom,
        "快捷键页内容底边 {content_bottom} 不应越过卡片底边 {card_bottom}"
    );
}

#[test]
fn recording_hotkey_captures_vk_and_escape_cancels() {
    let mut model = base_model(SettingsTab::Shortcuts);
    model.hotkeys[0].recording = true;
    let mut h = Harness::new(model);
    h.idle();
    h.keys(vec![InputEvent::KeyDown {
        vk: 0x79,
        modifiers: Modifiers { ctrl: true, shift: false, alt: true },
    }]);
    assert_eq!(
        h.take_commands(),
        vec![SettingsCommand::HotkeyCapture { vk: 0x79, ctrl: true, shift: false, alt: true }]
    );
    h.keys(vec![InputEvent::KeyDown { vk: 0x1B, modifiers: Modifiers::NONE }]);
    assert_eq!(h.take_commands(), vec![SettingsCommand::HotkeyCancelRecord]);

    // 非录制状态下按键不产生热键命令。
    let mut idle = Harness::new(base_model(SettingsTab::Shortcuts));
    idle.idle();
    idle.keys(vec![InputEvent::KeyDown { vk: 0x79, modifiers: Modifiers::NONE }]);
    assert!(idle.take_commands().is_empty());
}

#[test]
fn escape_without_recording_returns_to_launcher() {
    let mut h = Harness::new(base_model(SettingsTab::Index));
    h.idle();
    h.keys(vec![InputEvent::KeyDown { vk: 0x1B, modifiers: Modifiers::NONE }]);
    assert_eq!(h.take_commands(), vec![SettingsCommand::BackToLauncher]);
}

#[test]
fn timeline_scrub_reports_timeline_time_for_clicked_position() {
    let mut h = Harness::new(base_model(SettingsTab::VideoEditor));
    h.idle();
    let tl = h.state.last_timeline_rect;
    let inner_x = tl.x + 2.0;
    let inner_w = tl.w - 4.0;
    let body_y = tl.y + 2.0 + 16.0 + (tl.h - 20.0) * 0.5;
    let click_x = inner_x + inner_w * 0.25;
    h.pointer_down(click_x, body_y);
    let cmds = h.take_commands();
    let t = cmds.iter().find_map(|c| match c {
        SettingsCommand::VideoScrub { time } => Some(*time),
        _ => None,
    }).expect("拖动缩略图空白处应上报播放定位");
    assert!((t - 5.5 * 0.25).abs() < 0.05, "定位时间应按总时长比例换算，实际 {t}");
    h.pointer_up(click_x, body_y);
}

#[test]
fn timeline_trim_handle_reports_clamped_source_out_range() {
    let mut h = Harness::new(base_model(SettingsTab::VideoEditor));
    h.idle();
    let tl = h.state.last_timeline_rect;
    let inner_x = tl.x + 2.0;
    let inner_w = tl.w - 4.0;
    let first_right = inner_x + inner_w * (2.5 / 5.5);
    let body_y = tl.y + 2.0 + 16.0 + (tl.h - 20.0) * 0.5;
    let press_x = first_right - 6.0;
    h.pointer_down(press_x, body_y);
    let _ = h.take_commands();
    h.pointer_move(press_x - 40.0, body_y);
    let cmds = h.take_commands();
    let trim = cmds.iter().find_map(|c| match c {
        SettingsCommand::VideoSetTrim { clip_id, source_in, source_out } => Some((*clip_id, *source_in, *source_out)),
        _ => None,
    }).expect("拖动右裁剪手柄应上报 VideoSetTrim");
    assert_eq!(trim.0, 1);
    assert!((trim.1 - 0.2).abs() < 1e-4);
    assert!(trim.2 < 2.7 && trim.2 > 2.2, "右端应向左缩短，实际 {}", trim.2);
    h.pointer_up(press_x - 40.0, body_y);
}

#[test]
fn timeline_reorder_band_reports_move_across_neighbor_midpoint() {
    let mut h = Harness::new(base_model(SettingsTab::VideoEditor));
    h.idle();
    let tl = h.state.last_timeline_rect;
    let inner_x = tl.x + 2.0;
    let inner_w = tl.w - 4.0;
    let first_right = inner_x + inner_w * (2.5 / 5.5);
    let band_y = tl.y + 2.0 + 8.0;
    let second_mid = (first_right + inner_x + inner_w) * 0.5;
    h.pointer_down(second_mid, band_y);
    let _ = h.take_commands();
    // 向左越过第一段中点，应把第二段移动到索引 0。
    h.pointer_move(inner_x + inner_w * (2.5 / 5.5) * 0.35, band_y);
    let cmds = h.take_commands();
    let moved = cmds.iter().find_map(|c| match c {
        SettingsCommand::VideoMoveClip { clip_id, index } => Some((*clip_id, *index)),
        _ => None,
    }).expect("拖动顶部手柄越过邻段中点应上报重排");
    assert_eq!(moved, (2, 0));
    h.pointer_up(inner_x + 10.0, band_y);
}

#[test]
fn video_controls_emit_play_split_and_export_format_commands() {
    let mut h = Harness::new(base_model(SettingsTab::VideoEditor));
    h.idle();
    let play = h.state.last_video_play_rect;
    h.click(play.x + play.w * 0.5, play.y + play.h * 0.5);
    assert!(h.take_commands().contains(&SettingsCommand::VideoPlayToggle));
    let split = h.state.last_video_split_rect;
    h.click(split.x + split.w * 0.5, split.y + split.h * 0.5);
    assert!(h.take_commands().contains(&SettingsCommand::VideoSplit));

    // 向下滚动到导出设置卡片，点击 GIF 格式胶囊。
    for _ in 0..3 {
        h.wheel(500.0, 400.0, -320.0);
    }
    h.idle();
    let off = h.ui.scroll_offset(craftools_ui::settings::content_scroll_id());
    assert!(off > 100.0, "滚轮应滚动设置内容区，实际偏移 {off}");
    let gif_rect = h
        .state
        .last_video_format_rects
        .iter()
        .find(|(gif, _)| *gif)
        .map(|(_, r)| *r)
        .expect("应记录 GIF 胶囊矩形");
    h.click(gif_rect.x + gif_rect.w * 0.5, gif_rect.y - off + gif_rect.h * 0.5);
    let cmds = h.take_commands();
    assert!(cmds.contains(&SettingsCommand::VideoSetFormat { gif: true }), "点击 GIF 应上报格式切换: {cmds:?}");
}

fn running_drop_view() -> DropView {
    DropView {
        enabled: true,
        starting: false,
        running: true,
        refreshing: false,
        status_text: "正在监听 0.0.0.0:53317（https）".to_string(),
        status_tone: DropStatusTone::Active,
        fingerprint: "9f8e7d6c…".to_string(),
        device_name: "书房电脑".to_string(),
        device_name_placeholder: "DESKTOP-01".to_string(),
        port: "53317".to_string(),
        receive_dir: r"C:\Users\Kris\Downloads\Craftools".to_string(),
        receive_dir_placeholder: r"C:\Users\Kris\Downloads\Craftools".to_string(),
        require_confirm: true,
        pin: "2468".to_string(),
        encryption: true,
        devices: vec![
            DropDeviceView {
                fingerprint: "abc123456789".to_string(),
                alias: "Pixel 8".to_string(),
                detail: "Pixel 8 · mobile".to_string(),
                meta: "192.168.1.20 · https · 刚刚".to_string(),
            },
            DropDeviceView {
                fingerprint: "def987654321".to_string(),
                alias: "客厅 MacBook".to_string(),
                detail: "MacBook Pro · desktop".to_string(),
                meta: "192.168.1.33 · https · 12 秒前".to_string(),
            },
        ],
        incoming: None,
        transfer: None,
        outgoing: vec![DropProgressView {
            session_id: "send-1".to_string(),
            title: "设计稿.zip".to_string(),
            detail: "1.2 MB / 10.0 MB · 2.4 MB/s".to_string(),
            fraction: 0.12,
        }],
        incoming_progress: vec![DropProgressView {
            session_id: "recv-1".to_string(),
            title: "照片 等 3 个文件".to_string(),
            detail: "500.0 KB / 1.0 MB · 800.0 KB/s".to_string(),
            fraction: 0.5,
        }],
        pin_prompt: Some(DropPinPromptView {
            device_alias: "Pixel 8".to_string(),
            files_label: "报告.pdf".to_string(),
            error: "需要 PIN 或 PIN 错误（401）".to_string(),
        }),
        last_outgoing: Some(DropResultView {
            ok: false,
            text: "连接对端失败: 对端在 2 秒内无响应，请检查 Windows 防火墙是否允许专用网络".to_string(),
            can_reveal: false,
            text_preview: None,
        }),
        last_incoming: Some(DropResultView {
            ok: true,
            text: r"已接收文件到 C:\Users\Kris\Downloads\Craftools".to_string(),
            can_reveal: true,
            text_preview: None,
        }),
    }
}

fn drop_incoming_request() -> DropIncomingView {
    DropIncomingView {
        session_id: "session-42".to_string(),
        sender_alias: "小米手机".to_string(),
        sender_detail: "192.168.1.20 · https · 指纹 abc12345…".to_string(),
        files: vec![
            DropFileView {
                name: "项目资料.zip".to_string(),
                size_label: "42.0 MB".to_string(),
                kind: "application/zip".to_string(),
            },
            DropFileView {
                name: "说明.txt".to_string(),
                size_label: "1.2 KB".to_string(),
                kind: "text/plain".to_string(),
            },
        ],
        total_files: 7,
        total_size: "42.1 MB".to_string(),
        pin_required: true,
        remaining_secs: 45,
        text_preview: None,
        is_text_message: false,
    }
}

fn drop_incoming_text_message() -> DropIncomingView {
    DropIncomingView {
        session_id: "session-text".to_string(),
        sender_alias: "Strategic Pumpkin".to_string(),
        sender_detail: "192.168.5.40 · https · 指纹 A9BA52D6…".to_string(),
        files: vec![DropFileView {
            name: "582d636e-9350-4477-a6ff-605a7e1cddc0.txt".to_string(),
            size_label: "11 B".to_string(),
            kind: "文字".to_string(),
        }],
        total_files: 1,
        total_size: "11 B".to_string(),
        pin_required: false,
        remaining_secs: 49,
        text_preview: Some("你好，LocalSend！".to_string()),
        is_text_message: true,
    }
}

#[test]
fn drop_transfer_dialog_shows_progress_and_keeps_result_until_closed() {
    let view = DropTransferView {
        session_id: "send-1".to_string(),
        incoming: false,
        peer_alias: "Pixel 8".to_string(),
        items: vec![DropProgressView {
            session_id: "send-1".to_string(),
            title: "设计稿.zip".to_string(),
            detail: "1.2 MB / 10.0 MB · 2.4 MB/s".to_string(),
            fraction: 0.12,
        }],
        result: None,
    };
    let (dw, dh) = transfer_dialog_size(&view);
    assert_eq!(dw, 640.0);
    let mut model = base_model(SettingsTab::Drop);
    model.drop = running_drop_view();
    model.drop.transfer = Some(view);
    let mut h = Harness::new(model);
    h.idle();
    let off = h.render_sized(dw, dh, &FrameInput::default());
    assert_eq!(off.size_px(), (dw as u32, dh as u32));
    assert!(h.take_commands().is_empty(), "仅渲染进度对话框不应发送命令");
    let rgba = off.read_rgba().expect("读取像素");
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    for px in rgba.as_chunks::<4>().0.iter().step_by(17) {
        let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
        min_l = min_l.min(l);
        max_l = max_l.max(l);
    }
    assert!(max_l.saturating_sub(min_l) > 40, "进度对话框应渲染层次");
    // 取消按钮位于卡片右下角（Harness::click 按默认 W×H 画布渲染，底部 14 留白 + 30 按钮高）。
    let button_y = H - 14.0 - 15.0;
    h.click(W - 16.0 - 32.0, button_y);
    assert_eq!(
        h.take_commands(),
        vec![SettingsCommand::DropCancelTransfer {
            session_id: "send-1".to_string()
        }],
        "进度中点击取消应上报取消会话"
    );

    // 完成后结果保留在对话框中，直到点击关闭；文字结果提供复制入口。
    let done = DropTransferView {
        session_id: "recv-1".to_string(),
        incoming: true,
        peer_alias: "小米手机".to_string(),
        items: Vec::new(),
        result: Some(DropResultView {
            ok: true,
            text: "已接收文字消息，已复制到剪贴板".to_string(),
            can_reveal: true,
            text_preview: Some("你好，LocalSend！".to_string()),
        }),
    };
    let (dw, dh) = transfer_dialog_size(&done);
    let mut model = base_model(SettingsTab::Drop);
    model.drop = running_drop_view();
    model.drop.transfer = Some(done);
    let mut h = Harness::new(model);
    h.idle();
    let off = h.render_sized(dw, dh, &FrameInput::default());
    assert_eq!(off.size_px(), (dw as u32, dh as u32));
    assert!(h.take_commands().is_empty());
    let button_y = H - 14.0 - 15.0;
    // 关闭按钮在最右侧。
    h.click(W - 16.0 - 32.0, button_y);
    assert_eq!(
        h.take_commands(),
        vec![SettingsCommand::DropDismissTransfer],
        "完成态点击关闭只应关闭对话框"
    );
    // 复制文字按钮位于关闭按钮左侧（宽约 100）。
    h.click(W - 16.0 - 64.0 - 8.0 - 50.0, button_y);
    assert_eq!(
        h.take_commands(),
        vec![SettingsCommand::DropCopyLastIncomingText],
        "完成态应可直接复制收到的文字"
    );
}

#[test]
fn localsend_tab_uses_localsend_name_in_navigation() {
    assert_eq!(SettingsTab::Drop.label(), "LocalSend");
}

#[test]
fn drop_tab_renders_running_devices_transfers_pin_prompt_and_results() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let mut model = base_model(SettingsTab::Drop);
        model.drop = running_drop_view();
        let mut h = Harness::with_theme(model, mode);
        h.idle();
        let off = h.render(&FrameInput::default());
        let (ow, oh) = off.size_px();
        assert_eq!((ow, oh), (W as u32, H as u32));
        let rgba = off.read_rgba().expect("读取像素");
        let mut min_l = 255u8;
        let mut max_l = 0u8;
        for px in rgba.as_chunks::<4>().0.iter().step_by(29) {
            let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
        assert!(max_l.saturating_sub(min_l) > 40, "互传页/{mode:?} 画面层次不足");
        if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("settings_drop_running_{}_980x680@1.0.png", mode.as_str()));
            off.save_png(&path).expect("应写出互传页快照");
        }
        h.wheel(600.0, 420.0, -400.0);
        h.idle();
        let off_mid = h.render(&FrameInput::default());
        if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("settings_drop_running_{}_scroll400.png", mode.as_str()));
            off_mid.save_png(&path).expect("应写出互传页滚动中快照");
        }
        for _ in 0..8 {
            h.wheel(600.0, 420.0, -400.0);
        }
        h.idle();
        let off = h.render(&FrameInput::default());
        let rgba = off.read_rgba().expect("读取像素");
        let mut min_l = 255u8;
        let mut max_l = 0u8;
        for y in (300..620).step_by(3) {
            for x in (220..940).step_by(5) {
                let idx = ((y * W as u32 + x) * 4) as usize;
                let l = ((rgba[idx] as u16 + rgba[idx + 1] as u16 + rgba[idx + 2] as u16) / 3) as u8;
                min_l = min_l.min(l);
                max_l = max_l.max(l);
            }
        }
        assert!(
            max_l.saturating_sub(min_l) > 60,
            "{mode:?} 滚动后的内容区应显示下方卡片（裁剪区不随滚动偏移上移），亮度跨度 {min_l}..{max_l}"
        );
        if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("settings_drop_running_{}_scrolled.png", mode.as_str()));
            off.save_png(&path).expect("应写出互传页滚动后快照");
        }
    }
}

#[test]
fn incoming_request_modal_renders_and_escape_rejects_without_leaving_settings() {
    let incoming = drop_incoming_request();
    let (dw, dh) = craftools_ui::settings::incoming_dialog_size(&incoming);
    assert_eq!(dw, 640.0);
    assert!(dh < 340.0, "单文件确认窗应贴合内容高度，实际 {dh}");
    let mut model = base_model(SettingsTab::Drop);
    model.drop = running_drop_view();
    model.drop.pin_prompt = None;
    model.drop.incoming = Some(incoming);
    let mut h = Harness::new(model);
    h.idle();
    let off = h.render_sized(dw, dh, &FrameInput::default());
    let (ow, oh) = off.size_px();
    assert_eq!((ow, oh), (dw as u32, dh as u32));
    assert!(h.take_commands().is_empty(), "仅渲染不应自动接受或拒绝");
    let rgba = off.read_rgba().expect("读取像素");
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    for px in rgba.as_chunks::<4>().0.iter().step_by(17) {
        let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
        min_l = min_l.min(l);
        max_l = max_l.max(l);
    }
    assert!(max_l.saturating_sub(min_l) > 40, "接收确认窗应渲染背景与面板层次");
    if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
        let path = std::path::Path::new(&dir).join("settings_drop_incoming_files_640x_dark.png");
        off.save_png(&path).expect("应写出接收确认弹窗快照");
    }
    h.keys(vec![InputEvent::KeyDown { vk: 0x1B, modifiers: Modifiers::NONE }]);
    let cmds = h.take_commands();
    assert_eq!(
        cmds,
        vec![SettingsCommand::DropRejectIncoming {
            session_id: "session-42".to_string()
        }],
        "Esc 应拒绝当前接收请求，而不是返回启动器"
    );
}

#[test]
fn incoming_text_message_modal_renders_preview_and_uses_compact_dialog_size() {
    let incoming = drop_incoming_text_message();
    let (dw, dh) = craftools_ui::settings::incoming_dialog_size(&incoming);
    assert_eq!(dw, 640.0);
    assert!((250.0..=320.0).contains(&dh), "文字消息对话框应贴合短消息内容高度，实际 {dh}");
    let mut model = base_model(SettingsTab::Drop);
    model.drop = running_drop_view();
    model.drop.incoming = Some(incoming.clone());
    let mut h = Harness::new(model);
    h.idle();
    let off = h.render_sized(dw, dh, &FrameInput::default());
    assert_eq!(off.size_px(), (dw as u32, dh as u32));
    assert!(h.take_commands().is_empty());
    let rgba = off.read_rgba().expect("读取像素");
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    for px in rgba.as_chunks::<4>().0.iter().step_by(17) {
        let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
        min_l = min_l.min(l);
        max_l = max_l.max(l);
    }
    assert!(max_l.saturating_sub(min_l) > 40, "文字消息弹窗应渲染预览层次");
    if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
        let path = std::path::Path::new(&dir).join("settings_drop_incoming_text_compact_dark.png");
        off.save_png(&path).expect("应写出文字消息弹窗快照");
    }
    h.keys(vec![InputEvent::KeyDown { vk: 0x1B, modifiers: Modifiers::NONE }]);
    assert_eq!(
        h.take_commands(),
        vec![SettingsCommand::DropRejectIncoming {
            session_id: "session-text".to_string()
        }]
    );
}

#[test]
fn text_message_modal_uses_tinted_translucent_glass_in_dark_and_light() {
    let incoming = drop_incoming_text_message();
    let (dw, dh) = craftools_ui::settings::incoming_dialog_size(&incoming);
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let mut model = base_model(SettingsTab::Drop);
        model.drop = running_drop_view();
        model.drop.incoming = Some(incoming.clone());
        let mut h = Harness::with_theme(model, mode);
        h.idle();
        let off = h.render_sized(dw, dh, &FrameInput::default());
        assert_eq!(off.size_px(), (dw as u32, dh as u32));
        let rgba = off.read_rgba().expect("读取像素");
        // 背景来自低不透明度着色玻璃叠加桌面底色：左上角边框应带主题着色而非纯黑/纯白。
        let idx = 30 * dw as usize * 4 + 30 * 4;
        let (r, g, b) = (rgba[idx] as i32, rgba[idx + 1] as i32, rgba[idx + 2] as i32);
        let chroma = (r - g).abs().max((g - b).abs()).max((r - b).abs());
        assert!(chroma >= 8, "{mode:?} 弹窗背景应带低饱和主题着色，实际 rgb=({r},{g},{b})");
        let mid = (dw as usize * 4) * (dh as usize / 2) + (dw as usize / 2) * 4;
        let lum = (rgba[mid] as u16 + rgba[mid + 1] as u16 + rgba[mid + 2] as u16) / 3;
        if mode == ThemeMode::Light {
            assert!(lum > 120, "浅色弹窗应保持明亮，实际中心亮度 {lum}");
        } else {
            assert!(lum < 190, "深色弹窗应保持低明度，实际中心亮度 {lum}");
        }
        if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir).join(format!(
                "settings_drop_incoming_text_compact_{}.png",
                mode.as_str()
            ));
            off.save_png(&path).expect("应写出文字消息弹窗快照");
        }
    }
}

#[test]
fn modal_tint_stays_stable_when_blur_changes_because_real_blur_lives_in_host_layer() {
    let incoming = drop_incoming_text_message();
    let (dw, dh) = craftools_ui::settings::incoming_dialog_size(&incoming);
    let render = |mode: ThemeMode, blur: u8| {
        let mut model = base_model(SettingsTab::Drop);
        model.drop = running_drop_view();
        model.drop.incoming = Some(incoming.clone());
        let mut h = Harness::with_theme(model, mode);
        h.palette = Palette::for_mode(mode)
            .with_liquid(true)
            .with_glass_tuning(50)
            .with_glass_blur(blur);
        h.idle();
        h.render_sized(dw, dh, &FrameInput::default())
            .read_rgba()
            .expect("读取像素")
    };
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let zero = render(mode, 0);
        let full = render(mode, 100);
        assert_eq!(
            zero, full,
            "{mode:?} 背景模糊由窗口最底层 HostBackdrop 层呈现，D2D 卡片不应随 blur 变白或叠加磨砂层"
        );
    }
}

#[test]
fn appearance_language_pills_emit_selected_language_and_skip_active_option() {
    let mut h = Harness::new(base_model(SettingsTab::Appearance));
    h.idle();
    let pills = h.state.last_language_pill_rects.clone();
    assert_eq!(pills.len(), 3, "应渲染跟随系统/简体中文/English 三个语言选项");
    // 第 1 项「简体中文」当前未选中，点击应上报 zh-CN；当前选中的「跟随系统」点击不重复上报。
    let zh = pills[1];
    h.click(zh.x + zh.w * 0.5, zh.y + zh.h * 0.5);
    assert_eq!(h.take_commands(), vec![SettingsCommand::SetUiLanguage("zh-CN".to_string())]);
    let sys = pills[0];
    h.click(sys.x + sys.w * 0.5, sys.y + sys.h * 0.5);
    assert!(h.take_commands().is_empty(), "点击当前生效的语言选项不应重复上报");
    let en = pills[2];
    h.click(en.x + en.w * 0.5, en.y + en.h * 0.5);
    assert_eq!(h.take_commands(), vec![SettingsCommand::SetUiLanguage("en-US".to_string())]);
}

#[test]
fn appearance_background_sliders_emit_live_opacity_and_blur_commands() {
    let mut h = Harness::new(base_model(SettingsTab::Appearance));
    h.idle();
    let op = h.state.last_background_opacity_rect;
    let bl = h.state.last_background_blur_rect;
    assert!(op.w > 200.0 && op.h > 0.0, "不透明度滑块应渲染并记录矩形");
    assert!(bl.w > 200.0 && bl.h > 0.0, "模糊滑块应渲染并记录矩形");
    // 点击不透明度滑块左侧约 25% 位置。
    h.click(op.x + op.w * 0.25, op.y + op.h * 0.5);
    let cmds = h.take_commands();
    let Some(SettingsCommand::SetBackgroundOpacity(v)) = cmds.iter().find(|c| matches!(c, SettingsCommand::SetBackgroundOpacity(_))) else {
        panic!("应上报 SetBackgroundOpacity，实际 {cmds:?}");
    };
    assert!(*v >= 15 && *v <= 35, "约 25% 位置应给出接近 25 的不透明度，实际 {v}");
    assert!(h.take_commands().is_empty());
    // 点击模糊滑块右侧约 75% 位置。
    h.click(bl.x + bl.w * 0.75, bl.y + bl.h * 0.5);
    let cmds = h.take_commands();
    let Some(SettingsCommand::SetBackgroundBlur(v)) = cmds.iter().find(|c| matches!(c, SettingsCommand::SetBackgroundBlur(_))) else {
        panic!("应上报 SetBackgroundBlur，实际 {cmds:?}");
    };
    assert!(*v >= 65 && *v <= 85, "约 75% 位置应给出接近 75 的模糊值，实际 {v}");
    assert!(h.take_commands().is_empty());
}

#[test]
fn long_text_message_dialog_expands_with_bounded_preview_height() {
    let short = craftools_ui::settings::incoming_dialog_size(&drop_incoming_text_message());
    let mut long = drop_incoming_text_message();
    long.text_preview = Some("这是一段较长的文字消息，用来验证预览区域会随内容增高但不会无限撑大窗口。".repeat(12));
    let (w, h) = craftools_ui::settings::incoming_dialog_size(&long);
    assert_eq!(w, 640.0);
    assert!(h > short.1 + 60.0, "长预览应增加对话框高度：短 {} 长 {h}", short.1);
    assert!(h <= 460.0, "预览框高度应封顶，对话框保持紧凑，实际 {h}");
}

#[test]
fn received_text_result_offers_copy_preview_action() {
    let mut model = base_model(SettingsTab::Drop);
    model.drop = running_drop_view();
    model.drop.pin_prompt = None;
    model.drop.last_outgoing = None;
    model.drop.last_incoming = Some(DropResultView {
        ok: true,
        text: "已接收文字消息（已复制到剪贴板）".to_string(),
        can_reveal: true,
        text_preview: Some("你好，LocalSend！".to_string()),
    });
    let mut h = Harness::new(model);
    h.idle();
    let off = h.render(&FrameInput::default());
    assert_eq!(off.size_px(), (W as u32, H as u32));
}

#[test]
fn drop_tab_starting_and_port_conflict_states_render_unavailable_hint() {
    let mut model = base_model(SettingsTab::Drop);
    model.drop.enabled = true;
    model.drop.running = false;
    model.drop.starting = true;
    model.drop.status_text = "正在启动…".to_string();
    model.drop.status_tone = DropStatusTone::Starting;
    let mut h = Harness::new(model.clone());
    h.idle();
    let starting_pixels = h.render(&FrameInput::default()).read_rgba().expect("读取像素");

    model.drop.starting = false;
    model.drop.status_text = "端口 53317 被占用（可能已运行 LocalSend）".to_string();
    model.drop.status_tone = DropStatusTone::Error;
    let mut h2 = Harness::new(model);
    h2.idle();
    let conflict_pixels = h2.render(&FrameInput::default()).read_rgba().expect("读取像素");
    assert_ne!(starting_pixels, conflict_pixels, "启动中与端口占用状态应展示不同内容");
}
