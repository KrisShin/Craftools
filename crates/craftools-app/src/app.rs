//! 应用主体：状态、事件处理与各功能 crate 接线；界面渲染位于 `ui.rs` 与 `settings.rs`。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use craftools_capture::{CaptureAction, CaptureOptions};
use craftools_core::hotkeys::HotkeyConfig;
use craftools_core::{AppConfig, AwakeController, AwakeMode};
use craftools_index::{ExclusionRule, IndexOptions, RuleKind, SearchEngine};
use craftools_packs::PackManager;
use craftools_record::{RecordOptions, Recorder};

use crate::hotkeys::{AppEvent, Emitter, TrayAwakeState, TrayControl};
use crate::launcher::{self, AppEntry, Category, CommandId, LauncherItem, NoteAction};
use crate::launcher_window::LauncherWindowHandle;
use crate::settings_window::SettingsWindowHandle;
use crate::notes::{self, Note};
use crate::usage::{self, UsageStats};
use crate::ocr_result::{RecognizeKind, RecognizeWindowHandle};
use crate::preview::PreviewState;
use crate::preview_window::{compute_preview_layout, preview_model_for, PreviewWindowHandle};
use craftools_ui::PreviewCommand;
use crate::record_ui::{self, RecordingUi};
use crate::settings::{SettingsState, SettingsTab, UpdateUi};
use crate::theme::{ThemeMode, ThemePreference};
use crate::winutil;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Launcher,
    Settings,
}

#[derive(Clone)]
pub(crate) struct StatusMsg {
    pub text: String,
    pub ok: bool,
    pub at: Instant,
}

pub struct CraftoolsApp {
    pub(crate) config: AppConfig,
    pub(crate) engine: Option<Arc<SearchEngine>>,
    pub(crate) engine_error: Option<String>,
    pub(crate) packs: PackManager,
    pub(crate) emitter: Emitter,
    pub(crate) events_rx: Receiver<AppEvent>,

    pub(crate) view: View,
    /// 用户保存的主题偏好（config.theme）。
    pub(crate) theme_pref: ThemePreference,
    /// 系统当前是否处于浅色应用主题；仅作为 `System` 偏好的解析输入。
    pub(crate) system_light: bool,
    /// Windows 当前系统强调色（sRGB）；读取失败时为 `None`，仅用于托盘菜单等系统元素。
    pub(crate) system_accent: Option<[u8; 3]>,
    /// 解析后的实际渲染主题。
    pub(crate) theme: ThemeMode,
    /// 跨线程主题同步槽：原生窗口（OCR/启动器）实时跟随主题变化。
    pub(crate) theme_sync: Arc<craftools_ui::ThemeSync>,
    pub(crate) query: String,
    pub(crate) category: Category,
    pub(crate) items: Vec<LauncherItem>,
    pub(crate) apps: Vec<AppEntry>,
    pub(crate) notes: Vec<Note>,
    /// 常用命中统计（`usage.json` 的内存副本），用于搜索结果排序加权。
    pub(crate) usage: UsageStats,
    /// 首页「常用」固定项（`quick_pins.json` 的内存副本），顺序即用户拖拽后的顺序。
    pub(crate) quick_pins: crate::quick_pins::QuickPins,
    /// 首页「常用 / 最近」两行快捷格子的用户自定义顺序（`quick_order.json` 的内存副本）。
    pub(crate) quick_order: crate::quick_order::QuickOrder,
    pub(crate) selected: usize,
    pub(crate) scroll_to_selected: bool,
    pub(crate) last_search_us: u64,
    pub(crate) focus_search: bool,
    pub(crate) list_mode: bool,

    pub(crate) preview_open: bool,
    pub(crate) preview: PreviewState,
    /// 原生独立预览窗口（独立 UI 线程）。
    pub(crate) preview_window: Option<PreviewWindowHandle>,
    /// 预览窗口当前是否处于显示请求态。
    pub(crate) preview_window_visible: bool,
    /// 当前预览模型对应的选中项 (路径, 修改时间)，避免重复下发相同内容。
    pub(crate) preview_model_key: Option<(PathBuf, u32)>,
    /// 当前已下发的预览内容版本号（后台加载完成时递增）。
    pub(crate) preview_model_rev: u64,
    /// 当前预览项的源路径，用于解析 Markdown 相对链接。
    pub(crate) preview_item_path: Option<PathBuf>,
    /// 截图 OCR / 二维码识别的独立原生结果窗口句柄（None 表示当前未打开）。
    pub(crate) recognize_window: Option<RecognizeWindowHandle>,
    /// 原生启动器窗口（独立 UI 线程）；None 仅出现在离屏出图/测试的示例应用里。
    pub(crate) launcher_window: Option<LauncherWindowHandle>,
    /// 每次要求聚焦原生启动器搜索框时递增。
    pub(crate) launcher_focus_nonce: u64,
    /// 启动器视图快照有变更，等待同步到原生窗口。
    pub(crate) launcher_dirty: bool,
    /// 上一次同步原生启动器快照的时间（用于定期刷新索引/内存徽章）。
    pub(crate) last_launcher_sync: Instant,
    /// 原生设置窗口（含视频编辑页，独立 UI 线程）；None 仅出现在离屏示例应用里。
    pub(crate) settings_window: Option<SettingsWindowHandle>,
    /// 设置窗口视图快照有变更，等待同步。
    pub(crate) settings_dirty: bool,
    /// 上一次同步原生设置快照的时间（用于定期刷新索引/组件包/更新状态）。
    pub(crate) last_settings_sync: Instant,
    /// 应用主动要求切换设置页签时递增。
    pub(crate) settings_tab_nonce: u64,
    /// 设置页文字缓冲被应用侧重置（打开设置/目录选择结果）时递增。
    pub(crate) settings_text_nonce: u64,
    /// 成功新增托盘唤醒选项后递增，通知原生设置窗口清空天/时/分输入。
    pub(crate) awake_input_nonce: u64,
    /// 上次推进视频播放/抽帧的时间。
    pub(crate) last_video_tick: Instant,

    pub(crate) status_msg: Option<StatusMsg>,

    pub(crate) window_visible: bool,
    pub(crate) window_focused: bool,
    pub(crate) closing: bool,

    pub(crate) recorder: Option<Recorder>,
    pub(crate) recording_ui: Option<RecordingUi>,
    /// 录屏管理/视频编辑状态（保留最近一次载入的视频，可在设置「视频编辑」中裁剪导出）。
    pub(crate) record_manager: Option<crate::record_manager::RecordManagerState>,
    /// 主动选择视频载入失败时的错误信息，显示在视频编辑页空状态中。
    pub(crate) video_editor_error: Option<String>,
    /// 正在搜索结果面板内编辑的笔记（正文与详细描述缓冲区）；不跳转设置页。
    pub(crate) note_inline_editor: Option<NoteInlineEditor>,
    pub(crate) settings: SettingsState,
    pub(crate) settings_tab: SettingsTab,

    pub(crate) awake: AwakeController,
    pub(crate) awake_active: Arc<AtomicBool>,
    pub(crate) awake_state: Arc<Mutex<TrayAwakeState>>,
    pub(crate) tray_control: Option<TrayControl>,
    pub(crate) stats_cache: Option<(Instant, craftools_index::IndexStats)>,
    /// 专用工作集缓存（每秒最多查询一次）。
    pub(crate) memory_cache: Option<(Instant, u64)>,
    /// 正在录制自定义快捷键的动作（None 表示未录制）。
    pub(crate) hotkey_capture: Option<&'static str>,
    /// 系统亚克力背景是否可用；不可用时液态玻璃自动降级为毛玻璃兜底。
    pub(crate) glass_supported: bool,
    /// 局域网互传运行态（LocalSend v2.2 兼容）。
    pub(crate) drop: crate::drop::DropState,
}

/// 搜索面板内嵌笔记编辑器状态：与 `note_edit_id/text/desc` 类似，但不离开启动器页面。
pub(crate) struct NoteInlineEditor {
    pub id: u64,
    pub text: String,
    pub description: String,
}

impl CraftoolsApp {
    pub fn new(
        config: AppConfig,
        awake_state: Arc<Mutex<TrayAwakeState>>,
        emitter: Emitter,
        events_rx: Receiver<AppEvent>,
        start_in_settings: bool,
        glass_supported: bool,
    ) -> Self {
        // 界面语言必须在任何窗口绘制前确定：配置为 system 时非简体中文系统默认英文。
        let language = craftools_core::i18n::Language::resolve(&config.ui_language);
        craftools_core::i18n::set_current(language);
        let system_light = craftools_core::system_theme::system_uses_light_theme();
        let system_accent = craftools_core::system_theme::read_system_accent_rgb();
        let theme_pref = ThemePreference::from_config(&config.theme);
        let theme = theme_pref.resolve(system_light);
        let theme_sync = Arc::new(craftools_ui::ThemeSync::new_with_accent(
            ui_theme_mode(theme),
            glass_supported,
            glass_supported,
            system_accent,
        ));
        theme_sync.set_glass_tuning(config.background_opacity, config.background_blur);
        let launcher_window = LauncherWindowHandle::spawn(
            craftools_ui::LauncherModel::default(),
            Arc::clone(&theme_sync),
            winutil::wake_event_loop,
        );
        let settings_window = SettingsWindowHandle::spawn(
            craftools_ui::SettingsModel::default(),
            Arc::clone(&theme_sync),
            winutil::wake_event_loop,
        );
        let preview_window = PreviewWindowHandle::spawn(
            craftools_ui::PreviewModel::default(),
            Arc::clone(&theme_sync),
            winutil::wake_event_loop,
        );

        let (engine, engine_error) = match build_engine(&config) {
            Ok(e) => (Some(e), None),
            Err(e) => {
                craftools_core::log_error!("索引引擎初始化失败: {e:#}");
                (None, Some(format!("{e:#}")))
            }
        };

        let packs = PackManager::new_with_bundled(
            craftools_core::paths::packs_dir(),
            PackManager::builtin_manifest(),
            craftools_core::paths::bundled_packs_dir(),
        );

        // 开始菜单 / AppsFolder 应用枚举会经过 COM Shell，冷启动可能耗时数秒到十几秒；
        // 放到后台线程，先把托盘、热键与窗口事件循环跑起来。
        spawn_load_apps(emitter.clone());
        let apps = Vec::new();
        let notes = notes::load_notes();
        let usage = usage::load_usage();
        let quick_pins = crate::quick_pins::load_quick_pins();
        let quick_order = crate::quick_order::load_quick_order();
        let mut app = Self {
            config,
            engine,
            engine_error,
            packs,
            emitter,
            events_rx,
            view: View::Launcher,
            theme_pref,
            system_light,
            system_accent,
            theme,
            theme_sync,
            query: String::new(),
            category: Category::All,
            items: Vec::new(),
            apps,
            notes,
            usage,
            quick_pins,
            quick_order,
            selected: 0,
            scroll_to_selected: false,
            last_search_us: 0,
            focus_search: false,
            list_mode: false,
            preview_open: false,
            preview: PreviewState::new(),
            preview_window: Some(preview_window),
            preview_window_visible: false,
            preview_model_key: None,
            preview_model_rev: 0,
            preview_item_path: None,
            recognize_window: None,
            launcher_window: Some(launcher_window),
            launcher_focus_nonce: 0,
            launcher_dirty: true,
            last_launcher_sync: Instant::now(),
            settings_window: Some(settings_window),
            settings_dirty: true,
            last_settings_sync: Instant::now(),
            settings_tab_nonce: 0,
            settings_text_nonce: 0,
            awake_input_nonce: 0,
            last_video_tick: Instant::now(),
            status_msg: None,
            window_visible: start_in_settings,
            window_focused: false,
            closing: false,
            recorder: None,
            recording_ui: None,
            record_manager: None,
            video_editor_error: None,
            note_inline_editor: None,
            settings: SettingsState::default(),
            settings_tab: SettingsTab::Index,
            awake: AwakeController::new(),
            awake_active: Arc::new(AtomicBool::new(false)),
            awake_state,
            tray_control: None,
            stats_cache: None,
            memory_cache: None,
            hotkey_capture: None,
            glass_supported,
            drop: crate::drop::DropState::default(),
        };
        app.sync_settings_buffers();
        app.restore_awake();
        app.reconcile_autostart();
        if let Some(err) = app.engine_error.clone() {
            app.set_status(format!("索引引擎初始化失败: {err}"), false);
        }
        app.sync_launcher_model();
        app.launcher_dirty = false;
        app.init_drop_runtime();
        app.sync_settings_model();
        app.settings_dirty = false;
        app
    }

    /// 把当前应用状态映射成原生启动器视图快照并推送给窗口线程。
    pub(crate) fn sync_launcher_model(&mut self) {
        let Some(bridge) = self.launcher_window.as_ref().map(|h| Arc::clone(&h.bridge)) else {
            return;
        };
        if self.focus_search && self.window_visible && self.view == View::Launcher {
            self.focus_search = false;
            self.launcher_focus_nonce = self.launcher_focus_nonce.wrapping_add(1);
        }
        let category = match self.category {
            Category::All => craftools_ui::LauncherCategory::All,
            Category::Files => craftools_ui::LauncherCategory::Files,
            Category::Apps => craftools_ui::LauncherCategory::Apps,
            Category::Commands => craftools_ui::LauncherCategory::Commands,
            Category::Bookmarks => craftools_ui::LauncherCategory::Bookmarks,
            Category::Notes => craftools_ui::LauncherCategory::Notes,
        };
        let apps = &self.apps;
        let items: Vec<craftools_ui::LauncherRow> = self
            .items
            .iter()
            .map(|item| launcher_row_from_item(item, apps))
            .collect();
        // 空查询主界面顶部「常用 / 最近」两行：按设置开关独立下发，关闭时不下发（行隐藏）。
        // 「常用」行 = 固定项（按用户排序排最前）+ 未固定命中项补齐；「最近」行按最近使用独立展示，不因固定而隐藏。
        let show_quick = self.query.trim().is_empty() && self.category != Category::Notes;
        let show_frequent = show_quick && self.config.launcher_show_frequent;
        let show_recent = show_quick && self.config.launcher_show_recent;
        let to_quick_tile = |entry: launcher::QuickRowEntry| -> craftools_ui::launcher::LauncherQuickTile {
            craftools_ui::launcher::LauncherQuickTile {
                key: entry.key,
                row: launcher_row_from_item(&entry.item, apps),
                pinned: entry.pinned,
            }
        };
        let frequent_items: Vec<craftools_ui::launcher::LauncherQuickTile> = if show_frequent {
            launcher::quick_row_entries_ordered(
                &self.quick_pins,
                &self.usage,
                launcher::QuickRowOrder::Frequent,
                &self.quick_order.frequent,
                &self.apps,
                &self.config.bookmarks,
                &self.notes,
                QUICK_ROW_LIMIT,
            )
            .into_iter()
            .map(to_quick_tile)
            .collect()
        } else {
            Vec::new()
        };
        let recent_items: Vec<craftools_ui::launcher::LauncherQuickTile> = if show_recent {
            launcher::quick_row_entries_ordered(
                &self.quick_pins,
                &self.usage,
                launcher::QuickRowOrder::Recent,
                &self.quick_order.recent,
                &self.apps,
                &self.config.bookmarks,
                &self.notes,
                QUICK_ROW_LIMIT,
            )
            .into_iter()
            .map(to_quick_tile)
            .collect()
        } else {
            Vec::new()
        };
        let pinned_notes = self
            .notes
            .iter()
            .filter(|n| n.pinned)
            .map(|n| craftools_ui::launcher::PinnedNoteView {
                id: n.id,
                summary: crate::notes::note_summary(n, 24),
            })
            .collect();
        let mut status_badges: Vec<craftools_ui::launcher::StatusBadge> = Vec::new();
        let mut summary_parts: Vec<String> = Vec::new();
        let memory_bytes = self.memory_bytes();
        let stats_opt = self.status_stats();
        let mut scanning = false;
        let mut scan_progress = 0.0f32;
        if let Some(stats) = stats_opt {
            let mut push_stat = |text: String| {
                summary_parts.push(craftools_core::i18n::translate(&text).into_owned());
            };
            push_stat(compact_entries_label(stats.entries));
            if memory_bytes > 0 {
                push_stat(format!("内存 {}", crate::util::format_mb(memory_bytes)));
            }
            if stats.scanning {
                scanning = true;
                let text = if stats.progress_total > 0 {
                    scan_progress = (stats.progress_scanned as f32
                        / stats.progress_total as f32)
                        .clamp(0.0, 1.0);
                    format!("扫描中 {}/{}", stats.progress_scanned, stats.progress_total)
                } else {
                    "索引中…".to_string()
                };
                status_badges.push(craftools_ui::launcher::StatusBadge {
                    text,
                    tone: craftools_ui::BadgeTone::Warning,
                });
            } else if !stats.ready {
                status_badges.push(craftools_ui::launcher::StatusBadge {
                    text: "加载中…".to_string(),
                    tone: craftools_ui::BadgeTone::Warning,
                });
            } else {
                status_badges.push(craftools_ui::launcher::StatusBadge {
                    text: "索引".to_string(),
                    tone: craftools_ui::BadgeTone::Accent,
                });
            }
        } else {
            status_badges.push(craftools_ui::launcher::StatusBadge {
                text: "索引不可用".to_string(),
                tone: craftools_ui::BadgeTone::Danger,
            });
        }
        if self.recorder.is_some() {
            status_badges.push(craftools_ui::launcher::StatusBadge {
                text: "录屏中".to_string(),
                tone: craftools_ui::BadgeTone::Danger,
            });
        }
        if self.awake.status().is_on() {
            status_badges.push(craftools_ui::launcher::StatusBadge {
                text: awake_badge_text_for(craftools_core::i18n::current(), self.config.awake_minutes),
                tone: craftools_ui::BadgeTone::Warning,
            });
        }
        let status = self.status_msg.as_ref().and_then(|m| {
            (m.at.elapsed() < Duration::from_millis(5400)).then(|| craftools_ui::launcher::StatusLine {
                text: m.text.clone(),
                ok: m.ok,
            })
        });
        let note_editor = self.note_inline_editor.as_ref().map(|ed| {
            let pinned = self
                .notes
                .iter()
                .find(|n| n.id == ed.id)
                .map(|n| n.pinned)
                .unwrap_or(false);
            craftools_ui::launcher::NoteEditorView {
                id: ed.id,
                text: ed.text.clone(),
                description: ed.description.clone(),
                pinned,
            }
        });
        let model = craftools_ui::LauncherModel {
            version: env!("CARGO_PKG_VERSION").to_string(),
            query: self.query.clone(),
            category,
            items,
            frequent_items,
            recent_items,
            selected: self.selected.min(self.items.len().saturating_sub(1)),
            focus_search_nonce: self.launcher_focus_nonce,
            last_search_us: self.last_search_us,
            engine_error: self.engine_error.clone(),
            notes_listing: self.category == Category::Notes && self.query.trim().is_empty(),
            pinned_notes,
            recording: self.recorder.is_some(),
            awake: self.awake.status().is_on(),
            status_badges,
            status_summary: summary_parts.join(" · "),
            clock: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| crate::util::format_unix_time(d.as_secs() as u32))
                .unwrap_or_default(),
            scanning,
            scan_progress,
            status,
            note_editor,
        };
        bridge.set_model(model);
    }

    pub(crate) fn handle_launcher_command(
        &mut self,
        cmd: craftools_ui::LauncherCommand,
    ) {
        use craftools_ui::{LauncherCommand as Cmd, QuickAction, RowAction as Act, TopAction};
        self.launcher_dirty = true;
        match cmd {
            Cmd::QueryChanged(q) => {
                self.query = q;
                self.run_search();
            }
            Cmd::CategorySelected(cat) => {
                let cat = match cat {
                    craftools_ui::LauncherCategory::All => Category::All,
                    craftools_ui::LauncherCategory::Files => Category::Files,
                    craftools_ui::LauncherCategory::Apps => Category::Apps,
                    craftools_ui::LauncherCategory::Commands => Category::Commands,
                    craftools_ui::LauncherCategory::Bookmarks => Category::Bookmarks,
                    craftools_ui::LauncherCategory::Notes => Category::Notes,
                };
                self.set_category(cat);
            }
            Cmd::FillQuery(q) => {
                self.query = q;
                self.run_search();
            }
            Cmd::SelectItem(idx) => {
                if !self.items.is_empty() {
                    self.selected = idx.min(self.items.len() - 1);
                    self.list_mode = true;
                }
            }
            Cmd::ActivateQuick { key } => self.activate_quick(&key),
            Cmd::ActivateItem(idx) => {
                if idx < self.items.len() {
                    self.selected = idx;
                    self.execute_item(idx);
                }
            }
            Cmd::RevealItem(idx) => {
                if idx < self.items.len() {
                    self.selected = idx;
                    self.reveal_item(idx);
                }
            }
            Cmd::RowAction { index, action } => {
                if index >= self.items.len() {
                    return;
                }
                self.selected = index;
                let Some(item) = self.items.get(index).cloned() else {
                    return;
                };
                match action {
                    Act::Open => self.execute_item(index),
                    Act::Reveal => self.reveal_item(index),
                    Act::Copy => {
                        if let Some(text) = item.clipboard_text.clone() {
                            let what = if item.kind == launcher::ItemKind::Note {
                                "已复制笔记"
                            } else {
                                "已复制计算结果"
                            };
                            self.copy_text_value(&text, what);
                        } else if let Some(NoteAction::Copy(id)) = item.note_action {
                            if let Some(text) = self
                                .notes
                                .iter()
                                .find(|n| n.id == id)
                                .map(|n| n.text.clone())
                            {
                                self.copy_text_value(&text, "已复制笔记");
                            }
                        } else if item.kind == launcher::ItemKind::File {
                            self.copy_path(&item.path);
                        }
                    }
                    Act::Pin => {
                        if let Some(NoteAction::Copy(id)) = item.note_action {
                            self.toggle_note_pin(id);
                        }
                    }
                    Act::Edit => {
                        if let Some(NoteAction::Copy(id)) = item.note_action {
                            self.open_note_editor(id);
                        } else {
                            self.edit_script_item(&item);
                        }
                    }
                    Act::Delete => {
                        if let Some(NoteAction::Copy(id)) = item.note_action {
                            self.delete_quick_note(id);
                        }
                    }
                    Act::ToggleQuickPin => {
                        let is_pinned = launcher::pinned_snapshot(&item)
                            .is_some_and(|p| self.quick_pins.is_pinned(&p.key));
                        self.set_item_pinned(&item, !is_pinned);
                    }
                    Act::RunAsAdmin => self.run_as_admin_item(&item),
                    Act::OpenTerminal => self.open_terminal_for_item(&item),
                    Act::Uninstall => self.uninstall_app_item(&item),
                }
            }
            Cmd::ToggleQuickPin { key } => self.toggle_quick_pin_by_key(&key),
            Cmd::ReorderQuick { row, key, to } => self.reorder_quick_row(row, &key, to),
            Cmd::CopySelectedPath => {
                if let Some(item) = self.items.get(self.selected).cloned() {
                    if item.kind == launcher::ItemKind::File {
                        self.copy_path(&item.path);
                    }
                }
            }
            Cmd::TogglePreview => {
                self.preview_open = !self.preview_open;
            }
            Cmd::SaveQueryAsNote => self.save_query_as_note(),
            Cmd::SaveQueryAsPinnedNote => self.save_query_as_pinned_note(),
            Cmd::ClearQuery => {
                self.query.clear();
                self.run_search();
            }
            Cmd::UnpinNote(id) => {
                self.toggle_note_pin(id);
            }
            Cmd::QuickAction(action) => match action {
                QuickAction::Screenshot => self.handle_event(AppEvent::Screenshot),
                QuickAction::Pin => self.handle_event(AppEvent::PinClipboard),
                QuickAction::Record => self.handle_event(AppEvent::ToggleRecord),
                QuickAction::Awake => self.handle_event(AppEvent::ToggleAwake),
                QuickAction::Settings => {
                    self.open_settings();
                    self.show_window();
                }
            },
            Cmd::TopAction(action) => match action {
                TopAction::Close => self.hide_window(),
                TopAction::Settings => {
                    self.open_settings();
                    self.show_window();
                }
                TopAction::Theme => self.toggle_theme(),
                TopAction::Record => self.handle_event(AppEvent::ToggleRecord),
                TopAction::Pin => self.handle_event(AppEvent::PinClipboard),
                TopAction::Screenshot => self.handle_event(AppEvent::Screenshot),
                TopAction::Awake => self.handle_event(AppEvent::ToggleAwake),
            },
            Cmd::RequestHide => {
                if self.view == View::Launcher && self.window_visible {
                    if winutil::preview_window_is_foreground() {
                        // 点击独立预览窗口导致的瞬时失焦不应收起启动器。
                        winutil::focus_main_window();
                    } else {
                        self.hide_window();
                    }
                }
            }
            Cmd::NoteEditorText(text) => {
                if let Some(ed) = &mut self.note_inline_editor {
                    ed.text = text;
                }
            }
            Cmd::NoteEditorDescription(desc) => {
                if let Some(ed) = &mut self.note_inline_editor {
                    ed.description = desc;
                }
            }
            Cmd::NoteEditorSave => {
                let _ = self.commit_inline_note_editor();
                self.sync_launcher_model();
                self.launcher_dirty = false;
            }
            Cmd::NoteEditorCancel => {
                self.cancel_note_editor();
                self.sync_launcher_model();
                self.launcher_dirty = false;
            }
        }
    }

    /// 启动时恢复上次保持唤醒状态：升级/重装会重启进程，若配置记录着开启意图，
    /// 按保存的模式与时长重新生效；定时模式仍按系统空闲时间重新计时。
    fn restore_awake(&mut self) {
        let configured = AwakeMode::from_label(&self.config.awake_mode);
        if let Some((mode, minutes)) = restore_awake_plan(
            self.config.awake_enabled,
            configured,
            self.config.awake_minutes,
        ) {
            self.settings.awake_mode = mode;
            self.settings.awake_minutes = minutes;
            self.awake.set(mode, minutes);
            self.awake_active.store(true, Ordering::Relaxed);
            craftools_core::log_info!(
                "已恢复保持唤醒：{}（{}）",
                mode.label(),
                awake_duration_label(minutes)
            );
        } else if self.config.awake_enabled {
            // 配置为开启但模式无法识别（如 off），丢弃无效意图。
            self.config.awake_enabled = false;
            let _ = self.persist_config();
        }
        self.sync_awake_tray_state();
    }

    /// 启动时对账开机自启：只回读系统真实状态并回填配置，不擅自写回。
    /// MSIX 版的系统启动任务同样归用户在 Windows「启动应用」里管理；若这里按配置
    /// 反向覆盖系统状态，用户在任务管理器里重新启用后下次启动又会被关掉。
    /// 设置页开关仍通过 [`craftools_core::autostart::sync`] 写入并回填真实结果。
    fn reconcile_autostart(&mut self) {
        let actual = craftools_core::autostart::enabled();
        if actual != self.config.start_with_windows {
            self.config.start_with_windows = actual;
            let _ = self.persist_config();
        }
    }

    pub(crate) fn set_tray_control(&mut self, control: TrayControl) {
        self.tray_control = Some(control);
    }

    fn notify_tray(&self, title: &str, text: &str) {
        self.notify_tray_reveal(title, text, None);
    }

    /// 系统托盘气泡；携带路径时点击气泡会在资源管理器中定位该文件。
    pub(crate) fn notify_tray_reveal(&self, title: &str, text: &str, reveal: Option<&std::path::Path>) {
        // 关闭通知模式：任何后台操作都不再弹出系统托盘通知/气泡。
        if !self.config.notifications_enabled {
            return;
        }
        if let Some(control) = &self.tray_control {
            match reveal {
                Some(path) => control.notify_saved(title, text, path),
                None => control.notify(title, text),
            }
        }
    }

    /// 更新一个全局热键并持久化、通知托盘线程热重载。空字符串表示清除绑定。
    pub(crate) fn set_hotkey(&mut self, action: &'static str, binding: String) -> bool {
        if binding.trim().is_empty() && !HotkeyConfig::can_clear(action) {
            self.set_status("找鼠标不能取消快捷键，可在快捷键页关闭功能", false);
            return false;
        }
        let normalized = if binding.trim().is_empty() {
            String::new()
        } else {
            match HotkeyConfig::normalize(&binding) {
                Some(v) => v,
                None => {
                    self.set_status(format!("无效的快捷键: {binding}"), false);
                    return false;
                }
            }
        };
        if !self.config.hotkeys.set_binding(action, normalized.clone()) {
            return false;
        }
        if !self.persist_config() {
            return false;
        }
        if let Some(control) = &self.tray_control {
            control.reload_hotkeys(self.config.hotkeys.clone(), self.config.find_mouse_enabled);
        }
        if normalized.is_empty() {
            self.set_status("已清除快捷键绑定", true);
        } else {
            let shown = craftools_core::hotkeys::display_binding(&normalized);
            self.set_status(format!("快捷键已更新：{shown}"), true);
        }
        true
    }

    /// 把当前保持唤醒策略同步到托盘菜单共享状态。所有唤醒变更入口都会立即调用，
    /// 不依赖下一帧渲染或工作线程回调，避免隐藏窗口/同帧内托盘菜单仍显示旧状态。
    pub(crate) fn sync_awake_tray_state(&self) {
        let status = self.awake.status();
        let mut state = self.awake_state.lock().unwrap_or_else(|p| p.into_inner());
        state.on = status.is_on();
        state.mode_label = match AwakeMode::from_label(&self.config.awake_mode) {
            AwakeMode::Off => "保持唤醒",
            AwakeMode::System => "仅系统唤醒",
            AwakeMode::SystemAndDisplay => "系统与屏幕唤醒",
        }
        .to_string();
        state.minutes = self.config.awake_minutes;
        state.options = self
            .config
            .awake_options
            .iter()
            .filter(|o| o.enabled && o.minutes > 0)
            .map(|o| o.minutes)
            .collect();
        state.menu_items = self.config.tray_menu_items.clone();
        state.drop_enabled = self.config.drop_enabled;
    }

    /// 从托盘二级菜单设置保持唤醒时长（`None`=关闭，`Some(0)`=永久）。
    /// 选择具体时长时若当前配置处于关闭模式（例如设置页点过「关闭」），
    /// 必须回退到设置页选定的模式或默认的「系统与屏幕唤醒」，否则会以 `Off`
    /// 调用 `awake.set` 导致只记住时长却未真正开启、托盘勾选与状态也不更新。
    pub(crate) fn set_awake_duration(&mut self, minutes: Option<u32>) {
        match minutes {
            None => {
                // 关闭只停止 SetThreadExecutionState 的临时阻止，系统电源行为随之恢复；
                // 记住上次选择的时长，下次开启时可一键恢复（单次修改语义）。
                self.awake.set(AwakeMode::Off, None);
                self.awake_active.store(false, Ordering::Relaxed);
                self.config.awake_enabled = false;
                self.set_status("已关闭保持唤醒", true);
            }
            Some(m) => {
                let mode = resolve_awake_start_mode(
                    AwakeMode::from_label(&self.config.awake_mode),
                    self.settings.awake_mode,
                );
                let duration = if m == 0 { None } else { Some(m) };
                self.awake.set(mode, duration);
                self.awake_active.store(true, Ordering::Relaxed);
                self.config.awake_mode = mode.as_str().to_string();
                self.config.awake_minutes = duration;
                self.config.awake_enabled = true;
                self.settings.awake_mode = mode;
                self.settings.awake_minutes = duration;
                let text = format!(
                    "保持唤醒已开启：{}（{}）",
                    craftools_core::i18n::translate(mode.label()),
                    craftools_core::i18n::translate(&awake_duration_label(duration))
                );
                if !self.window_visible {
                    self.notify_tray("保持唤醒", &text);
                }
                self.set_status(text, true);
            }
        }
        if minutes.is_none() && !self.window_visible {
            self.notify_tray("保持唤醒", "已关闭保持唤醒");
        }
        self.sync_awake_tray_state();
        let _ = self.persist_config();
    }

    /// 只应用视觉结果（主题同步槽），不写配置、不改偏好。
    fn apply_theme_visual(&mut self, mode: ThemeMode) {
        self.theme = mode;
        self.glass_supported = winutil::backdrop_supported();
        self.theme_sync.set_with_accent(
            ui_theme_mode(mode),
            self.glass_supported,
            self.glass_supported,
            self.system_accent,
        );
        self.theme_sync
            .set_glass_tuning(self.config.background_opacity, self.config.background_blur);
        self.launcher_dirty = true;
        self.settings_dirty = true;
    }

    /// 切换主题偏好并立即生效；`persist` 为 false 用于系统主题变化触发的自动跟随，
    /// 此时保留配置中的 `system` 不变，也不覆盖状态栏提示。
    pub(crate) fn set_theme_preference(&mut self, pref: ThemePreference, persist: bool) {
        self.theme_pref = pref;
        let mode = pref.resolve(self.system_light);
        self.apply_theme_visual(mode);
        if persist {
            self.config.theme = pref.as_str().to_string();
            let _ = self.persist_config();
            let label = craftools_core::i18n::translate(mode.label());
            let text = match pref {
                ThemePreference::System => {
                    format!("已跟随系统主题（当前{label}）")
                }
                _ => format!("已切换为{label}主题"),
            };
            self.set_status(text, true);
        }
        self.run_search();
    }

    /// 顶栏/托盘/热键切换主题：以当前解析后的主题为准切到相反的固定主题，
    /// 避免跟随系统模式下点击后立即又被系统主题“拉回去”。
    pub(crate) fn toggle_theme(&mut self) {
        let pref = match self.theme.toggle() {
            ThemeMode::Dark => ThemePreference::Dark,
            ThemeMode::Light => ThemePreference::Light,
        };
        self.set_theme_preference(pref, true);
    }

    /// 接收系统主题与强调色变化通知：深浅色仅在偏好为“跟随系统”时切换实际模式；
    /// 界面强调色固定为 Ember 品牌色，系统强调色变化只影响托盘菜单等系统元素。
    pub(crate) fn apply_system_theme(&mut self, system_light: bool, system_accent: Option<[u8; 3]>) {
        let light_changed = self.system_light != system_light;
        let accent_changed = self.system_accent != system_accent;
        if !light_changed && !accent_changed {
            return;
        }
        self.system_light = system_light;
        self.system_accent = system_accent;
        let resolved = self.theme_pref.resolve(self.system_light);
        let mode_changed = resolved != self.theme;
        if mode_changed {
            self.apply_theme_visual(resolved);
            self.run_search();
            self.set_status(
                format!(
                    "已跟随系统主题切换为{}主题",
                    craftools_core::i18n::translate(resolved.label())
                ),
                true,
            );
        } else if accent_changed {
            // 界面配色不跟随系统强调色，仅刷新托盘菜单配色与窗口重绘。
            self.apply_theme_visual(resolved);
        }
    }

    /// 打开识别结果窗口（文字识别的“大爆炸”文本域 / 二维码内容）。
    ///
    /// 原生窗口在独立线程运行；若已有旧窗口先关闭再打开新窗口，保证同一时间只有一个结果窗口。
    fn open_recognize_window(
        &mut self,
        kind: RecognizeKind,
        engine: Option<String>,
        text: String,
    ) {
        if let Some(mut old) = self.recognize_window.take() {
            old.close();
        }
        let config = craftools_ui::recognize::RecognizeConfig {
            kind,
            engine,
            text,
            palette: self.theme_sync.snapshot().palette(),
            backdrop: self.glass_supported,
            theme_sync: Some(Arc::clone(&self.theme_sync)),
        };
        self.recognize_window = Some(RecognizeWindowHandle::spawn(config));
    }
    pub(crate) fn set_status(&mut self, text: impl Into<String>, ok: bool) {
        let text = text.into();
        if ok {
            craftools_core::log_info!("{text}");
        } else {
            craftools_core::log_warn!("{text}");
        }
        self.status_msg = Some(StatusMsg {
            text,
            ok,
            at: Instant::now(),
        });
        self.launcher_dirty = true;
    }

    pub(crate) fn persist_config(&mut self) -> bool {
        match self.config.save() {
            Ok(()) => true,
            Err(e) => {
                self.set_status(format!("保存配置失败: {e:#}"), false);
                false
            }
        }
    }

    /// 当前进程专用工作集（字节，与任务管理器内存列一致），缓存 1 秒避免每帧查询。
    /// 状态栏使用的索引统计：正常运行取引擎实时值；离屏出图没有引擎时使用预置的示例统计。
    pub(crate) fn status_stats(&self) -> Option<craftools_index::IndexStats> {
        if let Some(engine) = &self.engine {
            return Some(engine.stats());
        }
        if self.engine_error.is_none() {
            if let Some((_, stats)) = &self.stats_cache {
                return Some(stats.clone());
            }
        }
        None
    }

    pub(crate) fn memory_bytes(&mut self) -> u64 {
        if let Some((at, bytes)) = self.memory_cache {
            if at.elapsed() < Duration::from_secs(1) {
                return bytes;
            }
        }
        let bytes = winutil::process_private_working_set_bytes();
        self.memory_cache = Some((Instant::now(), bytes));
        bytes
    }

    pub(crate) fn sync_settings_buffers(&mut self) {
        self.settings_text_nonce = self.settings_text_nonce.wrapping_add(1);
        self.settings.extra_exclusions = self.config.extra_exclusions.join("\n");
        self.settings.whitelist = self.config.whitelist.join("\n");
        self.settings.screenshot_dir = self.config.screenshot_dir().display().to_string();
        self.settings.recording_dir = self.config.recording_dir().display().to_string();
        self.settings.fps = self.config.record_fps.clamp(15, 60);
        // 配置为 off 时（例如在设置页点过关闭）设置页仍需选回一个可开启的默认模式，
        // 避免「开始保持唤醒」或托盘选择时长以 Off 模式启动。
        self.settings.awake_mode = match AwakeMode::from_label(&self.config.awake_mode) {
            AwakeMode::Off => AwakeMode::SystemAndDisplay,
            mode => mode,
        };
        self.settings.awake_minutes = self.config.awake_minutes.filter(|m| *m > 0);
        self.settings.bookmarks = self
            .config
            .bookmarks
            .iter()
            .map(|b| (b.name.clone(), b.url.clone()))
            .collect();
    }

    pub(crate) fn open_settings(&mut self) {
        self.note_inline_editor = None;
        // 预览是启动器的独立窗口，进入设置页时收起，避免切回时意外重新弹出。
        self.preview_open = false;
        self.preview.clear();
        // 原生启动器隐藏，启动器剩余状态同步给隐藏快照，避免切回时闪现旧界面。
        if let Some(handle) = &self.launcher_window {
            handle.bridge.request_hide();
        }
        self.view = View::Settings;
        self.sync_settings_buffers();
        self.launcher_dirty = true;
        self.settings_dirty = true;
    }

    pub(crate) fn start_in_settings(&mut self) {
        self.open_settings();
        self.show_window();
    }

    /// 从设置页返回启动器：隐藏设置窗口并重新显示原生启动器。
    pub(crate) fn go_launcher(&mut self) {
        if let Some(handle) = &self.settings_window {
            handle.bridge.request_hide();
        }
        if let Some(m) = self.record_manager.as_mut() {
            m.playing = false;
        }
        self.view = View::Launcher;
        self.focus_search = true;
        self.list_mode = false;
        self.window_visible = true;
        // 等下一帧实际观测到前台窗口后再允许失焦自动隐藏，避免窗口尚未完成置前时误收起。
        self.window_focused = false;
        self.sync_launcher_model();
        self.launcher_dirty = false;
        if let Some(handle) = &self.launcher_window {
            handle.bridge.request_show(true);
        }
    }

    /// 重新唤起启动器：清空上一次查询/结果并聚焦输入框，避免新输入追加在旧查询后。
    pub(crate) fn show_launcher_fresh(&mut self) {
        self.view = View::Launcher;
        self.clear_last_search();
        self.focus_search = true;
        self.list_mode = false;
        self.show_window();
    }

    pub(crate) fn hide_window(&mut self) {
        if self.closing || !self.window_visible {
            return;
        }
        self.window_visible = false;
        self.window_focused = false;
        self.note_inline_editor = None;
        // 独立预览窗口随启动器一起隐藏；即使保留上次搜索结果也不应留下孤立预览窗。
        self.preview_open = false;
        self.preview.clear();
        self.preview_window_visible = false;
        self.preview_model_key = None;
        self.preview_item_path = None;
        self.preview_model_rev = 0;
        if let Some(handle) = &self.preview_window {
            handle.bridge.request_hide();
        }
        if !self.config.keep_last_results {
            self.clear_last_search();
        }
        match self.view {
            View::Launcher => {
                if let Some(handle) = &self.launcher_window {
                    handle.bridge.request_hide();
                }
            }
            View::Settings => {
                if let Some(handle) = &self.settings_window {
                    handle.bridge.request_hide();
                }
                if let Some(m) = self.record_manager.as_mut() {
                    m.playing = false;
                }
            }
        }
        self.launcher_dirty = true;
    }

    pub(crate) fn clear_last_search(&mut self) {
        self.note_inline_editor = None;
        if self.query.is_empty() && self.items.is_empty() {
            return;
        }
        self.query.clear();
        self.items.clear();
        self.selected = 0;
        self.list_mode = false;
        self.last_search_us = 0;
        self.preview.clear();
        self.preview_open = false;
        // 「笔记」分类在空查询下也展示全部笔记；清空搜索后需要立即恢复列表。
        if self.category == Category::Notes {
            self.run_search();
        }
    }

    pub(crate) fn show_window(&mut self) {
        self.window_visible = true;
        // 新视图刚显示、尚未获得前台焦点时不触发失焦自动隐藏。
        self.window_focused = false;
        match self.view {
            View::Launcher => {
                self.sync_launcher_model();
                self.launcher_dirty = false;
                if let Some(handle) = &self.settings_window {
                    handle.bridge.request_hide();
                }
                if let Some(handle) = &self.launcher_window {
                    handle.bridge.request_show(true);
                }
            }
            View::Settings => {
                if let Some(handle) = &self.launcher_window {
                    handle.bridge.request_hide();
                }
                self.sync_settings_model();
                self.settings_dirty = false;
                self.last_settings_sync = Instant::now();
                self.last_video_tick = Instant::now();
                if let Some(handle) = &self.settings_window {
                    handle.bridge.request_show(true);
                }
            }
        }
    }

    pub(crate) fn run_search(&mut self) {
        // 新的搜索/分类切换会关闭内嵌笔记编辑器，回到结果列表。
        self.note_inline_editor = None;
        self.launcher_dirty = true;
        let q = self.query.trim().to_string();
        self.selected = 0;
        self.list_mode = false;
        self.scroll_to_selected = true;
        if q.is_empty() && self.category != Category::Notes {
            self.items.clear();
            self.last_search_us = 0;
            self.preview.clear();
            return;
        }
        let t0 = Instant::now();
        self.items = launcher::query_items(
            &q,
            self.category,
            self.engine.as_deref(),
            &self.apps,
            &self.config.bookmarks,
            &self.notes,
            200,
            Some(&self.usage),
        );
        self.last_search_us = t0.elapsed().as_micros() as u64;
        self.preview.clear();
    }

    pub(crate) fn set_category(&mut self, cat: Category) {
        if self.category != cat {
            self.category = cat;
            self.run_search();
        }
        self.launcher_dirty = true;
    }

    pub(crate) fn rebuild_index(&mut self) {
        if !self.persist_config() {
            return;
        }
        self.stats_cache = None;
        match build_engine(&self.config) {
            Ok(new_engine) => {
                if let Some(old) = self.engine.replace(Arc::clone(&new_engine)) {
                    old.shutdown_fast();
                }
                self.engine_error = None;
                match new_engine.rebuild() {
                    Ok(()) => self.set_status("已开始重建索引（后台进行）", true),
                    Err(e) => self.set_status(format!("重建索引失败: {e:#}"), false),
                }
                spawn_load_apps(self.emitter.clone());
                self.items.clear();
                self.selected = 0;
                self.preview.clear();
                if !self.query.trim().is_empty() {
                    self.run_search();
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.engine = None;
                self.engine_error = Some(msg.clone());
                self.set_status(format!("索引引擎初始化失败: {msg}"), false);
            }
        }
    }

    fn open_path(&mut self, path: &std::path::Path) {
        match winutil::shell_open(path) {
            Ok(()) => {
                self.set_status(format!("已打开: {}", path.display()), true);
                self.hide_window();
            }
            Err(e) => self.set_status(format!("打开失败: {e:#}"), false),
        }
    }

    fn reveal_path(&mut self, path: &std::path::Path) {
        match winutil::reveal_in_explorer(path) {
            Ok(()) => {
                self.set_status(format!("已定位: {}", path.display()), true);
                self.hide_window();
            }
            Err(e) => self.set_status(format!("定位失败: {e:#}"), false),
        }
    }

    pub(crate) fn copy_path(&mut self, path: &std::path::Path) {
        let p = path.display().to_string();
        match winutil::copy_text_to_clipboard(&p) {
            Ok(()) => self.set_status(format!("已复制路径: {p}"), true),
            Err(e) => self.set_status(format!("复制路径失败: {e:#}"), false),
        }
    }

    pub(crate) fn execute_item(&mut self, idx: usize) {
        let Some(item) = self.items.get(idx).cloned() else {
            return;
        };
        self.execute_launcher_item(item);
    }

    /// 打开/执行一个已解析的启动器条目，并先计入常用命中。
    fn execute_launcher_item(&mut self, item: LauncherItem) {
        self.record_usage(&item);
        if let Some(cmd) = item.command {
            self.execute_command(cmd);
            return;
        }
        if let Some(action) = item.note_action.clone() {
            match action {
                NoteAction::Create(text) => {
                    self.create_quick_note(&text);
                }
                NoteAction::Copy(_) => {
                    if let Some(text) = item.clipboard_text.clone() {
                        if self.copy_text_value(&text, "已复制笔记") {
                            self.hide_window();
                        }
                    }
                }
            }
            return;
        }
        if let Some(text) = item.clipboard_text.clone() {
            if self.copy_text_value(&text, "已复制计算结果") {
                self.hide_window();
            }
            return;
        }
        if item.kind == launcher::ItemKind::App {
            if let Some(aumid) = launcher::aumid_from_path(&item.path) {
                match winutil::activate_aumid(aumid) {
                    Ok(()) => {
                        self.set_status(format!("已启动应用: {}", item.name), true);
                        self.hide_window();
                    }
                    Err(e) => self.set_status(format!("启动应用失败: {e:#}"), false),
                }
                return;
            }
        }
        self.open_path(&item.path);
    }

    /// 点击主界面「常用 / 最近」快捷格子：按 key 解析回当前条目（固定项优先走固定快照）并执行。
    fn activate_quick(&mut self, key: &str) {
        let Some(item) = launcher::resolve_quick_key(
            key,
            &self.quick_pins,
            &self.usage,
            &self.apps,
            &self.config.bookmarks,
            &self.notes,
        ) else {
            return;
        };
        self.execute_launcher_item(item);
    }

    /// 写盘 `quick_pins.json`；失败只记 WARN 并返回 false，由调用方决定是否保留内存状态。
    fn persist_quick_pins(&mut self) -> bool {
        match crate::quick_pins::save_quick_pins(&self.quick_pins) {
            Ok(()) => true,
            Err(e) => {
                craftools_core::logging::write("WARN", &format!("quick pins save failed: {e:#}"));
                self.set_status(format!("保存常用固定项失败: {e:#}"), false);
                false
            }
        }
    }

    /// 固定 / 取消固定一个条目到首页「常用」行。固定项已经存在或达到上限时给出提示。
    fn set_item_pinned(&mut self, item: &LauncherItem, pin: bool) {
        let Some(snapshot) = launcher::pinned_snapshot(item) else {
            return;
        };
        let name = if snapshot.name.is_empty() {
            snapshot.key.clone()
        } else {
            snapshot.name.clone()
        };
        let key = snapshot.key.clone();
        if pin {
            if self.quick_pins.is_pinned(&key) {
                return;
            }
            if self.quick_pins.pin(snapshot) {
                self.persist_quick_pins();
                self.set_status(format!("已固定到常用: {name}"), true);
            } else {
                self.set_status("常用固定项已达上限", false);
            }
        } else if self.quick_pins.unpin(&key) {
            self.persist_quick_pins();
            self.set_status(format!("已取消固定: {name}"), true);
        }
    }

    /// 右键快捷格子切换固定状态：已固定则取消，未固定则从当前条目快照固定。
    fn toggle_quick_pin_by_key(&mut self, key: &str) {
        if self.quick_pins.is_pinned(key) {
            let name = self
                .quick_pins
                .get(key)
                .map(|p| p.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| key.to_string());
            if self.quick_pins.unpin(key) {
                self.persist_quick_pins();
                self.set_status(format!("已取消固定: {name}"), true);
            }
            return;
        }
        let item = launcher::resolve_quick_key(
            key,
            &self.quick_pins,
            &self.usage,
            &self.apps,
            &self.config.bookmarks,
            &self.notes,
        );
        if let Some(item) = item {
            self.set_item_pinned(&item, true);
        }
    }

    /// 快捷行拖拽重排：把 `key` 移动到当前行完整 key 序列的最终下标 `to`。
    /// 两行都写回 `quick_order.json` 的完整有效 key 序列（而非只存可见前缀），
    /// 这样之后新产生的使用记录/新固定项能按「新条目」规则插入，不会把旧条目误当新条目；
    /// 「常用」行同步固定项相对顺序，未固定补齐项只改顺序、不隐式固定。
    fn reorder_quick_row(
        &mut self,
        row: craftools_ui::launcher::QuickRow,
        key: &str,
        to: usize,
    ) {
        use craftools_ui::launcher::QuickRow;
        let order = match row {
            QuickRow::Frequent => launcher::QuickRowOrder::Frequent,
            QuickRow::Recent => launcher::QuickRowOrder::Recent,
        };
        let custom = match row {
            QuickRow::Frequent => &self.quick_order.frequent,
            QuickRow::Recent => &self.quick_order.recent,
        };
        let entries = launcher::quick_row_entries_ordered(
            &self.quick_pins,
            &self.usage,
            order,
            custom,
            &self.apps,
            &self.config.bookmarks,
            &self.notes,
            usize::MAX,
        );
        let mut keys: Vec<String> = entries.into_iter().map(|e| e.key).collect();
        if !crate::quick_order::move_key_to_index(&mut keys, key, to) {
            return;
        }
        match row {
            QuickRow::Frequent => {
                self.quick_order.frequent = keys.clone();
                if self.quick_pins.sync_order_by_keys(&keys) {
                    self.persist_quick_pins();
                }
            }
            QuickRow::Recent => {
                self.quick_order.recent = keys;
            }
        }
        self.persist_quick_order();
    }

    /// 写盘 `quick_order.json`；失败只记 WARN 并保留内存顺序，由后续拖拽或下次启动重试。
    fn persist_quick_order(&mut self) -> bool {
        match crate::quick_order::save_quick_order(&self.quick_order) {
            Ok(()) => true,
            Err(e) => {
                craftools_core::logging::write(
                    "WARN",
                    &format!("quick order save failed: {e:#}"),
                );
                self.set_status(format!("保存快捷行顺序失败: {e:#}"), false);
                false
            }
        }
    }

    /// 记录一次常用命中并写盘；写盘失败只记 WARN，不打断打开动作。
    fn record_usage(&mut self, item: &LauncherItem) {
        let Some(key) = item.usage_key() else {
            return;
        };
        let snapshot = launcher::usage_snapshot(item);
        self.usage
            .record_with(&key, craftools_core::paths::now_unix(), Some(&snapshot));
        if let Err(e) = usage::save_usage(&self.usage) {
            craftools_core::logging::write("WARN", &format!("usage save failed: {e}"));
        }
    }

    /// 复制文本到剪贴板并反馈；成功返回 true。
    pub(crate) fn copy_text_value(&mut self, text: &str, what: &str) -> bool {
        match winutil::copy_text_to_clipboard(text) {
            Ok(()) => {
                let what = craftools_core::i18n::translate(what);
                self.set_status(format!("{what}: {text}"), true);
                true
            }
            Err(e) => {
                self.set_status(format!("复制失败: {e:#}"), false);
                false
            }
        }
    }

    /// 新建快捷笔记并写入应用数据 notes.json（新笔记默认置顶）。
    pub(crate) fn create_quick_note(&mut self, text: &str) -> bool {
        self.create_quick_note_with(text, true, true)
    }

    /// 新建笔记并写盘；`pinned` 为置顶，`clear_query` 控制保存后是否清空搜索框。
    pub(crate) fn create_quick_note_with(
        &mut self,
        text: &str,
        pinned: bool,
        clear_query: bool,
    ) -> bool {
        let id = if pinned {
            notes::add_note(&mut self.notes, text)
        } else {
            notes::add_note_with_pin(&mut self.notes, text, false)
        };
        let Some(id) = id else {
            self.set_status("笔记内容为空", false);
            return false;
        };
        match notes::save_notes(&self.notes) {
            Ok(()) => {
                if clear_query {
                    self.query.clear();
                }
                self.run_search();
                let verb = craftools_core::i18n::translate(if pinned { "已置顶为笔记" } else { "已保存为笔记" });
                self.set_status(format!("{verb}: {}", text.trim()), true);
                true
            }
            Err(e) => {
                notes::delete_note(&mut self.notes, id);
                self.set_status(format!("保存笔记失败: {e:#}"), false);
                false
            }
        }
    }

    /// 搜索框「+笔记」：把当前输入（去掉 `note:` 前缀）保存为新笔记（默认置顶），保留搜索内容。
    pub(crate) fn save_query_as_note(&mut self) {
        let raw = self.query.trim().to_string();
        let text = raw
            .strip_prefix("note:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(raw.as_str())
            .to_string();
        if text.is_empty() {
            return;
        }
        if self.notes.iter().any(|n| n.text == text) {
            self.set_status("该笔记已存在", true);
            return;
        }
        self.create_quick_note_with(&text, true, false);
    }

    /// 搜索框快捷保存：把当前输入（去掉 `note:` 前缀）保存为置顶笔记，不清空搜索。
    pub(crate) fn save_query_as_pinned_note(&mut self) {
        let raw = self.query.trim().to_string();
        let text = raw
            .strip_prefix("note:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(raw.as_str())
            .to_string();
        if text.is_empty() {
            return;
        }
        if self.notes.iter().any(|n| n.pinned && n.text == text) {
            self.set_status("该置顶笔记已存在", true);
            return;
        }
        self.create_quick_note_with(&text, true, false);
    }

    /// 切换笔记置顶状态并写盘，刷新当前结果使置顶项立即置顶显示。
    pub(crate) fn toggle_note_pin(&mut self, id: u64) -> bool {
        let Some(pinned) = notes::toggle_note_pin(&mut self.notes, id) else {
            return false;
        };
        match notes::save_notes(&self.notes) {
            Ok(()) => {
                if !self.query.trim().is_empty() || self.category == Category::Notes {
                    self.run_search();
                }
                self.set_status(if pinned { "已置顶笔记" } else { "已解除固定" }, true);
                true
            }
            Err(e) => {
                // 写盘失败时恢复内存状态，避免与缓存文件不一致。
                notes::toggle_note_pin(&mut self.notes, id);
                self.set_status(format!("保存笔记失败: {e:#}"), false);
                false
            }
        }
    }

    /// 在搜索结果面板内直接打开指定笔记的内嵌编辑器（不再跳转设置页）。
    pub(crate) fn open_note_editor(&mut self, id: u64) {
        let Some(note) = self.notes.iter().find(|n| n.id == id) else {
            return;
        };
        self.note_inline_editor = Some(NoteInlineEditor {
            id,
            text: note.text.clone(),
            description: note.description.clone(),
        });
        self.view = View::Launcher;
        self.focus_search = false;
        self.list_mode = false;
        self.preview_open = false;
    }

    /// 提交搜索面板内嵌的笔记编辑；正文为空或写盘失败时保留编辑器与输入内容。
    pub(crate) fn commit_inline_note_editor(&mut self) -> bool {
        let Some(editor) = self.note_inline_editor.take() else {
            return false;
        };
        if editor.text.trim().is_empty() {
            self.note_inline_editor = Some(editor);
            self.set_status("笔记内容不能为空", false);
            return false;
        }
        if self.update_note(editor.id, &editor.text, &editor.description) {
            self.focus_search = true;
            self.list_mode = false;
            true
        } else {
            self.note_inline_editor = Some(editor);
            false
        }
    }

    /// 取消内嵌笔记编辑并回到搜索结果输入状态。
    pub(crate) fn cancel_note_editor(&mut self) {
        self.note_inline_editor = None;
        self.focus_search = true;
        self.list_mode = false;
    }

    /// 更新指定笔记的正文与详细描述并写盘；失败时恢复旧内容，保持内存与缓存一致。
    pub(crate) fn update_note(&mut self, id: u64, text: &str, description: &str) -> bool {
        if text.trim().is_empty() {
            self.set_status("笔记内容不能为空", false);
            return false;
        }
        let Some((old_text, old_desc)) =
            notes::update_note_content(&mut self.notes, id, text, description)
        else {
            return false;
        };
        match notes::save_notes(&self.notes) {
            Ok(()) => {
                if !self.query.trim().is_empty() || self.category == Category::Notes {
                    self.run_search();
                }
                if !self.query.trim().is_empty() {
                    self.scroll_to_selected = false;
                }
                self.set_status("已更新笔记", true);
                true
            }
            Err(e) => {
                let _ = notes::update_note_content(&mut self.notes, id, &old_text, &old_desc);
                self.set_status(format!("保存笔记失败: {e:#}"), false);
                false
            }
        }
    }

    /// 删除指定快捷笔记并写回缓存文件。
    pub(crate) fn delete_quick_note(&mut self, id: u64) -> bool {
        if !notes::delete_note(&mut self.notes, id) {
            return false;
        }
        match notes::save_notes(&self.notes) {
            Ok(()) => {
                if !self.query.trim().is_empty() || self.category == Category::Notes {
                    self.run_search();
                }
                self.set_status("已删除快捷笔记", true);
                true
            }
            Err(e) => {
                self.set_status(format!("保存笔记失败: {e:#}"), false);
                false
            }
        }
    }

    pub(crate) fn reveal_item(&mut self, idx: usize) {
        if let Some(item) = self.items.get(idx).cloned() {
            if item.kind == launcher::ItemKind::File {
                self.reveal_path(&item.path);
            }
        }
    }

    /// 以管理员身份运行 Win32 应用或脚本文件（系统 UAC 提权，经短命代理启动）。
    fn run_as_admin_item(&mut self, item: &LauncherItem) {
        let result = if item.kind == launcher::ItemKind::File
            && launcher::is_script_file(&item.path, item.is_dir)
        {
            if launcher::is_powershell_script(&item.path) {
                winutil::runas_powershell(&item.path)
            } else {
                winutil::shell_run_as_admin(&item.path)
            }
        } else if item.kind == launcher::ItemKind::App
            && launcher::app_can_run_as_admin(&item.path)
        {
            winutil::shell_run_as_admin(&item.path)
        } else {
            self.set_status("该条目无法以管理员身份运行", false);
            return;
        };
        match result {
            Ok(()) => {
                self.set_status(format!("已请求以管理员身份运行: {}", item.name), true);
                self.hide_window();
            }
            Err(e) => self.set_status(format!("以管理员身份运行失败: {e:#}"), false),
        }
    }

    /// 用系统关联编辑器打开脚本文件；编辑动作不会执行脚本。
    fn edit_script_item(&mut self, item: &LauncherItem) {
        if item.kind != launcher::ItemKind::File
            || !launcher::is_script_file(&item.path, item.is_dir)
        {
            return;
        }
        match winutil::shell_edit_file(&item.path) {
            Ok(()) => {
                self.set_status(format!("正在编辑: {}", item.name), true);
                self.hide_window();
            }
            Err(e) => self.set_status(format!("打开编辑器失败: {e:#}"), false),
        }
    }

    /// 在文件所在目录（文件夹自身）打开终端。
    fn open_terminal_for_item(&mut self, item: &LauncherItem) {
        if item.kind != launcher::ItemKind::File {
            return;
        }
        let dir = if item.is_dir {
            Some(item.path.clone())
        } else {
            item.path.parent().map(std::path::Path::to_path_buf)
        };
        let Some(dir) = dir.filter(|dir| !dir.as_os_str().is_empty()) else {
            self.set_status("无法确定终端目录", false);
            return;
        };
        if !dir.is_dir() {
            self.set_status(format!("目录不存在: {}", dir.display()), false);
            return;
        }
        match winutil::open_terminal_at(&dir) {
            Ok(()) => {
                self.set_status(format!("已在此位置打开终端: {}", dir.display()), true);
                self.hide_window();
            }
            Err(e) => self.set_status(format!("打开终端失败: {e:#}"), false),
        }
    }

    /// 走应用解析到的官方卸载通道：Win32 启动官方卸载程序，打包应用走 PackageManager。
    fn uninstall_app_item(&mut self, item: &LauncherItem) {
        match launcher::app_uninstall_target(item, &self.apps) {
            Some(launcher::UninstallTarget::Shell(command)) => {
                match winutil::uninstall_via_command(&command) {
                    Ok(()) => {
                        self.set_status(format!("已启动卸载程序: {}", item.name), true);
                        self.hide_window();
                    }
                    Err(e) => self.set_status(format!("卸载失败: {e:#}"), false),
                }
            }
            Some(launcher::UninstallTarget::PackageFamily(family)) => {
                self.set_status(format!("正在卸载: {}", item.name), true);
                self.hide_window();
                let emitter = self.emitter.clone();
                let name = item.name.clone();
                let spawned = std::thread::Builder::new()
                    .name("craftools-app-uninstall".to_string())
                    .spawn(move || {
                        let result = crate::uninstall::remove_packaged_app(&family)
                            .map_err(|e| format!("{e:#}"));
                        emitter.send(AppEvent::PackagedUninstalled { name, result });
                    });
                if let Err(e) = spawned {
                    craftools_core::log_warn!("打包应用卸载线程启动失败: {e}");
                    self.set_status(format!("卸载失败: {e}"), false);
                }
            }
            None => self.set_status("未找到官方卸载程序", false),
        }
    }

    fn execute_command(&mut self, cmd: CommandId) {
        match cmd {
            CommandId::Screenshot => self.handle_event(AppEvent::Screenshot),
            CommandId::Pin => self.handle_event(AppEvent::PinClipboard),
            CommandId::Record => self.handle_event(AppEvent::ToggleRecord),
            CommandId::Awake => self.handle_event(AppEvent::ToggleAwake),
            CommandId::Settings => self.handle_event(AppEvent::OpenSettings),
            CommandId::Theme => self.toggle_theme(),
            CommandId::Rebuild => self.rebuild_index(),
            CommandId::Update => self.start_update_check(),
            CommandId::Quit => self.handle_event(AppEvent::Quit),
        }
    }

    pub(crate) fn start_update_check(&mut self) {
        // 商店版安装在 WindowsApps 下，替换 exe 的便携更新必然失败，更新统一交给商店。
        if craftools_core::autostart::packaged() {
            self.settings.update = UpdateUi::Idle;
            self.set_status("Microsoft Store 版由商店自动更新", true);
            return;
        }
        self.settings.update = UpdateUi::Checking;
        let em = self.emitter.clone();
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                craftools_core::updater::check_latest(env!("CARGO_PKG_VERSION"))
            }));
            let out = match res {
                Ok(r) => r.map_err(|e| format!("{e:#}")),
                Err(_) => Err("检查更新线程异常终止".to_string()),
            };
            em.send(crate::hotkeys::AppEvent::UpdateChecked(out));
        });
    }

    pub(crate) fn handle_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::AppsLoaded(apps) => {
                self.apps = apps;
                if !self.query.trim().is_empty() || self.category == Category::Apps {
                    self.run_search();
                }
                self.launcher_dirty = true;
            }
            AppEvent::PackagedUninstalled { name, result } => {
                let (ok, text) = match result {
                    Ok(()) => {
                        spawn_load_apps(self.emitter.clone());
                        (true, format!("已卸载: {name}"))
                    }
                    Err(e) => (false, format!("卸载失败: {e}")),
                };
                if !self.window_visible {
                    self.notify_tray("Craftools · 应用卸载", &text);
                }
                self.set_status(text, ok);
                self.launcher_dirty = true;
            }
            AppEvent::ToggleSearch => {
                if self.window_visible && self.window_focused && self.view == View::Launcher {
                    self.hide_window();
                } else {
                    self.show_launcher_fresh();
                }
            }
            AppEvent::TrayLeftClick => {
                // 托盘左键动作由配置决定；默认唤起启动器并清空旧输入。
                match self.config.tray_click_action.as_str() {
                    "settings" => {
                        self.open_settings();
                        self.show_window();
                    }
                    "screenshot" => self.handle_event(AppEvent::Screenshot),
                    "pin" => self.handle_event(AppEvent::PinClipboard),
                    "record" => self.handle_event(AppEvent::ToggleRecord),
                    "awake" => self.handle_event(AppEvent::ToggleAwake),
                    "theme" => self.handle_event(AppEvent::ToggleTheme),
                    "rebuild" => self.handle_event(AppEvent::RebuildIndex),
                    "update" => self.handle_event(AppEvent::CheckUpdate),
                    _ => self.show_launcher_fresh(),
                }
            }
            AppEvent::OpenSettings => {
                self.open_settings();
                self.show_window();
            }
            AppEvent::ToggleDrop => self.toggle_drop_enabled(),
            AppEvent::DropStarted { generation, outcome } => {
                self.handle_drop_started(generation, outcome);
            }
            AppEvent::DropEvent { generation, event } => {
                self.handle_drop_event(generation, event);
            }
            AppEvent::Screenshot => {
                let em_action = self.emitter.clone();
                let opts = CaptureOptions {
                    save_dir: self.config.screenshot_dir(),
                    auto_copy: false,
                    allow_pin: true,
                    on_action: Some(Arc::new(move |action| {
                        em_action.send(AppEvent::CaptureAction(action));
                    })),
                };
                let em = self.emitter.clone();
                std::thread::spawn(move || {
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        craftools_capture::start_region_capture(opts)
                    }));
                    match res {
                        Ok(Ok(())) => em.send(AppEvent::Notice {
                            ok: true,
                            text: "截图：拖拽选择区域，Esc 取消".to_string(),
                        }),
                        Ok(Err(e)) => em.send(AppEvent::Notice {
                            ok: false,
                            text: format!("截图失败: {e:#}"),
                        }),
                        Err(_) => em.send(AppEvent::Notice {
                            ok: false,
                            text: "截图线程异常终止".to_string(),
                        }),
                    }
                });
            }
            AppEvent::PinClipboard => {
                let em = self.emitter.clone();
                std::thread::spawn(move || {
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        craftools_capture::pin_image_from_clipboard()
                    }));
                    match res {
                        Ok(Ok(())) => em.send(AppEvent::Notice {
                            ok: true,
                            text: "已贴图（F3）".to_string(),
                        }),
                        Ok(Err(e)) => em.send(AppEvent::Notice {
                            ok: false,
                            text: format!("贴图失败: {e:#}"),
                        }),
                        Err(_) => em.send(AppEvent::Notice {
                            ok: false,
                            text: "贴图线程异常终止".to_string(),
                        }),
                    }
                });
            }
            AppEvent::ToggleRecord => self.toggle_record(),
            AppEvent::FindMouse => {
                if !self.config.find_mouse_enabled || self.hotkey_capture.is_some() {
                    return;
                }
                if self.config.find_mouse_ignore_fullscreen
                    && crate::winutil::is_foreground_fullscreen()
                {
                    return;
                }
                if let Err(e) = craftools_capture::find_mouse() {
                    self.set_status(format!("找鼠标失败: {e:#}"), false);
                }
            }
            AppEvent::CaptureAction(action) => match action {
                CaptureAction::Record(rect) => self.begin_recording_countdown(rect),
                CaptureAction::TextRecognized { text, engine } => {
                    self.open_recognize_window(
                        RecognizeKind::Text,
                        Some(engine),
                        text,
                    );
                }
                CaptureAction::QrDecoded { text } => {
                    self.open_recognize_window(RecognizeKind::Qr, None, text);
                }
                CaptureAction::Notice { ok, text, reveal } => {
                    if !self.window_visible {
                        self.notify_tray_reveal("Craftools 截图", &text, reveal.as_deref());
                    }
                    self.set_status(text, ok);
                }
            },
            AppEvent::ToggleAwake => self.toggle_awake(),
            AppEvent::SetAwake { minutes } => self.set_awake_duration(minutes),
            AppEvent::ToggleTheme => self.toggle_theme(),
            AppEvent::SystemThemeChanged { light, accent } => self.apply_system_theme(light, accent),
            AppEvent::RebuildIndex => self.rebuild_index(),
            AppEvent::CheckUpdate => self.start_update_check(),
            AppEvent::Quit => {
                self.closing = true;
                if let Some(mut w) = self.recognize_window.take() {
                    w.close();
                }
                if let Some(mut w) = self.launcher_window.take() {
                    w.close();
                }
                if let Some(mut w) = self.settings_window.take() {
                    w.close();
                }
                if let Some(mut w) = self.preview_window.take() {
                    w.close();
                }
                self.awake.set(AwakeMode::Off, None);
                self.recording_ui.take();
                if let Some(rec) = self.recorder.take() {
                    let _ = rec.stop();
                }
                // 退出时不重扫 chunk（大顶层 chunk 可耗时数秒），未落盘增量由下次启动对账恢复。
                if let Some(engine) = self.engine.take() {
                    engine.shutdown_fast();
                }
                // 等待托盘线程移除图标、注销热键并销毁窗口，避免残留托盘图标。
                if let Some(control) = &self.tray_control {
                    control.request_tray_cleanup_and_wait(Duration::from_millis(300));
                }
                self.awake.shutdown();
                self.shutdown_drop_blocking();
                craftools_core::log_info!("Craftools 退出");
                // 各原生窗口线程与托盘已清理完毕，直接退出进程。
                std::process::exit(0);
            }
            AppEvent::HotkeysRegistered { failed } => {
                if failed.is_empty() {
                    let binds: Vec<String> = self
                        .config
                        .hotkeys
                        .active_bindings()
                        .into_iter()
                        .map(|(id, b)| format!("{}={}", crate::hotkeys::hotkey_action_label(id), b))
                        .collect();
                    craftools_core::log_info!("全局热键注册成功：{}", binds.join(" / "));
                } else {
                    self.set_status(
                        format!("部分热键注册失败（可能被占用）: {}", failed.join("、")),
                        false,
                    );
                }
            }
            AppEvent::RecordCountdownDone { rect, mic_on, sys_on, show_clicks } => {
                self.handle_record_countdown_done(rect, mic_on, sys_on, show_clicks);
            }
            AppEvent::RecordCancel => {
                if self.recorder.is_none() && self.recording_ui.take().is_some() {
                    self.set_status("已取消录屏", true);
                }
            }
            AppEvent::RecordStopRequested => self.stop_recording(),
            AppEvent::RecordTogglePause => {
                if let Some(rec) = &self.recorder {
                    let paused = !rec.is_paused();
                    rec.set_paused(paused);
                    if let Some(ui) = &self.recording_ui {
                        ui.set_flags(paused, rec.mic_enabled(), rec.system_enabled(), rec.show_clicks());
                    }
                    let text = if paused { "已暂停录制" } else { "继续录制" };
                    self.set_status(text, true);
                }
            }
            AppEvent::RecordToggleMic => {
                if let Some(rec) = &self.recorder {
                    if rec.has_audio() {
                        let on = !rec.mic_enabled();
                        rec.set_mic_enabled(on);
                        if let Some(ui) = &self.recording_ui {
                            ui.set_flags(rec.is_paused(), on, rec.system_enabled(), rec.show_clicks());
                        }
                        self.set_status(if on { "麦克风已开启" } else { "麦克风已关闭" }, true);
                    } else {
                        self.set_status("当前录制没有可用的麦克风音轨", false);
                    }
                }
            }
            AppEvent::RecordToggleSystem => {
                if let Some(rec) = &self.recorder {
                    if rec.system_audio_available() {
                        let on = !rec.system_enabled();
                        rec.set_system_enabled(on);
                        if let Some(ui) = &self.recording_ui {
                            ui.set_flags(rec.is_paused(), rec.mic_enabled(), on, rec.show_clicks());
                        }
                        self.set_status(if on { "系统声音已开启" } else { "系统声音已静音" }, true);
                    } else {
                        self.set_status("当前录制没有可用的系统声音通道", false);
                    }
                }
            }
            AppEvent::RecordToggleClicks => {
                if let Some(rec) = &self.recorder {
                    let show = !rec.show_clicks();
                    rec.set_show_clicks(show);
                    if let Some(ui) = &self.recording_ui {
                        ui.set_flags(rec.is_paused(), rec.mic_enabled(), rec.system_enabled(), show);
                    }
                    self.set_status(if show { "已开启点击位置标记" } else { "已关闭点击位置标记" }, true);
                }
            }
            AppEvent::RecordingFinished(res) => match res {
                Ok(info) => {
                    self.open_record_manager(info.output_path.clone(), info.duration_secs, info.frames);
                }
                Err(e) => {
                    if !self.window_visible {
                        self.notify_tray("Craftools 录屏", &e);
                    }
                    self.set_status(e, false);
                }
            },
            AppEvent::RecordExportFinished(res) => self.finish_record_export(res),
            AppEvent::Notice { ok, text } => {
                if !self.window_visible && !text.starts_with("截图") {
                    self.notify_tray("Craftools · TopUtils", &text);
                }
                self.set_status(text, ok);
            }
            AppEvent::UpdateChecked(res) => match res {
                Ok(info) => {
                    if info.newer {
                        self.set_status(format!("发现新版本 {}", info.latest), true);
                        self.settings.update = UpdateUi::Available(info);
                    } else {
                        self.set_status("当前已是最新版本", true);
                        self.settings.update = UpdateUi::UpToDate(info.latest);
                    }
                }
                Err(e) => {
                    self.set_status("检查更新失败（离线可正常使用）", false);
                    self.settings.update = UpdateUi::Failed(e);
                }
            },
            AppEvent::UpdateDone(res) => match res {
                Ok(()) => {
                    self.settings.update = UpdateUi::Applied;
                    self.set_status("更新已应用，正在重启…", true);
                    self.closing = true;
                }
                Err(e) => {
                    self.set_status(format!("更新失败: {e}"), false);
                    self.settings.update = UpdateUi::ApplyFailed(e);
                }
            },
        }
    }

    fn toggle_awake(&mut self) {
        if self.awake.status().is_on() {
            self.awake.set(AwakeMode::Off, None);
            self.set_status("已关闭保持唤醒", true);
            self.awake_active.store(false, Ordering::Relaxed);
            self.config.awake_enabled = false;
            let _ = self.persist_config();
        } else {
            let mode = if self.settings.awake_mode.is_on() {
                self.settings.awake_mode
            } else {
                AwakeMode::SystemAndDisplay
            };
            let minutes = self.settings.awake_minutes.filter(|m| *m > 0);
            self.settings.awake_mode = mode;
            self.settings.awake_minutes = minutes;
            self.config.awake_mode = mode.as_str().to_string();
            self.config.awake_minutes = minutes;
            self.config.awake_enabled = true;
            let _ = self.persist_config();
            self.awake.set(mode, minutes);
            let text = format!(
                "已开启保持唤醒：{}（{}）",
                craftools_core::i18n::translate(mode.label()),
                craftools_core::i18n::translate(&awake_duration_label(minutes))
            );
            if !self.window_visible {
                self.notify_tray("保持唤醒", &text);
            }
            self.set_status(text, true);
            self.awake_active.store(true, Ordering::Relaxed);
        }
        self.sync_awake_tray_state();
    }

    /// 进入录屏选区浮层（F9 / 托盘 / 命令入口统一走这里）。
    fn start_record_region_selection(&mut self) {
        let em_action = self.emitter.clone();
        let opts = CaptureOptions {
            save_dir: self.config.screenshot_dir(),
            auto_copy: false,
            allow_pin: false,
            on_action: Some(Arc::new(move |action| {
                em_action.send(AppEvent::CaptureAction(action));
            })),
        };
        let em = self.emitter.clone();
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                craftools_capture::start_region_select_for_record(opts)
            }));
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => em.send(AppEvent::Notice {
                    ok: false,
                    text: format!("录屏选区失败: {e:#}"),
                }),
                Err(_) => em.send(AppEvent::Notice {
                    ok: false,
                    text: "录屏选区线程异常终止".to_string(),
                }),
            }
        });
    }

    /// 选区确定后先显示 3 秒倒计时与状态边框，倒计时结束再真正启动 Recorder。
    fn begin_recording_countdown(&mut self, rect: craftools_capture::Rect) {
        if self.recorder.is_some() || self.recording_ui.is_some() {
            self.set_status("已有录屏或倒计时正在进行", false);
            return;
        }
        if rect.w < 16 || rect.h < 16 {
            self.set_status("录屏区域过小（至少 16×16）", false);
            return;
        }
        let mic_available = craftools_record::mic_available();
        let sys_available = craftools_record::system_audio_available();
        let ui = record_ui::start_countdown(
            rect,
            mic_available,
            false,
            sys_available,
            sys_available,
            true,
            self.emitter.clone(),
        );
        match ui {
            Some(ui) => {
                self.recording_ui = Some(ui);
                let text = "3 秒后开始区域录屏（Esc 取消）";
                if !self.window_visible {
                    self.notify_tray("区域录屏", text);
                }
                self.set_status(text, true);
            }
            None => self.set_status("无法创建录屏叠加界面", false),
        }
    }

    fn handle_record_countdown_done(
        &mut self,
        rect: craftools_capture::Rect,
        mic_on: bool,
        sys_on: bool,
        show_clicks: bool,
    ) {
        if self.recording_ui.is_none() {
            return;
        }
        if self.recorder.is_some() {
            self.recording_ui.take();
            return;
        }
        let opts = RecordOptions {
            output_dir: self.config.recording_dir(),
            fps: self.config.record_fps.clamp(1, 60),
            quality: 75,
            region: Some(craftools_record::Rect {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
            }),
            capture_cursor: true,
            audio_loopback: sys_on,
            capture_mic: mic_on,
            show_clicks,
        };
        match Recorder::start(opts) {
            Ok(rec) => {
                if let Some(ui) = &self.recording_ui {
                    ui.set_recording(
                        rec.is_paused(),
                        rec.mic_enabled(),
                        rec.has_audio(),
                        rec.system_enabled(),
                        rec.system_audio_available(),
                        rec.show_clicks(),
                    );
                }
                craftools_core::log_info!(
                    "区域录屏已开始: {}x{}, 音轨={}, 麦克风={}, 系统声音={}/{}, 点击标记={}",
                    rect.w,
                    rect.h,
                    rec.has_audio(),
                    rec.mic_enabled(),
                    rec.system_enabled(),
                    rec.system_audio_available(),
                    rec.show_clicks()
                );
                let text = format!(
                    "区域录屏中（{}×{}，F9 或悬浮控制条停止）",
                    rect.w, rect.h
                );
                if !self.window_visible {
                    self.notify_tray("区域录屏", "已开始录制，可用悬浮控制条停止/暂停/麦克风/系统声音静音与点击标记");
                }
                self.set_status(text, true);
                self.recorder = Some(rec);
            }
            Err(e) => {
                self.recording_ui.take();
                let text = format!("开始区域录屏失败: {e:#}");
                if !self.window_visible {
                    self.notify_tray("区域录屏", &text);
                }
                self.set_status(text, false);
            }
        }
    }

    fn stop_recording(&mut self) {
        if let Some(ui) = self.recording_ui.take() {
            drop(ui);
        }
        let Some(rec) = self.recorder.take() else {
            return;
        };
        self.set_status("正在停止录屏并保存…", true);
        let em = self.emitter.clone();
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rec.stop()));
            let mapped = match res {
                Ok(Ok(info)) => Ok(info),
                Ok(Err(e)) => Err(format!("停止录屏失败: {e:#}")),
                Err(_) => Err("录屏线程异常终止".to_string()),
            };
            em.send(AppEvent::RecordingFinished(mapped));
        });
    }

    fn toggle_record(&mut self) {
        if self.recorder.is_some() {
            self.stop_recording();
        } else if self.recording_ui.is_some() {
            self.recording_ui.take();
            self.set_status("已取消录屏", true);
        } else {
            self.start_record_region_selection();
        }
    }

    /// 预览窗口回传动作在应用侧落地（关闭、打开本地文件/网址）。
    fn open_preview_action(&mut self, action: crate::preview::PreviewOpenAction) {
        let res = match &action {
            crate::preview::PreviewOpenAction::Path(path) => winutil::shell_open(path),
            crate::preview::PreviewOpenAction::Url(url) => winutil::open_url(url),
        };
        match res {
            Ok(()) => self.set_status(format!("已打开: {}", action.describe()), true),
            Err(e) => self.set_status(format!("打开失败: {e:#}"), false),
        }
    }

    /// 把选中项与预览内容同步到原生预览窗口，并消费窗口回传命令。
    fn sync_preview_window(&mut self) {
        let Some(bridge) = self
            .preview_window
            .as_ref()
            .map(|h| Arc::clone(&h.bridge))
        else {
            return;
        };
        for cmd in bridge.take_commands() {
            match cmd {
                PreviewCommand::Close => {
                    self.preview_open = false;
                    self.launcher_dirty = true;
                }
                PreviewCommand::OpenPath(path) => {
                    self.open_preview_action(crate::preview::PreviewOpenAction::Path(path));
                }
                PreviewCommand::OpenUrl(url) => {
                    if let Some(action) = crate::preview::resolve_preview_url(
                        self.preview_item_path.as_deref(),
                        &url,
                    ) {
                        self.open_preview_action(action);
                    }
                }
            }
        }
        let selected = if self.view == View::Launcher
            && self.window_visible
            && self.preview_open
            && self.note_inline_editor.is_none()
        {
            self.items
                .get(self.selected)
                .filter(|i| i.previewable)
                .cloned()
        } else {
            None
        };
        let Some(item) = selected else {
            if self.preview_window_visible {
                self.preview_window_visible = false;
                self.preview_model_key = None;
                self.preview_item_path = None;
                self.preview_model_rev = 0;
                bridge.request_hide();
            }
            return;
        };
        self.preview
            .sync(&item.path, item.is_dir, item.size, item.modified);
        let key = (item.path.clone(), item.modified);
        let rev = self.preview.revision();
        let need_model = self.preview_model_key.as_ref() != Some(&key)
            || self.preview_model_rev != rev
            || !self.preview_window_visible;
        if need_model {
            self.preview_model_key = Some(key);
            self.preview_model_rev = rev;
            self.preview_item_path = Some(item.path.clone());
            bridge.set_model(preview_model_for(&item, &self.preview.kind));
        }
        if !self.preview_window_visible {
            self.preview_window_visible = true;
            bridge.set_layout(compute_preview_layout());
            bridge.request_show();
        }
    }

    /// 主循环：处理线程消息与原生窗口桥命令，推进预览、录屏、主题跟随与定时状态。
    pub fn run_event_loop(&mut self) {
        while !self.closing {
            winutil::pump_thread_messages();
            let delay = self.tick();
            if self.closing {
                break;
            }
            winutil::wait_event_loop(delay.as_millis().min(1000) as u32);
        }
        self.shutdown();
    }

    fn tick(&mut self) -> Duration {
        let mut had_event = false;
        while let Ok(ev) = self.events_rx.try_recv() {
            had_event = true;
            self.handle_event(ev);
        }
        if had_event {
            self.launcher_dirty = true;
            self.settings_dirty = true;
        }
        let launcher_cmds = self
            .launcher_window
            .as_ref()
            .map(|h| h.bridge.take_commands())
            .unwrap_or_default();
        if !launcher_cmds.is_empty() {
            self.launcher_dirty = true;
            for cmd in launcher_cmds {
                self.handle_launcher_command(cmd);
            }
        }
        let settings_cmds = self
            .settings_window
            .as_ref()
            .map(|h| h.bridge.take_commands())
            .unwrap_or_default();
        if !settings_cmds.is_empty() {
            self.settings_dirty = true;
            for cmd in settings_cmds {
                self.handle_settings_command(cmd);
            }
        }
        self.sync_preview_window();
        if self.closing {
            return Duration::ZERO;
        }

        // Toast 过期后清除，避免空闲时持续以较高频率唤醒主循环。
        if let Some(m) = &self.status_msg {
            if m.at.elapsed() > Duration::from_millis(5400) {
                self.status_msg = None;
                self.launcher_dirty = true;
                self.settings_dirty = true;
            }
        }

        let awake_status = self.awake.status();
        let was_awake_on = self.awake_active.swap(awake_status.is_on(), Ordering::Relaxed);
        if was_awake_on && !awake_status.is_on() && self.config.awake_enabled {
            // 定时到达到期（或系统调用失败）由工作线程自动关闭：同步清除配置中的开启意图，
            // 否则下次升级/重启会把已到期的保持唤醒重新恢复。
            self.config.awake_enabled = false;
            let _ = self.persist_config();
            let text = "保持唤醒已自动关闭（空闲到期或系统拒绝）";
            if !self.window_visible {
                self.notify_tray("保持唤醒", text);
            }
            self.set_status(text, true);
        }
        self.sync_awake_tray_state();

        // 视频编辑页播放/抽帧推进：仅在原生设置窗口可见时运行，隐藏后暂停避免空转。
        let mut video_busy = false;
        if self.view == View::Settings && self.window_visible && self.settings_window.is_some() {
            let dt = self.last_video_tick.elapsed().as_secs_f32().min(0.1);
            self.last_video_tick = Instant::now();
            if let Some(m) = self.record_manager.as_mut() {
                if m.tick(dt) {
                    self.settings_dirty = true;
                }
                video_busy = m.busy();
            }
        } else {
            self.last_video_tick = Instant::now();
        }

        // 失焦自动隐藏：直接查询 Win32 前台窗口，避免窗口激活状态在外部
        // ShowWindow/SetForegroundWindow 唤起后不同步导致永远判定为“未失焦”。
        // 预览窗口在部分系统环境下仍可能被点击激活，这里立即把键盘焦点交还启动器，
        // 保证点击/拖拽预览不会中断上下键选择与搜索输入。
        if self.window_visible && !self.closing && winutil::preview_window_is_foreground() {
            winutil::focus_main_window();
        }
        let focused = winutil::main_window_is_foreground();
        if self.window_visible && self.window_focused && !focused && !self.closing {
            self.hide_window();
        }
        self.window_focused = focused;

        if self.window_visible && self.view == View::Launcher && self.launcher_window.is_some() {
            let now = Instant::now();
            if self.launcher_dirty
                || now.duration_since(self.last_launcher_sync) >= Duration::from_millis(400)
            {
                self.launcher_dirty = false;
                self.last_launcher_sync = now;
                self.sync_launcher_model();
            }
        }
        if self.window_visible && self.view == View::Settings && self.settings_window.is_some() {
            let now = Instant::now();
            if self.settings_dirty
                || now.duration_since(self.last_settings_sync) >= Duration::from_millis(200)
            {
                self.settings_dirty = false;
                self.last_settings_sync = now;
                self.sync_settings_model();
            }
        }

        let scanning = self.engine.as_ref().map(|e| e.stats().scanning).unwrap_or(false);
        let preview_pending = self.preview_window_visible && self.preview.is_pending();
        let toast_animating = self
            .status_msg
            .as_ref()
            .map(|m| {
                let age = m.at.elapsed().as_millis() as u64;
                !(240..=4980).contains(&age)
            })
            .unwrap_or(false);
        if video_busy {
            Duration::from_millis(33)
        } else if toast_animating {
            Duration::from_millis(16)
        } else if preview_pending {
            Duration::from_millis(60)
        } else if scanning {
            Duration::from_millis(200)
        } else if self.status_msg.is_some() {
            Duration::from_millis(400)
        } else {
            Duration::from_millis(800)
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut w) = self.preview_window.take() {
            w.close();
        }
        if let Some(mut w) = self.launcher_window.take() {
            w.close();
        }
        if let Some(mut w) = self.settings_window.take() {
            w.close();
        }
        if let Some(mut w) = self.recognize_window.take() {
            w.close();
        }
        self.recording_ui.take();
        if let Some(rec) = self.recorder.take() {
            match rec.stop() {
                Ok(info) => craftools_core::log_info!(
                    "退出前保存录屏: {} ({:.1}s)",
                    info.output_path.display(),
                    info.duration_secs
                ),
                Err(e) => craftools_core::log_warn!("退出时停止录屏失败: {e:#}"),
            }
        }
        if let Some(engine) = &self.engine {
            engine.shutdown_fast();
        }
        self.awake.shutdown();
        self.shutdown_drop_blocking();
    }
}

/// 主界面「常用 / 最近」快捷行最多下发的格子数：界面按可用宽度以固定格子宽度排满一行，
/// 窗口拉宽时需要更多条目补位，这里放宽到覆盖 2560 宽窗口并留余量，实际显示数仍由列数截断。
const QUICK_ROW_LIMIT: usize = 32;

/// 搜索结果右键菜单项（启动器窗口内自绘菜单按此顺序绘制）：打开、固定/取消固定、
/// 定位/复制、终端/编辑/管理员运行、卸载（仅解析到官方卸载通道的应用）。
fn launcher_menu_actions(
    item: &LauncherItem,
    apps: &[AppEntry],
) -> Vec<craftools_ui::RowAction> {
    use craftools_ui::RowAction as Act;
    let is_aumid_app = item.kind == launcher::ItemKind::App
        && launcher::aumid_from_path(&item.path).is_some();
    let has_shell_path = matches!(item.kind, launcher::ItemKind::File | launcher::ItemKind::App)
        && !is_aumid_app
        && !item.path.as_os_str().is_empty();
    let is_script = item.kind == launcher::ItemKind::File
        && launcher::is_script_file(&item.path, item.is_dir);
    let mut actions = vec![Act::Open];
    if launcher::pinned_snapshot(item).is_some() {
        actions.push(Act::ToggleQuickPin);
    }
    if has_shell_path {
        actions.push(Act::Reveal);
    }
    let copyable = item.clipboard_text.is_some()
        || matches!(item.note_action, Some(NoteAction::Copy(_)))
        || item.kind == launcher::ItemKind::File;
    if copyable {
        actions.push(Act::Copy);
    }
    if item.kind == launcher::ItemKind::File && !item.path.as_os_str().is_empty() {
        actions.push(Act::OpenTerminal);
    }
    if is_script {
        actions.push(Act::Edit);
        actions.push(Act::RunAsAdmin);
    }
    if item.kind == launcher::ItemKind::App && launcher::app_can_run_as_admin(&item.path) {
        actions.push(Act::RunAsAdmin);
    }
    if item.kind == launcher::ItemKind::App && launcher::app_uninstall_target(item, apps).is_some() {
        actions.push(Act::Uninstall);
    }
    actions
}

/// 把启动器条目映射为原生窗口使用的行快照（列表行与快捷格子共用图标/类型映射）。
fn launcher_row_from_item(item: &LauncherItem, apps: &[AppEntry]) -> craftools_ui::LauncherRow {
    let (kind, glyph) = launcher_row_kind_glyph(item);
    let shell_icon = match item.kind {
        launcher::ItemKind::File => Some(craftools_ui::ShellIconRef {
            path: item.path.to_string_lossy().into_owned(),
            is_dir: item.is_dir,
            is_app: false,
        }),
        launcher::ItemKind::App => Some(craftools_ui::ShellIconRef {
            path: item.path.to_string_lossy().into_owned(),
            is_dir: false,
            is_app: true,
        }),
        _ => None,
    };
    craftools_ui::LauncherRow {
        kind,
        glyph,
        name: item.name.clone(),
        detail: item.detail.clone(),
        size: item.size_label(),
        time: item.time_label(),
        previewable: item.previewable,
        pinned: item.pinned,
        shell_icon,
        menu_actions: launcher_menu_actions(item, apps),
    }
}

fn launcher_row_kind_glyph(
    item: &LauncherItem,
) -> (craftools_ui::RowKind, craftools_ui::LauncherGlyph) {
    use craftools_icons::Icon;
    use craftools_ui::{LauncherGlyph as G, RowKind as K};
    match item.kind {
        launcher::ItemKind::File => {
            let glyph = match item.icon {
                Icon::Folder => G::Folder,
                Icon::Image => G::Image,
                Icon::Video => G::Video,
                Icon::Code => G::Code,
                Icon::Archive => G::Archive,
                Icon::Doc => G::Doc,
                Icon::File => G::File,
                _ => G::File,
            };
            (K::File, glyph)
        }
        launcher::ItemKind::App => (K::App, G::App),
        launcher::ItemKind::Command => (K::Other, G::Command),
        launcher::ItemKind::Bookmark => (K::Other, G::Bookmark),
        launcher::ItemKind::Calculator => (K::Calculator, G::Calculator),
        launcher::ItemKind::Note => (K::Note, G::Note),
    }
}

fn ui_theme_mode(mode: ThemeMode) -> craftools_ui::ThemeMode {
    match mode {
        ThemeMode::Dark => craftools_ui::ThemeMode::Dark,
        ThemeMode::Light => craftools_ui::ThemeMode::Light,
    }
}

pub(crate) fn awake_duration_label(minutes: Option<u32>) -> String {
    match minutes {
        None | Some(0) => "无限期".to_string(),
        Some(m) => crate::hotkeys::awake_minutes_label(m),
    }
}

/// 启动时是否恢复保持唤醒以及恢复用的模式/时长：只有配置标记开启且模式有效才恢复；
/// 时长 `Some(0)` 与 `None` 统一表示无限期。
pub(crate) fn restore_awake_plan(
    enabled: bool,
    mode: AwakeMode,
    minutes: Option<u32>,
) -> Option<(AwakeMode, Option<u32>)> {
    (enabled && mode.is_on()).then(|| (mode, minutes.filter(|m| *m > 0)))
}

/// 解析从托盘选择时长时应使用的唤醒模式：优先配置中已开启的模式，其次设置页
/// 当前选定模式，最后回退到默认「系统与屏幕唤醒」；绝不返回 Off，确保选择时长即开启。
pub(crate) fn resolve_awake_start_mode(configured: AwakeMode, preferred: AwakeMode) -> AwakeMode {
    if configured.is_on() {
        configured
    } else if preferred.is_on() {
        preferred
    } else {
        AwakeMode::SystemAndDisplay
    }
}

pub fn build_index_options(config: &AppConfig) -> IndexOptions {
    let mut rules = craftools_index::default_exclusion_rules();
    for r in &mut rules {
        if let Some(&b) = config.exclusion_overrides.get(&r.id) {
            r.enabled = b;
        }
    }
    for pat in &config.extra_exclusions {
        let pat = pat.trim();
        if pat.is_empty() {
            continue;
        }
        let kind = if pat.contains('\\') || pat.contains('/') {
            RuleKind::PathPrefix
        } else {
            RuleKind::DirName
        };
        rules.push(ExclusionRule {
            id: format!("user:{pat}"),
            pattern: pat.to_string(),
            kind,
            enabled: true,
            builtin: false,
        });
    }
    {
        let app_data = craftools_core::paths::data_dir();
        if let Some(s) = app_data.to_str() {
            let id = "app:data_dir".to_string();
            if !rules.iter().any(|r| r.id == id) {
                rules.push(ExclusionRule {
                    id,
                    pattern: s.to_string(),
                    kind: RuleKind::PathPrefix,
                    enabled: true,
                    builtin: true,
                });
            }
        }
    }
    IndexOptions {
        roots: config
            .index_roots
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect(),
        rules,
        whitelist: config
            .whitelist
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect(),
        data_dir: craftools_core::paths::index_dir(),
    }
}

/// 在后台枚举开始菜单、执行别名与 AppsFolder 打包应用，完成后通过事件回传。
fn spawn_load_apps(emitter: Emitter) {
    let spawned = std::thread::Builder::new()
        .name("craftools-apps-load".to_string())
        .spawn(move || {
            let apps = launcher::load_app_entries();
            emitter.send(AppEvent::AppsLoaded(apps));
        });
    if let Err(e) = spawned {
        craftools_core::log_warn!("应用列表加载线程启动失败: {e}");
    }
}

pub fn build_engine(config: &AppConfig) -> anyhow::Result<Arc<SearchEngine>> {
    let opts = build_index_options(config);
    let engine = Arc::new(SearchEngine::open(opts)?);
    engine.start();
    Ok(engine)
}

/// 状态栏条目数缩写：最多四位数字或三位有效数字加一个小数点。
/// 不足五位直接显示原数（如 9999 → `9999条目`）；万级以上按 k/M/B/T 取三位有效数字，
/// 去掉多余的尾随 0 与小数点（774646 → `775k条目`、1145000 → `1.15M条目`）。
fn compact_entries_label(entries: u64) -> String {
    if entries < 10_000 {
        return format!("{entries}条目");
    }
    const UNITS: [(&str, u64); 4] = [
        ("k", 1_000),
        ("M", 1_000_000),
        ("B", 1_000_000_000),
        ("T", 1_000_000_000_000),
    ];
    let mut idx = UNITS
        .iter()
        .position(|(_, d)| entries < d.saturating_mul(1000))
        .unwrap_or(UNITS.len() - 1);
    loop {
        let (unit, divisor) = UNITS[idx];
        let whole = entries / divisor;
        // scale 为 10 的幂：1 → 取整，10 → 一位小数，100 → 两位小数，使结果最多三位有效数字。
        let scale: u128 = if whole >= 100 {
            1
        } else if whole >= 10 {
            10
        } else {
            100
        };
        let rounded =
            (entries as u128 * scale + (divisor as u128) / 2) / divisor as u128;
        // 四舍五入进位到四位数（如 999999 → 1000k）时升到下一个单位。
        if rounded >= 1000 * scale && idx + 1 < UNITS.len() {
            idx += 1;
            continue;
        }
        return format!("{}条目", format_scaled_count(rounded, scale, unit));
    }
}

/// 把按 `scale` 放大后的三位有效数字还原成文本并拼接单位，尾随 0 与小数点省略。
fn format_scaled_count(rounded: u128, scale: u128, unit: &str) -> String {
    match scale {
        1 => format!("{rounded}{unit}"),
        10 => {
            let (whole, frac) = (rounded / 10, rounded % 10);
            if frac == 0 {
                format!("{whole}{unit}")
            } else {
                format!("{whole}.{frac}{unit}")
            }
        }
        _ => {
            let (whole, frac) = (rounded / 100, rounded % 100);
            if frac == 0 {
                format!("{whole}{unit}")
            } else if frac % 10 == 0 {
                format!("{whole}.{}{unit}", frac / 10)
            } else {
                format!("{whole}.{frac:02}{unit}")
            }
        }
    }
}

/// 状态栏「保持唤醒」徽章：中文紧凑写为 `唤醒(30分钟)`/`唤醒(永久)`，英文为 `Awake (30 minutes)`。
fn awake_badge_text_for(lang: craftools_core::i18n::Language, minutes: Option<u32>) -> String {
    let raw = crate::hotkeys::awake_option_label(minutes);
    match lang {
        craftools_core::i18n::Language::English => {
            format!("Awake ({})", craftools_core::i18n::translate_for(lang, &raw))
        }
        craftools_core::i18n::Language::SimplifiedChinese => format!("唤醒({})", raw.replace(' ', "")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craftools_ui::RowAction;

    fn menu_test_item(kind: launcher::ItemKind, path: &str, is_dir: bool) -> LauncherItem {
        LauncherItem {
            kind,
            name: "测试条目".to_string(),
            detail: String::new(),
            path: PathBuf::from(path),
            is_dir,
            size: 0,
            modified: 0,
            icon: craftools_icons::Icon::File,
            command: None,
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        }
    }

    fn app_entry(path: &str, uninstall: Option<launcher::UninstallTarget>) -> AppEntry {
        AppEntry {
            name: "测试应用".to_string(),
            path: PathBuf::from(path),
            group: "测试".to_string(),
            keywords: String::new(),
            uninstall,
        }
    }

    #[test]
    fn script_files_expose_edit_and_run_as_admin_while_plain_files_only_get_terminal() {
        let script = menu_test_item(launcher::ItemKind::File, r"C:\Tools\deploy.bat", false);
        assert_eq!(
            launcher_menu_actions(&script, &[]),
            vec![
                RowAction::Open,
                RowAction::ToggleQuickPin,
                RowAction::Reveal,
                RowAction::Copy,
                RowAction::OpenTerminal,
                RowAction::Edit,
                RowAction::RunAsAdmin,
            ]
        );
        let plain = menu_test_item(launcher::ItemKind::File, r"C:\Docs\report.pdf", false);
        assert_eq!(
            launcher_menu_actions(&plain, &[]),
            vec![
                RowAction::Open,
                RowAction::ToggleQuickPin,
                RowAction::Reveal,
                RowAction::Copy,
                RowAction::OpenTerminal,
            ],
            "普通文件不应出现脚本专属的编辑/管理员运行项"
        );
        let folder = menu_test_item(launcher::ItemKind::File, r"C:\Tools\scripts", true);
        assert_eq!(
            launcher_menu_actions(&folder, &[]),
            vec![
                RowAction::Open,
                RowAction::ToggleQuickPin,
                RowAction::Reveal,
                RowAction::Copy,
                RowAction::OpenTerminal,
            ],
            "文件夹即使名字像脚本也不应出现编辑/管理员运行项"
        );
    }

    #[test]
    fn win32_apps_get_admin_run_and_uninstall_while_packaged_apps_cannot_run_as_admin() {
        let app_path = r"C:\Program Files\Demo\demo.exe";
        let win32 = menu_test_item(launcher::ItemKind::App, app_path, false);
        let with_uninstall = vec![app_entry(
            app_path,
            Some(launcher::UninstallTarget::Shell(
                r#""C:\Program Files\Demo\uninstall.exe""#.to_string(),
            )),
        )];
        assert_eq!(
            launcher_menu_actions(&win32, &with_uninstall),
            vec![
                RowAction::Open,
                RowAction::ToggleQuickPin,
                RowAction::Reveal,
                RowAction::RunAsAdmin,
                RowAction::Uninstall,
            ]
        );
        let without_uninstall = vec![app_entry(app_path, None)];
        assert!(
            !launcher_menu_actions(&win32, &without_uninstall).contains(&RowAction::Uninstall),
            "未解析到官方卸载通道的应用不展示卸载"
        );

        let aumid_path = "aumid:Microsoft.WindowsTerminal_8wekyb3d8bbwe!App";
        let packaged = menu_test_item(launcher::ItemKind::App, aumid_path, false);
        let packaged_apps = vec![app_entry(
            aumid_path,
            Some(launcher::UninstallTarget::PackageFamily(
                "Microsoft.WindowsTerminal_8wekyb3d8bbwe".to_string(),
            )),
        )];
        assert_eq!(
            launcher_menu_actions(&packaged, &packaged_apps),
            vec![RowAction::Open, RowAction::ToggleQuickPin, RowAction::Uninstall],
            "打包应用无法提权，只保留打开、固定与官方卸载"
        );

        let alias_path = r"C:\Users\demo\AppData\Local\Microsoft\WindowsApps\claude.exe";
        let alias = menu_test_item(launcher::ItemKind::App, alias_path, false);
        let alias_apps = vec![app_entry(alias_path, None)];
        assert!(
            !launcher_menu_actions(&alias, &alias_apps).contains(&RowAction::RunAsAdmin),
            "WindowsApps 执行别名是打包应用，不应展示管理员运行"
        );
    }

    #[test]
    fn entries_label_keeps_four_digits_and_rounds_large_counts_to_three_significant_digits() {
        assert_eq!(compact_entries_label(0), "0条目");
        assert_eq!(compact_entries_label(999), "999条目");
        assert_eq!(compact_entries_label(1000), "1000条目");
        assert_eq!(compact_entries_label(9999), "9999条目");
        assert_eq!(compact_entries_label(10_000), "10k条目");
        assert_eq!(compact_entries_label(10_500), "10.5k条目");
        assert_eq!(compact_entries_label(12_345), "12.3k条目");
        assert_eq!(compact_entries_label(123_456), "123k条目");
        assert_eq!(compact_entries_label(774_646), "775k条目");
        assert_eq!(compact_entries_label(999_999), "1M条目");
        assert_eq!(compact_entries_label(1_000_000), "1M条目");
        assert_eq!(compact_entries_label(1_145_000), "1.15M条目");
        assert_eq!(compact_entries_label(12_340_000), "12.3M条目");
        assert_eq!(compact_entries_label(123_400_000), "123M条目");
        assert_eq!(compact_entries_label(2_500_000_000), "2.5B条目");
    }

    #[test]
    fn awake_badge_shows_duration_in_compact_chinese_and_english() {
        let zh = craftools_core::i18n::Language::SimplifiedChinese;
        let en = craftools_core::i18n::Language::English;
        assert_eq!(awake_badge_text_for(zh, Some(30)), "唤醒(30分钟)");
        assert_eq!(awake_badge_text_for(zh, None), "唤醒(永久)");
        assert_eq!(awake_badge_text_for(en, Some(30)), "Awake (30 minutes)");
        assert_eq!(awake_badge_text_for(en, None), "Awake (Forever)");
    }

    #[test]
    fn saved_awake_state_is_restored_only_when_enabled_with_a_valid_mode() {
        assert_eq!(
            restore_awake_plan(true, AwakeMode::System, Some(120)),
            Some((AwakeMode::System, Some(120)))
        );
        assert_eq!(
            restore_awake_plan(true, AwakeMode::SystemAndDisplay, None),
            Some((AwakeMode::SystemAndDisplay, None))
        );
        assert_eq!(
            restore_awake_plan(true, AwakeMode::SystemAndDisplay, Some(0)),
            Some((AwakeMode::SystemAndDisplay, None))
        );
        assert_eq!(restore_awake_plan(false, AwakeMode::System, Some(30)), None);
        assert_eq!(restore_awake_plan(true, AwakeMode::Off, Some(30)), None);
    }

    #[test]
    fn tray_duration_selection_falls_back_to_an_active_mode_when_config_is_off() {
        assert_eq!(
            resolve_awake_start_mode(AwakeMode::Off, AwakeMode::Off),
            AwakeMode::SystemAndDisplay
        );
        assert_eq!(
            resolve_awake_start_mode(AwakeMode::Off, AwakeMode::System),
            AwakeMode::System
        );
        assert_eq!(
            resolve_awake_start_mode(AwakeMode::System, AwakeMode::SystemAndDisplay),
            AwakeMode::System
        );
    }
}
