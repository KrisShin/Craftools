//! 应用主体：状态、事件处理与各功能 crate 接线；界面渲染位于 `ui.rs` 与 `settings.rs`。

use eframe::egui;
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
use crate::icons::IconCache;
use crate::launcher::{self, AppEntry, Category, CommandId, LauncherItem, NoteAction};
use crate::launcher_window::LauncherWindowHandle;
use crate::notes::{self, Note};
use crate::ocr_result::{RecognizeKind, RecognizeWindowHandle};
use crate::preview::{PreviewState, PreviewWindowState};
use crate::record_ui::{self, RecordingUi};
use crate::settings::{SettingsState, SettingsTab, UpdateUi};
use crate::theme::{Palette, ThemeMode, ThemePreference};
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
    /// 解析后的实际渲染主题。
    pub(crate) theme: ThemeMode,
    /// 跨线程主题同步槽：原生窗口（OCR/启动器）实时跟随主题变化。
    pub(crate) theme_sync: Arc<craftools_ui::ThemeSync>,
    pub(crate) palette: Palette,
    pub(crate) query: String,
    pub(crate) category: Category,
    pub(crate) items: Vec<LauncherItem>,
    pub(crate) apps: Vec<AppEntry>,
    pub(crate) notes: Vec<Note>,
    pub(crate) selected: usize,
    pub(crate) scroll_to_selected: bool,
    pub(crate) last_search_us: u64,
    pub(crate) focus_search: bool,
    pub(crate) list_mode: bool,

    pub(crate) preview_open: bool,
    pub(crate) preview: PreviewState,
    /// 独立预览窗口的共享快照：主窗口写入当前内容的克隆，子视口读取并回传关闭/打开请求。
    pub(crate) preview_window: Arc<Mutex<PreviewWindowState>>,
    /// 预览窗口本帧是否要求显示（用于识别首次打开与关闭时保存手工拖放位置）。
    pub(crate) preview_window_visible: bool,
    /// 用户拖拽后的预览窗口逻辑坐标；关闭后仍保留，下次打开沿用，窗口随用户独立摆放。
    pub(crate) preview_window_pos: Option<egui::Pos2>,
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

    pub(crate) icons: IconCache,
    pub(crate) awake: AwakeController,
    pub(crate) awake_active: Arc<AtomicBool>,
    pub(crate) awake_state: Arc<Mutex<TrayAwakeState>>,
    pub(crate) tray_control: Option<TrayControl>,
    pub(crate) first_frame: bool,
    pub(crate) stats_cache: Option<(Instant, craftools_index::IndexStats)>,
    /// 专用工作集缓存（每秒刷新一次，与任务管理器「内存」列同口径，供页脚显示）。
    pub(crate) memory_cache: Option<(Instant, u64)>,
    pub(crate) last_paint: Instant,
    /// 正在录制自定义快捷键的动作（None 表示未录制）。
    pub(crate) hotkey_capture: Option<&'static str>,
    /// 系统亚克力背景是否可用；不可用时液态玻璃自动降级为毛玻璃兜底。
    pub(crate) glass_supported: bool,
    /// 上次同步窗口圆角区域时的逻辑尺寸（变化时重新裁剪圆角）。
    pub(crate) last_chrome_size: Option<egui::Vec2>,
    /// 窗口出现/消失的透明度动画系数（0..=1），由 `update` 每帧推进。
    pub(crate) window_alpha: f32,
    /// 正在淡出等待隐藏窗口的起始时间；`None` 表示没有待执行的隐藏。
    pub(crate) hide_pending: Option<Instant>,
    /// 最近一次 IME 上屏时间：上屏后的短暂窗口内忽略 Enter，避免输入法回车触发打开动作。
    pub(crate) ime_commit_at: Option<Instant>,
}

pub const SEARCH_INPUT_ID: &str = "craftools_search_input";

/// 搜索面板内嵌笔记编辑器状态：与 `note_edit_id/text/desc` 类似，但不离开启动器页面。
pub(crate) struct NoteInlineEditor {
    pub id: u64,
    pub text: String,
    pub description: String,
    /// 首次渲染时把键盘焦点交给正文输入框。
    pub focus_text: bool,
}

impl CraftoolsApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        awake_state: Arc<Mutex<TrayAwakeState>>,
        start_in_settings: bool,
        glass_supported: bool,
    ) -> Self {
        setup_fonts(&cc.egui_ctx);

        let system_light = craftools_core::system_theme::system_uses_light_theme();
        let theme_pref = ThemePreference::from_config(&config.theme);
        let theme = theme_pref.resolve(system_light);
        let palette = Palette::for_mode(theme).with_liquid(glass_supported);
        crate::theme::apply(&cc.egui_ctx, &palette);
        let theme_sync = Arc::new(craftools_ui::ThemeSync::new(
            ui_theme_mode(theme),
            glass_supported,
            glass_supported,
        ));
        let launcher_window = {
            let wake_ctx = cc.egui_ctx.clone();
            LauncherWindowHandle::spawn(
                craftools_ui::LauncherModel::default(),
                Arc::clone(&theme_sync),
                move || {
                    wake_ctx.request_repaint();
                    winutil::wake_main_window();
                },
            )
        };

        let (emitter, events_rx) = Emitter::new(cc.egui_ctx.clone());

        let (engine, engine_error) = match build_engine(&config) {
            Ok(e) => (Some(e), None),
            Err(e) => {
                craftools_core::log_error!("索引引擎初始化失败: {e:#}");
                (None, Some(format!("{e:#}")))
            }
        };

        let packs = PackManager::new(
            craftools_core::paths::packs_dir(),
            PackManager::builtin_manifest(),
        );

        let apps = launcher::load_app_entries();
        let notes = notes::load_notes();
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
            theme,
            theme_sync,
            palette,
            query: String::new(),
            category: Category::All,
            items: Vec::new(),
            apps,
            notes,
            selected: 0,
            scroll_to_selected: false,
            last_search_us: 0,
            focus_search: false,
            list_mode: false,
            preview_open: false,
            preview: PreviewState::new(),
            preview_window: Arc::new(Mutex::new(PreviewWindowState::new())),
            preview_window_visible: false,
            preview_window_pos: None,
            recognize_window: None,
            launcher_window: Some(launcher_window),
            launcher_focus_nonce: 0,
            launcher_dirty: true,
            last_launcher_sync: Instant::now(),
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
            icons: IconCache::new(),
            awake: AwakeController::new(),
            awake_active: Arc::new(AtomicBool::new(false)),
            awake_state,
            tray_control: None,
            first_frame: !start_in_settings,
            stats_cache: None,
            memory_cache: None,
            last_paint: Instant::now(),
            hotkey_capture: None,
            glass_supported,
            last_chrome_size: None,
            window_alpha: 0.0,
            hide_pending: None,
            ime_commit_at: None,
        };
        app.sync_settings_buffers();
        app.restore_awake();
        app.reconcile_autostart();
        if let Some(err) = app.engine_error.clone() {
            app.set_status(format!("索引引擎初始化失败: {err}"), false);
        }
        app.sync_launcher_model();
        app.launcher_dirty = false;
        app
    }

    /// 当前是否由原生启动器窗口承载启动器视图（离屏示例应用没有窗口线程）。
    pub(crate) fn using_native_launcher(&self) -> bool {
        self.launcher_window.is_some()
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
        let items: Vec<craftools_ui::LauncherRow> = self
            .items
            .iter()
            .map(|item| {
                let (kind, glyph) = launcher_row_kind_glyph(item);
                craftools_ui::LauncherRow {
                    kind,
                    glyph,
                    name: item.name.clone(),
                    detail: item.detail.clone(),
                    size: item.size_label(),
                    time: item.time_label(),
                    previewable: item.previewable,
                    pinned: item.pinned,
                }
            })
            .collect();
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
        let memory_bytes = self.memory_bytes();
        let stats_opt = self.status_stats();
        let mut scanning = false;
        let mut scan_progress = 0.0f32;
        if let Some(stats) = stats_opt {
            status_badges.push(craftools_ui::launcher::StatusBadge {
                text: format!("{} 条目", stats.entries),
                tone: craftools_ui::BadgeTone::Neutral,
            });
            status_badges.push(craftools_ui::launcher::StatusBadge {
                text: format!("缓存 {}", crate::util::format_mb(stats.cache_bytes)),
                tone: craftools_ui::BadgeTone::Muted,
            });
            if memory_bytes > 0 {
                status_badges.push(craftools_ui::launcher::StatusBadge {
                    text: format!("内存 {}", crate::util::format_mb(memory_bytes)),
                    tone: craftools_ui::BadgeTone::Muted,
                });
            }
            if stats.excluded_entries > 0 {
                status_badges.push(craftools_ui::launcher::StatusBadge {
                    text: format!("已排除 {}", stats.excluded_entries),
                    tone: craftools_ui::BadgeTone::Muted,
                });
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
                    text: "索引就绪".to_string(),
                    tone: craftools_ui::BadgeTone::Success,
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
                text: "● 录屏中".to_string(),
                tone: craftools_ui::BadgeTone::Danger,
            });
        }
        if self.awake.status().is_on() {
            status_badges.push(craftools_ui::launcher::StatusBadge {
                text: "保持唤醒".to_string(),
                tone: craftools_ui::BadgeTone::Success,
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
            selected: self.selected.min(self.items.len().saturating_sub(1)),
            focus_search_nonce: self.launcher_focus_nonce,
            last_search_us: self.last_search_us,
            engine_error: self.engine_error.clone(),
            notes_listing: self.category == Category::Notes && self.query.trim().is_empty(),
            pinned_notes,
            recording: self.recorder.is_some(),
            awake: self.awake.status().is_on(),
            status_badges,
            scanning,
            scan_progress,
            status,
            note_editor,
        };
        bridge.set_model(model);
    }

    pub(crate) fn handle_launcher_command(
        &mut self,
        ctx: &egui::Context,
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
            Cmd::ActivateItem(idx) => {
                if idx < self.items.len() {
                    self.selected = idx;
                    self.execute_item(ctx, idx);
                }
            }
            Cmd::RevealItem(idx) => {
                if idx < self.items.len() {
                    self.selected = idx;
                    self.reveal_item(ctx, idx);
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
                    Act::Open => self.execute_item(ctx, index),
                    Act::Reveal => self.reveal_item(ctx, index),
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
                        }
                    }
                    Act::Delete => {
                        if let Some(NoteAction::Copy(id)) = item.note_action {
                            self.delete_quick_note(id);
                        }
                    }
                }
            }
            Cmd::CopySelectedPath => {
                if let Some(item) = self.items.get(self.selected).cloned() {
                    if item.kind == launcher::ItemKind::File {
                        self.copy_path(&item.path);
                    }
                }
            }
            Cmd::TogglePreview => {
                self.preview_open = !self.preview_open;
                ctx.request_repaint();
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
                QuickAction::Screenshot => self.handle_event(ctx, AppEvent::Screenshot),
                QuickAction::Pin => self.handle_event(ctx, AppEvent::PinClipboard),
                QuickAction::Record => self.handle_event(ctx, AppEvent::ToggleRecord),
                QuickAction::Awake => self.handle_event(ctx, AppEvent::ToggleAwake),
                QuickAction::Settings => {
                    self.open_settings();
                    self.show_window(ctx);
                }
            },
            Cmd::TopAction(action) => match action {
                TopAction::Close => self.hide_window(ctx),
                TopAction::Settings => {
                    self.open_settings();
                    self.show_window(ctx);
                }
                TopAction::Theme => self.toggle_theme(ctx),
                TopAction::Record => self.handle_event(ctx, AppEvent::ToggleRecord),
                TopAction::Pin => self.handle_event(ctx, AppEvent::PinClipboard),
                TopAction::Screenshot => self.handle_event(ctx, AppEvent::Screenshot),
                TopAction::Awake => self.handle_event(ctx, AppEvent::ToggleAwake),
            },
            Cmd::RequestHide => {
                if self.view == View::Launcher && self.window_visible {
                    if winutil::preview_window_is_foreground() {
                        // 点击独立预览窗口导致的瞬时失焦不应收起启动器。
                        winutil::focus_main_window();
                    } else {
                        self.hide_window(ctx);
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

    /// 启动时对账开机自启：MSIX 打包版每次把配置意图同步到系统启动任务（商店版只能由
    /// StartupTask 托管）；非打包版只回读 Run 键的真实状态，改错了不擅自写回。
    fn reconcile_autostart(&mut self) {
        let actual = if craftools_core::autostart::packaged() {
            craftools_core::autostart::sync(self.config.start_with_windows)
        } else {
            craftools_core::autostart::enabled()
        };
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
        if let Some(control) = &self.tray_control {
            match reveal {
                Some(path) => control.notify_saved(title, text, path),
                None => control.notify(title, text),
            }
        }
    }

    /// 更新一个全局热键并持久化、通知托盘线程热重载。空字符串表示清除绑定。
    pub(crate) fn set_hotkey(&mut self, action: &'static str, binding: String) -> bool {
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
            control.reload_hotkeys(self.config.hotkeys.clone());
        }
        if normalized.is_empty() {
            self.set_status("已清除快捷键绑定", true);
        } else {
            self.set_status(format!("快捷键已更新：{normalized}"), true);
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
                    mode.label(),
                    awake_duration_label(duration)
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

    /// 录制自定义快捷键：把下一个按键组合写入配置并结束录制。
    pub(crate) fn capture_hotkey_input(&mut self, ctx: &egui::Context) {
        let Some(action) = self.hotkey_capture else {
            return;
        };
        let mut binding: Option<String> = None;
        let mut cancel = false;
        ctx.input_mut(|i| {
            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    if *key == egui::Key::Escape && !modifiers.ctrl && !modifiers.alt && !modifiers.shift {
                        cancel = true;
                        break;
                    }
                    if let Some(s) = crate::settings::hotkey_from_egui(*modifiers, *key) {
                        binding = Some(s);
                        break;
                    }
                }
            }
        });
        if cancel {
            self.hotkey_capture = None;
            self.set_status("已取消快捷键录制", true);
        } else if let Some(s) = binding {
            self.hotkey_capture = None;
            self.set_hotkey(action, s);
        }
    }

    /// 只应用视觉结果（调色板、DWM 背景与跨线程同步），不写配置、不改偏好。
    fn apply_theme_visual(&mut self, ctx: &egui::Context, mode: ThemeMode) {
        self.theme = mode;
        self.glass_supported =
            winutil::apply_glass_backdrop(true, mode == ThemeMode::Dark);
        self.palette = Palette::for_mode(mode).with_liquid(self.glass_supported);
        crate::theme::apply(ctx, &self.palette);
        self.theme_sync
            .set(ui_theme_mode(mode), self.glass_supported, self.glass_supported);
        self.launcher_dirty = true;
        ctx.request_repaint();
    }

    /// 切换主题偏好并立即生效；`persist` 为 false 用于系统主题变化触发的自动跟随，
    /// 此时保留配置中的 `system` 不变，也不覆盖状态栏提示。
    pub(crate) fn set_theme_preference(
        &mut self,
        ctx: &egui::Context,
        pref: ThemePreference,
        persist: bool,
    ) {
        self.theme_pref = pref;
        let mode = pref.resolve(self.system_light);
        self.apply_theme_visual(ctx, mode);
        if persist {
            self.config.theme = pref.as_str().to_string();
            let _ = self.persist_config();
            let text = match pref {
                ThemePreference::System => {
                    format!("已切换为跟随系统主题（当前{}）", mode.label())
                }
                _ => format!("已切换为{}主题", mode.label()),
            };
            self.set_status(text, true);
        }
        self.run_search();
    }

    /// 顶栏/托盘/热键切换主题：以当前解析后的主题为准切到相反的固定主题，
    /// 避免跟随系统模式下点击后立即又被系统主题“拉回去”。
    pub(crate) fn toggle_theme(&mut self, ctx: &egui::Context) {
        let pref = match self.theme.toggle() {
            ThemeMode::Dark => ThemePreference::Dark,
            ThemeMode::Light => ThemePreference::Light,
        };
        self.set_theme_preference(ctx, pref, true);
    }

    /// 接收系统主题变化通知：仅在偏好为“跟随系统”时自动切换，其他偏好只记录状态。
    pub(crate) fn apply_system_theme(&mut self, ctx: &egui::Context, system_light: bool) {
        if self.system_light == system_light {
            return;
        }
        self.system_light = system_light;
        if self.theme_pref == ThemePreference::System {
            let mode = self.theme_pref.resolve(self.system_light);
            self.apply_theme_visual(ctx, mode);
            self.run_search();
            self.set_status(format!("已跟随系统主题切换为{}主题", mode.label()), true);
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
            palette: craftools_ui::Palette::for_mode(ui_theme_mode(self.theme))
                .with_liquid(self.glass_supported),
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
    }

    pub(crate) fn start_in_settings(&mut self, ctx: &egui::Context) {
        self.open_settings();
        self.show_window(ctx);
    }

    /// 从设置页返回启动器：隐藏设置窗口并重新显示原生启动器。
    pub(crate) fn go_launcher(&mut self, ctx: &egui::Context) {
        self.view = View::Launcher;
        self.focus_search = true;
        self.list_mode = false;
        self.window_visible = true;
        self.hide_pending = None;
        // 等下一帧实际观测到前台窗口后再允许失焦自动隐藏，避免窗口尚未完成置前时误收起。
        self.window_focused = false;
        self.window_alpha = 1.0;
        winutil::hide_main_window();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.sync_launcher_model();
        self.launcher_dirty = false;
        if let Some(handle) = &self.launcher_window {
            handle.bridge.request_show(true);
        }
        ctx.request_repaint();
    }

    /// 重新唤起启动器：清空上一次查询/结果并聚焦输入框，避免新输入追加在旧查询后。
    pub(crate) fn show_launcher_fresh(&mut self, ctx: &egui::Context) {
        self.view = View::Launcher;
        self.clear_last_search();
        self.focus_search = true;
        self.list_mode = false;
        self.show_window(ctx);
    }

    pub(crate) fn hide_window(&mut self, ctx: &egui::Context) {
        if self.closing || !self.window_visible {
            return;
        }
        self.window_visible = false;
        self.window_focused = false;
        self.note_inline_editor = None;
        // 独立预览窗口随启动器一起隐藏；即使保留上次搜索结果也不应留下孤立预览窗。
        self.preview_open = false;
        self.preview.clear();
        if !self.config.keep_last_results {
            self.clear_last_search();
        }
        // 原生立即隐藏避免收起闪现；同时同步 winit 视口可见状态，否则 eframe 仍认为窗口
        // 可见：首帧会重新显示空白灰窗，隐藏后热键/托盘事件也难以及时驱动重绘与退出。
        self.window_alpha = 0.0;
        self.hide_pending = None;
        match self.view {
            View::Launcher => {
                if let Some(handle) = &self.launcher_window {
                    handle.bridge.request_hide();
                }
            }
            View::Settings => {
                winutil::hide_main_window();
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
        self.launcher_dirty = true;
    }

    /// 清空上一次的查询与结果（关闭“保留上一次搜索结果”时在隐藏窗口时调用）。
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

    pub(crate) fn show_window(&mut self, ctx: &egui::Context) {
        self.window_visible = true;
        self.hide_pending = None;
        // 新视图刚显示、尚未获得前台焦点时不触发失焦自动隐藏。
        self.window_focused = false;
        match self.view {
            View::Launcher => {
                // 启动器由独立原生窗口承载：eframe 窗口保持隐藏，并同步最新快照后显示原生窗口。
                self.window_alpha = 1.0;
                winutil::hide_main_window();
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.sync_launcher_model();
                self.launcher_dirty = false;
                if let Some(handle) = &self.launcher_window {
                    handle.bridge.request_show(true);
                }
            }
            View::Settings => {
                if let Some(handle) = &self.launcher_window {
                    handle.bridge.request_hide();
                }
                winutil::show_main_window();
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        ctx.request_repaint();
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
        let p = self.palette.clone();
        self.items = launcher::query_items(
            &q,
            self.category,
            self.engine.as_deref(),
            &self.apps,
            &self.config.bookmarks,
            &self.notes,
            &p,
            200,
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
                self.apps = launcher::load_app_entries();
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

    fn open_path(&mut self, ctx: &egui::Context, path: &std::path::Path) {
        match winutil::shell_open(path) {
            Ok(()) => {
                self.set_status(format!("已打开: {}", path.display()), true);
                self.hide_window(ctx);
            }
            Err(e) => self.set_status(format!("打开失败: {e:#}"), false),
        }
    }

    fn reveal_path(&mut self, ctx: &egui::Context, path: &std::path::Path) {
        match winutil::reveal_in_explorer(path) {
            Ok(()) => {
                self.set_status(format!("已定位: {}", path.display()), true);
                self.hide_window(ctx);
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

    pub(crate) fn execute_item(&mut self, ctx: &egui::Context, idx: usize) {
        let Some(item) = self.items.get(idx).cloned() else {
            return;
        };
        if let Some(cmd) = item.command {
            self.execute_command(ctx, cmd);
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
                            self.hide_window(ctx);
                        }
                    }
                }
            }
            return;
        }
        if let Some(text) = item.clipboard_text.clone() {
            if self.copy_text_value(&text, "已复制计算结果") {
                self.hide_window(ctx);
            }
            return;
        }
        if item.kind == launcher::ItemKind::App {
            if let Some(aumid) = launcher::aumid_from_path(&item.path) {
                match winutil::activate_aumid(aumid) {
                    Ok(()) => {
                        self.set_status(format!("已启动应用: {}", item.name), true);
                        self.hide_window(ctx);
                    }
                    Err(e) => self.set_status(format!("启动应用失败: {e:#}"), false),
                }
                return;
            }
        }
        self.open_path(ctx, &item.path);
    }

    /// 复制文本到剪贴板并反馈；成功返回 true。
    pub(crate) fn copy_text_value(&mut self, text: &str, what: &str) -> bool {
        match winutil::copy_text_to_clipboard(text) {
            Ok(()) => {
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
                let verb = if pinned { "已置顶为笔记" } else { "已保存为笔记" };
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
            focus_text: true,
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

    pub(crate) fn reveal_item(&mut self, ctx: &egui::Context, idx: usize) {
        if let Some(item) = self.items.get(idx).cloned() {
            if item.kind == launcher::ItemKind::File {
                self.reveal_path(ctx, &item.path);
            }
        }
    }

    fn execute_command(&mut self, ctx: &egui::Context, cmd: CommandId) {
        match cmd {
            CommandId::Screenshot => self.handle_event(ctx, AppEvent::Screenshot),
            CommandId::Pin => self.handle_event(ctx, AppEvent::PinClipboard),
            CommandId::Record => self.handle_event(ctx, AppEvent::ToggleRecord),
            CommandId::Awake => self.handle_event(ctx, AppEvent::ToggleAwake),
            CommandId::Settings => self.handle_event(ctx, AppEvent::OpenSettings),
            CommandId::Theme => self.toggle_theme(ctx),
            CommandId::Rebuild => self.rebuild_index(),
            CommandId::Update => self.start_update_check(),
            CommandId::Quit => self.handle_event(ctx, AppEvent::Quit),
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

    pub(crate) fn handle_event(&mut self, ctx: &egui::Context, ev: AppEvent) {
        match ev {
            AppEvent::ToggleSearch => {
                if self.window_visible && self.window_focused && self.view == View::Launcher {
                    self.hide_window(ctx);
                } else {
                    self.show_launcher_fresh(ctx);
                }
            }
            AppEvent::TrayLeftClick => {
                // 托盘左键动作由配置决定；默认唤起启动器并清空旧输入。
                match self.config.tray_click_action.as_str() {
                    "settings" => {
                        self.open_settings();
                        self.show_window(ctx);
                    }
                    "screenshot" => self.handle_event(ctx, AppEvent::Screenshot),
                    "pin" => self.handle_event(ctx, AppEvent::PinClipboard),
                    "record" => self.handle_event(ctx, AppEvent::ToggleRecord),
                    "awake" => self.handle_event(ctx, AppEvent::ToggleAwake),
                    "theme" => self.handle_event(ctx, AppEvent::ToggleTheme),
                    "rebuild" => self.handle_event(ctx, AppEvent::RebuildIndex),
                    "update" => self.handle_event(ctx, AppEvent::CheckUpdate),
                    _ => self.show_launcher_fresh(ctx),
                }
            }
            AppEvent::OpenSettings => {
                self.open_settings();
                self.show_window(ctx);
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
            AppEvent::ToggleTheme => self.toggle_theme(ctx),
            AppEvent::SystemThemeChanged { light } => self.apply_system_theme(ctx, light),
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
                craftools_core::log_info!("Craftools 退出");
                // 隐藏窗口下 eframe 的 CloseRequested 还需额外一帧且不保证派发；清理已完成，直接退出。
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
                    self.open_record_manager(ctx, info.output_path.clone(), info.duration_secs, info.frames);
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
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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
                mode.label(),
                awake_duration_label(minutes)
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

    pub(crate) fn handle_launcher_keys(&mut self, ctx: &egui::Context) {
        if self.note_inline_editor.is_some() {
            // 笔记内嵌编辑期间键盘输入完全交给编辑框：仅响应 Ctrl+Enter 保存与 Esc 取消，
            // 不触发结果导航、打开或隐藏窗口。
            let (save, cancel) = ctx.input_mut(|i| {
                let save = i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter);
                let cancel = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
                (save, cancel)
            });
            if save {
                let _ = self.commit_inline_note_editor();
            } else if cancel {
                self.cancel_note_editor();
            }
            return;
        }
        let search_id = egui::Id::new(SEARCH_INPUT_ID);
        let input_focused = ctx.memory(|m| m.has_focus(search_id));
        // 中文 IME 组合期间：空格用于选词、回车用于上屏，绝不能被启动器当作快捷键消费。
        let ime_commit = ctx.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::Ime(egui::ImeEvent::Commit(_))))
        });
        if ime_commit {
            self.ime_commit_at = Some(Instant::now());
        }
        let recent_commit = self
            .ime_commit_at
            .map(|t| t.elapsed() < Duration::from_millis(180))
            .unwrap_or(false);
        let ime_composing = winutil::is_ime_composing()
            || ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))));
        let ime_active = ime_composing || recent_commit;
        let space_for_preview = (self.list_mode || !input_focused) && !ime_active;

        let mut down = false;
        let mut up = false;
        let mut pgdn = false;
        let mut pgup = false;
        let mut enter = false;
        let mut ctrl_enter = false;
        let mut copy_path = false;
        let mut esc = false;
        let mut space = false;
        let mut tab = false;
        ctx.input_mut(|i| {
            if ime_composing {
                // 中文 IME 组合/上屏期间 Enter 属于输入法：吞掉按键事件避免 TextEdit
                // 因回车失焦（焦点丢失后列表接管按键并选中第一项），但绝不触发打开动作。
                let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
                let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
                return;
            }
            let ctrl_shift = egui::Modifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            };
            copy_path = i.consume_key(ctrl_shift, egui::Key::C);
            if recent_commit {
                // 上屏后的短暂保护窗口：即使 Enter 分帧到达也不执行首项、不使输入框失焦。
                let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
                let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
            } else {
                ctrl_enter = i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter);
                enter = i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                tab = i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
                if space_for_preview {
                    space = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
                }
            }
            esc = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            down = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
            up = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
            pgdn = i.consume_key(egui::Modifiers::NONE, egui::Key::PageDown);
            pgup = i.consume_key(egui::Modifiers::NONE, egui::Key::PageUp);
        });

        if esc {
            self.hide_window(ctx);
            return;
        }

        let n = self.items.len();
        if n == 0 {
            return;
        }
        let page = 8usize;
        if down || up || pgdn || pgup {
            self.list_mode = true;
        }
        if down {
            self.selected = (self.selected + 1).min(n - 1);
            self.scroll_to_selected = true;
        }
        if up {
            self.selected = self.selected.saturating_sub(1);
            self.scroll_to_selected = true;
        }
        if pgdn {
            self.selected = (self.selected + page).min(n - 1);
            self.scroll_to_selected = true;
        }
        if pgup {
            self.selected = self.selected.saturating_sub(page);
            self.scroll_to_selected = true;
        }
        if tab {
            self.preview_open = !self.preview_open;
        }
        if space {
            self.preview_open = !self.preview_open;
        }
        if copy_path {
            if let Some(item) = self.items.get(self.selected).cloned() {
                if item.kind == launcher::ItemKind::File {
                    self.copy_path(&item.path);
                }
            }
        }
        if enter || ctrl_enter {
            if ctrl_enter {
                self.reveal_item(ctx, self.selected);
            } else {
                self.execute_item(ctx, self.selected);
            }
        }
    }
}

impl eframe::App for CraftoolsApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // eframe 0.32 首帧渲染后会强制 winit set_visible(true)，忽略 with_visible(false)。
        // 在首帧同时原生隐藏并发送 Visible(false)：egui-winit 会在 post_rendering 之后处理
        // 视口命令，使最终隐藏状态与 winit 同步，不会留下无内容的灰色半透明空窗。
        // 窗口过程钩子拦截首帧的显示请求，屏幕外停放作为兜底，保证首帧不会闪现到屏幕。
        if self.first_frame {
            self.first_frame = false;
            winutil::park_main_window_offscreen();
            winutil::hide_main_window();
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        let mut had_event = false;
        while let Ok(ev) = self.events_rx.try_recv() {
            had_event = true;
            self.handle_event(ctx, ev);
        }
        if had_event {
            self.launcher_dirty = true;
        }
        let launcher_cmds = self
            .launcher_window
            .as_ref()
            .map(|h| h.bridge.take_commands())
            .unwrap_or_default();
        if !launcher_cmds.is_empty() {
            self.launcher_dirty = true;
            for cmd in launcher_cmds {
                self.handle_launcher_command(ctx, cmd);
            }
        }

        // 自定义拖动：每帧按鼠标位移移动窗口，避免系统模态移动循环阻塞重绘导致卡顿。
        let dragging = winutil::tick_window_drag();
        let preview_dragging = winutil::tick_preview_window_drag();
        if dragging || preview_dragging {
            ctx.request_repaint();
        }

        // 窗口出现/消失动画：16ms 步进推进透明度；淡出结束后才真正隐藏窗口。
        let dt = ctx.input(|i| i.stable_dt).min(0.05);
        if self.window_visible && self.hide_pending.is_none() {
            if self.window_alpha < 1.0 {
                self.window_alpha =
                    (self.window_alpha + dt / crate::glass::tokens::MOTION_BASE).min(1.0);
                ctx.request_repaint();
            }
        } else if self.hide_pending.is_some() {
            let fade_secs = 0.12;
            self.window_alpha = (self.window_alpha - dt / fade_secs).max(0.0);
            if self.window_alpha <= 0.001 {
                self.window_alpha = 0.0;
                self.hide_pending = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                ctx.request_repaint();
            }
        }

        // Toast 过期后清除，避免空闲时持续以较高频率重绘。
        if let Some(m) = &self.status_msg {
            if m.at.elapsed() > Duration::from_millis(5400) {
                self.status_msg = None;
                self.launcher_dirty = true;
            }
        }

        // 窗口尺寸变化（拖动/最大化/还原）后重设圆角区域。
        let chrome_size = ctx.screen_rect().size();
        if self.last_chrome_size != Some(chrome_size) {
            self.last_chrome_size = Some(chrome_size);
            winutil::refresh_window_chrome(self.theme == ThemeMode::Dark);
        }

        // 透明窗口在锁屏/远程桌面等合成场景下可能被系统持续触发重绘，
        // 空闲时限流约 15fps；有输入事件、动画（上一帧已请求立即重绘）或滚轮平滑
        // 滚动在途时全速响应，避免拖慢悬停过渡与列表滚动。
        let repaint_in_flight = ctx.requested_repaint_last_pass();
        let (has_events, scrolling) = ctx.input(|i| {
            (
                !i.events.is_empty(),
                i.smooth_scroll_delta != egui::Vec2::ZERO || i.raw_scroll_delta != egui::Vec2::ZERO,
            )
        });
        if should_idle_throttle(dragging, repaint_in_flight, has_events, scrolling) {
            let min_gap = Duration::from_millis(66);
            let wait = min_gap.saturating_sub(self.last_paint.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        self.last_paint = Instant::now();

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

        // 失焦自动隐藏：直接查询 Win32 前台窗口，避免 winit 激活状态在外部
        // ShowWindow/SetForegroundWindow 唤起后不同步导致永远判定为“未失焦”。
        // 预览窗口在部分系统环境下仍可能被点击激活，这里立即把键盘焦点交还启动器，
        // 保证点击/拖拽预览不会中断上下键选择与搜索输入。
        if self.window_visible && !self.closing && winutil::preview_window_is_foreground() {
            winutil::focus_main_window();
        }
        let focused = winutil::main_window_is_foreground();
        if self.window_visible
            && self.window_focused
            && !focused
            && !self.closing
        {
            self.hide_window(ctx);
        }
        self.window_focused = focused;

        match self.view {
            View::Launcher => {
                // 原生启动器在独立线程处理键盘与 IME；隐藏的 eframe 窗口不再消费启动器按键。
                if !self.closing && self.launcher_window.is_none() {
                    self.handle_launcher_keys(ctx);
                }
            }
            View::Settings => {
                if !self.closing {
                    if self.hotkey_capture.is_some() {
                        self.capture_hotkey_input(ctx);
                    } else {
                        let esc =
                            ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
                        if esc {
                            self.go_launcher(ctx);
                        }
                    }
                }
            }
        }

        crate::ui::render(self, ctx, frame);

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

        let scanning = self.engine.as_ref().map(|e| e.stats().scanning).unwrap_or(false);
        let window_animating =
            self.hide_pending.is_some() || (self.window_visible && self.window_alpha < 1.0);
        let toast_animating = self
            .status_msg
            .as_ref()
            .map(|m| {
                let age = m.at.elapsed().as_millis() as u64;
                !(240..=4980).contains(&age)
            })
            .unwrap_or(false);
        let delay = if window_animating || toast_animating {
            Duration::from_millis(16)
        } else if scanning {
            Duration::from_millis(200)
        } else if self.status_msg.is_some() {
            Duration::from_millis(400)
        } else {
            Duration::from_millis(800)
        };
        ctx.request_repaint_after(delay);
    }

    /// 清屏用完全透明色：整窗玻璃底板由 `theme::paint_window_glass` 以圆角形状绘制，
    /// 圆角外保持透明透出桌面，玻璃底色本身使用调色板的低不透明度预乘 RGBA。
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(mut w) = self.launcher_window.take() {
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
        launcher::ItemKind::App => (K::Other, G::App),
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

pub fn build_engine(config: &AppConfig) -> anyhow::Result<Arc<SearchEngine>> {
    let opts = build_index_options(config);
    let engine = Arc::new(SearchEngine::open(opts)?);
    engine.start();
    Ok(engine)
}

/// 将系统字体文件只读映射为 `'static` 字节切片：字体数据属于文件后备页，不计入任务管理器
/// 的专用工作集；映射视图在进程生命周期内不解除（退出时系统自动回收）。`FontData::from_static`
/// 让 epaint 走 `FontRef` 借用路径，避免 `FontData::from_owned` 再克隆一份 `FontVec`
/// 造成字体内存翻倍（实测 msyh.ttc 约 18.8 MB → 原实现约 37.6 MB 私有常驻）。
fn map_font_static(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY,
    };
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

/// 优先使用只读文件映射；映射失败时回退为读取到内存并泄漏为 `'static`（仍只保留一份字节）。
fn load_static_font(path: &std::path::Path) -> Option<&'static [u8]> {
    if let Some(mapped) = map_font_static(path) {
        return Some(mapped);
    }
    let bytes = std::fs::read(path).ok()?;
    Some(Box::leak(bytes.into_boxed_slice()))
}

pub(crate) fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = ["msyh.ttc", "msyhbd.ttc", "simhei.ttf", "simsun.ttc"];
    let mut loaded_name: Option<&str> = None;
    for name in candidates {
        let path = std::path::Path::new("C:\\Windows\\Fonts").join(name);
        let Some(bytes) = load_static_font(&path) else {
            continue;
        };
        if !looks_like_font(bytes) {
            continue;
        }
        fonts.font_data.insert(
            "cjk".to_owned(),
            Arc::new(egui::FontData::from_static(bytes)),
        );
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("cjk".to_owned());
        }
        loaded_name = Some(name);
        break;
    }
    match loaded_name {
        Some(name) => {
            ctx.set_fonts(fonts);
            craftools_core::log_info!("已加载中文字体: {name}");
        }
        None => {
            craftools_core::log_warn!("未找到可用的系统 CJK 字体，中文可能显示为方块");
        }
    }
}

/// 空闲限流判定：只有在没有拖动、没有在途立即重绘请求（动画/平滑滚动）、没有输入事件
/// 且当前帧没有滚动增量时才把空闲帧压到约 15fps；其余情况全速渲染保证跟手。
pub(crate) fn should_idle_throttle(
    dragging: bool,
    repaint_in_flight: bool,
    has_events: bool,
    scrolling: bool,
) -> bool {
    !dragging && !repaint_in_flight && !has_events && !scrolling
}

fn looks_like_font(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    let tag = &bytes[0..4];
    tag == b"ttcf"
        || tag == b"OTTO"
        || tag == b"true"
        || (bytes[0] == 0x00 && bytes[1] == 0x01 && bytes[2] == 0x00 && bytes[3] == 0x00)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_font_is_mapped_readonly_as_static_slice() {
        let path = std::path::Path::new("C:\\Windows\\Fonts\\msyh.ttc");
        if !path.exists() {
            return;
        }
        let len = std::fs::metadata(path).expect("font metadata").len() as usize;
        let mapped = map_font_static(path).expect("mmap system font");
        assert_eq!(mapped.len(), len);
        assert!(looks_like_font(mapped), "mapped bytes must keep the font header");
    }

    #[test]
    fn idle_throttle_skips_when_scrolling_or_animating_and_applies_only_when_idle() {
        // 完全空闲才限流到约 15fps。
        assert!(should_idle_throttle(false, false, false, false));
        // 悬停颜色过渡进行中（上一帧已请求立即重绘）不限流。
        assert!(!should_idle_throttle(false, true, false, false));
        // 滚轮平滑滚动在途不限流。
        assert!(!should_idle_throttle(false, false, false, true));
        // 有输入事件或正在拖动窗口不限流。
        assert!(!should_idle_throttle(false, false, true, false));
        assert!(!should_idle_throttle(true, false, false, false));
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
