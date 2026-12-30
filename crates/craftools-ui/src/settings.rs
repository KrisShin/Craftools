//! 原生设置窗口（含视频编辑页）：左侧页签导航 + 右侧分组卡片，承载外观、启动器与书签、
//! 搜索索引、截图与录屏、视频编辑、LocalSend、保持唤醒、组件包、快捷键、关于与更新十个页面。
//!
//! 设计取舍：
//! - 与启动器相同，窗口运行在独立 UI 线程，通过 [`SettingsBridge`] 接收只读模型快照并上报
//!   [`SettingsCommand`]；配置持久化、索引重建、组件包安装、系统目录/文件对话框、后台导出与
//!   录屏抽帧全部留在应用线程，避免把业务状态搬进 UI crate。
//! - 可编辑文本（目录、排除规则、书签输入、笔记编辑、新唤醒时长、导入路径）由原生 `TextEditor`
//!   本地持有，只在动作发生时把最终文本随命令上报（保存、失焦保存、添加、导出参数等），
//!   不再逐键回传或等待快照回显，从根本上避免双向编辑回显覆盖光标的问题；只有应用侧
//!   主动重置缓冲（重新打开设置、目录选择结果、成功添加唤醒选项、进入/退出笔记编辑）时
//!   才通过 nonce 让编辑器重新装载快照文本。
//! - 视频时间轴保留裁剪/换序/拖动定位全部手势：拖拽状态与几何换算在 UI 侧完成，每帧把
//!   目标裁剪范围、重排位置或播放时间作为命令上报，应用线程只更新片段并异步抽帧；预览帧与
//!   缩略图以带 id 的 `BgraImage` 快照经模型下发，由 `ImageCache` 按 id 缓存 D2D 位图。
//! - 下拉选择改为流式胶囊（唤醒时长、导入组件包），避免额外弹出层与裁剪坐标问题；文本/图标
//!   颜色与交互态沿用统一图标槽位和玻璃材质。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::time::Duration;

use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT;

use crate::color::Color;
use crate::editor::{EditorOptions, TextEditor};
use crate::gallery::draw_wallpaper_bitmap;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{IconCache, IconSlot};
use crate::image::{BgraImage, ImageCache, ImageUv};
use crate::input::{CursorKind, FrameInput, InputEvent};
use crate::material::{Material, MaterialSpec, ShadowSpec};
use crate::palette::Palette;
use crate::theme_sync::{ThemeSnapshot, ThemeSync};
use crate::tokens;
use crate::ui::{Rect, TextAlign, Ui, UiState, WidgetId};
use crate::widgets::{flow_layout, BadgeTone, ButtonStyle};
use crate::window::{WindowHandler, WindowHost, WindowOptions};

const NORMAL: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(400);
const SEMI: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(600);

/// 原生设置窗口标题；应用 `winutil` 以该标题查找窗口用于前台判定与主窗口定位。
pub const SETTINGS_WINDOW_TITLE: &str = "Craftools · 设置";
pub const DEFAULT_WIDTH: f32 = 980.0;
pub const DEFAULT_HEIGHT: f32 = 680.0;
pub const MIN_WIDTH: f32 = 760.0;
pub const MIN_HEIGHT: f32 = 520.0;
pub const PAD: f32 = 12.0;
pub const TOP_BAR_H: f32 = 44.0;
pub const NAV_W: f32 = 204.0;
pub const FOOTER_H: f32 = 24.0;
pub const DRAG_BAND: f32 = 50.0;
pub const DRAG_EXCLUDE_RIGHT: f32 = 84.0;
const CARD_RADIUS: f32 = 16.0;
const CARD_PAD: f32 = 16.0;
const GAP: f32 = 12.0;
const EDITOR_H: f32 = 34.0;
const BUTTON_H: f32 = 30.0;
const FILMSTRIP_HEIGHT: f32 = 58.0;
const REORDER_BAND_HEIGHT: f32 = 16.0;
const MIN_SEGMENT_SECS: f32 = 0.05;
const VK_ESCAPE: u32 = 0x1B;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const GIF_MAX_DURATION_SECS: f32 = 30.0;
const GIF_MAX_DIMENSION: u32 = 1280;
const TAG_YELLOW: Color = Color::from_rgb(250, 204, 72);
const TAG_GREEN: Color = Color::from_rgb(74, 222, 128);
const PLAYHEAD_COLOR: Color = Color::from_rgb(255, 214, 102);

/// 设置左侧导航页签。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    Appearance,
    #[default]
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
    pub const ALL: [Self; 10] = [
        Self::Appearance,
        Self::Launcher,
        Self::Index,
        Self::Capture,
        Self::VideoEditor,
        Self::Drop,
        Self::Awake,
        Self::Packs,
        Self::Shortcuts,
        Self::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::Launcher => "启动器与书签",
            Self::Index => "搜索索引",
            Self::Capture => "截图与录屏",
            Self::VideoEditor => "视频编辑",
            Self::Drop => "LocalSend",
            Self::Awake => "保持唤醒",
            Self::Packs => "组件包",
            Self::Shortcuts => "快捷键",
            Self::About => "关于与更新",
        }
    }

    pub fn icon_slot(self) -> IconSlot {
        match self {
            Self::Appearance => IconSlot::SettingsNavAppearance,
            Self::Launcher => IconSlot::SettingsNavLauncher,
            Self::Index => IconSlot::SettingsNavIndex,
            Self::Capture => IconSlot::SettingsNavCapture,
            Self::VideoEditor => IconSlot::SettingsNavVideo,
            Self::Drop => IconSlot::SettingsNavDrop,
            Self::Awake => IconSlot::SettingsNavAwake,
            Self::Packs => IconSlot::SettingsNavPacks,
            Self::Shortcuts => IconSlot::SettingsNavShortcuts,
            Self::About => IconSlot::SettingsNavAbout,
        }
    }
}

/// 外观页主题偏好选项（与应用 `ThemePreference` 一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeOption {
    System,
    Dark,
    Light,
}

impl ThemeOption {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    pub fn icon_slot(self) -> IconSlot {
        match self {
            Self::System => IconSlot::SettingsThemeSystem,
            Self::Dark => IconSlot::SettingsThemeDark,
            Self::Light => IconSlot::SettingsThemeLight,
        }
    }
}

/// 保持唤醒模式选项（设置页不直接选 Off，关闭由停止按钮触发）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwakeModeOption {
    System,
    SystemAndDisplay,
}

impl AwakeModeOption {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "仅保持系统唤醒（屏幕可关闭）",
            Self::SystemAndDisplay => "保持系统与屏幕唤醒",
        }
    }
}

/// 目录选择目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirTarget {
    Screenshot,
    Recording,
}

/// 视频编辑器打开/定位的目标文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoPathTarget {
    Primary,
    LastOutput,
}

/// 「关于」页可直达的本机路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AboutPath {
    DataDir,
    LogFile,
}

/// 组件包状态视图。
#[derive(Clone, Debug, PartialEq)]
pub enum PackStatusView {
    NotInstalled,
    Downloading { progress: f32 },
    Installed { version: String, size_label: String },
    /// 随 MSIX 安装包内置的只读组件包：不提供卸载/重新安装。
    Bundled { version: String, size_label: String },
    Failed { error: String },
}

/// 手动更新状态视图。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateView {
    #[default]
    Idle,
    Checking,
    UpToDate(String),
    Available { latest: String, notes: String },
    Failed(String),
    Downloading,
    Applied,
    ApplyFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkView {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsNoteView {
    pub id: u64,
    pub summary: String,
    pub detail: String,
    pub pinned: bool,
    pub has_desc: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteEditView {
    pub id: u64,
    pub text: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleView {
    pub id: String,
    pub pattern: String,
    pub kind_label: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default)]
pub struct IndexView {
    pub engine_error: Option<String>,
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub cache_bytes: u64,
    pub scanning: bool,
    pub progress_scanned: u64,
    pub progress_total: u64,
    pub excluded_entries: u64,
    pub rules: Vec<RuleView>,
    pub extra_exclusions: String,
    pub whitelist: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoClipView {
    pub id: u64,
    pub name: String,
    pub path: String,
    pub info_duration: f32,
    pub source_in: f32,
    pub source_out: f32,
}

impl VideoClipView {
    pub fn effective_duration(&self) -> f32 {
        (self.source_out - self.source_in).max(0.0)
    }
}

#[derive(Clone, Debug)]
pub struct FilmstripView {
    pub path: String,
    pub frames: Vec<BgraImage>,
}

#[derive(Clone, Debug)]
pub struct VideoEditorView {
    pub clips: Vec<VideoClipView>,
    pub format_gif: bool,
    pub quality: u8,
    pub gif_fps: u32,
    pub include_audio: bool,
    pub info_width: u32,
    pub info_height: u32,
    pub info_duration: f32,
    pub info_fps: f32,
    pub info_has_audio: bool,
    pub play_time: f32,
    pub playing: bool,
    pub can_split: bool,
    pub export_secs: f32,
    pub gif_too_long: bool,
    pub exporting: bool,
    pub last_output: Option<String>,
    pub error: Option<String>,
    pub preview: Option<BgraImage>,
    pub filmstrips: Vec<FilmstripView>,
}

impl VideoEditorView {
    pub fn total_duration(&self) -> f32 {
        self.clips.iter().map(VideoClipView::effective_duration).sum()
    }

    pub fn clip_count(&self) -> usize {
        self.clips.len()
    }

    pub fn primary_name(&self) -> String {
        self.clips.first().map(|c| c.name.clone()).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwakeOptionView {
    pub minutes: u32,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationChoice {
    pub minutes: Option<u32>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwakeView {
    pub mode: AwakeModeOption,
    pub minutes: Option<u32>,
    pub duration_choices: Vec<DurationChoice>,
    pub options: Vec<AwakeOptionView>,
    pub status_on: bool,
    pub status_supported: bool,
    pub status_mode_label: String,
    pub status_duration_label: String,
}

impl Default for AwakeView {
    fn default() -> Self {
        Self {
            mode: AwakeModeOption::SystemAndDisplay,
            minutes: None,
            duration_choices: Vec::new(),
            options: Vec::new(),
            status_on: false,
            status_supported: true,
            status_mode_label: String::new(),
            status_duration_label: String::new(),
        }
    }
}

/// 互传状态语义色调（UI 映射到对应 BadgeTone）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropStatusTone {
    Stopped,
    Starting,
    Active,
    Warning,
    Error,
}

/// 附近设备视图项（设备别名与详情全部按纯文本展示并截断）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropDeviceView {
    pub fingerprint: String,
    pub alias: String,
    pub detail: String,
    pub meta: String,
}

/// 传输进度视图项（按 session 聚合后的展示值）。
#[derive(Clone, Debug, PartialEq)]
pub struct DropProgressView {
    pub session_id: String,
    pub title: String,
    pub detail: String,
    pub fraction: f32,
}

/// 接收确认对话框中的文件项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropFileView {
    pub name: String,
    pub size_label: String,
    pub kind: String,
}

/// 接收请求确认视图：整单接受或拒绝，不提供逐文件勾选。
#[derive(Clone, Debug, PartialEq)]
pub struct DropIncomingView {
    pub session_id: String,
    pub sender_alias: String,
    pub sender_detail: String,
    pub files: Vec<DropFileView>,
    pub total_files: usize,
    pub total_size: String,
    pub pin_required: bool,
    pub remaining_secs: u32,
    /// LocalSend 内联文字消息的文本预览（原始 UTF-8，已按展示上限截断）。
    pub text_preview: Option<String>,
    /// 是否为内联文字消息（单文件 text/plain + preview），而非普通文件传输。
    pub is_text_message: bool,
}

/// 发送失败（401）后的 PIN 补输提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropPinPromptView {
    pub device_alias: String,
    pub files_label: String,
    pub error: String,
}

/// 最近一次发送/接收结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropResultView {
    pub ok: bool,
    pub text: String,
    pub can_reveal: bool,
    /// 收到的文字消息/文本文件开头内容，用于结果卡片直接预览与复制。
    pub text_preview: Option<String>,
}

/// 独立传输进度对话框：接收/发送期间展示进度，完成后保留结果直到用户关闭。
#[derive(Clone, Debug, PartialEq)]
pub struct DropTransferView {
    pub session_id: String,
    pub incoming: bool,
    pub peer_alias: String,
    pub items: Vec<DropProgressView>,
    pub result: Option<DropResultView>,
}

/// 设置页「LocalSend」分组的完整只读视图。
#[derive(Clone, Debug, PartialEq)]
pub struct DropView {
    pub enabled: bool,
    pub starting: bool,
    pub running: bool,
    pub refreshing: bool,
    pub status_text: String,
    pub status_tone: DropStatusTone,
    pub fingerprint: String,
    pub device_name: String,
    pub device_name_placeholder: String,
    pub port: String,
    pub receive_dir: String,
    pub receive_dir_placeholder: String,
    pub require_confirm: bool,
    pub pin: String,
    pub encryption: bool,
    pub devices: Vec<DropDeviceView>,
    pub incoming: Option<DropIncomingView>,
    pub transfer: Option<DropTransferView>,
    pub outgoing: Vec<DropProgressView>,
    pub incoming_progress: Vec<DropProgressView>,
    pub pin_prompt: Option<DropPinPromptView>,
    pub last_outgoing: Option<DropResultView>,
    pub last_incoming: Option<DropResultView>,
}

impl Default for DropView {
    fn default() -> Self {
        Self {
            enabled: false,
            starting: false,
            running: false,
            refreshing: false,
            status_text: "已停止".to_string(),
            status_tone: DropStatusTone::Stopped,
            fingerprint: String::new(),
            device_name: String::new(),
            device_name_placeholder: "Craftools".to_string(),
            port: "53317".to_string(),
            receive_dir: String::new(),
            receive_dir_placeholder: String::new(),
            require_confirm: true,
            pin: String::new(),
            encryption: true,
            devices: Vec::new(),
            incoming: None,
            transfer: None,
            outgoing: Vec::new(),
            incoming_progress: Vec::new(),
            pin_prompt: None,
            last_outgoing: None,
            last_incoming: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PackView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub size_label: String,
    pub description: String,
    pub status: PackStatusView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayChoiceView {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuOptionView {
    pub value: String,
    pub menu_label: String,
    pub desc: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyRowView {
    pub action: String,
    pub label: String,
    pub binding: String,
    pub recording: bool,
    /// 是否允许清除绑定（找鼠标只能通过功能开关关闭，不允许清除快捷键）。
    pub can_clear: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsStatus {
    pub text: String,
    pub ok: bool,
}

/// 应用线程下发给原生设置窗口的完整只读视图快照。
#[derive(Clone, Debug)]
pub struct SettingsModel {
    pub version: String,
    pub tab: SettingsTab,
    /// 应用主动要求切换页签时递增；UI 仅在 nonce 变化时覆盖本地页签。
    pub tab_nonce: u64,
    pub status: Option<SettingsStatus>,
    // 外观
    pub theme_pref: ThemeOption,
    pub system_light: bool,
    pub resolved_theme_light: bool,
    /// 界面语言偏好：`system` / `zh-CN` / `en-US`。
    pub ui_language: String,
    pub ui_language_choices: Vec<TrayChoiceView>,
    /// 是否启用系统托盘通知；关闭后所有操作仅保留应用内状态/结果提示。
    pub notifications_enabled: bool,
    /// 背景不透明度偏好（0–100，默认 50 保持当前低不透明度着色玻璃）。
    pub background_opacity: u8,
    /// 背景模糊强度偏好（0–100，0 关闭，1–100 逐级增强实时背景模糊）。
    pub background_blur: u8,
    // 启动器与书签
    pub start_with_windows: bool,
    pub packaged: bool,
    pub keep_last_results: bool,
    /// 启动器空查询主界面是否显示「常用」快捷行（设置开关，独立于「最近」）。
    pub launcher_show_frequent: bool,
    /// 启动器空查询主界面是否显示「最近」快捷行（设置开关，独立于「常用」）。
    pub launcher_show_recent: bool,
    pub bookmarks: Vec<BookmarkView>,
    pub notes: Vec<SettingsNoteView>,
    pub note_edit: Option<NoteEditView>,
    /// 文本缓冲被应用侧重置（打开设置/目录选择结果等）时递增。
    pub text_sync_nonce: u64,
    /// 成功新增托盘唤醒选项后递增，通知 UI 清空天/时/分输入。
    pub awake_input_nonce: u64,
    // 索引
    pub index: IndexView,
    // 截图与录屏
    pub screenshot_dir: String,
    pub screenshot_default: String,
    pub recording_dir: String,
    pub recording_default: String,
    pub fps: u32,
    pub has_record_manager: bool,
    // 视频编辑
    pub video: Option<VideoEditorView>,
    pub video_error: Option<String>,
    // 保持唤醒
    pub awake: AwakeView,
    // 组件包
    pub packs: Vec<PackView>,
    // 快捷键
    pub tray_click_action: String,
    pub tray_click_actions: Vec<TrayChoiceView>,
    pub tray_menu_options: Vec<TrayMenuOptionView>,
    pub hotkeys: Vec<HotkeyRowView>,
    /// 是否启用「找鼠标」功能。
    pub find_mouse_enabled: bool,
    /// 前台全屏应用下是否不触发找鼠标。
    pub find_mouse_ignore_fullscreen: bool,
    // LocalSend
    pub drop: DropView,
    // 关于与更新
    pub data_dir: String,
    pub log_file: String,
    pub update: UpdateView,
}

impl Default for SettingsModel {
    fn default() -> Self {
        Self {
            version: String::new(),
            tab: SettingsTab::default(),
            tab_nonce: 0,
            status: None,
            theme_pref: ThemeOption::Dark,
            system_light: false,
            resolved_theme_light: false,
            ui_language: "system".to_string(),
            ui_language_choices: Vec::new(),
            notifications_enabled: true,
            background_opacity: 50,
            background_blur: 60,
            start_with_windows: false,
            packaged: false,
            keep_last_results: false,
            launcher_show_frequent: true,
            launcher_show_recent: true,
            bookmarks: Vec::new(),
            notes: Vec::new(),
            note_edit: None,
            text_sync_nonce: 0,
            awake_input_nonce: 0,
            index: IndexView::default(),
            screenshot_dir: String::new(),
            screenshot_default: String::new(),
            recording_dir: String::new(),
            recording_default: String::new(),
            fps: 30,
            has_record_manager: false,
            video: None,
            video_error: None,
            awake: AwakeView::default(),
            packs: Vec::new(),
            tray_click_action: String::new(),
            tray_click_actions: Vec::new(),
            tray_menu_options: Vec::new(),
            hotkeys: Vec::new(),
            find_mouse_enabled: true,
            find_mouse_ignore_fullscreen: true,
            drop: DropView::default(),
            data_dir: String::new(),
            log_file: String::new(),
            update: UpdateView::Idle,
        }
    }
}

/// 原生设置窗口上报给应用线程的用户操作命令。
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsCommand {
    SetTheme(ThemeOption),
    SetUiLanguage(String),
    SetStartWithWindows(bool),
    SetKeepLastResults(bool),
    SetLauncherShowFrequent(bool),
    SetLauncherShowRecent(bool),
    SetNotificationsEnabled(bool),
    SetFindMouseEnabled(bool),
    SetFindMouseIgnoreFullscreen(bool),
    SetBackgroundOpacity(u8),
    SetBackgroundBlur(u8),
    AddBookmark { name: String, url: String },
    RemoveBookmark(usize),
    DeleteNote(u64),
    ToggleNotePin(u64),
    BeginEditNote(u64),
    CancelNoteEdit,
    SaveNote { id: u64, text: String, desc: String },
    ToggleRule { id: String, enabled: bool },
    SaveRules { extra: String, whitelist: String, explicit: bool },
    RebuildIndex,
    SaveDirs { screenshot_dir: String, recording_dir: String, fps: u32, explicit: bool },
    PickFolder {
        target: DirTarget,
        screenshot_dir: String,
        recording_dir: String,
        fps: u32,
    },
    TabChanged(SettingsTab),
    VideoPick { append: bool },
    VideoPlayToggle,
    VideoSplit,
    VideoScrub { time: f32 },
    VideoSetTrim { clip_id: u64, source_in: f32, source_out: f32 },
    VideoMoveClip { clip_id: u64, index: usize },
    VideoSetFormat { gif: bool },
    VideoSetQuality(u8),
    VideoSetGifFps(u32),
    VideoSetIncludeAudio(bool),
    VideoExport,
    VideoOpen(VideoPathTarget),
    VideoReveal(VideoPathTarget),
    AwakeSetMode(AwakeModeOption),
    AwakeSetMinutes(Option<u32>),
    AwakeStart { mode: AwakeModeOption, minutes: Option<u32> },
    AwakeStop,
    AwakeToggleOption { index: usize, enabled: bool },
    AwakeRemoveOption(usize),
    AwakeAddOption { days: String, hours: String, mins: String },
    PackInstall(String),
    PackUninstall(String),
    PackImport { id: String, path: String },
    SetTrayClick(String),
    SetTrayMenuItem { value: String, enabled: bool },
    DropSetEnabled(bool),
    DropSave {
        device_name: String,
        port: String,
        receive_dir: String,
        pin: String,
    },
    DropPickReceiveDir {
        device_name: String,
        port: String,
        receive_dir: String,
        pin: String,
    },
    DropSetRequireConfirm(bool),
    DropSetEncryption(bool),
    DropRefreshDevices,
    DropPickAndSend {
        fingerprint: String,
    },
    DropAcceptIncoming {
        session_id: String,
    },
    DropRejectIncoming {
        session_id: String,
    },
    DropCancelTransfer {
        session_id: String,
    },
    DropDismissTransfer,
    DropSubmitSendPin {
        pin: String,
    },
    DropCancelSendPin,
    DropRevealLastIncoming,
    DropCopyLastIncomingText,
    HotkeyStartRecord(String),
    HotkeyCancelRecord,
    HotkeyClear(String),
    HotkeyResetDefault(String),
    /// 录制时识别到连按修饰键手势（如 `Ctrl*3`）。
    HotkeyTapGesture { binding: String },
    HotkeyCapture { vk: u32, ctrl: bool, shift: bool, alt: bool },
    CheckUpdate,
    DownloadUpdate,
    OpenUrl(String),
    RevealAboutPath(AboutPath),
    BackToLauncher,
    RequestHide,
}

// ---------- 控件 id ----------

pub fn exclusions_id() -> WidgetId {
    WidgetId::new("settings_exclusions")
}
pub fn whitelist_id() -> WidgetId {
    WidgetId::new("settings_whitelist")
}
pub fn screenshot_dir_id() -> WidgetId {
    WidgetId::new("settings_screenshot_dir")
}
pub fn recording_dir_id() -> WidgetId {
    WidgetId::new("settings_recording_dir")
}
pub fn bookmark_name_id() -> WidgetId {
    WidgetId::new("settings_bookmark_name")
}
pub fn bookmark_url_id() -> WidgetId {
    WidgetId::new("settings_bookmark_url")
}
pub fn import_path_id() -> WidgetId {
    WidgetId::new("settings_import_path")
}
pub fn awake_days_id() -> WidgetId {
    WidgetId::new("settings_awake_days")
}
pub fn awake_hours_id() -> WidgetId {
    WidgetId::new("settings_awake_hours")
}
pub fn awake_mins_id() -> WidgetId {
    WidgetId::new("settings_awake_mins")
}
pub fn note_text_id() -> WidgetId {
    WidgetId::new("settings_note_text")
}
pub fn note_desc_id() -> WidgetId {
    WidgetId::new("settings_note_desc")
}
pub fn drop_device_name_id() -> WidgetId {
    WidgetId::new("settings_drop_device_name")
}
pub fn drop_port_id() -> WidgetId {
    WidgetId::new("settings_drop_port")
}
pub fn drop_receive_dir_id() -> WidgetId {
    WidgetId::new("settings_drop_receive_dir")
}
pub fn drop_pin_id() -> WidgetId {
    WidgetId::new("settings_drop_pin")
}
pub fn drop_pin_prompt_id() -> WidgetId {
    WidgetId::new("settings_drop_pin_prompt")
}
pub fn content_scroll_id() -> WidgetId {
    WidgetId::new("settings_content_scroll")
}
fn nav_id(tab: SettingsTab) -> WidgetId {
    WidgetId::new(&format!("settings_nav_{tab:?}"))
}
fn top_id(name: &str) -> WidgetId {
    WidgetId::new(&format!("settings_top_{name}"))
}
fn action_id(name: &str) -> WidgetId {
    WidgetId::new(&format!("settings_action_{name}"))
}
fn item_id(prefix: &str, key: impl std::fmt::Display) -> WidgetId {
    WidgetId::new(&format!("settings_{prefix}_{key}"))
}
fn timeline_id() -> WidgetId {
    WidgetId::new("settings_video_timeline")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimelineDragKind {
    Start,
    End,
    Scrub,
    Reorder,
}

#[derive(Clone, Debug)]
struct TimelineDrag {
    kind: TimelineDragKind,
    clip_id: u64,
    origin_x: f32,
    origin_in: f32,
    origin_out: f32,
    px_per_sec: f32,
}

/// 原生设置窗口本地界面状态：页签、文本编辑器、录像时间轴拖拽与待发命令。
pub struct SettingsState {
    pub tab: SettingsTab,
    applied_tab_nonce: u64,
    initialised: bool,
    applied_text_nonce: u64,
    applied_awake_input_nonce: u64,
    applied_note_edit_id: Option<u64>,
    focus_prev: Option<WidgetId>,
    exclusions: TextEditor,
    whitelist: TextEditor,
    screenshot_dir: TextEditor,
    recording_dir: TextEditor,
    bookmark_name: TextEditor,
    bookmark_url: TextEditor,
    import_path: TextEditor,
    awake_days: TextEditor,
    awake_hours: TextEditor,
    awake_mins: TextEditor,
    note_text: TextEditor,
    note_desc: TextEditor,
    drop_device_name: TextEditor,
    drop_port: TextEditor,
    drop_receive_dir: TextEditor,
    drop_pin: TextEditor,
    drop_pin_prompt: TextEditor,
    drop_pin_prompt_open: bool,
    local_fps: u32,
    local_import_pack: String,
    // 视频导出选项本地值：交互时立即更新并发命令，快照值变化（非本次操作）时再回填。
    local_quality: u8,
    last_model_quality: u8,
    local_gif_fps: u32,
    last_model_gif_fps: u32,
    local_format_gif: bool,
    last_model_format_gif: bool,
    local_include_audio: bool,
    last_model_include_audio: bool,
    local_bg_opacity: u8,
    last_model_bg_opacity: u8,
    local_bg_blur: u8,
    last_model_bg_blur: u8,
    /// 找鼠标快捷键录制中的连按修饰键计数（最近按下的修饰键、次数与时间）。
    tap_modifier_vk: u32,
    tap_count: u8,
    tap_last_at: Option<std::time::Instant>,
    timeline_drag: Option<TimelineDrag>,
    /// 每页上一次绘制的实际内容底部（用于滚动区域高度与滚动条）。
    content_heights: HashMap<SettingsTab, f32>,
    pub commands: Vec<SettingsCommand>,
    /// 视频预览/缩略图位图缓存（跟随本窗口线程或离屏测试目标）。
    images: ImageCache,
    pub last_nav_rects: Vec<(SettingsTab, Rect)>,
    pub last_timeline_rect: Rect,
    pub last_video_tab_rect: Rect,
    pub last_video_play_rect: Rect,
    pub last_video_split_rect: Rect,
    pub last_video_format_rects: Vec<(bool, Rect)>,
    /// 最近一帧「背景外观」不透明度/模糊滑块矩形（逻辑 DIP），供测试与诊断定位。
    pub last_background_opacity_rect: Rect,
    pub last_background_blur_rect: Rect,
    /// 最近一帧任何自适应单行标签的最大溢出量（像素，≤0 表示英文长标签均能容纳）；
    /// 用于离屏英文界面回归测试，避免固定宽度把相邻输入框/滑块盖住。
    pub last_label_overflow: f32,
    /// 最近一帧界面语言胶囊按钮矩形（逻辑 DIP），供测试定位。
    pub last_language_pill_rects: Vec<Rect>,
    /// 最近一帧「快捷键」页卡片底边与内容底边，供离屏测试断言内容不溢出卡片。
    pub last_shortcuts_card_bottom: f32,
    pub last_shortcuts_content_bottom: f32,
    /// 最近一帧「保持唤醒」页卡片底边与内容底边，供英文长标签换行后的高度回归测试。
    pub last_awake_card_bottom: f32,
    pub last_awake_content_bottom: f32,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsState {
    /// 释放视频预览/缩略图 D2D 位图缓存（离开视频编辑页或窗口隐藏时调用）。
    pub(crate) fn release_graphics(&mut self) {
        self.images.clear();
    }

    pub fn new() -> Self {
        Self {
            tab: SettingsTab::default(),
            applied_tab_nonce: u64::MAX,
            initialised: false,
            applied_text_nonce: u64::MAX,
            applied_awake_input_nonce: 0,
            applied_note_edit_id: None,
            focus_prev: None,
            exclusions: TextEditor::new(),
            whitelist: TextEditor::new(),
            screenshot_dir: TextEditor::new(),
            recording_dir: TextEditor::new(),
            bookmark_name: TextEditor::new(),
            bookmark_url: TextEditor::new(),
            import_path: TextEditor::new(),
            awake_days: TextEditor::new(),
            awake_hours: TextEditor::new(),
            awake_mins: TextEditor::new(),
            note_text: TextEditor::new(),
            note_desc: TextEditor::new(),
            drop_device_name: TextEditor::new(),
            drop_port: TextEditor::new(),
            drop_receive_dir: TextEditor::new(),
            drop_pin: TextEditor::new(),
            drop_pin_prompt: TextEditor::new(),
            drop_pin_prompt_open: false,
            local_fps: 30,
            local_import_pack: String::new(),
            local_quality: 75,
            last_model_quality: 75,
            local_gif_fps: 12,
            last_model_gif_fps: 12,
            local_format_gif: false,
            last_model_format_gif: false,
            local_include_audio: true,
            last_model_include_audio: true,
            local_bg_opacity: 50,
            last_model_bg_opacity: 50,
            local_bg_blur: 60,
            last_model_bg_blur: 60,
            tap_modifier_vk: 0,
            tap_count: 0,
            tap_last_at: None,
            timeline_drag: None,
            content_heights: HashMap::new(),
            commands: Vec::new(),
            images: ImageCache::new(),
            last_nav_rects: Vec::new(),
            last_timeline_rect: Rect::default(),
            last_video_tab_rect: Rect::default(),
            last_video_play_rect: Rect::default(),
            last_video_split_rect: Rect::default(),
            last_video_format_rects: Vec::new(),
            last_background_opacity_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            last_background_blur_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            last_label_overflow: 0.0,
            last_language_pill_rects: Vec::new(),
            last_shortcuts_card_bottom: 0.0,
            last_shortcuts_content_bottom: 0.0,
            last_awake_card_bottom: 0.0,
            last_awake_content_bottom: 0.0,
        }
    }

    pub fn take_commands(&mut self) -> Vec<SettingsCommand> {
        std::mem::take(&mut self.commands)
    }

    fn push(&mut self, cmd: SettingsCommand) {
        self.commands.push(cmd);
    }

    fn dirs_buffers(&self) -> (String, String, u32) {
        (self.screenshot_dir.text(), self.recording_dir.text(), self.local_fps)
    }

    /// 处理快捷键录制期间的键盘事件；返回 true 表示按键已被录制逻辑消费。
    /// `recording_action` 为当前正在录制的动作 id：仅「找鼠标」接受连按修饰键手势。
    fn capture_hotkey_event(
        &mut self,
        vk: u32,
        modifiers: crate::input::Modifiers,
        recording_action: Option<&str>,
    ) -> bool {
        if vk == VK_ESCAPE {
            self.push(SettingsCommand::HotkeyCancelRecord);
            return true;
        }
        if matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | 0xA0..=0xA5) {
            if recording_action == Some("find_mouse") {
                if let Some(binding) = self.record_modifier_tap(vk) {
                    self.push(SettingsCommand::HotkeyTapGesture { binding });
                }
            }
            return true;
        }
        self.reset_tap_recording();
        self.push(SettingsCommand::HotkeyCapture {
            vk,
            ctrl: modifiers.ctrl,
            shift: modifiers.shift,
            alt: modifiers.alt,
        });
        true
    }

    fn reset_tap_recording(&mut self) {
        self.tap_modifier_vk = 0;
        self.tap_count = 0;
        self.tap_last_at = None;
    }

    /// 记录一次修饰键按下；在间隔阈值内连按同一修饰键 3 次后返回 `Ctrl*3` 等绑定。
    fn record_modifier_tap(&mut self, vk: u32) -> Option<String> {
        let now = std::time::Instant::now();
        let gap = std::time::Duration::from_millis(
            craftools_core::hotkeys::TAP_GESTURE_MAX_GAP_MS,
        );
        let within_gap = self
            .tap_last_at
            .map(|last| now.saturating_duration_since(last) <= gap)
            .unwrap_or(false);
        if self.tap_modifier_vk == vk && within_gap {
            self.tap_count = self.tap_count.saturating_add(1);
        } else {
            self.tap_modifier_vk = vk;
            self.tap_count = 1;
        }
        self.tap_last_at = Some(now);
        if self.tap_count < craftools_core::hotkeys::TAP_GESTURE_COUNT {
            return None;
        }
        self.reset_tap_recording();
        let label = match vk {
            VK_CONTROL | 0xA2 | 0xA3 => "Ctrl",
            VK_SHIFT | 0xA0 | 0xA1 => "Shift",
            VK_MENU | 0xA4 | 0xA5 => "Alt",
            _ => return None,
        };
        Some(format!("{label}*{}", craftools_core::hotkeys::TAP_GESTURE_COUNT))
    }
}

// ---------- 跨线程桥 ----------

struct BridgeInner {
    model: SettingsModel,
    commands: Vec<SettingsCommand>,
}

/// 应用线程与原生设置窗口线程之间的共享桥：快照下发、命令上行、显示/聚焦请求与
/// 模态对话框保护（应用打开系统目录/文件对话框期间阻止失焦自动隐藏）。
pub struct SettingsBridge {
    inner: Mutex<BridgeInner>,
    model_gen: AtomicU64,
    visible: AtomicBool,
    focus_serial: AtomicU64,
    modal: AtomicBool,
    /// 应用层接收确认弹窗待处理期间置位：与系统文件对话框一样阻止设置窗口失焦自动隐藏。
    incoming_modal: AtomicBool,
    shutdown: AtomicBool,
    waiter: Mutex<Option<Thread>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl SettingsBridge {
    pub fn new(model: SettingsModel, wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(BridgeInner { model, commands: Vec::new() }),
            model_gen: AtomicU64::new(1),
            visible: AtomicBool::new(false),
            focus_serial: AtomicU64::new(0),
            modal: AtomicBool::new(false),
            incoming_modal: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            waiter: Mutex::new(None),
            wake: Box::new(wake),
        })
    }

    fn set_waiter(&self, thread: Thread) {
        *self.waiter.lock().unwrap_or_else(|p| p.into_inner()) = Some(thread);
    }

    fn unpark_waiter(&self) {
        if let Some(t) = self.waiter.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            t.unpark();
        }
    }

    pub fn set_model(&self, model: SettingsModel) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).model = model;
        self.model_gen.fetch_add(1, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn model_generation(&self) -> u64 {
        self.model_gen.load(Ordering::SeqCst)
    }

    pub fn model(&self) -> SettingsModel {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).model.clone()
    }

    pub fn take_commands(&self) -> Vec<SettingsCommand> {
        std::mem::take(&mut self.inner.lock().unwrap_or_else(|p| p.into_inner()).commands)
    }

    fn push_command(&self, cmd: SettingsCommand) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .commands
            .push(cmd);
        (self.wake)();
    }

    pub fn request_show(&self, focus: bool) {
        self.visible.store(true, Ordering::SeqCst);
        if focus {
            self.focus_serial.fetch_add(1, Ordering::SeqCst);
        }
        self.unpark_waiter();
    }

    pub fn request_hide(&self) {
        self.visible.store(false, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn request_focus(&self) {
        self.focus_serial.fetch_add(1, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn visible_requested(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    pub fn focus_serial(&self) -> u64 {
        self.focus_serial.load(Ordering::SeqCst)
    }

    /// 应用主线程打开系统模态对话框期间置位，窗口线程失焦时不自动隐藏。
    pub fn set_modal(&self, active: bool) {
        self.modal.store(active, Ordering::SeqCst);
    }

    pub fn modal_active(&self) -> bool {
        self.modal.load(Ordering::SeqCst)
    }

    /// 标记互传接收确认弹窗是否待处理；待处理期间失焦不自动隐藏设置窗口。
    pub fn set_incoming_modal(&self, active: bool) {
        self.incoming_modal.store(active, Ordering::SeqCst);
    }

    pub fn incoming_modal_active(&self) -> bool {
        self.incoming_modal.load(Ordering::SeqCst)
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.visible.store(false, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

// ---------- 绘制辅助 ----------

/// 记录自适应标签文本相对可用宽度的溢出量；<= 0 表示能完整容纳。
fn track_label_fit(ui: &Ui<'_, '_>, state: &mut SettingsState, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, available_w: f32) {
    let overflow = ui.measure(text, size, weight) - available_w;
    if overflow > state.last_label_overflow {
        state.last_label_overflow = overflow;
    }
}

fn wrapped_height(ui: &Ui<'_, '_>, text: &str, w: f32, size: f32, weight: DWRITE_FONT_WEIGHT) -> f32 {
    // 先翻译再按行测量，保证与 text_wrapped 实际绘制的是同一份文本。
    let text = craftools_core::i18n::translate(text);
    wrapped_height_raw(ui, &text, w, size, weight)
}

/// 不翻译、按原文估算换行高度（用于互传文字消息预览等用户内容）。
fn wrapped_height_raw(ui: &Ui<'_, '_>, text: &str, w: f32, size: f32, weight: DWRITE_FONT_WEIGHT) -> f32 {
    let mut lines = 0usize;
    for para in text.split('\n') {
        let tw = ui.measure_raw(para, size, weight);
        let n = ((tw + 2.0) / w.max(1.0)).ceil().max(1.0) as usize;
        lines += n;
    }
    lines.max(1) as f32 * size * 1.55 + 2.0
}

fn elide(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, max_w: f32) -> String {
    // 英文界面下按译文截断，否则会按中文宽度截出中文半截文本。
    let text = craftools_core::i18n::translate(text);
    elide_raw(ui, text.as_ref(), size, weight, max_w)
}

/// 不翻译、按原文截断（用于文件名、笔记、设备名等用户内容）。
fn elide_raw(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, max_w: f32) -> String {
    if max_w <= 12.0 || text.is_empty() {
        return String::new();
    }
    if ui.measure_raw(text, size, weight) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut probe: String = chars[..mid].iter().collect();
        probe.push('…');
        if ui.measure_raw(&probe, size, weight) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

fn hairline(ui: &Ui<'_, '_>, p: &Palette, x: f32, y: f32, w: f32) {
    ui.separator(x, x + w, y, p.text_muted);
}

fn card(ui: &Ui<'_, '_>, p: &Palette, x: f32, y: f32, w: f32, h: f32) {
    ui.glass(Rect::new(x, y, w, h), CARD_RADIUS, p.material(Material::Panel));
}

fn card_header(ui: &mut Ui<'_, '_>, p: &Palette, slot: IconSlot, title: &str, x: f32, y: f32) -> f32 {
    let chip = Rect::new(x, y + 1.0, 28.0, 28.0);
    ui.fill_rounded(chip, 9.0, p.accent_soft);
    let d = crate::icon::icon_def(slot);
    ui.icon(d.icon, chip.x + 14.0, chip.y + 14.0, d.draw_size(), p.accent);
    let tw = ui.measure(title, 15.0, SEMI);
    ui.text_row(title, x + 38.0, y + 1.0, tw + 8.0, 28.0, 15.0, SEMI, p.text, TextAlign::Leading);
    x + 38.0 + tw + 8.0
}

fn text_edit_line(
    ui: &mut Ui<'_, '_>,
    id: WidgetId,
    editor: &mut TextEditor,
    x: f32,
    y: f32,
    w: f32,
    placeholder: &'static str,
) -> bool {
    let rect = Rect::new(x, y, w, EDITOR_H);
    ui.text_editor(id, editor, rect, EditorOptions::single_line(placeholder)).changed
}

#[allow(clippy::too_many_arguments)]
fn text_edit_multi(
    ui: &mut Ui<'_, '_>,
    id: WidgetId,
    editor: &mut TextEditor,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    placeholder: &'static str,
) -> bool {
    ui.text_editor(id, editor, Rect::new(x, y, w, h), EditorOptions::multiline(placeholder)).changed
}

fn pill_width(ui: &Ui<'_, '_>, label: &str, icon: Option<IconSlot>) -> f32 {
    let tw = ui.measure(label, 12.5, NORMAL);
    let ic = icon
        .map(|slot| crate::icon::icon_def(slot).draw_size() + 5.0)
        .unwrap_or(0.0);
    (tw + 26.0 + ic).max(if icon.is_some() { 56.0 } else { 40.0 })
}

/// 流式胶囊按钮组；返回被点击项索引与底部 y。
fn pill_row(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    id_prefix: &str,
    items: &[(String, Option<IconSlot>, bool)],
    x: f32,
    y: f32,
    max_w: f32,
) -> (Option<usize>, f32) {
    let sizes: Vec<(f32, f32)> = items
        .iter()
        .map(|(label, icon, _)| (pill_width(ui, label, *icon), 28.0))
        .collect();
    let (rects, total_h) = flow_layout(&sizes, max_w, 6.0, 6.0);
    if id_prefix == "ui_language" {
        state.last_language_pill_rects = rects.iter().map(|r| r.translate(x, y)).collect();
    }
    let mut clicked = None;
    for (i, (label, icon, active)) in items.iter().enumerate() {
        let r = rects[i].translate(x, y);
        let wid = item_id(id_prefix, i);
        if ui.pill(wid, r, label, *icon, *active).clicked && !*active {
            clicked = Some(i);
        }
    }
    let _ = &mut state.commands;
    (clicked, y + total_h)
}


#[allow(clippy::too_many_arguments)]
fn draw_button(
    ui: &mut Ui<'_, '_>,
    id: WidgetId,
    x: f32,
    y: f32,
    label: &str,
    style: ButtonStyle,
    icon: Option<IconSlot>,
    enabled: bool,
) -> (bool, f32) {
    let tw = ui.measure(label, 12.5, SEMI);
    let ic = icon
        .map(|slot| crate::icon::icon_def(slot).draw_size() + 6.0)
        .unwrap_or(0.0);
    let w = (tw + ic + 26.0).max(64.0);
    let r = Rect::new(x, y, w, BUTTON_H);
    let clicked = ui.button(id, r, label, style, icon, enabled).clicked;
    (clicked, x + w)
}

fn button_width(ui: &Ui<'_, '_>, label: &str, icon: Option<IconSlot>) -> f32 {
    let tw = ui.measure(label, 12.5, SEMI);
    let ic = icon
        .map(|slot| crate::icon::icon_def(slot).draw_size() + 6.0)
        .unwrap_or(0.0);
    (tw + ic + 26.0).max(64.0)
}

/// 绘制设置窗口一帧。
#[allow(clippy::too_many_arguments)]
pub fn draw_settings_window(
    canvas: &mut Canvas<'_>,
    palette: &Palette,
    icons: &mut IconCache,
    input: &FrameInput,
    ui_state: &mut UiState,
    state: &mut SettingsState,
    model: &SettingsModel,
    draw_wallpaper: bool,
) {
    let width = canvas.width;
    let height = canvas.height;
    let dpi = canvas.dpi;
    let modal_open = model.drop.incoming.is_some() || model.drop.transfer.is_some();
    unsafe {
        if draw_wallpaper {
            draw_wallpaper_bitmap(canvas);
        }
        // 接收确认模态只有一张紧贴窗口的内容卡片，不再额外绘制一圈包住卡片的外窗玻璃容器。
        if !modal_open {
            let win_radius = (tokens::RADIUS_WINDOW / dpi.max(0.1))
                .min(width * 0.5)
                .min(height * 0.5)
                .max(0.0);
            glass::draw_glass_rect(
                canvas.rt,
                0.0,
                0.0,
                width,
                height,
                win_radius,
                &palette.glass.window,
            );
        }
    }
    let mut ui = Ui::new(canvas, palette, icons, input, ui_state);
    let p = palette;
    state.last_label_overflow = 0.0;

    // 1) 快照 → 本地状态同步
    if state.applied_text_nonce != model.text_sync_nonce || !state.initialised {
        state.applied_text_nonce = model.text_sync_nonce;
        state.exclusions.set_text(&model.index.extra_exclusions);
        state.whitelist.set_text(&model.index.whitelist);
        state.screenshot_dir.set_text(&model.screenshot_dir);
        state.recording_dir.set_text(&model.recording_dir);
        state.local_fps = model.fps;
        state.awake_days.set_text("");
        state.awake_hours.set_text("");
        state.awake_mins.set_text("");
        state.drop_device_name.set_text(&model.drop.device_name);
        state.drop_port.set_text(&model.drop.port);
        state.drop_receive_dir.set_text(&model.drop.receive_dir);
        state.drop_pin.set_text(&model.drop.pin);
    }
    if !state.initialised {
        state.initialised = true;
        state.applied_awake_input_nonce = model.awake_input_nonce;
        state.local_import_pack = model.packs.first().map(|p| p.id.clone()).unwrap_or_default();
    }
    if state.applied_tab_nonce != model.tab_nonce {
        state.applied_tab_nonce = model.tab_nonce;
        state.tab = model.tab;
    }
    if state.tab != SettingsTab::VideoEditor && !state.images.is_empty() {
        state.release_graphics();
    }
    if state.applied_awake_input_nonce != model.awake_input_nonce {
        state.applied_awake_input_nonce = model.awake_input_nonce;
        state.awake_days.set_text("");
        state.awake_hours.set_text("");
        state.awake_mins.set_text("");
    }
    let pin_prompt_open = model.drop.pin_prompt.is_some();
    if state.drop_pin_prompt_open != pin_prompt_open {
        state.drop_pin_prompt_open = pin_prompt_open;
        state.drop_pin_prompt.set_text("");
    }
    if !model.packs.is_empty()
        && (state.local_import_pack.is_empty()
            || !model.packs.iter().any(|p| p.id == state.local_import_pack))
    {
        state.local_import_pack = model.packs[0].id.clone();
    }
    // 笔记编辑：仅在进入/切换/退出编辑时回填编辑器，编辑中不被周期快照覆盖。
    match &model.note_edit {
        Some(edit) => {
            if state.applied_note_edit_id != Some(edit.id) {
                state.applied_note_edit_id = Some(edit.id);
                state.note_text.set_text(&edit.text);
                state.note_desc.set_text(&edit.description);
            }
        }
        None => {
            if state.applied_note_edit_id.is_some() {
                state.applied_note_edit_id = None;
                state.note_text.set_text("");
                state.note_desc.set_text("");
            }
        }
    }
    // 视频导出选项同步：快照值相对上次已知值变化时采用（包括回声确认）。
    if let Some(v) = &model.video {
        if v.quality != state.last_model_quality {
            state.last_model_quality = v.quality;
            state.local_quality = v.quality;
        }
        if v.gif_fps != state.last_model_gif_fps {
            state.last_model_gif_fps = v.gif_fps;
            state.local_gif_fps = v.gif_fps;
        }
        if v.format_gif != state.last_model_format_gif {
            state.last_model_format_gif = v.format_gif;
            state.local_format_gif = v.format_gif;
        }
        if v.include_audio != state.last_model_include_audio {
            state.last_model_include_audio = v.include_audio;
            state.local_include_audio = v.include_audio;
        }
    }
    if model.background_opacity != state.last_model_bg_opacity {
        state.last_model_bg_opacity = model.background_opacity;
        state.local_bg_opacity = model.background_opacity;
    }
    if model.background_blur != state.last_model_bg_blur {
        state.last_model_bg_blur = model.background_blur;
        state.local_bg_blur = model.background_blur;
    }
    if let Some(inv) = &model.drop.incoming {
        let esc_pressed = input
            .events
            .iter()
            .any(|ev| matches!(ev, InputEvent::KeyDown { vk, .. } if *vk == VK_ESCAPE));
        draw_drop_incoming_modal(&mut ui, state, p, inv, width, height, esc_pressed);
        ui.end_frame();
        return;
    }
    if let Some(view) = &model.drop.transfer {
        draw_drop_transfer_modal(&mut ui, state, p, view, width, height);
        ui.end_frame();
        return;
    }
    // 快捷键录制期间捕获按键（Esc 取消，纯修饰键忽略；找鼠标支持连按修饰键 3 次）。
    let recording = model.hotkeys.iter().any(|h| h.recording);
    let recording_action = model
        .hotkeys
        .iter()
        .find(|h| h.recording)
        .map(|h| h.action.clone());
    if let Some(recording_action) = recording_action {
        for ev in &input.events {
            if let InputEvent::KeyDown { vk, modifiers } = ev {
                if state.capture_hotkey_event(*vk, *modifiers, Some(recording_action.as_str())) {
                    break;
                }
            }
        }
    }

    // 2) 顶栏：扁平品牌区 + 顶部珊瑚→琥珀能量线，不再画整条面板框
    let avail_w = (width - PAD * 2.0).max(40.0);
    ui.gradient_rounded_h(Rect::new(PAD, 4.0, avail_w, 2.5), 1.25, p.accent, p.accent2);
    let top_bar = Rect::new(PAD, 10.0, avail_w, TOP_BAR_H - 2.0);
    let bar_cy = top_bar.y + top_bar.h * 0.5;
    let back_r = Rect::new(top_bar.x + 2.0, bar_cy - 14.0, 28.0, 28.0);
    if ui.icon_button(top_id("back"), back_r, IconSlot::SettingsBack, true).clicked {
        state.push(SettingsCommand::BackToLauncher);
    }
    let logo = Rect::new(back_r.right() + 8.0, bar_cy - 13.0, 26.0, 26.0);
    ui.glass(logo, 8.0, &p.glass.accent);
    let sd = crate::icon::icon_def(IconSlot::ButtonSettings);
    ui.icon(sd.icon, logo.x + 13.0, logo.y + 13.0, sd.draw_size(), p.accent_text);
    let title = "设置";
    let tw = ui.measure(title, 15.0, SEMI);
    let mut tx = logo.right() + 8.0;
    ui.text_row(title, tx, top_bar.y, tw + 4.0, top_bar.h, 15.0, SEMI, p.text, TextAlign::Leading);
    tx += tw + 10.0;
    let sub = format!("Craftools v{}", model.version);
    ui.badge_at(tx, bar_cy - 9.0, 18.0, &sub, BadgeTone::Muted);
    let btn = 28.0;
    let mut bx = top_bar.right() - 8.0 - btn;
    let close_r = Rect::new(bx, bar_cy - btn * 0.5, btn, btn);
    bx -= btn + 2.0;
    let theme_r = Rect::new(bx, bar_cy - btn * 0.5, btn, btn);
    if ui.icon_button(top_id("close"), close_r, IconSlot::TopClose, true).clicked {
        state.push(SettingsCommand::BackToLauncher);
    }
    let theme_slot = if p.is_dark() { IconSlot::TopThemeDark } else { IconSlot::TopThemeLight };
    if ui.icon_button(top_id("theme"), theme_r, theme_slot, true).clicked {
        let next = if model.resolved_theme_light { ThemeOption::Dark } else { ThemeOption::Light };
        state.push(SettingsCommand::SetTheme(next));
    }

    // 3) 左侧导航 + 右侧内容布局
    let body_top = top_bar.bottom() + 8.0;
    let footer_y = height - PAD - FOOTER_H;
    let body_h = (footer_y - 6.0 - body_top).max(120.0);
    // 侧边栏宽度随当前语言实际标签宽度伸缩：英文页签（如 Screenshot & Recording）比中文宽，
    // 固定 184 DIP 会让文字越过页签底框，因此按最长标签计算并保留左右内边距。
    let max_tab_label_w = SettingsTab::ALL
        .iter()
        .map(|tab| ui.measure(tab.label(), 13.0, SEMI))
        .fold(0.0_f32, f32::max);
    let nav_w = (max_tab_label_w + 45.0 + 10.0 + 8.0).max(NAV_W).ceil();
    let nav_rect = Rect::new(PAD, body_top, nav_w, body_h);
    ui.glass(nav_rect, CARD_RADIUS, p.material(Material::Panel));
    state.last_nav_rects.clear();
    let mut item_y = nav_rect.y + 12.0;
    for &tab in &SettingsTab::ALL {
        let r = Rect::new(nav_rect.x + 10.0, item_y, nav_w - 20.0, 36.0);
        state.last_nav_rects.push((tab, r));
        let active = state.tab == tab;
        let it = ui.interact(nav_id(tab), r, true);
        if it.hovered {
            ui.state.cursor = CursorKind::Hand;
        }
        // 导航项不再每行套边框：仅当前页签使用实心珊瑚→琥珀渐变胶囊，其余为无边框文字行。
        if active {
            let mut spec = p.glass.accent.clone();
            if it.active {
                spec = spec.pressed(1.0);
            }
            ui.glass(r, 11.0, &spec);
        } else if it.hovered {
            let spec = if it.active { p.glass.control.pressed(1.0) } else { p.glass.control.hovered(1.0) };
            ui.glass(r, 11.0, &spec);
        }
        let d = crate::icon::icon_def(tab.icon_slot());
        let icon_color = if active { p.accent_text } else { p.text_secondary };
        ui.icon(d.icon, r.x + 21.0, r.y + r.h * 0.5, d.draw_size(), icon_color);
        let label_color = if active { p.accent_text } else if it.hovered { p.text } else { p.text_secondary };
        let weight = if active { SEMI } else { NORMAL };
        let lw = ui.measure(tab.label(), 13.0, weight);
        track_label_fit(&ui, state, tab.label(), 13.0, weight, r.w - 40.0);
        ui.text_row(tab.label(), r.x + 39.0, r.y, lw + 8.0, r.h, 13.0, weight, label_color, TextAlign::Leading);
        if it.clicked && !active {
            state.tab = tab;
            state.push(SettingsCommand::TabChanged(tab));
        }
        item_y += 40.0;
    }
    item_y += 4.0;
    hairline(&ui, p, nav_rect.x + 12.0, item_y, nav_rect.w - 24.0);
    item_y += 10.0;
    let ver_text = format!("Craftools v{}", model.version);
    let vw = ui.measure(&ver_text, 10.5, NORMAL) + 18.0;
    let vx = nav_rect.x + ((nav_rect.w - vw) * 0.5).max(8.0);
    ui.badge_at(vx, item_y, 22.0, &ver_text, BadgeTone::Accent);

    let content_x = nav_rect.right() + 10.0;
    let content_w = (width - PAD - content_x).max(200.0);
    // 页面标题行
    let tab = state.tab;
    let title_y = body_top;
    let td = crate::icon::icon_def(tab.icon_slot());
    ui.glass(Rect::new(content_x, title_y + 0.0, 32.0, 32.0), 10.0, &p.glass.accent);
    ui.icon(td.icon, content_x + 16.0, title_y + 16.0, td.draw_size(), p.accent_text);
    let lw = ui.measure(tab.label(), 19.0, SEMI);
    ui.text_row(tab.label(), content_x + 42.0, title_y, lw + 12.0, 32.0, 19.0, SEMI, p.text, TextAlign::Leading);
    let scroll_top = title_y + 40.0;
    let scroll_h = (footer_y - 6.0 - scroll_top).max(80.0);
    let viewport = Rect::new(content_x, scroll_top, content_w, scroll_h);
    let w = (content_w - 10.0).max(200.0);
    let content_h = state
        .content_heights
        .get(&tab)
        .copied()
        .unwrap_or(scroll_h)
        .max(scroll_h);
    let bottom = ui.scroll_area(content_scroll_id(), viewport, content_h, |ui, vp| {
        let x = vp.x;
        let y = vp.y;
        match tab {
            SettingsTab::Appearance => tab_appearance(ui, state, p, model, x, y, w),
            SettingsTab::Launcher => tab_launcher(ui, state, p, model, x, y, w),
            SettingsTab::Index => tab_index(ui, state, p, model, x, y, w),
            SettingsTab::Capture => tab_capture(ui, state, p, model, x, y, w),
            SettingsTab::VideoEditor => tab_video(ui, state, p, model, x, y, w),
            SettingsTab::Drop => tab_drop(ui, state, p, model, x, y, w),
            SettingsTab::Awake => tab_awake(ui, state, p, model, x, y, w),
            SettingsTab::Packs => tab_packs(ui, state, p, model, x, y, w),
            SettingsTab::Shortcuts => tab_shortcuts(ui, state, p, model, x, y, w),
            SettingsTab::About => tab_about(ui, state, p, model, x, y, w),
        }
    });
    let new_h = (bottom - viewport.y + 12.0).max(scroll_h);
    state.content_heights.insert(tab, new_h);

    // 4) 底栏状态
    let foot = Rect::new(content_x, footer_y, content_w, FOOTER_H);
    let status_w = content_w - 190.0;
    if let Some(st) = &model.status {
        let dot = if st.ok { p.success } else { p.danger };
        ui.ellipse_fill(foot.x + 6.0, foot.y + foot.h * 0.5, 3.0, 3.0, dot);
        let text = elide(&ui, &st.text, 11.5, NORMAL, (status_w - 18.0).max(40.0));
        ui.text_row(&text, foot.x + 16.0, foot.y, status_w - 16.0, foot.h, 11.5, NORMAL, dot, TextAlign::Leading);
    } else {
        ui.text_row(
            "设置更改即时保存 · Esc 返回启动器",
            foot.x + 4.0,
            foot.y,
            status_w,
            foot.h,
            10.5,
            NORMAL,
            p.text_muted,
            TextAlign::Leading,
        );
    }
    let hint = format!("v{}", model.version);
    let hw = ui.measure(&hint, 10.5, NORMAL);
    ui.text_row(&hint, foot.right() - hw - 4.0, foot.y, hw + 4.0, foot.h, 10.5, NORMAL, p.text_muted, TextAlign::Trailing);

    ui.end_frame();

    // 5) 失焦保存：规则/目录编辑器失去焦点时自动上报，随后把当前焦点留给下一帧比较。
    let cur_focus = ui.state.focus;
    if state.focus_prev != cur_focus {
        let prev = state.focus_prev;
        if prev == Some(exclusions_id()) || prev == Some(whitelist_id()) {
            state.push(SettingsCommand::SaveRules {
                extra: state.exclusions.text(),
                whitelist: state.whitelist.text(),
                explicit: false,
            });
        }
        if prev == Some(screenshot_dir_id()) || prev == Some(recording_dir_id()) {
            let (screenshot_dir, recording_dir, fps) = state.dirs_buffers();
            state.push(SettingsCommand::SaveDirs { screenshot_dir, recording_dir, fps, explicit: false });
        }
    }
    state.focus_prev = cur_focus;

    // 6) Esc 返回启动器（输入法组合或快捷键录制中不触发）。
    let any_composing = !recording && state.any_composing();
    if !recording && !any_composing {
        let esc = input
            .events
            .iter()
            .any(|ev| matches!(ev, InputEvent::KeyDown { vk, .. } if *vk == VK_ESCAPE));
        if esc {
            state.push(SettingsCommand::BackToLauncher);
        }
    }
}

impl SettingsState {
    fn any_composing(&self) -> bool {
        self.exclusions.composing_active()
            || self.whitelist.composing_active()
            || self.screenshot_dir.composing_active()
            || self.recording_dir.composing_active()
            || self.bookmark_name.composing_active()
            || self.bookmark_url.composing_active()
            || self.import_path.composing_active()
            || self.awake_days.composing_active()
            || self.awake_hours.composing_active()
            || self.awake_mins.composing_active()
            || self.note_text.composing_active()
            || self.note_desc.composing_active()
            || self.drop_device_name.composing_active()
            || self.drop_port.composing_active()
            || self.drop_receive_dir.composing_active()
            || self.drop_pin.composing_active()
            || self.drop_pin_prompt.composing_active()
    }
}

// ---------- 各页签绘制 ----------

fn tab_appearance(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let desc = "「跟随系统」会读取 Windows 设置 › 个性化 › 颜色 中的应用模式，并在系统切换浅色/深色时实时更新启动器、设置页以及识别结果等原生窗口；界面强调色固定使用 Ember 品牌珊瑚橙 → 琥珀金渐变，不随系统强调色变化。顶栏月亮/太阳按钮会切换为固定的浅色或深色主题。";
    let desc_h = wrapped_height(ui, desc, inner_w, 11.5, NORMAL);
    let h = CARD_PAD + 28.0 + 8.0 + desc_h + 10.0 + 28.0 + 10.0 + 18.0 + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Appearance.icon_slot(), "主题外观", x + CARD_PAD, cy);
    cy += 28.0 + 8.0;
    ui.text_wrapped(desc, Rect::new(x + CARD_PAD, cy, inner_w, desc_h), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += desc_h + 10.0;
    let items: Vec<(String, Option<IconSlot>, bool)> = [
        (ThemeOption::System, model.theme_pref == ThemeOption::System),
        (ThemeOption::Dark, model.theme_pref == ThemeOption::Dark),
        (ThemeOption::Light, model.theme_pref == ThemeOption::Light),
    ]
    .iter()
    .map(|(opt, active)| (opt.label().to_string(), Some(opt.icon_slot()), *active))
    .collect();
    let (clicked, _) = pill_row(ui, state, "theme", &items, x + CARD_PAD, cy, inner_w);
    if let Some(i) = clicked {
        let opt = [ThemeOption::System, ThemeOption::Dark, ThemeOption::Light][i];
        state.push(SettingsCommand::SetTheme(opt));
    }
    cy += 28.0 + 10.0;
    let system_theme_label = craftools_core::i18n::translate(if model.system_light { "浅色" } else { "深色" });
    let active_theme_label = craftools_core::i18n::translate(if model.resolved_theme_light { "浅色" } else { "深色" });
    let info = format!(
        "当前系统应用主题：{} · 当前生效主题：{}",
        system_theme_label,
        active_theme_label
    );
    ui.text_row(&info, x + CARD_PAD, cy, inner_w, 18.0, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    y += h + GAP;

    // 界面语言：默认跟随系统（非简体中文系统使用英文），可手动指定并即时生效
    let lang_desc = "「跟随系统」在系统不是简体中文时默认使用英文界面；也可手动指定简体中文或 English，切换后立即生效并保存。";
    let ld_h = wrapped_height(ui, lang_desc, inner_w, 11.0, NORMAL);
    let lh = CARD_PAD + 28.0 + 8.0 + ld_h + 10.0 + 28.0 + CARD_PAD;
    card(ui, p, x, y, w, lh);
    cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Appearance.icon_slot(), "界面语言", x + CARD_PAD, cy);
    cy += 28.0 + 8.0;
    ui.text_wrapped(lang_desc, Rect::new(x + CARD_PAD, cy, inner_w, ld_h), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += ld_h + 10.0;
    let default_langs = [("system", "跟随系统"), ("zh-CN", "简体中文"), ("en-US", "English")];
    let lang_items: Vec<(String, Option<IconSlot>, bool)> = if model.ui_language_choices.is_empty() {
        default_langs
            .iter()
            .map(|(v, l)| ((*l).to_string(), None, *v == model.ui_language))
            .collect()
    } else {
        model
            .ui_language_choices
            .iter()
            .map(|c| (c.label.clone(), None, c.value == model.ui_language))
            .collect()
    };
    let (lang_clicked, _) = pill_row(ui, state, "ui_language", &lang_items, x + CARD_PAD, cy, inner_w);
    if let Some(i) = lang_clicked {
        let value = model
            .ui_language_choices
            .get(i)
            .map(|c| c.value.clone())
            .unwrap_or_else(|| default_langs[i.min(default_langs.len() - 1)].0.to_string());
        state.push(SettingsCommand::SetUiLanguage(value));
    }
    y += lh + GAP;

    // 2) 背景外观：不透明度与模糊强度滑块实时预览并持久化
    let bg_desc = "统一调整启动器、设置页、预览与接收确认小窗的底层背景层不透明度与实时模糊；默认 50% / 60%。不透明度越高底色越实；模糊 0 关闭，1–100 逐级增强窗口背后内容的实时模糊（由轻到强）。";
    let bd_h = wrapped_height(ui, bg_desc, inner_w, 11.0, NORMAL);
    let slider_row_h = 26.0;
    let bh = CARD_PAD + 28.0 + 8.0 + bd_h + 10.0 + slider_row_h + 8.0 + slider_row_h + CARD_PAD;
    card(ui, p, x, y, w, bh);
    cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::TopLiquid, "背景外观", x + CARD_PAD, cy);
    cy += 28.0 + 8.0;
    ui.text_wrapped(bg_desc, Rect::new(x + CARD_PAD, cy, inner_w, bd_h), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += bd_h + 10.0;
    let bg_label_max = ["背景不透明度", "背景模糊"]
        .iter()
        .map(|l| ui.measure(l, 12.0, NORMAL))
        .fold(0.0_f32, f32::max);
    let bg_label_w = (bg_label_max + 16.0).max(72.0);
    let bg_slider_x = x + CARD_PAD + bg_label_w;
    let bg_slider_w = (inner_w - bg_label_w).max(120.0);
    let opacity_label_r = Rect::new(x + CARD_PAD, cy, bg_label_w, slider_row_h);
    track_label_fit(ui, state, "背景不透明度", 12.0, NORMAL, bg_label_w - 16.0);
    ui.text_row("背景不透明度", opacity_label_r.x, opacity_label_r.y, opacity_label_r.w, opacity_label_r.h, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    let mut op_frac = state.local_bg_opacity as f32 / 100.0;
    let op_label = format!("{}%", state.local_bg_opacity);
    let opacity_rect = Rect::new(bg_slider_x, cy, bg_slider_w, slider_row_h);
    state.last_background_opacity_rect = opacity_rect;
    if ui
        .slider(
            action_id("background_opacity"),
            opacity_rect,
            &mut op_frac,
            Some(&op_label),
        )
        .changed
    {
        let v = (op_frac * 100.0).round().clamp(0.0, 100.0) as u8;
        if v != state.local_bg_opacity {
            state.local_bg_opacity = v;
            state.push(SettingsCommand::SetBackgroundOpacity(v));
        }
    }
    cy += slider_row_h + 8.0;
    let blur_label_r = Rect::new(x + CARD_PAD, cy, bg_label_w, slider_row_h);
    track_label_fit(ui, state, "背景模糊", 12.0, NORMAL, bg_label_w - 16.0);
    ui.text_row("背景模糊", blur_label_r.x, blur_label_r.y, blur_label_r.w, blur_label_r.h, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    let mut bl_frac = state.local_bg_blur as f32 / 100.0;
    let bl_text = if state.local_bg_blur == 0 {
        "不启用".to_string()
    } else if state.local_bg_blur < 34 {
        format!("{}% · 轻", state.local_bg_blur)
    } else if state.local_bg_blur < 67 {
        format!("{}% · 中", state.local_bg_blur)
    } else {
        format!("{}% · 强", state.local_bg_blur)
    };
    let blur_rect = Rect::new(bg_slider_x, cy, bg_slider_w, slider_row_h);
    state.last_background_blur_rect = blur_rect;
    if ui
        .slider(
            action_id("background_blur"),
            blur_rect,
            &mut bl_frac,
            Some(&bl_text),
        )
        .changed
    {
        let v = (bl_frac * 100.0).round().clamp(0.0, 100.0) as u8;
        if v != state.local_bg_blur {
            state.local_bg_blur = v;
            state.push(SettingsCommand::SetBackgroundBlur(v));
        }
    }
    y += bh + GAP;

    // 3) 系统通知模式
    let notify_desc = "开启通知时，后台操作会在窗口隐藏时显示系统托盘气泡；关闭通知模式后，截图、录屏、保持唤醒、LocalSend 等任何操作都不再弹出系统通知，仅在应用内状态栏与结果面板提示。";
    let nd_h = wrapped_height(ui, notify_desc, inner_w, 11.0, NORMAL);
    let nh = CARD_PAD + 28.0 + 8.0 + 30.0 + 6.0 + nd_h + CARD_PAD;
    card(ui, p, x, y, w, nh);
    cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Appearance.icon_slot(), "系统通知", x + CARD_PAD, cy);
    cy += 28.0 + 8.0;
    let mut notifications_off = !model.notifications_enabled;
    if checkbox_row(
        ui,
        action_id("notifications_off"),
        x + CARD_PAD,
        cy + 2.0,
        inner_w,
        &mut notifications_off,
        "关闭通知模式（任何操作不再显示系统托盘通知）",
    ) {
        state.push(SettingsCommand::SetNotificationsEnabled(!notifications_off));
    }
    cy += 30.0 + 6.0;
    ui.text_wrapped(notify_desc, Rect::new(x + CARD_PAD, cy, inner_w, nd_h), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    y + nh + GAP
}

fn checkbox_row(ui: &mut Ui<'_, '_>, id: WidgetId, x: f32, y: f32, w: f32, value: &mut bool, label: &str) -> bool {
    let lw = ui.measure(label, 12.5, NORMAL);
    ui.checkbox(id, Rect::new(x, y, (lw + 32.0).min(w), 26.0), value, label).changed
}

fn tab_launcher(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let ix = x + CARD_PAD;
    let mut y = y;

    // 1) 开机启动
    let auto_desc = if model.packaged {
        "Microsoft Store 版使用系统启动任务，可在「设置 > 应用 > 启动」中查看。"
    } else {
        "写入当前用户的启动项（HKCU Run 键），无需管理员权限。"
    };
    let ah = wrapped_height(ui, auto_desc, inner_w, 11.0, NORMAL);
    let h = CARD_PAD + 28.0 + 8.0 + 30.0 + 6.0 + ah + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Launcher.icon_slot(), "开机启动", ix, cy);
    cy += 28.0 + 8.0;
    let mut start = model.start_with_windows;
    if checkbox_row(ui, action_id("start_with_windows"), ix, cy + 2.0, inner_w, &mut start, "登录 Windows 时自动启动 Craftools（启动后静默驻留托盘）") {
        state.push(SettingsCommand::SetStartWithWindows(start));
    }
    cy += 30.0 + 6.0;
    ui.text_wrapped(auto_desc, Rect::new(ix, cy, inner_w, ah), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    y += h + GAP;

    // 2) 启动器行为
    let h = CARD_PAD + 28.0 + 8.0 + 30.0 * 3.0 + CARD_PAD;
    card(ui, p, x, y, w, h);
    cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::SettingsNavLauncher, "启动器行为", ix, cy);
    cy += 28.0 + 8.0;
    let mut keep = model.keep_last_results;
    if checkbox_row(ui, action_id("keep_last"), ix, cy + 2.0, inner_w, &mut keep, "隐藏窗口时清空上一次查询与结果（重新唤起启动器始终清空输入）") {
        state.push(SettingsCommand::SetKeepLastResults(keep));
    }
    cy += 30.0;
    let mut show_frequent = model.launcher_show_frequent;
    if checkbox_row(
        ui,
        action_id("launcher_show_frequent"),
        ix,
        cy + 2.0,
        inner_w,
        &mut show_frequent,
        "主界面显示「常用」行（按打开/执行次数排序）",
    ) {
        state.push(SettingsCommand::SetLauncherShowFrequent(show_frequent));
    }
    cy += 30.0;
    let mut show_recent = model.launcher_show_recent;
    if checkbox_row(
        ui,
        action_id("launcher_show_recent"),
        ix,
        cy + 2.0,
        inner_w,
        &mut show_recent,
        "主界面显示「最近」行（按最近打开/执行时间排序）",
    ) {
        state.push(SettingsCommand::SetLauncherShowRecent(show_recent));
    }
    y += h + GAP;

    // 3) 搜索语法
    let syntax = [
        ("ext:pdf report", "按扩展名过滤，空格为 AND"),
        ("\"exact phrase\"", "精确短语"),
        ("!cache | ext:rs", "取反与 OR 组合"),
        ("path\\to\\file", "匹配完整路径片段"),
        ("app:微信", "在开始菜单应用中搜索"),
        ("cmd:截图", "执行内置命令"),
        ("bm:文档", "打开本地书签"),
        ("content:关键词", "文本文件内容全文检索（≤ 2 MB）"),
        ("note:内容", "快捷笔记：输入内容保存为新笔记，输入关键词搜索"),
        ("1+2*3", "快捷计算表达式，Enter 复制结果"),
    ];
    let row_h = 22.0;
    let h = CARD_PAD + 28.0 + 6.0 + syntax.len() as f32 * row_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::SettingsNavLauncher, "搜索语法", ix, cy);
    cy += 28.0 + 6.0;
    let key_w = 150.0_f32.min(inner_w * 0.32);
    for (k, d) in syntax {
        ui.text_row(k, ix + 4.0, cy, key_w, row_h, 12.0, NORMAL, p.accent, TextAlign::Leading);
        let dw = (inner_w - key_w - 8.0).max(40.0);
        let desc_s = elide(ui, d, 12.0, NORMAL, dw);
        ui.text_row(&desc_s, ix + key_w + 8.0, cy, dw, row_h, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
        cy += row_h;
    }
    y += h + GAP;

    // 4) 本地书签
    let add_desc = "书签仅保存在本机 config.json，启动器输入 bm: 即可搜索打开。";
    let list_h = model.bookmarks.len() as f32 * 30.0;
    let h = CARD_PAD + 28.0 + 6.0 + 18.0 + 6.0 + list_h + 6.0 + EDITOR_H + CARD_PAD;
    card(ui, p, x, y, w, h);
    cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::PillBookmark, "本地书签（bm:）", ix, cy);
    cy += 28.0 + 6.0;
    ui.text_row(add_desc, ix, cy, inner_w, 18.0, 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += 18.0 + 6.0;
    let mut remove: Option<usize> = None;
    for (i, bm) in model.bookmarks.iter().enumerate() {
        let btn = 26.0;
        let del_r = Rect::new(x + w - CARD_PAD - btn, cy + 1.0, btn, btn);
        let name_w = ui.measure_raw(&bm.name, 12.5, SEMI).min(inner_w * 0.4);
        ui.text_row_raw(&elide_raw(ui, &bm.name, 12.5, SEMI, name_w), ix, cy, name_w, 28.0, 12.5, SEMI, p.text, TextAlign::Leading);
        let url_x = ix + name_w.min(ui.measure_raw(&bm.name, 12.5, SEMI)) + 10.0;
        let url_w = (del_r.x - 8.0 - url_x).max(20.0);
        let url = elide_raw(ui, &bm.url, 11.5, NORMAL, url_w);
        ui.text_row_raw(&url, url_x, cy, url_w, 28.0, 11.5, NORMAL, p.text_muted, TextAlign::Leading);
        if ui.icon_button(item_id("bm_del", i), del_r, IconSlot::RowActionDelete, true).clicked {
            remove = Some(i);
        }
        cy += 30.0;
    }
    if let Some(i) = remove {
        state.push(SettingsCommand::RemoveBookmark(i));
    }
    cy += 6.0;
    let button_w = button_width(ui, "添加", Some(IconSlot::ButtonPlusBrand));
    let name_w = 132.0_f32.min(inner_w * 0.24);
    let url_w = (inner_w - name_w - 8.0 - button_w - 8.0).max(100.0);
    text_edit_line(ui, bookmark_name_id(), &mut state.bookmark_name, ix, cy, name_w, "名称");
    text_edit_line(ui, bookmark_url_id(), &mut state.bookmark_url, ix + name_w + 8.0, cy, url_w, "https://...");
    let name = state.bookmark_name.text().trim().to_string();
    let url = state.bookmark_url.text().trim().to_string();
    let can_add = !name.is_empty() && !url.is_empty();
    let (clicked, _) = draw_button(
        ui,
        action_id("bm_add"),
        ix + name_w + 8.0 + url_w + 8.0,
        cy + 2.0,
        "添加",
        ButtonStyle::Primary,
        Some(IconSlot::ButtonPlusBrand),
        can_add,
    );
    if clicked && can_add {
        state.push(SettingsCommand::AddBookmark { name, url });
        state.bookmark_name.set_text("");
        state.bookmark_url.set_text("");
    }
    y += h + GAP;

    // 5) 快捷笔记
    let notes_desc = "在启动器输入 note:内容 回车或点击「+笔记」即可新建笔记（新建默认置顶，固定为搜索框下方标签）；点击搜索框右侧图钉可显式置顶当前输入。点击笔记右侧的文字图标或搜索结果行的「编辑」按钮，会直接在搜索面板内编辑正文与详细内容（描述支持多行，参与搜索匹配；Ctrl+Enter 保存、Esc 取消）。点击固定标签可解除固定；「笔记」分类会列出全部笔记（固定优先）。笔记缓存在应用数据 notes.json。";
    let ndh = wrapped_height(ui, notes_desc, inner_w, 11.5, NORMAL);
    let empty_h = if model.notes.is_empty() { 22.0 } else { 0.0 };
    let editor_h = if model.note_edit.is_some() {
        let text_h = 54.0;
        let desc_h = 64.0;
        6.0 + text_h + 6.0 + desc_h + 6.0 + BUTTON_H + 6.0
    } else {
        0.0
    };
    let h = CARD_PAD + 28.0 + 6.0 + ndh + 8.0 + empty_h + model.notes.len() as f32 * 30.0 + editor_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::RowNote, "快捷笔记（note:）", ix, cy);
    cy += 28.0 + 6.0;
    ui.text_wrapped(notes_desc, Rect::new(ix, cy, inner_w, ndh), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += ndh + 8.0;
    if model.notes.is_empty() {
        ui.text_row("还没有笔记，输入 note:买牛奶 试试。", ix, cy, inner_w, 22.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
        cy += empty_h;
    }
    let mut delete_id: Option<u64> = None;
    let mut pin_id: Option<u64> = None;
    let mut edit_id: Option<u64> = None;
    let btn = 26.0;
    for n in &model.notes {
        let del_r = Rect::new(x + w - CARD_PAD - btn, cy + 1.0, btn, btn);
        let pin_r = Rect::new(del_r.x - btn - 4.0, cy + 1.0, btn, btn);
        let edit_r = Rect::new(pin_r.x - btn - 4.0, cy + 1.0, btn, btn);
        let mut sx = ix;
        if n.pinned {
            let bw = ui.measure("置顶", 11.0, NORMAL) + 18.0;
            ui.badge_at(sx, cy + 3.0, 22.0, "置顶", BadgeTone::Accent);
            sx += bw + 6.0;
        }
        let avail = (edit_r.x - 8.0 - sx).max(20.0);
        let summary_w = (avail * 0.45).max(20.0);
        let summary = elide_raw(ui, &n.summary, 12.5, SEMI, summary_w);
        ui.text_row_raw(&summary, sx, cy, summary_w, 28.0, 12.5, SEMI, p.text, TextAlign::Leading);
        let detail_x = sx + ui.measure_raw(&summary, 12.5, SEMI).min(summary_w) + 8.0;
        let detail_w = (edit_r.x - 8.0 - detail_x).max(10.0);
        let detail = elide_raw(ui, &n.detail, 11.5, NORMAL, detail_w);
        ui.text_row_raw(&detail, detail_x, cy, detail_w, 28.0, 11.5, NORMAL, p.text_muted, TextAlign::Leading);
        if ui.icon_button(item_id("note_edit", n.id), edit_r, IconSlot::RowActionEdit, true).clicked {
            edit_id = Some(n.id);
        }
        if ui.icon_button(item_id("note_pin", n.id), pin_r, IconSlot::RowActionPin, true).clicked {
            pin_id = Some(n.id);
        }
        if ui.icon_button(item_id("note_del", n.id), del_r, IconSlot::RowActionDelete, true).clicked {
            delete_id = Some(n.id);
        }
        cy += 30.0;
    }
    if let Some(id) = edit_id {
        if model.note_edit.as_ref().map(|e| e.id) == Some(id) {
            state.push(SettingsCommand::CancelNoteEdit);
        } else {
            state.push(SettingsCommand::BeginEditNote(id));
        }
    }
    if let Some(id) = pin_id {
        state.push(SettingsCommand::ToggleNotePin(id));
    }
    if let Some(id) = delete_id {
        state.push(SettingsCommand::DeleteNote(id));
    }
    if let Some(edit) = &model.note_edit {
        cy += 6.0;
        text_edit_multi(ui, note_text_id(), &mut state.note_text, ix, cy, inner_w, 54.0, "笔记正文（必填）");
        cy += 54.0 + 6.0;
        text_edit_multi(ui, note_desc_id(), &mut state.note_desc, ix, cy, inner_w, 64.0, "详细描述（可选，支持多行）");
        cy += 64.0 + 6.0;
        let can_save = !state.note_text.text().trim().is_empty();
        let (save, mut bx) = draw_button(ui, action_id("note_save"), ix, cy, "保存笔记", ButtonStyle::Primary, Some(IconSlot::ButtonSaveBrand), can_save);
        let cancel_w = button_width(ui, "取消", None);
        let cancel = ui.button(action_id("note_cancel"), Rect::new(bx + 6.0, cy, cancel_w, BUTTON_H), "取消", ButtonStyle::Ghost, None, true).clicked;
        bx += 6.0 + cancel_w + 8.0;
        if !can_save {
            ui.text_row("正文不能为空", bx, cy, (ix + inner_w - bx).max(20.0), BUTTON_H, 11.0, NORMAL, p.danger, TextAlign::Leading);
        }
        if save && can_save {
            state.push(SettingsCommand::SaveNote {
                id: edit.id,
                text: state.note_text.text(),
                desc: state.note_desc.text(),
            });
        } else if cancel {
            state.push(SettingsCommand::CancelNoteEdit);
        }
    }
    y + h + GAP
}

fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

#[allow(clippy::manual_is_multiple_of)]
fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn rules_scroll_id() -> WidgetId {
    WidgetId::new("settings_rules_scroll")
}

fn tab_index(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let ix = x + CARD_PAD;
    let idx = &model.index;
    let mut y = y;

    // 1) 索引状态卡片
    let scanning = idx.scanning;
    let ratio = if idx.progress_total > 0 {
        idx.progress_scanned as f32 / idx.progress_total as f32
    } else {
        0.0
    };
    let extra_h = if scanning {
        10.0 + 16.0 + 4.0 + 8.0 + 6.0
    } else if idx.engine_error.is_some() {
        10.0 + 24.0
    } else {
        0.0
    };
    let tile_h = 54.0;
    let note_text = "修改下方跳过搜索黑名单（排除规则）后，点击「重建索引」生效。";
    let note_h = 18.0;
    let h = CARD_PAD + 34.0 + 10.0 + tile_h + extra_h + 10.0 + note_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    let head_h = 34.0;
    let (status_text, tone) = if idx.engine_error.is_some() {
        ("索引异常", BadgeTone::Danger)
    } else if idx.scanning {
        ("扫描中", BadgeTone::Warning)
    } else {
        ("索引就绪", BadgeTone::Success)
    };
    let header_r = Rect::new(x + w - CARD_PAD - button_width(ui, "重建索引", Some(IconSlot::ButtonRefreshBrand)), cy, button_width(ui, "重建索引", Some(IconSlot::ButtonRefreshBrand)), 32.0);
    let chip = Rect::new(ix, cy + 3.0, 26.0, 26.0);
    ui.glass(chip, 8.0, &p.glass.control_active);
    let dd = crate::icon::icon_def(SettingsTab::Index.icon_slot());
    ui.icon(dd.icon, chip.x + 13.0, chip.y + 13.0, dd.draw_size(), p.accent);
    let title = "索引状态";
    let tw = ui.measure(title, 14.5, SEMI);
    ui.text_row(title, ix + 34.0, cy, tw + 8.0, head_h, 14.5, SEMI, p.text, TextAlign::Leading);
    let bw = ui.badge_at(ix + 34.0 + tw + 10.0, cy + 6.0, 22.0, status_text, tone);
    let _ = bw;
    if ui.button(action_id("rebuild_index"), header_r, "重建索引", ButtonStyle::Primary, Some(IconSlot::ButtonRefreshBrand), true).clicked {
        state.push(SettingsCommand::RebuildIndex);
    }
    cy += head_h + 10.0;
    let gap = 8.0;
    let tile_w = ((inner_w - gap * 3.0) / 4.0).floor().max(72.0);
    let tiles = [
        ("索引条目", format_count(idx.entries)),
        ("文件", format_count(idx.files)),
        ("目录", format_count(idx.dirs)),
        ("缓存体积", format_mb(idx.cache_bytes)),
    ];
    for (i, (label, value)) in tiles.iter().enumerate() {
        let tr = Rect::new(ix + i as f32 * (tile_w + gap), cy, tile_w, tile_h);
        ui.glass(tr, 10.0, p.material(Material::Recessed));
        ui.text_row(label, tr.x + 10.0, tr.y + 6.0, tile_w - 16.0, 16.0, 10.5, NORMAL, p.text_muted, TextAlign::Leading);
        ui.text_row(value, tr.x + 10.0, tr.y + 24.0, tile_w - 16.0, 22.0, 15.5, SEMI, p.text, TextAlign::Leading);
    }
    cy += tile_h;
    if scanning {
        cy += 10.0;
        let scan_text = format!(
            "正在扫描 {}/{}",
            format_count(idx.progress_scanned),
            format_count(idx.progress_total)
        );
        ui.text_row(&scan_text, ix, cy, inner_w, 16.0, 11.0, NORMAL, p.warning, TextAlign::Leading);
        cy += 16.0 + 4.0;
        ui.progress_bar(Rect::new(ix, cy + 1.0, inner_w, 6.0), ratio);
        cy += 8.0;
    } else if let Some(err) = &idx.engine_error {
        cy += 10.0;
        let bw = ui.badge_at(ix, cy, 22.0, "引擎不可用", BadgeTone::Danger);
        let et = elide(ui, err, 11.0, NORMAL, (inner_w - bw - 8.0).max(20.0));
        ui.text_row(&et, ix + bw + 8.0, cy, inner_w - bw - 8.0, 22.0, 11.0, NORMAL, p.danger, TextAlign::Leading);
        cy += 24.0;
    }
    cy += 10.0;
    let mut nx = ix;
    if idx.excluded_entries > 0 {
        let t = format!("本次跳过 {} 条排除项", format_count(idx.excluded_entries));
        nx += ui.badge_at(nx, cy, 22.0, &t, BadgeTone::Warning) + 8.0;
    }
    let nh = (ix + inner_w - nx).max(20.0);
    let nt = elide(ui, note_text, 10.5, NORMAL, nh);
    ui.text_row(&nt, nx, cy, nh, 22.0, 10.5, NORMAL, p.text_muted, TextAlign::Leading);
    y += h + GAP;

    // 2) 排除规则与自定义规则
    let rule_rows_h = (idx.rules.len() as f32 * 30.0).max(1.0);
    let rules_view_h = rule_rows_h.min(160.0);
    let edit_h = 76.0;
    let h = CARD_PAD
        + 28.0
        + 8.0
        + rules_view_h
        + 10.0
        + 18.0
        + 4.0
        + edit_h
        + 8.0
        + 18.0
        + 4.0
        + edit_h
        + 10.0
        + BUTTON_H
        + CARD_PAD;
    card(ui, p, x, y, w, h);
    cy = y + CARD_PAD;
    let rtitle = format!("排除规则（{} 条）", idx.rules.len());
    card_header(ui, p, IconSlot::SettingsNavIndex, &rtitle, ix, cy);
    cy += 28.0 + 8.0;
    let mut toggled: Option<(String, bool)> = None;
    let rules_viewport = Rect::new(ix, cy, inner_w, rules_view_h);
    ui.scroll_area(rules_scroll_id(), rules_viewport, rule_rows_h, |ui, vp| {
        for (i, rule) in idx.rules.iter().enumerate() {
            let ry = vp.y + i as f32 * 30.0;
            let mut enabled = rule.enabled;
            let label_w = (vp.w - 86.0).max(60.0);
            let changed = ui.checkbox(item_id("rule", i), Rect::new(vp.x, ry + 2.0, label_w, 26.0), &mut enabled, &rule.pattern).changed;
            if changed {
                toggled = Some((rule.id.clone(), enabled));
            }
            let kind = elide(ui, &rule.kind_label, 10.5, NORMAL, 78.0);
            ui.text_row(&kind, vp.x + vp.w - 80.0, ry, 80.0, 30.0, 10.5, NORMAL, p.text_muted, TextAlign::Trailing);
        }
    });
    if let Some((id, enabled)) = toggled {
        state.push(SettingsCommand::ToggleRule { id, enabled });
    }
    cy += rules_view_h + 10.0;
    ui.text_row("自定义排除（每行一条：目录名或路径前缀）", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 4.0;
    text_edit_multi(ui, exclusions_id(), &mut state.exclusions, ix, cy, inner_w, edit_h, "");
    cy += edit_h + 8.0;
    ui.text_row("白名单（每行一条路径前缀，优先级高于排除规则）", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 4.0;
    text_edit_multi(ui, whitelist_id(), &mut state.whitelist, ix, cy, inner_w, edit_h, "");
    cy += edit_h + 10.0;
    let (save, _) = draw_button(ui, action_id("save_rules"), ix, cy, "保存规则", ButtonStyle::Primary, Some(IconSlot::ButtonSaveBrand), true);
    if save {
        state.push(SettingsCommand::SaveRules {
            extra: state.exclusions.text(),
            whitelist: state.whitelist.text(),
            explicit: true,
        });
    }
    y + h + GAP
}

fn tab_capture(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let ix = x + CARD_PAD;
    let extra_btn = if model.has_record_manager { BUTTON_H + 10.0 } else { 0.0 };
    let h = CARD_PAD
        + 28.0
        + 10.0
        + 18.0
        + 6.0
        + EDITOR_H
        + 4.0
        + 16.0
        + 10.0
        + 18.0
        + 6.0
        + EDITOR_H
        + 4.0
        + 16.0
        + 10.0
        + 28.0
        + 12.0
        + BUTTON_H
        + extra_btn
        + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Capture.icon_slot(), "截图与录屏", ix, cy);
    cy += 28.0 + 10.0;
    ui.text_row("截图保存目录", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 6.0;
    let pick_w = 30.0;
    let edit_w = (inner_w - pick_w - 6.0).clamp(160.0, 520.0);
    text_edit_line(ui, screenshot_dir_id(), &mut state.screenshot_dir, ix, cy, edit_w, "留空使用默认目录");
    let pick_r = Rect::new(ix + edit_w + 6.0, cy, pick_w, EDITOR_H);
    if ui.icon_button(action_id("pick_shot"), pick_r, IconSlot::ButtonFolderText, true).clicked {
        let (screenshot_dir, recording_dir, fps) = state.dirs_buffers();
        state.push(SettingsCommand::PickFolder { target: DirTarget::Screenshot, screenshot_dir, recording_dir, fps });
    }
    cy += EDITOR_H + 4.0;
    let def_s = format!("默认：{}", model.screenshot_default);
    ui.text_row(&elide(ui, &def_s, 11.0, NORMAL, inner_w), ix, cy, inner_w, 16.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += 16.0 + 10.0;
    ui.text_row("录屏保存目录", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 6.0;
    text_edit_line(ui, recording_dir_id(), &mut state.recording_dir, ix, cy, edit_w, "留空使用默认目录");
    let pick_r = Rect::new(ix + edit_w + 6.0, cy, pick_w, EDITOR_H);
    if ui.icon_button(action_id("pick_rec"), pick_r, IconSlot::ButtonFolderText, true).clicked {
        let (screenshot_dir, recording_dir, fps) = state.dirs_buffers();
        state.push(SettingsCommand::PickFolder { target: DirTarget::Recording, screenshot_dir, recording_dir, fps });
    }
    cy += EDITOR_H + 4.0;
    let def_r = format!("默认：{}", model.recording_default);
    ui.text_row(&elide(ui, &def_r, 11.0, NORMAL, inner_w), ix, cy, inner_w, 16.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += 16.0 + 10.0;
    let fps_title = "录屏帧率";
    let fps_label_w = ui.measure(fps_title, 12.0, NORMAL) + 10.0;
    track_label_fit(ui, state, fps_title, 12.0, NORMAL, fps_label_w - 10.0);
    ui.text_row(fps_title, ix, cy, fps_label_w, 28.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    let slider_w = (inner_w - fps_label_w).clamp(120.0, 420.0);
    let fps_label = format!("{} fps", state.local_fps);
    let mut frac = ((state.local_fps.clamp(15, 60) as f32) - 15.0) / 45.0;
    let changed = ui.slider(action_id("record_fps"), Rect::new(ix + fps_label_w, cy, slider_w, 28.0), &mut frac, Some(&fps_label)).changed;
    if changed {
        let fps = (15.0 + frac * 45.0).round().clamp(15.0, 60.0) as u32;
        if fps != state.local_fps {
            state.local_fps = fps;
            let (screenshot_dir, recording_dir, _) = state.dirs_buffers();
            state.push(SettingsCommand::SaveDirs { screenshot_dir, recording_dir, fps, explicit: false });
        }
    }
    cy += 28.0 + 12.0;
    let (save, _) = draw_button(ui, action_id("save_dirs"), ix, cy, "保存目录与帧率", ButtonStyle::Primary, Some(IconSlot::ButtonSaveBrand), true);
    if save {
        let (screenshot_dir, recording_dir, fps) = state.dirs_buffers();
        state.push(SettingsCommand::SaveDirs { screenshot_dir, recording_dir, fps, explicit: true });
    }
    if model.has_record_manager {
        cy += BUTTON_H + 10.0;
        let (open, _) = draw_button(ui, action_id("open_video_tab"), ix, cy, "最近一次录屏编辑", ButtonStyle::Secondary, Some(IconSlot::ButtonVideoText), true);
        state.last_video_tab_rect = Rect::new(ix, cy, 180.0, BUTTON_H);
        if open {
            state.tab = SettingsTab::VideoEditor;
            state.push(SettingsCommand::TabChanged(SettingsTab::VideoEditor));
        }
    }
    y + h + GAP
}

fn segment_x_spans(left: f32, width: f32, durations: &[f32]) -> Vec<(f32, f32)> {
    if durations.is_empty() || width <= 0.0 {
        return Vec::new();
    }
    let weights: Vec<f32> = durations.iter().map(|d| d.max(0.001)).collect();
    let total: f32 = weights.iter().sum::<f32>().max(0.001);
    let mut x = left;
    let mut spans = Vec::with_capacity(durations.len());
    for (i, w) in weights.iter().enumerate() {
        let right = if i + 1 == weights.len() {
            left + width
        } else {
            x + width * (w / total)
        };
        spans.push((x, right));
        x = right;
    }
    spans
}

fn timeline_ratio(t: f32, dur: f32) -> f32 {
    (t.clamp(0.0, dur.max(0.1)) / dur.max(0.1)).clamp(0.0, 1.0)
}

fn disabled_checkbox(ui: &mut Ui<'_, '_>, p: &Palette, x: f32, y: f32, label: &str) {
    let cy = y + 13.0;
    let box_rect = Rect::new(x, cy - 8.0, 16.0, 16.0);
    ui.glass(box_rect, 5.0, &p.material(Material::Control).faded(0.45));
    ui.draw_check_dim(box_rect, p);
    let tw = ui.measure(label, 12.5, NORMAL);
    let ty = Ui::vtop(y, 26.0, 12.5);
    ui.text(label, Rect::new(x + 22.0, ty, tw + 10.0, 18.0), 12.5, NORMAL, p.text_muted, TextAlign::Leading);
}

trait DimCheck {
    fn draw_check_dim(&mut self, box_rect: Rect, p: &Palette);
}

impl DimCheck for Ui<'_, '_> {
    fn draw_check_dim(&mut self, box_rect: Rect, p: &Palette) {
        let d = crate::icon::icon_def(IconSlot::CheckboxCheck);
        let c = d.color(p).scale_alpha(0.45);
        self.icon(d.icon, box_rect.x + 8.0, box_rect.y + 8.0, d.draw_size(), c);
    }
}

/// 绘制视频剪辑时间轴（顶部拖拽换序 + 片段独立裁剪 + 拖动定位）并上报拖拽命令。
fn draw_timeline(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    v: &VideoEditorView,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let strip_h = FILMSTRIP_HEIGHT + REORDER_BAND_HEIGHT;
    let outer = Rect::new(x, y, w.max(160.0), strip_h);
    state.last_timeline_rect = outer;
    let inner = outer.inset(2.0, 2.0);
    let band_rect = Rect::new(inner.x, inner.y, inner.w, REORDER_BAND_HEIGHT);
    let body_rect = Rect::new(inner.x, band_rect.bottom(), inner.w, inner.h - REORDER_BAND_HEIGHT);
    let durations: Vec<f32> = v.clips.iter().map(VideoClipView::effective_duration).collect();
    let spans = segment_x_spans(inner.x, inner.w, &durations);
    let total = v.total_duration().max(0.1);
    let it = ui.interact(timeline_id(), outer, true);

    // 命中判定放在绘制前，按当前指针更新拖拽状态。
    let pointer = it.pointer;
    if state.timeline_drag.is_none() && it.hovered && it.pressed_this_frame {
        if let Some((px, py)) = pointer {
            if band_rect.contains(px, py) {
                if let Some(idx) = spans
                    .iter()
                    .enumerate()
                    .position(|(i, &(a, b))| px >= a && (px < b || (i + 1 == spans.len() && px <= b + 0.5)))
                {
                    let clip = &v.clips[idx];
                    state.timeline_drag = Some(TimelineDrag {
                        kind: TimelineDragKind::Reorder,
                        clip_id: clip.id,
                        origin_x: px,
                        origin_in: clip.source_in,
                        origin_out: clip.source_out,
                        px_per_sec: 1.0,
                    });
                }
            } else if body_rect.contains(px, py) {
                if let Some(idx) = spans.iter().position(|&(a, b)| px >= a && px <= b) {
                    let (x0, x1) = spans[idx];
                    let clip = &v.clips[idx];
                    let near_left = px - x0 <= 12.0;
                    let near_right = x1 - px <= 12.0;
                    let kind = if near_left && (!near_right || px - x0 <= x1 - px) {
                        TimelineDragKind::Start
                    } else if near_right {
                        TimelineDragKind::End
                    } else {
                        TimelineDragKind::Scrub
                    };
                    let seg_dur = clip.effective_duration().max(0.05);
                    let px_per_sec = ((x1 - x0).max(1.0) / seg_dur).max(0.01);
                    state.timeline_drag = Some(TimelineDrag {
                        kind,
                        clip_id: clip.id,
                        origin_x: px,
                        origin_in: clip.source_in,
                        origin_out: clip.source_out,
                        px_per_sec,
                    });
                }
            }
        }
    }

    // 绘制背景与片段。
    ui.fill_rounded(outer, 10.0, p.surface_alt);
    let dragged_id = state
        .timeline_drag
        .as_ref()
        .filter(|d| d.kind == TimelineDragKind::Reorder)
        .map(|d| d.clip_id);
    let any_frames = v.filmstrips.iter().any(|f| !f.frames.is_empty());
    for (i, clip) in v.clips.iter().enumerate() {
        let Some(&(x0, x1)) = spans.get(i) else {
            continue;
        };
        let color = if i % 2 == 0 { TAG_YELLOW } else { TAG_GREEN };
        let seg_rect = Rect::new(x0, inner.y, (x1 - x0).max(0.0), inner.h);
        let seg_body = Rect::new(x0, body_rect.y, (x1 - x0).max(0.0), body_rect.h);
        let frames = v.filmstrips.iter().find(|f| f.path == clip.path).map(|f| f.frames.as_slice()).unwrap_or(&[]);
        if frames.is_empty() {
            let shade = Color::premul(255, 255, 255, if i % 2 == 0 { 8 } else { 4 });
            ui.fill_rounded(seg_body, 0.0, shade);
        } else {
            let dur = clip.info_duration.max(0.1);
            let in_t = clip.source_in.clamp(0.0, dur);
            let out_t = clip.source_out.clamp(in_t, dur);
            let seg_dur = (out_t - in_t).max(0.001);
            let n = frames.len();
            let mut cursor = x0;
            let rt = ui.canvas.rt;
            for (j, frame) in frames.iter().enumerate() {
                let t0 = dur * j as f32 / n as f32;
                let t1 = dur * (j + 1) as f32 / n as f32;
                let a = t0.max(in_t);
                let b = t1.min(out_t);
                if b <= a + 1e-4 {
                    continue;
                }
                let cw = (x1 - x0) * ((b - a) / seg_dur);
                let cell = Rect::new(cursor, seg_body.y, cw, seg_body.h);
                if cell.w > 0.5 {
                    let uv = ImageUv::cover(frame.width as f32, frame.height as f32, cell.w, cell.h);
                    state.images.draw(rt, frame, cell, uv, 1.0);
                }
                cursor += cw;
            }
        }
        let stroke_w = if dragged_id == Some(clip.id) { 2.5 } else { 2.0 };
        ui.stroke_rounded(seg_rect, 3.0, color, stroke_w);
        let band = Rect::new(x0, band_rect.y, (x1 - x0).max(0.0), band_rect.h);
        ui.fill_rounded(band, 2.0, Color::premul(color.r, color.g, color.b, 40));
        if band.w > 18.0 {
            let cx = band.x + band.w * 0.5;
            let cy = band.y + band.h * 0.5;
            for dx in [-5.0_f32, 0.0, 5.0] {
                for dy in [-2.5_f32, 2.5] {
                    ui.ellipse_fill(cx + dx, cy + dy, 1.1, 1.1, color);
                }
            }
        }
        let handle_w = 10.0_f32.min(((x1 - x0) * 0.5 - 1.0).max(3.0));
        for left_side in [true, false] {
            let hx = if left_side { x0 + 1.0 } else { (x1 - handle_w - 1.0).max(x0 + 1.0) };
            let hr = Rect::new(hx, seg_body.y + 1.0, handle_w, (seg_body.h - 2.0).max(4.0));
            let white = Color::from_rgb(245, 248, 255);
            ui.fill_rounded(hr, 3.0, white);
            ui.stroke_rounded(hr, 3.0, color, 1.0);
            let gx = hr.x + hr.w * 0.5;
            let gy = hr.y + hr.h * 0.5;
            ui.line(gx, gy - 6.0, gx, gy + 6.0, color, 2.0);
        }
    }
    if !any_frames && !v.clips.is_empty() {
        let msg = "正在生成缩略图…";
        let mw = ui.measure(msg, 10.5, NORMAL);
        ui.text_row(msg, body_rect.x + (body_rect.w - mw) * 0.5, body_rect.y, mw + 4.0, body_rect.h, 10.5, NORMAL, p.text_muted, TextAlign::Leading);
    }
    // 播放头：黑色粗底线 + 黄色细线 + 顶部提手。
    let play_x = (inner.x + timeline_ratio(v.play_time, total) * inner.w).clamp(inner.x, inner.right());
    ui.line(play_x, inner.y, play_x, inner.bottom(), Color::premul(0, 0, 0, 130), 4.0);
    ui.line(play_x, inner.y, play_x, inner.bottom(), PLAYHEAD_COLOR, 2.0);
    let knob_x = play_x.clamp(inner.x + 6.0, (inner.right() - 6.0).max(inner.x + 6.0));
    let knob = Rect::new(knob_x - 6.0, inner.y, 12.0, 8.0);
    ui.fill_rounded(knob, 3.0, PLAYHEAD_COLOR);
    ui.stroke_rounded(knob, 3.0, Color::premul(0, 0, 0, 140), 1.0);

    // 处理拖拽/释放。
    if let Some(drag) = state.timeline_drag.clone() {
        if ui.input.pointer_down {
            if let Some((px, _)) = ui.pointer_content() {
                match drag.kind {
                    TimelineDragKind::Scrub => {
                        let fx = ((px - inner.x) / inner.w.max(1.0)).clamp(0.0, 1.0);
                        let t = fx * total;
                        if (t - v.play_time).abs() > 0.004 {
                            state.push(SettingsCommand::VideoScrub { time: t });
                        }
                    }
                    TimelineDragKind::Start | TimelineDragKind::End => {
                        let delta = (px - drag.origin_x) / drag.px_per_sec;
                        if let Some(clip) = v.clips.iter().find(|c| c.id == drag.clip_id) {
                            let max_dur = clip.info_duration.max(0.0);
                            let min_len = MIN_SEGMENT_SECS.min(drag.origin_out.max(0.0) * 0.5);
                            let (new_in, new_out) = match drag.kind {
                                TimelineDragKind::Start => {
                                    let ni = (drag.origin_in + delta).clamp(0.0, (drag.origin_out - min_len).max(0.0));
                                    (ni, drag.origin_out)
                                }
                                TimelineDragKind::End => {
                                    let max_out = max_dur.max(drag.origin_out);
                                    let no = (drag.origin_out + delta).clamp((drag.origin_in + min_len).min(max_out), max_out);
                                    (drag.origin_in, no)
                                }
                                _ => (drag.origin_in, drag.origin_out),
                            };
                            if (clip.source_in - new_in).abs() > 0.0005 || (clip.source_out - new_out).abs() > 0.0005 {
                                state.push(SettingsCommand::VideoSetTrim {
                                    clip_id: drag.clip_id,
                                    source_in: new_in,
                                    source_out: new_out,
                                });
                            }
                        }
                    }
                    TimelineDragKind::Reorder => {
                        let cur_spans = segment_x_spans(inner.x, inner.w, &durations);
                        if let Some(idx) = v.clips.iter().position(|c| c.id == drag.clip_id) {
                            if idx + 1 < cur_spans.len() && px > (cur_spans[idx + 1].0 + cur_spans[idx + 1].1) * 0.5 {
                                state.push(SettingsCommand::VideoMoveClip { clip_id: drag.clip_id, index: idx + 1 });
                            } else if idx > 0 && px < (cur_spans[idx - 1].0 + cur_spans[idx - 1].1) * 0.5 {
                                state.push(SettingsCommand::VideoMoveClip { clip_id: drag.clip_id, index: idx - 1 });
                            }
                        }
                    }
                }
            }
            let cursor = match drag.kind {
                TimelineDragKind::Reorder => CursorKind::SizeAll,
                TimelineDragKind::Start | TimelineDragKind::End => CursorKind::ResizeHorizontal,
                TimelineDragKind::Scrub => CursorKind::Arrow,
            };
            ui.state.cursor = cursor;
        } else {
            let drag = state.timeline_drag.take();
            if let Some(drag) = drag {
                let t = v.play_time.clamp(0.0, total);
                match drag.kind {
                    TimelineDragKind::Reorder | TimelineDragKind::Start | TimelineDragKind::End => {
                        state.push(SettingsCommand::VideoScrub { time: t });
                    }
                    TimelineDragKind::Scrub => {}
                }
            }
        }
    } else if it.hovered {
        if let Some((px, py)) = ui.pointer_content() {
            if band_rect.contains(px, py) {
                ui.state.cursor = CursorKind::SizeAll;
            } else if body_rect.contains(px, py) {
                let near_handle = spans.iter().any(|&(a, b)| px >= a && px <= b && (px - a <= 12.0 || b - px <= 12.0));
                if near_handle {
                    ui.state.cursor = CursorKind::ResizeHorizontal;
                }
            }
        }
    }
    strip_h
}

fn tab_video(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let ix = x + CARD_PAD;
    let mut y = y;

    // 工具栏：摘要 + 选择/更换/添加视频按钮
    let summary = match &model.video {
        Some(v) if v.clip_count() == 1 => v.primary_name(),
        Some(v) => format!("{} 个片段 · 共 {:.1} 秒", v.clip_count(), v.total_duration()),
        None => "尚未载入视频".to_string(),
    };
    let tool_h = 32.0;
    let video_title = "视频编辑";
    let video_title_w = ui.measure(video_title, 14.5, SEMI);
    ui.text_row(video_title, ix, y + 2.0, video_title_w + 4.0, 28.0, 14.5, SEMI, p.text, TextAlign::Leading);
    let summary_x = ix + video_title_w + 12.0;
    if model.video.is_some() {
        let add_w = button_width(ui, "添加视频", Some(IconSlot::ButtonPlusText));
        let rep_w = button_width(ui, "更换视频", None);
        let rep_x = x + w - rep_w;
        let add_x = rep_x - 8.0 - add_w;
        if ui.button(action_id("video_append"), Rect::new(add_x, y + 1.0, add_w, BUTTON_H), "添加视频", ButtonStyle::Secondary, Some(IconSlot::ButtonPlusText), true).clicked {
            state.push(SettingsCommand::VideoPick { append: true });
        }
        if ui.button(action_id("video_replace"), Rect::new(rep_x, y + 1.0, rep_w, BUTTON_H), "更换视频", ButtonStyle::Ghost, None, true).clicked {
            state.push(SettingsCommand::VideoPick { append: false });
        }
        let sum_avail = (add_x - 12.0 - summary_x).max(40.0);
        let sum = elide(ui, &summary, 11.0, NORMAL, sum_avail);
        ui.text_row(&sum, summary_x, y + 2.0, sum_avail, 28.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    } else {
        let pick_w = button_width(ui, "选择视频", Some(IconSlot::ButtonFolderBrand));
        if ui.button(action_id("video_pick_toolbar"), Rect::new(x + w - pick_w, y + 1.0, pick_w, BUTTON_H), "选择视频", ButtonStyle::Primary, Some(IconSlot::ButtonFolderBrand), true).clicked {
            state.push(SettingsCommand::VideoPick { append: false });
        }
        let sum_avail = (ix + inner_w - pick_w - 12.0 - summary_x).max(40.0);
        let sum = elide(ui, &summary, 11.0, NORMAL, sum_avail);
        ui.text_row(&sum, summary_x, y + 2.0, sum_avail, 28.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    }
    y += tool_h + 8.0;

    let Some(v) = model.video.as_ref() else {
        let desc = "支持 MP4 / MOV / AVI / WMV / MKV 等常见格式，可一次多选视频按顺序拼接，并裁剪导出 MP4 或 GIF。";
        let dh = wrapped_height(ui, desc, inner_w, 11.5, NORMAL);
        let err = model.video_error.clone();
        let eh = err.as_ref().map(|e| 8.0 + wrapped_height(ui, &format!("载入失败：{e}"), inner_w, 11.5, NORMAL)).unwrap_or(0.0);
        let h = CARD_PAD + 18.0 + 36.0 + 8.0 + 22.0 + 4.0 + dh + 12.0 + BUTTON_H + eh + 16.0 + CARD_PAD;
        card(ui, p, x, y, w, h);
        let mut cy = y + CARD_PAD + 18.0;
        let chip = Rect::new(x + (w - 36.0) * 0.5, cy, 36.0, 36.0);
        ui.glass(chip, 10.0, &p.glass.control_active);
        let dd = crate::icon::icon_def(SettingsTab::VideoEditor.icon_slot());
        ui.icon(dd.icon, chip.x + 18.0, chip.y + 18.0, dd.draw_size(), p.accent);
        cy += 36.0 + 8.0;
        let t = "选择本地视频开始编辑";
        let tw = ui.measure(t, 14.0, SEMI);
        ui.text_row(t, x + (w - tw) * 0.5, cy, tw + 4.0, 22.0, 14.0, SEMI, p.text, TextAlign::Leading);
        cy += 22.0 + 4.0;
        ui.text_wrapped(desc, Rect::new(ix, cy, inner_w, dh), 11.5, NORMAL, p.text_secondary, TextAlign::Center);
        cy += dh + 12.0;
        let bw = button_width(ui, "选择视频文件", Some(IconSlot::ButtonFolderBrand));
        if ui.button(action_id("video_pick_empty"), Rect::new(x + (w - bw) * 0.5, cy, bw, BUTTON_H), "选择视频文件", ButtonStyle::Primary, Some(IconSlot::ButtonFolderBrand), true).clicked {
            state.push(SettingsCommand::VideoPick { append: false });
        }
        cy += BUTTON_H;
        if let Some(e) = err {
            cy += 8.0;
            let msg = format!("载入失败：{e}");
            let mh = wrapped_height(ui, &msg, inner_w, 11.5, NORMAL);
            ui.text_wrapped(&msg, Rect::new(ix, cy, inner_w, mh), 11.5, NORMAL, p.danger, TextAlign::Center);
        }
        return y + h + GAP;
    };

    // 卡片 1：预览 + 时间轴 + 播放控制 + 媒体信息
    let preview_h = 180.0_f32.min((inner_w * 0.5).max(120.0));
    let timeline_h = FILMSTRIP_HEIGHT + REORDER_BAND_HEIGHT;
    let clip_count = v.clip_count();
    let has_info = v.info_width > 0 && v.info_height > 0;
    let badges_block = if has_info { 22.0 + 8.0 } else { 0.0 };
    let hint = if clip_count > 1 {
        "拖动片段顶部点阵手柄可整段左右换序（黄/绿边框区分相邻片段）；拖动每个片段两端手柄独立裁剪头尾；将播放指针停在片段内点「剪断」可拆分为两段；拖动缩略图空白处定位预览；GIF 导出最长 30 秒且不包含音轨。"
    } else {
        "拖动缩略图两端手柄裁剪头尾；将播放指针停在片段内点「剪断」可拆分为两段；拖动缩略图空白处定位预览；GIF 导出最长 30 秒且不包含音轨。"
    };
    let hint_h = wrapped_height(ui, hint, inner_w, 10.5, NORMAL);
    let h1 = CARD_PAD
        + preview_h
        + 8.0
        + timeline_h
        + 6.0
        + 28.0
        + 8.0
        + badges_block
        + hint_h
        + 6.0
        + BUTTON_H
        + CARD_PAD;
    card(ui, p, x, y, w, h1);
    let mut cy = y + CARD_PAD;
    let prev_rect = Rect::new(ix, cy, inner_w, preview_h);
    ui.fill_rounded(prev_rect, 8.0, p.surface_alt);
    if let Some(frame) = &v.preview {
        let fw = frame.width as f32;
        let fh = frame.height as f32;
        if fw > 0.0 && fh > 0.0 {
            let scale = (prev_rect.w / fw).min(prev_rect.h / fh).clamp(0.01, 4.0);
            let dw = fw * scale;
            let dh = fh * scale;
            let dest = Rect::new(
                prev_rect.x + (prev_rect.w - dw) * 0.5,
                prev_rect.y + (prev_rect.h - dh) * 0.5,
                dw,
                dh,
            );
            let rt = ui.canvas.rt;
            state.images.draw(rt, frame, dest, ImageUv::FULL, 1.0);
        }
    } else {
        ui.glass(prev_rect, 8.0, &p.glass.recessed);
        let msg = "无预览";
        let mw = ui.measure(msg, 12.0, NORMAL);
        ui.text_row(msg, prev_rect.x + (prev_rect.w - mw) * 0.5, prev_rect.y, mw + 4.0, prev_rect.h, 12.0, NORMAL, p.text_muted, TextAlign::Leading);
    }
    cy += preview_h + 8.0;
    draw_timeline(ui, state, p, v, ix, cy, inner_w);
    cy += timeline_h + 6.0;
    // 播放/剪断/时间
    let playing = v.playing;
    let play_label = if playing { "暂停预览" } else { "播放预览" };
    let play_icon = if playing { IconSlot::ButtonStopText } else { IconSlot::ButtonPlayText };
    let play_w = pill_width(ui, play_label, Some(play_icon));
    let play_r = Rect::new(ix, cy, play_w, 28.0);
    state.last_video_play_rect = play_r;
    if ui.pill(action_id("video_play"), play_r, play_label, Some(play_icon), playing).clicked {
        state.push(SettingsCommand::VideoPlayToggle);
    }
    let split_w = button_width(ui, "剪断", None);
    let split_r = Rect::new(play_r.right() + 8.0, cy - 1.0, split_w, BUTTON_H);
    state.last_video_split_rect = split_r;
    if ui.button(action_id("video_split"), split_r, "剪断", ButtonStyle::Secondary, None, v.can_split).clicked && v.can_split {
        state.push(SettingsCommand::VideoSplit);
    }
    let mut lx = split_r.right() + 10.0;
    let time_text = format!("{:.1}s / {:.1}s", v.play_time.clamp(0.0, v.total_duration().max(0.1)), v.total_duration().max(0.1));
    let time_w = ui.measure(&time_text, 10.5, NORMAL);
    ui.text_row(&time_text, lx, cy, time_w + 4.0, 28.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
    lx += time_w + 10.0;
    let exp_text = format!("导出时长 {:.1} 秒", v.total_duration().max(0.0));
    let exp_w = (ix + inner_w - lx).max(20.0);
    let exp_s = elide(ui, &exp_text, 10.5, NORMAL, exp_w);
    ui.text_row(&exp_s, lx, cy, exp_w, 28.0, 10.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += 28.0 + 8.0;
    if has_info {
        let mut badges: Vec<(String, BadgeTone)> = Vec::new();
        if clip_count > 1 {
            badges.push((format!("{clip_count} 个片段"), BadgeTone::Accent));
        }
        badges.push((format!("{}×{}", v.info_width, v.info_height), BadgeTone::Neutral));
        badges.push((format!("{:.1} 秒", v.total_duration().max(0.1)), BadgeTone::Neutral));
        badges.push((format!("{:.0} fps", v.info_fps.max(1.0)), BadgeTone::Muted));
        badges.push((
            if v.info_has_audio { "含音轨" } else { "无音轨" }.to_string(),
            if v.info_has_audio { BadgeTone::Success } else { BadgeTone::Muted },
        ));
        let sizes: Vec<(f32, f32)> = badges
            .iter()
            .map(|(t, _)| (ui.measure(t, 11.0, NORMAL) + 18.0, 22.0))
            .collect();
        let (rects, _) = flow_layout(&sizes, inner_w, 5.0, 5.0);
        for (i, (t, tone)) in badges.iter().enumerate() {
            ui.badge_at(ix + rects[i].x, cy, 22.0, t, *tone);
        }
        cy += 22.0 + 8.0;
    }
    ui.text_wrapped(hint, Rect::new(ix, cy, inner_w, hint_h), 10.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += hint_h + 6.0;
    let open_label = if clip_count > 1 { "打开首个片段" } else { "打开原文件" };
    let ow = button_width(ui, open_label, None);
    if ui.button(action_id("video_open"), Rect::new(ix, cy, ow, BUTTON_H), open_label, ButtonStyle::Ghost, None, true).clicked {
        state.push(SettingsCommand::VideoOpen(VideoPathTarget::Primary));
    }
    let rw = button_width(ui, "所在文件夹", None);
    if ui.button(action_id("video_reveal"), Rect::new(ix + ow + 6.0, cy, rw, BUTTON_H), "所在文件夹", ButtonStyle::Ghost, None, true).clicked {
        state.push(SettingsCommand::VideoReveal(VideoPathTarget::Primary));
    }
    y += h1 + GAP;

    // 卡片 2：导出设置
    let gif = state.local_format_gif;
    let format_desc = if gif {
        format!(
            "画质分档控制调色板颜色数；最长 {:.0} 秒、长边上限 {}px，仅编码变化区域并合并静止帧以减小体积。",
            GIF_MAX_DURATION_SECS,
            GIF_MAX_DIMENSION
        )
    } else {
        "MP4 保持首段帧率与画幅；画质滑杆调节 H.264 码率，导出码率上限自动跟随原视频，避免裁剪或拼接后体积反而变大。".to_string()
    };
    let fdh = wrapped_height(ui, &format_desc, inner_w, 10.0, NORMAL);
    let too_long_h = if gif && v.gif_too_long {
        let msg = format!(
            "当前导出时长 {:.1} 秒，超过 GIF 最长 {:.0} 秒限制；请拖动片段两端手柄缩短范围或改用 MP4。",
            v.export_secs,
            GIF_MAX_DURATION_SECS
        );
        4.0 + wrapped_height(ui, &msg, inner_w, 11.5, NORMAL)
    } else {
        0.0
    };
    let gif_row_h = if gif { 18.0 + 6.0 + 24.0 + 6.0 } else { 0.0 };
    let err_h = v.error.as_ref().map(|e| 6.0 + wrapped_height(ui, e, inner_w, 11.0, NORMAL)).unwrap_or(0.0);
    let out_h = v
        .last_output
        .as_ref()
        .map(|_| 6.0 + 18.0 + 6.0 + BUTTON_H)
        .unwrap_or(0.0);
    let export_row_h = if v.exporting { 24.0 } else { BUTTON_H };
    let h2 = CARD_PAD
        + 28.0
        + 6.0
        + 16.0
        + 6.0
        + 28.0
        + 8.0
        + 16.0
        + 4.0
        + 24.0
        + 6.0
        + gif_row_h
        + fdh
        + too_long_h
        + 8.0
        + 28.0
        + 10.0
        + export_row_h
        + err_h
        + out_h
        + CARD_PAD;
    card(ui, p, x, y, w, h2);
    cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::SettingsNavCapture, "导出设置", ix, cy);
    cy += 28.0 + 6.0;
    ui.text_row("导出格式", ix, cy, inner_w, 16.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += 16.0 + 6.0;
    let fmt_items = vec![
        ("MP4".to_string(), Some(IconSlot::ButtonVideoText), !gif),
        ("GIF".to_string(), Some(IconSlot::RowImage), gif),
    ];
    let (fmt_clicked, fmt_bottom) = pill_row(ui, state, "video_format", &fmt_items, ix, cy, inner_w);
    let fmt_sizes: Vec<(f32, f32)> = fmt_items
        .iter()
        .map(|(label, icon, _)| (pill_width(ui, label, *icon), 28.0))
        .collect();
    let (fmt_rects, _) = flow_layout(&fmt_sizes, inner_w, 6.0, 6.0);
    state.last_video_format_rects = fmt_rects
        .iter()
        .enumerate()
        .map(|(i, r)| (i == 1, r.translate(ix, cy)))
        .collect();
    if let Some(i) = fmt_clicked {
        let g = i == 1;
        state.local_format_gif = g;
        state.push(SettingsCommand::VideoSetFormat { gif: g });
    }
    cy = fmt_bottom.max(cy + 28.0) + 8.0;
    let q = state.local_quality;
    let q_label = format!("导出画质 {q}%");
    ui.text_row(&q_label, ix, cy, inner_w, 16.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += 16.0 + 4.0;
    let mut q_frac = ((q.clamp(1, 100) as f32) - 1.0) / 99.0;
    let mut q_changed = ui.slider(action_id("video_quality"), Rect::new(ix, cy, inner_w.min(460.0), 24.0), &mut q_frac, None).changed;
    if q_changed {
        let nq = (1.0 + q_frac * 99.0).round().clamp(1.0, 100.0) as u8;
        if nq != state.local_quality {
            state.local_quality = nq;
            state.push(SettingsCommand::VideoSetQuality(nq));
        } else {
            q_changed = false;
        }
    }
    let _ = q_changed;
    cy += 24.0 + 6.0;
    if gif {
        let gf = state.local_gif_fps;
        let g_label = format!("GIF 帧率 {gf} fps");
        ui.text_row(&g_label, ix, cy, inner_w, 18.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
        cy += 18.0 + 6.0;
        let mut f_frac = ((gf.clamp(5, 30) as f32) - 5.0) / 25.0;
        if ui.slider(action_id("video_gif_fps"), Rect::new(ix, cy, inner_w.min(460.0), 24.0), &mut f_frac, None).changed {
            let nf = (5.0 + f_frac * 25.0).round().clamp(5.0, 30.0) as u32;
            if nf != state.local_gif_fps {
                state.local_gif_fps = nf;
                state.push(SettingsCommand::VideoSetGifFps(nf));
            }
        }
        cy += 24.0 + 6.0;
    }
    ui.text_wrapped(&format_desc, Rect::new(ix, cy, inner_w, fdh), 10.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += fdh + too_long_h;
    if gif && v.gif_too_long {
        let msg = format!(
            "当前导出时长 {:.1} 秒，超过 GIF 最长 {:.0} 秒限制；请拖动片段两端手柄缩短范围或改用 MP4。",
            v.export_secs,
            GIF_MAX_DURATION_SECS
        );
        let mh = wrapped_height(ui, &msg, inner_w, 11.5, NORMAL);
        ui.text_wrapped(&msg, Rect::new(ix, cy, inner_w, mh), 11.5, NORMAL, p.danger, TextAlign::Leading);
    }
    cy += 8.0;
    if gif {
        disabled_checkbox(ui, p, ix, cy, "排除音轨（GIF 无音轨）");
    } else if v.info_has_audio {
        let mut exclude = !state.local_include_audio;
        let r = Rect::new(ix, cy + 1.0, inner_w, 26.0);
        if ui.checkbox(action_id("video_exclude_audio"), r, &mut exclude, "排除音轨（仅导出画面）").changed {
            state.local_include_audio = !exclude;
            state.push(SettingsCommand::VideoSetIncludeAudio(state.local_include_audio));
        }
    } else {
        disabled_checkbox(ui, p, ix, cy, "原视频无音轨");
    }
    cy += 28.0 + 10.0;
    if v.exporting {
        ui.text_row("正在后台导出，请稍候…", ix, cy, inner_w, 24.0, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
        cy += 24.0;
    } else {
        let label = match (gif, clip_count > 1) {
            (false, true) => "合并导出 MP4",
            (false, false) => "导出 MP4",
            (true, true) => "合并导出 GIF",
            (true, false) => "导出 GIF",
        };
        let can_export = !(gif && v.gif_too_long);
        let (export, _) = draw_button(ui, action_id("video_export"), ix, cy, label, ButtonStyle::Primary, Some(IconSlot::ButtonDownloadBrand), can_export);
        if export && can_export {
            state.push(SettingsCommand::VideoExport);
        }
        cy += BUTTON_H;
    }
    if let Some(err) = &v.error {
        cy += 6.0;
        let eh = wrapped_height(ui, err, inner_w, 11.0, NORMAL);
        ui.text_wrapped(err, Rect::new(ix, cy, inner_w, eh), 11.0, NORMAL, p.danger, TextAlign::Leading);
        cy += eh;
    }
    if let Some(out) = &v.last_output {
        cy += 6.0;
        let line = format!("已导出：{out}");
        ui.text_row(&elide(ui, &line, 10.5, NORMAL, inner_w), ix, cy, inner_w, 18.0, 10.5, NORMAL, p.success, TextAlign::Leading);
        cy += 18.0 + 6.0;
        let ow = button_width(ui, "打开导出文件", None);
        if ui.button(action_id("video_open_out"), Rect::new(ix, cy, ow, BUTTON_H), "打开导出文件", ButtonStyle::Secondary, None, true).clicked {
            state.push(SettingsCommand::VideoOpen(VideoPathTarget::LastOutput));
        }
        let rw = button_width(ui, "所在文件夹", None);
        if ui.button(action_id("video_reveal_out"), Rect::new(ix + ow + 6.0, cy, rw, BUTTON_H), "所在文件夹", ButtonStyle::Ghost, None, true).clicked {
            state.push(SettingsCommand::VideoReveal(VideoPathTarget::LastOutput));
        }
    }
    y + h2 + GAP
}

/// 接收确认提示文案；窗口高度估算与绘制共用同一份文案，避免字体换行估算不一致。
fn incoming_hint_text(inv: &DropIncomingView, is_text: bool) -> &'static str {
    if is_text {
        if inv.pin_required {
            "已启用 PIN 保护；接受后将复制文字到剪贴板；文字消息为一次性接收，不会保存到接收目录。"
        } else {
            "接受后将复制文字到剪贴板；文字消息为一次性接收，不会保存到接收目录。"
        }
    } else if inv.pin_required {
        "已启用 PIN 保护：发送方需输入本机 PIN 才能完成传输。"
    } else {
        "接受后文件将保存到本机接收目录；不会自动打开或执行收到的文件。"
    }
}

fn estimated_wrapped_height(text: &str, width: f32, size: f32) -> f32 {
    let mut lines = 0usize;
    for para in text.split('\n') {
        let tw: f32 = para
            .chars()
            .map(|c| if c.is_ascii() { size * 0.68 } else { size * 1.12 })
            .sum();
        let n = ((tw + 2.0) / width.max(1.0)).ceil().max(1.0) as usize;
        lines += n;
    }
    lines.max(1) as f32 * size * 1.55 + 2.0
}

/// 按内容自然高度计算紧凑对话框尺寸（逻辑 DIP）：窗口高度贴合内容，不留下大块空背景。
pub fn incoming_dialog_size(inv: &DropIncomingView) -> (f32, f32) {
    const WIDTH: f32 = 640.0;
    const MARGIN: f32 = 10.0;
    let inner_w = (WIDTH - MARGIN * 2.0) - 32.0;
    let is_text = inv.text_preview.is_some() || inv.is_text_message;
    let detail_h = estimated_wrapped_height(&inv.sender_detail, inner_w, 11.0);
    let hint_h = estimated_wrapped_height(incoming_hint_text(inv, is_text), inner_w, 11.0);
    let body_h = if is_text {
        let preview_text = inv.text_preview.as_deref().unwrap_or("");
        let preview_inner_w = (inner_w - 24.0).max(60.0);
        let content_h = estimated_wrapped_height(preview_text, preview_inner_w, 11.5).max(16.0);
        let preview_box_h = (content_h + 20.0).clamp(58.0, 180.0);
        preview_box_h + 8.0 + 18.0
    } else {
        let files_shown = inv.files.len().min(5);
        let more_h = if inv.total_files > files_shown { 20.0 } else { 0.0 };
        8.0 + files_shown as f32 * 34.0 + more_h + 20.0 + 6.0
    };
    let card_h = 14.0
        + 28.0
        + 8.0
        + 20.0
        + 2.0
        + detail_h
        + 8.0
        + hint_h
        + 10.0
        + body_h
        + 12.0
        + BUTTON_H
        + 14.0;
    (WIDTH, (card_h + MARGIN * 2.0).ceil())
}

fn mix_rgb(base: (u8, u8, u8), tint: [u8; 4], t: f32) -> (u8, u8, u8) {
    let f = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
    (f(base.0, tint[0]), f(base.1, tint[1]), f(base.2, tint[2]))
}

/// 接收确认对话框专用玻璃材质：深浅主题都用低不透明度的强调色着色底板 + 轻微投影/模糊，
/// 不沿用常规主窗口较厚重的中性灰底板，避免紧缩小窗周围出现明显背景块。
fn modal_glass_spec(p: &Palette) -> MaterialSpec {
    let dark = p.is_dark();
    let a1 = p.accent.to_rgba8();
    let a2 = p.accent2.to_rgba8();
    // 卡片填满窗口后不再叠加外窗玻璃，因此把原先外窗+卡片两层叠加后的
    // 着色不透明度合到单张卡片上（深色顶 88/底 119，浅色顶 75/底 102），
    // 保持用户看到的低不透明度有色底板厚度不变，同时去掉最外圈边框容器。
    let (base, mix, top_a, bottom_a) = if dark {
        ((24, 46, 72), 0.30, 88, 119)
    } else {
        ((246, 252, 255), 0.14, 75, 102)
    };
    let top = mix_rgb(base, a1, mix);
    let bottom = mix_rgb(base, a2, mix);
    let factor = p.glass_opacity_factor();
    let scaled = |a: u8, f: f32| (a as f32 * f).round().clamp(0.0, 255.0) as u8;
    let top_a = scaled(top_a, factor);
    let bottom_a = scaled(bottom_a, factor);
    MaterialSpec {
        top: Color::premul(top.0, top.1, top.2, top_a),
        bottom: Color::premul(bottom.0, bottom.1, bottom.2, bottom_a),
        specular: if dark { Color::white_a(10) } else { Color::white_a(18) },
        rim_a: Color::premul(a1[0], a1[1], a1[2], if dark { 104 } else { 90 }),
        rim_b: Color::premul(a2[0], a2[1], a2[2], if dark { 48 } else { 40 }),
        inner_glow: Color::premul(a1[0], a1[1], a1[2], if dark { 10 } else { 12 }),
        tint: Color::TRANSPARENT,
        shadow: ShadowSpec::NONE,
        bevel: 1.0,
        sheen_frac: 0.12,
        sheen_cap: 18.0,
        inset: false,
        glass: true,
    }
}

fn modal_recessed_spec(p: &Palette) -> MaterialSpec {
    let dark = p.is_dark();
    let a1 = p.accent.to_rgba8();
    let base = if dark { (16, 34, 56) } else { (255, 255, 255) };
    let top = mix_rgb(base, a1, if dark { 0.10 } else { 0.04 });
    let bottom = mix_rgb(base, a1, if dark { 0.06 } else { 0.02 });
    let factor = p.glass_opacity_factor();
    let scaled = |a: u8, f: f32| (a as f32 * f).round().clamp(0.0, 255.0) as u8;
    let (top_a, bottom_a) = if dark { (42, 32) } else { (88, 64) };
    let top_a = scaled(top_a, factor);
    let bottom_a = scaled(bottom_a, factor);
    MaterialSpec {
        top: Color::premul(top.0, top.1, top.2, top_a),
        bottom: Color::premul(bottom.0, bottom.1, bottom.2, bottom_a),
        specular: Color::TRANSPARENT,
        rim_a: Color::premul(a1[0], a1[1], a1[2], if dark { 46 } else { 54 }),
        rim_b: Color::white_a(if dark { 22 } else { 70 }),
        inner_glow: Color::TRANSPARENT,
        tint: Color::TRANSPARENT,
        shadow: ShadowSpec::NONE,
        bevel: 1.0,
        sheen_frac: 0.0,
        sheen_cap: 0.0,
        inset: true,
        glass: true,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_drop_incoming_modal(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    inv: &DropIncomingView,
    width: f32,
    height: f32,
    esc_pressed: bool,
) {
    // 窗口已按内容收缩为紧凑小窗：只保留一张填满窗口的接收卡片，不再在外面
    // 叠加额外的边框容器；窗口尺寸仍由 incoming_dialog_size 固定。
    let inner_w = (width - 32.0).max(120.0);
    let is_text = inv.text_preview.is_some() || inv.is_text_message;
    let title = if is_text { "收到文字消息" } else { "接收文件请求" };
    let detail_h = wrapped_height(ui, &inv.sender_detail, inner_w, 11.0, NORMAL);
    let hint = incoming_hint_text(inv, is_text);
    let hint_h = wrapped_height(ui, hint, inner_w, 11.0, NORMAL);
    let card_h = height.max(1.0);
    let card_spec = modal_glass_spec(p);
    let recessed_spec = modal_recessed_spec(p);
    ui.glass(Rect::new(0.0, 0.0, width, card_h), 14.0, &card_spec);
    let ix = 16.0;
    let mut cy = 14.0;
    let d = crate::icon::icon_def(IconSlot::SettingsNavDrop);
    ui.glass(Rect::new(ix, cy, 28.0, 28.0), 8.0, &p.glass.control_active);
    ui.icon(d.icon, ix + 14.0, cy + 14.0, d.draw_size(), p.accent);
    let remain = if inv.remaining_secs == 0 {
        "即将超时".to_string()
    } else {
        format!("剩余 {} 秒", inv.remaining_secs)
    };
    let remain_w = ui.measure(&remain, 11.0, NORMAL) + 18.0;
    ui.text_row(
        title,
        ix + 36.0,
        cy,
        (inner_w - 36.0 - remain_w - 8.0).max(40.0),
        28.0,
        15.0,
        SEMI,
        p.text,
        TextAlign::Leading,
    );
    let remain_tone = if inv.remaining_secs <= 10 {
        BadgeTone::Danger
    } else {
        BadgeTone::Warning
    };
    ui.badge_at(ix + inner_w - remain_w, cy + 3.0, 22.0, &remain, remain_tone);
    cy += 28.0 + 8.0;
    let sender = elide_raw(ui, &inv.sender_alias, 13.0, SEMI, inner_w);
    ui.text_row_raw(&sender, ix, cy, inner_w, 20.0, 13.0, SEMI, p.text, TextAlign::Leading);
    cy += 20.0 + 2.0;
    ui.text_wrapped(
        &inv.sender_detail,
        Rect::new(ix, cy, inner_w, detail_h),
        11.0,
        NORMAL,
        p.text_secondary,
        TextAlign::Leading,
    );
    cy += detail_h + 8.0;
    ui.text_wrapped(
        hint,
        Rect::new(ix, cy, inner_w, hint_h),
        11.0,
        NORMAL,
        p.text_secondary,
        TextAlign::Leading,
    );
    cy += hint_h + 10.0;

    let foot_y = card_h - 14.0 - BUTTON_H;
    if is_text {
        let preview_text = inv.text_preview.as_deref().unwrap_or("");
        let preview_inner_w = (inner_w - 24.0).max(60.0);
        let preview_content_h = wrapped_height_raw(ui, preview_text, preview_inner_w, 11.5, NORMAL).max(16.0);
        let meta_y = foot_y - 12.0 - 18.0;
        let preview_box_h = (meta_y - 8.0 - cy).clamp(44.0, 180.0);
        ui.glass(Rect::new(ix, cy, inner_w, preview_box_h), 10.0, &recessed_spec);
        let viewport = Rect::new(ix + 12.0, cy + 8.0, inner_w - 24.0, (preview_box_h - 16.0).max(8.0));
        ui.scroll_area(
            WidgetId::new("drop_incoming_text_scroll"),
            viewport,
            preview_content_h,
            |ui, rect| {
                ui.text_wrapped_raw(
                    preview_text,
                    Rect::new(rect.x, rect.y + 2.0, rect.w, preview_content_h),
                    11.5,
                    NORMAL,
                    p.text,
                    TextAlign::Leading,
                );
            },
        );
        cy += preview_box_h + 8.0;
        let size_label = inv
            .files
            .first()
            .map(|f| f.size_label.as_str())
            .unwrap_or(inv.total_size.as_str());
        let meta = format!("文字消息 · {size_label} · 一次性接收，不保存文件");
        let meta = elide(ui, &meta, 10.5, NORMAL, inner_w);
        ui.text_row(&meta, ix, cy, inner_w, 18.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
    } else {
        let file_row_h = 34.0;
        let files_shown = inv.files.len().min(5);
        let more_text = if inv.total_files > files_shown {
            format!("… 以及另外 {} 个文件", inv.total_files - files_shown)
        } else {
            String::new()
        };
        let more_h = if more_text.is_empty() { 0.0 } else { 20.0 };
        let summary = format!("共 {} 个文件 · {}", inv.total_files, inv.total_size);
        let files_h = 8.0 + files_shown as f32 * file_row_h + more_h + 20.0 + 6.0;
        ui.glass(Rect::new(ix, cy, inner_w, files_h), 10.0, &recessed_spec);
        let mut fy = cy + 8.0;
        for f in inv.files.iter().take(5) {
            let name = elide_raw(ui, &f.name, 12.0, NORMAL, inner_w - 24.0);
            ui.text_row_raw(&name, ix + 12.0, fy, inner_w - 24.0, 18.0, 12.0, NORMAL, p.text, TextAlign::Leading);
            let meta = if f.kind.is_empty() {
                f.size_label.clone()
            } else {
                format!("{} · {}", f.kind, f.size_label)
            };
            let meta = elide(ui, &meta, 10.5, NORMAL, inner_w - 24.0);
            ui.text_row(&meta, ix + 12.0, fy + 17.0, inner_w - 24.0, 15.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
            fy += file_row_h;
        }
        if !more_text.is_empty() {
            ui.text_row(&more_text, ix + 12.0, fy, inner_w - 24.0, 20.0, 11.0, NORMAL, p.text_secondary, TextAlign::Leading);
            fy += more_h;
        }
        ui.text_row(&summary, ix + 12.0, fy, inner_w - 24.0, 20.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
        cy += files_h;
    }
    let button_y = (cy + 8.0).max(foot_y);
    let reject_w = button_width(ui, "拒绝", None);
    let accept_label = if is_text { "接收并复制" } else { "接受并保存" };
    let accept_w = button_width(ui, accept_label, Some(IconSlot::ButtonDownloadText));
    let hint_w = (inner_w - reject_w - accept_w - 24.0).max(20.0);
    ui.text_row("Esc 拒绝", ix, button_y, hint_w, BUTTON_H, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
    let reject_x = ix + inner_w - reject_w - 8.0 - accept_w;
    let accept_x = ix + inner_w - accept_w;
    let (reject_clicked, _) = draw_button(
        ui,
        action_id("drop_incoming_reject"),
        reject_x,
        button_y,
        "拒绝",
        ButtonStyle::Secondary,
        None,
        true,
    );
    let (accept_clicked, _) = draw_button(
        ui,
        action_id("drop_incoming_accept"),
        accept_x,
        button_y,
        accept_label,
        ButtonStyle::Primary,
        Some(IconSlot::ButtonDownloadText),
        true,
    );
    if accept_clicked {
        state.push(SettingsCommand::DropAcceptIncoming {
            session_id: inv.session_id.clone(),
        });
    } else if reject_clicked || esc_pressed {
        state.push(SettingsCommand::DropRejectIncoming {
            session_id: inv.session_id.clone(),
        });
    }
}

fn transfer_peer_line(view: &DropTransferView) -> String {
    let alias = view.peer_alias.trim();
    if alias.is_empty() {
        String::new()
    } else if view.incoming {
        format!("来自 {alias}")
    } else {
        format!("发送到 {alias}")
    }
}

/// 按内容自然高度计算传输进度对话框尺寸（逻辑 DIP）。
pub fn transfer_dialog_size(view: &DropTransferView) -> (f32, f32) {
    const WIDTH: f32 = 640.0;
    const MARGIN: f32 = 10.0;
    let inner_w = (WIDTH - MARGIN * 2.0) - 32.0;
    let peer = transfer_peer_line(view);
    let peer_h = if peer.is_empty() {
        0.0
    } else {
        estimated_wrapped_height(&peer, inner_w, 11.5) + 8.0
    };
    let body_h = if let Some(r) = &view.result {
        let text_h = estimated_wrapped_height(&r.text, inner_w, 12.0);
        let preview_h = r
            .text_preview
            .as_deref()
            .map(|t| {
                let content =
                    estimated_wrapped_height(t, (inner_w - 24.0).max(60.0), 11.5).max(16.0);
                (content + 20.0).clamp(58.0, 180.0) + 8.0
            })
            .unwrap_or(0.0);
        text_h + preview_h
    } else if view.items.is_empty() {
        28.0
    } else {
        view.items.len() as f32 * 50.0
            + view.items.len().saturating_sub(1) as f32 * 6.0
    };
    let card_h = 14.0 + 28.0 + 8.0 + peer_h + body_h + 12.0 + BUTTON_H + 14.0;
    (WIDTH, (card_h + MARGIN * 2.0).ceil())
}

#[allow(clippy::too_many_arguments)]
fn draw_drop_transfer_modal(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    view: &DropTransferView,
    width: f32,
    height: f32,
) {
    let inner_w = (width - 32.0).max(120.0);
    let card_h = height.max(1.0);
    let card_spec = modal_glass_spec(p);
    let recessed_spec = modal_recessed_spec(p);
    ui.glass(Rect::new(0.0, 0.0, width, card_h), 14.0, &card_spec);
    let ix = 16.0;
    let mut cy = 14.0;
    let (title, tone) = match &view.result {
        Some(r) if r.ok => (
            if view.incoming { "接收完成" } else { "发送完成" },
            BadgeTone::Success,
        ),
        Some(_) => (
            if view.incoming { "接收未完成" } else { "发送失败" },
            BadgeTone::Danger,
        ),
        None => (
            if view.incoming { "正在接收" } else { "正在发送" },
            BadgeTone::Warning,
        ),
    };
    let d = crate::icon::icon_def(IconSlot::SettingsNavDrop);
    ui.glass(Rect::new(ix, cy, 28.0, 28.0), 8.0, &p.glass.control_active);
    ui.icon(d.icon, ix + 14.0, cy + 14.0, d.draw_size(), p.accent);
    let badge_text = if view.result.is_some() {
        if view.result.as_ref().is_some_and(|r| r.ok) {
            "成功"
        } else {
            "失败"
        }
    } else {
        "进行中"
    };
    let badge_w = ui.measure(badge_text, 11.0, NORMAL) + 18.0;
    ui.text_row(
        title,
        ix + 36.0,
        cy,
        (inner_w - 36.0 - badge_w - 8.0).max(40.0),
        28.0,
        15.0,
        SEMI,
        p.text,
        TextAlign::Leading,
    );
    ui.badge_at(ix + inner_w - badge_w, cy + 3.0, 22.0, badge_text, tone);
    cy += 28.0 + 8.0;
    let peer = transfer_peer_line(view);
    if !peer.is_empty() {
        let peer_h = wrapped_height(ui, &peer, inner_w, 11.5, NORMAL);
        ui.text_wrapped(
            &peer,
            Rect::new(ix, cy, inner_w, peer_h),
            11.5,
            NORMAL,
            p.text_secondary,
            TextAlign::Leading,
        );
        cy += peer_h + 8.0;
    }

    let foot_y = card_h - 14.0 - BUTTON_H;
    if let Some(r) = &view.result {
        let text_h = wrapped_height(ui, &r.text, inner_w, 12.0, NORMAL);
        ui.text_wrapped(
            &r.text,
            Rect::new(ix, cy, inner_w, text_h),
            12.0,
            NORMAL,
            if r.ok { p.text_secondary } else { p.danger },
            TextAlign::Leading,
        );
        cy += text_h;
        if let Some(preview_text) = r.text_preview.as_deref() {
            cy += 8.0;
            let preview_inner_w = (inner_w - 24.0).max(60.0);
            let preview_content_h =
                wrapped_height_raw(ui, preview_text, preview_inner_w, 11.5, NORMAL).max(16.0);
            let preview_box_h = (preview_content_h + 20.0).clamp(58.0, 180.0);
            ui.glass(Rect::new(ix, cy, inner_w, preview_box_h), 10.0, &recessed_spec);
            let viewport =
                Rect::new(ix + 12.0, cy + 8.0, inner_w - 24.0, (preview_box_h - 16.0).max(8.0));
            ui.scroll_area(
                WidgetId::new("drop_transfer_text_scroll"),
                viewport,
                preview_content_h,
                |ui, rect| {
                    ui.text_wrapped_raw(
                        preview_text,
                        Rect::new(rect.x, rect.y + 2.0, rect.w, preview_content_h),
                        11.5,
                        NORMAL,
                        p.text,
                        TextAlign::Leading,
                    );
                },
            );
        }
    } else if view.items.is_empty() {
        let msg = if view.incoming {
            "正在等待发送端上传…"
        } else {
            "正在准备发送…"
        };
        ui.text_row(msg, ix, cy, inner_w, 28.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    } else {
        for (i, row) in view.items.iter().enumerate() {
            ui.glass(Rect::new(ix, cy, inner_w, 50.0), 8.0, &recessed_spec);
            let title = elide(ui, &row.title, 12.5, SEMI, inner_w - 24.0);
            ui.text_row(&title, ix + 12.0, cy + 5.0, inner_w - 24.0, 18.0, 12.5, SEMI, p.text, TextAlign::Leading);
            let detail = elide(ui, &row.detail, 10.5, NORMAL, inner_w - 24.0);
            ui.text_row(&detail, ix + 12.0, cy + 22.0, inner_w - 24.0, 15.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
            ui.progress_bar(Rect::new(ix + 12.0, cy + 40.0, inner_w - 24.0, 5.0), row.fraction);
            cy += 50.0 + if i + 1 < view.items.len() { 6.0 } else { 0.0 };
        }
    }

    let button_y = foot_y;
    if let Some(r) = &view.result {
        let close_w = button_width(ui, "关闭", None);
        let (close_clicked, _) = draw_button(
            ui,
            action_id("drop_transfer_close"),
            ix + inner_w - close_w,
            button_y,
            "关闭",
            ButtonStyle::Primary,
            None,
            true,
        );
        if close_clicked {
            state.push(SettingsCommand::DropDismissTransfer);
        }
        let mut bx = ix + inner_w - close_w - 8.0;
        if r.text_preview.is_some() {
            let copy_w = button_width(ui, "复制文字", Some(IconSlot::ButtonCopyText));
            bx -= copy_w;
            let (clicked, _) = draw_button(
                ui,
                action_id("drop_transfer_copy"),
                bx,
                button_y,
                "复制文字",
                ButtonStyle::Secondary,
                Some(IconSlot::ButtonCopyText),
                true,
            );
            if clicked {
                state.push(SettingsCommand::DropCopyLastIncomingText);
            }
            bx -= 8.0;
        }
        if r.can_reveal {
            let reveal_w =
                button_width(ui, "打开所在文件夹", Some(IconSlot::ButtonFolderText));
            bx -= reveal_w;
            let (clicked, _) = draw_button(
                ui,
                action_id("drop_transfer_reveal"),
                bx,
                button_y,
                "打开所在文件夹",
                ButtonStyle::Secondary,
                Some(IconSlot::ButtonFolderText),
                true,
            );
            if clicked {
                state.push(SettingsCommand::DropRevealLastIncoming);
            }
        }
    } else if !view.session_id.is_empty() {
        let cancel_w = button_width(ui, "取消", None);
        let (clicked, _) = draw_button(
            ui,
            action_id("drop_transfer_cancel"),
            ix + inner_w - cancel_w,
            button_y,
            "取消",
            ButtonStyle::Secondary,
            None,
            true,
        );
        if clicked {
            state.push(SettingsCommand::DropCancelTransfer {
                session_id: view.session_id.clone(),
            });
        }
    }
}

fn drop_badge_tone(tone: DropStatusTone) -> BadgeTone {
    match tone {
        DropStatusTone::Stopped => BadgeTone::Muted,
        DropStatusTone::Starting => BadgeTone::Warning,
        DropStatusTone::Active => BadgeTone::Success,
        DropStatusTone::Warning => BadgeTone::Warning,
        DropStatusTone::Error => BadgeTone::Danger,
    }
}

fn drop_field_label(
    ui: &Ui<'_, '_>,
    p: &Palette,
    label: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) {
    ui.text_row(label, x, y, w, h, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
}

#[allow(clippy::too_many_arguments)]
fn drop_settings_card(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let desc = "兼容 LocalSend v2.2 · 局域网内互传文件与文字消息，点对点直连、不上传互联网；关闭后不监听端口。";
    let desc_h = wrapped_height(ui, desc, iw, 11.5, NORMAL);
    let h = CARD_PAD
        + 28.0
        + 6.0
        + desc_h
        + 8.0
        + 28.0
        + 10.0
        + EDITOR_H
        + 8.0
        + EDITOR_H
        + 8.0
        + EDITOR_H
        + 8.0
        + 26.0
        + 8.0
        + BUTTON_H
        + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Drop.icon_slot(), "LocalSend", ix, cy);
    cy += 28.0 + 6.0;
    ui.text_wrapped(desc, Rect::new(ix, cy, iw, desc_h), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += desc_h + 8.0;

    // 状态徽标与总开关共处一行，减少纵向占用；指纹在本行右侧展示。
    let status_text = elide(ui, &model.drop.status_text, 11.0, NORMAL, (iw - 150.0).max(40.0));
    let bw = ui.badge_at(ix, cy + 2.0, 22.0, &status_text, drop_badge_tone(model.drop.status_tone));
    if model.drop.running && !model.drop.fingerprint.is_empty() {
        let fp = format!("本机指纹 {}", model.drop.fingerprint);
        let fx = ix + bw + 8.0;
        let fw = (ix + iw - 56.0 - fx).max(20.0);
        ui.text_row(
            &elide(ui, &fp, 10.5, NORMAL, fw),
            fx,
            cy,
            fw,
            26.0,
            10.5,
            NORMAL,
            p.text_muted,
            TextAlign::Leading,
        );
    }
    let mut enabled = model.drop.enabled;
    let toggle_rect = Rect::new(ix + iw - 46.0, cy + 2.0, 46.0, 22.0);
    if ui.toggle(item_id("drop_enabled", 0), toggle_rect, &mut enabled).changed {
        state.push(SettingsCommand::DropSetEnabled(enabled));
    }
    cy += 28.0 + 10.0;

    let label_max = ["设备名称", "接收目录", "PIN（可选）"]
        .iter()
        .map(|l| ui.measure(l, 12.0, NORMAL))
        .fold(0.0_f32, f32::max);
    let label_w = (label_max + 14.0).max(68.0);

    // 设备名称与端口同处一行。
    let port_label_w = (ui.measure("端口", 12.0, NORMAL) + 12.0).max(34.0);
    let port_input_w = 84.0;
    let row_gap = 14.0;
    let port_x = ix + iw - port_label_w - port_input_w;
    let name_w = (port_x - row_gap - (ix + label_w)).max(120.0);
    track_label_fit(ui, state, "设备名称", 12.0, NORMAL, label_w - 14.0);
    drop_field_label(ui, p, "设备名称", ix, cy, label_w, EDITOR_H);
    text_edit_line(
        ui,
        drop_device_name_id(),
        &mut state.drop_device_name,
        ix + label_w,
        cy,
        name_w,
        "留空使用计算机名",
    );
    track_label_fit(ui, state, "端口", 12.0, NORMAL, port_label_w - 12.0);
    drop_field_label(ui, p, "端口", port_x, cy, port_label_w, EDITOR_H);
    text_edit_line(ui, drop_port_id(), &mut state.drop_port, port_x + port_label_w, cy, port_input_w, "53317");
    cy += EDITOR_H + 8.0;

    track_label_fit(ui, state, "接收目录", 12.0, NORMAL, label_w - 14.0);
    drop_field_label(ui, p, "接收目录", ix, cy, label_w, EDITOR_H);
    let pick_label = "选择…";
    let pick_w = button_width(ui, pick_label, Some(IconSlot::ButtonFolderBrand));
    let input_x = ix + label_w;
    let dir_w = (ix + iw - pick_w - 8.0 - input_x).max(80.0);
    text_edit_line(
        ui,
        drop_receive_dir_id(),
        &mut state.drop_receive_dir,
        input_x,
        cy,
        dir_w,
        "留空使用默认目录",
    );
    let (pick_clicked, _) = draw_button(
        ui,
        action_id("drop_pick_dir"),
        input_x + dir_w + 8.0,
        cy,
        pick_label,
        ButtonStyle::Secondary,
        Some(IconSlot::ButtonFolderBrand),
        true,
    );
    if pick_clicked {
        state.push(SettingsCommand::DropPickReceiveDir {
            device_name: state.drop_device_name.text(),
            port: state.drop_port.text(),
            receive_dir: state.drop_receive_dir.text(),
            pin: state.drop_pin.text(),
        });
    }
    cy += EDITOR_H + 8.0;

    // PIN 输入与「接收前确认」同处一行。
    track_label_fit(ui, state, "PIN（可选）", 12.0, NORMAL, label_w - 14.0);
    drop_field_label(ui, p, "PIN（可选）", ix, cy, label_w, EDITOR_H);
    let pin_w = 140.0;
    text_edit_line(
        ui,
        drop_pin_id(),
        &mut state.drop_pin,
        input_x,
        cy,
        pin_w,
        "4–8 位数字，留空不启用",
    );
    let confirm_x = input_x + pin_w + 18.0;
    let confirm_w = (ix + iw - confirm_x).max(120.0);
    let mut confirm = model.drop.require_confirm;
    if checkbox_row(
        ui,
        item_id("drop_require_confirm", 0),
        confirm_x,
        cy + (EDITOR_H - 26.0) * 0.5,
        confirm_w,
        &mut confirm,
        "接收前确认（推荐）",
    ) {
        state.push(SettingsCommand::DropSetRequireConfirm(confirm));
    }
    cy += EDITOR_H + 8.0;

    // 加密开关右侧直接给出关闭后的影响提示，不再额外占一整行。
    let enc_label = "HTTPS 加密传输（自签证书 + 指纹校验）";
    let mut encryption = model.drop.encryption;
    if checkbox_row(
        ui,
        item_id("drop_encryption", 0),
        ix,
        cy,
        iw,
        &mut encryption,
        enc_label,
    ) {
        state.push(SettingsCommand::DropSetEncryption(encryption));
    }
    let enc_used = (ui.measure(enc_label, 12.5, NORMAL) + 32.0).min(iw);
    let enc_hint_x = ix + enc_used + 12.0;
    let enc_hint_w = ix + iw - enc_hint_x;
    if enc_hint_w > 90.0 {
        let enc_hint = "关闭后为明文 HTTP，不校验对端指纹";
        ui.text_row(
            &elide(ui, enc_hint, 11.0, NORMAL, enc_hint_w),
            enc_hint_x,
            cy,
            enc_hint_w,
            26.0,
            11.0,
            NORMAL,
            p.text_muted,
            TextAlign::Leading,
        );
    }
    cy += 26.0 + 8.0;

    let (save_clicked, bx) = draw_button(
        ui,
        action_id("drop_save"),
        ix,
        cy,
        "保存并应用",
        ButtonStyle::Primary,
        Some(IconSlot::ButtonSaveBrand),
        true,
    );
    if save_clicked {
        state.push(SettingsCommand::DropSave {
            device_name: state.drop_device_name.text(),
            port: state.drop_port.text(),
            receive_dir: state.drop_receive_dir.text(),
            pin: state.drop_pin.text(),
        });
    }
    let save_note = "名称、端口、目录与 PIN 保存后自动重启服务";
    let nx = bx + 10.0;
    let nw = (ix + iw - nx).max(20.0);
    ui.text_row(&elide(ui, save_note, 11.0, NORMAL, nw), nx, cy, nw, BUTTON_H, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    y + h + GAP
}

fn drop_disabled_card(
    ui: &mut Ui<'_, '_>,
    p: &Palette,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let msg = "LocalSend 已关闭。打开上方开关后即可发现局域网内的设备并收发文件与文字消息。";
    let msg_h = wrapped_height(ui, msg, iw, 11.5, NORMAL);
    let h = CARD_PAD + 28.0 + 6.0 + msg_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Drop.icon_slot(), "附近设备与传输", ix, cy);
    cy += 28.0 + 6.0;
    ui.text_wrapped(msg, Rect::new(ix, cy, iw, msg_h), 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    y + h + GAP
}

fn drop_unavailable_card(
    ui: &mut Ui<'_, '_>,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let (status, msg) = if model.drop.starting {
        (
            "正在启动LocalSend服务…",
            "首次启动需生成自签证书并绑定端口，稍候自动显示附近设备与发送入口。",
        )
    } else {
        (
            model.drop.status_text.as_str(),
            "附近设备与发送入口暂不可用。端口被占用时请关闭占用程序或修改端口后保存；连接失败时请检查 Windows 防火墙是否允许专用网络。",
        )
    };
    let msg_h = wrapped_height(ui, msg, iw, 11.5, NORMAL);
    let h = CARD_PAD + 28.0 + 6.0 + 22.0 + 8.0 + msg_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Drop.icon_slot(), "服务状态", ix, cy);
    cy += 28.0 + 6.0;
    let tone = if model.drop.starting { DropStatusTone::Starting } else { model.drop.status_tone };
    let badge = elide(ui, status, 11.0, NORMAL, iw);
    ui.badge_at(ix, cy, 22.0, &badge, drop_badge_tone(tone));
    cy += 22.0 + 8.0;
    ui.text_wrapped(msg, Rect::new(ix, cy, iw, msg_h), 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    y + h + GAP
}

fn button_send_slot() -> IconSlot {
    IconSlot::ButtonSendText
}

#[allow(clippy::too_many_arguments)]
fn drop_devices_card(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let sub = "同一局域网内的 LocalSend 设备；找不到时请刷新并检查 Windows 防火墙。";
    let sub_h = wrapped_height(ui, sub, iw, 11.0, NORMAL);
    let empty = "未发现附近设备。确认对方已打开 LocalSend，且本机防火墙允许专用网络。";
    let row_h = 46.0;
    let row_gap = 6.0;
    let empty_h = wrapped_height(ui, empty, iw - 24.0, 11.5, NORMAL) + 20.0;
    let n = model.drop.devices.len();
    let content_h = if n == 0 {
        empty_h
    } else {
        n as f32 * row_h + n.saturating_sub(1) as f32 * row_gap
    };
    let h = CARD_PAD + 30.0 + 6.0 + sub_h + 8.0 + content_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::SettingsNavDrop, "附近设备", ix, cy);
    let refresh_label = if model.drop.refreshing { "刷新中…" } else { "刷新" };
    let refresh_w = button_width(ui, refresh_label, Some(IconSlot::ButtonRefreshText));
    let (refresh_clicked, _) = draw_button(
        ui,
        action_id("drop_refresh"),
        ix + iw - refresh_w,
        cy,
        refresh_label,
        ButtonStyle::Secondary,
        Some(IconSlot::ButtonRefreshText),
        model.drop.running && !model.drop.refreshing,
    );
    if refresh_clicked {
        state.push(SettingsCommand::DropRefreshDevices);
    }
    cy += 30.0 + 6.0;
    ui.text_wrapped(sub, Rect::new(ix, cy, iw, sub_h), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += sub_h + 8.0;
    if n == 0 {
        ui.glass(Rect::new(ix, cy, iw, empty_h), 8.0, p.material(Material::Recessed));
        ui.text_wrapped(
            empty,
            Rect::new(ix + 12.0, cy + 10.0, iw - 24.0, empty_h - 20.0),
            11.5,
            NORMAL,
            p.text_secondary,
            TextAlign::Leading,
        );
    } else {
        let send_label = "发送文件…";
        let send_icon = button_send_slot();
        let send_w = button_width(ui, send_label, Some(send_icon));
        let text_w = (iw - 24.0 - send_w - 12.0).max(80.0);
        for (i, d) in model.drop.devices.iter().enumerate() {
            let r = Rect::new(ix, cy, iw, row_h);
            ui.glass(r, 8.0, p.material(Material::Recessed));
            let alias = elide_raw(ui, &d.alias, 12.5, SEMI, text_w);
            ui.text_row_raw(&alias, ix + 12.0, cy + 4.0, text_w, 18.0, 12.5, SEMI, p.text, TextAlign::Leading);
            let line2 = if d.detail.is_empty() {
                d.meta.clone()
            } else {
                format!("{} · {}", d.detail, d.meta)
            };
            let line2 = elide_raw(ui, &line2, 10.5, NORMAL, text_w);
            ui.text_row_raw(&line2, ix + 12.0, cy + 22.0, text_w, 16.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
            let btn_x = ix + iw - 12.0 - send_w;
            let can_send = model.drop.running && model.drop.pin_prompt.is_none();
            let (clicked, _) = draw_button(
                ui,
                item_id("drop_send", i),
                btn_x,
                cy + (row_h - BUTTON_H) * 0.5,
                send_label,
                ButtonStyle::Secondary,
                Some(send_icon),
                can_send,
            );
            if clicked {
                state.push(SettingsCommand::DropPickAndSend {
                    fingerprint: d.fingerprint.clone(),
                });
            }
            cy += row_h + if i + 1 < n { row_gap } else { 0.0 };
        }
    }
    y + h + GAP
}

#[allow(clippy::too_many_arguments)]
fn drop_pin_prompt_card(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    prompt: &DropPinPromptView,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let target = format!("{} · {}", prompt.device_alias, prompt.files_label);
    let target_h = wrapped_height(ui, &target, iw, 11.5, NORMAL);
    let err = prompt.error.trim();
    let err_h = if err.is_empty() { 0.0 } else { wrapped_height(ui, err, iw, 11.0, NORMAL) };
    let err_block = if err.is_empty() { 0.0 } else { err_h + 4.0 };
    let send_w = button_width(ui, "重新发送", Some(IconSlot::ButtonSendText));
    let cancel_w = button_width(ui, "取消", None);
    let editor_w = (iw - send_w - cancel_w - 16.0).max(100.0);
    let h = CARD_PAD + 20.0 + 6.0 + target_h + err_block + 8.0 + EDITOR_H + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    ui.text_row("对方需要 PIN", ix, cy, iw, 20.0, 13.0, SEMI, p.accent, TextAlign::Leading);
    cy += 20.0 + 6.0;
    ui.text_wrapped(&target, Rect::new(ix, cy, iw, target_h), 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += target_h;
    if !err.is_empty() {
        ui.text_wrapped(err, Rect::new(ix, cy, iw, err_h), 11.0, NORMAL, p.danger, TextAlign::Leading);
        cy += err_block;
    }
    text_edit_line(
        ui,
        drop_pin_prompt_id(),
        &mut state.drop_pin_prompt,
        ix,
        cy,
        editor_w,
        "输入对方要求的 PIN",
    );
    let pin = state.drop_pin_prompt.text();
    let has_pin = !pin.trim().is_empty();
    let (send_clicked, bx) = draw_button(
        ui,
        action_id("drop_pin_send"),
        ix + editor_w + 8.0,
        cy,
        "重新发送",
        ButtonStyle::Primary,
        Some(IconSlot::ButtonSendText),
        has_pin,
    );
    if send_clicked {
        state.push(SettingsCommand::DropSubmitSendPin { pin });
    }
    let (cancel_clicked, _) = draw_button(
        ui,
        action_id("drop_pin_cancel"),
        bx + 8.0,
        cy,
        "取消",
        ButtonStyle::Secondary,
        None,
        true,
    );
    if cancel_clicked {
        state.push(SettingsCommand::DropCancelSendPin);
    }
    y + h + GAP
}

struct DropResultMetrics {
    panel_h: f32,
    text_h: f32,
    badge_w: f32,
    reveal_w: f32,
    copy_w: f32,
    preview_h: f32,
}

fn drop_result_metrics(ui: &Ui<'_, '_>, iw: f32, r: &DropResultView) -> DropResultMetrics {
    let badge_text = if r.ok { "成功" } else { "失败" };
    let badge_w = ui.measure(badge_text, 11.0, NORMAL) + 18.0;
    let reveal_w = if r.can_reveal {
        button_width(ui, "打开所在文件夹", Some(IconSlot::ButtonFolderText))
    } else {
        0.0
    };
    let copy_w = if r.text_preview.is_some() {
        button_width(ui, "复制文字", Some(IconSlot::ButtonCopyText))
    } else {
        0.0
    };
    let buttons_w = reveal_w + copy_w + if reveal_w > 0.0 && copy_w > 0.0 { 8.0 } else { 0.0 };
    let right_reserve = if buttons_w > 0.0 { buttons_w + 8.0 } else { 0.0 };
    let text_w = (iw - 24.0 - badge_w - 8.0 - right_reserve).max(40.0);
    let text_h = wrapped_height(ui, &r.text, text_w, 11.5, NORMAL);
    let preview_h = r
        .text_preview
        .as_deref()
        .map(|t| (wrapped_height(ui, t, (iw - 24.0).max(40.0), 11.0, NORMAL) + 16.0).clamp(36.0, 132.0))
        .unwrap_or(0.0);
    let row_h = text_h.max(BUTTON_H);
    let panel_h = 12.0 + row_h + if preview_h > 0.0 { 8.0 + preview_h } else { 0.0 } + 12.0;
    DropResultMetrics {
        panel_h,
        text_h,
        badge_w,
        reveal_w,
        copy_w,
        preview_h,
    }
}
#[allow(clippy::too_many_arguments)]
fn drop_transfers_card(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let n_out = model.drop.outgoing.len();
    let n_inc = model.drop.incoming_progress.len();
    let mut results: Vec<&DropResultView> = Vec::new();
    if let Some(r) = &model.drop.last_outgoing {
        results.push(r);
    }
    if let Some(r) = &model.drop.last_incoming {
        results.push(r);
    }
    let out_h = if n_out > 0 {
        22.0 + n_out as f32 * 46.0 + n_out.saturating_sub(1) as f32 * 6.0
    } else {
        0.0
    };
    let inc_h = if n_inc > 0 {
        22.0 + n_inc as f32 * 46.0 + n_inc.saturating_sub(1) as f32 * 6.0
    } else {
        0.0
    };
    let res_h = if results.is_empty() {
        0.0
    } else {
        results
            .iter()
            .map(|r| drop_result_metrics(ui, iw, r).panel_h)
            .sum::<f32>()
            + results.len().saturating_sub(1) as f32 * 6.0
    };
    let blocks = usize::from(n_out > 0) + usize::from(n_inc > 0) + usize::from(!results.is_empty());
    let content_h = out_h + inc_h + res_h + blocks.saturating_sub(1) as f32 * 8.0;
    let h = CARD_PAD + 28.0 + 6.0 + content_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, IconSlot::SettingsNavDrop, "传输进度与结果", ix, cy);
    cy += 28.0 + 6.0;
    let mut first_block = true;
    if n_out > 0 {
        first_block = false;
        ui.text_row("正在发送", ix, cy, iw, 18.0, 12.5, SEMI, p.accent, TextAlign::Leading);
        cy += 22.0;
        for (i, row) in model.drop.outgoing.iter().enumerate() {
            ui.glass(Rect::new(ix, cy, iw, 46.0), 8.0, p.material(Material::Recessed));
            let cancel_w = button_width(ui, "取消", None);
            let tw = (iw - 24.0 - cancel_w - 8.0).max(60.0);
            let title = elide(ui, &row.title, 12.5, SEMI, tw);
            ui.text_row(&title, ix + 12.0, cy + 4.0, tw, 18.0, 12.5, SEMI, p.text, TextAlign::Leading);
            let detail = elide(ui, &row.detail, 10.5, NORMAL, tw);
            ui.text_row(&detail, ix + 12.0, cy + 21.0, tw, 16.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
            ui.progress_bar(Rect::new(ix + 12.0, cy + 37.0, iw - 24.0, 5.0), row.fraction);
            let (clicked, _) = draw_button(
                ui,
                item_id("drop_cancel", i),
                ix + iw - 12.0 - cancel_w,
                cy + (46.0 - BUTTON_H) * 0.5,
                "取消",
                ButtonStyle::Secondary,
                None,
                true,
            );
            if clicked {
                state.push(SettingsCommand::DropCancelTransfer {
                    session_id: row.session_id.clone(),
                });
            }
            cy += 46.0 + if i + 1 < n_out { 6.0 } else { 0.0 };
        }
    }
    if n_inc > 0 {
        if !first_block {
            cy += 8.0;
        }
        first_block = false;
        ui.text_row("正在接收", ix, cy, iw, 18.0, 12.5, SEMI, p.accent, TextAlign::Leading);
        cy += 22.0;
        for (i, row) in model.drop.incoming_progress.iter().enumerate() {
            ui.glass(Rect::new(ix, cy, iw, 46.0), 8.0, p.material(Material::Recessed));
            let tw = (iw - 24.0).max(60.0);
            let title = elide(ui, &row.title, 12.5, SEMI, tw);
            ui.text_row(&title, ix + 12.0, cy + 4.0, tw, 18.0, 12.5, SEMI, p.text, TextAlign::Leading);
            let detail = elide(ui, &row.detail, 10.5, NORMAL, tw);
            ui.text_row(&detail, ix + 12.0, cy + 21.0, tw, 16.0, 10.5, NORMAL, p.text_secondary, TextAlign::Leading);
            ui.progress_bar(Rect::new(ix + 12.0, cy + 37.0, iw - 24.0, 5.0), row.fraction);
            cy += 46.0 + if i + 1 < n_inc { 6.0 } else { 0.0 };
        }
    }
    if !results.is_empty() {
        if !first_block {
            cy += 8.0;
        }
        let total = results.len();
        for (i, r) in results.iter().enumerate() {
            let m = drop_result_metrics(ui, iw, r);
            ui.glass(Rect::new(ix, cy, iw, m.panel_h), 10.0, p.material(Material::Recessed));
            let row_h = m.text_h.max(BUTTON_H);
            let badge_text = if r.ok { "成功" } else { "失败" };
            let tone = if r.ok { BadgeTone::Success } else { BadgeTone::Danger };
            ui.badge_at(ix + 12.0, cy + 12.0 + (row_h - 22.0) * 0.5, 22.0, badge_text, tone);
            let tx = ix + 12.0 + m.badge_w + 8.0;
            let buttons_w = m.reveal_w + m.copy_w + if m.reveal_w > 0.0 && m.copy_w > 0.0 { 8.0 } else { 0.0 };
            let right_reserve = if buttons_w > 0.0 { buttons_w + 8.0 } else { 0.0 };
            let tw = (iw - 24.0 - m.badge_w - 8.0 - right_reserve).max(40.0);
            ui.text_wrapped(
                &r.text,
                Rect::new(tx, cy + 12.0 + (row_h - m.text_h) * 0.5, tw, m.text_h),
                11.5,
                NORMAL,
                if r.ok { p.text_secondary } else { p.danger },
                TextAlign::Leading,
            );
            let mut bx = ix + iw - 12.0;
            if m.copy_w > 0.0 {
                bx -= m.copy_w;
                let (clicked, _) = draw_button(
                    ui,
                    item_id("drop_copy_incoming_text", i),
                    bx,
                    cy + 12.0 + (row_h - BUTTON_H) * 0.5,
                    "复制文字",
                    ButtonStyle::Secondary,
                    Some(IconSlot::ButtonCopyText),
                    true,
                );
                if clicked {
                    state.push(SettingsCommand::DropCopyLastIncomingText);
                }
                if m.reveal_w > 0.0 {
                    bx -= 8.0;
                }
            }
            if m.reveal_w > 0.0 {
                bx -= m.reveal_w;
                let (clicked, _) = draw_button(
                    ui,
                    action_id("drop_reveal_incoming"),
                    bx,
                    cy + 12.0 + (row_h - BUTTON_H) * 0.5,
                    "打开所在文件夹",
                    ButtonStyle::Secondary,
                    Some(IconSlot::ButtonFolderText),
                    true,
                );
                if clicked {
                    state.push(SettingsCommand::DropRevealLastIncoming);
                }
            }
            if let Some(preview) = &r.text_preview {
                let box_y = cy + 12.0 + row_h + 8.0;
                ui.glass(Rect::new(ix + 12.0, box_y, iw - 24.0, m.preview_h), 8.0, p.material(Material::Window));
                let viewport = Rect::new(ix + 22.0, box_y + 8.0, iw - 44.0, m.preview_h - 16.0);
                let content_h = wrapped_height(ui, preview, viewport.w, 11.0, NORMAL).max(1.0);
                ui.scroll_area(
                    item_id("drop_result_text_scroll", i),
                    viewport,
                    content_h,
                    |ui, rect| {
                        ui.text_wrapped(
                            preview,
                            Rect::new(rect.x, rect.y, rect.w, content_h),
                            11.0,
                            NORMAL,
                            p.text,
                            TextAlign::Leading,
                        );
                    },
                );
            }
            cy += m.panel_h + if i + 1 < total { 6.0 } else { 0.0 };
        }
    }
    y + h + GAP
}

fn tab_drop(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let mut y = drop_settings_card(ui, state, p, model, x, y, w);
    if !model.drop.enabled {
        return drop_disabled_card(ui, p, x, y, w);
    }
    if !model.drop.running {
        return drop_unavailable_card(ui, p, model, x, y, w);
    }
    y = drop_devices_card(ui, state, p, model, x, y, w);
    if let Some(prompt) = &model.drop.pin_prompt {
        y = drop_pin_prompt_card(ui, state, p, prompt, x, y, w);
    }
    let has_transfers = !model.drop.outgoing.is_empty()
        || !model.drop.incoming_progress.is_empty()
        || model.drop.last_outgoing.is_some()
        || model.drop.last_incoming.is_some();
    if has_transfers {
        y = drop_transfers_card(ui, state, p, model, x, y, w);
    }
    y
}

fn tab_awake(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let ix = x + CARD_PAD;
    let a = &model.awake;
    let desc = "通过 Windows SetThreadExecutionState 临时阻止睡眠/熄屏，不修改系统电源计划；退出 Craftools 后自动恢复。定时模式从停止鼠标/键盘操作后开始计时，任何输入都会重置计时，空闲满设定时长后自动关闭。";
    let desc_h = wrapped_height(ui, desc, inner_w, 11.5, NORMAL);
    let mode_items: Vec<(String, Option<IconSlot>, bool)> = [AwakeModeOption::System, AwakeModeOption::SystemAndDisplay]
        .iter()
        .map(|m| (m.label().to_string(), None, *m == a.mode))
        .collect();
    // 英文模式名称较长，窄窗口下胶囊会换行，卡片高度与后续行位置必须按实际换行高度计算。
    let mode_sizes: Vec<(f32, f32)> = mode_items
        .iter()
        .map(|(label, icon, _)| (pill_width(ui, label, *icon), 28.0))
        .collect();
    let mode_h = flow_layout(&mode_sizes, inner_w, 6.0, 6.0).1;
    let dur_items: Vec<(String, Option<IconSlot>, bool)> = a
        .duration_choices
        .iter()
        .map(|c| (c.label.clone(), None, c.minutes == a.minutes))
        .collect();
    let (dur_rects, dur_h) = flow_layout(
        &dur_items.iter().map(|(l, ic, _)| (pill_width(ui, l, *ic), 28.0)).collect::<Vec<_>>(),
        inner_w,
        6.0,
        6.0,
    );
    let _ = dur_rects;
    let opt_desc = "可勾选启用或点击垃圾桶删除定时选项；「关闭」与「永久」固定保留。";
    let opt_desc_h = wrapped_height(ui, opt_desc, inner_w, 11.0, NORMAL);
    let add_row_h = 34.0;
    let status_desc = "也可通过托盘菜单或启动器 cmd:保持唤醒 快速开关。";
    let unsupported = !a.status_supported;
    let status_h = if unsupported { 34.0 + 20.0 } else { 34.0 };
    let h = CARD_PAD
        + 28.0
        + 8.0
        + desc_h
        + 8.0
        + 18.0
        + 4.0
        + mode_h
        + 6.0
        + 18.0
        + 4.0
        + dur_h
        + 10.0
        + 18.0
        + 4.0
        + opt_desc_h
        + 4.0
        + a.options.len() as f32 * 28.0
        + 6.0
        + add_row_h
        + 8.0
        + status_h
        + 4.0
        + 16.0
        + CARD_PAD;
    card(ui, p, x, y, w, h);
    state.last_awake_card_bottom = y + h;
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Awake.icon_slot(), "保持唤醒（PowerToys Awake 风格）", ix, cy);
    cy += 28.0 + 8.0;
    ui.text_wrapped(desc, Rect::new(ix, cy, inner_w, desc_h), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += desc_h + 8.0;
    ui.text_row("模式", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 4.0;
    let (mode_clicked, mode_bottom) = pill_row(ui, state, "awake_mode", &mode_items, ix, cy, inner_w);
    if let Some(i) = mode_clicked {
        let m = if i == 0 { AwakeModeOption::System } else { AwakeModeOption::SystemAndDisplay };
        state.push(SettingsCommand::AwakeSetMode(m));
    }
    cy = mode_bottom + 6.0;
    ui.text_row("持续时间", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 4.0;
    let (dur_clicked, _) = pill_row(ui, state, "awake_duration", &dur_items, ix, cy, inner_w);
    if let Some(i) = dur_clicked {
        if let Some(c) = a.duration_choices.get(i) {
            state.push(SettingsCommand::AwakeSetMinutes(c.minutes));
        }
    }
    cy += dur_h + 10.0;
    ui.text_row("托盘右键「保持唤醒」二级菜单选项", ix, cy, inner_w, 18.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 18.0 + 4.0;
    ui.text_wrapped(opt_desc, Rect::new(ix, cy, inner_w, opt_desc_h), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    cy += opt_desc_h + 4.0;
    let mut toggled: Option<(usize, bool)> = None;
    let mut removed: Option<usize> = None;
    let btn = 26.0;
    for (i, opt) in a.options.iter().enumerate() {
        let mut enabled = opt.enabled;
        let del_r = Rect::new(x + w - CARD_PAD - btn, cy + 1.0, btn, btn);
        let label_w = (del_r.x - 8.0 - ix).max(40.0);
        let r = Rect::new(ix, cy + 1.0, label_w, 26.0);
        if ui.checkbox(item_id("awake_opt", i), r, &mut enabled, &opt.label).changed {
            toggled = Some((i, enabled));
        }
        if ui.icon_button(item_id("awake_del", i), del_r, IconSlot::RowActionDelete, true).clicked {
            removed = Some(i);
        }
        cy += 28.0;
    }
    if let Some((i, enabled)) = toggled {
        state.push(SettingsCommand::AwakeToggleOption { index: i, enabled });
    }
    if let Some(i) = removed {
        state.push(SettingsCommand::AwakeRemoveOption(i));
    }
    cy += 6.0;
    let add_w = button_width(ui, "添加", Some(IconSlot::ButtonPlusBrand));
    let field_w = 48.0;
    let days_w = ui.measure("天", 11.5, NORMAL) + 8.0;
    let hours_w = ui.measure("小时", 11.5, NORMAL) + 8.0;
    let mins_w = ui.measure("分", 11.5, NORMAL) + 8.0;
    track_label_fit(ui, state, "天", 11.5, NORMAL, days_w - 8.0);
    track_label_fit(ui, state, "小时", 11.5, NORMAL, hours_w - 8.0);
    track_label_fit(ui, state, "分", 11.5, NORMAL, mins_w - 8.0);
    let mut ax = ix;
    text_edit_line(ui, awake_days_id(), &mut state.awake_days, ax, cy + 2.0, field_w, "0");
    ax += field_w + 4.0;
    ui.text_row("天", ax, cy + 2.0, days_w, EDITOR_H, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    ax += days_w;
    text_edit_line(ui, awake_hours_id(), &mut state.awake_hours, ax, cy + 2.0, field_w, "0");
    ax += field_w + 4.0;
    ui.text_row("小时", ax, cy + 2.0, hours_w, EDITOR_H, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    ax += hours_w;
    text_edit_line(ui, awake_mins_id(), &mut state.awake_mins, ax, cy + 2.0, field_w, "0");
    ax += field_w + 4.0;
    ui.text_row("分", ax, cy + 2.0, mins_w, EDITOR_H, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    ax += mins_w;
    let (add, _) = draw_button(ui, action_id("awake_add"), ax, cy, "添加", ButtonStyle::Primary, Some(IconSlot::ButtonPlusBrand), true);
    if add {
        state.push(SettingsCommand::AwakeAddOption {
            days: state.awake_days.text(),
            hours: state.awake_hours.text(),
            mins: state.awake_mins.text(),
        });
    }
    let _ = add_w;
    cy += add_row_h + 8.0;
    if a.status_on {
        let bw = ui.badge_at(ix, cy + 6.0, 22.0, "运行中", BadgeTone::Success);
        let mut sx = ix + bw + 8.0;
        let mode_w = ui.measure(&a.status_mode_label, 12.0, NORMAL);
        let stop_w = button_width(ui, "关闭", Some(IconSlot::ButtonCloseText));
        let stop_x = x + w - CARD_PAD - stop_w;
        let avail = (stop_x - 8.0 - sx).max(40.0);
        let m = elide(ui, &a.status_mode_label, 12.0, NORMAL, (avail * 0.5).max(20.0));
        ui.text_row(&m, sx, cy, (avail * 0.5).max(20.0), 34.0, 12.0, NORMAL, p.text, TextAlign::Leading);
        sx += mode_w.min(avail * 0.5) + 8.0;
        let dur_w = (stop_x - 8.0 - sx).max(20.0);
        let d = elide(ui, &a.status_duration_label, 12.0, NORMAL, dur_w);
        ui.text_row(&d, sx, cy, dur_w, 34.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
        if ui.button(action_id("awake_stop"), Rect::new(stop_x, cy + 2.0, stop_w, BUTTON_H), "关闭", ButtonStyle::Secondary, Some(IconSlot::ButtonCloseText), true).clicked {
            state.push(SettingsCommand::AwakeStop);
        }
    } else {
        let bw = ui.badge_at(ix, cy + 6.0, 22.0, "未启用", BadgeTone::Muted);
        let label = "开始保持唤醒";
        let bw2 = button_width(ui, label, Some(IconSlot::ButtonAwakeBrand));
        if ui.button(action_id("awake_start"), Rect::new(ix + bw + 10.0, cy + 2.0, bw2, BUTTON_H), label, ButtonStyle::Primary, Some(IconSlot::ButtonAwakeBrand), true).clicked {
            state.push(SettingsCommand::AwakeStart { mode: a.mode, minutes: a.minutes });
        }
    }
    cy += 34.0;
    if unsupported {
        ui.text_row("系统调用 SetThreadExecutionState 失败，保持唤醒未生效", ix, cy, inner_w, 20.0, 11.5, NORMAL, p.danger, TextAlign::Leading);
        cy += 20.0;
    }
    cy += 4.0;
    ui.text_row(status_desc, ix, cy, inner_w, 16.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    state.last_awake_content_bottom = cy + 16.0;
    y + h + GAP
}

fn tab_packs(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let inner_w = w - CARD_PAD * 2.0;
    let ix = x + CARD_PAD;
    let all_bundled = !model.packs.is_empty()
        && model
            .packs
            .iter()
            .all(|pk| matches!(pk.status, PackStatusView::Bundled { .. }));
    let intro = if all_bundled {
        "运行时与模型已随本安装包内置，无需联网下载；截图文字识别自动优先使用 PP-OCRv6，加载失败时回退系统 OCR。"
    } else {
        "安装 PP-OCRv6 模型与 ONNX Runtime 后，截图文字识别自动优先使用 PP-OCRv6，未安装或加载失败时回退系统 OCR。组件包按需安装到 %LOCALAPPDATA%\\Craftools\\packs，主源为魔搭社区仓库 KrisShin/Craftools-Packs，也可用本地 zip 导入。"
    };
    let intro_h = wrapped_height(ui, intro, inner_w, 11.5, NORMAL);
    let mut list_h = 0.0;
    let mut heights = Vec::new();
    for pk in &model.packs {
        let dh = wrapped_height(ui, &pk.description, inner_w - 24.0, 11.5, NORMAL);
        let ph = 12.0 + 24.0 + 6.0 + dh + 8.0 + 34.0 + 12.0;
        heights.push(ph);
        list_h += ph + 8.0;
    }
    let import_h = if model.packs.is_empty() || all_bundled {
        0.0
    } else {
        10.0 + 1.0 + 10.0 + 20.0 + 6.0 + 28.0 + 8.0 + EDITOR_H
    };
    let h = CARD_PAD + 28.0 + 8.0 + intro_h + 8.0 + list_h + import_h + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::Packs.icon_slot(), "可选组件包", ix, cy);
    cy += 28.0 + 8.0;
    ui.text_wrapped(intro, Rect::new(ix, cy, inner_w, intro_h), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    cy += intro_h + 8.0;
    for (pk, ph) in model.packs.iter().zip(heights.iter().copied()) {
        let card_r = Rect::new(ix, cy, inner_w, ph);
        ui.glass(card_r, 10.0, p.material(Material::Recessed));
        let mut py = cy + 12.0;
        let px = ix + 12.0;
        let pw = inner_w - 24.0;
        let name_w = ui.measure(&pk.name, 13.0, SEMI);
        ui.text_row(&pk.name, px, py, name_w + 10.0, 24.0, 13.0, SEMI, p.text, TextAlign::Leading);
        let mut bx = px + name_w + 8.0;
        bx += ui.badge_at(bx, py + 1.0, 22.0, &format!("v{}", pk.version), BadgeTone::Muted) + 6.0;
        bx += ui.badge_at(bx, py + 1.0, 22.0, &pk.kind, BadgeTone::Accent) + 8.0;
        let size_x = bx;
        let sz = elide(ui, &pk.size_label, 11.0, NORMAL, (px + pw - size_x).max(20.0));
        ui.text_row(&sz, size_x, py, (px + pw - size_x).max(20.0), 24.0, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
        py += 24.0 + 6.0;
        let dh = wrapped_height(ui, &pk.description, pw, 11.5, NORMAL);
        ui.text_wrapped(&pk.description, Rect::new(px, py, pw, dh), 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
        py += dh + 8.0;
        match &pk.status {
            PackStatusView::NotInstalled => {
                let (clicked, mut bx) = draw_button(ui, item_id("pack_install", &pk.id), px, py, "安装", ButtonStyle::Secondary, Some(IconSlot::ButtonDownloadText), true);
                if clicked {
                    state.push(SettingsCommand::PackInstall(pk.id.clone()));
                }
                ui.text_row("未安装", bx + 8.0, py, (px + pw - bx - 8.0).max(20.0), BUTTON_H, 11.0, NORMAL, p.text_muted, TextAlign::Leading);
                let _ = &mut bx;
            }
            PackStatusView::Downloading { progress } => {
                ui.progress_bar(Rect::new(px, py + 12.0, 200.0, 6.0), progress.clamp(0.0, 1.0));
                let pct = format!("{:.0}%", progress.clamp(0.0, 1.0) * 100.0);
                ui.text_row(&pct, px + 210.0, py, 60.0, BUTTON_H, 11.0, NORMAL, p.text_secondary, TextAlign::Leading);
            }
            PackStatusView::Installed { version, size_label } => {
                let text = format!("已安装 v{version} · {size_label}");
                let bw = ui.badge_at(px, py + 4.0, 22.0, &text, BadgeTone::Success);
                let (clicked, _) = draw_button(ui, item_id("pack_uninstall", &pk.id), px + bw + 8.0, py, "卸载", ButtonStyle::Secondary, Some(IconSlot::ButtonTrashText), true);
                if clicked {
                    state.push(SettingsCommand::PackUninstall(pk.id.clone()));
                }
            }
            PackStatusView::Bundled { version, size_label } => {
                let text = format!("已内置 v{version} · {size_label}");
                ui.badge_at(px, py + 4.0, 22.0, &text, BadgeTone::Success);
            }
            PackStatusView::Failed { error } => {
                let msg = format!("失败: {error}");
                let tw = ui.measure("重试", 12.5, SEMI) + 16.0 + 6.0 + 15.0 + 26.0;
                let ew = (pw - tw - 8.0).max(40.0);
                let e = elide(ui, &msg, 11.0, NORMAL, ew);
                ui.text_row(&e, px, py, ew, BUTTON_H, 11.0, NORMAL, p.danger, TextAlign::Leading);
                let (clicked, _) = draw_button(ui, item_id("pack_retry", &pk.id), px + pw - tw, py, "重试", ButtonStyle::Secondary, Some(IconSlot::ButtonRefreshText), true);
                if clicked {
                    state.push(SettingsCommand::PackInstall(pk.id.clone()));
                }
            }
        }
        cy += ph + 8.0;
    }
    if !model.packs.is_empty() && !all_bundled {
        cy += 10.0;
        hairline(ui, p, ix, cy, inner_w);
        cy += 11.0;
        ui.text_row("本地 zip 离线导入", ix, cy, inner_w, 20.0, 12.5, SEMI, p.text, TextAlign::Leading);
        cy += 20.0 + 6.0;
        let items: Vec<(String, Option<IconSlot>, bool)> = model
            .packs
            .iter()
            .map(|pk| (pk.name.clone(), None, pk.id == state.local_import_pack))
            .collect();
        let (sel, bottom) = pill_row(ui, state, "pack_select", &items, ix, cy, inner_w);
        if let Some(i) = sel {
            if let Some(pk) = model.packs.get(i) {
                state.local_import_pack = pk.id.clone();
            }
        }
        cy = bottom.max(cy + 28.0) + 8.0;
        let button_w = button_width(ui, "导入", Some(IconSlot::ButtonDownloadBrand));
        let path_w = (inner_w - button_w - 8.0).max(120.0);
        text_edit_line(ui, import_path_id(), &mut state.import_path, ix, cy, path_w, "本地 .zip 完整路径");
        let path = state.import_path.text().trim().to_string();
        let (import, _) = draw_button(ui, action_id("pack_import"), ix + path_w + 8.0, cy, "导入", ButtonStyle::Primary, Some(IconSlot::ButtonDownloadBrand), !path.is_empty());
        if import && !path.is_empty() {
            state.push(SettingsCommand::PackImport { id: state.local_import_pack.clone(), path });
        }
    }
    y + h + GAP
}

#[allow(clippy::too_many_arguments)]
fn section_header(
    ui: &mut Ui<'_, '_>,
    p: &Palette,
    slot: IconSlot,
    title: &str,
    desc: &str,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let d = crate::icon::icon_def(slot);
    ui.icon(d.icon, x + 8.0, y + 10.0, d.draw_size(), p.accent);
    ui.text_row(title, x + 22.0, y, (w - 22.0).max(40.0), 20.0, 12.5, SEMI, p.accent, TextAlign::Leading);
    if desc.is_empty() {
        20.0
    } else {
        let dh = wrapped_height(ui, desc, w, 11.5, NORMAL);
        ui.text_wrapped(desc, Rect::new(x, y + 20.0, w, dh), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
        20.0 + 4.0 + dh
    }
}

fn small_btn(ui: &mut Ui<'_, '_>, id: WidgetId, x: f32, y: f32, label: &str, style: ButtonStyle) -> bool {
    let w = ui.measure(label, 11.5, NORMAL) + 18.0;
    ui.button(id, Rect::new(x, y, w.max(42.0), 26.0), label, style, None, true).clicked
}

fn small_btn_w(ui: &Ui<'_, '_>, label: &str) -> f32 {
    (ui.measure(label, 11.5, NORMAL) + 18.0).max(42.0)
}

fn tab_shortcuts(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    let d_tray = "选择单击任务栏托盘图标时执行的动作，立即生效并保存";
    let d_menu = "搜索、截图、保持唤醒、设置、退出固定显示；勾选其他功能加入右键菜单，立即生效并保存";
    let d_keys = "点击「录制」按下新组合键，Esc 取消；清除后不注册。「找鼠标」默认连按 3 次 Ctrl，可改绑但不可清除，可在上方关闭功能";
    // 「找鼠标」卡片：功能开关与全屏触发策略。
    let fm_desc = "触发后当前屏幕压暗，在鼠标位置显示聚光灯圆环并自动淡出。默认连按 3 次 Ctrl 触发，可在下方快捷键列表改绑（不能清除）。全屏应用下默认不触发。";
    let fm_desc_h = wrapped_height(ui, fm_desc, iw, 11.0, NORMAL);
    let fm_h = CARD_PAD + 28.0 + 8.0 + 30.0 + 4.0 + 30.0 + 4.0 + fm_desc_h + CARD_PAD;
    card(ui, p, x, y, w, fm_h);
    let mut fy = y + CARD_PAD;
    card_header(ui, p, IconSlot::SettingsNavShortcuts, "找鼠标", ix, fy);
    fy += 28.0 + 8.0;
    let mut fm_enabled = model.find_mouse_enabled;
    if checkbox_row(
        ui,
        action_id("find_mouse_enabled"),
        ix,
        fy + 2.0,
        iw,
        &mut fm_enabled,
        "启用找鼠标",
    ) {
        state.push(SettingsCommand::SetFindMouseEnabled(fm_enabled));
    }
    fy += 30.0 + 4.0;
    let mut fm_ignore_fullscreen = model.find_mouse_ignore_fullscreen;
    if checkbox_row(
        ui,
        action_id("find_mouse_ignore_fullscreen"),
        ix,
        fy + 2.0,
        iw,
        &mut fm_ignore_fullscreen,
        "全屏应用下不触发",
    ) {
        state.push(SettingsCommand::SetFindMouseIgnoreFullscreen(fm_ignore_fullscreen));
    }
    fy += 30.0 + 4.0;
    ui.text_wrapped(fm_desc, Rect::new(ix, fy, iw, fm_desc_h), 11.0, NORMAL, p.text_muted, TextAlign::Leading);
    let y = y + fm_h + GAP;
    let h1 = 20.0 + 4.0 + wrapped_height(ui, d_tray, iw, 11.5, NORMAL);
    let h2 = 20.0 + 4.0 + wrapped_height(ui, d_menu, iw, 11.5, NORMAL);
    let h3 = 20.0 + 4.0 + wrapped_height(ui, d_keys, iw, 11.5, NORMAL);
    let opt_rows = model.tray_menu_options.len() as f32 * 28.0;
    let hot_rows = model.hotkeys.len() as f32 * 30.0;
    let hot_view_h = hot_rows.max(1.0);
    let click_items: Vec<(String, Option<IconSlot>, bool)> = model
        .tray_click_actions
        .iter()
        .map(|c| (c.label.clone(), None, c.value == model.tray_click_action))
        .collect();
    // 胶囊行会随可用宽度换行，卡片高度必须按实际行高计入，否则内容会溢出卡片底边。
    let click_sizes: Vec<(f32, f32)> = click_items
        .iter()
        .map(|(label, icon, _)| (pill_width(ui, label, *icon), 28.0))
        .collect();
    let click_h = crate::widgets::flow_layout(&click_sizes, iw, 6.0, 6.0).1;
    let built = [
        ("Enter", "打开选中项 / 执行内置命令"),
        ("Ctrl + Enter", "打开所在文件夹并选中"),
        ("Ctrl + Shift + C", "复制选中项完整路径"),
        ("↑ / ↓ / PgUp / PgDn", "移动选择"),
        ("Tab / Space（列表模式）", "切换预览面板"),
        ("Esc", "隐藏启动器 / 返回搜索"),
    ];
    let built_h = built.len() as f32 * 26.0;
    let h = CARD_PAD
        + h1
        + click_h
        + 16.0
        + h2
        + 4.0
        + opt_rows
        + 16.0
        + h3
        + 8.0
        + hot_view_h
        + 14.0
        + 20.0
        + 6.0
        + built_h
        + CARD_PAD;
    card(ui, p, x, y, w, h);
    state.last_shortcuts_card_bottom = y + h;
    let mut cy = y + CARD_PAD;
    cy += section_header(ui, p, IconSlot::SettingsNavLauncher, "托盘图标左键单击", d_tray, ix, cy, iw);
    let (clicked, click_bottom) = pill_row(ui, state, "tray_click", &click_items, ix, cy, iw);
    if let Some(i) = clicked {
        if let Some(c) = model.tray_click_actions.get(i) {
            state.push(SettingsCommand::SetTrayClick(c.value.clone()));
        }
    }
    cy = click_bottom + 16.0;
    cy += section_header(ui, p, IconSlot::SettingsNavIndex, "托盘右键菜单", d_menu, ix, cy, iw);
    cy += 4.0;
    for (i, opt) in model.tray_menu_options.iter().enumerate() {
        let mut selected = opt.selected;
        let label_w = (iw - 160.0).max(60.0);
        let r = Rect::new(ix, cy + 1.0, label_w, 26.0);
        if ui.checkbox(item_id("tray_menu", i), r, &mut selected, &opt.desc).changed {
            state.push(SettingsCommand::SetTrayMenuItem { value: opt.value.clone(), enabled: selected });
        }
        let right = format!("菜单显示：{}", craftools_core::i18n::translate(&opt.menu_label));
        let rw = ui.measure(&right, 11.0, NORMAL).min(154.0);
        let rt = elide(ui, &right, 11.0, NORMAL, rw);
        ui.text_row(&rt, ix + iw - rw, cy, rw, 28.0, 11.0, NORMAL, p.text_muted, TextAlign::Trailing);
        cy += 28.0;
    }
    cy += 16.0;
    cy += section_header(ui, p, IconSlot::SettingsNavShortcuts, "全局快捷键（可自定义）", d_keys, ix, cy, iw);
    cy += 8.0;
    let mut clear_action: Option<String> = None;
    let mut reset_action: Option<String> = None;
    for (i, row) in model.hotkeys.iter().enumerate() {
        let ry = cy + i as f32 * 30.0;
        let chip = Rect::new(ix, ry + 2.0, 148.0, 26.0);
        let spec = if row.recording {
            let mut s = p.glass.control_active.clone();
            s.rim_a = Color::premul(p.accent.r, p.accent.g, p.accent.b, 220);
            s.inner_glow = Color::premul(p.accent.r, p.accent.g, p.accent.b, 42);
            s
        } else {
            p.glass.recessed.clone()
        };
        ui.glass(chip, 7.0, &spec);
        let key_text = if row.recording {
            if row.action == "find_mouse" {
                "请按快捷键或连按 Ctrl 3 次…".to_string()
            } else {
                "请按下快捷键…".to_string()
            }
        } else if row.binding.is_empty() {
            "未设置".to_string()
        } else {
            row.binding.clone()
        };
        let kc = if row.recording {
            p.accent
        } else if row.binding.is_empty() {
            p.text_muted
        } else {
            p.text
        };
        ui.text_row(&key_text, chip.x + 10.0, chip.y, chip.w - 16.0, chip.h, 11.5, NORMAL, kc, TextAlign::Leading);
        let mut bx = ix + iw;
        let btn_y = ry + 2.0;
        if row.recording {
            let lw = small_btn_w(ui, "取消");
            bx -= lw;
            if small_btn(ui, item_id("hk_cancel", i), bx, btn_y, "取消", ButtonStyle::Ghost) {
                state.push(SettingsCommand::HotkeyCancelRecord);
            }
        } else {
            let lw = small_btn_w(ui, "录制");
            bx -= lw;
            if small_btn(ui, item_id("hk_record", i), bx, btn_y, "录制", ButtonStyle::Secondary) {
                state.push(SettingsCommand::HotkeyStartRecord(row.action.clone()));
            }
            bx -= 4.0;
            if row.can_clear && !row.binding.is_empty() {
                let cw = small_btn_w(ui, "清除");
                bx -= cw;
                if small_btn(ui, item_id("hk_clear", i), bx, btn_y, "清除", ButtonStyle::Ghost) {
                    clear_action = Some(row.action.clone());
                }
                bx -= 4.0;
            }
            let rw = small_btn_w(ui, "恢复默认");
            bx -= rw;
            if small_btn(ui, item_id("hk_reset", i), bx, btn_y, "恢复默认", ButtonStyle::Ghost) {
                reset_action = Some(row.action.clone());
            }
            bx -= 8.0;
        }
        let desc_x = chip.right() + 12.0;
        let desc_w = (bx - 8.0 - desc_x).max(30.0);
        let d = elide(ui, &row.label, 12.0, NORMAL, desc_w);
        ui.text_row(&d, desc_x, ry, desc_w, 30.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
    }
    if let Some(action) = clear_action {
        state.push(SettingsCommand::HotkeyClear(action));
    }
    if let Some(action) = reset_action {
        state.push(SettingsCommand::HotkeyResetDefault(action));
    }
    cy += hot_view_h + 14.0;
    ui.text_row("启动器内置按键", ix, cy, iw, 20.0, 13.0, SEMI, p.accent, TextAlign::Leading);
    cy += 20.0 + 6.0;
    for (k, desc) in built {
        let chip = Rect::new(ix, cy + 1.0, 190.0, 24.0);
        ui.glass(chip, 7.0, &p.glass.recessed);
        ui.text_row(k, chip.x + 8.0, chip.y, chip.w - 12.0, chip.h, 11.5, NORMAL, p.accent, TextAlign::Leading);
        let dx = ix + 190.0 + 12.0;
        let dw = (ix + iw - dx).max(20.0);
        let d = elide(ui, desc, 12.0, NORMAL, dw);
        ui.text_row(&d, dx, cy, dw, 26.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
        cy += 26.0;
    }
    state.last_shortcuts_content_bottom = cy;
    y + h + GAP
}

fn tab_about(
    ui: &mut Ui<'_, '_>,
    state: &mut SettingsState,
    p: &Palette,
    model: &SettingsModel,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let ix = x + CARD_PAD;
    let iw = w - CARD_PAD * 2.0;
    // 路径行尾预留 26px 图标按钮列，文字换行宽度相应收窄，卡片高度按 图标/文字 较高者计算。
    let path_icon = 26.0;
    let path_text_w = (iw - path_icon - 6.0).max(40.0);
    let data_line = format!("数据目录：{}", model.data_dir);
    let log_line = format!("日志文件：{}", model.log_file);
    let data_text_h = wrapped_height(ui, &data_line, path_text_w, 11.5, NORMAL);
    let log_text_h = wrapped_height(ui, &log_line, path_text_w, 11.5, NORMAL);
    let data_h = data_text_h.max(path_icon);
    let log_h = log_text_h.max(path_icon);
    let notes_text = match &model.update {
        UpdateView::Available { notes, .. } if !notes.trim().is_empty() => notes.chars().take(600).collect::<String>(),
        _ => String::new(),
    };
    let notes_dh = if notes_text.is_empty() { 0.0 } else { wrapped_height(ui, &notes_text, iw - 24.0, 11.5, NORMAL) };
    let notes_h = if notes_text.is_empty() { 0.0 } else { 10.0 + 12.0 + 18.0 + 6.0 + notes_dh + 12.0 };
    let upd_fail_h = match &model.update {
        UpdateView::Failed(e) => 4.0 + wrapped_height(ui, e, iw, 10.5, NORMAL),
        _ => 0.0,
    };
    let upd_apply_fail_h = match &model.update {
        UpdateView::ApplyFailed(e) => wrapped_height(ui, &format!("更新失败: {e}"), iw, 11.5, NORMAL),
        _ => 0.0,
    };
    let update_h = if model.packaged {
        20.0
    } else {
        match &model.update {
            UpdateView::Idle | UpdateView::UpToDate(_) | UpdateView::Available { .. } | UpdateView::Failed(_) => BUTTON_H + upd_fail_h,
            UpdateView::Checking | UpdateView::Downloading => 24.0,
            UpdateView::Applied => 20.0,
            UpdateView::ApplyFailed(_) => upd_apply_fail_h,
        }
    };
    let link_h = 30.0;
    let h = CARD_PAD
        + 28.0
        + 8.0
        + 44.0
        + 4.0
        + link_h
        + 8.0
        + data_h
        + 4.0
        + log_h
        + 10.0
        + update_h
        + notes_h
        + CARD_PAD;
    card(ui, p, x, y, w, h);
    let mut cy = y + CARD_PAD;
    card_header(ui, p, SettingsTab::About.icon_slot(), "关于", ix, cy);
    cy += 28.0 + 8.0;
    let logo = Rect::new(ix, cy, 40.0, 40.0);
    ui.brand_logo(logo);
    let tx = logo.right() + 10.0;
    let tw = (ix + iw - tx).max(60.0);
    ui.text_row(&format!("Craftools v{}", model.version), tx, cy - 1.0, tw, 20.0, 15.0, SEMI, p.text, TextAlign::Leading);
    ui.text_row("TopUtils · 顶尖工具", tx, cy + 18.0, tw, 16.0, 12.0, NORMAL, p.accent, TextAlign::Leading);
    let tag = "Windows 原生效率工具 · Rust + Win32 / Direct2D · MIT 许可";
    ui.text_row(&elide(ui, tag, 11.5, NORMAL, tw), tx, cy + 33.0, tw, 16.0, 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    cy += 44.0 + 4.0;
    if ui.button(action_id("about_url"), Rect::new(ix, cy, button_width(ui, "https://toputils.top", Some(IconSlot::ButtonOpenText)), BUTTON_H), "https://toputils.top", ButtonStyle::Ghost, Some(IconSlot::ButtonOpenText), true).clicked {
        state.push(SettingsCommand::OpenUrl("https://toputils.top".to_string()));
    }
    cy += link_h + 8.0;
    ui.text_wrapped(&data_line, Rect::new(ix, cy, path_text_w, data_text_h), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    let data_icon_r = Rect::new(ix + iw - path_icon, cy + (data_h - path_icon) * 0.5, path_icon, path_icon);
    if ui.icon_button(action_id("about_data_dir"), data_icon_r, IconSlot::RowActionReveal, true).clicked {
        state.push(SettingsCommand::RevealAboutPath(AboutPath::DataDir));
    }
    cy += data_h + 4.0;
    ui.text_wrapped(&log_line, Rect::new(ix, cy, path_text_w, log_text_h), 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    let log_icon_r = Rect::new(ix + iw - path_icon, cy + (log_h - path_icon) * 0.5, path_icon, path_icon);
    if ui.icon_button(action_id("about_log_file"), log_icon_r, IconSlot::RowActionReveal, true).clicked {
        state.push(SettingsCommand::RevealAboutPath(AboutPath::LogFile));
    }
    cy += log_h + 10.0;
    if model.packaged {
        ui.text_row("Microsoft Store 版：更新由 Microsoft Store 自动提供", ix, cy, iw, 20.0, 11.5, NORMAL, p.text_muted, TextAlign::Leading);
    } else {
        match &model.update {
            UpdateView::Idle => {
                let (clicked, _) = draw_button(ui, action_id("update_check"), ix, cy, "检查更新", ButtonStyle::Primary, Some(IconSlot::ButtonRefreshBrand), true);
                if clicked {
                    state.push(SettingsCommand::CheckUpdate);
                }
            }
            UpdateView::Checking => {
                ui.text_row("正在检查更新…", ix, cy, iw, 24.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
            }
            UpdateView::UpToDate(v) => {
                let text = format!("已是最新版本 {v}");
                let bw = ui.badge_at(ix, cy + 4.0, 22.0, &text, BadgeTone::Success);
                let (clicked, _) = draw_button(ui, action_id("update_recheck"), ix + bw + 8.0, cy, "重新检查", ButtonStyle::Secondary, Some(IconSlot::ButtonRefreshText), true);
                if clicked {
                    state.push(SettingsCommand::CheckUpdate);
                }
            }
            UpdateView::Available { latest, .. } => {
                let text = format!("发现新版本 {latest}");
                let bw = ui.badge_at(ix, cy + 4.0, 22.0, &text, BadgeTone::Accent);
                let (clicked, _) = draw_button(ui, action_id("update_download"), ix + bw + 8.0, cy, "下载并安装", ButtonStyle::Primary, Some(IconSlot::ButtonDownloadBrand), true);
                if clicked {
                    state.push(SettingsCommand::DownloadUpdate);
                }
            }
            UpdateView::Failed(e) => {
                let note = "检查更新失败（离线可正常使用）";
                let bw = ui.badge_at(ix, cy + 4.0, 22.0, note, BadgeTone::Warning);
                let retry_x = ix + bw + 8.0;
                let retry_w = button_width(ui, "重试", Some(IconSlot::ButtonRefreshText));
                let (clicked, _) = draw_button(ui, action_id("update_retry"), retry_x, cy, "重试", ButtonStyle::Secondary, Some(IconSlot::ButtonRefreshText), true);
                if clicked {
                    state.push(SettingsCommand::CheckUpdate);
                }
                // 直连 GitHub API 失败时给出仓库最新 Release 的网页入口，由用户点击后交给浏览器下载。
                let (open_release, _) = draw_button(
                    ui,
                    action_id("update_release_page"),
                    retry_x + retry_w + 8.0,
                    cy,
                    "打开发布页",
                    ButtonStyle::Ghost,
                    Some(IconSlot::ButtonOpenText),
                    true,
                );
                if open_release {
                    state.push(SettingsCommand::OpenUrl(craftools_core::updater::latest_release_page_url()));
                }
                cy += BUTTON_H + 4.0;
                let eh = wrapped_height(ui, e, iw, 10.5, NORMAL);
                ui.text_wrapped(e, Rect::new(ix, cy, iw, eh), 10.5, NORMAL, p.text_muted, TextAlign::Leading);
            }
            UpdateView::Downloading => {
                ui.text_row("正在下载并安装更新…", ix, cy, iw, 24.0, 12.0, NORMAL, p.text_secondary, TextAlign::Leading);
            }
            UpdateView::Applied => {
                ui.text_row("更新完成，正在重启…", ix, cy, iw, 20.0, 12.0, NORMAL, p.success, TextAlign::Leading);
            }
            UpdateView::ApplyFailed(e) => {
                let msg = format!("更新失败: {e}");
                let eh = wrapped_height(ui, &msg, iw, 11.5, NORMAL);
                ui.text_wrapped(&msg, Rect::new(ix, cy, iw, eh), 11.5, NORMAL, p.danger, TextAlign::Leading);
            }
        }
    }
    cy += update_h;
    if !notes_text.is_empty() {
        cy += 10.0;
        let card_r = Rect::new(ix, cy, iw, 12.0 + 18.0 + 6.0 + notes_dh + 12.0);
        ui.glass(card_r, 10.0, p.material(Material::Recessed));
        let mut ny = cy + 12.0;
        ui.text_row("更新说明", ix + 12.0, ny, iw - 24.0, 18.0, 12.0, SEMI, p.text, TextAlign::Leading);
        ny += 18.0 + 6.0;
        ui.text_wrapped(&notes_text, Rect::new(ix + 12.0, ny, iw - 24.0, notes_dh), 11.5, NORMAL, p.text_secondary, TextAlign::Leading);
    }
    y + h + GAP
}

// ---------- 窗口线程 ----------

struct SettingsHandler {
    bridge: Arc<SettingsBridge>,
    theme_sync: Arc<ThemeSync>,
    palette: Palette,
    applied_theme: ThemeSnapshot,
    icons: IconCache,
    ui_state: UiState,
    state: SettingsState,
    model: SettingsModel,
    model_gen: u64,
}

impl SettingsHandler {
    fn new(bridge: Arc<SettingsBridge>, theme_sync: Arc<ThemeSync>) -> Self {
        let snapshot = theme_sync.snapshot();
        let palette = snapshot.palette();
        let model_gen = bridge.model_generation();
        let model = bridge.model();
        Self {
            bridge,
            theme_sync,
            palette,
            applied_theme: snapshot,
            icons: IconCache::new(),
            ui_state: UiState::new(),
            state: SettingsState::new(),
            model,
            model_gen,
        }
    }

    fn sync_theme(&mut self) {
        let snap = self.theme_sync.snapshot();
        if snap != self.applied_theme {
            self.applied_theme = snap;
            self.palette = snap.palette();
        }
    }

    fn sync_model(&mut self) {
        let gen = self.bridge.model_generation();
        if gen != self.model_gen {
            self.model = self.bridge.model();
            self.model_gen = gen;
        }
    }
}

impl WindowHandler for SettingsHandler {
    fn paint(&mut self, canvas: &mut Canvas<'_>, input: &FrameInput) {
        self.sync_theme();
        self.sync_model();
        let model = self.model.clone();
        draw_settings_window(
            canvas,
            &self.palette,
            &mut self.icons,
            input,
            &mut self.ui_state,
            &mut self.state,
            &model,
            false,
        );
        for cmd in self.state.take_commands() {
            self.bridge.push_command(cmd);
        }
    }

    fn ime_caret(&self) -> Option<(f32, f32)> {
        self.ui_state.ime_caret
    }

    fn wants_repaint(&self) -> bool {
        self.icons.has_pending_shell_icons()
    }

    fn cursor(&self) -> CursorKind {
        self.ui_state.cursor
    }

    fn on_hidden(&mut self) {
        self.icons.clear();
        self.ui_state.clear_graphics_cache();
        self.state.release_graphics();
    }
}

/// 在当前线程创建并运行设置窗口，直到 [`SettingsBridge::shutdown`] 被调用。
pub fn run_settings_window(
    bridge: Arc<SettingsBridge>,
    theme_sync: Arc<ThemeSync>,
) -> anyhow::Result<()> {
    run_settings_window_with(bridge, theme_sync, |_| {})
}

/// 同 [`run_settings_window`]，窗口首次显示后回调一次宿主，供探针/示例读取 DWM 与窗口状态。
pub fn run_settings_window_with<F>(
    bridge: Arc<SettingsBridge>,
    theme_sync: Arc<ThemeSync>,
    on_ready: F,
) -> anyhow::Result<()>
where
    F: FnOnce(&WindowHost),
{
    bridge.set_waiter(std::thread::current());
    let snap = theme_sync.snapshot();
    let options = WindowOptions {
        title: SETTINGS_WINDOW_TITLE.to_string(),
        width: DEFAULT_WIDTH,
        height: DEFAULT_HEIGHT,
        visible: false,
        always_on_top: true,
        dark: snap.is_dark(),
        backdrop: snap.backdrop,
        backdrop_opacity: snap.glass_opacity,
        backdrop_blur: snap.glass_blur,
        resizable: true,
        drag_band: DRAG_BAND,
        drag_exclude_right: DRAG_EXCLUDE_RIGHT,
        min_width: MIN_WIDTH,
        min_height: MIN_HEIGHT,
        ..Default::default()
    };
    let handler = Box::new(SettingsHandler::new(Arc::clone(&bridge), Arc::clone(&theme_sync)));
    let host = WindowHost::new_auto(options, handler)?;
    let mut shown = false;
    let mut last_focus = bridge.focus_serial();
    let mut last_theme = snap;
    let mut last_gen = bridge.model_generation();
    let mut was_foreground = false;
    let mut modal_active = false;
    let mut modal_size: Option<(f32, f32)> = None;
    let mut normal_bounds: Option<(i32, i32, i32, i32)> = None;
    let mut on_ready = Some(on_ready);
    while host.pump_messages() && !bridge.is_shutdown() {
        let want = bridge.visible_requested();
        if want != shown {
            shown = want;
            if want {
                host.show();
                was_foreground = host.is_foreground();
                last_focus = bridge.focus_serial();
                if let Some(cb) = on_ready.take() {
                    cb(&host);
                }
            } else {
                host.hide();
                was_foreground = false;
            }
        } else if shown {
            let fs = bridge.focus_serial();
            if fs != last_focus {
                last_focus = fs;
                host.focus();
            }
            if host.is_foreground() {
                was_foreground = true;
            } else if was_foreground {
                // 打开系统目录/文件选择器等模态对话框期间不自动隐藏。
                std::thread::sleep(Duration::from_millis(60));
                let _ = host.pump_messages();
                if !host.is_foreground() {
                    if bridge.modal_active() || bridge.incoming_modal_active() {
                        was_foreground = true;
                    } else {
                        was_foreground = false;
                        if bridge.visible_requested() && !bridge.is_shutdown() {
                            bridge.push_command(SettingsCommand::RequestHide);
                        }
                    }
                }
            }
        } else {
            was_foreground = false;
            last_focus = bridge.focus_serial();
        }
        let now_theme = theme_sync.snapshot();
        if now_theme != last_theme {
            last_theme = now_theme;
            host.set_dwm(now_theme.is_dark(), now_theme.backdrop, now_theme.glass_opacity, now_theme.glass_blur);
        }
        let gen = bridge.model_generation();
        if gen != last_gen {
            last_gen = gen;
            host.request_repaint();
        }
        // 接收确认模态使用独立小窗：出现时记住设置窗口原位置/尺寸并切到紧凑对话框，
        // 确认结束后恢复；避免大尺寸空设置窗在收文件时抢占屏幕。
        let model = bridge.model();
        let incoming_size = model
            .drop
            .incoming
            .as_ref()
            .map(incoming_dialog_size)
            .or_else(|| model.drop.transfer.as_ref().map(transfer_dialog_size));
        let want_modal = incoming_size.is_some();
        let want_modal_size = incoming_size.unwrap_or((640.0, 420.0));
        if want_modal != modal_active {
            if want_modal {
                let current = host.bounds_px();
                if current.2 > 0 && current.3 > 0 {
                    normal_bounds = Some(current);
                }
                // 设置页有 MIN_WIDTH×MIN_HEIGHT 的 WM_GETMINMAXINFO 限制；不先解除，
                // SetWindowPos 会被夹回 760×520，而画面只画到 640×289，
                // 剩余窗口区域露出 DWM 背景形成大块灰黑背景。
                host.set_min_size(0.0, 0.0);
                let b = host.centered_bounds_px(want_modal_size.0, want_modal_size.1);
                host.set_bounds_px(b.0, b.1, b.2, b.3);
                host.set_min_size(want_modal_size.0, want_modal_size.1);
                modal_size = Some(want_modal_size);
            } else {
                host.set_min_size(MIN_WIDTH, MIN_HEIGHT);
                if let Some(b) = normal_bounds.take() {
                    host.set_bounds_px(b.0, b.1, b.2, b.3);
                }
                modal_size = None;
            }
            modal_active = want_modal;
            host.request_repaint();
        } else if want_modal && modal_size != Some(want_modal_size) {
            // 模态期间内容高度变化（长文本/文件数变化）：重新贴合高度并保持居中。
            host.set_min_size(0.0, 0.0);
            let b = host.centered_bounds_px(want_modal_size.0, want_modal_size.1);
            host.set_bounds_px(b.0, b.1, b.2, b.3);
            host.set_min_size(want_modal_size.0, want_modal_size.1);
            modal_size = Some(want_modal_size);
            host.request_repaint();
        }
        drop(model);
        if shown && host.wants_repaint() {
            host.request_repaint();
        }
        if !bridge.is_shutdown() && bridge.model_generation() == last_gen {
            std::thread::park_timeout(Duration::from_millis(if shown { 20 } else { 80 }));
        }
        std::thread::park_timeout(Duration::from_millis(0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_tabs_map_to_registered_nav_icon_slots() {
        assert_eq!(SettingsTab::Appearance.icon_slot(), IconSlot::SettingsNavAppearance);
        assert_eq!(SettingsTab::VideoEditor.icon_slot(), IconSlot::SettingsNavVideo);
        assert_eq!(SettingsTab::Shortcuts.icon_slot(), IconSlot::SettingsNavShortcuts);
        assert_ne!(SettingsTab::Index.icon_slot(), SettingsTab::About.icon_slot());
        for tab in SettingsTab::ALL {
            assert!(!tab.label().is_empty());
            let d = crate::icon::icon_def(tab.icon_slot());
            assert!(d.size > 0.0 && d.scale > 0.0);
        }
    }

    #[test]
    fn bridge_round_trips_settings_model_and_drains_commands() {
        let bridge = SettingsBridge::new(SettingsModel::default(), || {});
        assert_eq!(bridge.model_generation(), 1);
        bridge.set_model(SettingsModel {
            tab: SettingsTab::VideoEditor,
            tab_nonce: 3,
            ..Default::default()
        });
        assert_eq!(bridge.model_generation(), 2);
        assert_eq!(bridge.model().tab, SettingsTab::VideoEditor);
        bridge.push_command(SettingsCommand::RebuildIndex);
        bridge.push_command(SettingsCommand::BackToLauncher);
        assert_eq!(
            bridge.take_commands(),
            vec![SettingsCommand::RebuildIndex, SettingsCommand::BackToLauncher]
        );
        assert!(bridge.take_commands().is_empty());
        bridge.request_show(true);
        assert!(bridge.visible_requested());
        assert_eq!(bridge.focus_serial(), 1);
        bridge.set_modal(true);
        assert!(bridge.modal_active());
        bridge.set_modal(false);
        assert!(!bridge.modal_active());
        bridge.set_incoming_modal(true);
        assert!(bridge.incoming_modal_active());
        bridge.set_incoming_modal(false);
        assert!(!bridge.incoming_modal_active());
        bridge.request_hide();
        assert!(!bridge.visible_requested());
        bridge.shutdown();
        assert!(bridge.is_shutdown());
    }

    #[test]
    fn hotkey_capture_ignores_modifier_only_keys_and_esc_cancels() {
        let mut state = SettingsState::new();
        let mods = crate::input::Modifiers { ctrl: true, shift: false, alt: false };
        assert!(state.capture_hotkey_event(VK_CONTROL, mods, Some("screenshot")));
        assert!(state.take_commands().is_empty());
        assert!(state.capture_hotkey_event(0x70, mods, Some("screenshot")));
        assert_eq!(
            state.take_commands(),
            vec![SettingsCommand::HotkeyCapture { vk: 0x70, ctrl: true, shift: false, alt: false }]
        );
        assert!(state.capture_hotkey_event(
            VK_ESCAPE,
            crate::input::Modifiers::default(),
            Some("screenshot"),
        ));
        assert_eq!(state.take_commands(), vec![SettingsCommand::HotkeyCancelRecord]);
    }

    #[test]
    fn recording_find_mouse_accepts_triple_ctrl_tap_as_binding() {
        let mut state = SettingsState::new();
        let mods = crate::input::Modifiers { ctrl: true, shift: false, alt: false };
        assert!(state.capture_hotkey_event(VK_CONTROL, mods, Some("find_mouse")));
        assert!(state.take_commands().is_empty());
        assert!(state.capture_hotkey_event(VK_CONTROL, mods, Some("find_mouse")));
        assert!(state.take_commands().is_empty());
        assert!(state.capture_hotkey_event(VK_CONTROL, mods, Some("find_mouse")));
        assert_eq!(
            state.take_commands(),
            vec![SettingsCommand::HotkeyTapGesture { binding: "Ctrl*3".to_string() }]
        );
        // 普通组合键仍按常规方式录制；非找鼠标动作不接收连按手势。
        assert!(state.capture_hotkey_event(0x77, mods, Some("find_mouse")));
        assert_eq!(
            state.take_commands(),
            vec![SettingsCommand::HotkeyCapture { vk: 0x77, ctrl: true, shift: false, alt: false }]
        );
        state.capture_hotkey_event(VK_CONTROL, mods, Some("screenshot"));
        state.capture_hotkey_event(VK_CONTROL, mods, Some("screenshot"));
        state.capture_hotkey_event(VK_CONTROL, mods, Some("screenshot"));
        assert!(state.take_commands().is_empty(), "仅找鼠标支持连按手势绑定");
    }

    #[test]
    fn timeline_segment_spans_fill_width_by_effective_duration() {
        let spans = segment_x_spans(10.0, 100.0, &[1.0, 3.0]);
        assert_eq!(spans.len(), 2);
        assert!((spans[0].0 - 10.0).abs() < 1e-6 && (spans[0].1 - 35.0).abs() < 1e-6);
        assert!((spans[1].0 - 35.0).abs() < 1e-6 && (spans[1].1 - 110.0).abs() < 1e-6);
    }
}
