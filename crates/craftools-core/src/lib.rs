//! craftools-core — 通用能力：路径、配置、日志、单实例、简单更新器、保持唤醒、系统主题探测。

pub mod autostart;
pub mod awake;
pub mod config;
pub mod hotkeys;
pub mod logging;
pub mod paths;
pub mod single_instance;
pub mod i18n;
pub mod system_theme;
pub mod updater;

pub use awake::{AwakeController, AwakeMode, AwakeStatus};
pub use config::{AppConfig, Bookmark};
