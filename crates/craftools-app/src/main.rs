//! Craftools 应用入口：初始化日志/单实例/配置，启动托盘热键线程与 eframe 窗口。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod calc;
mod glass;
mod hotkeys;
mod icons;
mod launcher;
mod launcher_window;
mod markdown;
mod notes;
mod ocr_result;
mod preview;
mod preview_heavy;
mod record_manager;
mod record_ui;
#[cfg(any(test, feature = "render"))]
mod render;
mod settings;
mod shell_icons;
mod theme;
mod ui;
#[cfg(test)]
mod ui_render_tests;
mod util;
mod winutil;

use eframe::egui;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 获取单实例守卫。
///
/// 更新重启场景：更新器把旧 exe 改名为 `Craftools.old.exe` 并启动新进程，旧进程可能尚未退出，
/// 仍持有单实例互斥量。此时若检测到 `.old.exe` 存在，短暂重试等待旧进程释放后再接管。
fn acquire_single_instance() -> Option<craftools_core::single_instance::SingleInstance> {
    if let Some(s) = craftools_core::single_instance::SingleInstance::acquire() {
        return Some(s);
    }
    let old_exists = std::env::current_exe()
        .ok()
        .map(|p| p.with_extension("old.exe").exists())
        .unwrap_or(false);
    if old_exists {
        craftools_core::logging::write("INFO", "检测到更新重启（存在 .old.exe），等待旧实例退出…");
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(s) = craftools_core::single_instance::SingleInstance::acquire() {
                return Some(s);
            }
        }
    }
    None
}

fn main() -> eframe::Result<()> {
    #[cfg(feature = "render")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(code) = render::run_from_args(&args) {
            std::process::exit(code);
        }
    }

    let migrated = craftools_core::paths::migrate_legacy_data_dir();
    craftools_core::logging::init();
    if migrated {
        craftools_core::log_info!("已将旧版 Tools10 数据目录迁移为 Craftools");
    }
    craftools_core::log_info!("Craftools {} 启动", env!("CARGO_PKG_VERSION"));

    // 单实例：已有实例时静默退出。
    let Some(single) = acquire_single_instance() else {
        craftools_core::log_info!("已有实例在运行，静默退出");
        return Ok(());
    };
    let _single = single;

    // 清理上次更新留下的 .old.exe。
    craftools_core::updater::cleanup_old_exe();

    // 加载配置；首次运行落盘。
    let config = craftools_core::AppConfig::load();
    if !craftools_core::AppConfig::config_path().exists() {
        if let Err(e) = config.save() {
            craftools_core::log_warn!("首次保存配置失败: {e:#}");
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Craftools · TopUtils")
            .with_inner_size([860.0, 580.0])
            .with_min_inner_size([640.0, 420.0])
            .with_decorations(false)
            .with_always_on_top()
            .with_transparent(true)
            .with_visible(false),
        centered: true,
        ..Default::default()
    };

    // 托盘/热键线程在创建回调里启动（需要 egui::Context），句柄交回 main 在退出时清理。
    let tray_handle: Arc<Mutex<Option<hotkeys::TrayHandle>>> = Arc::new(Mutex::new(None));
    let tray_slot = Arc::clone(&tray_handle);
    let awake_state = Arc::new(Mutex::new(hotkeys::TrayAwakeState::default()));

    let run_result = eframe::run_native(
        "Craftools",
        options,
        Box::new(move |cc| {
            let system_light = craftools_core::system_theme::system_uses_light_theme();
            let dark = theme::ThemePreference::from_config(&config.theme).resolve(system_light)
                == theme::ThemeMode::Dark;
            let backdrop_ok = winutil::apply_glass_backdrop(true, dark);
            let start_in_settings = std::env::args().any(|a| a == "--settings");
            let mut app = app::CraftoolsApp::new(
                cc,
                config,
                Arc::clone(&awake_state),
                start_in_settings,
                backdrop_ok,
            );
            if start_in_settings {
                app.start_in_settings(&cc.egui_ctx);
            }
            let handle = hotkeys::spawn_hotkey_tray(
                app.emitter.clone(),
                app.config.hotkeys.clone(),
                Arc::clone(&awake_state),
            );
            app.set_tray_control(handle.control());
            *tray_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
            spawn_system_theme_watcher(app.emitter.clone());
            Ok(Box::new(app))
        }),
    );

    // 退出清理：移除托盘图标、注销热键并等待托盘线程结束。
    if let Some(mut h) = tray_handle.lock().unwrap_or_else(|p| p.into_inner()).take() {
        h.shutdown();
    }
    craftools_core::log_info!("Craftools 退出");
    run_result
}

/// 独立线程每 700ms 读取一次系统应用主题（HKCU Personalize\AppsUseLightTheme），
/// 仅在变化时通过既有事件通道唤醒主循环；不写注册表，也不随窗口隐藏停止监听。
fn spawn_system_theme_watcher(emitter: hotkeys::Emitter) {
    let _ = std::thread::Builder::new()
        .name("craftools-system-theme".to_string())
        .spawn(move || {
            let mut last = craftools_core::system_theme::system_uses_light_theme();
            loop {
                std::thread::sleep(Duration::from_millis(700));
                let now = craftools_core::system_theme::system_uses_light_theme();
                if now != last {
                    last = now;
                    emitter.send(hotkeys::AppEvent::SystemThemeChanged { light: now });
                }
            }
        });
}
