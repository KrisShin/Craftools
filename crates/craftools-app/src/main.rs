//! Craftools 应用入口：初始化日志/单实例/配置，启动托盘热键线程与各原生窗口线程，
//! 并以线程消息驱动的 Win32 主循环承载应用状态机（不再依赖 eframe/egui）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod calc;
mod drop;
mod hotkeys;
mod launcher;
mod launcher_window;
mod notes;
mod ocr_result;
mod preview;
mod preview_heavy;
mod preview_window;
mod record_manager;
mod record_ui;
#[cfg(any(test, feature = "render"))]
mod render;
mod settings;
mod settings_window;
mod theme;
mod util;
mod winutil;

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

fn main() {
    // 启动代理模式必须早于日志、单实例与界面初始化：只转交打开请求便退出。
    if let Some(code) = winutil::run_shell_open_helper() {
        std::process::exit(code);
    }

    #[cfg(feature = "render")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(code) = render::run_from_args(&args) {
            std::process::exit(code);
        }
    }

    winutil::init_event_loop_thread();
    let migrated = craftools_core::paths::migrate_legacy_data_dir();
    craftools_core::logging::init();
    if migrated {
        craftools_core::log_info!("已将旧版 Tools10 数据目录迁移为 Craftools");
    }
    craftools_core::log_info!("Craftools {} 启动", env!("CARGO_PKG_VERSION"));

    // 单实例：已有实例时静默退出。
    let Some(single) = acquire_single_instance() else {
        craftools_core::log_info!("已有实例在运行，静默退出");
        return;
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

    // 界面语言必须在任何窗口/托盘菜单绘制前确定：配置为 system 时非简体中文系统默认英文。
    let language = craftools_core::i18n::Language::resolve(&config.ui_language);
    craftools_core::i18n::set_current(language);

    // 托盘/热键线程放在所有重初始化之前：托盘图标不必等索引、应用扫描与窗口线程就绪。
    let tray_handle: Arc<Mutex<Option<hotkeys::TrayHandle>>> = Arc::new(Mutex::new(None));
    let awake_state = Arc::new(Mutex::new(hotkeys::TrayAwakeState::default()));
    let (emitter, events_rx) = hotkeys::Emitter::new();
    let handle = hotkeys::spawn_hotkey_tray(
        emitter.clone(),
        config.hotkeys.clone(),
        Arc::clone(&awake_state),
        config.find_mouse_enabled,
    );
    *tray_handle.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);

    let backdrop_ok = winutil::backdrop_supported();
    let start_in_settings = std::env::args().any(|a| a == "--settings");
    let mut app = app::CraftoolsApp::new(
        config,
        awake_state,
        emitter,
        events_rx,
        start_in_settings,
        backdrop_ok,
    );
    if start_in_settings {
        app.start_in_settings();
    }
    let control = tray_handle
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .map(|h| h.control());
    if let Some(control) = control {
        app.set_tray_control(control);
    }
    spawn_system_theme_watcher(app.emitter.clone());

    app.run_event_loop();

    // 退出清理：移除托盘图标、注销热键并等待托盘线程结束。
    if let Some(mut h) = tray_handle.lock().unwrap_or_else(|p| p.into_inner()).take() {
        h.shutdown();
    }
    craftools_core::log_info!("Craftools 退出");
}

/// 独立线程每 700ms 读取一次系统应用主题（HKCU Personalize\AppsUseLightTheme）与
/// 系统强调色（HKCU DWM\AccentColor），仅在变化时通过既有事件通道唤醒主循环；
/// 不写注册表，也不随窗口隐藏停止监听。
fn spawn_system_theme_watcher(emitter: hotkeys::Emitter) {
    let read = || {
        (
            craftools_core::system_theme::system_uses_light_theme(),
            craftools_core::system_theme::read_system_accent_rgb(),
        )
    };
    let _ = std::thread::Builder::new()
        .name("craftools-system-theme".to_string())
        .spawn(move || {
            let mut last = read();
            loop {
                std::thread::sleep(Duration::from_millis(700));
                let now = read();
                if now != last {
                    last = now;
                    emitter.send(hotkeys::AppEvent::SystemThemeChanged {
                        light: now.0,
                        accent: now.1,
                    });
                }
            }
        });
}
