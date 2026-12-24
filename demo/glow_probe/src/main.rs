//! 独立最小 eframe/glow 探针：测量空白窗口 + 可选系统字体的专用工作集/总工作集/提交量。
//! 不依赖主程序，也不读写 Craftools 配置与数据目录；运行 `--hold` 秒后自动退出。

use eframe::egui;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::GetCurrentProcess;

#[derive(Clone, Copy, Debug)]
struct MemStats {
    private_ws_mb: f64,
    total_ws_mb: f64,
    private_bytes_mb: f64,
}

fn mem_stats() -> MemStats {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    };
    let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
    if ok.is_ok() {
        MemStats {
            private_ws_mb: mb(pmc.PrivateWorkingSetSize),
            total_ws_mb: mb(pmc.WorkingSetSize),
            private_bytes_mb: mb(pmc.PrivateUsage),
        }
    } else {
        MemStats {
            private_ws_mb: 0.0,
            total_ws_mb: 0.0,
            private_bytes_mb: 0.0,
        }
    }
}

#[derive(Clone)]
struct ProbeConfig {
    mode: String,
    font: String,
    font_mode: String,
    visible: bool,
    transparent: bool,
    decorations: bool,
    hold_secs: f64,
    width: f32,
    height: f32,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            mode: "glow".to_string(),
            font: "none".to_string(),
            font_mode: "owned".to_string(),
            visible: false,
            transparent: true,
            decorations: false,
            hold_secs: 12.0,
            width: 860.0,
            height: 580.0,
        }
    }
}

fn parse_config() -> ProbeConfig {
    let mut cfg = ProbeConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--font" => cfg.font = args.next().unwrap_or_default(),
            "--font-mode" => cfg.font_mode = args.next().unwrap_or_default(),
            "--mode" => cfg.mode = args.next().unwrap_or_default(),
            "--visible" => cfg.visible = true,
            "--opaque" => cfg.transparent = false,
            "--decorations" => cfg.decorations = true,
            "--hold" => {
                cfg.hold_secs = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(cfg.hold_secs)
            }
            "--width" => {
                cfg.width = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(cfg.width)
            }
            "--height" => {
                cfg.height = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(cfg.height)
            }
            _ => {}
        }
    }
    cfg
}

/// 把系统字体只读映射进进程（文件页，不计入专用工作集），并泄漏为 'static 供 FontRef 借用。
fn map_font_static(path: &std::path::Path) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if len == 0 {
        return None;
    }
    unsafe {
        let mapping = CreateFileMappingW(
            HANDLE(file.as_raw_handle()),
            None,
            PAGE_READONLY,
            0,
            0,
            windows::core::PCWSTR::null(),
        )
        .ok()?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len);
        let _ = CloseHandle(mapping);
        if view.Value.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(view.Value as *const u8, len))
    }
}

fn load_font(ctx: &egui::Context, font: &str, font_mode: &str) -> bool {
    if font == "none" {
        return false;
    }
    let path = std::path::Path::new("C:\\Windows\\Fonts").join(font);
    if font_mode == "mmap" {
        let Some(mapped) = map_font_static(&path) else {
            eprintln!("PROBE font mmap failed: {}", path.display());
            return false;
        };
        let data = egui::FontData::from_static(mapped);
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("cjk".to_owned(), Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("cjk".to_owned());
        }
        ctx.set_fonts(fonts);
        return true;
    }
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!("PROBE font read failed: {}", path.display());
        return false;
    };
    let data = if font_mode == "leaked" {
        // 把系统字体字节泄漏为 'static，让 epaint 走 FontRef 借用路径而不是克隆一份 FontVec。
        let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        egui::FontData::from_static(leaked)
    } else {
        egui::FontData::from_owned(bytes)
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("cjk".to_owned(), Arc::new(data));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("cjk".to_owned());
    }
    ctx.set_fonts(fonts);
    true
}

struct ProbeApp {
    cfg: ProbeConfig,
    start: Instant,
    last_log: Instant,
    finished: bool,
}

impl eframe::App for ProbeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.start).as_secs_f64();
        if now.duration_since(self.last_log).as_secs_f64() >= 1.0 {
            self.last_log = now;
            let m = mem_stats();
            println!(
                "PROBE t={elapsed:.1} font={} visible={} private_ws={:.1} total_ws={:.1} private_bytes={:.1}",
                self.cfg.font,
                self.cfg.visible,
                m.private_ws_mb,
                m.total_ws_mb,
                m.private_bytes_mb
            );
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Craftools 探针内存测试");
            ui.label("搜索文件、设置、保持唤醒、截图录屏");
            ui.label("中文渲染会触发系统字体字形图集分配。");
            let (rect, _) = ui.allocate_exact_size(egui::vec2(420.0, 180.0), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 12.0, egui::Color32::from_rgb(30, 40, 62));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "顶部搜索与玻璃面板占位",
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
        });
        if !self.finished && elapsed >= self.cfg.hold_secs {
            self.finished = true;
            let m = mem_stats();
            println!(
                "PROBE FINAL t={elapsed:.1} mode={} font={} visible={} transparent={} decorations={} size={}x{} private_ws={:.1} total_ws={:.1} private_bytes={:.1}",
                self.cfg.mode,
                self.cfg.font,
                self.cfg.visible,
                self.cfg.transparent,
                self.cfg.decorations,
                self.cfg.width,
                self.cfg.height,
                m.private_ws_mb,
                m.total_ws_mb,
                m.private_bytes_mb
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if elapsed >= self.cfg.hold_secs + 2.0 {
            std::process::exit(0);
        }
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

fn main() -> eframe::Result<()> {
    let cfg = parse_config();
    let viewport = egui::ViewportBuilder::default()
        .with_title("glow_probe")
        .with_inner_size([cfg.width, cfg.height])
        .with_decorations(cfg.decorations)
        .with_always_on_top()
        .with_transparent(cfg.transparent)
        .with_visible(cfg.visible);
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };
    let app_cfg = cfg.clone();
    let initial = mem_stats();
    println!(
        "PROBE START pid={} mode={} font={} visible={} initial_private_ws={:.1}",
        std::process::id(),
        cfg.mode,
        cfg.font,
        cfg.visible,
        initial.private_ws_mb
    );
    eframe::run_native(
        "glow_probe",
        options,
        Box::new(move |cc| {
            let loaded = load_font(&cc.egui_ctx, &app_cfg.font, &app_cfg.font_mode);
            if !app_cfg.font.is_empty() && app_cfg.font != "none" {
                println!(
                    "PROBE font_loaded={loaded} font={} font_mode={}",
                    app_cfg.font, app_cfg.font_mode
                );
            }
            let after_font = mem_stats();
            println!(
                "PROBE AFTER_FONT private_ws={:.1} total_ws={:.1}",
                after_font.private_ws_mb, after_font.total_ws_mb
            );
            Ok(Box::new(ProbeApp {
                cfg: app_cfg,
                start: Instant::now(),
                last_log: Instant::now(),
                finished: false,
            }))
        }),
    )
}
