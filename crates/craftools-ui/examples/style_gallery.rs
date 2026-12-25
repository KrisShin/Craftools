//! 阶段 1 样式画廊示例：
//! - 离屏（默认）：WIC + D2D 渲染并保存 PNG，用于与 egui 金样对照。
//! - 真机（`--visible`）：创建 DComp 透明窗口绘制画廊，验证 DWM 亚克力 / Win10 降级与内存占用。
//!
//! 用法示例：
//!   cargo run -p craftools-ui --example style_gallery -- --theme dark --out demo/d2d_baseline/d2d_goldens/gallery_dark_liquid.png
//!   cargo run -p craftools-ui --example style_gallery -- --theme light --scale 1.25 --out ...
//!   cargo run -p craftools-ui --example style_gallery -- --visible --theme dark --hold 5 --shot demo/d2d_baseline/d2d_visible.png

use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use craftools_ui::diag::process_memory;
use craftools_ui::gallery::draw_style_gallery;
use craftools_ui::{Color, GfxDevice, IconCache, Palette, ThemeMode, WindowHandler, WindowHost, WindowOptions};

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
        width: 860.0,
        height: 580.0,
        scale: 1.0,
        out: None,
        visible: false,
        hold: 5.0,
        shot: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--theme" => {
                args.theme = ThemeMode::from_str(&it.next().unwrap_or_default());
            }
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

struct GalleryHandler {
    palette: Palette,
    icons: IconCache,
}

impl WindowHandler for GalleryHandler {
    fn paint(&mut self, canvas: &mut craftools_ui::Canvas<'_>, _input: &craftools_ui::FrameInput) {
        draw_style_gallery(canvas, &self.palette, &mut self.icons, false);
    }
}

fn main() -> Result<()> {
    let args = parse_args();
    let palette = Palette::for_mode(args.theme).with_liquid(!args.frosted);
    let tag = format!(
        "{}_{}",
        args.theme.as_str(),
        if args.frosted { "frosted" } else { "liquid" }
    );
    if args.visible {
        run_visible(args, palette, tag)
    } else {
        let out = args
            .out
            .clone()
            .unwrap_or_else(|| format!("demo/d2d_baseline/d2d_goldens/gallery_{tag}.png"));
        let gfx = GfxDevice::new()?;
        let mut icons = IconCache::new();
        let off = gfx.render_offscreen(args.width, args.height, args.scale, Color::TRANSPARENT, |canvas| {
            draw_style_gallery(canvas, &palette, &mut icons, true);
        })?;
        let (w, h) = off.size_px();
        let path = std::path::Path::new(&out);
        off.save_png(path)?;
        println!("RENDERED {} {}x{} scale={} icons_cached={}", out, w, h, args.scale, icons.len());
        Ok(())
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

fn run_visible(args: Args, palette: Palette, tag: String) -> Result<()> {
    println!("PROBE START pid={} tag={tag}", std::process::id());
    log_mem("START");
    let gfx = Rc::new(GfxDevice::new()?);
    log_mem("AFTER_GFX");
    let options = WindowOptions {
        title: "Craftools UI Style Gallery".to_string(),
        width: args.width,
        height: args.height,
        visible: true,
        dark: args.theme == ThemeMode::Dark,
        backdrop: !args.frosted,
        drag_band: 48.0,
        ..Default::default()
    };
    let handler = Box::new(GalleryHandler { palette, icons: IconCache::new() });
    let host = WindowHost::new(gfx, options, handler)?;
    let dwm = host.dwm();
    println!(
        "PROBE WINDOW hwnd={:?} dpi={} scale={:.2} size_dip={:?} size_px={:?} dwm_backdrop={} dwm_dark={} dwm_corner={} region_fallback={}",
        host.hwnd().0,
        host.dpi(),
        host.scale(),
        host.size_dip(),
        host.size_px(),
        dwm.backdrop_applied,
        dwm.dark_applied,
        dwm.corner_applied,
        dwm.region_fallback
    );
    log_mem("AFTER_INIT");

    let start = Instant::now();
    let hold = Duration::from_secs_f64(args.hold.max(0.2));
    let mut last_draw = Instant::now();
    let mut last_log = Instant::now();
    while start.elapsed() < hold {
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
        std::thread::sleep(Duration::from_millis(8));
    }
    if let Some(shot) = &args.shot {
        // 等待 DWM 完成最后一帧合成
        std::thread::sleep(Duration::from_millis(120));
        match craftools_ui::snapshot::capture_window(host.hwnd()) {
            Some(img) => {
                let path = std::path::Path::new(shot);
                img.save_png(path)?;
                println!("PROBE SHOT {} {}x{}", shot, img.width, img.height);
            }
            None => println!("PROBE SHOT failed"),
        }
    }
    let frames = host.frame_count();
    println!("PROBE FINAL t={:.1}s frames={frames}", start.elapsed().as_secs_f64());
    log_mem("FINAL");
    drop(host);
    Ok(())
}
