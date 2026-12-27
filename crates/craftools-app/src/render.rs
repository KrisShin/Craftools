//! 原生离屏出图与视觉回归：直接调用 `craftools-ui` 的原生启动器/设置绘制函数，
//! 由 `GfxDevice::render_offscreen` 输出 RGBA 像素，不再经过 eframe/egui 软件光栅化。
//!
//! 两个入口共用这一份绘制代码：`render` feature 下的 `--render` 命令行（供 `tools/make_site_images`
//! 生成官网截图），以及单元测试（设置 `CRAFTOOLS_UI_SNAPSHOT_DIR` 时把 PNG 快照写入该目录，
//! 否则只做像素级不变量断言）。出图不创建窗口、不读写配置、不依赖桌面会话。

use std::path::PathBuf;

use craftools_ui::{
    BadgeTone, LauncherCategory, LauncherGlyph, LauncherModel, LauncherRow, RowKind, SettingsModel,
    SettingsTab, StatusBadge, StatusLine, ThemeMode as UiThemeMode,
};

use crate::theme::ThemeMode;

#[derive(Clone, Copy)]
pub(crate) enum Scene {
    Launcher,
    Settings,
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

#[allow(clippy::field_reassign_with_default)]
fn mock_settings_model() -> SettingsModel {
    let st = mock_stats();
    let rules = craftools_index::default_exclusion_rules();
    let mut m = SettingsModel::default();
    m.version = env!("CARGO_PKG_VERSION").to_string();
    m.tab = SettingsTab::Index;
    m.tab_nonce = 1;
    m.theme_pref = craftools_ui::ThemeOption::Dark;
    m.start_with_windows = true;
    m.keep_last_results = true;
    m.bookmarks = vec![
        craftools_ui::BookmarkView {
            name: "项目文档".to_string(),
            url: "https://toputils.top/docs".to_string(),
        },
        craftools_ui::BookmarkView {
            name: "工作台".to_string(),
            url: "https://toputils.top/work".to_string(),
        },
    ];
    m.notes = vec![craftools_ui::SettingsNoteView {
        id: 1,
        summary: "周报：完成原生设置窗口迁移".to_string(),
        detail: "阶段 5 进度记录".to_string(),
        pinned: true,
        has_desc: true,
    }];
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
    let mut state = craftools_ui::SettingsState::new();
    let model = mock_settings_model();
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
        Scene::Settings => render_native_settings(mode, liquid, w_pts, h_pts, ppp, out_path),
    }
}

/// `--render`: 把界面离屏画成 PNG（供官网/商店出图；仅在 `render` feature 下编译，不进 release）。
/// 参数：`Craftools --render <out.png> [--view launcher|settings] [--theme dark|light] [--frosted] [--width N] [--height N] [--scale N]`
#[cfg(feature = "render")]
pub(crate) fn run_from_args(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--render")?;
    let rest = &args[at + 1..];
    Some(match shot(rest) {
        Ok((out, scene, mode, liquid, width, height, scale)) => {
            render_scenario(scene, mode, liquid, width, height, scale, Some(&out));
            if out.is_file() {
                println!("{}", out.display());
                0
            } else {
                eprintln!("render failed: {} was not written", out.display());
                1
            }
        }
        Err(message) => {
            eprintln!("{message}");
            eprintln!("usage: Craftools --render <out.png> [--view launcher|settings] [--theme dark|light] [--frosted] [--width N] [--height N] [--scale N]");
            2
        }
    })
}

#[cfg(feature = "render")]
#[allow(clippy::type_complexity)]
fn shot(rest: &[String]) -> Result<(PathBuf, Scene, ThemeMode, bool, f32, f32, f32), String> {
    let out = rest
        .first()
        .filter(|value| !value.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| "missing output path after --render".to_string())?;
    let mut scene = Scene::Launcher;
    let mut mode = ThemeMode::Dark;
    let mut liquid = true;
    let mut width = 860.0f32;
    let mut height = 580.0f32;
    let mut scale = 1.0f32;
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--view" => {
                i += 1;
                scene = match rest.get(i).map(String::as_str) {
                    Some("launcher") => Scene::Launcher,
                    Some("settings") => Scene::Settings,
                    other => {
                        return Err(format!(
                            "unknown view: {other:?} (expected launcher|settings)"
                        ))
                    }
                };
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
                width = parse_num(rest.get(i), "--width", 320.0, 4096.0)?;
            }
            "--height" => {
                i += 1;
                height = parse_num(rest.get(i), "--height", 240.0, 4096.0)?;
            }
            "--scale" => {
                i += 1;
                scale = parse_num(rest.get(i), "--scale", 1.0, 4.0)?;
            }
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }
    Ok((out, scene, mode, liquid, width, height, scale))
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
            (Scene::Settings, ThemeMode::Dark, true, 860.0, 580.0, 1.0, "settings_dark_liquid_860x580@1.0"),
            (Scene::Settings, ThemeMode::Light, true, 860.0, 580.0, 1.0, "settings_light_liquid_860x580@1.0"),
            (Scene::Settings, ThemeMode::Dark, true, 640.0, 420.0, 1.0, "settings_dark_liquid_640x420@1.0"),
            (Scene::Settings, ThemeMode::Light, false, 860.0, 580.0, 1.0, "settings_light_frosted_860x580@1.0"),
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
}
