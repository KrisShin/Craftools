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

use std::collections::{HashMap, HashSet};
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
use crate::input::{CursorKind, FrameInput, InputEvent, PointerButton};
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
pub const MIN_HEIGHT: f32 = 560.0;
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
    /// 固定到「常用」/取消固定（搜索结果右键菜单与行内动作共用）。
    ToggleQuickPin,
    /// 以管理员身份运行（Win32 应用、脚本文件）。
    RunAsAdmin,
    /// 在此位置打开终端（文件所在目录 / 文件夹自身）。
    OpenTerminal,
    /// 走官方卸载通道卸载应用。
    Uninstall,
}

impl RowAction {
    /// 窗口内右键菜单项文字（按条目状态变化，如固定/取消固定、复制路径/复制）。
    pub fn menu_label(self, row: &LauncherRow) -> &'static str {
        match self {
            RowAction::Open => "打开",
            RowAction::Reveal => "定位到文件",
            RowAction::Copy => {
                if row.kind == RowKind::File {
                    "复制路径"
                } else {
                    "复制"
                }
            }
            RowAction::ToggleQuickPin => {
                if row.pinned {
                    "取消固定"
                } else {
                    "固定到常用"
                }
            }
            RowAction::Pin => {
                if row.pinned {
                    "取消置顶"
                } else {
                    "置顶笔记"
                }
            }
            RowAction::Edit => {
                if row.kind == RowKind::File {
                    "编辑"
                } else {
                    "编辑笔记"
                }
            }
            RowAction::Delete => "删除笔记",
            RowAction::RunAsAdmin => "以管理员身份运行",
            RowAction::OpenTerminal => "在此位置打开终端",
            RowAction::Uninstall => "卸载",
        }
    }

    /// 右键菜单项左侧图标（沿用结果行操作图标）。
    pub fn menu_icon_slot(self) -> IconSlot {
        match self {
            RowAction::Open => IconSlot::RowActionOpen,
            RowAction::Reveal => IconSlot::RowActionReveal,
            RowAction::Copy => IconSlot::RowActionCopy,
            RowAction::ToggleQuickPin | RowAction::Pin => IconSlot::RowActionPin,
            RowAction::Edit => IconSlot::RowActionEdit,
            RowAction::Delete => IconSlot::RowActionDelete,
            RowAction::RunAsAdmin => IconSlot::RowActionAdmin,
            RowAction::OpenTerminal => IconSlot::RowActionTerminal,
            RowAction::Uninstall => IconSlot::RowActionUninstall,
        }
    }

    /// 菜单分组：同组项目之间不画分隔线，组间画分隔线（打开 | 固定 | 定位/复制）。
    fn menu_group(self) -> u8 {
        match self {
            RowAction::Open => 0,
            RowAction::ToggleQuickPin | RowAction::Pin => 1,
            RowAction::Reveal
            | RowAction::Copy
            | RowAction::Edit
            | RowAction::Delete
            | RowAction::RunAsAdmin
            | RowAction::OpenTerminal => 2,
            RowAction::Uninstall => 3,
        }
    }
}

/// 结果条目的类型徽章：在混排结果列表中显式区分文件/文件夹/应用/命令/书签/笔记/计算，
/// 避免只靠图标形状与副标题猜测条目类别。所有类型都带文字标签（不仅靠颜色区分）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowTypeBadge {
    File,
    Folder,
    App,
    Command,
    Bookmark,
    Note,
    Calculator,
}

impl RowTypeBadge {
    /// 徽章文字（中文源文案，界面绘制时经 i18n 翻译）。
    pub fn label(self) -> &'static str {
        match self {
            RowTypeBadge::File => "文件",
            RowTypeBadge::Folder => "文件夹",
            RowTypeBadge::App => "应用",
            RowTypeBadge::Command => "命令",
            RowTypeBadge::Bookmark => "书签",
            RowTypeBadge::Note => "笔记",
            RowTypeBadge::Calculator => "计算",
        }
    }

    /// 类型专属强调色（统一取自 Palette 的图标语义色，保证深/浅主题对比度）。
    pub fn accent_color(self, p: &Palette) -> Color {
        match self {
            RowTypeBadge::File => p.icon_file,
            RowTypeBadge::Folder => p.icon_folder,
            RowTypeBadge::App => p.icon_app,
            RowTypeBadge::Command => p.warning,
            RowTypeBadge::Bookmark => p.success,
            RowTypeBadge::Note => p.icon_doc,
            RowTypeBadge::Calculator => p.accent,
        }
    }

    /// 当前界面语言下的徽章文字。徽章使用单数类型名词（File/Folder/App…），
    /// 与分类页签复数的译名表词条（Files/Folders/Apps…）刻意区分，因此不走通用词条表。
    pub fn localized_label(self) -> &'static str {
        match craftools_core::i18n::current() {
            craftools_core::i18n::Language::SimplifiedChinese => self.label(),
            craftools_core::i18n::Language::English => match self {
                RowTypeBadge::File => "File",
                RowTypeBadge::Folder => "Folder",
                RowTypeBadge::App => "App",
                RowTypeBadge::Command => "Command",
                RowTypeBadge::Bookmark => "Bookmark",
                RowTypeBadge::Note => "Note",
                RowTypeBadge::Calculator => "Calc",
            },
        }
    }
}

/// 由结果行推导类型徽章：文件类按是否为文件夹细分，其余按条目类别。
pub fn row_type_badge(row: &LauncherRow) -> RowTypeBadge {
    match row.kind {
        RowKind::App => RowTypeBadge::App,
        RowKind::Note => RowTypeBadge::Note,
        RowKind::Calculator => RowTypeBadge::Calculator,
        RowKind::File => {
            if row.glyph == LauncherGlyph::Folder {
                RowTypeBadge::Folder
            } else {
                RowTypeBadge::File
            }
        }
        RowKind::Other => match row.glyph {
            LauncherGlyph::Command => RowTypeBadge::Command,
            LauncherGlyph::Bookmark => RowTypeBadge::Bookmark,
            _ => RowTypeBadge::File,
        },
    }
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
    /// 右键菜单项（按条目类型与状态由应用侧计算，菜单由启动器窗口自绘）。
    pub menu_actions: Vec<RowAction>,
}

/// 主界面「常用 / 最近」两行快捷格子（用于区分拖拽排序与命令归属）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickRow {
    Frequent,
    Recent,
}

impl QuickRow {
    pub fn tag(self) -> &'static str {
        match self {
            QuickRow::Frequent => "frequent",
            QuickRow::Recent => "recent",
        }
    }

    pub fn index(self) -> usize {
        match self {
            QuickRow::Frequent => 0,
            QuickRow::Recent => 1,
        }
    }
}

/// 主界面「常用 / 最近」快捷区的一个格子（复用顶部应用格子布局：图标在上、名称在下）。
/// `key` 是应用侧常用命中统计键，点击时原样回传给应用解析并执行。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LauncherQuickTile {
    pub key: String,
    pub row: LauncherRow,
    /// 已固定到「常用」：固定在常用行最前、顺序由用户拖拽决定，不参与自动淘汰/重排。
    pub pinned: bool,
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
    /// 最近行独立于固定状态：固定某条最近项后它仍留在最近行，行不会因固定而消失。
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
    /// 点击快捷格子右上角图钉按钮：切换该条目的固定状态。
    ToggleQuickPin { key: String },
    /// 快捷行内拖拽重排：把 `key` 移动到该行第 `to` 个槽位（最终下标）。
    ReorderQuick { row: QuickRow, key: String, to: usize },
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
fn quick_pin_btn_id(tag: &str, index: usize) -> WidgetId {
    WidgetId::new(&format!("launcher_quick_pin_{tag}_{index}"))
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

/// 「常用 / 最近」快捷行内拖拽排序状态：按下任意格子在移动超过阈值后进入 active，
/// 松手时发出该行的重排命令（未移动则按单击激活）。
#[derive(Clone, Debug, PartialEq)]
pub struct QuickDragState {
    pub row: QuickRow,
    pub key: String,
    /// 起始槽位下标（当前视觉顺序中的位置）。
    pub from: usize,
    pub start: (f32, f32),
    pub pointer: (f32, f32),
    pub active: bool,
    /// 当前拖拽目标槽位（最终下标）。
    pub target: usize,
    /// 按下点相对格子左边的偏移，让拖拽中的格子跟手保持抓取点。
    pub grab_dx: f32,
    /// 拖拽开始时的视觉 key 顺序（含尚未落盘完成的预览顺序），用于实时计算换位预览。
    pub base_order: Vec<String>,
}

/// 快捷格子换位动画时长（毫秒）。
pub const QUICK_SLIDE_MS: f32 = 170.0;
/// 拖拽抬起时格子的轻微上浮量（DIP）。
const QUICK_DRAG_LIFT: f32 = 2.0;
/// 松手后等待应用回包前的预览顺序保留时长；超时仍未回包则回到模型顺序。
pub const QUICK_PENDING_ORDER_MS: u64 = 600;

/// 单个快捷格子的水平换位动画：`from → to` 的 cubic ease-out 过渡。
#[derive(Clone, Debug)]
pub struct QuickSlide {
    pub from: f32,
    pub to: f32,
    pub started: Instant,
    pub duration_ms: f32,
}

/// cubic ease-out：起步快、收尾慢，换位时能看清移动方向并干脆停稳。
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 计算 `from → to` 在 `now` 时刻的插值位置；`duration_ms` 结束后精确等于 `to`。
pub fn quick_slide_position(from: f32, to: f32, started: Instant, now: Instant, duration_ms: f32) -> f32 {
    if (from - to).abs() < 0.01 {
        return to;
    }
    let elapsed_ms = now.saturating_duration_since(started).as_secs_f32() * 1000.0;
    let t = (elapsed_ms / duration_ms.max(1.0)).clamp(0.0, 1.0);
    from + (to - from) * ease_out_cubic(t)
}

impl QuickSlide {
    pub fn at(x: f32, now: Instant) -> Self {
        Self {
            from: x,
            to: x,
            started: now,
            duration_ms: QUICK_SLIDE_MS,
        }
    }

    pub fn jump(from: f32, to: f32, now: Instant) -> Self {
        Self {
            from,
            to,
            started: now,
            duration_ms: QUICK_SLIDE_MS,
        }
    }

    pub fn position(&self, now: Instant) -> f32 {
        quick_slide_position(self.from, self.to, self.started, now, self.duration_ms)
    }

    /// 换位动画是否已结束（起点与终点重合或时长走完）。
    pub fn settled(&self, now: Instant) -> bool {
        (self.from - self.to).abs() < 0.01
            || now.saturating_duration_since(self.started).as_secs_f32() * 1000.0 >= self.duration_ms
    }

    /// 从指定当前位置直接起一段到新目标的过渡（松手时拖拽格子从指针位置归位）。
    pub fn jump_from(&mut self, from: f32, to: f32, now: Instant) {
        if (from - to).abs() < 0.01 {
            *self = Self::at(to, now);
            return;
        }
        self.from = from;
        self.to = to;
        self.started = now;
        self.duration_ms = QUICK_SLIDE_MS;
    }

    /// 目标槽位变化时从当前位置重新起一段过渡，连续拖拽换位不会瞬移或叠加抖动。
    pub fn retarget_to(&mut self, target: f32, now: Instant) {
        if (self.to - target).abs() < 0.01 {
            return;
        }
        let current = self.position(now);
        self.from = current;
        self.to = target;
        self.started = now;
    }
}

/// 单行快捷格子的动画与待回包预览顺序状态。
#[derive(Clone, Debug, Default)]
pub struct QuickRowAnim {
    /// key → 当前水平位置动画。
    pub slides: HashMap<String, QuickSlide>,
    /// 松手后等待应用模型回包期间维持的预览顺序及过期时间。
    pub pending_order: Option<(Vec<String>, Instant)>,
}

/// 根据拖拽起点顺序与目标槽位计算实时换位预览顺序：
/// 语义与 `QuickPins::move_item` 一致——先移除 `from` 处 key，再插入最终下标 `to`。
pub fn quick_preview_order(base: &[String], from: usize, to: usize) -> Vec<String> {
    if base.is_empty() || from >= base.len() {
        return base.to_vec();
    }
    let target = to.min(base.len() - 1);
    let mut out = base.to_vec();
    let key = out.remove(from);
    out.insert(target, key);
    out
}

/// 解析本行当前应使用的视觉顺序：优先沿用松手后的待回包预览顺序
/// （模型回包一致、key 集合变化或超时后清除），否则使用模型顺序。
fn resolve_quick_visual_order(
    anim: &mut QuickRowAnim,
    model_keys: &[String],
    now: Instant,
) -> Vec<String> {
    if let Some((pending, until)) = anim.pending_order.clone() {
        let same_set = pending.len() == model_keys.len()
            && pending.iter().all(|k| model_keys.contains(k));
        if !same_set || now > until {
            anim.pending_order = None;
        } else if pending == model_keys {
            anim.pending_order = None;
            return model_keys.to_vec();
        } else {
            return pending;
        }
    }
    model_keys.to_vec()
}

/// 按视觉顺序把每个格子的目标槽位设为 `row_x + slot * step` 并清理已消失的 key；
/// `skip_key`（正在被拖拽的格子）不更新槽位目标，由松手时从指针位置单独过渡。
fn sync_quick_row_slides(
    anim: &mut QuickRowAnim,
    visual_order: &[String],
    row_x: f32,
    step: f32,
    now: Instant,
    skip_key: Option<&str>,
) {
    let keys: HashSet<&str> = visual_order.iter().map(String::as_str).collect();
    anim.slides.retain(|k, _| keys.contains(k.as_str()));
    for (slot, key) in visual_order.iter().enumerate() {
        if skip_key == Some(key.as_str()) {
            continue;
        }
        let target_x = row_x + slot as f32 * step;
        match anim.slides.get_mut(key) {
            Some(slide) => slide.retarget_to(target_x, now),
            None => {
                anim.slides.insert(key.clone(), QuickSlide::at(target_x, now));
            }
        }
    }
}

/// 启动器本地界面状态（文本编辑器、选区、待发命令）。
/// 搜索结果窗口内右键菜单的状态（菜单直接绘制在启动器窗口内，不弹系统原生菜单）。
#[derive(Clone, Debug, PartialEq)]
pub struct ContextMenuState {
    pub index: usize,
    /// 触发右键时的指针位置（窗口 DIP 坐标），作为菜单左上角锚点，绘制时夹在窗口内。
    pub anchor: (f32, f32),
    /// 当前悬停项在菜单项列表中的序号（鼠标或键盘 Up/Down 设置）。
    pub hover: Option<usize>,
}

/// 菜单尺寸常量（DIP）：项高、上下内边距、分隔线高度与图标/文字布局。
const MENU_ITEM_H: f32 = 32.0;
const MENU_PAD_Y: f32 = 6.0;
const MENU_SEP_H: f32 = 9.0;
const MENU_ICON_COL: f32 = 32.0;
const MENU_PAD_RIGHT: f32 = 18.0;
const MENU_MIN_W: f32 = 176.0;
const MENU_MAX_W: f32 = 280.0;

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
    /// 「常用 / 最近」快捷行拖拽排序状态（同一时刻只可能有一行在拖拽）。
    pub quick_drag: Option<QuickDragState>,
    /// 两行快捷格子的换位动画与待回包预览顺序（下标见 [`QuickRow::index`]）。
    pub quick_anims: [QuickRowAnim; 2],
    /// 最近一次按下落在快捷格子右上角图钉按钮上的条目 key（抬起前用于抑制格子单击打开）。
    pub quick_pin_press: Option<String>,
    /// 搜索结果/应用格子的右键菜单（窗口内自绘）。
    pub context_menu: Option<ContextMenuState>,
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
            quick_drag: None,
            quick_anims: [QuickRowAnim::default(), QuickRowAnim::default()],
            quick_pin_press: None,
            context_menu: None,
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

    /// 是否仍有快捷行换位动画/拖拽预览/待回包顺序需要继续绘制下一帧。
    /// 窗口线程据此在 20ms 帧循环中持续请求重绘，动画收敛后自动停止，不空转。
    pub fn quick_animation_active(&self, now: Instant) -> bool {
        let dragging = self.quick_drag.as_ref().is_some_and(|d| d.active);
        dragging
            || self.quick_anims.iter().any(|anim| {
                anim.pending_order.is_some()
                    || anim.slides.values().any(|slide| !slide.settled(now))
            })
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
/// 加入常用/最近固定行后行高与图标收紧，让首页在保留完整欢迎区提示的前提下仍无需滚动。
pub const QUICK_TILE_W: f32 = 72.0;
const QUICK_TILE_H: f32 = 62.0;
const QUICK_TILE_GAP: f32 = 8.0;
const QUICK_ICON_SZ: f32 = 30.0;
const QUICK_HEADER_H: f32 = 16.0;
const QUICK_ROW_TAIL: f32 = 4.0;
const QUICK_DRAG_THRESHOLD: f32 = 6.0;
/// 快捷格子右上角悬浮图钉按钮的边长（命中区）。
const QUICK_PIN_BTN: f32 = 18.0;

/// 快捷格子右上角图钉按钮的矩形：悬浮在格子右上角内侧。
pub fn quick_pin_rect(tile: Rect) -> Rect {
    Rect::new(tile.right() - QUICK_PIN_BTN - 2.0, tile.y + 2.0, QUICK_PIN_BTN, QUICK_PIN_BTN)
}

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

/// 结果列表列几何：按行右边界与名称起点返回 `(time_right, size_right, name_max)`。
/// 行尾动作区固定预留最多 4 个按钮（4 × 26px）+ 12px 间隔，大小与修改时间列各 104px，
/// 名称/路径列宽止于大小列左侧 8px；列标题与所有结果行共用，保证不同类型行与标题对齐。
fn result_column_edges(row_right: f32, text_x: f32) -> (f32, f32, f32) {
    let time_right = row_right - 8.0 - 104.0 - 12.0;
    let size_right = time_right - 104.0;
    let name_max = (size_right - 104.0 - text_x - 8.0).max(40.0);
    (time_right, size_right, name_max)
}

/// 拖拽时按固定格子中心计算目标插入位置：落在某格右半区 → 该格之后，左半区 → 之前；结果夹在 `0..=len-1`。
pub fn quick_drag_target_index(rects: &[Rect], pointer_x: f32) -> usize {
    if rects.is_empty() {
        return 0;
    }
    let mut target = 0usize;
    for r in rects {
        if pointer_x > r.x + r.w * 0.5 {
            target += 1;
        }
    }
    target.min(rects.len() - 1)
}

/// 绘制「常用 / 最近」快捷行并返回占用高度：标题行 + 单排格子。
/// 格子使用固定尺寸（`QUICK_TILE_W` × `QUICK_TILE_H`、固定图标 `QUICK_ICON_SZ`），
/// 图标在上、名称在下；每排列数由可用宽度按固定步进算出，窗口越宽显示越多条目。
/// 单击即执行（`ActivateQuick`），不参与搜索结果选区；每个格子右上角悬浮图钉按钮切换固定状态
/// （`ToggleQuickPin`；已固定的格子为强调色实底，未固定为弱化图标，悬停时高亮），不再用右键固定；
/// 两行全部格子都可拖拽调整顺序：按住移动超过阈值进入拖拽，拖拽中按预览顺序实时换位并让其它格子
/// 以换位动画滑到新槽位，被拖格子跟手抬升，松手发 `ReorderQuick { row, key, to }` 并平滑回位。
#[allow(clippy::too_many_arguments)]
fn draw_quick_tile_row(
    ui: &mut Ui<'_, '_>,
    state: &mut LauncherState,
    p: &Palette,
    x: f32,
    y: f32,
    w: f32,
    row: QuickRow,
    title: &str,
    tiles: &[LauncherQuickTile],
) -> f32 {
    let header_h = QUICK_HEADER_H;
    let gap = QUICK_TILE_GAP;
    let tile_w = QUICK_TILE_W;
    let icon_sz = QUICK_ICON_SZ;
    let tile_h = QUICK_TILE_H;
    let tag = row.tag();
    let row_idx = row.index();
    let cols = quick_grid_columns(w);
    ui.text_row(
        title,
        x + 2.0,
        y,
        w.max(40.0),
        header_h,
        12.0,
        SEMI,
        p.text_secondary,
        TextAlign::Leading,
    );
    let tiles_y = y + header_h;
    let step = tile_w + gap;
    let shown = tiles.len().min(cols);
    let slot_rects: Vec<Rect> = (0..shown)
        .map(|k| Rect::new(x + k as f32 * step, tiles_y, tile_w, tile_h))
        .collect();
    let shown_tiles = &tiles[..shown];
    let shown_keys: Vec<String> = shown_tiles.iter().map(|t| t.key.clone()).collect();
    let now = Instant::now();

    // 本帧输入前的视觉顺序与仍在进行的拖拽（用于按下命中判定）。
    let mut visual_order = resolve_quick_visual_order(&mut state.quick_anims[row_idx], &shown_keys, now);
    let active_drag = state
        .quick_drag
        .as_ref()
        .filter(|d| d.row == row && d.active)
        .map(|d| (d.key.clone(), d.pointer, d.grab_dx, d.base_order.clone(), d.from, d.target));
    if let Some((_, _, _, base, from, target)) = &active_drag {
        visual_order = quick_preview_order(base, *from, *target);
    }
    sync_quick_row_slides(
        &mut state.quick_anims[row_idx],
        &visual_order,
        x,
        step,
        now,
        active_drag.as_ref().map(|(k, ..)| k.as_str()),
    );

    // 图钉按钮按下标记：按下发生在图钉按钮上的那一次抬起不应被当作单击打开格子，也不启动拖拽。
    let pin_down = ui.input.events.iter().find_map(|ev| match ev {
        InputEvent::PointerDown { button: PointerButton::Left, x: px, y: py, .. } => Some((*px, *py)),
        _ => None,
    });
    let mut drag_start: Option<QuickDragState> = None;
    if let Some((px, py)) = pin_down {
        let mut pin_hit: Option<String> = None;
        let mut tile_hit: Option<(String, Rect)> = None;
        for key in &visual_order {
            let rect = if let Some((dk, ptr, grab_dx, ..)) = &active_drag {
                if dk == key {
                    Rect::new(ptr.0 - *grab_dx, tiles_y - QUICK_DRAG_LIFT, tile_w, tile_h)
                } else {
                    match state.quick_anims[row_idx].slides.get(key) {
                        Some(slide) => Rect::new(slide.position(now), tiles_y, tile_w, tile_h),
                        None => continue,
                    }
                }
            } else {
                match state.quick_anims[row_idx].slides.get(key) {
                    Some(slide) => Rect::new(slide.position(now), tiles_y, tile_w, tile_h),
                    None => continue,
                }
            };
            if quick_pin_rect(rect).contains(px, py) {
                pin_hit = Some(key.clone());
                break;
            }
            if tile_hit.is_none() && rect.contains(px, py) {
                tile_hit = Some((key.clone(), rect));
            }
        }
        if let Some(key) = pin_hit {
            state.quick_pin_press = Some(key);
        } else if let Some((key, rect)) = tile_hit {
            if state.quick_drag.is_none() {
                if let Some(from) = visual_order.iter().position(|k| k == &key) {
                    drag_start = Some(QuickDragState {
                        row,
                        key,
                        from,
                        start: (px, py),
                        pointer: (px, py),
                        active: false,
                        target: from,
                        grab_dx: px - rect.x,
                        base_order: visual_order.clone(),
                    });
                }
            }
        }
    }
    if state.quick_drag.is_none() {
        if let Some(drag) = drag_start {
            state.quick_drag = Some(drag);
        }
    }
    // 窗口失焦或系统吞掉抬起消息（pointer_down 已释放却没有 PointerUp）时放弃本次拖拽，
    // 避免隐藏/再次唤起后残留一个跟随旧指针的拖拽态。
    if state
        .quick_drag
        .as_ref()
        .is_some_and(|d| d.row == row && !ui.input.pointer_down && !ui.input.left_released())
    {
        state.quick_drag = None;
    }
    let pin_press_before_release = state.quick_pin_press.clone();
    if ui.input.left_released() {
        state.quick_pin_press = None;
    }
    let mut suppress_click_key: Option<String> = if ui.input.left_released() {
        pin_press_before_release
    } else {
        None
    };

    // 两行共用的拖拽排序状态机（按行归属处理）。
    if let Some(drag) = state.quick_drag.as_mut().filter(|d| d.row == row) {
        if let Some((px, py)) = ui.input.pointer {
            drag.pointer = (px, py);
        }
        if !drag.active {
            let dx = drag.pointer.0 - drag.start.0;
            let dy = drag.pointer.1 - drag.start.1;
            if dx * dx + dy * dy > QUICK_DRAG_THRESHOLD * QUICK_DRAG_THRESHOLD {
                drag.active = true;
                ui.state.focus = None;
            }
        }
        if drag.active {
            drag.target = quick_drag_target_index(&slot_rects, drag.pointer.0);
        }
        if ui.input.left_released() {
            let drag = state.quick_drag.take().expect("checked above");
            suppress_click_key = Some(drag.key.clone());
            if drag.active {
                let preview = quick_preview_order(&drag.base_order, drag.from, drag.target);
                let ghost_x = drag.pointer.0 - drag.grab_dx;
                let target_idx = drag.target.min(shown.saturating_sub(1));
                let target_x = x + target_idx as f32 * step;
                let anim = &mut state.quick_anims[row_idx];
                anim.pending_order = Some((
                    preview,
                    now + Duration::from_millis(QUICK_PENDING_ORDER_MS),
                ));
                match anim.slides.get_mut(&drag.key) {
                    Some(slide) => slide.jump_from(ghost_x, target_x, now),
                    None => {
                        anim.slides
                            .insert(drag.key.clone(), QuickSlide::jump(ghost_x, target_x, now));
                    }
                }
                if drag.target != drag.from {
                    state.push(LauncherCommand::ReorderQuick {
                        row,
                        key: drag.key,
                        to: drag.target,
                    });
                }
            } else {
                state.push(LauncherCommand::ActivateQuick { key: drag.key });
            }
        }
    }

    // 输入处理后的最终视觉顺序：拖拽中为实时预览，松手后为待回包预览顺序。
    let dragging = state
        .quick_drag
        .as_ref()
        .filter(|d| d.row == row && d.active)
        .map(|d| (d.key.clone(), d.pointer, d.grab_dx));
    let mut final_order = resolve_quick_visual_order(&mut state.quick_anims[row_idx], &shown_keys, now);
    if let Some(d) = state.quick_drag.as_ref().filter(|d| d.row == row && d.active) {
        final_order = quick_preview_order(&d.base_order, d.from, d.target);
    }
    sync_quick_row_slides(
        &mut state.quick_anims[row_idx],
        &final_order,
        x,
        step,
        now,
        dragging.as_ref().map(|(k, _, _)| k.as_str()),
    );
    let mut draw_keys = final_order;
    if let Some((key, _, _)) = &dragging {
        draw_keys.retain(|k| k != key);
        if shown_keys.iter().any(|k| k == key) {
            draw_keys.push(key.clone());
        }
    }

    for key in &draw_keys {
        let Some(tile_idx) = shown_tiles.iter().position(|t| &t.key == key) else {
            continue;
        };
        let tile = &tiles[tile_idx];
        let is_dragged = dragging.as_ref().is_some_and(|(dk, _, _)| dk == key);
        let rect = if is_dragged {
            let (_, pointer, grab_dx) = dragging.as_ref().expect("is_dragged implies dragging");
            Rect::new(pointer.0 - *grab_dx, tiles_y - QUICK_DRAG_LIFT, tile_w, tile_h)
        } else {
            let sx = state.quick_anims[row_idx]
                .slides
                .get(key)
                .map(|slide| slide.position(now))
                .unwrap_or(slot_rects[tile_idx.min(shown.saturating_sub(1))].x);
            Rect::new(sx, tiles_y, tile_w, tile_h)
        };
        let it = ui.interact(quick_tile_id(tag, tile_idx), rect, true);
        if it.pressed_this_frame {
            ui.state.focus = None;
        }
        if is_dragged {
            ui.state.cursor = CursorKind::SizeAll;
            ui.fill_rounded(
                rect.translate(0.0, 3.0).inset(-2.0, -2.0),
                14.0,
                Color::black_a(38),
            );
            let fill = Color::lerp(p.glass.control_hover.top, p.accent, 0.16);
            ui.fill_rounded(rect, 12.0, fill);
            ui.stroke_rounded(rect, 12.0, p.accent, 1.5);
        } else if it.hovered {
            ui.state.cursor = CursorKind::Hand;
            let fill = Color::lerp(p.glass.control_hover.top, p.accent, 0.12);
            let stroke = Color::lerp(p.glass.control_active.rim_b, p.accent, 0.45);
            ui.fill_rounded(rect, 12.0, fill);
            ui.stroke_rounded(rect, 12.0, stroke, 1.0);
        }
        // 右上角悬浮图钉按钮：始终显示（已固定为强调色实底，未固定为弱化图标，悬停时高亮）。
        let pin_rect = quick_pin_rect(rect);
        let pin_it = ui.interact(quick_pin_btn_id(tag, tile_idx), pin_rect, true);
        if tile.pinned || pin_it.hovered {
            let fill = if tile.pinned {
                Color::from_rgba_unmultiplied(p.accent.r, p.accent.g, p.accent.b, 48)
            } else {
                p.glass.control_hover.top
            };
            ui.fill_rounded(pin_rect, 6.0, fill);
            if pin_it.hovered {
                ui.stroke_rounded(
                    pin_rect,
                    6.0,
                    Color::lerp(p.glass.control_active.rim_b, p.accent, 0.5),
                    1.0,
                );
            }
        } else if it.hovered {
            ui.fill_rounded(pin_rect, 6.0, p.glass.control_hover.top);
        }
        {
            let d = crate::icon::icon_def(IconSlot::RowActionPin);
            let color = if tile.pinned {
                p.accent
            } else if pin_it.hovered || it.hovered {
                p.text_secondary
            } else {
                p.text_muted
            };
            ui.icon(d.icon, pin_rect.x + pin_rect.w * 0.5, pin_rect.y + pin_rect.h * 0.5, 11.5, color);
        }
        if pin_it.clicked {
            ui.state.focus = None;
            state.push(LauncherCommand::ToggleQuickPin { key: tile.key.clone() });
            continue;
        }
        let cx = rect.x + tile_w * 0.5;
        let icon_cy = rect.y + 6.0 + icon_sz * 0.5;
        let drew = tile
            .row
            .shell_icon
            .as_ref()
            .map(|icon| ui.shell_icon(icon, cx, icon_cy, icon_sz))
            .unwrap_or(false);
        if !drew {
            let d = crate::icon::icon_def(tile.row.glyph.icon_slot());
            ui.icon(d.icon, cx, icon_cy, icon_sz * 0.8, d.color(p));
        }
        let shown_name = elide_raw(ui, &tile.row.name, 11.0, SEMI, (tile_w - 8.0).max(20.0));
        ui.text_row_raw(
            &shown_name,
            rect.x + 2.0,
            rect.y + 6.0 + icon_sz + 3.0,
            tile_w - 4.0,
            15.0,
            11.0,
            SEMI,
            p.text,
            TextAlign::Center,
        );
        if suppress_click_key.as_deref() == Some(tile.key.as_str()) {
            continue;
        }
        if it.clicked || it.double_clicked {
            state.push(LauncherCommand::ActivateQuick {
                key: tile.key.clone(),
            });
        }
    }
    if tiles.is_empty() {
        header_h + QUICK_ROW_TAIL
    } else {
        header_h + tile_h + QUICK_ROW_TAIL
    }
}

/// 首页欢迎区（空查询）紧凑程度：始终保留 Logo、标题、副标题、语法提示胶囊、分隔线与快捷动作按钮，
/// 只按可用高度在「宽松」与「紧凑」两档字号/间距之间切换，并配合垂直居中，绝不隐藏内容或滚动。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EmptyStatePlan {
    /// 紧凑档：图标+标题+副标题排成一行横向组合，胶囊与按钮更小，适配最小窗口高度。
    pub compact: bool,
    pub logo_size: f32,
    pub tagline_size: f32,
    pub tagline_h: f32,
    pub subtitle_size: f32,
    pub subtitle_h: f32,
    pub pill_h: f32,
    pub pill_pad_x: f32,
    pub pill_gap_x: f32,
    pub pill_gap_y: f32,
    pub action_h: f32,
    pub action_pad_x: f32,
    pub action_gap_x: f32,
}

/// 按空状态可用高度（DIP）选择欢迎区排版档位；两档都展示全部内容（Logo/标题/副标题/语法提示/
/// 分隔线/快捷动作），不再按高度删减提示内容。
pub fn empty_state_plan(avail_h: f32) -> EmptyStatePlan {
    if avail_h >= 250.0 {
        EmptyStatePlan {
            compact: false,
            logo_size: 46.0,
            tagline_size: 19.0,
            tagline_h: 26.0,
            subtitle_size: 12.5,
            subtitle_h: 20.0,
            pill_h: 28.0,
            pill_pad_x: 13.0,
            pill_gap_x: 6.0,
            pill_gap_y: 6.0,
            action_h: 32.0,
            action_pad_x: 14.0,
            action_gap_x: 8.0,
        }
    } else {
        EmptyStatePlan {
            compact: true,
            logo_size: 36.0,
            tagline_size: 16.0,
            tagline_h: 21.0,
            subtitle_size: 11.5,
            subtitle_h: 17.0,
            pill_h: 25.0,
            pill_pad_x: 10.0,
            pill_gap_x: 5.0,
            pill_gap_y: 5.0,
            action_h: 28.0,
            action_pad_x: 10.0,
            action_gap_x: 6.0,
        }
    }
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
    // 右键菜单由窗口自绘：帧初取出旧菜单，列表/应用格子在右键时写入新菜单。
    let prior_context_menu = state.context_menu.take();
    let context_menu_open = prior_context_menu.is_some();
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
    // 右键菜单打开时屏蔽底层左键与滚轮事件，避免点击菜单项/空白处误触发行、格子与控件。
    let filtered_input = (suppress_space || context_menu_open).then(|| {
        let mut fi = input.clone();
        fi.events.retain(|ev| {
            let drop_space = suppress_space
                && (matches!(ev, InputEvent::KeyDown { vk, .. } if *vk == VK_SPACE.0 as u32)
                    || matches!(ev, InputEvent::Char { ch } if *ch == b' ' as u16));
            let drop_pointer = context_menu_open
                && matches!(
                    ev,
                    InputEvent::PointerDown { button: PointerButton::Left, .. }
                        | InputEvent::PointerUp { button: PointerButton::Left, .. }
                        | InputEvent::Wheel { .. }
                );
            !drop_space && !drop_pointer
        });
        fi
    });
    let ui_input = filtered_input.as_ref().unwrap_or(input);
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
        // 空查询主界面：顶部「常用」「最近」两行快捷格子（某行为空时隐藏该行），下方欢迎区完整保留
        // Logo/标题/副标题/语法提示胶囊/分隔线/快捷动作，按剩余高度在宽松/紧凑两档排版间切换并垂直居中；
        // 直接绘制而不使用滚动区域——首页任何窗口尺寸下都不出现滚动条，也不删减提示内容。
        let mut quick_bottom = body.y;
        if !model.frequent_items.is_empty() {
            quick_bottom += draw_quick_tile_row(
                &mut ui,
                state,
                p,
                body.x,
                quick_bottom,
                body.w,
                QuickRow::Frequent,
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
                QuickRow::Recent,
                "最近",
                &model.recent_items,
            );
        }
        let avail_h = (body.bottom() - quick_bottom).max(0.0);
        let plan = empty_state_plan(avail_h);
        let center_x = body.x + body.w * 0.5;
        let tagline = "秒搜 · 预览 · 截图 · 录屏";
        let subtitle = "输入关键词即时检索文件、应用与笔记，支持前缀过滤、快捷笔记与算术计算";
        let header_h = if plan.compact {
            (plan.tagline_h + plan.subtitle_h).max(plan.logo_size)
        } else {
            plan.logo_size + 6.0 + plan.tagline_h + 2.0 + plan.subtitle_h
        };
        let syntaxes = [
            ("ext:pdf", "按扩展名"),
            ("content:关键词", "全文检索"),
            ("app:微信", "查找应用"),
            ("cmd:截图", "执行命令"),
            ("bm:文档", "打开书签"),
            ("note:内容", "保存 / 搜索笔记"),
            ("1+2*3", "快捷计算"),
        ];
        let pill_sizes: Vec<(f32, f32)> = syntaxes
            .iter()
            .map(|(s, d)| {
                let label = format!("{s}  ·  {d}");
                (
                    ui.measure(&label, 12.5, NORMAL) + plan.pill_pad_x * 2.0,
                    plan.pill_h,
                )
            })
            .collect();
        let (pill_rects, pills_total_h) =
            flow_layout(&pill_sizes, body.w, plan.pill_gap_x, plan.pill_gap_y);
        let actions = [
            (QuickAction::Screenshot, "截图", Some(IconSlot::ButtonScreenshotBrand), true),
            (QuickAction::Pin, "贴图", Some(IconSlot::ButtonPinText), false),
            (QuickAction::Record, "录屏", Some(IconSlot::ButtonRecordText), false),
            (QuickAction::Awake, "保持唤醒", Some(IconSlot::ButtonAwakeText), false),
            (QuickAction::Settings, "设置", Some(IconSlot::ButtonSettingsText), false),
        ];
        let action_sizes: Vec<(f32, f32)> = actions
            .iter()
            .map(|(_, label, icon, _)| {
                let tw = ui.measure(label, 12.5, SEMI);
                let iw = icon
                    .map(|s| crate::icon::icon_def(s).draw_size() + 6.0)
                    .unwrap_or(0.0);
                (tw + plan.action_pad_x * 2.0 + iw, plan.action_h)
            })
            .collect();
        let (action_rects, actions_total_h) =
            flow_layout(&action_sizes, body.w, plan.action_gap_x, 6.0);
        // 各段间距（紧凑档收紧，不删减任何内容）。
        let (top_gap, header_gap, pills_gap, sep_gap, bottom_gap) = if plan.compact {
            (4.0, 8.0, 8.0, 6.0, 4.0)
        } else {
            (8.0, 8.0, 10.0, 8.0, 4.0)
        };
        let sep_h = 1.0;
        let total_h = top_gap
            + header_h
            + header_gap
            + pills_total_h
            + pills_gap
            + sep_h
            + sep_gap
            + actions_total_h
            + bottom_gap;
        let mut y = quick_bottom + ((avail_h - total_h) * 0.5).max(top_gap * 0.5);
        // 1) 头部：宽松档 Logo/标题/副标题居中纵向堆叠；紧凑档排成一行（Logo 在左，标题与副标题在右）。
        if plan.compact {
            let text_w = ui
                .measure(tagline, plan.tagline_size, SEMI)
                .max(ui.measure(subtitle, plan.subtitle_size, NORMAL));
            let text_block_h = plan.tagline_h + plan.subtitle_h;
            let group_w = plan.logo_size + 10.0 + text_w;
            let gx = center_x - group_w * 0.5;
            let logo_y = y + (header_h - plan.logo_size) * 0.5;
            ui.brand_logo(Rect::new(gx, logo_y, plan.logo_size, plan.logo_size));
            let tx = gx + plan.logo_size + 10.0;
            let ty = y + (header_h - text_block_h) * 0.5;
            ui.text_row(
                tagline,
                tx,
                ty,
                text_w + 4.0,
                plan.tagline_h,
                plan.tagline_size,
                SEMI,
                p.text,
                TextAlign::Leading,
            );
            ui.text_row(
                subtitle,
                tx,
                ty + plan.tagline_h,
                text_w + 4.0,
                plan.subtitle_h,
                plan.subtitle_size,
                NORMAL,
                p.text_secondary,
                TextAlign::Leading,
            );
        } else {
            let tx = center_x - plan.logo_size * 0.5;
            ui.brand_logo(Rect::new(tx, y, plan.logo_size, plan.logo_size));
            let mut ty = y + plan.logo_size + 6.0;
            ui.text_row(
                tagline,
                body.x,
                ty,
                body.w,
                plan.tagline_h,
                plan.tagline_size,
                SEMI,
                p.text,
                TextAlign::Center,
            );
            ty += plan.tagline_h + 2.0;
            ui.text_row(
                subtitle,
                body.x,
                ty,
                body.w,
                plan.subtitle_h,
                plan.subtitle_size,
                NORMAL,
                p.text_secondary,
                TextAlign::Center,
            );
        }
        y += header_h + header_gap;
        // 2) 语法提示胶囊（完整保留 7 项，点击填入查询）。
        for (i, (syntax, _)) in syntaxes.iter().enumerate() {
            let rel = pill_rects[i];
            let r = Rect::new(body.x + rel.x, y + rel.y, rel.w, rel.h);
            let label = format!("{syntax}  ·  {}", syntaxes[i].1);
            if ui
                .pill(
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
        y += pills_total_h + pills_gap;
        // 3) 分隔线
        let sep_w = 520.0f32.min(body.w - 16.0);
        let sep_x = center_x - sep_w * 0.5;
        ui.separator(sep_x, sep_x + sep_w, y, p.text_muted);
        y += sep_h + sep_gap;
        // 4) 快捷动作按钮（完整保留 5 项）
        for (i, (action, label, icon, primary)) in actions.iter().enumerate() {
            let rel = action_rects[i];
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
                // 右键应用格子：在窗口内打开该应用的右键菜单（不触发打开）。
                let right_click_on_tile = ui.input.events.iter().find_map(|ev| match ev {
                    InputEvent::PointerDown { button: PointerButton::Right, x, y, .. }
                        if rect.contains(*x, *y) =>
                    {
                        Some((*x, *y))
                    }
                    _ => None,
                });
                if let Some((rx, ry)) = right_click_on_tile {
                    state.pending_selection = Some(item_idx);
                    state.selected = item_idx;
                    state.list_mode = true;
                    state.context_menu = Some(ContextMenuState {
                        index: item_idx,
                        anchor: (rx, ry),
                        hover: None,
                    });
                }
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
            // 类型徽章固定列宽：按本页出现的最宽标签计算，保证各行名称左对齐。
            let badge_col_w = list_indices
                .iter()
                .map(|&i| {
                    let label = row_type_badge(&model.items[i]).localized_label();
                    ui.measure_raw(label, 10.0, SEMI)
                })
                .fold(0.0_f32, f32::max)
                .max(30.0)
                + 16.0;
            let badge_x = body.x + 1.0 + 10.0 + 26.0 + 8.0;
            let name_x = badge_x + badge_col_w + 8.0;
            // 与结果行使用同一列右边界：行尾动作区固定预留最多 4 个按钮（4 × 26px）+ 12px 间隔，
            // 大小 / 修改时间各占 104px，名称与路径列止于大小列左侧 8px，避免长路径压到大小列。
            let (time_right, size_right, header_name_max) =
                result_column_edges(body.x + 1.0 + row_w, name_x);
            ui.text_row(
                "名称 / 位置",
                name_x,
                list_top,
                header_name_max,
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
                        // 右键结果行：选中并在窗口内打开右键菜单（坐标按滚动内容换算）。
                        let right_clicked = ui.input.events.iter().find_map(|ev| match ev {
                            InputEvent::PointerDown { button: PointerButton::Right, x, y, .. } => {
                                let (cx, cy_pt) = ui.content_point(*x, *y);
                                (viewport.contains(cx, cy_pt) && rect.contains(cx, cy_pt))
                                    .then_some((*x, *y))
                            }
                            _ => None,
                        });
                        if let Some((rx, ry)) = right_clicked {
                            state_ref.pending_selection = Some(item_idx);
                            state_ref.selected = item_idx;
                            state_ref.list_mode = true;
                            state_ref.context_menu = Some(ContextMenuState {
                                index: item_idx,
                                anchor: (rx, ry),
                                hover: None,
                            });
                        }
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
                        let actions_right = rect.right() - 8.0;
                        let actions_left = actions_right - actions.len() as f32 * 26.0;
                        // 列边界不随条目类型（动作按钮数量）变化，与列标题固定对齐。
                        let (time_right, size_right, _) =
                            result_column_edges(rect.right(), icon_tile.right() + 10.0);
                        // 类型徽章：图标右侧固定列，彩色浅底 + 同色文字，颜色之外还有文字标签。
                        let badge = row_type_badge(item);
                        let badge_color = badge.accent_color(p);
                        let badge_label = badge.localized_label();
                        let badge_w = (ui.measure_raw(badge_label, 10.0, SEMI) + 14.0).min(badge_col_w);
                        let badge_rect = Rect::new(icon_tile.right() + 8.0, cy - 9.0, badge_w, 18.0);
                        let badge_fill = Color::from_rgba_unmultiplied(badge_color.r, badge_color.g, badge_color.b, 34);
                        let badge_stroke = Color::from_rgba_unmultiplied(badge_color.r, badge_color.g, badge_color.b, 78);
                        ui.fill_rounded(badge_rect, 9.0, badge_fill);
                        ui.stroke_rounded(badge_rect, 9.0, badge_stroke, 1.0);
                        let badge_fg = if selected {
                            Color::lerp(badge_color, p.selection_text, 0.35)
                        } else {
                            Color::lerp(badge_color, p.text, 0.18)
                        };
                        ui.text_row_raw(badge_label, badge_rect.x, badge_rect.y, badge_rect.w, 18.0, 10.0, SEMI, badge_fg, TextAlign::Center);
                        let text_x = name_x;
                        let (_, _, name_max) = result_column_edges(rect.right(), text_x);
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

    // 6.5) 窗口内右键菜单：最后绘制保证在最上层，始终位于置顶启动器窗口内不被遮挡。
    let menu_fresh = state.context_menu.is_some();
    draw_context_menu(
        &mut ui,
        state,
        &model.items,
        p,
        input,
        width,
        height,
        prior_context_menu,
        menu_fresh,
    );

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

    // 窗口内右键菜单打开时优先处理菜单键盘操作：Esc 只关闭菜单（不隐藏启动器），
    // 上下键在菜单项间移动悬停，Enter 执行；其它按键关闭菜单后交回常规快捷键/输入处理。
    if let Some(menu) = state.context_menu.clone() {
        if let Some(row) = model
            .items
            .get(menu.index)
            .filter(|row| !row.menu_actions.is_empty())
        {
            let actions = &row.menu_actions;
            let mut consumed = false;
            for ev in &input.events {
                let InputEvent::KeyDown { vk, modifiers } = ev else {
                    continue;
                };
                let plain = !modifiers.ctrl && !modifiers.shift && !modifiers.alt;
                if *vk == VK_ESCAPE.0 as u32 && plain {
                    state.context_menu = None;
                    return;
                }
                if *vk == 0x5D
                    || (*vk == 0x79 && modifiers.shift && !modifiers.ctrl && !modifiers.alt)
                {
                    state.context_menu = None;
                    return;
                }
                if plain && *vk == VK_DOWN.0 as u32 {
                    let next = menu
                        .hover
                        .map(|h| (h + 1).min(actions.len() - 1))
                        .unwrap_or(0);
                    if let Some(m) = state.context_menu.as_mut() {
                        m.hover = Some(next);
                    }
                    consumed = true;
                    break;
                }
                if plain && *vk == VK_UP.0 as u32 {
                    let prev = menu.hover.map(|h| h.saturating_sub(1)).unwrap_or(0);
                    if let Some(m) = state.context_menu.as_mut() {
                        m.hover = Some(prev);
                    }
                    consumed = true;
                    break;
                }
                if *vk == VK_RETURN.0 as u32 && plain && !ime_composing {
                    let idx = menu.hover.unwrap_or(0).min(actions.len() - 1);
                    let action = actions[idx];
                    state.context_menu = None;
                    state.push(LauncherCommand::RowAction {
                        index: menu.index,
                        action,
                    });
                    return;
                }
                state.context_menu = None;
            }
            if consumed {
                return;
            }
        } else {
            state.context_menu = None;
        }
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
    let mut menu_key = false;
    for ev in &input.events {
        let InputEvent::KeyDown { vk, modifiers } = ev else {
            continue;
        };
        let plain = !modifiers.ctrl && !modifiers.shift && !modifiers.alt;
        // 菜单键（VK_APPS = 0x5D）或 Shift+F10（VK_F10 = 0x79）唤出当前选中项的右键菜单。
        let is_menu_key = *vk == 0x5D
            || (*vk == 0x79 && modifiers.shift && !modifiers.ctrl && !modifiers.alt);
        if is_menu_key && !ime_composing {
            menu_key = true;
            continue;
        }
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
    if menu_key {
        let idx = state.selected.min(n_items - 1);
        if model.items[idx].menu_actions.is_empty() {
            return;
        }
        // 键盘菜单键：在指针位置（无指针时用窗口中部）打开选中行的窗口内右键菜单。
        let anchor = input
            .pointer
            .unwrap_or((width * 0.5, height * 0.45));
        state.context_menu = Some(ContextMenuState {
            index: idx,
            anchor,
            hover: None,
        });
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

/// 计算窗口内右键菜单的几何：按最长项文字宽度确定菜单宽，按动作分组在组间插入分隔线，
/// 菜单左上角取锚点并整体夹在窗口内（留 8px 边距），返回 (菜单矩形, 各项矩形, 分隔线 y 列表)。
fn context_menu_layout(
    actions: &[RowAction],
    text_widths: &[f32],
    anchor: (f32, f32),
    win_w: f32,
    win_h: f32,
) -> (Rect, Vec<Rect>, Vec<f32>) {
    let max_text = text_widths.iter().copied().fold(0.0_f32, f32::max);
    let w = (MENU_ICON_COL + max_text + MENU_PAD_RIGHT).clamp(MENU_MIN_W, MENU_MAX_W);
    let mut sep_before = vec![false; actions.len()];
    let mut sep_count = 0usize;
    for (i, action) in actions.iter().enumerate() {
        if i > 0 && action.menu_group() != actions[i - 1].menu_group() {
            sep_before[i] = true;
            sep_count += 1;
        }
    }
    let h = MENU_PAD_Y * 2.0
        + actions.len() as f32 * MENU_ITEM_H
        + sep_count as f32 * MENU_SEP_H;
    let margin = 8.0;
    let x = anchor.0.clamp(margin, (win_w - w - margin).max(margin));
    let y = anchor.1.clamp(margin, (win_h - h - margin).max(margin));
    let rect = Rect::new(x, y, w, h);
    let mut item_rects = Vec::with_capacity(actions.len());
    let mut sep_ys = Vec::new();
    let mut cy = y + MENU_PAD_Y;
    for (i, _) in actions.iter().enumerate() {
        if sep_before[i] {
            sep_ys.push(cy + MENU_SEP_H * 0.5);
            cy += MENU_SEP_H;
        }
        item_rects.push(Rect::new(x + 4.0, cy, w - 8.0, MENU_ITEM_H));
        cy += MENU_ITEM_H;
    }
    (rect, item_rects, sep_ys)
}

/// 绘制并交互窗口内右键菜单：深色圆角面板 + 左侧图标 + 分组分隔线 + 悬停高亮；
/// 左键点菜单项发出 `RowAction` 并关闭，点菜单外或右键菜单外关闭。
/// 菜单直接绘制在置顶启动器窗口内，因此不会出现原生菜单跨线程不触发或被窗口遮挡的问题。
#[allow(clippy::too_many_arguments)]
fn draw_context_menu(
    ui: &mut Ui<'_, '_>,
    state: &mut LauncherState,
    items: &[LauncherRow],
    p: &Palette,
    input: &FrameInput,
    win_w: f32,
    win_h: f32,
    prior: Option<ContextMenuState>,
    fresh: bool,
) {
    let menu = state.context_menu.take().or(prior);
    let Some(mut menu) = menu else {
        return;
    };
    let Some(row) = items.get(menu.index) else {
        return;
    };
    if row.menu_actions.is_empty() {
        return;
    }
    let actions = row.menu_actions.clone();
    let labels: Vec<String> = actions
        .iter()
        .map(|a| craftools_core::i18n::translate(a.menu_label(row)).into_owned())
        .collect();
    let widths: Vec<f32> = labels
        .iter()
        .map(|l| ui.measure_raw(l, 12.5, NORMAL))
        .collect();
    let (rect, item_rects, sep_ys) =
        context_menu_layout(&actions, &widths, menu.anchor, win_w, win_h);

    // 鼠标悬停优先于键盘高亮，但只在指针位于菜单项上或发生指针移动时更新，
    // 否则静止的鼠标会在下一帧清掉 Up/Down 选中的项。
    let pointer_over = input.pointer.and_then(|(px, py)| {
        item_rects.iter().position(|r| r.contains(px, py))
    });
    if let Some(i) = pointer_over {
        menu.hover = Some(i);
    } else if input
        .events
        .iter()
        .any(|ev| matches!(ev, InputEvent::PointerMove { .. }))
    {
        menu.hover = None;
    }
    let mut chosen: Option<RowAction> = None;
    let mut dismiss = false;
    for ev in &input.events {
        match ev {
            InputEvent::PointerDown { button: PointerButton::Left, x, y, .. } => {
                if let Some(i) = item_rects.iter().position(|r| r.contains(*x, *y)) {
                    chosen = Some(actions[i]);
                } else if !rect.contains(*x, *y) {
                    dismiss = true;
                }
            }
            InputEvent::PointerDown { button: PointerButton::Right, x, y, .. }
                if !fresh && !rect.contains(*x, *y) =>
            {
                // 本帧刚由右键打开的新菜单忽略这次右键；已打开的旧菜单在菜单外右键时关闭。
                dismiss = true;
            }
            _ => {}
        }
    }

    // 柔和投影 + 深色不透明感面板（沿用 Ember 调色板，接近系统深色菜单结构）。
    let shadow = Rect::new(rect.x, rect.y + 4.0, rect.w, rect.h);
    ui.fill_rounded(shadow, 12.0, Color::from_rgba_unmultiplied(0, 0, 0, 72));
    let mut spec = p.glass.floating.clone();
    spec.top = Color::lerp(spec.top, p.surface, 0.78);
    spec.bottom = Color::lerp(spec.bottom, p.surface, 0.78);
    ui.glass(rect, 12.0, &spec);
    ui.stroke_rounded(rect, 12.0, p.glass_edge, 1.0);

    for (i, action) in actions.iter().enumerate() {
        let r = item_rects[i];
        let hovered = menu.hover == Some(i);
        if hovered {
            ui.fill_rounded(
                r,
                8.0,
                Color::lerp(p.glass.control_hover.top, p.accent, 0.12),
            );
        }
        let fg = if hovered { p.text } else { p.text_secondary };
        let d = crate::icon::icon_def(action.menu_icon_slot());
        ui.icon(d.icon, r.x + 16.0, r.y + r.h * 0.5, 14.0, fg);
        ui.text_row_raw(
            &labels[i],
            r.x + MENU_ICON_COL,
            r.y,
            r.w - MENU_ICON_COL - 4.0,
            r.h,
            12.5,
            NORMAL,
            fg,
            TextAlign::Leading,
        );
    }
    for sy in sep_ys {
        ui.fill_rounded(
            Rect::new(rect.x + 10.0, sy - 0.5, rect.w - 20.0, 1.0),
            0.5,
            p.glass_edge,
        );
    }

    if let Some(action) = chosen {
        state.push(LauncherCommand::RowAction {
            index: menu.index,
            action,
        });
    } else if !dismiss {
        state.context_menu = Some(menu);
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
    /// 本次绘制后键盘处理又改变了右键菜单状态（打开/关闭/移动悬停），需要再补一帧刷新画面。
    repaint_after_paint: bool,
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
            repaint_after_paint: false,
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
        let menu_before = self.state.context_menu.clone();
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
        // 键盘处理在绘制之后运行：菜单键打开、方向键移动悬停、Esc 关闭都发生在这一帧绘制后，
        // 必须请求下一帧，否则画面要等到下一次输入事件才会更新。
        self.repaint_after_paint = self.state.context_menu != menu_before;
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
            || self.repaint_after_paint
            || self.state.quick_animation_active(Instant::now())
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
                    menu_actions: vec![
                        RowAction::Open,
                        RowAction::ToggleQuickPin,
                        RowAction::Reveal,
                        RowAction::Copy,
                    ],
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
                    menu_actions: vec![
                        RowAction::Open,
                        RowAction::ToggleQuickPin,
                        RowAction::Copy,
                    ],
                },
            ],
            selected: 0,
            ..Default::default()
        }
    }

    #[test]
    fn context_menu_layout_clamps_inside_window_and_separates_action_groups() {
        let actions = vec![
            RowAction::Open,
            RowAction::ToggleQuickPin,
            RowAction::Reveal,
            RowAction::Copy,
        ];
        let widths = vec![40.0, 70.0, 70.0, 60.0];
        let (rect, item_rects, seps) =
            context_menu_layout(&actions, &widths, (100.0, 100.0), 860.0, 580.0);
        assert_eq!(item_rects.len(), 4);
        assert_eq!(seps.len(), 2, "打开 | 固定 | 定位/复制 三组之间两条分隔线");
        assert!(rect.x >= 8.0 && rect.y >= 8.0);
        assert!(rect.right() <= 852.0 && rect.bottom() <= 572.0);
        for r in &item_rects {
            assert!(rect.contains(r.x, r.y) && r.right() <= rect.right());
        }
        // 锚点在右下角时整体夹回窗口内。
        let (rect2, _, _) =
            context_menu_layout(&actions, &widths, (850.0, 570.0), 860.0, 580.0);
        assert!(rect2.right() <= 852.0 && rect2.bottom() <= 572.0);
    }

    #[test]
    fn context_menu_labels_and_groups_cover_terminal_admin_edit_and_uninstall() {
        let file = LauncherRow {
            kind: RowKind::File,
            ..Default::default()
        };
        let note = LauncherRow {
            kind: RowKind::Note,
            ..Default::default()
        };
        assert_eq!(RowAction::Edit.menu_label(&file), "编辑");
        assert_eq!(RowAction::Edit.menu_label(&note), "编辑笔记");
        assert_eq!(RowAction::OpenTerminal.menu_label(&file), "在此位置打开终端");
        assert_eq!(RowAction::RunAsAdmin.menu_label(&file), "以管理员身份运行");
        assert_eq!(RowAction::Uninstall.menu_label(&file), "卸载");
        assert_eq!(RowAction::OpenTerminal.menu_icon_slot(), IconSlot::RowActionTerminal);
        assert_eq!(RowAction::RunAsAdmin.menu_icon_slot(), IconSlot::RowActionAdmin);
        assert_eq!(RowAction::Uninstall.menu_icon_slot(), IconSlot::RowActionUninstall);
        let actions = vec![
            RowAction::Open,
            RowAction::ToggleQuickPin,
            RowAction::Reveal,
            RowAction::Copy,
            RowAction::OpenTerminal,
            RowAction::Edit,
            RowAction::RunAsAdmin,
            RowAction::Uninstall,
        ];
        let widths = vec![80.0; actions.len()];
        let (rect, items, seps) =
            context_menu_layout(&actions, &widths, (100.0, 100.0), 860.0, 580.0);
        assert_eq!(items.len(), 8);
        assert_eq!(seps.len(), 3, "打开 | 固定 | 定位/复制/终端/编辑/管理员 | 卸载 四组三条分隔线");
        assert!(rect.bottom() <= 572.0, "长菜单仍应夹在窗口内");
    }

    #[test]
    fn result_name_column_ends_before_size_column_for_header_and_rows() {
        let (time_right, size_right, name_max) = result_column_edges(832.0, 100.0);
        // 大小列占 [size_right - 104, size_right]，时间列紧接其右侧 [size_right, time_right]。
        assert_eq!(time_right - size_right, 104.0);
        assert!(100.0 + name_max <= size_right - 104.0 - 8.0 + 0.01);
        assert!(name_max > 300.0, "默认宽度下路径列仍应有足够宽度: {name_max}");
        // 最小窗口宽度（640）下仍保留可读的名称/路径宽度。
        let (_, _, narrow_max) = result_column_edges(612.0, 100.0);
        assert!(narrow_max >= 120.0, "窄窗口名称列宽过小: {narrow_max}");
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
    fn row_type_badges_distinguish_every_result_category() {
        let badge = |kind, glyph| {
            row_type_badge(&LauncherRow {
                kind,
                glyph,
                ..Default::default()
            })
        };
        assert_eq!(badge(RowKind::File, LauncherGlyph::Folder), RowTypeBadge::Folder);
        assert_eq!(badge(RowKind::File, LauncherGlyph::Doc), RowTypeBadge::File);
        assert_eq!(badge(RowKind::File, LauncherGlyph::Image), RowTypeBadge::File);
        assert_eq!(badge(RowKind::App, LauncherGlyph::App), RowTypeBadge::App);
        assert_eq!(badge(RowKind::Other, LauncherGlyph::Command), RowTypeBadge::Command);
        assert_eq!(badge(RowKind::Other, LauncherGlyph::Bookmark), RowTypeBadge::Bookmark);
        assert_eq!(badge(RowKind::Note, LauncherGlyph::Note), RowTypeBadge::Note);
        assert_eq!(badge(RowKind::Calculator, LauncherGlyph::Calculator), RowTypeBadge::Calculator);
        // 每种类型都有非空文字标签且互不相同，不只靠颜色区分。
        let labels: Vec<&str> = [
            RowTypeBadge::File,
            RowTypeBadge::Folder,
            RowTypeBadge::App,
            RowTypeBadge::Command,
            RowTypeBadge::Bookmark,
            RowTypeBadge::Note,
            RowTypeBadge::Calculator,
        ]
        .iter()
        .map(|b| b.label())
        .collect();
        for (i, a) in labels.iter().enumerate() {
            assert!(!a.is_empty());
            for b in &labels[i + 1..] {
                assert_ne!(a, b, "类型徽章标签必须互不相同");
            }
        }
    }

    #[test]
    fn quick_drag_target_index_maps_pointer_x_to_tile_slot_clamped() {
        let rects = vec![
            Rect::new(0.0, 0.0, 72.0, 66.0),
            Rect::new(80.0, 0.0, 72.0, 66.0),
            Rect::new(160.0, 0.0, 72.0, 66.0),
        ];
        assert_eq!(quick_drag_target_index(&[], 10.0), 0, "空列表返回 0 不 panic");
        assert_eq!(quick_drag_target_index(&rects, 0.0), 0);
        assert_eq!(quick_drag_target_index(&rects, 35.0), 0, "第一格左半区停在最前");
        assert_eq!(quick_drag_target_index(&rects, 40.0), 1, "越过第一格中心即插到其后");
        assert_eq!(quick_drag_target_index(&rects, 116.0), 1, "恰在第二格中心仍算在其前");
        assert_eq!(quick_drag_target_index(&rects, 120.0), 2);
        assert_eq!(quick_drag_target_index(&rects, 999.0), 2, "超出最右格夹到末位");
    }

    fn keys(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn quick_preview_order_moves_dragged_key_to_target_slot_like_move_item() {
        let base = keys(&["a", "b", "c", "d"]);
        assert_eq!(quick_preview_order(&base, 0, 2), keys(&["b", "c", "a", "d"]));
        assert_eq!(quick_preview_order(&base, 3, 1), keys(&["a", "d", "b", "c"]));
        assert_eq!(quick_preview_order(&base, 0, 0), base);
        assert_eq!(quick_preview_order(&base, 1, 99), keys(&["a", "c", "d", "b"]), "目标越界夹到末位");
        assert_eq!(quick_preview_order(&base, 9, 0), base, "起点越界不变");
        assert!(quick_preview_order(&[], 0, 0).is_empty());
    }

    #[test]
    fn quick_slide_eases_out_to_target_and_reports_settled() {
        let now = Instant::now();
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-4, "cubic ease-out 中点已走完 87.5%");
        assert_eq!(quick_slide_position(10.0, 50.0, now, now, QUICK_SLIDE_MS), 10.0);
        let mid = quick_slide_position(
            10.0,
            50.0,
            now,
            now + Duration::from_millis((QUICK_SLIDE_MS * 0.5) as u64),
            QUICK_SLIDE_MS,
        );
        assert!(mid > 10.0 && mid < 50.0);
        let end = now + Duration::from_millis(QUICK_SLIDE_MS as u64);
        assert_eq!(quick_slide_position(10.0, 50.0, now, end, QUICK_SLIDE_MS), 50.0);
        assert!(QuickSlide::at(10.0, now).settled(now));
        let mut slide = QuickSlide::at(0.0, now);
        slide.retarget_to(100.0, now);
        assert!(!slide.settled(now + Duration::from_millis(160)), "未走完时长前仍在换位中");
        assert!(slide.settled(end + Duration::from_millis(1)));
        assert_eq!(slide.position(end + Duration::from_millis(1)), 100.0);
    }

    #[test]
    fn retargeting_slide_starts_from_current_position_and_converges_on_new_target() {
        let now = Instant::now();
        let mut slide = QuickSlide::at(0.0, now);
        slide.retarget_to(100.0, now);
        let halfway = now + Duration::from_millis(85);
        let before = slide.position(halfway);
        assert!(before > 0.0 && before < 100.0);
        slide.retarget_to(0.0, halfway);
        assert!((slide.from - before).abs() < 0.01, "连续换位从当前位置起新过渡，不瞬移");
        assert_eq!(slide.position(halfway), before, "重定目标当帧位置连续");
        let done = halfway + Duration::from_millis(QUICK_SLIDE_MS as u64 + 1);
        assert!(slide.settled(done));
        assert_eq!(slide.position(done), 0.0);
    }

    #[test]
    fn pending_visual_order_holds_preview_until_model_matches_or_times_out() {
        let now = Instant::now();
        let mut anim = QuickRowAnim {
            pending_order: Some((
                keys(&["b", "a", "c"]),
                now + Duration::from_millis(QUICK_PENDING_ORDER_MS),
            )),
            ..Default::default()
        };
        let model_old = keys(&["a", "b", "c"]);
        assert_eq!(
            resolve_quick_visual_order(&mut anim, &model_old, now),
            keys(&["b", "a", "c"]),
            "回包前保持预览顺序避免换位动画跳回旧位置"
        );
        let model_new = keys(&["b", "a", "c"]);
        assert_eq!(resolve_quick_visual_order(&mut anim, &model_new, now), model_new);
        assert!(anim.pending_order.is_none(), "模型顺序已与预览一致后清除待回包状态");

        anim.pending_order = Some((
            keys(&["b", "a", "c"]),
            now + Duration::from_millis(10),
        ));
        let later = now + Duration::from_millis(11);
        assert_eq!(resolve_quick_visual_order(&mut anim, &model_old, later), model_old, "超时回到模型顺序");
        assert!(anim.pending_order.is_none());

        anim.pending_order = Some((
            keys(&["x", "y"]),
            now + Duration::from_millis(QUICK_PENDING_ORDER_MS),
        ));
        assert_eq!(
            resolve_quick_visual_order(&mut anim, &model_old, now),
            model_old,
            "key 集合变化（切换查询/新增条目）时丢弃过期预览顺序"
        );
        assert!(anim.pending_order.is_none());
    }

    #[test]
    fn quick_animation_active_covers_drag_pending_order_and_unsettled_slides() {
        let now = Instant::now();
        let mut state = LauncherState::new();
        assert!(!state.quick_animation_active(now));
        state.quick_anims[QuickRow::Recent.index()].pending_order =
            Some((keys(&["a"]), now + Duration::from_millis(QUICK_PENDING_ORDER_MS)));
        assert!(state.quick_animation_active(now), "待回包预览顺序需要继续出帧");
        state.quick_anims[QuickRow::Recent.index()].pending_order = None;

        let mut slide = QuickSlide::at(0.0, now);
        slide.retarget_to(80.0, now);
        state.quick_anims[QuickRow::Frequent.index()]
            .slides
            .insert("a".into(), slide);
        assert!(state.quick_animation_active(now));
        let done = now + Duration::from_millis(QUICK_SLIDE_MS as u64 + 1);
        assert!(!state.quick_animation_active(done), "动画收敛后停止请求重绘");

        state.quick_drag = Some(QuickDragState {
            row: QuickRow::Recent,
            key: "a".into(),
            from: 0,
            start: (0.0, 0.0),
            pointer: (20.0, 0.0),
            active: true,
            target: 0,
            grab_dx: 0.0,
            base_order: keys(&["a"]),
        });
        assert!(state.quick_animation_active(done), "拖拽进行中持续出帧");
        state.quick_drag.as_mut().unwrap().active = false;
        assert!(!state.quick_animation_active(done), "仅按下未拖动无需动画帧");
    }

    #[test]
    fn empty_state_plan_switches_density_but_keeps_all_welcome_content_visible() {
        let tall = empty_state_plan(360.0);
        assert!(!tall.compact, "高窗口使用宽松档");
        assert!(tall.logo_size >= 40.0);
        let compact = empty_state_plan(120.0);
        assert!(compact.compact, "矮窗口收紧为紧凑档");
        assert!(compact.logo_size > 0.0, "紧凑档仍保留 Logo，不删减内容");
        assert!(compact.pill_h > 0.0 && compact.action_h > 0.0);
        assert!(compact.pill_h < tall.pill_h && compact.action_h < tall.action_h);
        // 极矮可用高度同样走紧凑档而不是隐藏任何元素（首页不滚动、不裁掉提示）。
        let tiny = empty_state_plan(0.0);
        assert_eq!(tiny, compact);
        // 最小窗口高度 560 下：两行快捷行（每行 16+62+4）+ 置顶笔记条（24+8）后剩余高度仍够紧凑档完整欢迎区。
        let body_h = MIN_HEIGHT - 202.0;
        let avail = body_h - 32.0 - 2.0 * (QUICK_HEADER_H + QUICK_TILE_H + QUICK_ROW_TAIL);
        let plan = empty_state_plan(avail);
        assert!(plan.compact);
        let header_h = (plan.tagline_h + plan.subtitle_h).max(plan.logo_size);
        // 最窄窗口（最小宽 640 → 内容宽 588）语法胶囊折两行、动作一行时的高度上限。
        let min_total = 4.0 + header_h + 8.0 + (plan.pill_h * 2.0 + plan.pill_gap_y) + 8.0 + 1.0 + 6.0 + plan.action_h + 4.0;
        assert!(
            avail >= min_total,
            "最小窗口高度下紧凑欢迎区仍完整可见: avail={avail}, need={min_total}"
        );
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
