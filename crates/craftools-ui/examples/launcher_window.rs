//! 阶段 4 原生启动器窗口示例：
//! - 离屏（默认）：WIC + D2D 渲染启动器窗口并保存 PNG（可用 `--empty` 查看空状态）。
//! - 真机（`--visible`）：通过 `LauncherBridge` 驱动真实原生窗口，后台线程模拟应用响应命令，
//!   `--hold N` 秒后退出并可选 `--shot` 抓取窗口截图。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use craftools_ui::diag::process_memory;
use craftools_ui::launcher::{
    draw_launcher_window, run_launcher_window_with, LauncherBridge, LauncherCategory,
    LauncherCommand, LauncherGlyph, LauncherModel, LauncherRow, LauncherState, PinnedNoteView,
    RowAction, RowKind, StatusBadge, StatusLine, TopAction,
};
use craftools_ui::{
    BadgeTone, Color, FrameInput, GfxDevice, IconCache, Palette, ThemeMode, ThemeSync, UiState,
};

struct Args {
    theme: ThemeMode,
    frosted: bool,
    empty: bool,
    query: Option<String>,
    width: f32,
    height: f32,
    scale: f32,
    out: Option<String>,
    visible: bool,
    hold: f64,
    shot: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args {
        theme: ThemeMode::Dark,
        frosted: false,
        empty: false,
        query: None,
        width: craftools_ui::launcher::DEFAULT_WIDTH,
        height: craftools_ui::launcher::DEFAULT_HEIGHT,
        scale: 1.0,
        out: None,
        visible: false,
        hold: 4.0,
        shot: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--theme" => args.theme = ThemeMode::from_str(&it.next().unwrap_or_default()),
            "--frosted" => args.frosted = true,
            "--liquid" => args.frosted = false,
            "--empty" => args.empty = true,
            "--query" => args.query = it.next(),
            "--width" => args.width = it.next().and_then(|v| v.parse().ok()).unwrap_or(args.width),
            "--height" => args.height = it.next().and_then(|v| v.parse().ok()).unwrap_or(args.height),
            "--scale" => args.scale = it.next().and_then(|v| v.parse().ok()).unwrap_or(args.scale),
            "--out" => args.out = it.next(),
            "--visible" => args.visible = true,
            "--hold" => args.hold = it.next().and_then(|v| v.parse().ok()).unwrap_or(args.hold),
            "--shot" => args.shot = it.next(),
            _ => {}
        }
    }
    args
}

fn log_mem(tag: &str) {
    if let Some(m) = process_memory() {
        println!(
            "MEM {tag} private_ws={:.1}MB total_ws={:.1}MB private_commit={:.1}MB",
            m.private_ws_mb, m.total_ws_mb, m.private_commit_mb
        );
    }
}

fn sample_model(empty: bool) -> LauncherModel {
    let items = if empty {
        Vec::new()
    } else {
        vec![
            LauncherRow {
                kind: RowKind::File,
                glyph: LauncherGlyph::Doc,
                name: "report.pdf".to_string(),
                detail: r"D:\Docs\2026".to_string(),
                size: "12.0 KB".to_string(),
                time: "2026-01-01 10:00".to_string(),
                previewable: true,
                pinned: false,
                shell_icon: None,
                ..Default::default()
            },
            LauncherRow {
                kind: RowKind::File,
                glyph: LauncherGlyph::Code,
                name: "main.rs".to_string(),
                detail: r"D:\WorkSpace\Craftools\crates\craftools-ui\src".to_string(),
                size: "42.3 KB".to_string(),
                time: "2026-01-02 09:30".to_string(),
                previewable: true,
                pinned: false,
                shell_icon: None,
                ..Default::default()
            },
            LauncherRow {
                kind: RowKind::Note,
                glyph: LauncherGlyph::Note,
                name: "周报".to_string(),
                detail: "修复启动器迁移与主题跟随".to_string(),
                size: String::new(),
                time: "2026-01-02 09:00".to_string(),
                previewable: false,
                pinned: false,
                shell_icon: None,
                ..Default::default()
            },
            LauncherRow {
                kind: RowKind::App,
                glyph: LauncherGlyph::App,
                name: "记事本".to_string(),
                detail: "开始菜单应用".to_string(),
                size: String::new(),
                time: String::new(),
                previewable: false,
                pinned: false,
                shell_icon: None,
                ..Default::default()
            },
            LauncherRow {
                kind: RowKind::Calculator,
                glyph: LauncherGlyph::Calculator,
                name: "1+2*3".to_string(),
                detail: "= 7".to_string(),
                size: String::new(),
                time: String::new(),
                previewable: false,
                pinned: false,
                shell_icon: None,
                ..Default::default()
            },
        ]
    };
    LauncherModel {
        version: env!("CARGO_PKG_VERSION").to_string(),
        query: if empty { String::new() } else { "re".to_string() },
        category: LauncherCategory::All,
        items,
        selected: 0,
        focus_search_nonce: 1,
        last_search_us: if empty { 0 } else { 4200 },
        pinned_notes: if empty {
            Vec::new()
        } else {
            vec![PinnedNoteView {
                id: 1,
                summary: "置顶笔记：会议纪要".to_string(),
            }]
        },
        status_badges: vec![
            StatusBadge {
                text: "820 条目".to_string(),
                tone: BadgeTone::Neutral,
            },
            StatusBadge {
                text: "缓存 34.4 MB".to_string(),
                tone: BadgeTone::Muted,
            },
            StatusBadge {
                text: "索引就绪".to_string(),
                tone: BadgeTone::Success,
            },
            StatusBadge {
                text: "保持唤醒".to_string(),
                tone: BadgeTone::Success,
            },
        ],
        status: if empty {
            None
        } else {
            Some(StatusLine {
                text: "已复制路径: D:\\Docs\\2026\\report.pdf".to_string(),
                ok: true,
            })
        },
        ..Default::default()
    }
}

fn spawn_responder(bridge: Arc<LauncherBridge>, theme_sync: Arc<ThemeSync>) {
    let snapshot = theme_sync.snapshot();
    let _ = std::thread::Builder::new()
        .name("launcher-example-app".to_string())
        .spawn(move || {
            let mut current_theme = snapshot.mode;
            let liquid = snapshot.liquid;
            let mut backdrop = snapshot.backdrop;
            while !bridge.is_shutdown() {
                let cmds = bridge.take_commands();
                if !cmds.is_empty() {
                    let mut model = bridge.model();
                    let mut changed = false;
                    for cmd in cmds {
                        match cmd {
                            LauncherCommand::QueryChanged(q) => {
                                model.query = q;
                                model.selected = 0;
                                model.last_search_us = 4100;
                                changed = true;
                            }
                            LauncherCommand::FillQuery(q) => {
                                model.query = q;
                                model.selected = 0;
                                model.last_search_us = 3200;
                                changed = true;
                            }
                            LauncherCommand::ClearQuery => {
                                model.query.clear();
                                model.items.clear();
                                model.selected = 0;
                                model.last_search_us = 0;
                                changed = true;
                            }
                            LauncherCommand::CategorySelected(cat) => {
                                model.category = cat;
                                model.selected = 0;
                                changed = true;
                            }
                            LauncherCommand::SelectItem(i) => {
                                model.selected = i;
                                changed = true;
                            }
                            LauncherCommand::ActivateQuick { .. } => {}
                            LauncherCommand::ActivateItem(i)
                            | LauncherCommand::RevealItem(i)
                            | LauncherCommand::RowAction {
                                index: i,
                                action: RowAction::Open | RowAction::Reveal,
                            } => {
                                model.selected = i;
                                let name = model
                                    .items
                                    .get(i)
                                    .map(|r| r.name.clone())
                                    .unwrap_or_default();
                                model.status = Some(StatusLine {
                                    text: format!("已执行: {name}"),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::RowAction { index, action } => {
                                model.selected = index;
                                model.status = Some(StatusLine {
                                    text: format!("行操作: {action:?}"),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::ToggleQuickPin { .. }
                            | LauncherCommand::ReorderQuick { .. } => {}
                            LauncherCommand::CopySelectedPath => {
                                model.status = Some(StatusLine {
                                    text: "已复制路径".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::TogglePreview => {
                                model.status = Some(StatusLine {
                                    text: "切换预览".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::SaveQueryAsNote
                            | LauncherCommand::SaveQueryAsPinnedNote => {
                                model.status = Some(StatusLine {
                                    text: "已保存为笔记".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::UnpinNote(_) => {
                                model.pinned_notes.clear();
                                model.status = Some(StatusLine {
                                    text: "已解除固定".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::TopAction(TopAction::Theme) => {
                                current_theme = match current_theme {
                                    ThemeMode::Dark => ThemeMode::Light,
                                    ThemeMode::Light => ThemeMode::Dark,
                                };
                                theme_sync.set(current_theme, liquid, backdrop || current_theme == ThemeMode::Dark);
                                changed = true;
                            }
                            LauncherCommand::TopAction(TopAction::Record) => {
                                model.recording = !model.recording;
                                changed = true;
                            }
                            LauncherCommand::TopAction(TopAction::Awake)
                            | LauncherCommand::QuickAction(craftools_ui::QuickAction::Awake) => {
                                model.awake = !model.awake;
                                changed = true;
                            }
                            LauncherCommand::TopAction(TopAction::Close)
                            | LauncherCommand::RequestHide => {
                                bridge.request_hide();
                            }
                            LauncherCommand::TopAction(TopAction::Settings)
                            | LauncherCommand::QuickAction(craftools_ui::QuickAction::Settings) => {
                                model.status = Some(StatusLine {
                                    text: "打开设置（示例中仅提示）".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::TopAction(TopAction::Pin)
                            | LauncherCommand::QuickAction(craftools_ui::QuickAction::Pin) => {
                                model.status = Some(StatusLine {
                                    text: "贴图".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::TopAction(TopAction::Screenshot)
                            | LauncherCommand::QuickAction(craftools_ui::QuickAction::Screenshot) => {
                                model.status = Some(StatusLine {
                                    text: "区域截图".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                            LauncherCommand::QuickAction(craftools_ui::QuickAction::Record) => {
                                model.recording = !model.recording;
                                changed = true;
                            }
                            LauncherCommand::NoteEditorText(_)
                            | LauncherCommand::NoteEditorDescription(_)
                            | LauncherCommand::NoteEditorSave
                            | LauncherCommand::NoteEditorCancel => {
                                model.note_editor = None;
                                model.status = Some(StatusLine {
                                    text: "笔记编辑已处理".to_string(),
                                    ok: true,
                                });
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        backdrop = theme_sync.snapshot().backdrop;
                        bridge.set_model(model);
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        });
}

fn main() -> Result<()> {
    let args = parse_args();
    let model = sample_model(args.empty);
    let model = if let Some(q) = &args.query {
        let mut m = model;
        m.query = q.clone();
        m
    } else {
        model
    };

    if args.visible {
        let theme_sync = Arc::new(ThemeSync::new(args.theme, !args.frosted, !args.frosted));
        let bridge = LauncherBridge::new(model, || {});
        bridge.request_show(true);
        spawn_responder(Arc::clone(&bridge), Arc::clone(&theme_sync));
        if args.hold > 0.0 {
            let flag_bridge = Arc::clone(&bridge);
            std::thread::Builder::new()
                .name("launcher-example-close".to_string())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs_f64(args.hold));
                    flag_bridge.shutdown();
                })
                .ok();
        }
        println!("PROBE START pid={} mode=launcher", std::process::id());
        let shot = args.shot.clone();
        let result = run_launcher_window_with(bridge, Arc::clone(&theme_sync), move |host| {
            let dwm = host.dwm();
            println!(
                "PROBE WINDOW hwnd=0x{:x} dpi={} scale={:.2} size_dip={:?} dwm_backdrop={} dwm_dark={} dwm_corner={} region_fallback={}",
                host.hwnd().0 as usize,
                host.dpi(),
                host.scale(),
                host.size_dip(),
                dwm.backdrop_applied,
                dwm.dark_applied,
                dwm.corner_applied,
                dwm.region_fallback
            );
            log_mem("AFTER_INIT");
            if let Some(shot) = &shot {
                std::thread::sleep(Duration::from_millis(300));
                if let Some(img) = craftools_ui::snapshot::capture_window(host.hwnd()) {
                    match img.save_png(Path::new(shot)) {
                        Ok(()) => println!("PROBE SHOT {} {}x{}", shot, img.width, img.height),
                        Err(e) => println!("PROBE SHOT failed: {e}"),
                    }
                } else {
                    println!("PROBE SHOT failed");
                }
                log_mem("AFTER_SHOT");
            }
        });
        log_mem("FINAL");
        return result;
    }

    let out = args.out.clone().unwrap_or_else(|| {
        let tag = if args.empty { "empty" } else { "results" };
        format!(
            "demo/d2d_baseline/d2d_launcher_{tag}_{}.png",
            args.theme.as_str()
        )
    });
    let palette = Palette::for_mode(args.theme).with_liquid(!args.frosted);
    let gfx = GfxDevice::new()?;
    let mut icons = IconCache::new();
    let mut ui_state = UiState::new();
    let mut state = LauncherState::new();
    let input = FrameInput::default();
    let off = gfx.render_offscreen(args.width, args.height, args.scale, Color::TRANSPARENT, |canvas| {
        draw_launcher_window(canvas, &palette, &mut icons, &input, &mut ui_state, &mut state, &model, true);
    })?;
    let (w, h) = off.size_px();
    off.save_png(Path::new(&out))?;
    println!(
        "RENDERED {} {}x{} scale={} items={} icons_cached={}",
        out, w, h, args.scale, model.items.len(), icons.len()
    );
    Ok(())
}
