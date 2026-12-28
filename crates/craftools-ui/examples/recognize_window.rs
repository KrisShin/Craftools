//! 阶段 3 OCR 结果窗口示例：
//! - 离屏（默认）：WIC + D2D 渲染识别结果窗口并保存 PNG，用于与旧 egui 截图对照。
//! - 真机（`--visible`）：运行原生 DComp 识别结果窗口，可直接编辑文本、点选/拖动词块、输入中文；
//!   `--hold N` 秒后退出并可选 `--shot` 抓取窗口截图。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use craftools_ui::diag::process_memory;
use craftools_ui::recognize::{
    draw_recognize_window, run_window_with, RecognizeConfig, RecognizeKind, RecognizeState,
};
use craftools_ui::{Color, FrameInput, GfxDevice, IconCache, Palette, ThemeMode, UiState};

const SAMPLE_TEXT: &str = "今天天气真好，Hello World!\n识别结果可在此编辑；支持鼠标选区、Ctrl+A/C/V/X/Z/Y 与中文输入法组合。\nvisit https://example.com/docs?id=42 for more info.";
const SAMPLE_QR: &str = "https://example.com/docs?id=42";

struct Args {
    theme: ThemeMode,
    frosted: bool,
    qr: bool,
    text: Option<String>,
    engine: Option<String>,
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
        qr: false,
        text: None,
        engine: None,
        width: craftools_ui::recognize::DEFAULT_WIDTH,
        height: craftools_ui::recognize::DEFAULT_HEIGHT,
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
            "--qr" => args.qr = true,
            "--text" => args.text = it.next(),
            "--engine" => args.engine = it.next(),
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

fn main() -> Result<()> {
    let args = parse_args();
    let kind = if args.qr { RecognizeKind::Qr } else { RecognizeKind::Text };
    let default_text = if args.qr { SAMPLE_QR } else { SAMPLE_TEXT };
    let text = args.text.clone().unwrap_or_else(|| default_text.to_string());
    let engine = if args.qr {
        None
    } else {
        Some(args.engine.clone().unwrap_or_else(|| "PP-OCRv6".to_string()))
    };
    let palette = Palette::for_mode(args.theme).with_liquid(!args.frosted);

    if args.visible {
        let cfg = RecognizeConfig {
            kind,
            engine,
            text,
            palette,
            backdrop: !args.frosted,
            theme_sync: None,
        };
        let close = Arc::new(AtomicBool::new(false));
        if args.hold > 0.0 {
            let flag = Arc::clone(&close);
            let hold = args.hold;
            let _ = std::thread::Builder::new()
                .name("recognize-example-close".to_string())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs_f64(hold));
                    flag.store(true, Ordering::Relaxed);
                });
        }
        let kind_tag = if args.qr { "qr" } else { "text" };
        println!("PROBE START pid={} mode=recognize_{kind_tag}", std::process::id());
        let shot = args.shot.clone();
        let result = run_window_with(cfg, &close, move |host| {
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
                std::thread::sleep(Duration::from_millis(250));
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
        let kind_tag = if args.qr { "qr" } else { "text" };
        format!("demo/d2d_baseline/d2d_recognize_{kind_tag}_{}.png", args.theme.as_str())
    });
    let gfx = GfxDevice::new()?;
    let mut icons = IconCache::new();
    let mut ui_state = UiState::new();
    let mut state = RecognizeState::new(kind, engine, text);
    // 预选几个演示词块，便于核对选中态与复制选中按钮。
    let demo_selected = ["今天", "天气", "Hello", "World"];
    for (i, tok) in state.tokens.iter().enumerate() {
        if demo_selected.contains(&tok.text.as_str()) {
            state.selected[i] = true;
        }
    }
    let input = FrameInput::default();
    let off = gfx.render_offscreen(args.width, args.height, args.scale, Color::TRANSPARENT, |canvas| {
        draw_recognize_window(canvas, &palette, &mut icons, &input, &mut ui_state, &mut state, true);
    })?;
    let (w, h) = off.size_px();
    off.save_png(Path::new(&out))?;
    println!(
        "RENDERED {} {}x{} scale={} tokens={} selected={} icons_cached={}",
        out,
        w,
        h,
        args.scale,
        state.tokens.len(),
        state.selected_count(),
        icons.len()
    );
    Ok(())
}
