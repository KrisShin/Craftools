//! 阶段 2 控件工具箱示例：
//! - 离屏（默认）：WIC + D2D 渲染控件画廊并保存 PNG（默认将焦点与选区放在多行编辑器上以便核对）。
//! - 真机（`--visible`）：DComp 透明窗口运行可交互控件画廊，可直接点击按钮/开关/滑块、拖动选择
//!   文本、输入中英文、滚轮滚动列表；`--hold N` 秒后退出并可选 `--shot` 抓取窗口截图。

use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use craftools_ui::controls::{draw_widget_gallery, multi_editor_id, ControlsState};
use craftools_ui::diag::process_memory;
use craftools_ui::{Color, CursorKind, FrameInput, GfxDevice, IconCache, Palette, ThemeMode, UiState, WindowHandler, WindowHost, WindowOptions};

struct Args {
    theme: ThemeMode,
    frosted: bool,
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
        width: 760.0,
        height: 580.0,
        scale: 1.0,
        out: None,
        visible: false,
        hold: 0.0,
        shot: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--theme" => args.theme = ThemeMode::from_str(&it.next().unwrap_or_default()),
            "--frosted" => args.frosted = true,
            "--liquid" => args.frosted = false,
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

struct ControlsHandler {
    palette: Palette,
    icons: IconCache,
    ui_state: UiState,
    controls: ControlsState,
}

impl WindowHandler for ControlsHandler {
    fn paint(&mut self, canvas: &mut craftools_ui::Canvas<'_>, input: &FrameInput) {
        draw_widget_gallery(canvas, &self.palette, &mut self.icons, input, &mut self.ui_state, &mut self.controls, false);
    }

    fn ime_caret(&self) -> Option<(f32, f32)> {
        self.ui_state.ime_caret
    }

    fn cursor(&self) -> CursorKind {
        self.ui_state.cursor
    }
}

fn log_mem(tag: &str) {
    if let Some(m) = process_memory() {
        println!(
            "MEM {tag} private_ws={:.1}MB total_ws={:.1}MB private_commit={:.1}MB",
            m.private_ws_mb, m.total_ws_mb, m.private_commit_mb
        );
    }
}

fn main() -> Result<()> {
    let args = parse_args();
    let palette = Palette::for_mode(args.theme).with_liquid(!args.frosted);
    if args.visible {
        return run_visible(args, palette);
    }
    let out = args.out.clone().unwrap_or_else(|| {
        format!("demo/d2d_baseline/d2d_widgets_{}_{}.png", args.theme.as_str(), if args.frosted { "frosted" } else { "liquid" })
    });
    let gfx = GfxDevice::new()?;
    let mut icons = IconCache::new();
    let mut ui_state = UiState::new();
    let mut controls = ControlsState::default();
    ui_state.focus = Some(multi_editor_id());
    controls.multi_editor.set_selection(0, 7);
    let input = FrameInput::default();
    let off = gfx.render_offscreen(args.width, args.height, args.scale, Color::TRANSPARENT, |canvas| {
        draw_widget_gallery(canvas, &palette, &mut icons, &input, &mut ui_state, &mut controls, true);
    })?;
    let (w, h) = off.size_px();
    let path = std::path::Path::new(&out);
    off.save_png(path)?;
    println!("RENDERED {} {}x{} scale={} icons_cached={}", out, w, h, args.scale, icons.len());
    Ok(())
}

fn run_visible(args: Args, palette: Palette) -> Result<()> {
    println!("PROBE START pid={} mode=widgets", std::process::id());
    log_mem("START");
    let gfx = Rc::new(GfxDevice::new()?);
    log_mem("AFTER_GFX");
    let options = WindowOptions {
        title: "Craftools UI Widget Gallery".to_string(),
        width: args.width,
        height: args.height,
        visible: true,
        dark: args.theme == ThemeMode::Dark,
        backdrop: !args.frosted,
        drag_band: 48.0,
        ..Default::default()
    };
    let handler = Box::new(ControlsHandler {
        palette,
        icons: IconCache::new(),
        ui_state: UiState::new(),
        controls: ControlsState::default(),
    });
    let host = WindowHost::new(gfx, options, handler)?;
    let dwm = host.dwm();
    println!(
        "PROBE WINDOW hwnd={:?} dpi={} size_dip={:?} dwm_backdrop={} dwm_dark={} dwm_corner={}",
        host.hwnd().0,
        host.dpi(),
        host.size_dip(),
        dwm.backdrop_applied,
        dwm.dark_applied,
        dwm.corner_applied
    );
    log_mem("AFTER_INIT");
    let start = Instant::now();
    let mut last_draw = Instant::now();
    let mut last_log = Instant::now();
    loop {
        if !host.pump_messages() {
            break;
        }
        let now = Instant::now();
        if now.duration_since(last_draw) >= Duration::from_millis(33) {
            host.request_repaint();
            last_draw = now;
        }
        if now.duration_since(last_log) >= Duration::from_secs(1) {
            last_log = now;
            log_mem("RUN");
        }
        if args.hold > 0.0 && start.elapsed() >= Duration::from_secs_f64(args.hold) {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    if let Some(shot) = &args.shot {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(img) = craftools_ui::snapshot::capture_window(host.hwnd()) {
            img.save_png(std::path::Path::new(shot))?;
            println!("PROBE SHOT {} {}x{}", shot, img.width, img.height);
        }
    }
    let (w, h) = host.size_dip();
    println!("PROBE FINAL t={:.1}s frames={} size_dip=({w:.0},{h:.0})", start.elapsed().as_secs_f64(), host.frame_count());
    log_mem("FINAL");
    drop(host);
    Ok(())
}
