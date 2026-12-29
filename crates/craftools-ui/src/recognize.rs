//! 截图文字识别 / 二维码识别结果窗口（由 egui 子视口迁移到原生 D2D/DComp 窗口）。
//!
//! 设计取舍：
//! - 分词与拼接算法从应用侧 `ocr_result.rs` 原样迁移并集中在此：ASCII 单词/数字整体成块、
//!   URL 保持完整、中文按常见虚词单字与双字组合切分、标点单独成块；不引入第三方中文分词库。
//! - 状态 `RecognizeState` 持有阶段 2 的 `TextEditor`（UTF-16、撤销重做、剪贴板与 IME 组合），
//!   绘制函数 `draw_recognize_window` 与窗口宿主 `run_window` 分层：离屏测试无需桌面会话即可
//!   用合成 `FrameInput` 驱动真实界面，真机窗口复用同一绘制函数与事件队列。
//! - 结果窗口是独立原生窗口（可激活、可调整大小、最小 420×340、置顶），不依赖主窗口
//!   eframe 消息循环；主窗口隐藏在托盘时也能直接显示并接收键盘/IME 输入。
//! - 词块区复用 `flow_layout` 与 `scroll_area`，滚动偏移下用内容坐标命中；点击词块会清除
//!   编辑器焦点，避免刚点完词块仍向文本框输入。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::editor::{clipboard_set_text, EditorOptions, TextEditor};
use crate::gallery::draw_wallpaper_bitmap;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{icon_def, IconCache, IconSlot};
use crate::input::{CursorKind, FrameInput, InputEvent, PointerButton};
use crate::material::Material;
use crate::palette::Palette;
use crate::theme_sync::{ThemeSnapshot, ThemeSync};
use crate::tokens;
use crate::ui::{Rect, TextAlign, Ui, UiState, WidgetId};
use crate::widgets::{flow_layout, ButtonStyle};
use crate::window::{WindowHandler, WindowHost, WindowOptions};

const NORMAL: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(400);
const SEMI: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(600);

/// 窗口内边距（逻辑 DIP）。
pub const PAD: f32 = 14.0;
/// 标题栏高度（逻辑 DIP）。
pub const HEADER_H: f32 = 36.0;
/// 顶部可拖动标题带高度（逻辑 DIP）；与提示文字顶边错开。
pub const DRAG_BAND: f32 = 50.0;
/// 标题栏关闭按钮尺寸（逻辑 DIP）。
pub const CLOSE_BUTTON: f32 = 30.0;
/// 标题带右侧不参与拖动的宽度：给关闭按钮及其内边距留出可点击区域。
pub const DRAG_EXCLUDE_RIGHT: f32 = 50.0;
/// 大爆炸词块高度与间距（逻辑 DIP）。
pub const TOKEN_H: f32 = 28.0;
pub const TOKEN_GAP: f32 = 6.0;
/// 操作栏按钮高度（逻辑 DIP）。
pub const BUTTON_H: f32 = 32.0;
/// 窗口默认/最小逻辑尺寸。
pub const DEFAULT_WIDTH: f32 = 660.0;
pub const DEFAULT_HEIGHT: f32 = 580.0;
pub const MIN_WIDTH: f32 = 420.0;
pub const MIN_HEIGHT: f32 = 340.0;

/// 识别结果来源：系统 OCR 文本或二维码内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecognizeKind {
    Text,
    Qr,
}

impl RecognizeKind {
    pub fn window_title(self) -> &'static str {
        match self {
            RecognizeKind::Text => "Craftools · 文字识别",
            RecognizeKind::Qr => "Craftools · 二维码识别",
        }
    }

    pub fn heading(self) -> &'static str {
        match self {
            RecognizeKind::Text => "文字识别 · 大爆炸",
            RecognizeKind::Qr => "二维码识别",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            RecognizeKind::Text => "已去除中文之间多余的空格；可在上方直接编辑，或在下方点选、拖动复制词语。",
            RecognizeKind::Qr => "已解析二维码内容；可在上方编辑后复制，链接可直接打开。",
        }
    }

    fn icon_slot(self) -> IconSlot {
        match self {
            RecognizeKind::Text => IconSlot::RecognizeText,
            RecognizeKind::Qr => IconSlot::RecognizeQr,
        }
    }
}

/// 大爆炸词块：记录在原文中的字节区间与与前一词块之间的原始空白。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplodeToken {
    pub text: String,
    pub gap_before: String,
    pub start: usize,
    pub end: usize,
}

pub fn editor_id() -> WidgetId {
    WidgetId::new("recognize_editor")
}

pub fn close_button_id() -> WidgetId {
    WidgetId::new("recognize_close")
}

pub fn tokens_scroll_id() -> WidgetId {
    WidgetId::new("recognize_tokens_scroll")
}

pub fn token_id(i: usize) -> WidgetId {
    WidgetId::new(&format!("recognize_token_{i}"))
}

fn action_id(i: usize) -> WidgetId {
    WidgetId::new(&format!("recognize_action_{i}"))
}

pub fn is_http_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_cjk_ideograph(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F)
}

fn is_fullwidth_punct(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F | 0xFF00..=0xFF0F | 0xFF1A..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65
    )
}

fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// 中文常见单字虚词/代词：切分时单独成块，其余汉字优先两两成块。
const CJK_SINGLE_CHARS: &str =
    "的了吗呢吧啊呀哦嗯是在和与及或我你他她它这那不也都就很还又再才只把被让给着过地得个们么为以于而但并却向从到将对去来";

/// 常见双字/多字词优先整体成块，避免“你好/我们/今天”被虚词单字规则拆散。
const COMMON_CJK_WORDS: &[&str] = &[
    "为什么", "怎么样", "是不是", "有没有", "你好", "我们", "你们", "他们", "她们", "它们",
    "大家", "自己", "这个", "那个", "一个", "没有", "可以", "什么", "怎么", "因为", "所以",
    "但是", "如果", "已经", "还是", "或者", "然后", "这样", "那样", "这里", "那里", "哪里",
    "知道", "觉得", "时候", "现在", "今天", "明天", "昨天", "不是", "就是", "需要", "使用",
    "支持", "问题", "时间", "工作", "文件",
];

fn is_url_prefix(rest: &str) -> bool {
    let lower: String = rest.chars().take(8).collect::<String>().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")
}

fn segment_cjk(run: &str) -> Vec<(usize, usize)> {
    let chars: Vec<(usize, char)> = run.char_indices().collect();
    let mut out = Vec::new();
    let mut k = 0usize;
    let end_at = |next_k: usize| -> usize {
        if next_k < chars.len() {
            chars[next_k].0
        } else {
            run.len()
        }
    };
    while k < chars.len() {
        let s = chars[k].0;
        let remaining = &run[s..];
        if let Some(word) = COMMON_CJK_WORDS
            .iter()
            .filter(|w| remaining.starts_with(**w))
            .max_by_key(|w| w.len())
        {
            let end = s + word.len();
            out.push((s, end));
            while k < chars.len() && chars[k].0 < end {
                k += 1;
            }
            continue;
        }
        if CJK_SINGLE_CHARS.contains(chars[k].1) {
            out.push((s, end_at(k + 1)));
            k += 1;
        } else if k + 1 < chars.len() && !CJK_SINGLE_CHARS.contains(chars[k + 1].1) {
            out.push((s, end_at(k + 2)));
            k += 2;
        } else {
            out.push((s, end_at(k + 1)));
            k += 1;
        }
    }
    out
}

/// 将识别文本切分为“大爆炸”词块；词块按原文顺序覆盖所有非空白字符。
pub fn tokenize_for_explosion(text: &str) -> Vec<ExplodeToken> {
    let mut out: Vec<ExplodeToken> = Vec::new();
    let mut i = 0usize;
    let mut prev_end = 0usize;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if is_url_prefix(&text[i..]) {
            let mut end = i + ch.len_utf8();
            for (off, c) in text[i..].char_indices() {
                if c.is_whitespace() || is_cjk_ideograph(c) || is_fullwidth_punct(c) {
                    break;
                }
                end = i + off + c.len_utf8();
            }
            while end > i {
                let last = text[i..end].chars().next_back().unwrap();
                if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}') {
                    end -= last.len_utf8();
                } else {
                    break;
                }
            }
            let end = end.max(i + ch.len_utf8());
            out.push(ExplodeToken {
                text: text[i..end].to_string(),
                gap_before: text[prev_end..i].to_string(),
                start: i,
                end,
            });
            prev_end = end;
            i = end;
        } else if is_ascii_word(ch) {
            let mut end = i + ch.len_utf8();
            for (off, c) in text[i..].char_indices() {
                if is_ascii_word(c) {
                    end = i + off + c.len_utf8();
                } else {
                    break;
                }
            }
            out.push(ExplodeToken {
                text: text[i..end].to_string(),
                gap_before: text[prev_end..i].to_string(),
                start: i,
                end,
            });
            prev_end = end;
            i = end;
        } else if is_cjk_ideograph(ch) {
            let run_start = i;
            let mut run_end = i + ch.len_utf8();
            for (off, c) in text[i..].char_indices() {
                if is_cjk_ideograph(c) {
                    run_end = i + off + c.len_utf8();
                } else {
                    break;
                }
            }
            let run = &text[run_start..run_end];
            for (piece_idx, (rel_s, rel_e)) in segment_cjk(run).into_iter().enumerate() {
                let gap = if piece_idx == 0 {
                    text[prev_end..run_start].to_string()
                } else {
                    String::new()
                };
                out.push(ExplodeToken {
                    text: run[rel_s..rel_e].to_string(),
                    gap_before: gap,
                    start: run_start + rel_s,
                    end: run_start + rel_e,
                });
            }
            prev_end = run_end;
            i = run_end;
        } else {
            let end = i + ch.len_utf8();
            out.push(ExplodeToken {
                text: text[i..end].to_string(),
                gap_before: text[prev_end..i].to_string(),
                start: i,
                end,
            });
            prev_end = end;
            i = end;
        }
    }
    out
}

/// 按选中标记拼接词块：相邻词块保留原文中的换行/空格，非相邻词块仅在两侧都是 ASCII 词时补空格。
pub fn selected_text(tokens: &[ExplodeToken], selected: &[bool]) -> String {
    let mut out = String::new();
    let mut prev_idx: Option<usize> = None;
    for (i, token) in tokens.iter().enumerate() {
        if !selected.get(i).copied().unwrap_or(false) {
            continue;
        }
        if let Some(pi) = prev_idx {
            if i == pi + 1 {
                if token.gap_before.contains('\n') {
                    out.push('\n');
                } else if !token.gap_before.is_empty() {
                    out.push(' ');
                }
            } else {
                let prev = &tokens[pi];
                let prev_ascii = prev
                    .text
                    .chars()
                    .last()
                    .map(|c| c.is_ascii_alphanumeric())
                    .unwrap_or(false);
                let next_ascii = token
                    .text
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_alphanumeric())
                    .unwrap_or(false);
                if prev_ascii && next_ascii {
                    out.push(' ');
                }
            }
        }
        out.push_str(&token.text);
        prev_idx = Some(i);
    }
    out
}

/// 识别结果窗口的全部可交互状态。
pub struct RecognizeState {
    pub kind: RecognizeKind,
    pub engine: Option<String>,
    pub editor: TextEditor,
    pub tokens: Vec<ExplodeToken>,
    pub selected: Vec<bool>,
    pub drag_anchor: Option<usize>,
    pub last_click: Option<usize>,
    pub status: String,
    pub status_ok: bool,
    pub close_requested: bool,
    focus_editor: bool,
    /// 最近一帧编辑器矩形（逻辑 DIP），供测试/诊断定位。
    pub last_editor_rect: Rect,
    /// 最近一帧词块矩形（滚动内容坐标，未减滚动偏移）。
    pub token_rects: Vec<Rect>,
    /// 最近一帧词块视口矩形（逻辑 DIP）。
    pub last_tokens_viewport: Rect,
}

impl RecognizeState {
    pub fn new(kind: RecognizeKind, engine: Option<String>, text: String) -> Self {
        let mut state = Self {
            kind,
            engine,
            editor: TextEditor::with_text(&text),
            tokens: Vec::new(),
            selected: Vec::new(),
            drag_anchor: None,
            last_click: None,
            status: String::new(),
            status_ok: true,
            close_requested: false,
            focus_editor: true,
            last_editor_rect: Rect::default(),
            token_rects: Vec::new(),
            last_tokens_viewport: Rect::default(),
        };
        state.retokenize();
        state
    }

    pub fn retokenize(&mut self) {
        let text = self.editor.text();
        self.tokens = tokenize_for_explosion(&text);
        self.selected = vec![false; self.tokens.len()];
        self.token_rects.clear();
        self.drag_anchor = None;
        self.last_click = None;
    }

    pub fn selected_count(&self) -> usize {
        self.selected.iter().filter(|s| **s).count()
    }

    pub fn clear_selection(&mut self) {
        self.selected.fill(false);
    }

    pub fn select_all(&mut self) {
        self.selected.fill(true);
    }

    pub fn select_range(&mut self, a: usize, b: usize) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for (i, s) in self.selected.iter_mut().enumerate() {
            *s = i >= lo && i <= hi;
        }
    }

    pub fn toggle(&mut self, idx: usize) {
        if let Some(s) = self.selected.get_mut(idx) {
            *s = !*s;
        }
    }

    pub fn selected_text(&self) -> String {
        selected_text(&self.tokens, &self.selected)
    }

    fn set_status(&mut self, ok: bool, text: impl Into<String>) {
        self.status_ok = ok;
        self.status = text.into();
    }

    fn copy_text(&mut self, text: &str, label: &str) {
        let chars = text.chars().count();
        if chars == 0 {
            self.set_status(false, "没有可复制的内容");
            return;
        }
        if clipboard_set_text(text) {
            self.set_status(true, format!("已复制{label}（{chars} 字）"));
        } else {
            self.set_status(false, "复制失败：系统剪贴板不可用");
        }
    }

    pub fn open_link(&mut self) {
        let url = self.editor.text().trim().to_string();
        if !is_http_url(&url) {
            self.set_status(false, "当前内容不是 http/https 链接");
            return;
        }
        match shell_open_url(&url) {
            Ok(()) => self.set_status(true, "已在浏览器打开链接"),
            Err(e) => self.set_status(false, format!("打开链接失败: {e}")),
        }
    }

    /// 词块按下：Shift 连选到上次点击、Ctrl 加选/取消、普通点击单选并开始拖动。
    pub fn token_pointer_down(&mut self, idx: usize, shift: bool, ctrl: bool) {
        if shift {
            let anchor = self.last_click.unwrap_or(idx);
            self.select_range(anchor, idx);
            self.drag_anchor = Some(anchor);
        } else if ctrl {
            self.toggle(idx);
            self.last_click = Some(idx);
            self.drag_anchor = None;
        } else {
            self.clear_selection();
            if let Some(s) = self.selected.get_mut(idx) {
                *s = true;
            }
            self.drag_anchor = Some(idx);
            self.last_click = Some(idx);
        }
    }

    pub fn drag_to(&mut self, idx: usize) {
        if let Some(anchor) = self.drag_anchor {
            self.select_range(anchor, idx);
        }
    }

    pub fn end_drag(&mut self) {
        self.drag_anchor = None;
    }
}

fn shell_open_url(url: &str) -> Result<(), String> {
    let file: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let ret = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = ret.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW 返回码 {code}"))
    }
}

/// 识别结果窗口启动参数。
pub struct RecognizeConfig {
    pub kind: RecognizeKind,
    pub engine: Option<String>,
    pub text: String,
    pub palette: Palette,
    /// 是否请求 DWM 亚克力背景（仅深色且系统支持时生效）。
    pub backdrop: bool,
    /// 可选跨线程主题同步槽；设置后窗口会在应用切换主题（含跟随系统）时实时重建调色板
    /// 并更新 DWM 属性，而不再固定为启动时的 `palette`/`backdrop`。
    pub theme_sync: Option<Arc<ThemeSync>>,
}

struct RecognizeHandler {
    palette: Palette,
    icons: IconCache,
    ui_state: UiState,
    state: RecognizeState,
    theme_sync: Option<Arc<ThemeSync>>,
    applied_theme: Option<ThemeSnapshot>,
}

impl RecognizeHandler {
    fn new(config: RecognizeConfig) -> Self {
        let applied_theme = config.theme_sync.as_ref().map(|s| s.snapshot());
        Self {
            palette: config.palette,
            icons: IconCache::new(),
            ui_state: UiState::new(),
            state: RecognizeState::new(config.kind, config.engine, config.text),
            theme_sync: config.theme_sync,
            applied_theme,
        }
    }

    fn sync_theme(&mut self) {
        let Some(sync) = &self.theme_sync else {
            return;
        };
        let snap = sync.snapshot();
        if self.applied_theme == Some(snap) {
            return;
        }
        self.applied_theme = Some(snap);
        self.palette = snap.palette();
    }
}

impl WindowHandler for RecognizeHandler {
    fn paint(&mut self, canvas: &mut Canvas<'_>, input: &FrameInput) {
        self.sync_theme();
        draw_recognize_window(
            canvas,
            &self.palette,
            &mut self.icons,
            input,
            &mut self.ui_state,
            &mut self.state,
            false,
        );
    }

    fn ime_caret(&self) -> Option<(f32, f32)> {
        self.ui_state.ime_caret
    }

    fn cursor(&self) -> CursorKind {
        self.ui_state.cursor
    }

    fn should_close(&self) -> bool {
        self.state.close_requested
    }

    fn wants_repaint(&self) -> bool {
        self.icons.has_pending_shell_icons()
    }

    fn on_hidden(&mut self) {
        self.icons.clear();
        self.ui_state.clear_graphics_cache();
    }
}

/// 在当前线程创建并运行识别结果窗口，直到窗口关闭或 `close` 被置为 true。
pub fn run_window(config: RecognizeConfig, close: &AtomicBool) -> anyhow::Result<()> {
    run_window_with(config, close, |_| {})
}

/// 同 [`run_window`]，并在窗口创建完成（已显示首帧）后回调一次宿主，供探针/示例读取
/// DWM 状态、句柄或抓取窗口截图。
pub fn run_window_with<F>(config: RecognizeConfig, close: &AtomicBool, on_ready: F) -> anyhow::Result<()>
where
    F: FnOnce(&WindowHost),
{
    let title = config.kind.window_title().to_string();
    let initial_theme = config.theme_sync.as_ref().map(|s| s.snapshot());
    let dark = initial_theme
        .map(|t| t.is_dark())
        .unwrap_or_else(|| config.palette.is_dark());
    let backdrop = initial_theme.map(|t| t.backdrop).unwrap_or(config.backdrop);
    let backdrop_opacity = initial_theme.map(|t| t.glass_opacity).unwrap_or(50);
    let backdrop_blur = initial_theme.map(|t| t.glass_blur).unwrap_or(60);
    let theme_sync = config.theme_sync.clone();
    let options = WindowOptions {
        title,
        width: DEFAULT_WIDTH,
        height: DEFAULT_HEIGHT,
        visible: true,
        always_on_top: true,
        dark,
        backdrop,
        backdrop_opacity,
        backdrop_blur,
        resizable: true,
        drag_band: DRAG_BAND,
        drag_exclude_right: DRAG_EXCLUDE_RIGHT,
        min_width: MIN_WIDTH,
        min_height: MIN_HEIGHT,
        ..Default::default()
    };
    let handler = Box::new(RecognizeHandler::new(config));
    let host = WindowHost::new_auto(options, handler)?;
    on_ready(&host);
    let mut last_theme = initial_theme;
    while host.pump_messages() && !host.should_close() && !close.load(Ordering::Relaxed) {
        if let Some(sync) = &theme_sync {
            let snap = sync.snapshot();
            if last_theme != Some(snap) {
                last_theme = Some(snap);
                host.set_dwm(snap.is_dark(), snap.backdrop, snap.glass_opacity, snap.glass_blur);
                host.request_repaint();
            }
        }
        if host.wants_repaint() {
            host.request_repaint();
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ActionKind {
    CopyAll,
    CopySelected,
    SelectAll,
    ClearSelection,
    OpenLink,
}

struct ActionSpec {
    kind: ActionKind,
    label: String,
    icon: Option<IconSlot>,
    style: ButtonStyle,
    enabled: bool,
}

/// 绘制并处理识别结果窗口的一帧。
///
/// `draw_wallpaper` 仅供离屏截图/测试在透明窗口底板上叠加与样式画廊一致的壁纸；
/// 真机窗口使用 DWM 亚克力与窗口玻璃材质，应传 false。
#[allow(clippy::too_many_arguments)]
pub fn draw_recognize_window(
    canvas: &mut Canvas<'_>,
    palette: &Palette,
    icons: &mut IconCache,
    input: &FrameInput,
    ui_state: &mut UiState,
    state: &mut RecognizeState,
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

    let p = palette;
    let mut ui = Ui::new(canvas, p, icons, input, ui_state);
    if state.focus_editor {
        state.focus_editor = false;
        ui.state.focus = Some(editor_id());
    }

    let avail_w = (width - PAD * 2.0).max(40.0);

    // 标题栏
    let header = Rect::new(PAD, PAD, avail_w, HEADER_H);
    let logo = Rect::new(header.x, header.y, HEADER_H, HEADER_H);
    ui.glass(logo, 10.0, &p.glass.accent);
    ui.icon_slot(state.kind.icon_slot(), logo.x + logo.w * 0.5, logo.y + logo.h * 0.5);
    let close_rect = Rect::new(
        header.right() - CLOSE_BUTTON,
        header.y + (HEADER_H - CLOSE_BUTTON) * 0.5,
        CLOSE_BUTTON,
        CLOSE_BUTTON,
    );
    if ui.icon_button(close_button_id(), close_rect, IconSlot::TopClose, true).clicked {
        state.close_requested = true;
    }
    let title_x = logo.right() + 8.0;
    let title_w = (close_rect.x - 8.0 - title_x).max(40.0);
    ui.text_row(
        state.kind.heading(),
        title_x,
        header.y,
        title_w,
        HEADER_H,
        16.0,
        SEMI,
        p.text,
        TextAlign::Leading,
    );

    // 提示文字（窄窗口换行，预留两行高度）
    let hint = match &state.engine {
        Some(engine) if state.kind == RecognizeKind::Text => {
            format!("识别引擎：{engine} · {}", state.kind.hint())
        }
        _ => state.kind.hint().to_string(),
    };
    let hint_y = header.bottom() + 2.0;
    let hint_h = if ui.measure(&hint, 11.5, NORMAL) <= avail_w { 18.0 } else { 34.0 };
    ui.text_wrapped(
        &hint,
        Rect::new(PAD, hint_y, avail_w, hint_h),
        11.5,
        NORMAL,
        p.text_muted,
        TextAlign::Leading,
    );

    // 操作栏：按宽度自动换行；先于编辑器布局计算，以便窄/小窗口下压缩编辑器高度而不遮住词块区。
    let selected_count = state.selected_count();
    let mut actions = vec![
        ActionSpec {
            kind: ActionKind::CopyAll,
            label: "复制全文".to_string(),
            icon: Some(IconSlot::ButtonCopy),
            style: ButtonStyle::Primary,
            enabled: true,
        },
        ActionSpec {
            kind: ActionKind::CopySelected,
            label: if selected_count > 0 {
                format!("复制选中 ({selected_count})")
            } else {
                "复制选中".to_string()
            },
            icon: Some(IconSlot::ButtonCopyText),
            style: ButtonStyle::Secondary,
            enabled: selected_count > 0,
        },
        ActionSpec {
            kind: ActionKind::SelectAll,
            label: "全选".to_string(),
            icon: None,
            style: ButtonStyle::Ghost,
            enabled: true,
        },
        ActionSpec {
            kind: ActionKind::ClearSelection,
            label: "清空".to_string(),
            icon: None,
            style: ButtonStyle::Ghost,
            enabled: selected_count > 0,
        },
    ];
    if state.kind == RecognizeKind::Qr && is_http_url(state.editor.text().trim()) {
        actions.push(ActionSpec {
            kind: ActionKind::OpenLink,
            label: "打开链接".to_string(),
            icon: Some(IconSlot::ButtonOpenText),
            style: ButtonStyle::Secondary,
            enabled: true,
        });
    }
    let action_sizes: Vec<(f32, f32)> = actions
        .iter()
        .map(|a| {
            let tw = ui.measure(&a.label, 12.5, SEMI);
            let icon_w = a
                .icon
                .map(|slot| icon_def(slot).draw_size() + 6.0)
                .unwrap_or(0.0);
            (tw + 28.0 + icon_w, BUTTON_H)
        })
        .collect();
    let (action_rects, actions_h) = flow_layout(&action_sizes, avail_w, 8.0, 8.0);

    // 可编辑文本域
    let editor_y = hint_y + hint_h + 8.0;
    let base_editor_h = (height * 0.23).clamp(88.0, 132.0);
    let footer_y = height - PAD - 14.0;
    // 底部至少给词块卡片留 36 DIP（内边距后视口 20 DIP）；空间不足时先压缩编辑器。
    let fixed_below_editor = 10.0 + actions_h + 6.0 + 24.0 + 22.0;
    let max_editor_h = footer_y - 4.0 - 36.0 - editor_y - fixed_below_editor;
    let editor_h = base_editor_h.min(max_editor_h).max(40.0);
    let editor_rect = Rect::new(PAD, editor_y, avail_w, editor_h);
    state.last_editor_rect = editor_rect;
    let edit_resp = ui.text_editor(
        editor_id(),
        &mut state.editor,
        editor_rect,
        EditorOptions::multiline("在此编辑识别结果…"),
    );
    if edit_resp.changed {
        state.retokenize();
    }
    // 全局 Esc 关闭：放在编辑器处理完本帧输入之后判断，输入法组合中不关闭（交给输入法取消组合）。
    let esc = input
        .events
        .iter()
        .any(|ev| matches!(ev, InputEvent::KeyDown { vk, .. } if *vk == VK_ESCAPE.0 as u32));
    if esc && !state.editor.composing_active() {
        state.close_requested = true;
    }

    let actions_y = editor_rect.bottom() + 10.0;
    for (i, action) in actions.iter().enumerate() {
        let rel = action_rects[i];
        let br = Rect::new(PAD + rel.x, actions_y + rel.y, rel.w, rel.h);
        let resp = ui.button(action_id(i), br, &action.label, action.style, action.icon, action.enabled);
        if resp.clicked {
            match action.kind {
                ActionKind::CopyAll => {
                    let text = state.editor.text().to_string();
                    state.copy_text(&text, "全文");
                }
                ActionKind::CopySelected => {
                    let text = state.selected_text();
                    state.copy_text(&text, "选中词语");
                }
                ActionKind::SelectAll => state.select_all(),
                ActionKind::ClearSelection => state.clear_selection(),
                ActionKind::OpenLink => state.open_link(),
            }
        }
    }

    // 状态行
    let status_y = actions_y + actions_h + 6.0;
    if !state.status.is_empty() {
        let color = if state.status_ok { p.success } else { p.danger };
        ui.text_row(&state.status, PAD, status_y, avail_w, 18.0, 11.5, NORMAL, color, TextAlign::Leading);
    }

    // 大爆炸词块区
    let tokens_heading_y = status_y + 18.0 + 6.0;
    let tokens_heading = format!(
        "大爆炸分词 · 点击或按住拖动选择（已选 {} / {}）",
        selected_count,
        state.tokens.len()
    );
    ui.text_row(
        &tokens_heading,
        PAD,
        tokens_heading_y,
        avail_w,
        18.0,
        11.5,
        NORMAL,
        p.text_secondary,
        TextAlign::Leading,
    );
    let card_top = tokens_heading_y + 18.0 + 4.0;
    let card_bottom = (footer_y - 4.0).max(card_top + 40.0);
    let card = Rect::new(PAD, card_top, avail_w, card_bottom - card_top);
    ui.glass(card, tokens::RADIUS_PANEL, p.material(Material::Panel));
    let viewport = card.inset(8.0, 8.0);
    state.last_tokens_viewport = viewport;

    if state.tokens.is_empty() {
        state.token_rects.clear();
        ui.text_row(
            "没有可拆分的文字",
            viewport.x,
            viewport.y,
            viewport.w,
            24.0,
            12.0,
            NORMAL,
            p.text_muted,
            TextAlign::Leading,
        );
    } else {
        let flow_w = (viewport.w - 8.0).max(20.0);
        let sizes: Vec<(f32, f32)> = state
            .tokens
            .iter()
            .map(|t| (ui.measure_raw(&t.text, 13.5, NORMAL) + 16.0, TOKEN_H))
            .collect();
        let (rel, total_h) = flow_layout(&sizes, flow_w, TOKEN_GAP, TOKEN_GAP);
        let rects: Vec<Rect> = rel
            .iter()
            .map(|r| Rect::new(viewport.x + r.x, viewport.y + r.y, r.w, r.h))
            .collect();
        let content_h = total_h + 2.0;

        let state_ref = &mut *state;
        let rects_ref = &rects;
        let scroll_id = tokens_scroll_id();
        ui.scroll_area(scroll_id, viewport, content_h, move |ui, _content| {
            let events: Vec<InputEvent> = ui.input.events.clone();
            for ev in &events {
                match ev {
                    InputEvent::PointerDown { button: PointerButton::Left, x, y, modifiers } => {
                        let (cx, cy) = ui.content_point(*x, *y);
                        if let Some(idx) = rects_ref.iter().position(|r| r.contains(cx, cy)) {
                            ui.state.focus = None;
                            state_ref.token_pointer_down(idx, modifiers.shift, modifiers.ctrl);
                        }
                    }
                    InputEvent::PointerMove { x, y } => {
                        if ui.input.pointer_down && state_ref.drag_anchor.is_some() {
                            let (cx, cy) = ui.content_point(*x, *y);
                            if let Some(idx) = rects_ref.iter().position(|r| r.contains(cx, cy)) {
                                state_ref.drag_to(idx);
                            }
                        }
                    }
                    InputEvent::PointerUp { button: PointerButton::Left, .. } => state_ref.end_drag(),
                    _ => {}
                }
            }
            if !ui.input.pointer_down {
                state_ref.end_drag();
            }

            for (i, token) in state_ref.tokens.iter().enumerate() {
                let rect = rects_ref[i];
                let it = ui.interact(token_id(i), rect, true);
                if it.hovered {
                    ui.state.cursor = CursorKind::Hand;
                }
                let selected = state_ref.selected.get(i).copied().unwrap_or(false);
                let fill = if selected {
                    p.accent
                } else if it.hovered {
                    p.surface_hover
                } else {
                    p.surface_alt
                };
                let stroke = if selected { p.accent } else { p.border };
                ui.fill_rounded(rect, 6.0, fill);
                ui.stroke_rounded(rect, 6.0, stroke, 1.0);
                let fg = if selected { p.selection_text } else { p.text };
                ui.text_row_raw(&token.text, rect.x, rect.y, rect.w, rect.h, 13.5, NORMAL, fg, TextAlign::Center);
            }
        });
        state.token_rects = rects;
    }

    ui.text_row(
        "提示：Shift+点击 连选；Ctrl+点击 加选/取消；Esc 关闭。",
        PAD,
        footer_y,
        avail_w,
        14.0,
        10.5,
        NORMAL,
        p.text_muted,
        TextAlign::Leading,
    );

    ui.end_frame();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_texts(text: &str) -> Vec<String> {
        tokenize_for_explosion(text).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn chinese_text_is_exploded_into_multi_character_words() {
        assert_eq!(token_texts("今天天气真好"), vec!["今天", "天气", "真好"]);
        assert_eq!(token_texts("我明天去北京"), vec!["我", "明天", "去", "北京"]);
        assert_eq!(token_texts("你好，世界！"), vec!["你好", "，", "世界", "！"]);
    }

    #[test]
    fn english_words_and_urls_stay_whole_while_punctuation_splits() {
        assert_eq!(
            token_texts("Hello World, visit https://example.com/a?b=1."),
            vec!["Hello", "World", ",", "visit", "https://example.com/a?b=1", "."]
        );
        assert_eq!(token_texts("版本 v6.0.0 发布"), vec!["版本", "v6", ".", "0", ".", "0", "发布"]);
    }

    #[test]
    fn selected_words_join_with_original_spaces_and_newlines() {
        let text = "Hello World\n今天天气真好";
        let tokens = tokenize_for_explosion(text);
        let names: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(names, vec!["Hello", "World", "今天", "天气", "真好"]);
        let all = vec![true; tokens.len()];
        assert_eq!(selected_text(&tokens, &all), text);
        let pick = vec![false, true, false, true, false];
        assert_eq!(selected_text(&tokens, &pick), "World天气");
        let pick2 = vec![true, false, true, false, false];
        assert_eq!(selected_text(&tokens, &pick2), "Hello今天");
    }

    #[test]
    fn empty_or_whitespace_text_yields_no_tokens() {
        assert!(tokenize_for_explosion("").is_empty());
        assert!(tokenize_for_explosion("   \n\t ").is_empty());
    }

    #[test]
    fn token_click_modifiers_and_drag_follow_explosion_selection_rules() {
        let mut state = RecognizeState::new(
            RecognizeKind::Text,
            None,
            "Hello World\n今天天气真好".to_string(),
        );
        // 普通点击第 1 个词块（Hello）：单选并记录锚点
        state.token_pointer_down(0, false, false);
        state.end_drag();
        assert_eq!(state.selected_text(), "Hello");
        // Ctrl 点击第 3 个词块（今天）：加选
        state.token_pointer_down(2, false, true);
        state.end_drag();
        assert_eq!(state.selected_text(), "Hello今天");
        assert_eq!(state.selected_count(), 2);
        // Ctrl 再点一次取消
        state.token_pointer_down(0, false, true);
        state.end_drag();
        assert_eq!(state.selected_text(), "今天");
        // Shift 点击以 last_click(0) 为锚点连选 0..=1（跨过未选中的 World）
        state.token_pointer_down(1, true, false);
        state.end_drag();
        assert_eq!(state.selected_count(), 2);
        assert_eq!(state.selected_text(), "Hello World");
        // 拖动：按下 World(1) 后拖过 今天(2)/天气(3)
        state.token_pointer_down(1, false, false);
        state.drag_to(3);
        assert_eq!(state.selected_text(), "World\n今天天气");
        state.end_drag();
        assert!(state.drag_anchor.is_none());
        state.select_all();
        assert_eq!(state.selected_count(), 5);
        state.clear_selection();
        assert_eq!(state.selected_count(), 0);
        assert_eq!(state.selected_text(), "");
    }

    #[test]
    fn copying_empty_content_reports_error_without_touching_clipboard() {
        let mut state = RecognizeState::new(RecognizeKind::Text, None, String::new());
        state.copy_text("", "全文");
        assert!(!state.status_ok);
        assert_eq!(state.status, "没有可复制的内容");
    }

    #[test]
    fn open_link_rejects_non_http_content_without_launching_browser() {
        let mut state = RecognizeState::new(RecognizeKind::Qr, None, "not a url".to_string());
        state.open_link();
        assert!(!state.status_ok);
        assert!(state.status.contains("不是 http/https 链接"));
        assert!(is_http_url("https://example.com/a?b=1"));
        assert!(is_http_url("HTTP://EXAMPLE.COM"));
        assert!(!is_http_url("example.com"));
    }
}
