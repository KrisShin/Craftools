//! 原生离屏出图与视觉回归：直接调用 `craftools-ui` 的原生启动器/设置/预览/识别结果绘制函数，
//! 由 `GfxDevice::render_offscreen` 输出 RGBA 像素，不再经过 eframe/egui 软件光栅化。
//!
//! 两个入口共用这一份绘制代码：`render` feature 下的 `--render` 命令行（供 `tools/make_site_images`
//! 生成官网截图与商店海报底图），以及单元测试（设置 `CRAFTOOLS_UI_SNAPSHOT_DIR` 时把 PNG 快照写入
//! 该目录，否则只做像素级不变量断言）。出图不创建窗口、不读写配置、不依赖桌面会话。
//!
//! 覆盖范围：启动器、设置页全部 10 个页签、独立预览窗口（Markdown / 图片 / 纯文本）、
//! 识别结果窗口（OCR 文字大爆炸 / 二维码）。截图浮层、录屏控制条与贴图窗口是绑定真实
//! 屏幕与 GDI 分层窗口的交互界面，无法离屏合成，不在此列。

use std::path::PathBuf;

use craftools_ui::image::BgraImage;
use craftools_ui::{
    AwakeModeOption, AwakeOptionView, AwakeView, BadgeTone, BookmarkView, DropDeviceView,
    DropStatusTone, DropView, DurationChoice, FilmstripView, HotkeyRowView, LauncherCategory,
    LauncherGlyph, LauncherModel, LauncherRow, PackStatusView, PackView, PreviewContent,
    PreviewModel, PreviewState, RecognizeKind, RecognizeState, RowKind, SettingsModel,
    SettingsNoteView, SettingsTab, StatusBadge, StatusLine, ThemeMode as UiThemeMode, ThemeOption,
    TrayChoiceView, TrayMenuOptionView, UpdateView, VideoClipView, VideoEditorView,
};

use crate::theme::ThemeMode;

/// 预览窗口示例内容的类型（对应独立预览窗口的不同渲染分支）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewScene {
    Markdown,
    Image,
    Text,
}

/// 离屏出图场景：每个变体对应应用里一个真实的原生窗口/页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scene {
    Launcher,
    Settings(SettingsTab),
    Preview(PreviewScene),
    Recognize(RecognizeKind),
}

/// 离屏出图使用的示例索引统计（固定数值，不读取本机索引）。
fn mock_stats() -> craftools_index::IndexStats {
    craftools_index::IndexStats {
        entries: 820_000,
        files: 793_000,
        dirs: 27_000,
        cache_bytes: (34.4 * 1024.0 * 1024.0) as u64,
        scanning: false,
        progress_scanned: 0,
        progress_total: 0,
        ready: true,
        excluded_entries: 1_286,
        last_updated: 0,
    }
}

fn mock_row(
    name: &str,
    detail: &str,
    size: &str,
    time: &str,
    glyph: LauncherGlyph,
) -> LauncherRow {
    LauncherRow {
        kind: RowKind::File,
        glyph,
        name: name.to_string(),
        detail: detail.to_string(),
        size: size.to_string(),
        time: time.to_string(),
        previewable: true,
        pinned: false,
        shell_icon: None,
    }
}

fn mock_launcher_model() -> LauncherModel {
    LauncherModel {
        version: env!("CARGO_PKG_VERSION").to_string(),
        query: "2026".to_string(),
        category: LauncherCategory::All,
        items: vec![
            mock_row(
                "年度报告-2026.pdf",
                "D:\\Documents\\Work\\Reports",
                "1.14 MB",
                "2026-12-20",
                LauncherGlyph::Doc,
            ),
            mock_row(
                "Liquid Glass 设计稿.png",
                "D:\\WorkSpace\\Design\\Assets",
                "801 KB",
                "2026-12-19",
                LauncherGlyph::Image,
            ),
            mock_row(
                "项目计划-2026.md",
                "D:\\WorkSpace\\Craftools\\docs",
                "1.3 KB",
                "2026-12-18",
                LauncherGlyph::Doc,
            ),
            mock_row(
                "recording_2026.mp4",
                "C:\\Users\\Kris\\Videos\\Craftools",
                "17.7 MB",
                "2026-12-17",
                LauncherGlyph::Video,
            ),
            mock_row(
                "预算表-2026.xlsx",
                "D:\\WorkSpace\\Finance",
                "45 KB",
                "2026-12-16",
                LauncherGlyph::Doc,
            ),
            mock_row(
                "release-2026.zip",
                "D:\\WorkSpace\\Craftools\\dist",
                "2.29 MB",
                "2026-12-15",
                LauncherGlyph::Archive,
            ),
            mock_row(
                "配置说明-2026.json",
                "D:\\WorkSpace\\Craftools\\config",
                "640 B",
                "2026-12-14",
                LauncherGlyph::Code,
            ),
        ],
        selected: 0,
        focus_search_nonce: 0,
        last_search_us: 4_200,
        engine_error: None,
        notes_listing: false,
        pinned_notes: Vec::new(),
        recording: false,
        awake: false,
        status_badges: vec![
            StatusBadge {
                text: "820000 条目".to_string(),
                tone: BadgeTone::Neutral,
            },
            StatusBadge {
                text: "缓存 34.4 MB".to_string(),
                tone: BadgeTone::Muted,
            },
            StatusBadge {
                text: "内存 48.0 MB".to_string(),
                tone: BadgeTone::Muted,
            },
            StatusBadge {
                text: "索引就绪".to_string(),
                tone: BadgeTone::Success,
            },
        ],
        scanning: false,
        scan_progress: 0.0,
        status: Some(StatusLine {
            text: "已复制路径: D:\\WorkSpace\\Craftools\\docs\\项目计划-2026.md".to_string(),
            ok: true,
        }),
        note_editor: None,
    }
}

/// 合成演示用 BGRA 帧（不透明）。视频编辑页的真实来源是本机视频抽帧，离屏出图用固定渐变帧替代。
fn synthetic_frame(id: u64, w: u32, h: u32) -> BgraImage {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let u = x as f32 / w.max(1) as f32;
            let v = y as f32 / h.max(1) as f32;
            let glow = (1.0 - ((u - 0.78).powi(2) + (v - 0.22).powi(2)).sqrt() / 0.55).clamp(0.0, 1.0);
            let r = (32.0 + 90.0 * u + 150.0 * glow * glow).clamp(0.0, 255.0) as u8;
            let g = (58.0 + 110.0 * (1.0 - v) + 90.0 * glow).clamp(0.0, 255.0) as u8;
            let b = (120.0 + 100.0 * v + 40.0 * (1.0 - u)).clamp(0.0, 255.0) as u8;
            data.extend_from_slice(&[b, g, r, 255]);
        }
    }
    BgraImage::new(id, w, h, data).expect("合成帧尺寸合法")
}

fn mock_video() -> VideoEditorView {
    let clip_a = "D:\\Videos\\产品演示-片段1.mp4";
    let clip_b = "D:\\Videos\\产品演示-片段2.mp4";
    VideoEditorView {
        clips: vec![
            VideoClipView {
                id: 1,
                name: "产品演示-片段1.mp4".to_string(),
                path: clip_a.to_string(),
                info_duration: 8.0,
                source_in: 0.5,
                source_out: 4.5,
            },
            VideoClipView {
                id: 2,
                name: "产品演示-片段2.mp4".to_string(),
                path: clip_b.to_string(),
                info_duration: 6.5,
                source_in: 0.0,
                source_out: 3.2,
            },
        ],
        format_gif: false,
        quality: 78,
        gif_fps: 12,
        include_audio: true,
        info_width: 1920,
        info_height: 1080,
        info_duration: 14.5,
        info_fps: 30.0,
        info_has_audio: true,
        play_time: 3.2,
        playing: false,
        can_split: true,
        export_secs: 7.2,
        gif_too_long: false,
        exporting: false,
        last_output: None,
        error: None,
        preview: Some(synthetic_frame(9001, 320, 180)),
        filmstrips: vec![
            FilmstripView {
                path: clip_a.to_string(),
                frames: vec![
                    synthetic_frame(9002, 160, 90),
                    synthetic_frame(9003, 160, 90),
                ],
            },
            FilmstripView {
                path: clip_b.to_string(),
                frames: vec![synthetic_frame(9004, 160, 90)],
            },
        ],
    }
}

fn mock_drop_view() -> DropView {
    DropView {
        enabled: true,
        starting: false,
        running: true,
        refreshing: false,
        status_text: "正在监听 0.0.0.0:53317（https）".to_string(),
        status_tone: DropStatusTone::Active,
        fingerprint: "9F8E7D6C…".to_string(),
        device_name: "书房电脑".to_string(),
        device_name_placeholder: "Craftools".to_string(),
        port: "53317".to_string(),
        receive_dir: "C:\\Users\\Public\\Downloads\\Craftools".to_string(),
        receive_dir_placeholder: "C:\\Users\\Public\\Downloads\\Craftools".to_string(),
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
        outgoing: Vec::new(),
        incoming_progress: Vec::new(),
        pin_prompt: None,
        last_outgoing: None,
        last_incoming: None,
    }
}

fn mock_awake_view() -> AwakeView {
    AwakeView {
        mode: AwakeModeOption::SystemAndDisplay,
        minutes: Some(60),
        duration_choices: vec![
            DurationChoice { minutes: None, label: "无限期".to_string() },
            DurationChoice { minutes: Some(30), label: "30 分钟".to_string() },
            DurationChoice { minutes: Some(60), label: "1 小时".to_string() },
            DurationChoice { minutes: Some(120), label: "2 小时".to_string() },
            DurationChoice { minutes: Some(240), label: "4 小时".to_string() },
        ],
        options: vec![
            AwakeOptionView { minutes: 30, label: "30 分钟".to_string(), enabled: true },
            AwakeOptionView { minutes: 60, label: "1 小时".to_string(), enabled: true },
            AwakeOptionView { minutes: 120, label: "2 小时".to_string(), enabled: true },
        ],
        status_on: true,
        status_supported: true,
        status_mode_label: "保持系统与屏幕唤醒".to_string(),
        status_duration_label: "空闲 60 分钟后自动关闭".to_string(),
    }
}

fn mock_packs_view() -> Vec<PackView> {
    let bundled = |version: &str, size_label: &str| PackStatusView::Bundled {
        version: version.to_string(),
        size_label: size_label.to_string(),
    };
    vec![
        PackView {
            id: "onnxruntime-cpu".to_string(),
            name: "ONNX Runtime (CPU)".to_string(),
            version: "1.20.1".to_string(),
            kind: "runtime".to_string(),
            size_label: "4.4 MB".to_string(),
            description: "ONNX Runtime 1.20.1 CPU 推理运行时（Windows x64，含 onnxruntime.dll 与许可证），OCR 引擎的底层运行时依赖。".to_string(),
            status: bundled("1.20.1", "4.4 MB"),
        },
        PackView {
            id: "ppocr-mobile".to_string(),
            name: "PP-OCRv6 Mobile 模型".to_string(),
            version: "6.0.0".to_string(),
            kind: "ocr-model".to_string(),
            size_label: "25.3 MB".to_string(),
            description: "PP-OCRv6 Mobile 离线文字识别模型（small 检测 + 识别，字符字典内嵌），支持中英/多语种识别，用于截图取字等 OCR 功能；安装时自动安装 onnxruntime-cpu。".to_string(),
            status: bundled("6.0.0", "25.3 MB"),
        },
        PackView {
            id: "mi-gan-inpaint".to_string(),
            name: "MI-GAN 图像修补模型".to_string(),
            version: "1.0.0".to_string(),
            kind: "model".to_string(),
            size_label: "23.4 MB".to_string(),
            description: "MI-GAN 图像修补（inpainting）ONNX 模型（流水线 v2），可选组件，用于擦除截图/贴图中的多余内容。".to_string(),
            status: bundled("1.0.0", "23.4 MB"),
        },
    ]
}

fn mock_hotkeys() -> Vec<HotkeyRowView> {
    [
        ("search", "呼出/隐藏搜索启动器", "Alt+Space"),
        ("screenshot", "区域截图", "F1"),
        ("pin", "剪贴板贴图", "F3"),
        ("record", "开始/停止录屏", "F9"),
        ("awake", "切换保持唤醒", ""),
        ("settings", "打开设置", ""),
        ("drop", "开启/关闭 LocalSend", ""),
        ("rebuild", "重建搜索索引", ""),
        ("update", "检查更新", ""),
        ("find_mouse", "找鼠标", "Ctrl×3"),
    ]
    .into_iter()
    .map(|(action, label, binding)| HotkeyRowView {
        action: action.to_string(),
        label: label.to_string(),
        binding: binding.to_string(),
        recording: false,
        can_clear: action != "find_mouse",
    })
    .collect()
}

#[allow(clippy::field_reassign_with_default)]
fn mock_settings_model(tab: SettingsTab) -> SettingsModel {
    let st = mock_stats();
    let rules = craftools_index::default_exclusion_rules();
    let mut m = SettingsModel::default();
    m.version = env!("CARGO_PKG_VERSION").to_string();
    m.tab = tab;
    m.tab_nonce = 1;
    m.theme_pref = ThemeOption::Dark;
    m.start_with_windows = true;
    m.keep_last_results = true;
    m.bookmarks = vec![
        BookmarkView {
            name: "项目文档".to_string(),
            url: "https://toputils.top/docs".to_string(),
        },
        BookmarkView {
            name: "工作台".to_string(),
            url: "https://toputils.top/work".to_string(),
        },
    ];
    m.notes = vec![
        SettingsNoteView {
            id: 1,
            summary: "周报：完成原生设置窗口迁移".to_string(),
            detail: "阶段 5 进度记录".to_string(),
            pinned: true,
            has_desc: true,
        },
        SettingsNoteView {
            id: 2,
            summary: "采购清单：牛奶、咖啡豆".to_string(),
            detail: "周末采购".to_string(),
            pinned: false,
            has_desc: true,
        },
    ];
    m.index = craftools_ui::IndexView {
        engine_error: None,
        entries: st.entries,
        files: st.files,
        dirs: st.dirs,
        cache_bytes: st.cache_bytes,
        scanning: st.scanning,
        progress_scanned: 0,
        progress_total: 0,
        excluded_entries: st.excluded_entries,
        rules: rules
            .iter()
            .map(|r| craftools_ui::RuleView {
                id: r.id.clone(),
                pattern: r.pattern.clone(),
                kind_label: if r.kind == craftools_index::RuleKind::PathPrefix {
                    "路径前缀"
                } else {
                    "目录名"
                }
                .to_string(),
                enabled: r.enabled,
            })
            .collect(),
        extra_exclusions: "node_modules\n.cache".to_string(),
        whitelist: "D:\\WorkSpace".to_string(),
    };
    m.screenshot_dir = "C:\\Users\\Public\\Pictures\\Craftools".to_string();
    m.screenshot_default = "C:\\Users\\Public\\Pictures\\Craftools\\Screenshots".to_string();
    m.recording_dir = "C:\\Users\\Public\\Videos\\Craftools".to_string();
    m.recording_default = "C:\\Users\\Public\\Videos\\Craftools\\Recordings".to_string();
    m.fps = 30;
    m.has_record_manager = true;
    m.video = Some(mock_video());
    m.awake = mock_awake_view();
    m.packs = mock_packs_view();
    m.tray_click_action = "launcher".to_string();
    m.tray_click_actions = [
        ("launcher", "启动器"),
        ("settings", "设置"),
        ("screenshot", "截图"),
        ("pin", "贴图"),
        ("record", "开始/停止录屏"),
        ("awake", "保持唤醒"),
        ("theme", "切换主题"),
        ("rebuild", "重建索引"),
        ("update", "检查更新"),
    ]
    .into_iter()
    .map(|(value, label)| TrayChoiceView {
        value: value.to_string(),
        label: label.to_string(),
    })
    .collect();
    m.tray_menu_options = [
        ("drop", "LocalSend", "开启/关闭 LocalSend 文件互传", true),
        ("pin", "贴图", "剪贴板贴图", false),
        ("record", "录屏", "开始/停止录屏", true),
        ("theme", "切换主题", "切换深色/浅色主题", false),
        ("rebuild", "重建索引", "重建搜索索引", false),
        ("update", "检查更新", "检查更新", false),
    ]
    .into_iter()
    .map(|(value, menu_label, desc, selected)| TrayMenuOptionView {
        value: value.to_string(),
        menu_label: menu_label.to_string(),
        desc: desc.to_string(),
        selected,
    })
    .collect();
    m.hotkeys = mock_hotkeys();
    m.drop = mock_drop_view();
    m.data_dir = "C:\\Users\\Kris\\AppData\\Local\\Craftools".to_string();
    m.log_file = "C:\\Users\\Kris\\AppData\\Local\\Craftools\\logs\\craftools.log".to_string();
    m.update = UpdateView::UpToDate(m.version.clone());
    m
}

fn save_png(out_path: Option<&PathBuf>, rgba: &[u8], ow: u32, oh: u32) {
    if let Some(path) = out_path {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = image::save_buffer(path, rgba, ow, oh, image::ColorType::Rgba8);
    }
}

/// 原生启动器离屏出图：走与真实启动器窗口相同的 `draw_launcher_window`，不创建窗口。
fn render_native_launcher(
    mode: ThemeMode,
    liquid: bool,
    w_pts: f32,
    h_pts: f32,
    ppp: f32,
    out_path: Option<&PathBuf>,
) -> (usize, usize, Vec<u8>) {
    let gfx = craftools_ui::GfxDevice::new().expect("D2D 设备应可创建");
    let ui_mode = match mode {
        ThemeMode::Dark => UiThemeMode::Dark,
        ThemeMode::Light => UiThemeMode::Light,
    };
    let palette = craftools_ui::Palette::for_mode(ui_mode).with_liquid(liquid);
    let input = craftools_ui::FrameInput::default();
    let mut icons = craftools_ui::IconCache::new();
    let mut ui_state = craftools_ui::UiState::new();
    let mut state = craftools_ui::LauncherState::default();
    let model = mock_launcher_model();
    let off = gfx
        .render_offscreen(
            w_pts,
            h_pts,
            ppp,
            craftools_ui::Color::TRANSPARENT,
            |canvas| {
                craftools_ui::draw_launcher_window(
                    canvas,
                    &palette,
                    &mut icons,
                    &input,
                    &mut ui_state,
                    &mut state,
                    &model,
                    true,
                );
            },
        )
        .expect("原生启动器离屏渲染应成功");
    let (ow, oh) = off.size_px();
    let rgba = off.read_rgba().expect("读取离屏像素失败");
    save_png(out_path, &rgba, ow, oh);
    (ow as usize, oh as usize, rgba)
}

/// 原生设置窗口离屏出图：走与真实设置窗口相同的 `draw_settings_window`，不创建窗口。
fn render_native_settings(
    tab: SettingsTab,
    mode: ThemeMode,
    liquid: bool,
    w_pts: f32,
    h_pts: f32,
    ppp: f32,
    out_path: Option<&PathBuf>,
) -> (usize, usize, Vec<u8>) {
    let gfx = craftools_ui::GfxDevice::new().expect("D2D 设备应可创建");
    let ui_mode = match mode {
        ThemeMode::Dark => UiThemeMode::Dark,
        ThemeMode::Light => UiThemeMode::Light,
    };
    let is_light = matches!(mode, ThemeMode::Light);
    let palette = craftools_ui::Palette::for_mode(ui_mode).with_liquid(liquid);
    let input = craftools_ui::FrameInput::default();
    let mut icons = craftools_ui::IconCache::new();
    let mut ui_state = craftools_ui::UiState::new();
    let mut state = craftools_ui::SettingsState::new();
    let mut model = mock_settings_model(tab);
    // 外观页的主题单选跟随出图主题，避免浅色画面里深色按钮被选中。
    model.resolved_theme_light = is_light;
    model.theme_pref = if is_light { ThemeOption::Light } else { ThemeOption::Dark };
    let off = gfx
        .render_offscreen(
            w_pts,
            h_pts,
            ppp,
            craftools_ui::Color::TRANSPARENT,
            |canvas| {
                craftools_ui::draw_settings_window(
                    canvas,
                    &palette,
                    &mut icons,
                    &input,
                    &mut ui_state,
                    &mut state,
                    &model,
                    true,
                );
            },
        )
        .expect("原生设置离屏渲染应成功");
    let (ow, oh) = off.size_px();
    let rgba = off.read_rgba().expect("读取离屏像素失败");
    save_png(out_path, &rgba, ow, oh);
    (ow as usize, oh as usize, rgba)
}

fn mock_preview_model(scene: PreviewScene) -> PreviewModel {
    let path = match scene {
        PreviewScene::Markdown => "D:\\WorkSpace\\Craftools\\docs\\README.md",
        PreviewScene::Image => "D:\\WorkSpace\\Design\\Assets\\接口总览.png",
        PreviewScene::Text => "D:\\WorkSpace\\Craftools\\logs\\craftools.log",
    };
    let (name, icon, content) = match scene {
        PreviewScene::Markdown => (
            "README.md",
            craftools_ui::IconSlot::PreviewDoc,
            PreviewContent::Markdown {
                content: [
                    "# Craftools 快速预览",
                    "",
                    "选中文件后按 **Tab / Space** 即可查看预览，无需打开对应应用。",
                    "",
                    "> 原生 Direct2D 渲染，支持滚动与链接点击。",
                    "",
                    "- 支持 Markdown、纯文本、图片与 Office 文档",
                    "- `Ctrl + Enter` 打开所在文件夹并选中",
                    "- 支持代码块与表格：",
                    "",
                    "| 功能 | 快捷键 |",
                    "| :--- | :--- |",
                    "| 呼出搜索 | Alt + Space |",
                    "| 区域截图 | F1 |",
                    "| 剪贴板贴图 | F3 |",
                    "| 开始/停止录屏 | F9 |",
                    "",
                    "```rust",
                    "fn main() {",
                    "    println!(\"Craftools 原生效率工具\");",
                    "}",
                    "```",
                    "",
                    "更多内容请访问 [TopUtils](https://toputils.top)。",
                ]
                .join("\n"),
                truncated: false,
                omitted: 0,
                info: "Markdown · 1.6 KB · 已完整载入".to_string(),
                error: None,
                openable: true,
            },
        ),
        PreviewScene::Image => (
            "接口总览.png",
            craftools_ui::IconSlot::RowImage,
            PreviewContent::Image {
                image: Some(synthetic_frame(9101, 800, 450)),
                info: "PNG · 800 × 450 · 128 KB".to_string(),
                error: None,
                openable: true,
            },
        ),
        PreviewScene::Text => (
            "craftools.log",
            craftools_ui::IconSlot::PreviewDoc,
            PreviewContent::Text {
                content: [
                    "[2026-12-28 09:30:12] INFO  Craftools 0.9.5 启动",
                    "[2026-12-28 09:30:12] INFO  搜索索引加载完成：820000 条目，耗时 18 ms",
                    "[2026-12-28 09:30:15] INFO  热键注册成功：search = Alt+Space",
                    "[2026-12-28 09:30:15] INFO  热键注册成功：screenshot = F1",
                    "[2026-12-28 09:30:15] INFO  热键注册成功：pin = F3",
                    "[2026-12-28 09:30:15] INFO  热键注册成功：record = F9",
                    "[2026-12-28 09:31:02] INFO  索引增量更新：+3 / -1 条目",
                    "[2026-12-28 09:31:40] INFO  已保存截图到图片目录",
                ]
                .join("\n"),
                truncated: false,
                omitted: 0,
                info: "纯文本 · 8 行 · UTF-8".to_string(),
                error: None,
                openable: true,
            },
        ),
    };
    PreviewModel {
        item_name: name.to_string(),
        path: Some(PathBuf::from(path)),
        icon,
        content,
    }
}

/// 原生独立预览窗口离屏出图：走与真实预览窗口相同的 `draw_preview_window`，不创建窗口。
fn render_native_preview(
    scene: PreviewScene,
    mode: ThemeMode,
    liquid: bool,
    w_pts: f32,
    h_pts: f32,
    ppp: f32,
    out_path: Option<&PathBuf>,
) -> (usize, usize, Vec<u8>) {
    let gfx = craftools_ui::GfxDevice::new().expect("D2D 设备应可创建");
    let ui_mode = match mode {
        ThemeMode::Dark => UiThemeMode::Dark,
        ThemeMode::Light => UiThemeMode::Light,
    };
    let palette = craftools_ui::Palette::for_mode(ui_mode).with_liquid(liquid);
    let input = craftools_ui::FrameInput::default();
    let mut icons = craftools_ui::IconCache::new();
    let mut ui_state = craftools_ui::UiState::new();
    let mut state = PreviewState::new();
    let model = mock_preview_model(scene);
    let off = gfx
        .render_offscreen(
            w_pts,
            h_pts,
            ppp,
            craftools_ui::Color::TRANSPARENT,
            |canvas| {
                let _ = craftools_ui::draw_preview_window(
                    canvas,
                    &palette,
                    &mut icons,
                    &input,
                    &mut ui_state,
                    &mut state,
                    &model,
                    true,
                );
            },
        )
        .expect("原生预览离屏渲染应成功");
    let (ow, oh) = off.size_px();
    let rgba = off.read_rgba().expect("读取离屏像素失败");
    save_png(out_path, &rgba, ow, oh);
    (ow as usize, oh as usize, rgba)
}

fn mock_recognize_state(kind: RecognizeKind) -> RecognizeState {
    let (engine, text) = match kind {
        RecognizeKind::Text => (
            Some("PP-OCRv6".to_string()),
            "Craftools 是一款 Windows 原生效率工具，按 Alt+Space 呼出搜索启动器，支持文件秒搜、快速预览、截图标注与录屏。\n\n访问 https://toputils.top 了解更多。"
                .to_string(),
        ),
        RecognizeKind::Qr => (
            None,
            "https://toputils.top/craftools".to_string(),
        ),
    };
    RecognizeState::new(kind, engine, text)
}

/// 原生识别结果窗口离屏出图：走与真实结果窗口相同的 `draw_recognize_window`，不创建窗口。
fn render_native_recognize(
    kind: RecognizeKind,
    mode: ThemeMode,
    liquid: bool,
    w_pts: f32,
    h_pts: f32,
    ppp: f32,
    out_path: Option<&PathBuf>,
) -> (usize, usize, Vec<u8>) {
    let gfx = craftools_ui::GfxDevice::new().expect("D2D 设备应可创建");
    let ui_mode = match mode {
        ThemeMode::Dark => UiThemeMode::Dark,
        ThemeMode::Light => UiThemeMode::Light,
    };
    let palette = craftools_ui::Palette::for_mode(ui_mode).with_liquid(liquid);
    let input = craftools_ui::FrameInput::default();
    let mut icons = craftools_ui::IconCache::new();
    let mut ui_state = craftools_ui::UiState::new();
    let mut state = mock_recognize_state(kind);
    // 先画一帧完成词块排版，再画输出帧，保证词块区域与真实窗口一致。
    let off = gfx
        .render_offscreen(
            w_pts,
            h_pts,
            ppp,
            craftools_ui::Color::TRANSPARENT,
            |canvas| {
                craftools_ui::draw_recognize_window(
                    canvas,
                    &palette,
                    &mut icons,
                    &input,
                    &mut ui_state,
                    &mut state,
                    true,
                );
            },
        )
        .expect("原生识别结果离屏渲染应成功");
    let (ow, oh) = off.size_px();
    let rgba = off.read_rgba().expect("读取离屏像素失败");
    save_png(out_path, &rgba, ow, oh);
    (ow as usize, oh as usize, rgba)
}

pub(crate) fn render_scenario(
    scene: Scene,
    mode: ThemeMode,
    liquid: bool,
    w_pts: f32,
    h_pts: f32,
    ppp: f32,
    out_path: Option<&PathBuf>,
) -> (usize, usize, Vec<u8>) {
    match scene {
        Scene::Launcher => render_native_launcher(mode, liquid, w_pts, h_pts, ppp, out_path),
        Scene::Settings(tab) => {
            render_native_settings(tab, mode, liquid, w_pts, h_pts, ppp, out_path)
        }
        Scene::Preview(variant) => {
            render_native_preview(variant, mode, liquid, w_pts, h_pts, ppp, out_path)
        }
        Scene::Recognize(kind) => {
            render_native_recognize(kind, mode, liquid, w_pts, h_pts, ppp, out_path)
        }
    }
}

/// 解析后的 `--render` 参数。
#[cfg(feature = "render")]
struct ShotSpec {
    out: PathBuf,
    scene: Scene,
    mode: ThemeMode,
    liquid: bool,
    width: f32,
    height: f32,
    scale: f32,
}

#[cfg(feature = "render")]
const RENDER_USAGE: &str = "usage: Craftools --render <out.png> [--view launcher|settings|preview|recognize] [--tab appearance|launcher|index|capture|video-editor|drop|awake|packs|shortcuts|about] [--content markdown|image|text|ocr|qr] [--theme dark|light] [--liquid|--frosted] [--width N] [--height N] [--scale N]";

/// `--render`: 把界面离屏画成 PNG（供官网/商店出图；仅在 `render` feature 下编译，不进 release）。
#[cfg(feature = "render")]
pub(crate) fn run_from_args(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--render")?;
    let rest = &args[at + 1..];
    Some(match shot(rest) {
        Ok(spec) => {
            render_scenario(
                spec.scene,
                spec.mode,
                spec.liquid,
                spec.width,
                spec.height,
                spec.scale,
                Some(&spec.out),
            );
            if spec.out.is_file() {
                println!("{}", spec.out.display());
                0
            } else {
                eprintln!("render failed: {} was not written", spec.out.display());
                1
            }
        }
        Err(message) => {
            eprintln!("{message}");
            eprintln!("{RENDER_USAGE}");
            2
        }
    })
}

#[cfg(feature = "render")]
fn parse_tab(value: Option<&String>) -> Result<SettingsTab, String> {
    match value.map(String::as_str) {
        Some("appearance") => Ok(SettingsTab::Appearance),
        Some("launcher") => Ok(SettingsTab::Launcher),
        Some("index") => Ok(SettingsTab::Index),
        Some("capture") => Ok(SettingsTab::Capture),
        Some("video-editor") | Some("video") => Ok(SettingsTab::VideoEditor),
        Some("drop") | Some("localsend") => Ok(SettingsTab::Drop),
        Some("awake") => Ok(SettingsTab::Awake),
        Some("packs") => Ok(SettingsTab::Packs),
        Some("shortcuts") => Ok(SettingsTab::Shortcuts),
        Some("about") => Ok(SettingsTab::About),
        other => Err(format!(
            "unknown tab: {other:?} (expected appearance|launcher|index|capture|video-editor|drop|awake|packs|shortcuts|about)"
        )),
    }
}

#[cfg(feature = "render")]
fn parse_content(view: &str, value: Option<&String>) -> Result<Scene, String> {
    match (view, value.map(String::as_str)) {
        ("preview", Some("markdown")) | ("preview", None) => {
            Ok(Scene::Preview(PreviewScene::Markdown))
        }
        ("preview", Some("image")) => Ok(Scene::Preview(PreviewScene::Image)),
        ("preview", Some("text")) => Ok(Scene::Preview(PreviewScene::Text)),
        ("recognize", Some("ocr")) | ("recognize", Some("text")) | ("recognize", None) => {
            Ok(Scene::Recognize(RecognizeKind::Text))
        }
        ("recognize", Some("qr")) => Ok(Scene::Recognize(RecognizeKind::Qr)),
        ("preview", other) => Err(format!(
            "unknown content for preview: {other:?} (expected markdown|image|text)"
        )),
        ("recognize", other) => Err(format!(
            "unknown content for recognize: {other:?} (expected ocr|qr)"
        )),
        _ => Err("--content only applies to --view preview|recognize".to_string()),
    }
}

#[cfg(feature = "render")]
fn shot(rest: &[String]) -> Result<ShotSpec, String> {
    let out = rest
        .first()
        .filter(|value| !value.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| "missing output path after --render".to_string())?;
    let mut view: Option<String> = None;
    let mut tab: Option<SettingsTab> = None;
    let mut content: Option<String> = None;
    let mut mode = ThemeMode::Dark;
    let mut liquid = true;
    let mut width: Option<f32> = None;
    let mut height: Option<f32> = None;
    let mut scale = 1.0f32;
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--view" => {
                i += 1;
                view = match rest.get(i).map(String::as_str) {
                    Some(v @ ("launcher" | "settings" | "preview" | "recognize")) => {
                        Some(v.to_string())
                    }
                    other => {
                        return Err(format!(
                            "unknown view: {other:?} (expected launcher|settings|preview|recognize)"
                        ))
                    }
                };
            }
            "--tab" => {
                i += 1;
                tab = Some(parse_tab(rest.get(i))?);
            }
            "--content" => {
                i += 1;
                content = rest.get(i).cloned();
            }
            "--theme" => {
                i += 1;
                mode = match rest.get(i).map(String::as_str) {
                    Some("dark") => ThemeMode::Dark,
                    Some("light") => ThemeMode::Light,
                    other => {
                        return Err(format!("unknown theme: {other:?} (expected dark|light)"))
                    }
                };
            }
            "--liquid" => liquid = true,
            "--frosted" => liquid = false,
            "--width" => {
                i += 1;
                width = Some(parse_num(rest.get(i), "--width", 320.0, 4096.0)?);
            }
            "--height" => {
                i += 1;
                height = Some(parse_num(rest.get(i), "--height", 240.0, 4096.0)?);
            }
            "--scale" => {
                i += 1;
                scale = parse_num(rest.get(i), "--scale", 1.0, 4.0)?;
            }
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }
    let view_name = view.as_deref().unwrap_or("launcher");
    let scene = match view_name {
        "launcher" => {
            if tab.is_some() {
                return Err("--tab only applies to --view settings".to_string());
            }
            if content.is_some() {
                return Err("--content only applies to --view preview|recognize".to_string());
            }
            Scene::Launcher
        }
        "settings" => {
            if content.is_some() {
                return Err("--content only applies to --view preview|recognize".to_string());
            }
            Scene::Settings(tab.unwrap_or(SettingsTab::Index))
        }
        "preview" => {
            if tab.is_some() {
                return Err("--tab only applies to --view settings".to_string());
            }
            parse_content("preview", content.as_ref())?
        }
        "recognize" => {
            if tab.is_some() {
                return Err("--tab only applies to --view settings".to_string());
            }
            parse_content("recognize", content.as_ref())?
        }
        _ => unreachable!("view was validated above"),
    };
    // 默认逻辑尺寸与各原生窗口的默认大小一致。
    let (default_w, default_h) = match view_name {
        "settings" => (980.0, 680.0),
        "preview" => (640.0, 560.0),
        "recognize" => (660.0, 580.0),
        _ => (860.0, 580.0),
    };
    Ok(ShotSpec {
        out,
        scene,
        mode,
        liquid,
        width: width.unwrap_or(default_w),
        height: height.unwrap_or(default_h),
        scale,
    })
}

#[cfg(feature = "render")]
fn parse_num(value: Option<&String>, name: &str, min: f32, max: f32) -> Result<f32, String> {
    let raw = value.ok_or_else(|| format!("{name} needs a number"))?;
    let parsed: f32 = raw
        .parse()
        .map_err(|_| format!("{name} expects a number, got {raw:?}"))?;
    if !parsed.is_finite() || parsed < min || parsed > max {
        return Err(format!("{name} must be in {min}..={max}, got {raw}"));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_snapshots_render_all_themes_sizes_and_scales() {
        let dir = std::env::var_os("CRAFTOOLS_UI_SNAPSHOT_DIR").map(PathBuf::from);
        let scenarios: [(Scene, ThemeMode, bool, f32, f32, f32, &str); 12] = [
            (Scene::Launcher, ThemeMode::Dark, true, 860.0, 580.0, 1.0, "launcher_dark_liquid_860x580@1.0"),
            (Scene::Launcher, ThemeMode::Light, true, 860.0, 580.0, 1.0, "launcher_light_liquid_860x580@1.0"),
            (Scene::Launcher, ThemeMode::Dark, true, 640.0, 420.0, 1.0, "launcher_dark_liquid_640x420@1.0"),
            (Scene::Launcher, ThemeMode::Light, true, 1100.0, 720.0, 1.0, "launcher_light_liquid_1100x720@1.0"),
            (Scene::Launcher, ThemeMode::Dark, true, 860.0, 580.0, 1.5, "launcher_dark_liquid_860x580@1.5"),
            (Scene::Launcher, ThemeMode::Light, true, 860.0, 580.0, 1.25, "launcher_light_liquid_860x580@1.25"),
            (Scene::Launcher, ThemeMode::Dark, false, 860.0, 580.0, 1.0, "launcher_dark_frosted_860x580@1.0"),
            (Scene::Launcher, ThemeMode::Light, false, 860.0, 580.0, 1.0, "launcher_light_frosted_860x580@1.0"),
            (Scene::Settings(SettingsTab::Index), ThemeMode::Dark, true, 860.0, 580.0, 1.0, "settings_dark_liquid_860x580@1.0"),
            (Scene::Settings(SettingsTab::Index), ThemeMode::Light, true, 860.0, 580.0, 1.0, "settings_light_liquid_860x580@1.0"),
            (Scene::Settings(SettingsTab::Index), ThemeMode::Dark, true, 640.0, 420.0, 1.0, "settings_dark_liquid_640x420@1.0"),
            (Scene::Settings(SettingsTab::Index), ThemeMode::Light, false, 860.0, 580.0, 1.0, "settings_light_frosted_860x580@1.0"),
        ];
        for (scene, mode, liquid, w, h, scale, name) in scenarios {
            let path = dir.as_ref().map(|d| d.join(format!("{name}.png")));
            let (ow, oh, rgba) = render_scenario(scene, mode, liquid, w, h, scale, path.as_ref());
            assert_eq!(ow, (w * scale).round() as usize);
            assert_eq!(oh, (h * scale).round() as usize);
            assert_eq!(rgba.len(), ow * oh * 4);
            // 画面必须包含明显的亮度层次（玻璃高光、文字、壁纸透出），而不是纯色帧。
            let mut min_l = 255u8;
            let mut max_l = 0u8;
            for px in rgba.as_chunks::<4>().0.iter().step_by(37) {
                let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
                min_l = min_l.min(l);
                max_l = max_l.max(l);
            }
            assert!(
                max_l.saturating_sub(min_l) > 40,
                "{name}: contrast too flat (min={min_l}, max={max_l})"
            );
        }
    }

    /// 每个设置页签、预览内容类型与识别窗口类型在深浅主题下都能画出非纯色画面，
    /// 保证 `--render` 的覆盖范围与 skill 文档列出的界面一致。
    #[test]
    fn every_settings_tab_preview_and_recognize_scene_renders_with_contrast() {
        let dir = std::env::var_os("CRAFTOOLS_UI_SNAPSHOT_DIR").map(PathBuf::from);
        let mut scenes: Vec<(Scene, &str, f32, f32)> = SettingsTab::ALL
            .iter()
            .map(|tab| (Scene::Settings(*tab), tab.label(), 980.0, 680.0))
            .collect();
        scenes.push((Scene::Preview(PreviewScene::Markdown), "preview-markdown", 640.0, 560.0));
        scenes.push((Scene::Preview(PreviewScene::Image), "preview-image", 640.0, 560.0));
        scenes.push((Scene::Preview(PreviewScene::Text), "preview-text", 640.0, 560.0));
        scenes.push((Scene::Recognize(RecognizeKind::Text), "recognize-ocr", 660.0, 580.0));
        scenes.push((Scene::Recognize(RecognizeKind::Qr), "recognize-qr", 660.0, 580.0));
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            for (scene, name, w, h) in &scenes {
                let file = dir.as_ref().map(|d| {
                    d.join(format!("{name}_{}_1.0.png", mode.as_str()).replace(' ', "-"))
                });
                let (ow, oh, rgba) = render_scenario(*scene, mode, true, *w, *h, 1.0, file.as_ref());
                assert_eq!((ow, oh), (*w as usize, *h as usize), "{name}/{mode:?}");
                let mut min_l = 255u8;
                let mut max_l = 0u8;
                for px in rgba.as_chunks::<4>().0.iter().step_by(41) {
                    let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
                    min_l = min_l.min(l);
                    max_l = max_l.max(l);
                }
                assert!(
                    max_l.saturating_sub(min_l) > 40,
                    "{name}/{mode:?}: contrast too flat (min={min_l}, max={max_l})"
                );
            }
        }
    }
}
