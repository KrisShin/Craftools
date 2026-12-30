//! 设置页数据模型与命令处理：原生设置窗口（craftools-ui）与主循环之间
//! 通过快照/命令桥通信；本模块负责把应用状态映射为 `SettingsModel`，并执行窗口上报的
//! 配置持久化、目录/视频选择、索引重建、组件包安装、笔记/书签、唤醒、快捷键与更新等动作。
//!
//! 取舍：旧的 egui 绘制代码在阶段 5 全部迁到 `craftools-ui::settings`，这里只保留状态与
//! 纯逻辑；快捷键录制改由原生窗口捕获 VK + 修饰键后上报，`hotkey_from_vk` 直接映射
//! `format_binding` 的虚拟键码，不再依赖 egui 键名。

use std::sync::atomic::Ordering;

use craftools_core::{AwakeMode, Bookmark};
use craftools_packs::InstallStatus;
use craftools_ui::{
    AwakeModeOption, AwakeOptionView, AwakeView, BookmarkView, DirTarget, DurationChoice,
    FilmstripView, HotkeyRowView, IndexView, NoteEditView, PackStatusView, PackView, RuleView,
    SettingsCommand, SettingsModel, SettingsNoteView, SettingsStatus, SettingsTab as UiSettingsTab,
    ThemeOption, TrayChoiceView, TrayMenuOptionView, UpdateView, VideoClipView, VideoEditorView,
    VideoPathTarget,
};

use crate::app::{awake_duration_label, CraftoolsApp};
use crate::util;
use crate::winutil;

/// 界面语言设置项（配置值, 显示名）；`system` 在非简体中文系统上默认英文。
pub(crate) const UI_LANGUAGE_OPTIONS: &[(&str, &str)] = &[
    ("system", "跟随系统"),
    ("zh-CN", "简体中文"),
    ("en-US", "English"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    Appearance,
    Launcher,
    Index,
    Capture,
    VideoEditor,
    Drop,
    Awake,
    Packs,
    Shortcuts,
    About,
}

impl SettingsTab {
    pub(crate) fn to_ui(self) -> UiSettingsTab {
        match self {
            Self::Appearance => UiSettingsTab::Appearance,
            Self::Launcher => UiSettingsTab::Launcher,
            Self::Index => UiSettingsTab::Index,
            Self::Capture => UiSettingsTab::Capture,
            Self::VideoEditor => UiSettingsTab::VideoEditor,
            Self::Drop => UiSettingsTab::Drop,
            Self::Awake => UiSettingsTab::Awake,
            Self::Packs => UiSettingsTab::Packs,
            Self::Shortcuts => UiSettingsTab::Shortcuts,
            Self::About => UiSettingsTab::About,
        }
    }

    pub(crate) fn from_ui(tab: UiSettingsTab) -> Self {
        match tab {
            UiSettingsTab::Appearance => Self::Appearance,
            UiSettingsTab::Launcher => Self::Launcher,
            UiSettingsTab::Index => Self::Index,
            UiSettingsTab::Capture => Self::Capture,
            UiSettingsTab::VideoEditor => Self::VideoEditor,
            UiSettingsTab::Drop => Self::Drop,
            UiSettingsTab::Awake => Self::Awake,
            UiSettingsTab::Packs => Self::Packs,
            UiSettingsTab::Shortcuts => Self::Shortcuts,
            UiSettingsTab::About => Self::About,
        }
    }
}

pub(crate) enum UpdateUi {
    Idle,
    Checking,
    UpToDate(String),
    Available(craftools_core::updater::UpdateInfo),
    Failed(String),
    Downloading,
    Applied,
    ApplyFailed(String),
}

pub(crate) struct SettingsState {
    pub extra_exclusions: String,
    pub whitelist: String,
    pub screenshot_dir: String,
    pub recording_dir: String,
    pub fps: u32,
    pub update: UpdateUi,
    pub awake_mode: AwakeMode,
    pub awake_minutes: Option<u32>,
    /// 新增托盘保持唤醒选项的「天 / 小时 / 分」输入缓冲。
    pub awake_new_days: String,
    pub awake_new_hours: String,
    pub awake_new_mins: String,
    pub bookmarks: Vec<(String, String)>,
    /// 正在编辑的笔记 id（None 表示未展开编辑器）。
    pub note_edit_id: Option<u64>,
    pub note_edit_text: String,
    pub note_edit_desc: String,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            extra_exclusions: String::new(),
            whitelist: String::new(),
            screenshot_dir: String::new(),
            recording_dir: String::new(),
            fps: 30,
            update: UpdateUi::Idle,
            awake_mode: AwakeMode::SystemAndDisplay,
            awake_minutes: None,
            awake_new_days: String::new(),
            awake_new_hours: String::new(),
            awake_new_mins: String::new(),
            bookmarks: Vec::new(),
            note_edit_id: None,
            note_edit_text: String::new(),
            note_edit_desc: String::new(),
        }
    }
}

fn parse_lines(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in s.lines() {
        let l = line.trim();
        if !l.is_empty() && !out.iter().any(|x| x == l) {
            out.push(l.to_string());
        }
    }
    out
}

fn picker_start<'a>(configured: &'a str, default: &'a std::path::Path) -> &'a std::path::Path {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        default
    } else {
        std::path::Path::new(trimmed)
    }
}

/// 打开系统文件夹选择对话框（IFileOpenDialog + FOS_PICKFOLDERS）。
/// 仅做目录选择，不创建目录；返回 None 表示用户取消或对话框不可用。
pub(crate) fn pick_folder(start: &std::path::Path) -> Option<std::path::PathBuf> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe {
        // 主线程可能已由窗口框架初始化过 COM；只有本次初始化成功时才配对反初始化。
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| -> Option<std::path::PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let options = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let title = windows::core::HSTRING::from(
                craftools_core::i18n::translate("选择保存目录").as_ref(),
            );
            let _ = dialog.SetTitle(&title);
            let start_wide: Vec<u16> =
                start.to_string_lossy().encode_utf16().chain(Some(0)).collect();
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start_wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
            dialog.Show(GetForegroundWindow()).ok()?;
            let item = dialog.GetResult().ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = windows::core::PWSTR(name.0).to_string().ok();
            CoTaskMemFree(Some(name.0 as *const _));
            path.map(std::path::PathBuf::from)
        })();
        if initialized {
            CoUninitialize();
        }
        picked
    }
}

/// 解析「天 / 小时 / 分」输入框为总分钟数；空输入按 0 处理，拒绝负数、非数字、全 0 与过长时长。
fn parse_awake_duration_input(days: &str, hours: &str, mins: &str) -> Result<u32, &'static str> {
    fn part(s: &str) -> Result<u32, &'static str> {
        let t = s.trim();
        if t.is_empty() {
            return Ok(0);
        }
        if !t.chars().all(|c| c.is_ascii_digit()) {
            return Err("请输入非负整数天数/小时/分钟");
        }
        t.parse::<u32>().map_err(|_| "时长数值过大")
    }
    let d = part(days)?;
    let h = part(hours)?;
    let m = part(mins)?;
    let total = d
        .checked_mul(1440)
        .and_then(|v| h.checked_mul(60).and_then(|hv| v.checked_add(hv)))
        .and_then(|v| v.checked_add(m))
        .ok_or("时长数值过大")?;
    if total == 0 {
        return Err("时长需大于 0");
    }
    // 上限 10 年，避免极端输入导致难以理解的超长计时。
    if total > 10 * 366 * 24 * 60 {
        return Err("时长不能超过 10 年");
    }
    Ok(total)
}

/// 把原生键盘事件（VK + 修饰键）转换为可自定义热键字符串，非法/不支持的按键返回 `None`。
pub(crate) fn hotkey_from_vk(ctrl: bool, alt: bool, shift: bool, vk: u32) -> Option<String> {
    use craftools_core::hotkeys::{format_binding, MOD_ALT, MOD_CONTROL, MOD_SHIFT};
    let mut mods = 0u32;
    if ctrl {
        mods |= MOD_CONTROL;
    }
    if alt {
        mods |= MOD_ALT;
    }
    if shift {
        mods |= MOD_SHIFT;
    }
    let vk = if (0x70..=0x87).contains(&vk) {
        vk
    } else {
        match vk {
            0x20 | 0x0D | 0x09 | 0x08 | 0x2E | 0x2D | 0x24 | 0x23 | 0x21 | 0x22 | 0x26 | 0x28
            | 0x25 | 0x27 => vk,
            0x30..=0x39 | 0x41..=0x5A => vk,
            _ => return None,
        }
    };
    format_binding(mods, vk)
}

fn map_theme_option(pref: crate::theme::ThemePreference) -> ThemeOption {
    match pref {
        crate::theme::ThemePreference::System => ThemeOption::System,
        crate::theme::ThemePreference::Dark => ThemeOption::Dark,
        crate::theme::ThemePreference::Light => ThemeOption::Light,
    }
}

fn map_theme_pref(opt: ThemeOption) -> crate::theme::ThemePreference {
    match opt {
        ThemeOption::System => crate::theme::ThemePreference::System,
        ThemeOption::Dark => crate::theme::ThemePreference::Dark,
        ThemeOption::Light => crate::theme::ThemePreference::Light,
    }
}

fn map_awake_mode(mode: AwakeModeOption) -> AwakeMode {
    match mode {
        AwakeModeOption::System => AwakeMode::System,
        AwakeModeOption::SystemAndDisplay => AwakeMode::SystemAndDisplay,
    }
}

fn map_awake_mode_option(mode: AwakeMode) -> AwakeModeOption {
    match mode {
        AwakeMode::System => AwakeModeOption::System,
        _ => AwakeModeOption::SystemAndDisplay,
    }
}

impl CraftoolsApp {
    /// 把当前应用状态映射为原生设置窗口的只读快照并推送给窗口线程。
    pub(crate) fn sync_settings_model(&mut self) {
        let Some(bridge) = self.settings_window.as_ref().map(|h| std::sync::Arc::clone(&h.bridge)) else {
            return;
        };
        let stats = match &self.stats_cache {
            Some((at, s)) if at.elapsed() < std::time::Duration::from_millis(400) => s.clone(),
            _ => {
                let s = self.engine.as_ref().map(|e| e.stats()).unwrap_or_default();
                self.stats_cache = Some((std::time::Instant::now(), s.clone()));
                s
            }
        };
        let rules: Vec<RuleView> = craftools_index::default_exclusion_rules()
            .iter()
            .map(|r| RuleView {
                id: r.id.clone(),
                pattern: r.pattern.clone(),
                kind_label: if r.kind == craftools_index::RuleKind::PathPrefix {
                    "路径前缀"
                } else {
                    "目录名"
                }
                .to_string(),
                enabled: self
                    .config
                    .exclusion_overrides
                    .get(&r.id)
                    .copied()
                    .unwrap_or(r.enabled),
            })
            .collect();
        let notes: Vec<SettingsNoteView> = self
            .notes
            .iter()
            .map(|n| SettingsNoteView {
                id: n.id,
                summary: crate::notes::note_summary(n, 48),
                detail: crate::notes::note_detail(n),
                pinned: n.pinned,
                has_desc: !n.description.is_empty(),
            })
            .collect();
        let note_edit = self.settings.note_edit_id.map(|id| NoteEditView {
            id,
            text: self.settings.note_edit_text.clone(),
            description: self.settings.note_edit_desc.clone(),
        });
        let bookmarks: Vec<BookmarkView> = self
            .config
            .bookmarks
            .iter()
            .map(|b| BookmarkView { name: b.name.clone(), url: b.url.clone() })
            .collect();
        let awake = self.build_awake_view();
        let video = self.build_video_view();
        let packs = self.build_packs_view();
        let hotkeys: Vec<HotkeyRowView> = craftools_core::hotkeys::HOTKEY_ACTIONS
            .iter()
            .map(|&id| HotkeyRowView {
                action: id.to_string(),
                label: crate::hotkeys::hotkey_action_label(id).to_string(),
                binding: craftools_core::hotkeys::display_binding(self.config.hotkeys.binding(id)),
                recording: self.hotkey_capture == Some(id),
                can_clear: craftools_core::hotkeys::HotkeyConfig::can_clear(id),
            })
            .collect();
        let update = match &self.settings.update {
            UpdateUi::Idle => UpdateView::Idle,
            UpdateUi::Checking => UpdateView::Checking,
            UpdateUi::UpToDate(v) => UpdateView::UpToDate(v.clone()),
            UpdateUi::Available(info) => UpdateView::Available {
                latest: info.latest.clone(),
                notes: info.notes.clone(),
            },
            UpdateUi::Failed(e) => UpdateView::Failed(e.clone()),
            UpdateUi::Downloading => UpdateView::Downloading,
            UpdateUi::Applied => UpdateView::Applied,
            UpdateUi::ApplyFailed(e) => UpdateView::ApplyFailed(e.clone()),
        };
        let model = SettingsModel {
            version: env!("CARGO_PKG_VERSION").to_string(),
            tab: self.settings_tab.to_ui(),
            tab_nonce: self.settings_tab_nonce,
            status: self
                .status_msg
                .as_ref()
                .map(|m| SettingsStatus { text: m.text.clone(), ok: m.ok }),
            theme_pref: map_theme_option(self.theme_pref),
            system_light: self.system_light,
            resolved_theme_light: self.theme == crate::theme::ThemeMode::Light,
            ui_language: self.config.ui_language.clone(),
            ui_language_choices: UI_LANGUAGE_OPTIONS
                .iter()
                .map(|(value, label)| TrayChoiceView {
                    value: (*value).to_string(),
                    label: (*label).to_string(),
                })
                .collect(),
            notifications_enabled: self.config.notifications_enabled,
            background_opacity: self.config.background_opacity.min(100),
            background_blur: self.config.background_blur.min(100),
            start_with_windows: self.config.start_with_windows,
            packaged: craftools_core::autostart::packaged(),
            keep_last_results: self.config.keep_last_results,
            launcher_show_frequent: self.config.launcher_show_frequent,
            launcher_show_recent: self.config.launcher_show_recent,
            bookmarks,
            notes,
            note_edit,
            text_sync_nonce: self.settings_text_nonce,
            awake_input_nonce: self.awake_input_nonce,
            index: IndexView {
                engine_error: self.engine_error.clone(),
                entries: stats.entries,
                files: stats.files,
                dirs: stats.dirs,
                cache_bytes: stats.cache_bytes,
                scanning: stats.scanning,
                progress_scanned: stats.progress_scanned,
                progress_total: stats.progress_total,
                excluded_entries: stats.excluded_entries,
                rules,
                extra_exclusions: self.settings.extra_exclusions.clone(),
                whitelist: self.settings.whitelist.clone(),
            },
            screenshot_dir: self.settings.screenshot_dir.clone(),
            screenshot_default: craftools_core::paths::default_screenshot_dir()
                .display()
                .to_string(),
            recording_dir: self.settings.recording_dir.clone(),
            recording_default: craftools_core::paths::default_recording_dir()
                .display()
                .to_string(),
            fps: self.settings.fps,
            has_record_manager: self.record_manager.is_some(),
            video,
            video_error: self.video_editor_error.clone(),
            awake,
            packs,
            tray_click_action: self.config.tray_click_action.clone(),
            tray_click_actions: crate::hotkeys::TRAY_CLICK_ACTIONS
                .iter()
                .map(|(value, label)| TrayChoiceView {
                    value: (*value).to_string(),
                    label: (*label).to_string(),
                })
                .collect(),
            tray_menu_options: crate::hotkeys::TRAY_MENU_OPTIONAL_ACTIONS
                .iter()
                .map(|(value, menu_label, desc)| TrayMenuOptionView {
                    value: (*value).to_string(),
                    menu_label: (*menu_label).to_string(),
                    desc: (*desc).to_string(),
                    selected: self.config.tray_menu_items.iter().any(|v| v == value),
                })
                .collect(),
            hotkeys,
            find_mouse_enabled: self.config.find_mouse_enabled,
            find_mouse_ignore_fullscreen: self.config.find_mouse_ignore_fullscreen,
            drop: self.build_drop_view(),
            data_dir: craftools_core::paths::data_dir().display().to_string(),
            log_file: craftools_core::paths::logs_dir()
                .join("craftools.log")
                .display()
                .to_string(),
            update,
        };
        bridge.set_model(model);
    }

    fn build_awake_view(&self) -> AwakeView {
        let status = self.awake.status();
        let mut duration_choices = vec![DurationChoice {
            minutes: None,
            label: awake_duration_label(None),
        }];
        for opt in &self.config.awake_options {
            if opt.enabled && opt.minutes > 0 && !duration_choices.iter().any(|c| c.minutes == Some(opt.minutes)) {
                duration_choices.push(DurationChoice {
                    minutes: Some(opt.minutes),
                    label: awake_duration_label(Some(opt.minutes)),
                });
            }
        }
        if let Some(cur) = self.settings.awake_minutes.filter(|m| *m > 0) {
            if !duration_choices.iter().any(|c| c.minutes == Some(cur)) {
                duration_choices.push(DurationChoice {
                    minutes: Some(cur),
                    label: awake_duration_label(Some(cur)),
                });
            }
        }
        let options = self
            .config
            .awake_options
            .iter()
            .map(|o| AwakeOptionView {
                minutes: o.minutes,
                label: crate::hotkeys::awake_option_label(Some(o.minutes)),
                enabled: o.enabled,
            })
            .collect();
        let duration_label = match self.config.awake_minutes {
            Some(m) if m > 0 => format!("空闲 {m} 分钟后自动关闭"),
            _ => "无限期".to_string(),
        };
        AwakeView {
            mode: map_awake_mode_option(self.settings.awake_mode),
            minutes: self.settings.awake_minutes,
            duration_choices,
            options,
            status_on: status.is_on(),
            status_supported: status.supported,
            status_mode_label: status.mode.label().to_string(),
            status_duration_label: duration_label,
        }
    }

    fn build_video_view(&self) -> Option<VideoEditorView> {
        let m = self.record_manager.as_ref()?;
        let info = m.combined_info();
        let total = m.total_duration();
        let export_secs = total.max(0.0);
        let clips: Vec<VideoClipView> = m
            .clips
            .iter()
            .map(|c| VideoClipView {
                id: c.id,
                name: c
                    .path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| c.path.display().to_string()),
                path: c.path.display().to_string(),
                info_duration: c.info.duration_secs,
                source_in: c.source_in,
                source_out: c.source_out,
            })
            .collect();
        let mut filmstrips: Vec<FilmstripView> = m
            .filmstrips
            .iter()
            .map(|(path, frames)| FilmstripView {
                path: path.display().to_string(),
                frames: frames.clone(),
            })
            .collect();
        filmstrips.sort_by(|a, b| a.path.cmp(&b.path));
        Some(VideoEditorView {
            clips,
            format_gif: m.format == craftools_record::ExportFormat::Gif,
            quality: m.quality,
            gif_fps: m.gif_fps,
            include_audio: m.include_audio,
            info_width: info.width,
            info_height: info.height,
            info_duration: info.duration_secs,
            info_fps: info.fps,
            info_has_audio: info.has_audio,
            play_time: m.play_time,
            playing: m.playing,
            can_split: m.can_split_at_playhead(),
            export_secs,
            gif_too_long: export_secs > craftools_record::GIF_MAX_DURATION_SECS + 0.005,
            exporting: m.exporting,
            last_output: m.last_output.as_ref().map(|p| p.display().to_string()),
            error: m.error.clone(),
            preview: m.preview.clone(),
            filmstrips,
        })
    }

    fn build_packs_view(&self) -> Vec<PackView> {
        self.packs
            .manifest()
            .packs
            .iter()
            .map(|entry| {
                let bundled = self.packs.is_bundled(&entry.id);
                let status = match self.packs.status(&entry.id) {
                    InstallStatus::NotInstalled => PackStatusView::NotInstalled,
                    InstallStatus::Downloading { progress } => {
                        PackStatusView::Downloading { progress }
                    }
                    InstallStatus::Installed { version, size_bytes, .. } if bundled => {
                        PackStatusView::Bundled {
                            version,
                            size_label: util::format_size(size_bytes),
                        }
                    }
                    InstallStatus::Installed { version, size_bytes, .. } => {
                        PackStatusView::Installed {
                            version,
                            size_label: util::format_size(size_bytes),
                        }
                    }
                    InstallStatus::Failed { error } => PackStatusView::Failed { error },
                };
                PackView {
                    id: entry.id.clone(),
                    name: entry.name.clone(),
                    version: entry.version.clone(),
                    kind: entry.kind.clone(),
                    size_label: util::format_size(entry.size_bytes),
                    description: entry.description.clone(),
                    status,
                }
            })
            .collect()
    }
}

impl CraftoolsApp {
    fn apply_dirs_from_settings(&mut self, explicit: bool) {
        let sd = self.settings.screenshot_dir.trim().to_string();
        let rd = self.settings.recording_dir.trim().to_string();
        self.config.screenshot_dir = if sd.is_empty() { None } else { Some(sd) };
        self.config.recording_dir = if rd.is_empty() { None } else { Some(rd) };
        self.config.record_fps = self.settings.fps.clamp(15, 60);
        if self.persist_config() && explicit {
            self.set_status("设置已保存", true);
        }
    }

    fn handle_pick_folder(
        &mut self,
        target: DirTarget,
        screenshot_dir: String,
        recording_dir: String,
        fps: u32,
    ) {
        self.settings.screenshot_dir = screenshot_dir.trim().to_string();
        self.settings.recording_dir = recording_dir.trim().to_string();
        self.settings.fps = fps.clamp(15, 60);
        let default_shot = craftools_core::paths::default_screenshot_dir();
        let default_rec = craftools_core::paths::default_recording_dir();
        let start = match target {
            DirTarget::Screenshot => {
                picker_start(&self.settings.screenshot_dir, &default_shot).to_path_buf()
            }
            DirTarget::Recording => {
                picker_start(&self.settings.recording_dir, &default_rec).to_path_buf()
            }
        };
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(true);
        }
        let picked = pick_folder(&start);
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(false);
        }
        if let Some(dir) = picked {
            match target {
                DirTarget::Screenshot => self.settings.screenshot_dir = dir.display().to_string(),
                DirTarget::Recording => self.settings.recording_dir = dir.display().to_string(),
            }
            self.apply_dirs_from_settings(false);
            self.settings_text_nonce = self.settings_text_nonce.wrapping_add(1);
            self.sync_settings_buffers();
        }
    }

    fn apply_awake_mode_and_minutes(&mut self, mode: AwakeMode, minutes: Option<u32>) {
        let minutes = minutes.filter(|m| *m > 0);
        self.settings.awake_mode = if mode == AwakeMode::Off {
            AwakeMode::SystemAndDisplay
        } else {
            mode
        };
        self.settings.awake_minutes = minutes;
        if self.awake.status().is_on() && mode != AwakeMode::Off {
            self.awake.set(mode, minutes);
            self.awake_active.store(true, Ordering::Relaxed);
            self.config.awake_mode = mode.as_str().to_string();
            self.config.awake_enabled = true;
            self.config.awake_minutes = minutes;
            self.sync_awake_tray_state();
            let _ = self.persist_config();
            self.set_status(
                format!(
                    "保持唤醒已开启：{}（{}）",
                    craftools_core::i18n::translate(mode.label()),
                    craftools_core::i18n::translate(&awake_duration_label(minutes))
                ),
                true,
            );
        } else {
            self.config.awake_mode = self.settings.awake_mode.as_str().to_string();
            self.config.awake_minutes = minutes;
            self.sync_awake_tray_state();
            let _ = self.persist_config();
        }
    }

    fn start_awake_now(&mut self, mode: AwakeModeOption, minutes: Option<u32>) {
        let mode = map_awake_mode(mode);
        let minutes = minutes.filter(|m| *m > 0);
        self.settings.awake_mode = mode;
        self.settings.awake_minutes = minutes;
        self.awake.set(mode, minutes);
        self.awake_active.store(true, Ordering::Relaxed);
        self.config.awake_mode = mode.as_str().to_string();
        self.config.awake_enabled = true;
        self.config.awake_minutes = minutes;
        self.sync_awake_tray_state();
        let _ = self.persist_config();
        self.set_status(
            format!(
                "保持唤醒已开启：{}（{}）",
                craftools_core::i18n::translate(mode.label()),
                craftools_core::i18n::translate(&awake_duration_label(minutes))
            ),
            true,
        );
    }

    fn stop_awake_now(&mut self) {
        self.awake.set(AwakeMode::Off, None);
        self.awake_active.store(false, Ordering::Relaxed);
        self.config.awake_enabled = false;
        self.sync_awake_tray_state();
        let _ = self.persist_config();
        self.set_status("保持唤醒已关闭", true);
    }

    /// 处理原生设置窗口上报的用户操作命令。
    pub(crate) fn handle_settings_command(&mut self, cmd: SettingsCommand) {
        match cmd {
            SettingsCommand::SetTheme(opt) => {
                self.set_theme_preference(map_theme_pref(opt), true);
            }
            SettingsCommand::SetUiLanguage(pref) => {
                let normalized = match pref.as_str() {
                    "zh-CN" => "zh-CN",
                    "en-US" => "en-US",
                    _ => "system",
                };
                if self.config.ui_language != normalized {
                    self.config.ui_language = normalized.to_string();
                    let lang = craftools_core::i18n::Language::resolve(&self.config.ui_language);
                    craftools_core::i18n::set_current(lang);
                    winutil::refresh_app_window_titles();
                    self.launcher_dirty = true;
                    self.settings_dirty = true;
                    if self.persist_config() {
                        self.set_status("界面语言已更新", true);
                    }
                }
            }
            SettingsCommand::SetStartWithWindows(desired) => {
                // 以系统实际状态回填开关：Windows 可能拒绝（任务管理器关闭、组策略）。
                let actual = craftools_core::autostart::sync(desired);
                self.config.start_with_windows = actual;
                if self.persist_config() {
                    if actual {
                        self.set_status("已开启开机启动", true);
                    } else if desired {
                        self.set_status(
                            "Windows 未能启用开机启动，请检查“设置 > 应用 > 启动”或组策略限制",
                            false,
                        );
                    } else {
                        self.set_status("已关闭开机启动", true);
                    }
                }
            }
            SettingsCommand::SetBackgroundOpacity(value) => {
                let value = value.min(100);
                if self.config.background_opacity != value {
                    self.config.background_opacity = value;
                    self.theme_sync
                        .set_glass_tuning(value, self.config.background_blur);
                    self.launcher_dirty = true;
                    self.settings_dirty = true;
                    if self.persist_config() {
                        self.set_status(format!("背景不透明度 {value}%"), true);
                    }
                }
            }
            SettingsCommand::SetBackgroundBlur(value) => {
                let value = value.min(100);
                if self.config.background_blur != value {
                    self.config.background_blur = value;
                    self.theme_sync
                        .set_glass_tuning(self.config.background_opacity, value);
                    self.launcher_dirty = true;
                    self.settings_dirty = true;
                    if self.persist_config() {
                        let text = if value == 0 {
                            "已关闭背景模糊".to_string()
                        } else if value < 34 {
                            format!("背景模糊 {value}%（轻）")
                        } else if value < 67 {
                            format!("背景模糊 {value}%（中）")
                        } else {
                            format!("背景模糊 {value}%（强）")
                        };
                        self.set_status(text, true);
                    }
                }
            }
            SettingsCommand::SetNotificationsEnabled(enabled) => {
                self.config.notifications_enabled = enabled;
                if self.persist_config() {
                    self.set_status(
                        if enabled {
                            "已开启系统通知"
                        } else {
                            "已关闭通知模式：不再显示系统托盘通知"
                        },
                        true,
                    );
                }
            }
            SettingsCommand::SetKeepLastResults(keep) => {
                self.config.keep_last_results = keep;
                if self.persist_config() {
                    self.set_status(
                        if keep {
                            "已开启：保留上一次搜索结果"
                        } else {
                            "已关闭：每次隐藏窗口清空上一次搜索结果"
                        },
                        true,
                    );
                }
            }
            SettingsCommand::SetLauncherShowFrequent(show) => {
                self.config.launcher_show_frequent = show;
                if self.persist_config() {
                    self.launcher_dirty = true;
                    self.settings_dirty = true;
                    self.set_status(
                        if show {
                            "已开启主界面「常用」行"
                        } else {
                            "已关闭主界面「常用」行"
                        },
                        true,
                    );
                }
            }
            SettingsCommand::SetLauncherShowRecent(show) => {
                self.config.launcher_show_recent = show;
                if self.persist_config() {
                    self.launcher_dirty = true;
                    self.settings_dirty = true;
                    self.set_status(
                        if show {
                            "已开启主界面「最近」行"
                        } else {
                            "已关闭主界面「最近」行"
                        },
                        true,
                    );
                }
            }
            SettingsCommand::SetFindMouseEnabled(enabled) => {
                self.config.find_mouse_enabled = enabled;
                if self.persist_config() {
                    if let Some(control) = &self.tray_control {
                        control.reload_hotkeys(
                            self.config.hotkeys.clone(),
                            self.config.find_mouse_enabled,
                        );
                    }
                    self.set_status(
                        if enabled {
                            "已启用找鼠标"
                        } else {
                            "已关闭找鼠标功能"
                        },
                        true,
                    );
                }
            }
            SettingsCommand::SetFindMouseIgnoreFullscreen(ignore) => {
                self.config.find_mouse_ignore_fullscreen = ignore;
                if self.persist_config() {
                    self.set_status(
                        if ignore {
                            "全屏应用下不触发找鼠标"
                        } else {
                            "全屏应用下也允许触发找鼠标"
                        },
                        true,
                    );
                }
            }
            SettingsCommand::AddBookmark { name, url } => {
                let name = name.trim().to_string();
                let url = url.trim().to_string();
                if !name.is_empty() && !url.is_empty() {
                    self.config.bookmarks.push(Bookmark { name: name.clone(), url });
                    if self.persist_config() {
                        self.set_status(format!("已添加书签：{name}"), true);
                    }
                }
            }
            SettingsCommand::RemoveBookmark(index) => {
                if index < self.config.bookmarks.len() {
                    self.config.bookmarks.remove(index);
                    if self.persist_config() {
                        self.set_status("已删除书签", true);
                    }
                }
            }
            SettingsCommand::DeleteNote(id) => {
                if self.settings.note_edit_id == Some(id) {
                    self.settings.note_edit_id = None;
                    self.settings.note_edit_text.clear();
                    self.settings.note_edit_desc.clear();
                }
                self.delete_quick_note(id);
            }
            SettingsCommand::ToggleNotePin(id) => {
                self.toggle_note_pin(id);
            }
            SettingsCommand::BeginEditNote(id) => {
                if let Some(n) = self.notes.iter().find(|n| n.id == id) {
                    self.settings.note_edit_id = Some(id);
                    self.settings.note_edit_text = n.text.clone();
                    self.settings.note_edit_desc = n.description.clone();
                }
            }
            SettingsCommand::CancelNoteEdit => {
                self.settings.note_edit_id = None;
                self.settings.note_edit_text.clear();
                self.settings.note_edit_desc.clear();
            }
            SettingsCommand::SaveNote { id, text, desc } => {
                if self.update_note(id, &text, &desc) {
                    self.settings.note_edit_id = None;
                    self.settings.note_edit_text.clear();
                    self.settings.note_edit_desc.clear();
                }
            }
            SettingsCommand::ToggleRule { id, enabled } => {
                self.config.exclusion_overrides.insert(id, enabled);
                let _ = self.persist_config();
            }
            SettingsCommand::SaveRules { extra, whitelist, explicit } => {
                self.config.extra_exclusions = parse_lines(&extra);
                self.config.whitelist = parse_lines(&whitelist);
                self.settings.extra_exclusions = self.config.extra_exclusions.join("\n");
                self.settings.whitelist = self.config.whitelist.join("\n");
                if self.persist_config() && explicit {
                    self.set_status("设置已保存", true);
                }
            }
            SettingsCommand::RebuildIndex => self.rebuild_index(),
            SettingsCommand::SaveDirs { screenshot_dir, recording_dir, fps, explicit } => {
                self.settings.screenshot_dir = screenshot_dir.trim().to_string();
                self.settings.recording_dir = recording_dir.trim().to_string();
                self.settings.fps = fps.clamp(15, 60);
                self.apply_dirs_from_settings(explicit);
            }
            SettingsCommand::PickFolder { target, screenshot_dir, recording_dir, fps } => {
                self.handle_pick_folder(target, screenshot_dir, recording_dir, fps);
            }
            SettingsCommand::TabChanged(tab) => {
                self.settings_tab = SettingsTab::from_ui(tab);
            }
            SettingsCommand::VideoPick { append } => {
                self.pick_and_load_videos(append);
            }
            SettingsCommand::VideoPlayToggle => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.playing = !m.playing;
                    if m.playing {
                        let dur = m.total_duration().max(0.1);
                        if m.play_time >= dur - 0.02 {
                            m.play_time = 0.0;
                        }
                        let t = m.play_time;
                        m.request_preview_at(t);
                    }
                }
            }
            SettingsCommand::VideoSplit => {
                let mut msg: Option<(String, bool)> = None;
                if let Some(m) = self.record_manager.as_mut() {
                    if m.split_at_playhead() {
                        let count = m.clips.len();
                        let t = m.play_time;
                        m.request_preview_at(t);
                        msg = Some((format!("已在播放指针处剪断为 {count} 个片段"), true));
                    }
                }
                if let Some((text, ok)) = msg {
                    self.set_status(text, ok);
                }
            }
            SettingsCommand::VideoScrub { time } => {
                if let Some(m) = self.record_manager.as_mut() {
                    let dur = m.total_duration().max(0.1);
                    let t = time.clamp(0.0, dur);
                    m.play_time = t;
                    m.request_preview_at(t);
                }
            }
            SettingsCommand::VideoSetTrim { clip_id, source_in, source_out } => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.apply_trim(clip_id, source_in, source_out);
                }
            }
            SettingsCommand::VideoMoveClip { clip_id, index } => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.move_clip(clip_id, index);
                }
            }
            SettingsCommand::VideoSetFormat { gif } => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.format = if gif {
                        craftools_record::ExportFormat::Gif
                    } else {
                        craftools_record::ExportFormat::Mp4
                    };
                }
            }
            SettingsCommand::VideoSetQuality(q) => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.quality = q.clamp(1, 100);
                }
            }
            SettingsCommand::VideoSetGifFps(fps) => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.gif_fps = fps.clamp(5, 30);
                }
            }
            SettingsCommand::VideoSetIncludeAudio(include) => {
                if let Some(m) = self.record_manager.as_mut() {
                    m.include_audio = include;
                }
            }
            SettingsCommand::VideoExport => self.start_record_export(),
            SettingsCommand::VideoOpen(target) => {
                let path = self
                    .record_manager
                    .as_ref()
                    .and_then(|m| match target {
                        VideoPathTarget::Primary => m.clips.first().map(|c| c.path.clone()),
                        VideoPathTarget::LastOutput => m.last_output.clone(),
                    });
                if let Some(path) = path {
                    match winutil::shell_open(&path) {
                        Ok(()) => self.set_status(format!("已打开: {}", path.display()), true),
                        Err(e) => self.set_status(format!("打开失败: {e:#}"), false),
                    }
                }
            }
            SettingsCommand::VideoReveal(target) => {
                let path = self
                    .record_manager
                    .as_ref()
                    .and_then(|m| match target {
                        VideoPathTarget::Primary => m.clips.first().map(|c| c.path.clone()),
                        VideoPathTarget::LastOutput => m.last_output.clone(),
                    });
                if let Some(path) = path {
                    match winutil::reveal_in_explorer(&path) {
                        Ok(()) => self.set_status(format!("已定位: {}", path.display()), true),
                        Err(e) => self.set_status(format!("定位失败: {e:#}"), false),
                    }
                }
            }
            SettingsCommand::AwakeSetMode(mode) => {
                let m = map_awake_mode(mode);
                let mins = self.settings.awake_minutes;
                self.apply_awake_mode_and_minutes(m, mins);
            }
            SettingsCommand::AwakeSetMinutes(minutes) => {
                let mode = self.settings.awake_mode;
                self.apply_awake_mode_and_minutes(mode, minutes);
            }
            SettingsCommand::AwakeStart { mode, minutes } => self.start_awake_now(mode, minutes),
            SettingsCommand::AwakeStop => self.stop_awake_now(),
            SettingsCommand::AwakeToggleOption { index, enabled } => {
                let mut msg: Option<String> = None;
                if let Some(opt) = self.config.awake_options.get_mut(index) {
                    opt.enabled = enabled;
                    let raw_duration = crate::hotkeys::awake_option_label(Some(opt.minutes));
                    let duration = craftools_core::i18n::translate(&raw_duration).into_owned();
                    msg = Some(if enabled {
                        format!("已启用托盘唤醒选项：{duration}")
                    } else {
                        format!("已停用托盘唤醒选项：{duration}")
                    });
                }
                if let Some(text) = msg {
                    self.sync_awake_tray_state();
                    let _ = self.persist_config();
                    self.set_status(text, true);
                }
            }
            SettingsCommand::AwakeRemoveOption(index) => {
                if index < self.config.awake_options.len() {
                    let removed = self.config.awake_options.remove(index);
                    self.sync_awake_tray_state();
                    let _ = self.persist_config();
                    self.set_status(
                        format!(
                            "已删除托盘唤醒选项：{}",
                            craftools_core::i18n::translate(&crate::hotkeys::awake_option_label(Some(removed.minutes)))
                        ),
                        true,
                    );
                }
            }
            SettingsCommand::AwakeAddOption { days, hours, mins } => {
                match parse_awake_duration_input(&days, &hours, &mins) {
                    Ok(minutes) => {
                        if let Some(existing) = self
                            .config
                            .awake_options
                            .iter_mut()
                            .find(|o| o.minutes == minutes)
                        {
                            existing.enabled = true;
                            self.set_status(
                                format!(
                                    "选项已存在，已启用：{}",
                                    craftools_core::i18n::translate(&crate::hotkeys::awake_option_label(Some(minutes)))
                                ),
                                true,
                            );
                        } else {
                            self.config.awake_options.push(craftools_core::config::AwakeOption {
                                minutes,
                                enabled: true,
                            });
                            self.config.awake_options.sort_by_key(|o| o.minutes);
                            self.set_status(
                                format!(
                                    "已新增托盘唤醒选项：{}",
                                    craftools_core::i18n::translate(&crate::hotkeys::awake_option_label(Some(minutes)))
                                ),
                                true,
                            );
                        }
                        self.settings.awake_new_days.clear();
                        self.settings.awake_new_hours.clear();
                        self.settings.awake_new_mins.clear();
                        self.awake_input_nonce = self.awake_input_nonce.wrapping_add(1);
                        self.sync_awake_tray_state();
                        let _ = self.persist_config();
                    }
                    Err(e) => self.set_status(e.to_string(), false),
                }
            }
            SettingsCommand::PackInstall(id) => match self.packs.install_async(&id) {
                Ok(()) => self.set_status(format!("开始安装组件包: {id}"), true),
                Err(e) => self.set_status(format!("安装组件包失败: {e:#}"), false),
            },
            SettingsCommand::PackUninstall(id) => match self.packs.uninstall(&id) {
                Ok(()) => self.set_status(format!("已卸载组件包: {id}"), true),
                Err(e) => self.set_status(format!("卸载组件包失败: {e:#}"), false),
            },
            SettingsCommand::PackImport { id, path } => {
                match self.packs.install_from_file(&id, std::path::Path::new(&path)) {
                    Ok(_) => self.set_status(format!("已从本地导入组件包: {id}"), true),
                    Err(e) => self.set_status(format!("本地导入失败: {e:#}"), false),
                }
            }
            SettingsCommand::SetTrayClick(value) => {
                if value != self.config.tray_click_action {
                    self.config.tray_click_action = value.clone();
                    if self.persist_config() {
                        let label = crate::hotkeys::TRAY_CLICK_ACTIONS
                            .iter()
                            .find(|(v, _)| *v == value)
                            .map(|(_, l)| *l)
                            .unwrap_or(value.as_str());
                        let label = craftools_core::i18n::translate(label);
                        self.set_status(format!("托盘左键单击已设为：{label}"), true);
                    }
                }
            }
            SettingsCommand::SetTrayMenuItem { value, enabled } => {
                let desc = crate::hotkeys::TRAY_MENU_OPTIONAL_ACTIONS
                    .iter()
                    .find(|(v, _, _)| *v == value)
                    .map(|(_, _, d)| *d)
                    .unwrap_or(value.as_str());
                if enabled {
                    if !self.config.tray_menu_items.contains(&value) {
                        self.config.tray_menu_items.push(value.clone());
                    }
                } else {
                    self.config.tray_menu_items.retain(|v| *v != value);
                }
                if self.persist_config() {
                    self.sync_awake_tray_state();
                    let desc = craftools_core::i18n::translate(desc);
                    let text = if enabled {
                        format!("已添加托盘右键菜单项：{desc}")
                    } else {
                        format!("已移除托盘右键菜单项：{desc}")
                    };
                    self.set_status(text, true);
                }
            }
            SettingsCommand::HotkeyStartRecord(action) => {
                if let Some(id) = craftools_core::hotkeys::HOTKEY_ACTIONS
                    .iter()
                    .copied()
                    .find(|id| *id == action)
                {
                    self.hotkey_capture = Some(id);
                }
            }
            SettingsCommand::HotkeyCancelRecord => {
                self.hotkey_capture = None;
                self.set_status("已取消快捷键录制", true);
            }
            SettingsCommand::HotkeyClear(action) => {
                if let Some(id) = craftools_core::hotkeys::HOTKEY_ACTIONS
                    .iter()
                    .copied()
                    .find(|id| *id == action)
                {
                    if !craftools_core::hotkeys::HotkeyConfig::can_clear(id) {
                        self.set_status("找鼠标不能取消快捷键，可在上方关闭功能", false);
                    } else {
                        self.set_hotkey(id, String::new());
                    }
                }
            }
            SettingsCommand::HotkeyResetDefault(action) => {
                if let Some(id) = craftools_core::hotkeys::HOTKEY_ACTIONS
                    .iter()
                    .copied()
                    .find(|id| *id == action)
                {
                    let val = craftools_core::hotkeys::HotkeyConfig::default_binding(id);
                    self.set_hotkey(id, val);
                }
            }
            SettingsCommand::HotkeyCapture { vk, ctrl, shift, alt } => {
                if let Some(action) = self.hotkey_capture {
                    if let Some(binding) = hotkey_from_vk(ctrl, alt, shift, vk) {
                        self.hotkey_capture = None;
                        self.set_hotkey(action, binding);
                    }
                }
            }
            SettingsCommand::HotkeyTapGesture { binding } => {
                if let Some(action) = self.hotkey_capture {
                    if action == "find_mouse" {
                        self.hotkey_capture = None;
                        self.set_hotkey(action, binding);
                    }
                }
            }
            SettingsCommand::CheckUpdate => self.start_update_check(),
            SettingsCommand::DownloadUpdate => {
                if let UpdateUi::Available(info) = &self.settings.update {
                    let info = info.clone();
                    self.settings.update = UpdateUi::Downloading;
                    let em = self.emitter.clone();
                    std::thread::spawn(move || {
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || -> anyhow::Result<()> {
                                let staged = craftools_core::updater::download_and_stage(
                                    env!("CARGO_PKG_VERSION"),
                                    &info,
                                )?;
                                craftools_core::updater::apply_update_and_restart(&staged)?;
                                Ok(())
                            },
                        ));
                        let out = match res {
                            Ok(Ok(())) => Ok(()),
                            Ok(Err(e)) => Err(format!("{e:#}")),
                            Err(_) => Err("更新线程异常终止".to_string()),
                        };
                        em.send(crate::hotkeys::AppEvent::UpdateDone(out));
                    });
                }
            }
            SettingsCommand::DropSetEnabled(v) => self.drop_set_enabled(v),
            SettingsCommand::DropSave { device_name, port, receive_dir, pin } => {
                self.drop_save_fields(device_name, port, receive_dir, pin);
            }
            SettingsCommand::DropPickReceiveDir { device_name, port, receive_dir, pin } => {
                self.drop_pick_receive_dir(device_name, port, receive_dir, pin);
            }
            SettingsCommand::DropSetRequireConfirm(v) => self.drop_set_require_confirm(v),
            SettingsCommand::DropSetEncryption(v) => self.drop_set_encryption(v),
            SettingsCommand::DropRefreshDevices => self.drop_refresh_devices(),
            SettingsCommand::DropPickAndSend { fingerprint } => self.drop_pick_and_send(fingerprint),
            SettingsCommand::DropAcceptIncoming { session_id } => self.drop_accept_incoming(session_id),
            SettingsCommand::DropRejectIncoming { session_id } => self.drop_reject_incoming(session_id),
            SettingsCommand::DropCancelTransfer { session_id } => self.drop_cancel_transfer(session_id),
            SettingsCommand::DropDismissTransfer => self.drop_dismiss_transfer_dialog(),
            SettingsCommand::DropSubmitSendPin { pin } => self.drop_submit_send_pin(pin),
            SettingsCommand::DropCancelSendPin => self.drop_cancel_send_pin(),
            SettingsCommand::DropRevealLastIncoming => self.drop_reveal_last_incoming(),
            SettingsCommand::DropCopyLastIncomingText => self.drop_copy_last_incoming_text(),
            SettingsCommand::OpenUrl(url) => {
                if let Err(e) = winutil::open_url(&url) {
                    self.set_status(format!("打开链接失败: {e:#}"), false);
                }
            }
            SettingsCommand::RevealAboutPath(target) => {
                let (path, is_dir) = match target {
                    craftools_ui::settings::AboutPath::DataDir => (craftools_core::paths::data_dir(), true),
                    craftools_ui::settings::AboutPath::LogFile => (
                        craftools_core::paths::logs_dir().join("craftools.log"),
                        false,
                    ),
                };
                let res = if is_dir || !path.is_file() {
                    // 目录直接打开；日志文件尚未生成时退而打开日志目录，避免资源管理器报找不到文件。
                    let dir = if is_dir { path.clone() } else { path.parent().map(|p| p.to_path_buf()).unwrap_or(path.clone()) };
                    winutil::shell_open(&dir)
                } else {
                    winutil::reveal_in_explorer(&path)
                };
                match res {
                    Ok(()) => self.set_status(format!("已打开: {}", path.display()), true),
                    Err(e) => self.set_status(format!("打开失败: {e:#}"), false),
                }
            }
            SettingsCommand::BackToLauncher => self.go_launcher(),
            SettingsCommand::RequestHide => {
                if winutil::preview_window_is_foreground() {
                    winutil::focus_main_window();
                } else {
                    self.hide_window();
                }
            }
        }
        self.settings_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_start_falls_back_to_default_only_when_configured_path_is_blank() {
        let default = std::path::Path::new("D:\\default");
        assert_eq!(picker_start("", default), default);
        assert_eq!(picker_start("   ", default), default);
        let custom = std::path::Path::new("E:\\shots");
        assert_eq!(picker_start("E:\\shots", default), custom);
    }

    #[test]
    fn awake_option_input_parses_days_hours_and_minutes_into_total_minutes() {
        assert_eq!(parse_awake_duration_input("1", "1", "30"), Ok(1440 + 60 + 30));
        assert_eq!(parse_awake_duration_input("", "", "5"), Ok(5));
        assert!(parse_awake_duration_input("", "", "").is_err());
        assert!(parse_awake_duration_input("-1", "", "").is_err());
        assert!(parse_awake_duration_input("", "", "abc").is_err());
        assert!(parse_awake_duration_input("99999", "", "").is_err());
    }

    #[test]
    fn ctrl_hotkey_capture_does_not_add_win_modifier() {
        // Ctrl+Alt+F10 只应产生 Ctrl+Alt，与 core format_binding 同口径。
        let binding = hotkey_from_vk(true, true, false, 0x79).expect("F10 可映射");
        let mods = craftools_core::hotkeys::parse(&binding).map(|(m, _)| m);
        assert_eq!(mods, Some(craftools_core::hotkeys::MOD_CONTROL | craftools_core::hotkeys::MOD_ALT));
        assert!(hotkey_from_vk(false, false, false, 0x1B).is_none(), "Esc 不可绑定");
    }

    #[test]
    fn alt_function_key_is_recorded_as_alt_combo_binding() {
        // Alt+F1 的按键经 WM_SYSKEYDOWN 进入录制，应规范化为 Alt+F1 并可被热键解析。
        let binding = hotkey_from_vk(false, true, false, 0x70).expect("Alt+F1 可映射");
        assert_eq!(binding, "Alt+F1");
        assert_eq!(craftools_core::hotkeys::HotkeyConfig::normalize(&binding).as_deref(), Some("Alt+F1"));
    }
}
