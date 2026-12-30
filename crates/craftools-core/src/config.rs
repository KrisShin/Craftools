use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

use crate::paths;

pub const CONFIG_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bookmark {
    pub name: String,
    pub url: String,
}

/// 托盘「保持唤醒」二级菜单中的定时时长选项（分钟）及其启用状态。
/// `enabled` 默认 true，兼容手工编辑/旧版本缺少该字段的配置。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AwakeOption {
    #[serde(default)]
    pub minutes: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// 默认托盘保持唤醒定时选项（分钟）：与默认配置及旧版固定菜单一致。
pub const DEFAULT_AWAKE_DURATION_MINUTES: &[u32] = &[30, 60, 120, 240, 300, 480];

pub fn default_awake_options() -> Vec<AwakeOption> {
    DEFAULT_AWAKE_DURATION_MINUTES
        .iter()
        .map(|&minutes| AwakeOption { minutes, enabled: true })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    /// 配置格式版本
    #[serde(default = "default_version")]
    pub version: u32,
    /// 索引根目录，如 `C:\`、`D:\`
    #[serde(default = "default_index_roots")]
    pub index_roots: Vec<String>,
    /// 按规则 id 覆盖默认排除开关（true=启用排除，false=停用）
    #[serde(default)]
    pub exclusion_overrides: HashMap<String, bool>,
    /// 用户自定义排除项：目录名（不含分隔符）或完整路径前缀
    #[serde(default)]
    pub extra_exclusions: Vec<String>,
    /// 白名单路径前缀（优先级高于排除规则）
    #[serde(default)]
    pub whitelist: Vec<String>,
    #[serde(default)]
    pub screenshot_dir: Option<String>,
    #[serde(default)]
    pub recording_dir: Option<String>,
    #[serde(default = "default_fps")]
    pub record_fps: u32,
    /// 预留：可选组件包远程清单地址（当前版本尚未读取，默认使用内置清单）
    #[serde(default)]
    pub pack_manifest_url: Option<String>,
    /// 界面主题偏好：`system`（跟随系统）/ `dark` / `light`；未知值按 `dark` 处理
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 界面语言偏好：`system`（跟随系统，非简体中文系统默认英文）/ `zh-CN` / `en-US`；
    /// 未知值按 `system` 处理。
    #[serde(default = "default_ui_language")]
    pub ui_language: String,
    /// 液态玻璃效果开关（关闭为普通亚克力毛玻璃）
    #[serde(default = "default_liquid_glass")]
    pub liquid_glass: bool,
    /// 背景不透明度（0–100，默认 50 保持当前低不透明度着色玻璃；0 最通透，100 最实）
    #[serde(default = "default_background_opacity")]
    pub background_opacity: u8,
    /// 背景模糊强度（0–100，默认 60；0 关闭，1–100 逐级增强磨砂模糊观感）
    #[serde(default = "default_background_blur")]
    pub background_blur: u8,
    /// 保持唤醒模式：`off` / `system` / `system_and_display`
    #[serde(default = "default_awake_mode")]
    pub awake_mode: String,
    /// 保持唤醒时长（分钟，None=无限期）；持久化保存，升级/重装后仍使用上次选择。
    #[serde(default)]
    pub awake_minutes: Option<u32>,
    /// 保持唤醒当前是否开启：升级/重装/重启后按 `awake_mode` 与 `awake_minutes` 自动恢复；
    /// 定时到期或用户关闭时写回 false，避免下次启动误恢复。
    #[serde(default)]
    pub awake_enabled: bool,
    /// 托盘「保持唤醒」二级菜单的定时选项列表与启用状态（旧配置缺省为默认选项）
    #[serde(default = "default_awake_options")]
    pub awake_options: Vec<AwakeOption>,
    /// 本地书签（`bm:` 前缀搜索）
    #[serde(default)]
    pub bookmarks: Vec<Bookmark>,
    /// 启动器是否保留上一次搜索的查询与结果（关闭后每次隐藏/唤起都会清空）
    #[serde(default = "default_keep_last_results")]
    pub keep_last_results: bool,
    /// 启动器主界面（空查询）是否显示「常用」快捷行；默认开启。
    #[serde(default = "default_true")]
    pub launcher_show_frequent: bool,
    /// 启动器主界面（空查询）是否显示「最近」快捷行；默认开启，可独立于「常用」关闭。
    #[serde(default = "default_true")]
    pub launcher_show_recent: bool,
    /// 是否启用系统托盘通知；关闭通知模式后截图、录屏、保持唤醒与 LocalSend 等操作
    /// 不再显示系统气泡，仅在应用内状态栏/结果面板反馈。
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
    /// 托盘图标左键单击动作：`launcher`（默认）/ `settings` / `screenshot` / `pin` / `record` /
    /// `awake` / `theme` / `rebuild` / `update`；未知值按 `launcher` 处理。
    #[serde(default = "default_tray_click_action")]
    pub tray_click_action: String,
    /// 托盘右键菜单额外显示的可选功能 id（搜索/截图/保持唤醒/设置/退出始终固定显示；默认不添加）
    #[serde(default)]
    pub tray_menu_items: Vec<String>,
    /// 登录 Windows 时自动启动 Craftools（默认关闭，由用户在设置页开启）。
    /// 实际生效通道：MSIX 打包版用包清单 StartupTask，其余用 HKCU Run 键。
    #[serde(default)]
    pub start_with_windows: bool,
    /// 可自定义全局热键
    #[serde(default)]
    pub hotkeys: crate::hotkeys::HotkeyConfig,
    /// 局域网互传（LocalSend v2.2 兼容）总开关；默认关闭，关闭时不监听端口、不展示发送入口
    #[serde(default)]
    pub drop_enabled: bool,
    /// 局域网互传设备显示名；None 表示使用计算机名（crate 在空值时回落 Craftools）
    #[serde(default)]
    pub drop_device_name: Option<String>,
    /// 局域网互传 TCP/UDP 端口；0 或非法值由应用侧归一化为默认 53317
    #[serde(default = "default_drop_port")]
    pub drop_port: u16,
    /// 局域网互传接收目录；None 表示默认 `%USERPROFILE%\Downloads\Craftools`
    #[serde(default)]
    pub drop_receive_dir: Option<String>,
    /// 接收文件前是否需要人工确认；默认 true
    #[serde(default = "default_true")]
    pub drop_require_confirm: bool,
    /// 局域网互传 PIN（4–8 位数字）；None 或空串表示不启用
    #[serde(default)]
    pub drop_pin: Option<String>,
    /// 是否使用 HTTPS 自签证书与对端指纹校验；默认 true
    #[serde(default = "default_true")]
    pub drop_encryption: bool,
    /// 是否启用「找鼠标」功能；关闭后不监听连按手势也不注册快捷键。
    #[serde(default = "default_true")]
    pub find_mouse_enabled: bool,
    /// 前台窗口为全屏应用时是否不触发找鼠标（默认 true，即全屏下默认不触发）。
    #[serde(default = "default_true")]
    pub find_mouse_ignore_fullscreen: bool,
}

fn default_theme() -> String {
    "dark".to_string()
}

fn default_ui_language() -> String {
    "system".to_string()
}

fn default_liquid_glass() -> bool {
    true
}

fn default_background_opacity() -> u8 {
    50
}

fn default_background_blur() -> u8 {
    60
}

fn default_keep_last_results() -> bool {
    true
}

fn default_tray_click_action() -> String {
    "launcher".to_string()
}

fn default_awake_mode() -> String {
    "system_and_display".to_string()
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

fn default_fps() -> u32 {
    30
}

fn default_drop_port() -> u16 {
    53317
}

fn default_index_roots() -> Vec<String> {
    detect_fixed_drives()
}

fn detect_fixed_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDriveStringsW};
    use windows::core::PCWSTR;

    const DRIVE_FIXED: u32 = 3;
    let mut out = Vec::new();
    unsafe {
        let needed = GetLogicalDriveStringsW(None);
        if needed == 0 {
            return out;
        }
        let mut buf = vec![0u16; needed as usize + 2];
        let written = GetLogicalDriveStringsW(Some(&mut buf[..needed as usize + 1]));
        if written == 0 {
            return out;
        }
        let mut idx = 0usize;
        while idx < written as usize && buf[idx] != 0 {
            let start = idx;
            while buf[idx] != 0 {
                idx += 1;
            }
            let root = String::from_utf16_lossy(&buf[start..idx]);
            if !root.is_empty() {
                let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
                if GetDriveTypeW(PCWSTR(wide.as_ptr())) == DRIVE_FIXED {
                    out.push(root);
                }
            }
            idx += 1;
        }
    }
    if out.is_empty() {
        out.push("C:\\".to_string());
    }
    out
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            index_roots: default_index_roots(),
            exclusion_overrides: HashMap::new(),
            extra_exclusions: Vec::new(),
            whitelist: Vec::new(),
            screenshot_dir: None,
            recording_dir: None,
            record_fps: default_fps(),
            pack_manifest_url: None,
            theme: default_theme(),
            ui_language: default_ui_language(),
            liquid_glass: default_liquid_glass(),
            background_opacity: default_background_opacity(),
            background_blur: default_background_blur(),
            awake_mode: default_awake_mode(),
            awake_minutes: None,
            awake_enabled: false,
            awake_options: default_awake_options(),
            bookmarks: Vec::new(),
            keep_last_results: default_keep_last_results(),
            launcher_show_frequent: true,
            launcher_show_recent: true,
            notifications_enabled: true,
            tray_click_action: default_tray_click_action(),
            tray_menu_items: Vec::new(),
            start_with_windows: false,
            hotkeys: crate::hotkeys::HotkeyConfig::default(),
            drop_enabled: false,
            drop_device_name: None,
            drop_port: default_drop_port(),
            drop_receive_dir: None,
            drop_require_confirm: true,
            drop_pin: None,
            drop_encryption: true,
            find_mouse_enabled: true,
            find_mouse_ignore_fullscreen: true,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        paths::config_dir().join("config.json")
    }

    /// 配置备份路径：与主配置同目录，随每次保存更新，供主文件缺失（重装/覆盖误删）时恢复。
    pub fn config_backup_path() -> PathBuf {
        paths::config_dir().join("config.backup.json")
    }

    /// 读取配置；主文件缺失时尝试本地备份恢复；主文件存在但损坏时只 WARN 并回退默认，
    /// 不覆盖原文件（保留给用户手工修复）。
    pub fn load() -> Self {
        Self::load_from(&Self::config_path(), &Self::config_backup_path())
    }

    fn load_from(primary: &std::path::Path, backup: &std::path::Path) -> Self {
        match std::fs::read_to_string(primary) {
            Ok(s) => match serde_json::from_str::<AppConfig>(&s) {
                Ok(cfg) => {
                    // 旧版本/首次升级后主配置有效但尚无本地备份时补写一份，供重装/覆盖恢复。
                    if !backup.exists() {
                        if let Err(e) = std::fs::write(backup, &s) {
                            crate::logging::write(
                                "WARN",
                                &format!("config backup create failed: {e}"),
                            );
                        }
                    }
                    cfg
                }
                Err(e) => {
                    crate::logging::write("WARN", &format!("config parse failed: {e}; using defaults"));
                    Self::default()
                }
            },
            Err(_) => match std::fs::read_to_string(backup) {
                Ok(s) => match serde_json::from_str::<AppConfig>(&s) {
                    Ok(cfg) => {
                        crate::logging::write(
                            "WARN",
                            "config.json missing; recovered settings from config.backup.json",
                        );
                        cfg
                    }
                    Err(e) => {
                        crate::logging::write("WARN", &format!("config backup parse failed: {e}; using defaults"));
                        Self::default()
                    }
                },
                Err(_) => Self::default(),
            },
        }
    }

    /// 原子保存：主配置与备份均为写临时文件后 rename；主文件成功即视为保存成功，
    /// 备份失败只记 WARN（不破坏已成功落盘的主配置）。
    pub fn save(&self) -> Result<()> {
        let dir = paths::config_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        self.save_to(&Self::config_path(), &Self::config_backup_path())
    }

    fn save_to(&self, primary: &std::path::Path, backup: &std::path::Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        let tmp = primary.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, primary)?;
        let backup_tmp = backup.with_extension("json.tmp");
        let backup_res = std::fs::write(&backup_tmp, &bytes)
            .and_then(|_| std::fs::rename(&backup_tmp, backup));
        if let Err(e) = backup_res {
            crate::logging::write("WARN", &format!("config backup save failed: {e}"));
        }
        Ok(())
    }

    pub fn screenshot_dir(&self) -> PathBuf {
        self.screenshot_dir
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(paths::default_screenshot_dir)
    }

    pub fn recording_dir(&self) -> PathBuf {
        self.recording_dir
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(paths::default_recording_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_config_without_background_tuning_defaults_to_current_glass() {
        let cfg: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(cfg.background_opacity, 50);
        assert_eq!(cfg.background_blur, 60);
        assert_eq!(cfg.ui_language, "system");
    }

    #[test]
    fn ui_language_preference_round_trips_through_config() {
        let cfg = AppConfig {
            ui_language: "en-US".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ui_language, "en-US");
    }

    #[test]
    fn background_opacity_and_blur_round_trip_through_config() {
        let cfg = AppConfig {
            background_opacity: 35,
            background_blur: 0,
            ..Default::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.background_opacity, 35);
        assert_eq!(back.background_blur, 0);
    }

    #[test]
    fn legacy_config_without_notifications_enabled_defaults_to_notifying() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(cfg.notifications_enabled);
    }

    #[test]
    fn notifications_can_be_disabled_and_round_trip() {
        let cfg = AppConfig {
            notifications_enabled: false,
            ..AppConfig::default()
        };
        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(!back.notifications_enabled);
    }

    #[test]
    fn legacy_config_without_keep_last_results_defaults_to_keeping_results() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(cfg.keep_last_results);
    }

    #[test]
    fn keep_last_results_can_be_disabled_and_round_trips() {
        let mut cfg = AppConfig::default();
        cfg.keep_last_results = false;
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(!back.keep_last_results);
    }

    #[test]
    fn launcher_quick_rows_default_on_and_can_be_disabled_independently() {
        let legacy: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(legacy.launcher_show_frequent);
        assert!(legacy.launcher_show_recent);
        let cfg = AppConfig {
            launcher_show_frequent: false,
            launcher_show_recent: true,
            ..AppConfig::default()
        };
        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(!back.launcher_show_frequent);
        assert!(back.launcher_show_recent);
    }

    #[test]
    fn legacy_config_without_start_with_windows_defaults_to_off() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(!cfg.start_with_windows);
    }

    #[test]
    fn start_with_windows_can_be_enabled_and_round_trips() {
        let cfg = AppConfig {
            start_with_windows: true,
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(back.start_with_windows);
    }

    #[test]
    fn legacy_config_without_tray_click_action_defaults_to_launcher() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert_eq!(cfg.tray_click_action, "launcher");
    }

    #[test]
    fn tray_click_action_round_trips_through_config() {
        let cfg = AppConfig {
            tray_click_action: "settings".to_string(),
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.tray_click_action, "settings");
    }

    #[test]
    fn legacy_config_without_tray_menu_items_defaults_to_fixed_items_only() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(cfg.tray_menu_items.is_empty());
    }

    #[test]
    fn selected_tray_menu_items_round_trip_through_config() {
        let cfg = AppConfig {
            tray_menu_items: vec!["pin".to_string(), "record".to_string(), "theme".to_string()],
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.tray_menu_items, vec!["pin", "record", "theme"]);
    }

    #[test]
    fn legacy_config_without_awake_enabled_defaults_to_off() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(!cfg.awake_enabled);
        assert_eq!(cfg.awake_minutes, None);
    }

    #[test]
    fn awake_enabled_mode_and_minutes_round_trip_through_config() {
        let cfg = AppConfig {
            awake_mode: "system".to_string(),
            awake_minutes: Some(120),
            awake_enabled: true,
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(back.awake_enabled);
        assert_eq!(back.awake_mode, "system");
        assert_eq!(back.awake_minutes, Some(120));
    }

    #[test]
    fn legacy_config_without_awake_options_defaults_to_enabled_builtin_durations() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert_eq!(cfg.awake_options, default_awake_options());
        assert!(cfg.awake_options.iter().all(|o| o.enabled));
        let minutes: Vec<u32> = cfg.awake_options.iter().map(|o| o.minutes).collect();
        assert_eq!(minutes, DEFAULT_AWAKE_DURATION_MINUTES);
    }

    #[test]
    fn awake_options_enabled_state_and_custom_durations_round_trip() {
        let mut cfg = AppConfig::default();
        cfg.awake_options[0].enabled = false;
        cfg.awake_options.push(AwakeOption { minutes: 1500, enabled: true });
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.awake_options, cfg.awake_options);
        assert!(!back.awake_options[0].enabled);
        assert_eq!(back.awake_options.last().unwrap().minutes, 1500);
    }

    #[test]
    fn awake_option_without_enabled_field_defaults_to_enabled() {
        let opt: AwakeOption = serde_json::from_str(r#"{"minutes":90}"#).unwrap();
        assert_eq!(opt, AwakeOption { minutes: 90, enabled: true });
    }

    #[test]
    fn drop_settings_default_to_disabled_with_local_send_port_and_confirmation_required() {
        let cfg = AppConfig::default();
        assert!(!cfg.drop_enabled);
        assert_eq!(cfg.drop_device_name, None);
        assert_eq!(cfg.drop_port, 53317);
        assert_eq!(cfg.drop_receive_dir, None);
        assert!(cfg.drop_require_confirm);
        assert_eq!(cfg.drop_pin, None);
        assert!(cfg.drop_encryption);
    }

    #[test]
    fn legacy_config_without_drop_fields_loads_safe_drop_defaults() {
        let cfg: AppConfig = serde_json::from_str(r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(!cfg.drop_enabled);
        assert_eq!(cfg.drop_port, 53317);
        assert!(cfg.drop_require_confirm);
        assert!(cfg.drop_encryption);
        assert_eq!(cfg.drop_pin, None);
    }

    #[test]
    fn drop_settings_round_trip_preserves_device_name_pin_and_receive_dir() {
        let cfg = AppConfig {
            drop_enabled: true,
            drop_device_name: Some("书房电脑".to_string()),
            drop_port: 53318,
            drop_receive_dir: Some("D:\\Drop".to_string()),
            drop_require_confirm: false,
            drop_pin: Some("2468".to_string()),
            drop_encryption: false,
            ..Default::default()
        };
        let back: AppConfig = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(back.drop_enabled);
        assert_eq!(back.drop_device_name.as_deref(), Some("书房电脑"));
        assert_eq!(back.drop_port, 53318);
        assert_eq!(back.drop_receive_dir.as_deref(), Some("D:\\Drop"));
        assert!(!back.drop_require_confirm);
        assert_eq!(back.drop_pin.as_deref(), Some("2468"));
        assert!(!back.drop_encryption);
    }

    fn temp_config_paths(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir()
            .join("craftools-core-config-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.join("config.json"), dir.join("config.backup.json"))
    }

    #[test]
    fn saved_config_is_recoverable_from_local_backup_when_primary_is_missing() {
        let (primary, backup) = temp_config_paths("recover");
        let mut cfg = AppConfig::default();
        cfg.theme = "light".to_string();
        cfg.record_fps = 45;
        cfg.hotkeys.search = "Ctrl+Alt+Space".to_string();
        cfg.extra_exclusions.push("node_modules".to_string());
        cfg.save_to(&primary, &backup).unwrap();
        assert!(primary.exists() && backup.exists());
        std::fs::remove_file(&primary).unwrap();
        let recovered = AppConfig::load_from(&primary, &backup);
        assert_eq!(recovered.theme, "light");
        assert_eq!(recovered.record_fps, 45);
        assert_eq!(recovered.hotkeys.search, "Ctrl+Alt+Space");
        assert_eq!(recovered.extra_exclusions, vec!["node_modules".to_string()]);
        let _ = std::fs::remove_dir_all(primary.parent().unwrap());
    }

    #[test]
    fn corrupt_primary_config_falls_back_to_defaults_without_overwriting_file() {
        let (primary, backup) = temp_config_paths("corrupt");
        std::fs::write(&primary, "{ not valid json").unwrap();
        let cfg = AppConfig::load_from(&primary, &backup);
        assert_eq!(cfg.version, CONFIG_VERSION);
        assert_eq!(std::fs::read_to_string(&primary).unwrap(), "{ not valid json");
        assert!(!backup.exists(), "corrupt primary must not produce a backup");
        let _ = std::fs::remove_dir_all(primary.parent().unwrap());
    }

    #[test]
    fn valid_primary_without_backup_creates_local_backup_on_load() {
        let (primary, backup) = temp_config_paths("backfill");
        let mut cfg = AppConfig::default();
        cfg.theme = "light".to_string();
        std::fs::write(&primary, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
        assert!(!backup.exists());
        let loaded = AppConfig::load_from(&primary, &backup);
        assert_eq!(loaded.theme, "light");
        assert!(backup.exists());
        let backed: AppConfig =
            serde_json::from_str(&std::fs::read_to_string(&backup).unwrap()).unwrap();
        assert_eq!(backed.theme, "light");
        let _ = std::fs::remove_dir_all(primary.parent().unwrap());
    }
}
