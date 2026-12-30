//! 主启动器窗口（原生 D2D/DComp 窗口）：顶栏、搜索框、分类胶囊、置顶笔记、空状态快捷入口、
//! 结果列表、笔记内嵌编辑、状态栏与 Toast。
//!
//! 设计取舍：
//! - 该窗口是独立原生窗口（标题 `Craftools · 启动器`），由应用主循环通过 [`LauncherBridge`]
//!   推送只读视图快照并收取用户命令。搜索、索引与文件操作仍留在应用线程，避免把索引引擎与
//!   录屏/截图状态搬进 UI crate；原生线程只负责绘制、编辑框与命中测试。
//! - 窗口隐藏时不销毁，常驻托盘；显示/隐藏/聚焦通过原子标志与 `Thread::unpark` 通知窗口线程，
//!   隐藏期间不轮询、不重绘。
//! - 文本输入复用阶段 2 的 `TextEditor`（单行搜索、多行笔记编辑），IME 组合串在组合期间不触发
//!   Enter/Space/Tab 等启动器快捷键；Ctrl+Enter 定位文件、Ctrl+Shift+C 复制路径与旧 egui 行为一致。
//! - 结果行与应用格子优先绘制系统 Shell 图标（文件取默认打开应用图标、应用取快捷方式/自身图标），
//!   提取失败时回退到统一 `IconSlot` 登记表里的 SVG 字形；品牌 Logo 直接绘制内嵌的多分辨率 PNG。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_C, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
    VK_UP,
};

use crate::color::Color;
use crate::editor::{EditorOptions, TextEditor};
use crate::gallery::draw_wallpaper_bitmap;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{IconCache, IconSlot, ShellIconRef};
use crate::input::{CursorKind, FrameInput, InputEvent};
use crate::material::Material;
use crate::palette::Palette;
use crate::theme_sync::{ThemeSnapshot, ThemeSync};
use crate::tokens;
use crate::ui::{Rect, TextAlign, Ui, UiState, WidgetId};
use crate::widgets::{flow_layout, BadgeTone, ButtonStyle};
use crate::window::{WindowHandler, WindowHost, WindowOptions};

const NORMAL: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(400);
const SEMI: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(600);

/// 原生启动器窗口标题；应用 `winutil` 以该标题查找窗口用于前台判定与预览定位。
pub const LAUNCHER_WINDOW_TITLE: &str = "Craftools · 启动器";
pub const DEFAULT_WIDTH: f32 = 860.0;
pub const DEFAULT_HEIGHT: f32 = 580.0;
pub const MIN_WIDTH: f32 = 640.0;
pub const MIN_HEIGHT: f32 = 420.0;
pub const PAD: f32 = 12.0;
pub const TOP_BAR_H: f32 = 44.0;
pub const SEARCH_H: f32 = 48.0;
pub const STATUS_H: f32 = 26.0;
pub const ROW_H: f32 = 42.0;
pub const ROW_GAP: f32 = 2.0;
/// 顶部可拖动区域高度与右侧图标按钮区宽度（与 WindowHost 的 WM_NCHITTEST 配合）。
pub const DRAG_BAND: f32 = 50.0;
pub const DRAG_EXCLUDE_RIGHT: f32 = 248.0;

/// 启动器分类（与 app `launcher::Category` 对应）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LauncherCategory {
    #[default]
    All,
    Files,
    Apps,
    Commands,
    Bookmarks,
    Notes,
}

impl LauncherCategory {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Files,
        Self::Apps,
        Self::Commands,
        Self::Bookmarks,
        Self::Notes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Files => "文件",
            Self::Apps => "应用",
            Self::Commands => "命令",
            Self::Bookmarks => "书签",
            Self::Notes => "笔记",
        }
    }

    pub fn icon_slot(self, active: bool) -> IconSlot {
        match self {
            Self::All => {
                if active {
                    IconSlot::PillAllActive
                } else {
                    IconSlot::PillAll
                }
            }
            Self::Files => IconSlot::PillFile,
            Self::Apps => IconSlot::PillApp,
            Self::Commands => IconSlot::PillCommand,
            Self::Bookmarks => IconSlot::PillBookmark,
            Self::Notes => {
                if active {
                    IconSlot::PillNotesActive
                } else {
                    IconSlot::PillNotes
                }
            }
        }
    }
}

/// 结果行图标语义（由 app 根据文件扩展名/条目类型映射到统一图标槽位）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LauncherGlyph {
    Folder,
    #[default]
    File,
    Doc,
    Image,
    Video,
    Code,
    Archive,
    App,
    Command,
    Bookmark,
    Note,
    Calculator,
}

impl LauncherGlyph {
    pub fn icon_slot(self) -> IconSlot {
        match self {
            Self::Folder => IconSlot::RowFolder,
            Self::File => IconSlot::RowFile,
            Self::Doc => IconSlot::RowDoc,
            Self::Image => IconSlot::RowImage,
            Self::Video => IconSlot::RowVideo,
            Self::Code => IconSlot::RowCode,
            Self::Archive => IconSlot::RowArchive,
            Self::App => IconSlot::RowApp,
            Self::Command => IconSlot::RowCommand,
            Self::Bookmark => IconSlot::RowBookmark,
            Self::Note => IconSlot::RowNote,
            Self::Calculator => IconSlot::RowCalculator,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowKind {
    #[default]
    Other,
    File,
    Note,
    Calculator,
    App,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowAction {
    Open,
    Reveal,
    Copy,
    Pin,
    Edit,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LauncherRow {
    pub kind: RowKind,
    pub glyph: LauncherGlyph,
    pub name: String,
    pub detail: String,
    pub size: String,
    pub time: String,
    pub previewable: bool,
    pub pinned: bool,
    /// 系统 Shell 图标来源；None 或提取失败时回退到 `glyph` 对应的 SVG 图标。
    pub shell_icon: Option<ShellIconRef>,
}

/// 主界面「常用 / 最近」快捷区的一个格子（复用顶部应用格子布局：图标在上、名称在下）。
/// `key` 是应用侧常用命中统计键，点击时原样回传给应用解析并执行。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LauncherQuickTile {
    pub key: String,
    pub row: LauncherRow,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PinnedNoteView {
    pub id: u64,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatusBadge {
    pub text: String,
    pub tone: BadgeTone,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatusLine {
    pub text: String,
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NoteEditorView {
    pub id: u64,
    pub text: String,
    pub description: String,
    pub pinned: bool,
}

/// 启动器视图快照：应用在主线程构建并通过 [`LauncherBridge`] 发布。
#[derive(Clone, Debug, Default)]
pub struct LauncherModel {
    pub version: String,
    pub query: String,
    pub category: LauncherCategory,
    pub items: Vec<LauncherRow>,
    /// 空查询主界面顶部「常用」快捷行（按累计命中次数排序）；空表示隐藏该行。
    pub frequent_items: Vec<LauncherQuickTile>,
    /// 空查询主界面顶部「最近」快捷行（按最近打开/执行排序）；空表示隐藏该行。
    pub recent_items: Vec<LauncherQuickTile>,
    pub selected: usize,
    /// 每次应用要求聚焦搜索框时递增；启动器据此重置选区、列表模式并聚焦输入框。
    pub focus_search_nonce: u64,
    pub last_search_us: u64,
    pub engine_error: Option<String>,
    /// 空查询且分类为「笔记」：展示全部笔记列表而非空状态。
    pub notes_listing: bool,
    pub pinned_notes: Vec<PinnedNoteView>,
    pub recording: bool,
    pub awake: bool,
    pub status_badges: Vec<StatusBadge>,
    /// 状态栏统计摘要（条目/缓存/内存/已排除），以弱化文本单行展示，避免多个徽章并排显拥挤。
    pub status_summary: String,
    /// 状态栏右侧的本地日期时间（`YYYY-MM-DD HH:MM`），空串时不显示。
    pub clock: String,
    pub scanning: bool,
    /// 0..=1，扫描进度（无总数时为 0）。
    pub scan_progress: f32,
    pub status: Option<StatusLine>,
    pub note_editor: Option<NoteEditorView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickAction {
    Screenshot,
    Pin,
    Record,
    Awake,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopAction {
    Close,
    Settings,
    Theme,
    Record,
    Pin,
    Screenshot,
    Awake,
}

/// 启动器 → 应用命令。
#[derive(Clone, Debug, PartialEq)]
pub enum LauncherCommand {
    QueryChanged(String),
    CategorySelected(LauncherCategory),
    FillQuery(String),
    SelectItem(usize),
    ActivateQuick { key: String },
    ActivateItem(usize),
    RevealItem(usize),
    RowAction { index: usize, action: RowAction },
    CopySelectedPath,
    TogglePreview,
    SaveQueryAsNote,
    SaveQueryAsPinnedNote,
    ClearQuery,
    UnpinNote(u64),
    QuickAction(QuickAction),
    TopAction(TopAction),
    RequestHide,
    NoteEditorText(String),
    NoteEditorDescription(String),
    NoteEditorSave,
    NoteEditorCancel,
}

// ---------- 控件 id ----------

pub fn search_id() -> WidgetId {
    WidgetId::new("launcher_search")
}

fn clear_search_id() -> WidgetId {
    WidgetId::new("launcher_search_clear")
}
fn save_note_id() -> WidgetId {
    WidgetId::new("launcher_save_note")
}
fn save_pinned_id() -> WidgetId {
    WidgetId::new("launcher_save_pinned")
}
fn top_action_id(action: TopAction) -> WidgetId {
    WidgetId::new(&format!("launcher_top_{action:?}"))
}
fn category_id(cat: LauncherCategory) -> WidgetId {
    WidgetId::new(&format!("launcher_cat_{cat:?}"))
}
fn pinned_note_id(id: u64) -> WidgetId {
    WidgetId::new(&format!("launcher_pinned_{id}"))
}
fn quick_action_id(action: QuickAction) -> WidgetId {
    WidgetId::new(&format!("launcher_quick_{action:?}"))
}
pub fn row_id(index: usize) -> WidgetId {
    WidgetId::new(&format!("launcher_row_{index}"))
}
pub fn app_tile_id(index: usize) -> WidgetId {
    WidgetId::new(&format!("launcher_app_tile_{index}"))
}
fn quick_tile_id(tag: &str, index: usize) -> WidgetId {
    WidgetId::new(&format!("launcher_quick_tile_{tag}_{index}"))
}
fn row_action_id(index: usize, action: RowAction) -> WidgetId {
    WidgetId::new(&format!("launcher_row_{index}_{action:?}"))
}
pub fn results_scroll_id() -> WidgetId {
    WidgetId::new("launcher_results_scroll")
}
pub fn empty_scroll_id() -> WidgetId {
    WidgetId::new("launcher_empty_scroll")
}
pub fn note_text_id() -> WidgetId {
    WidgetId::new("launcher_note_text")
}
pub fn note_desc_id() -> WidgetId {
    WidgetId::new("launcher_note_desc")
}
fn note_save_id() -> WidgetId {
    WidgetId::new("launcher_note_save")
}
fn note_cancel_id() -> WidgetId {
    WidgetId::new("launcher_note_cancel")
}

/// 启动器本地界面状态（文本编辑器、选区、待发命令）。
pub struct LauncherState {
    pub editor: TextEditor,
    pub note_text_editor: TextEditor,
    pub note_desc_editor: TextEditor,
    pub applied_note_id: Option<u64>,
    pub applied_focus_nonce: u64,
    pub selected: usize,
    pub list_mode: bool,
    pub scroll_to_selected: bool,
    /// 本地刚输入但应用快照尚未回显的查询，避免旧快照覆盖正在输入的内容。
    pub pending_query: Option<String>,
    pub pending_selection: Option<usize>,
    pub ime_commit_at: Option<Instant>,
    pub commands: Vec<LauncherCommand>,
    pub last_search_rect: Rect,
    pub last_row_rects: Vec<Rect>,
    pub last_app_rects: Vec<Rect>,
    pub last_list_viewport: Rect,
    /// 当前帧可见条目在 `LauncherModel::items` 中的原始下标顺序（应用格子在前，列表在后），
    /// 键盘导航与点击都以该顺序为准，隐藏的超额应用不参与导航。
    pub visible_items: Vec<usize>,
    /// `visible_items` 前缀中应用格子的数量：`visible_items[..visible_app_count]` 为顶部一行应用。
    pub visible_app_count: usize,
    /// 最近一次选中的应用格子原始下标，从列表首项按上键时回到它，而不是丢回第一个应用。
    pub last_app_selected: Option<usize>,
}

impl Default for LauncherState {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherState {
    pub fn new() -> Self {
        Self {
            editor: TextEditor::new(),
            note_text_editor: TextEditor::new(),
            note_desc_editor: TextEditor::new(),
            applied_note_id: None,
            applied_focus_nonce: 0,
            selected: 0,
            list_mode: false,
            scroll_to_selected: false,
            pending_query: None,
            pending_selection: None,
            ime_commit_at: None,
            commands: Vec::new(),
            last_search_rect: Rect::default(),
            last_row_rects: Vec::new(),
            last_app_rects: Vec::new(),
            last_list_viewport: Rect::default(),
            visible_items: Vec::new(),
            visible_app_count: 0,
            last_app_selected: None,
        }
    }

    /// 条目下标是否位于当前帧顶部应用格子行。
    pub fn is_visible_app(&self, index: usize) -> bool {
        self.visible_app_count <= self.visible_items.len()
            && self.visible_items[..self.visible_app_count].contains(&index)
    }

    /// 当前选中项是否位于顶部应用格子行（左右键此时用于切换应用）。
    pub fn selected_on_app_row(&self) -> bool {
        self.is_visible_app(self.selected)
    }

    pub fn take_commands(&mut self) -> Vec<LauncherCommand> {
        std::mem::take(&mut self.commands)
    }

    fn push(&mut self, cmd: LauncherCommand) {
        self.commands.push(cmd);
    }
}

// ---------- 跨线程桥 ----------

struct BridgeInner {
    model: LauncherModel,
    commands: Vec<LauncherCommand>,
}

/// 应用线程与原生启动器线程之间的共享桥：快照下发、命令上行与窗口显示/聚焦请求。
pub struct LauncherBridge {
    inner: Mutex<BridgeInner>,
    model_gen: AtomicU64,
    visible: AtomicBool,
    focus_serial: AtomicU64,
    shutdown: AtomicBool,
    waiter: Mutex<Option<Thread>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl LauncherBridge {
    pub fn new(
        model: LauncherModel,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(BridgeInner {
                model,
                commands: Vec::new(),
            }),
            model_gen: AtomicU64::new(1),
            visible: AtomicBool::new(false),
            focus_serial: AtomicU64::new(0),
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

    pub fn set_model(&self, model: LauncherModel) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).model = model;
        self.model_gen.fetch_add(1, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn model_generation(&self) -> u64 {
        self.model_gen.load(Ordering::SeqCst)
    }

    pub fn model(&self) -> LauncherModel {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).model.clone()
    }

    pub fn take_commands(&self) -> Vec<LauncherCommand> {
        std::mem::take(&mut self.inner.lock().unwrap_or_else(|p| p.into_inner()).commands)
    }

    fn push_command(&self, cmd: LauncherCommand) {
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

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.visible.store(false, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

// ---------- 绘制 ----------

fn pill_width(ui: &Ui<'_, '_>, label: &str, icon: Option<IconSlot>) -> f32 {
    let tw = ui.measure(label, 12.5, NORMAL);
    let ic = icon
        .map(|slot| crate::icon::icon_def(slot).draw_size() + 5.0)
        .unwrap_or(0.0);
    (tw + 26.0 + ic).max(if icon.is_some() { 56.0 } else { 40.0 })
}

/// 不翻译、从中间省略（用于文件路径）：保留盘符/开头与末尾文件名，超宽时用省略号替换中段，
/// 避免长路径挤压右侧大小/时间列。空间不足时优先保住末尾文件名。
fn elide_middle_raw(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, max_w: f32) -> String {
    elide_middle_with(text, max_w, |s| ui.measure_raw(s, size, weight))
}

/// 从中间省略的纯算法部分：`measure` 返回给定字符串的绘制宽度（像素）。
fn elide_middle_with(text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> String {
    if max_w <= 16.0 || text.is_empty() {
        return String::new();
    }
    if measure(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let ell = '…';
    let ell_w = measure(&ell.to_string());
    let budget = max_w - ell_w;
    if budget <= 0.0 || chars.len() <= 2 {
        return ell.to_string();
    }
    // 先为末尾（文件名）预留约 55% 宽度，其余留给开头（盘符与上层目录）。
    let tail_budget = budget * 0.55;
    let mut tail_lo = 0usize;
    let mut tail_hi = chars.len();
    while tail_lo < tail_hi {
        let mid = (tail_lo + tail_hi).div_ceil(2);
        let probe: String = chars[chars.len() - mid..].iter().collect();
        if measure(&probe) <= tail_budget {
            tail_lo = mid;
        } else {
            tail_hi = mid - 1;
        }
    }
    let tail_n = tail_lo.min(chars.len());
    let tail_text: String = chars[chars.len() - tail_n..].iter().collect();
    let head_budget = (max_w - ell_w - measure(&tail_text)).max(0.0);
    let max_head = chars.len() - tail_n;
    let mut head_lo = 0usize;
    let mut head_hi = max_head;
    while head_lo < head_hi {
        let mid = (head_lo + head_hi).div_ceil(2);
        let probe: String = chars[..mid].iter().collect();
        if measure(&probe) <= head_budget {
            head_lo = mid;
        } else {
            head_hi = mid - 1;
        }
    }
    let mut out: String = chars[..head_lo].iter().collect();
    out.push(ell);
    out.push_str(&tail_text);
    out
}

fn elide(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, max_w: f32) -> String {
    let text = craftools_core::i18n::translate(text);
    elide_raw(ui, text.as_ref(), size, weight, max_w)
}

/// 不翻译、按原文省略（用于文件名、应用名等用户内容）。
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
    if !out.is_empty() || max_w >= 12.0 {
        out.push('…');
    }
    out
}

/// 应用格子每排最大/最小列数：默认窗口宽度下 10 个，最小窗口宽度下自适应为 8 个，
/// 固定只排一行，超出列数的应用不进入列表、需收窄关键词查看。
pub fn app_grid_columns(body_w: f32) -> usize {
    (((body_w + 8.0) / 80.0).floor() as usize).clamp(8, 10)
}

/// 「常用 / 最近」快捷格子的固定宽度、高度、间距与图标尺寸。
/// 格子不随窗口拉伸：图标与格子宽度恒定，窗口变宽时只在同一排多放几个格子，
/// 变窄时少放几个（此前按宽度均分列宽，拉宽窗口会先把格子与图标撑大而不是多容纳条目）。
pub const QUICK_TILE_W: f32 = 72.0;
const QUICK_TILE_H: f32 = 82.0;
const QUICK_TILE_GAP: f32 = 8.0;
const QUICK_ICON_SZ: f32 = 40.0;

/// 按固定格子宽度加间距的步进计算快捷行可容纳的列数，至少 1 列。
pub fn quick_grid_columns(body_w: f32) -> usize {
    (((body_w + QUICK_TILE_GAP) / (QUICK_TILE_W + QUICK_TILE_GAP)).floor() as usize).max(1)
}

/// 当前帧可见条目原始下标：最多 `app_cap` 个应用进入顶部格子，其余应用不显示也不参与键盘导航；
/// 文件、笔记等非应用条目全部保留在下方列表中。
pub fn visible_item_order(items: &[LauncherRow], app_cap: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(items.len());
    let mut shown_apps = 0usize;
    for (i, item) in items.iter().enumerate() {
        if item.kind == RowKind::App {
            if shown_apps < app_cap {
                shown_apps += 1;
                out.push(i);
            }
        } else {
            out.push(i);
        }
    }
    out
}

/// 键盘导航方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDirection {
    Left,
    Right,
    Down,
    Up,
    PageDown,
    PageUp,
}

/// 计算导航键按下后的选中项原始下标。
///
/// 顶部应用格子是一整行而不是一列：选中应用时左右键在应用之间切换，下键/PageDown
/// 直接跳到下方列表第一项（不再逐格穿过同一排应用）；选中列表项时上下/翻页只在非应用
/// 条目间移动，从列表首项按上键回到上次选中的应用（无记录或已不可见时回到首个应用）。
/// 左右键不作用于列表，返回当前项以免抢占搜索框光标移动。
pub fn navigate_selection(
    visible_items: &[usize],
    app_count: usize,
    last_app: Option<usize>,
    selected: usize,
    direction: NavDirection,
    page: usize,
) -> Option<usize> {
    let app_count = app_count.min(visible_items.len());
    let apps = &visible_items[..app_count];
    let list = &visible_items[app_count..];
    if let Some(pos) = apps.iter().position(|&i| i == selected) {
        let next = match direction {
            NavDirection::Left => pos.saturating_sub(1),
            NavDirection::Right => (pos + 1).min(apps.len() - 1),
            NavDirection::Down | NavDirection::PageDown => {
                return Some(list.first().copied().unwrap_or(selected));
            }
            NavDirection::Up | NavDirection::PageUp => pos,
        };
        return Some(apps[next]);
    }
    let Some(pos) = list.iter().position(|&i| i == selected) else {
        return visible_items.first().copied();
    };
    let last = list.len() - 1;
    let next = match direction {
        NavDirection::Down => (pos + 1).min(last),
        NavDirection::Up if pos == 0 => {
            if let Some(app) = last_app.filter(|a| apps.contains(a)) {
                return Some(app);
            }
            return apps.first().copied();
        }
        NavDirection::Up => pos - 1,
        NavDirection::PageDown => (pos + page).min(last),
        NavDirection::PageUp => pos.saturating_sub(page),
        NavDirection::Left | NavDirection::Right => pos,
    };
    Some(list[next])
}

fn row_actions_for(kind: RowKind, pinned: bool) -> Vec<(RowAction, IconSlot, bool)> {
    // (action, icon slot, danger)
    match kind {
        RowKind::Note => vec![
            (RowAction::Copy, IconSlot::RowActionCopy, false),
            (RowAction::Edit, IconSlot::RowActionEdit, false),
            (
                RowAction::Pin,
                IconSlot::RowActionPin,
                false,
            ),
            (RowAction::Delete, IconSlot::RowActionDelete, true),
        ],
        RowKind::Calculator => vec![(RowAction::Copy, IconSlot::RowActionCopy, false)],
        RowKind::File => vec![
            (RowAction::Open, IconSlot::RowActionOpen, false),
            (RowAction::Reveal, IconSlot::RowActionReveal, false),
            (RowAction::Copy, IconSlot::RowActionCopy, false),
        ],
        RowKind::Other | RowKind::App => vec![(RowAction::Open, IconSlot::RowActionOpen, false)],
    }
    .into_iter()
    .map(|(a, slot, danger)| {
        let slot = if a == RowAction::Pin && pinned {
            IconSlot::RowActionPin
        } else {
            slot
        };
        (a, slot, danger)
    })
    .collect()
}

/// 绘制「常用 / 最近」快捷行并返回占用高度：标题行 + 单排格子。
/// 格子使用固定尺寸（`QUICK_TILE_W` × `QUICK_TILE_H`、固定图标 `QUICK_ICON_SZ`），
/// 图标在上、名称在下；每排列数由可用宽度按固定步进算出，窗口越宽显示越多条目。
/// 单击即执行（`ActivateQuick`），不参与搜索结果选区。
#[allow(clippy::too_many_arguments)]
fn draw_quick_tile_row(
    ui: &mut Ui<'_, '_>,
    state: &mut LauncherState,
    p: &Palette,
    x: f32,
    y: f32,
    w: f32,
    tag: &str,
    title: &str,
    tiles: &[LauncherQuickTile],
) -> f32 {
    let header_h = 20.0;
    let gap = QUICK_TILE_GAP;
    let tile_w = QUICK_TILE_W;
    let icon_sz = QUICK_ICON_SZ;
    let tile_h = QUICK_TILE_H;
    let cols = quick_grid_columns(w);
    ui.text_row(
        title,
        x + 2.0,
        y,
        w,
        header_h,
        12.0,
        SEMI,
        p.text_secondary,
        TextAlign::Leading,
    );
    let tiles_y = y + header_h;
    for (k, tile) in tiles.iter().take(cols).enumerate() {
        let rect = Rect::new(x + k as f32 * (tile_w + gap), tiles_y, tile_w, tile_h);
        let it = ui.interact(quick_tile_id(tag, k), rect, true);
        if it.pressed_this_frame {
            ui.state.focus = None;
        }
        if it.hovered {
            ui.state.cursor = CursorKind::Hand;
            let fill = Color::lerp(p.glass.control_hover.top, p.accent, 0.12);
            let stroke = Color::lerp(p.glass.control_active.rim_b, p.accent, 0.45);
            ui.fill_rounded(rect, 12.0, fill);
            ui.stroke_rounded(rect, 12.0, stroke, 1.0);
        }
        let cx = rect.x + tile_w * 0.5;
        let icon_cy = rect.y + 10.0 + icon_sz * 0.5;
        let drew = tile
            .row
            .shell_icon
            .as_ref()
            .map(|icon| ui.shell_icon(icon, cx, icon_cy, icon_sz))
            .unwrap_or(false);
        if !drew {
            let d = crate::icon::icon_def(tile.row.glyph.icon_slot());
            ui.icon(d.icon, cx, icon_cy, icon_sz * 0.78, d.color(p));
        }
        let shown = elide_raw(ui, &tile.row.name, 12.0, SEMI, (tile_w - 8.0).max(20.0));
        ui.text_row_raw(
            &shown,
            rect.x + 2.0,
            rect.y + 10.0 + icon_sz + 4.0,
            tile_w - 4.0,
            18.0,
            12.0,
            SEMI,
            p.text,
            TextAlign::Center,
        );
        if it.clicked || it.double_clicked {
            state.push(LauncherCommand::ActivateQuick {
                key: tile.key.clone(),
            });
        }
    }
    header_h + tile_h + 8.0
}

/// 绘制并处理启动器窗口的一帧。
#[allow(clippy::too_many_arguments)]
pub fn draw_launcher_window(
    canvas: &mut Canvas<'_>,
    palette: &Palette,
    icons: &mut IconCache,
    input: &FrameInput,
    ui_state: &mut UiState,
    state: &mut LauncherState,
    model: &LauncherModel,
    draw_wallpaper: bool,
) {
    let width = canvas.width;
    let height = canvas.height;
    let dpi = canvas.dpi;
    unsafe {
        if draw_wallpaper {
            draw_wallpaper_bitmap(canvas);
        }
        let win_radius = (tokens::RADIUS_WINDOW / dpi.max(0.1))
            .min(width * 0.5)
            .min(height * 0.5)
            .max(0.0);
        glass::draw_glass_rect(canvas.rt, 0.0, 0.0, width, height, win_radius, &palette.glass.window);
    }

    // 列表模式下空格用于切换预览；搜索框仍聚焦时从 Ui 输入中过滤本次空格键/字符，
    // 避免 TextEditor 吞下空格而预览快捷键失效（与旧 egui 先 consume_key 的行为一致）。
    // 快捷键处理仍读取原始 input，以便可靠识别到这次空格并发出 TogglePreview。
    let suppress_space = state.list_mode
        && ui_state.is_focused(search_id())
        && !state.editor.composing_active()
        && !input
            .events
            .iter()
            .any(|ev| matches!(ev, InputEvent::ImeCompose { .. }));
    let filtered_space_input = suppress_space.then(|| {
        let mut fi = input.clone();
        fi.events.retain(|ev| {
            !matches!(ev, InputEvent::KeyDown { vk, .. } if *vk == VK_SPACE.0 as u32)
                && !matches!(ev, InputEvent::Char { ch } if *ch == b' ' as u16)
        });
        fi
    });
    let ui_input = filtered_space_input.as_ref().unwrap_or(input);
    let mut ui = Ui::new(canvas, palette, icons, ui_input, ui_state);
    let p = palette;

    // 1) 快照 → 本地编辑器/选区同步
    if state.applied_focus_nonce != model.focus_search_nonce {
        state.applied_focus_nonce = model.focus_search_nonce;
        ui.state.focus = Some(search_id());
        state.editor.select_all();
        state.list_mode = false;
        state.selected = model.selected;
        state.pending_selection = None;
    }
    if let Some(pending) = &state.pending_query {
        // 应用快照尚未回显本地新输入：保持编辑器内容，等待 QueryChanged 的回声。
        if model.query == *pending {
            state.pending_query = None;
        }
    } else if model.query != state.editor.text() {
        state.editor.set_text(&model.query);
    }
    let n_items = model.items.len();
    if let Some(pending) = state.pending_selection {
        if model.selected == pending {
            state.pending_selection = None;
            state.selected = pending.min(n_items.saturating_sub(1));
        } else {
            state.selected = pending.min(n_items.saturating_sub(1));
        }
    } else {
        state.selected = model.selected.min(n_items.saturating_sub(1));
    }
    // 选中应用行时左右键用于切换应用，编辑器在绘制阶段移动的光标要在按键处理时还原。
    let editor_selection_before_render = (state.editor.anchor(), state.editor.caret());

    // 2) 顶栏：去掉整条面板边框，改做扁平品牌头部 + 顶部珊瑚→琥珀能量线，减少框线堆叠。
    let avail_w = (width - PAD * 2.0).max(40.0);
    ui.gradient_rounded_h(Rect::new(PAD, 4.0, avail_w, 2.5), 1.25, p.accent, p.accent2);
    let top_bar = Rect::new(PAD, 10.0, avail_w, TOP_BAR_H - 2.0);
    let logo = Rect::new(top_bar.x + 2.0, top_bar.y + (top_bar.h - 26.0) * 0.5, 26.0, 26.0);
    ui.brand_logo(logo);
    let brand = "Craftools";
    let bw = ui.measure(brand, 15.0, SEMI);
    let mut tx = logo.right() + 8.0;
    let bar_cy = top_bar.y + top_bar.h * 0.5;
    ui.text_row(brand, tx, top_bar.y, bw + 4.0, top_bar.h, 15.0, SEMI, p.text, TextAlign::Leading);
    tx += bw + 6.0;
    let sub = "· TopUtils";
    let sw = ui.measure(sub, 10.5, NORMAL);
    ui.text_row(sub, tx, bar_cy - 10.0, sw + 4.0, 20.0, 10.5, NORMAL, p.text_muted, TextAlign::Leading);
    tx += sw + 10.0;
    let ver = format!("v{}", model.version);
    ui.badge_at(tx, bar_cy - 9.0, 18.0, &ver, BadgeTone::Accent);

    let btn = 28.0;
    let gap = 3.0;
    let mut bx = top_bar.right() - 8.0 - btn;
    let mut top_btn = |ui: &mut Ui<'_, '_>, slot: IconSlot, action: TopAction| -> bool {
        let r = Rect::new(bx, bar_cy - btn * 0.5, btn, btn);
        bx -= btn + gap;
        ui.icon_button(top_action_id(action), r, slot, true).clicked
    };
    if top_btn(&mut ui, IconSlot::TopClose, TopAction::Close) {
        state.push(LauncherCommand::TopAction(TopAction::Close));
    }
    if top_btn(&mut ui, IconSlot::TopSettings, TopAction::Settings) {
        state.push(LauncherCommand::TopAction(TopAction::Settings));
    }
    let theme_slot = if p.is_dark() {
        IconSlot::TopThemeDark
    } else {
        IconSlot::TopThemeLight
    };
    if top_btn(&mut ui, theme_slot, TopAction::Theme) {
        state.push(LauncherCommand::TopAction(TopAction::Theme));
    }
    let rec_slot = if model.recording {
        IconSlot::TopStop
    } else {
        IconSlot::TopRecord
    };
    if top_btn(&mut ui, rec_slot, TopAction::Record) {
        state.push(LauncherCommand::TopAction(TopAction::Record));
    }
    if top_btn(&mut ui, IconSlot::TopPin, TopAction::Pin) {
        state.push(LauncherCommand::TopAction(TopAction::Pin));
    }
    if top_btn(&mut ui, IconSlot::TopCapture, TopAction::Screenshot) {
        state.push(LauncherCommand::TopAction(TopAction::Screenshot));
    }
    if top_btn(&mut ui, IconSlot::TopAwake, TopAction::Awake) {
        state.push(LauncherCommand::TopAction(TopAction::Awake));
    }

    // 3) 搜索框：大圆角命令栏，聚焦时用珊瑚 → 琥珀渐变细环描边，未聚焦用实心抬升底色 + 暖棕细边框。
    let search_y = top_bar.bottom() + 6.0;
    let search_rect = Rect::new(PAD, search_y, avail_w, SEARCH_H);
    state.last_search_rect = search_rect;
    let search_focused = ui.state.is_focused(search_id());
    if search_focused {
        let ring = Rect::new(search_rect.x - 1.0, search_rect.y - 1.0, search_rect.w + 2.0, search_rect.h + 2.0);
        ui.gradient_rounded_h(ring, 15.0, p.accent, p.accent2);
        ui.fill_rounded(search_rect, 14.0, p.surface_alt);
    } else {
        ui.fill_rounded(search_rect, 14.0, p.surface_alt);
        ui.stroke_rounded(search_rect, 14.0, p.border, 1.0);
    }
    let cy = search_rect.y + search_rect.h * 0.5;
    ui.icon_slot(IconSlot::SearchChip, search_rect.x + 24.0, cy);
    let has_any = !state.editor.is_empty();
    let has_text = !state.editor.text().trim().is_empty();
    let trailing_w = if has_text {
        54.0 + 4.0 + btn + 4.0 + btn
    } else if has_any {
        btn
    } else {
        0.0
    };
    let te_x = search_rect.x + 44.0;
    let te_w = (search_rect.right() - 10.0 - trailing_w - te_x).max(60.0);
    let te_rect = Rect::new(te_x, search_rect.y + 2.0, te_w, search_rect.h - 4.0);
    let edit_resp = ui.text_editor(
        search_id(),
        &mut state.editor,
        te_rect,
        EditorOptions {
            multiline: false,
            wrap: false,
            font_size: 14.5,
            framed: false,
            placeholder: "搜索文件、应用、命令、书签、笔记…",
        },
    );
    // 空输入时把操作快捷键提示放在搜索框正文容器右侧，避免与占位文案冲突。
    if !has_any {
        let hint = "Enter 打开 · Ctrl+Enter 定位 · Ctrl+Shift+C 复制路径 · Tab 预览";
        let hw = ui.measure(hint, 10.0, NORMAL);
        let pw = ui.measure("搜索文件、应用、命令、书签、笔记…", 14.5, NORMAL);
        let hint_x = search_rect.right() - 14.0 - hw;
        if hint_x >= search_rect.x + 44.0 + pw + 12.0 {
            ui.text_row(
                hint,
                hint_x,
                cy - 9.0,
                hw + 4.0,
                18.0,
                10.0,
                NORMAL,
                p.text_muted,
                TextAlign::Leading,
            );
        }
    }
    if edit_resp.changed {
        let q = state.editor.text();
        state.pending_query = Some(q.clone());
        state.pending_selection = Some(0);
        state.selected = 0;
        state.list_mode = false;
        state.scroll_to_selected = true;
        state.push(LauncherCommand::QueryChanged(q));
    }
    let mut sr = search_rect.right() - 8.0;
    if has_any {
        let r = Rect::new(sr - btn, cy - btn * 0.5, btn, btn);
        sr -= btn + 4.0;
        if ui.icon_button(clear_search_id(), r, IconSlot::SearchClear, true).clicked {
            state.editor.clear();
            state.pending_query = Some(String::new());
            state.pending_selection = Some(0);
            state.selected = 0;
            state.list_mode = false;
            state.push(LauncherCommand::ClearQuery);
            ui.state.focus = Some(search_id());
        }
    }
    if has_text {
        let r = Rect::new(sr - btn, cy - btn * 0.5, btn, btn);
        sr -= btn + 4.0;
        if ui.icon_button(save_pinned_id(), r, IconSlot::TopPin, true).clicked {
            state.push(LauncherCommand::SaveQueryAsPinnedNote);
            ui.state.focus = Some(search_id());
        }
        let pill_w = 54.0;
        let r = Rect::new(sr - pill_w, cy - 12.0, pill_w, 24.0);
        if ui.pill(save_note_id(), r, "+笔记", None, false).clicked {
            state.push(LauncherCommand::SaveQueryAsNote);
            ui.state.focus = Some(search_id());
        }
    }

    // 4) 主内容面板：16px 大圆角 + 暖炭玻璃卡片
    let panel_y = search_y + SEARCH_H + 8.0;
    let panel_h = (height - STATUS_H - panel_y - 2.0).max(100.0);
    let panel = Rect::new(PAD, panel_y, avail_w, panel_h);
    ui.glass(panel, 16.0, p.material(Material::Panel));
    let inner = panel.inset(14.0, 12.0);

    // 分类胶囊行
    let cat_y = inner.y;
    let mut cx = inner.x;
    for cat in LauncherCategory::ALL {
        let active = cat == model.category;
        let w = pill_width(&ui, cat.label(), Some(cat.icon_slot(active)));
        let r = Rect::new(cx, cat_y, w, 30.0);
        if ui.pill(category_id(cat), r, cat.label(), Some(cat.icon_slot(active)), active).clicked {
            state.list_mode = false;
            state.selected = 0;
            state.pending_selection = Some(0);
            state.push(LauncherCommand::CategorySelected(cat));
        }
        cx += w + 6.0;
    }
    // 右侧计数/提示
    let right_text = if model.notes_listing {
        format!("{} 条笔记", model.items.len())
    } else if !model.query.trim().is_empty() {
        format!("{} 条结果", model.items.len())
    } else {
        "Alt+Space 呼出 · Enter 打开 · Tab 预览".to_string()
    };
    let rw = ui.measure(&right_text, 11.5, NORMAL);
    ui.text_row(
        &right_text,
        (inner.right() - rw - 4.0).max(cx + 8.0),
        cat_y,
        rw + 4.0,
        28.0,
        11.5,
        NORMAL,
        p.text_muted,
        TextAlign::Leading,
    );
    if model.last_search_us > 0 && !model.query.trim().is_empty() {
        let ms = format!("{:.2} ms", model.last_search_us as f64 / 1000.0);
        let mw = ui.measure(&ms, 11.0, NORMAL) + 18.0;
        let bx = inner.right() - mw - rw - 10.0;
        if bx > cx + 4.0 {
            ui.badge_at(bx, cat_y + 3.0, 22.0, &ms, BadgeTone::Accent);
        }
    }

    let mut body_y = cat_y + 32.0 + 4.0;

    // 置顶笔记条
    if !model.pinned_notes.is_empty() {
        let sizes: Vec<(f32, f32)> = model
            .pinned_notes
            .iter()
            .map(|note| {
                (
                    ui.measure_raw(&note.summary, 12.5, NORMAL)
                        + 14.0
                        + 7.0
                        + crate::icon::icon_def(IconSlot::RowActionPin).draw_size()
                        + 26.0,
                    24.0,
                )
            })
            .collect();
        let (rects, total_h) = flow_layout(&sizes, inner.w, 6.0, 6.0);
        for (i, note) in model.pinned_notes.iter().enumerate() {
            let rel = rects[i];
            let r = Rect::new(inner.x + rel.x, body_y + rel.y, rel.w.max(60.0), rel.h);
            if ui.pill_raw(
                pinned_note_id(note.id),
                r,
                &note.summary,
                Some(IconSlot::RowActionPin),
                true,
            ).clicked
            {
                state.push(LauncherCommand::UnpinNote(note.id));
            }
        }
        body_y += total_h + 8.0;
    }

    let body = Rect::new(inner.x, body_y, inner.w, (inner.bottom() - body_y).max(40.0));
    state.visible_items.clear();
    state.visible_app_count = 0;
    state.last_app_rects.clear();
    if let Some(ne) = &model.note_editor {
        // 笔记内嵌编辑面板
        if state.applied_note_id != Some(ne.id) {
            state.applied_note_id = Some(ne.id);
            state.note_text_editor.set_text(&ne.text);
            state.note_desc_editor.set_text(&ne.description);
            ui.state.focus = Some(note_text_id());
            state.note_text_editor.select_all();
        }
        let head_y = body.y;
        ui.text_row("编辑笔记", body.x, head_y, 80.0, 24.0, 13.5, SEMI, p.text, TextAlign::Leading);
        let badge_tone = if ne.pinned { BadgeTone::Accent } else { BadgeTone::Warning };
        let badge_text = if ne.pinned { "置顶笔记" } else { "快捷笔记" };
        let bx = body.x + 80.0;
        let bw = ui.badge_at(bx, head_y + 1.0, 22.0, badge_text, badge_tone);
        let hint = "Ctrl+Enter 保存 · Esc 取消";
        let hw = ui.measure(hint, 11.0, NORMAL);
        ui.text_row(
            hint,
            (body.right() - hw - 2.0).max(bx + bw + 8.0),
            head_y,
            hw + 4.0,
            24.0,
            11.0,
            NORMAL,
            p.text_muted,
            TextAlign::Leading,
        );
        let text_h = ((body.h - 170.0) * 0.55).clamp(70.0, 180.0);
        let desc_h = (body.h - text_h - 100.0).clamp(54.0, 130.0);
        let text_y = head_y + 30.0;
        let text_rect = Rect::new(body.x, text_y, body.w, text_h);
        let tr = ui.text_editor(
            note_text_id(),
            &mut state.note_text_editor,
            text_rect,
            EditorOptions {
                multiline: true,
                wrap: true,
                font_size: 13.0,
                framed: true,
                placeholder: "笔记正文（不能为空）",
            },
        );
        if tr.changed {
            state.push(LauncherCommand::NoteEditorText(state.note_text_editor.text()));
        }
        let desc_y = text_rect.bottom() + 8.0;
        let desc_rect = Rect::new(body.x, desc_y, body.w, desc_h);
        let dr = ui.text_editor(
            note_desc_id(),
            &mut state.note_desc_editor,
            desc_rect,
            EditorOptions {
                multiline: true,
                wrap: true,
                font_size: 12.5,
                framed: true,
                placeholder: "详细描述（可选）",
            },
        );
        if dr.changed {
            state.push(LauncherCommand::NoteEditorDescription(
                state.note_desc_editor.text(),
            ));
        }
        let btn_y = desc_rect.bottom() + 10.0;
        let can_save = !state.note_text_editor.text().trim().is_empty();
        let save_w = 100.0;
        let cancel_w = 84.0;
        let save_rect = Rect::new(body.x, btn_y, save_w, 32.0);
        if ui.button(note_save_id(), save_rect, "保存", ButtonStyle::Primary, Some(IconSlot::ButtonSave), can_save).clicked
        {
            state.push(LauncherCommand::NoteEditorSave);
        }
        let cancel_rect = Rect::new(body.x + save_w + 8.0, btn_y, cancel_w, 32.0);
        if ui.button(note_cancel_id(), cancel_rect, "取消", ButtonStyle::Ghost, None, true).clicked {
            state.push(LauncherCommand::NoteEditorCancel);
        }
        if !can_save {
            ui.text_row(
                "正文不能为空",
                cancel_rect.right() + 10.0,
                btn_y,
                140.0,
                32.0,
                11.5,
                NORMAL,
                p.danger,
                TextAlign::Leading,
            );
        }
    } else if model.query.trim().is_empty() && !model.notes_listing {
        // 空查询主界面：顶部可独立开关的「常用」「最近」两行快捷格子，下方保留空状态与快捷操作。
        let mut quick_bottom = body.y;
        if !model.frequent_items.is_empty() {
            quick_bottom += draw_quick_tile_row(
                &mut ui,
                state,
                p,
                body.x,
                quick_bottom,
                body.w,
                "frequent",
                "常用",
                &model.frequent_items,
            );
        }
        if !model.recent_items.is_empty() {
            quick_bottom += draw_quick_tile_row(
                &mut ui,
                state,
                p,
                body.x,
                quick_bottom,
                body.w,
                "recent",
                "最近",
                &model.recent_items,
            );
        }
        // 空状态
        let content_h = 330.0;
        let empty_clip = Rect::new(
            body.x,
            quick_bottom,
            body.w,
            (body.bottom() - quick_bottom).max(40.0),
        );
        let area_y = quick_bottom;
        ui.scroll_area(empty_scroll_id(), empty_clip, content_h, |ui, _content| {
            let center_x = body.x + body.w * 0.5;
            let mut y = area_y + 14.0;
            let tile = Rect::new(center_x - 26.0, y, 52.0, 52.0);
            ui.brand_logo(tile);
            y += 60.0;
            ui.text_row(
                "秒搜 · 预览 · 截图 · 录屏",
                body.x,
                y,
                body.w,
                28.0,
                20.0,
                SEMI,
                p.text,
                TextAlign::Center,
            );
            y += 32.0;
            ui.text_row(
                "输入关键词即时检索文件、应用与笔记，支持前缀过滤、快捷笔记与算术计算",
                body.x,
                y,
                body.w,
                22.0,
                12.5,
                NORMAL,
                p.text_secondary,
                TextAlign::Center,
            );
            y += 34.0;
            let syntaxes = [
                ("ext:pdf", "按扩展名"),
                ("content:关键词", "全文检索"),
                ("app:微信", "查找应用"),
                ("cmd:截图", "执行命令"),
                ("bm:文档", "打开书签"),
                ("note:内容", "保存 / 搜索笔记"),
                ("1+2*3", "快捷计算"),
            ];
            let sizes: Vec<(f32, f32)> = syntaxes
                .iter()
                .map(|(s, d)| {
                    let label = format!("{s}  ·  {d}");
                    (ui.measure(&label, 12.5, NORMAL) + 26.0, 28.0)
                })
                .collect();
            let (rects, total_h) = flow_layout(&sizes, body.w, 6.0, 6.0);
            for (i, (syntax, _)) in syntaxes.iter().enumerate() {
                let rel = rects[i];
                let r = Rect::new(body.x + rel.x, y + rel.y, rel.w, rel.h);
                let label = format!("{syntax}  ·  {}", syntaxes[i].1);
                if ui.pill(
                    WidgetId::new(&format!("launcher_syntax_{i}")),
                    r,
                    &label,
                    None,
                    false,
                )
                .clicked
                {
                    state.editor.set_text(syntax);
                    state.pending_query = Some((*syntax).to_string());
                    state.pending_selection = Some(0);
                    state.selected = 0;
                    state.list_mode = false;
                    state.push(LauncherCommand::FillQuery((*syntax).to_string()));
                    ui.state.focus = Some(search_id());
                }
            }
            y += total_h + 12.0;
            let sep_w = 520.0f32.min(body.w - 16.0);
            let sep_x = center_x - sep_w * 0.5;
            ui.separator(sep_x, sep_x + sep_w, y, p.text_muted);
            y += 12.0;
            let actions = [
                (QuickAction::Screenshot, "截图", Some(IconSlot::ButtonScreenshotBrand), true),
                (QuickAction::Pin, "贴图", Some(IconSlot::ButtonPinText), false),
                (QuickAction::Record, "录屏", Some(IconSlot::ButtonRecordText), false),
                (QuickAction::Awake, "保持唤醒", Some(IconSlot::ButtonAwakeText), false),
                (QuickAction::Settings, "设置", Some(IconSlot::ButtonSettingsText), false),
            ];
            let sizes: Vec<(f32, f32)> = actions
                .iter()
                .map(|(_, label, icon, _)| {
                    let tw = ui.measure(label, 12.5, SEMI);
                    let iw = icon
                        .map(|s| crate::icon::icon_def(s).draw_size() + 6.0)
                        .unwrap_or(0.0);
                    (tw + 28.0 + iw, 32.0)
                })
                .collect();
            let (rects, _) = flow_layout(&sizes, body.w, 8.0, 6.0);
            for (i, (action, label, icon, primary)) in actions.iter().enumerate() {
                let rel = rects[i];
                let r = Rect::new(body.x + rel.x, y + rel.y, rel.w, rel.h);
                let style = if *primary {
                    ButtonStyle::Primary
                } else {
                    ButtonStyle::Secondary
                };
                if ui.button(quick_action_id(*action), r, label, style, *icon, true).clicked {
                    state.push(LauncherCommand::QuickAction(*action));
                }
            }
        });
    } else if model.items.is_empty() {
        // 无结果状态
        let center_y = body.y + 60.0;
        let tile = Rect::new(body.x + body.w * 0.5 - 23.0, center_y, 46.0, 46.0);
        ui.glass(tile, 14.0, &p.glass.recessed);
        ui.icon_slot(IconSlot::SearchChip, tile.x + 23.0, tile.y + 23.0);
        let mut y = tile.bottom() + 14.0;
        if let Some(err) = &model.engine_error {
            if model.category != LauncherCategory::Notes {
                ui.text_row(
                    &format!("索引引擎不可用: {err}"),
                    body.x,
                    y,
                    body.w,
                    22.0,
                    13.0,
                    SEMI,
                    p.danger,
                    TextAlign::Center,
                );
                y += 26.0;
            }
        }
        if y == tile.bottom() + 14.0 {
            let (title, hint) = if model.notes_listing {
                ("还没有笔记", "在搜索框输入 note:内容 回车创建笔记")
            } else {
                ("没有找到匹配的结果", "可尝试更换关键词、切换分类，或等待索引构建完成")
            };
            ui.text_row(title, body.x, y, body.w, 24.0, 14.0, SEMI, p.text_secondary, TextAlign::Center);
            y += 28.0;
            ui.text_row(hint, body.x, y, body.w, 20.0, 12.0, NORMAL, p.text_muted, TextAlign::Center);
        }
    } else {
        // 匹配到的应用固定放在顶部一排格子里（图标在上、名称在下），其余条目走列表；
        // 同名文件夹因此不会再排在应用前面，应用也不再以列表行重复出现。
        let cols = app_grid_columns(body.w);
        let app_indices: Vec<usize> = model
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.kind == RowKind::App)
            .map(|(i, _)| i)
            .take(cols)
            .collect();
        let list_indices: Vec<usize> = model
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.kind != RowKind::App)
            .map(|(i, _)| i)
            .collect();
        state.visible_items = visible_item_order(&model.items, cols);
        state.visible_app_count = app_indices.len();
        if !state.visible_items.is_empty() && !state.visible_items.contains(&state.selected) {
            state.selected = state.visible_items[0];
        }
        if state.selected_on_app_row() {
            state.last_app_selected = Some(state.selected);
        }
        let selected_idx = state.selected.min(n_items - 1);
        let mut list_top = body.y;
        state.last_app_rects.clear();
        if !app_indices.is_empty() {
            let gap = 8.0;
            let tile_w = ((body.w - gap * cols.saturating_sub(1) as f32) / cols as f32).max(44.0);
            let icon_sz = (tile_w * 0.56).clamp(30.0, 42.0);
            let tile_h = 82.0;
            let mut app_rects = Vec::with_capacity(app_indices.len());
            for (k, &item_idx) in app_indices.iter().enumerate() {
                let item = &model.items[item_idx];
                let rect = Rect::new(body.x + k as f32 * (tile_w + gap), body.y, tile_w, tile_h);
                app_rects.push(rect);
                let it = ui.interact(app_tile_id(item_idx), rect, true);
                if it.pressed_this_frame {
                    ui.state.focus = None;
                }
                let selected = item_idx == selected_idx;
                let hovered = it.hovered;
                if selected || hovered {
                    ui.state.cursor = CursorKind::Hand;
                    if selected {
                        ui.glass(rect, 12.0, &p.glass.control_active);
                    } else {
                        let fill = Color::lerp(p.glass.control_hover.top, p.accent, 0.12);
                        let stroke = Color::lerp(p.glass.control_active.rim_b, p.accent, 0.45);
                        ui.fill_rounded(rect, 12.0, fill);
                        ui.stroke_rounded(rect, 12.0, stroke, 1.0);
                    }
                }
                let cx = rect.x + tile_w * 0.5;
                let icon_cy = rect.y + 10.0 + icon_sz * 0.5;
                let drew = item
                    .shell_icon
                    .as_ref()
                    .map(|icon| ui.shell_icon(icon, cx, icon_cy, icon_sz))
                    .unwrap_or(false);
                if !drew {
                    let d = crate::icon::icon_def(item.glyph.icon_slot());
                    ui.icon(d.icon, cx, icon_cy, icon_sz * 0.78, d.color(p));
                }
                let shown = elide_raw(&ui, &item.name, 12.0, SEMI, (tile_w - 8.0).max(20.0));
                ui.text_row_raw(
                    &shown,
                    rect.x + 2.0,
                    rect.y + 10.0 + icon_sz + 4.0,
                    tile_w - 4.0,
                    18.0,
                    12.0,
                    SEMI,
                    if selected { p.selection_text } else { p.text },
                    TextAlign::Center,
                );
                if it.double_clicked {
                    state.pending_selection = Some(item_idx);
                    state.selected = item_idx;
                    state.push(LauncherCommand::SelectItem(item_idx));
                    state.push(LauncherCommand::ActivateItem(item_idx));
                } else if it.clicked {
                    state.selected = item_idx;
                    state.last_app_selected = Some(item_idx);
                    state.list_mode = true;
                    state.pending_selection = Some(item_idx);
                    state.push(LauncherCommand::SelectItem(item_idx));
                }
            }
            state.last_app_rects = app_rects;
            list_top = body.y + tile_h + 8.0;
        }
        if list_indices.is_empty() {
            state.last_row_rects.clear();
            state.last_list_viewport = Rect::new(body.x, list_top, body.w, 0.0);
            state.scroll_to_selected = false;
        } else {
            // 列标题
            let header_h = 24.0;
            let row_w = (body.w - 6.0).max(80.0);
            let size_right = body.x + row_w - 8.0 - 104.0 - 104.0 - 26.0 - 8.0;
            let time_right = size_right + 104.0;
            ui.text_row(
                "名称 / 位置",
                body.x + 10.0 + 26.0 + 10.0,
                list_top,
                (size_right - body.x - 60.0).max(40.0),
                header_h,
                11.0,
                NORMAL,
                p.text_muted,
                TextAlign::Leading,
            );
            ui.text_row("大小", size_right - 80.0, list_top, 80.0, header_h, 11.0, NORMAL, p.text_muted, TextAlign::Trailing);
            ui.text_row("修改时间", time_right - 90.0, list_top, 90.0, header_h, 11.0, NORMAL, p.text_muted, TextAlign::Trailing);
            ui.separator(body.x, body.right(), list_top + header_h, p.text_muted);

            let viewport = Rect::new(
                body.x,
                list_top + header_h + 2.0,
                body.w,
                (body.bottom() - list_top - header_h - 2.0).max(30.0),
            );
            state.last_list_viewport = viewport;
            let stride = ROW_H + ROW_GAP;
            let content_h = list_indices.len() as f32 * stride + 2.0;
            let selected_list_pos = list_indices.iter().position(|&i| i == selected_idx);
            // 键盘选中行滚动到可视区（应用格子选中时不需要滚动列表）
            if state.scroll_to_selected {
                state.scroll_to_selected = false;
                if let Some(sel) = selected_list_pos {
                    let max_scroll = (content_h - viewport.h).max(0.0);
                    let offset = ui.state.scroll_offset(results_scroll_id()).clamp(0.0, max_scroll);
                    let top = sel as f32 * stride;
                    let bottom = top + ROW_H;
                    let mut new_offset = offset;
                    if top < offset {
                        new_offset = top;
                    } else if bottom > offset + viewport.h {
                        new_offset = bottom - viewport.h;
                    }
                    ui.state.set_scroll_offset(results_scroll_id(), new_offset.clamp(0.0, max_scroll));
                }
            }
            let mut row_rects = Vec::with_capacity(list_indices.len());
            {
                let state_ref = &mut *state;
                ui.scroll_area(results_scroll_id(), viewport, content_h, |ui, content| {
                    let row_w = (content.w - 6.0).max(80.0);
                    for (li, &item_idx) in list_indices.iter().enumerate() {
                        let item = &model.items[item_idx];
                        let y = content.y + li as f32 * stride;
                        let rect = Rect::new(content.x + 1.0, y, row_w, ROW_H);
                        row_rects.push(rect);
                        let it = ui.interact(row_id(item_idx), rect, true);
                        if it.pressed_this_frame {
                            ui.state.focus = None;
                        }
                        let selected = item_idx == selected_idx;
                        let hovered = it.hovered;
                        let active = selected || hovered;
                        if active {
                            ui.state.cursor = CursorKind::Hand;
                            if selected {
                                // 选中行使用柔和暖色玻璃底 + 珊瑚→琥珀渐变指示条。
                                ui.glass(rect, 12.0, &p.glass.control_active);
                                ui.gradient_rounded_v(
                                    Rect::new(rect.x + 4.0, rect.y + (ROW_H - 20.0) * 0.5, 3.5, 20.0),
                                    1.75,
                                    p.accent,
                                    p.accent2,
                                );
                            } else {
                                let fill = Color::lerp(p.glass.control_hover.top, p.accent, 0.12);
                                let stroke = Color::lerp(p.glass.control_active.rim_b, p.accent, 0.45);
                                ui.fill_rounded(rect, 12.0, fill);
                                ui.stroke_rounded(rect, 12.0, stroke, 1.0);
                            }
                        }
                        let cy = rect.y + ROW_H * 0.5;
                        let icon_tile = Rect::new(rect.x + 10.0, cy - 13.0, 26.0, 26.0);
                        let tile_fill = if selected {
                            p.glass.control_active.bottom
                        } else if hovered {
                            p.glass.control_hover.bottom
                        } else {
                            p.glass.control.bottom
                        };
                        ui.fill_rounded(icon_tile, 8.0, tile_fill);
                        let drew = item
                            .shell_icon
                            .as_ref()
                            .map(|icon| ui.shell_icon(icon, icon_tile.x + 13.0, cy, 22.0))
                            .unwrap_or(false);
                        if !drew {
                            ui.icon_slot(item.glyph.icon_slot(), icon_tile.x + 13.0, cy);
                        }

                        let actions = row_actions_for(item.kind, item.pinned);
                        let actions_w = actions.len() as f32 * 26.0;
                        let actions_right = rect.right() - 8.0;
                        let actions_left = actions_right - actions_w;
                        let time_right = actions_left - 12.0;
                        let size_right = time_right - 104.0;
                        let text_x = icon_tile.right() + 10.0;
                        let name_max = (size_right - text_x - 8.0).max(40.0);
                        let name = elide_raw(ui, &item.name, 13.0, SEMI, name_max);
                        let detail = elide_middle_raw(ui, &item.detail, 11.0, NORMAL, name_max);
                        let name_fg = if selected { p.selection_text } else { p.text };
                        let meta_fg = if selected {
                            Color::lerp(p.selection_text, p.accent2, 0.42)
                        } else {
                            p.text_muted
                        };
                        ui.text_row_raw(&name, text_x, cy - 14.0, name_max, 15.0, 13.0, SEMI, name_fg, TextAlign::Leading);
                        ui.text_row_raw(&detail, text_x, cy + 1.0, name_max, 14.0, 11.0, NORMAL, meta_fg, TextAlign::Leading);
                        if !item.size.is_empty() {
                            let sw = ui.measure_raw(&item.size, 11.0, NORMAL);
                            ui.text_row_raw(&item.size, size_right - sw - 2.0, cy - 8.0, sw + 4.0, 16.0, 11.0, NORMAL, meta_fg, TextAlign::Leading);
                        }
                        if !item.time.is_empty() {
                            let tw = ui.measure_raw(&item.time, 11.0, NORMAL);
                            ui.text_row_raw(&item.time, time_right - tw - 2.0, cy - 8.0, tw + 4.0, 16.0, 11.0, NORMAL, meta_fg, TextAlign::Leading);
                        }
                        if active {
                            for (ai, (action, slot, _danger)) in actions.iter().enumerate() {
                                let ar = Rect::new(actions_left + ai as f32 * 26.0, cy - 13.0, 26.0, 26.0);
                                if ui.icon_button(row_action_id(item_idx, *action), ar, *slot, true).clicked {
                                    state_ref.push(LauncherCommand::RowAction {
                                        index: item_idx,
                                        action: *action,
                                    });
                                }
                            }
                        }
                        if it.double_clicked {
                            state_ref.pending_selection = Some(item_idx);
                            state_ref.selected = item_idx;
                            state_ref.push(LauncherCommand::SelectItem(item_idx));
                            state_ref.push(LauncherCommand::ActivateItem(item_idx));
                        } else if it.clicked {
                            state_ref.selected = item_idx;
                            state_ref.list_mode = true;
                            state_ref.pending_selection = Some(item_idx);
                            state_ref.push(LauncherCommand::SelectItem(item_idx));
                        }
                    }
                });
            }
            state.last_row_rects = row_rects;
        }
    }

    // 5) 状态栏：左侧紧凑徽章 + 统计摘要，右侧日期时间。
    let status_y = height - STATUS_H - 2.0;
    let mut sx = PAD + 4.0;
    for badge in &model.status_badges {
        let w = ui.badge_compact_at(sx, status_y + 3.0, 18.0, &badge.text, badge.tone);
        sx += w + 4.0;
    }
    if model.scanning && model.scan_progress > 0.0 {
        let bar = Rect::new(sx, status_y + 9.0, 84.0, 5.0);
        ui.progress_bar(bar, model.scan_progress);
        sx += bar.w + 4.0;
    }
    let right_edge = width - PAD - 4.0;
    let mut clock_x = right_edge;
    if !model.clock.is_empty() {
        let cw = ui.measure(&model.clock, 10.5, NORMAL);
        clock_x = (right_edge - cw).max(sx);
        ui.text_row(
            &model.clock,
            clock_x,
            status_y + 3.0,
            cw + 4.0,
            18.0,
            10.5,
            NORMAL,
            p.text_secondary,
            TextAlign::Leading,
        );
    }
    let stats_limit = clock_x - 10.0;
    if !model.status_summary.is_empty() {
        let summary = elide(&ui, &model.status_summary, 10.0, NORMAL, (stats_limit - sx).max(0.0));
        let sw = ui.measure(&summary, 10.0, NORMAL);
        if stats_limit - sx >= sw {
            ui.text_row(
                &summary,
                sx,
                status_y + 3.0,
                sw + 4.0,
                18.0,
                10.0,
                NORMAL,
                p.text_muted,
                TextAlign::Leading,
            );
        }
    }

    // 6) Toast（错误/状态反馈）
    if let Some(status) = &model.status {
        let fg = if status.ok { p.success } else { p.danger };
        let text_w = ui.measure(&status.text, 12.5, NORMAL);
        let max_w = (width - 60.0).max(120.0);
        let w = (text_w + 72.0).min(max_w);
        let rect = Rect::new(width - PAD - w - 8.0, status_y - 48.0, w, 38.0);
        let mut spec = p.glass.floating.clone();
        spec.top = Color::lerp(spec.top, p.glass.control_hover.top, 0.35);
        spec.bottom = Color::lerp(spec.bottom, p.glass.control_hover.bottom, 0.35);
        ui.glass(rect, 10.0, &spec);
        let cy = rect.y + rect.h * 0.5;
        ui.fill_rounded(Rect::new(rect.x + 10.0, cy - 12.0, 24.0, 24.0), 7.0, fg.scale_alpha(0.22));
        let slot = if status.ok {
            IconSlot::ToastCheck
        } else {
            IconSlot::ToastError
        };
        ui.icon_slot(slot, rect.x + 22.0, cy);
        let status_text = craftools_core::i18n::translate(&status.text);
        let shown = elide(&ui, &status_text, 12.5, NORMAL, rect.w - 54.0);
        ui.text_row(&shown, rect.x + 42.0, cy - 9.0, rect.w - 52.0, 18.0, 12.5, NORMAL, p.text, TextAlign::Leading);
    }

    ui.end_frame();
    let editor_focused = ui.state.is_focused(search_id());

    // 7) 键盘快捷键（在 text_editor 之后处理，确保 IME 组合状态已更新）
    let ime_composing = state.editor.composing_active()
        || input.events.iter().any(|ev| matches!(ev, InputEvent::ImeCompose { .. }));
    let ime_commit = input
        .events
        .iter()
        .any(|ev| matches!(ev, InputEvent::ImeCommit { text } if !text.is_empty()));
    if ime_commit {
        state.ime_commit_at = Some(Instant::now());
    }
    let recent_commit = state
        .ime_commit_at
        .map(|t| t.elapsed() < Duration::from_millis(180))
        .unwrap_or(false);

    if model.note_editor.is_some() {
        let mut save = false;
        let mut cancel = false;
        for ev in &input.events {
            if let InputEvent::KeyDown { vk, modifiers } = ev {
                if *vk == VK_RETURN.0 as u32 && modifiers.ctrl && !modifiers.shift && !modifiers.alt {
                    save = true;
                } else if *vk == VK_ESCAPE.0 as u32 && !modifiers.ctrl && !modifiers.shift && !modifiers.alt {
                    cancel = true;
                }
            }
        }
        if save {
            state.push(LauncherCommand::NoteEditorSave);
        } else if cancel {
            state.push(LauncherCommand::NoteEditorCancel);
        }
        return;
    }

    let mut esc = false;
    let mut down = false;
    let mut up = false;
    let mut left = false;
    let mut right = false;
    let mut pgdn = false;
    let mut pgup = false;
    let mut enter = false;
    let mut ctrl_enter = false;
    let mut copy_path = false;
    let mut tab = false;
    let mut space = false;
    for ev in &input.events {
        let InputEvent::KeyDown { vk, modifiers } = ev else {
            continue;
        };
        let plain = !modifiers.ctrl && !modifiers.shift && !modifiers.alt;
        if *vk == VK_ESCAPE.0 as u32 && plain && !ime_composing {
            esc = true;
            continue;
        }
        if ime_composing {
            continue;
        }
        if *vk == VK_C.0 as u32 && modifiers.ctrl && modifiers.shift && !modifiers.alt {
            copy_path = true;
            continue;
        }
        if *vk == VK_RETURN.0 as u32 {
            if recent_commit {
                continue;
            }
            if modifiers.ctrl && !modifiers.shift && !modifiers.alt {
                ctrl_enter = true;
            } else if plain {
                enter = true;
            }
            continue;
        }
        if *vk == VK_TAB.0 as u32 && plain && !recent_commit {
            tab = true;
            continue;
        }
        if *vk == VK_SPACE.0 as u32 && plain && !recent_commit && (state.list_mode || !editor_focused) {
            space = true;
            continue;
        }
        if plain && !recent_commit {
            match *vk {
                v if v == VK_LEFT.0 as u32 => left = true,
                v if v == VK_RIGHT.0 as u32 => right = true,
                v if v == VK_DOWN.0 as u32 => down = true,
                v if v == VK_UP.0 as u32 => up = true,
                v if v == VK_NEXT.0 as u32 => pgdn = true,
                v if v == VK_PRIOR.0 as u32 => pgup = true,
                _ => {}
            }
        }
    }
    if esc {
        state.push(LauncherCommand::RequestHide);
        return;
    }
    if n_items == 0 {
        if tab || space {
            state.push(LauncherCommand::TogglePreview);
        }
        return;
    }
    let page = 8usize;
    // 左右键只在选中应用行时参与导航；选中列表项时让搜索框编辑器继续处理光标移动。
    let on_app_row = state.selected_on_app_row();
    let direction = if down {
        Some(NavDirection::Down)
    } else if up {
        Some(NavDirection::Up)
    } else if pgdn {
        Some(NavDirection::PageDown)
    } else if pgup {
        Some(NavDirection::PageUp)
    } else if left && on_app_row {
        Some(NavDirection::Left)
    } else if right && on_app_row {
        Some(NavDirection::Right)
    } else {
        None
    };
    if let Some(direction) = direction {
        state.list_mode = true;
        if let Some(next) = navigate_selection(
            &state.visible_items,
            state.visible_app_count,
            state.last_app_selected,
            state.selected,
            direction,
            page,
        ) {
            if matches!(direction, NavDirection::Left | NavDirection::Right) {
                // 应用行左右切换已消费该按键，撤销编辑器在绘制阶段移动的光标。
                state
                    .editor
                    .set_selection(editor_selection_before_render.0, editor_selection_before_render.1);
            }
            if next != state.selected {
                state.selected = next;
                if state.is_visible_app(next) {
                    state.last_app_selected = Some(next);
                }
                state.pending_selection = Some(next);
                state.scroll_to_selected = true;
                state.push(LauncherCommand::SelectItem(next));
            }
        }
    }
    if tab || space {
        state.push(LauncherCommand::TogglePreview);
    }
    if copy_path {
        state.push(LauncherCommand::CopySelectedPath);
    }
    if enter || ctrl_enter {
        let idx = state.selected.min(n_items - 1);
        if ctrl_enter {
            state.push(LauncherCommand::RevealItem(idx));
        } else {
            state.push(LauncherCommand::ActivateItem(idx));
        }
    }
}

// ---------- 窗口线程 ----------

struct LauncherHandler {
    bridge: Arc<LauncherBridge>,
    theme_sync: Arc<ThemeSync>,
    palette: Palette,
    applied_theme: ThemeSnapshot,
    icons: IconCache,
    ui_state: UiState,
    state: LauncherState,
    model: LauncherModel,
    model_gen: u64,
}

impl LauncherHandler {
    fn new(bridge: Arc<LauncherBridge>, theme_sync: Arc<ThemeSync>) -> Self {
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
            state: LauncherState::new(),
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
            let new_model = self.bridge.model();
            if new_model.query != self.model.query || new_model.category != self.model.category {
                self.state.list_mode = false;
            }
            let items_changed = new_model.items.len() != self.model.items.len();
            self.model = new_model;
            self.model_gen = gen;
            if items_changed {
                self.state.scroll_to_selected = true;
            }
        }
    }
}

impl WindowHandler for LauncherHandler {
    fn paint(&mut self, canvas: &mut Canvas<'_>, input: &FrameInput) {
        self.sync_theme();
        self.sync_model();
        let model = self.model.clone();
        draw_launcher_window(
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

    fn cursor(&self) -> CursorKind {
        self.ui_state.cursor
    }

    fn wants_repaint(&self) -> bool {
        self.icons.has_pending_shell_icons()
    }

    fn on_hidden(&mut self) {
        self.icons.clear();
        self.ui_state.clear_graphics_cache();
    }
}

/// 在当前线程创建并运行启动器窗口，直到 [`LauncherBridge::shutdown`] 被调用。
pub fn run_launcher_window(
    bridge: Arc<LauncherBridge>,
    theme_sync: Arc<ThemeSync>,
) -> anyhow::Result<()> {
    run_launcher_window_with(bridge, theme_sync, |_| {})
}

/// 同 [`run_launcher_window`]，并在窗口首次显示后回调一次宿主，供探针/示例读取 DWM 状态、
/// 句柄或抓取窗口截图。
pub fn run_launcher_window_with<F>(
    bridge: Arc<LauncherBridge>,
    theme_sync: Arc<ThemeSync>,
    on_ready: F,
) -> anyhow::Result<()>
where
    F: FnOnce(&WindowHost),
{
    bridge.set_waiter(std::thread::current());
    let snap = theme_sync.snapshot();
    let options = WindowOptions {
        title: LAUNCHER_WINDOW_TITLE.to_string(),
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
    let handler = Box::new(LauncherHandler::new(Arc::clone(&bridge), Arc::clone(&theme_sync)));
    let host = WindowHost::new_auto(options, handler)?;
    let mut shown = false;
    let mut last_focus = bridge.focus_serial();
    let mut last_theme = snap;
    let mut last_gen = bridge.model_generation();
    let mut was_foreground = false;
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
                // 预览窗口等瞬时切换给 60ms 宽限，仍失焦则请求应用隐藏启动器。
                std::thread::sleep(Duration::from_millis(60));
                let _ = host.pump_messages();
                if !host.is_foreground() {
                    was_foreground = false;
                    if bridge.visible_requested() && !bridge.is_shutdown() {
                        bridge.push_command(LauncherCommand::RequestHide);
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
        if shown && host.wants_repaint() {
            host.request_repaint();
        }
        if !bridge.is_shutdown() && bridge.model_generation() == last_gen {
            std::thread::park_timeout(Duration::from_millis(if shown { 20 } else { 80 }));
        }
        // park_timeout 可能因新事件唤醒；清空 unpark 令牌避免额外空转。
        std::thread::park_timeout(Duration::from_millis(0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_model() -> LauncherModel {
        LauncherModel {
            version: "0.9.7".to_string(),
            query: "report".to_string(),
            category: LauncherCategory::All,
            items: vec![
                LauncherRow {
                    kind: RowKind::File,
                    glyph: LauncherGlyph::Doc,
                    name: "report.pdf".to_string(),
                    detail: r"D:\Docs".to_string(),
                    size: "12.0 KB".to_string(),
                    time: "2026-01-01 10:00".to_string(),
                    previewable: true,
                    pinned: false,
                    shell_icon: None,
                },
                LauncherRow {
                    kind: RowKind::Note,
                    glyph: LauncherGlyph::Note,
                    name: "周报".to_string(),
                    detail: "fix bug".to_string(),
                    size: String::new(),
                    time: "2026-01-02 09:00".to_string(),
                    previewable: false,
                    pinned: false,
                    shell_icon: None,
                },
            ],
            selected: 0,
            ..Default::default()
        }
    }

    #[test]
    fn long_paths_elide_in_the_middle_keeping_drive_and_filename() {
        let text = r"D:\WorkSpace\Craftools\deep\nested\folder\project-plan-2026.pdf";
        let measure = |s: &str| s.chars().count() as f32 * 10.0;
        let out = elide_middle_with(text, 300.0, measure);
        assert!(out.contains('…'), "超宽路径应出现省略号: {out}");
        assert!(out.starts_with("D:\\"), "应保留盘符与路径开头: {out}");
        assert!(out.ends_with(".pdf"), "应保留末尾文件名: {out}");
        assert!(measure(&out) <= 300.0, "省略后宽度不应超过列宽: {out}");
        assert_eq!(elide_middle_with(r"D:\Docs", 300.0, measure), r"D:\Docs");
    }


    #[test]
    fn launcher_category_and_glyph_map_to_registered_icon_slots() {
        assert_eq!(LauncherCategory::Notes.icon_slot(true), IconSlot::PillNotesActive);
        assert_eq!(LauncherCategory::Files.icon_slot(false), IconSlot::PillFile);
        assert_eq!(LauncherGlyph::Code.icon_slot(), IconSlot::RowCode);
        assert_ne!(LauncherGlyph::Doc.icon_slot(), LauncherGlyph::Image.icon_slot());
    }

    #[test]
    fn row_actions_match_item_kind_for_file_note_and_calculator() {
        let file: Vec<RowAction> = row_actions_for(RowKind::File, false)
            .into_iter()
            .map(|(a, _, _)| a)
            .collect();
        assert_eq!(file, vec![RowAction::Open, RowAction::Reveal, RowAction::Copy]);
        let note: Vec<RowAction> = row_actions_for(RowKind::Note, false)
            .into_iter()
            .map(|(a, _, _)| a)
            .collect();
        assert_eq!(
            note,
            vec![RowAction::Copy, RowAction::Edit, RowAction::Pin, RowAction::Delete]
        );
        assert_eq!(row_actions_for(RowKind::Calculator, false).len(), 1);
        assert_eq!(row_actions_for(RowKind::Other, false).len(), 1);
    }

    fn row(kind: RowKind, name: &str) -> LauncherRow {
        LauncherRow {
            kind,
            glyph: match kind {
                RowKind::App => LauncherGlyph::App,
                RowKind::File => LauncherGlyph::Doc,
                _ => LauncherGlyph::Note,
            },
            name: name.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn app_grid_columns_stays_in_one_row_of_eight_to_ten() {
        assert_eq!(app_grid_columns(816.0), 10);
        assert_eq!(app_grid_columns(700.0), 8);
        assert_eq!(app_grid_columns(596.0), 8);
        assert_eq!(app_grid_columns(1200.0), 10);
    }

    #[test]
    fn quick_grid_columns_adds_tiles_as_window_widens_instead_of_stretching() {
        assert_eq!(quick_grid_columns(808.0), 10);
        assert_eq!(quick_grid_columns(588.0), 7);
        assert_eq!(quick_grid_columns(1148.0), 14);
        assert_eq!(quick_grid_columns(0.0), 1);
    }

    #[test]
    fn visible_order_shows_capped_apps_then_keeps_all_non_app_items() {
        let items = vec![
            row(RowKind::App, "微信"),
            row(RowKind::File, "Weixin"),
            row(RowKind::App, "A2"),
            row(RowKind::App, "A3"),
            row(RowKind::File, "weixin-auth"),
        ];
        let order = visible_item_order(&items, 2);
        assert_eq!(order, vec![0, 1, 2, 4], "超出单排上限的应用隐藏，文件全部保留");
        assert_eq!(items[order[0]].name, "微信");
        assert_eq!(items[order[1]].name, "Weixin");
    }

    #[test]
    fn app_row_left_right_switches_apps_and_down_jumps_to_first_list_item() {
        // 可见顺序：应用原始下标 [0, 2] 在顶部一行，非应用列表 [1, 3] 在下方。
        let vis = [0usize, 2, 1, 3];
        let nav = |selected, dir| navigate_selection(&vis, 2, Some(2), selected, dir, 8);
        assert_eq!(nav(0, NavDirection::Right), Some(2));
        assert_eq!(nav(2, NavDirection::Right), Some(2), "到最后一个应用后保持不动");
        assert_eq!(nav(2, NavDirection::Left), Some(0));
        assert_eq!(nav(0, NavDirection::Left), Some(0), "到第一个应用后保持不动");
        assert_eq!(nav(0, NavDirection::Down), Some(1), "下键直接跳到下方列表第一项");
        assert_eq!(nav(2, NavDirection::Down), Some(1), "无论停在哪个应用，下键都到列表第一项");
        assert_eq!(nav(2, NavDirection::Up), Some(2), "应用行上键不离开应用行");
        assert_eq!(nav(2, NavDirection::PageDown), Some(1));
    }

    #[test]
    fn list_navigation_skips_apps_and_returns_to_last_selected_app() {
        let vis = [0usize, 2, 1, 3, 5, 7];
        let nav = |selected, dir| navigate_selection(&vis, 2, Some(2), selected, dir, 2);
        assert_eq!(nav(1, NavDirection::Down), Some(3));
        assert_eq!(nav(3, NavDirection::Left), Some(3), "列表内左右键不改变选中");
        assert_eq!(nav(3, NavDirection::Right), Some(3));
        assert_eq!(nav(1, NavDirection::Up), Some(2), "列表首项按上键回到上次选中的应用");
        assert_eq!(navigate_selection(&vis, 2, None, 1, NavDirection::Up, 2), Some(0));
        assert_eq!(
            navigate_selection(&vis, 2, Some(99), 1, NavDirection::Up, 2),
            Some(0),
            "记录的应用已不在当前应用行时回到首个应用"
        );
        assert_eq!(nav(1, NavDirection::PageDown), Some(5));
        assert_eq!(nav(5, NavDirection::PageUp), Some(1));
    }

    #[test]
    fn app_row_without_list_keeps_selection_on_down_and_up() {
        let vis = [0usize, 1];
        assert_eq!(navigate_selection(&vis, 2, None, 1, NavDirection::Down, 8), Some(1));
        assert_eq!(navigate_selection(&vis, 2, None, 1, NavDirection::Up, 8), Some(1));
    }

    #[test]
    fn app_row_actions_keep_open_only() {
        let actions: Vec<RowAction> = row_actions_for(RowKind::App, false)
            .into_iter()
            .map(|(a, _, _)| a)
            .collect();
        assert_eq!(actions, vec![RowAction::Open]);
    }

    #[test]
    fn bridge_round_trips_model_and_drains_commands() {
        let bridge = LauncherBridge::new(LauncherModel::default(), || {});
        assert_eq!(bridge.model_generation(), 1);
        let mut m = base_model();
        m.query = "next".to_string();
        bridge.set_model(m);
        assert_eq!(bridge.model_generation(), 2);
        assert_eq!(bridge.model().query, "next");
        bridge.push_command(LauncherCommand::ClearQuery);
        bridge.push_command(LauncherCommand::TogglePreview);
        let cmds = bridge.take_commands();
        assert_eq!(cmds, vec![LauncherCommand::ClearQuery, LauncherCommand::TogglePreview]);
        assert!(bridge.take_commands().is_empty());
        bridge.request_show(true);
        assert!(bridge.visible_requested());
        assert_eq!(bridge.focus_serial(), 1);
        bridge.request_hide();
        assert!(!bridge.visible_requested());
        bridge.shutdown();
        assert!(bridge.is_shutdown());
    }

    #[test]
    fn state_pending_query_is_not_overwritten_by_stale_model_echo() {
        // 本地刚输入的新查询在应用快照尚未回显前必须保留，模拟两帧同步逻辑。
        let mut state = LauncherState::new();
        state.editor.set_text("report");
        state.pending_query = Some("report".to_string());
        let stale = LauncherModel {
            query: "".to_string(),
            ..Default::default()
        };
        if let Some(pending) = &state.pending_query {
            if stale.query == *pending {
                state.pending_query = None;
            }
        } else if stale.query != state.editor.text() {
            state.editor.set_text(&stale.query);
        }
        assert_eq!(state.editor.text(), "report");
        assert_eq!(state.pending_query.as_deref(), Some("report"));
    }
}
