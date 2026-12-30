//! 英文界面设置窗口离屏回归：在独立测试二进制中通过 `CRAFTOOLS_UI_LANG=en-US` 固定英文，
//! 验证侧边栏、背景外观、LocalSend、截图录屏、保持唤醒等页面里变长的英文标签不会溢出到
//! 相邻控件（`SettingsState::last_label_overflow` 记录每帧自适应标签的最大溢出量）。

use craftools_ui::settings::{
    draw_settings_window, AwakeModeOption, AwakeOptionView, AwakeView, BookmarkView,
    DurationChoice, HotkeyRowView, IndexView, PackStatusView, PackView, RuleView, SettingsModel,
    SettingsNoteView, SettingsState, SettingsStatus, SettingsTab, ThemeOption, TrayChoiceView,
    TrayMenuOptionView, UpdateView,
};
use craftools_ui::{
    Color, FrameInput, GfxDevice, IconCache, Offscreen, Palette, ThemeMode, UiState,
};

const W: f32 = craftools_ui::settings::DEFAULT_WIDTH;
const H: f32 = craftools_ui::settings::DEFAULT_HEIGHT;

fn use_english_interface() {
    // SAFETY: 本测试二进制只验证英文界面，所有测试在首次调用 i18n 前都写入同一值。
    unsafe {
        std::env::set_var("CRAFTOOLS_UI_LANG", "en-US");
    }
}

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
        Self {
            gfx: GfxDevice::new().expect("D3D11/D2D 设备应可创建"),
            palette: Palette::for_mode(ThemeMode::Dark).with_liquid(true),
            icons: IconCache::new(),
            ui: UiState::new(),
            state: SettingsState::new(),
            model,
        }
    }

    fn render_sized(&mut self, w: f32, h: f32, input: &FrameInput) -> Offscreen {
        let Harness { gfx, palette, icons, ui, state, model } = self;
        gfx.render_offscreen(w, h, 1.0, Color::TRANSPARENT, |canvas| {
            draw_settings_window(canvas, palette, icons, input, ui, state, model, true);
        })
        .expect("离屏渲染应成功")
    }

    fn idle(&mut self) {
        let _ = self.render_sized(W, H, &FrameInput::default());
    }
}

fn base_model(tab: SettingsTab) -> SettingsModel {
    SettingsModel {
        version: "0.9.6".to_string(),
        tab,
        tab_nonce: 1,
        status: Some(SettingsStatus { text: "设置已保存".to_string(), ok: true }),
        theme_pref: ThemeOption::System,
        system_light: false,
        resolved_theme_light: false,
        ui_language: "en-US".to_string(),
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
        bookmarks: vec![BookmarkView {
            name: "Project docs".to_string(),
            url: "https://toputils.top/docs".to_string(),
        }],
        notes: vec![SettingsNoteView {
            id: 11,
            summary: "Buy milk".to_string(),
            detail: "Weekend shopping".to_string(),
            pinned: true,
            has_desc: true,
        }],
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
            rules: vec![RuleView {
                id: "node_modules".to_string(),
                pattern: "node_modules".to_string(),
                kind_label: "目录名".to_string(),
                enabled: true,
            }],
            extra_exclusions: "node_modules\n.cache".to_string(),
            whitelist: r"D:\WorkSpace".to_string(),
        },
        screenshot_dir: r"C:\Users\Kris\Pictures\Craftools".to_string(),
        screenshot_default: r"C:\Users\Kris\Pictures\Craftools\Screenshots".to_string(),
        recording_dir: r"C:\Users\Kris\Videos\Craftools".to_string(),
        recording_default: r"C:\Users\Kris\Videos\Craftools\Recordings".to_string(),
        fps: 30,
        has_record_manager: true,
        video: None,
        video_error: None,
        awake: AwakeView {
            mode: AwakeModeOption::SystemAndDisplay,
            minutes: Some(60),
            duration_choices: vec![
                DurationChoice { minutes: None, label: "无限期".to_string() },
                DurationChoice { minutes: Some(30), label: "30 分钟".to_string() },
                DurationChoice { minutes: Some(60), label: "1 小时".to_string() },
            ],
            options: vec![AwakeOptionView { minutes: 30, label: "30 分钟".to_string(), enabled: true }],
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
            status: PackStatusView::Installed {
                version: "1.2.0".to_string(),
                size_label: "86.4 MB".to_string(),
            },
        }],
        tray_click_action: "launcher".to_string(),
        tray_click_actions: vec![
            TrayChoiceView { value: "launcher".to_string(), label: "启动器".to_string() },
            TrayChoiceView { value: "settings".to_string(), label: "设置".to_string() },
            TrayChoiceView { value: "screenshot".to_string(), label: "截图".to_string() },
        ],
        tray_menu_options: vec![
            TrayMenuOptionView {
                value: "pin".to_string(),
                menu_label: "贴图".to_string(),
                desc: "剪贴板贴图".to_string(),
                selected: false,
            },
            TrayMenuOptionView {
                value: "record".to_string(),
                menu_label: "录屏".to_string(),
                desc: "开始/停止录屏".to_string(),
                selected: true,
            },
        ],
        find_mouse_enabled: true,
        find_mouse_ignore_fullscreen: true,
        hotkeys: vec![
            HotkeyRowView {
                action: "toggle_search".to_string(),
                label: "显示/隐藏启动器".to_string(),
                binding: "Alt+Space".to_string(),
                recording: false,
                can_clear: true,
            },
            HotkeyRowView {
                action: "screenshot".to_string(),
                label: "区域截图".to_string(),
                binding: "Ctrl+Shift+A".to_string(),
                recording: false,
                can_clear: true,
            },
        ],
        drop: Default::default(),
        data_dir: r"C:\Users\Kris\AppData\Local\Craftools".to_string(),
        log_file: r"C:\Users\Kris\AppData\Local\Craftools\logs\craftools.log".to_string(),
        update: UpdateView::Available {
            latest: "0.9.0".to_string(),
            notes: "原生设置窗口与视频编辑器迁移。".to_string(),
        },
    }
}

#[test]
fn english_settings_labels_fit_within_available_space_on_every_tab() {
    use_english_interface();
    let snapshot_dir = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR").ok();
    for (w, h) in [(W, H), (craftools_ui::settings::MIN_WIDTH, craftools_ui::settings::MIN_HEIGHT)] {
        for tab in SettingsTab::ALL {
            let mut harness = Harness::new(base_model(tab));
            harness.idle();
            let off = harness.render_sized(w, h, &FrameInput::default());
            assert_eq!(off.size_px(), (w as u32, h as u32));
            assert!(
                harness.state.last_label_overflow <= 0.0,
                "{tab:?} 在 {w}x{h} 英文标签溢出 {} px",
                harness.state.last_label_overflow
            );
            if let Some(dir) = &snapshot_dir {
                let path = std::path::Path::new(dir)
                    .join(format!("settings_en_{tab:?}_{}x{h}.png", w as u32).to_lowercase());
                off.save_png(&path).expect("应写出英文设置窗口快照");
            }
        }
    }
}

#[test]
fn english_sidebar_expands_to_fit_longest_tab_label_without_covering_content() {
    use_english_interface();
    let mut harness = Harness::new(base_model(SettingsTab::Appearance));
    harness.idle();
    let navs = &harness.state.last_nav_rects;
    assert_eq!(navs.len(), SettingsTab::ALL.len());
    let sidebar_w = navs[0].1.w + 16.0;
    assert!(
        sidebar_w > craftools_ui::settings::NAV_W,
        "英文页签（如 Screenshot & Recording）应让侧边栏宽于中文基准宽度，实际 {sidebar_w}"
    );
    for (tab, r) in navs {
        assert!(r.right() <= W - craftools_ui::settings::PAD, "{tab:?} 页签超出窗口");
    }
    assert_eq!(harness.state.last_label_overflow, 0.0);
}

#[test]
fn english_awake_mode_pills_wrapping_keeps_content_inside_card() {
    use_english_interface();
    let mut harness = Harness::new(base_model(SettingsTab::Awake));
    harness.idle();
    let _ = harness.render_sized(
        craftools_ui::settings::MIN_WIDTH,
        craftools_ui::settings::MIN_HEIGHT,
        &FrameInput::default(),
    );
    assert!(
        harness.state.last_awake_content_bottom <= harness.state.last_awake_card_bottom + 0.01,
        "窄窗口下英文模式胶囊换行后内容底边 {} 不应超出卡片底边 {}",
        harness.state.last_awake_content_bottom,
        harness.state.last_awake_card_bottom
    );
}
