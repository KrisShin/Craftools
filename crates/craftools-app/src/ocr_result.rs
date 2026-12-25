//! 截图文字识别 / 二维码识别的结果窗口与“大爆炸”式分词选择。
//!
//! 设计取舍：
//! - 识别结果不直接覆盖剪贴板，而是交给独立 egui 视口：上方是可编辑的多行文本域，
//!   下方把文本拆成可点选/拖动选择的词块（锤子“大爆炸”的交互形态），用户确认后再复制
//!   全文或选中片段。窗口是标准可激活窗口，保证 TextEdit 能正常获得键盘焦点与 IME 输入；
//!   预览窗口那套 `WS_EX_NOACTIVATE` 无边框样式不适用于需要输入的文本域。
//! - 分词不引入第三方中文分词库：ASCII 单词/数字整体成块、URL 保持完整、中文按常见虚词单字
//!   与双字组合切分，标点单独成块；够用且可离线、零额外依赖。复制选中片段时按原文本间隙
//!   恢复英文单词间空格与换行。
//! - 窗口状态放在 `Arc<Mutex<Option<RecognizeWindowState>>>`，子视口直接读写同一份状态，
//!   主窗口只负责声明/销毁视口，避免跨视口借用 `CraftoolsApp`。

use eframe::egui;
use craftools_icons::Icon;

use crate::app::CraftoolsApp;
use crate::icons::IconCache;
use crate::theme::{self, ButtonKind, Palette};
use crate::winutil;

/// 识别结果来源：系统 OCR 文本或二维码内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecognizeKind {
    Text,
    Qr,
}

impl RecognizeKind {
    pub(crate) fn window_title(self) -> &'static str {
        match self {
            RecognizeKind::Text => "Craftools · 文字识别",
            RecognizeKind::Qr => "Craftools · 二维码识别",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            RecognizeKind::Text => "文字识别 · 大爆炸",
            RecognizeKind::Qr => "二维码识别",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            RecognizeKind::Text => "已去除中文之间多余的空格；可在上方直接编辑，或在下方点选、拖动复制词语。",
            RecognizeKind::Qr => "已解析二维码内容；可在上方编辑后复制，链接可直接打开。",
        }
    }
}

/// 大爆炸词块：记录在原文中的字节区间与与前一词块之间的原始空白。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExplodeToken {
    pub text: String,
    pub gap_before: String,
    pub start: usize,
    pub end: usize,
}

pub(crate) struct RecognizeWindowState {
    pub kind: RecognizeKind,
    pub engine: Option<String>,
    pub text: String,
    pub tokens: Vec<ExplodeToken>,
    pub selected: Vec<bool>,
    pub token_rects: Vec<egui::Rect>,
    pub drag_anchor: Option<usize>,
    pub last_click: Option<usize>,
    pub status: String,
    pub status_ok: bool,
    pub request_close: bool,
    pub focus_edit: bool,
    pub focus_first: bool,
    pub initialized: bool,
    pub icons: IconCache,
    pub palette: Palette,
}

impl RecognizeWindowState {
    pub(crate) fn new(
        kind: RecognizeKind,
        engine: Option<String>,
        text: String,
        palette: Palette,
    ) -> Self {
        let mut state = Self {
            kind,
            engine,
            text,
            tokens: Vec::new(),
            selected: Vec::new(),
            token_rects: Vec::new(),
            drag_anchor: None,
            last_click: None,
            status: String::new(),
            status_ok: true,
            request_close: false,
            focus_edit: true,
            focus_first: true,
            initialized: false,
            icons: IconCache::new(),
            palette,
        };
        state.retokenize();
        state
    }

    pub(crate) fn retokenize(&mut self) {
        self.tokens = tokenize_for_explosion(&self.text);
        self.selected = vec![false; self.tokens.len()];
        self.token_rects.clear();
        self.drag_anchor = None;
        self.last_click = None;
    }

    pub(crate) fn selected_count(&self) -> usize {
        self.selected.iter().filter(|s| **s).count()
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selected.fill(false);
    }

    pub(crate) fn select_all(&mut self) {
        self.selected.fill(true);
    }

    fn select_range(&mut self, a: usize, b: usize) {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for (i, s) in self.selected.iter_mut().enumerate() {
            *s = i >= lo && i <= hi;
        }
    }

    fn toggle(&mut self, idx: usize) {
        if let Some(s) = self.selected.get_mut(idx) {
            *s = !*s;
        }
    }

    pub(crate) fn selected_text(&self) -> String {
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
        match winutil::copy_text_to_clipboard(text) {
            Ok(()) => self.set_status(true, format!("已复制{label}（{chars} 字）")),
            Err(e) => self.set_status(false, format!("复制失败: {e}")),
        }
    }

    fn open_link(&mut self) {
        let url = self.text.trim().to_string();
        if !is_http_url(&url) {
            self.set_status(false, "当前内容不是 http/https 链接");
            return;
        }
        match winutil::open_url(&url) {
            Ok(()) => self.set_status(true, "已在浏览器打开链接"),
            Err(e) => self.set_status(false, format!("打开链接失败: {e:#}")),
        }
    }
}

fn is_http_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_cjk_ideograph(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
    )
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
    "为什么", "怎么样", "是不是", "有没有",
    "你好", "我们", "你们", "他们", "她们", "它们", "大家", "自己",
    "这个", "那个", "一个", "没有", "可以", "什么", "怎么", "因为", "所以",
    "但是", "如果", "已经", "还是", "或者", "然后", "这样", "那样", "这里",
    "那里", "哪里", "知道", "觉得", "时候", "现在", "今天", "明天", "昨天",
    "不是", "就是", "需要", "使用", "支持", "问题", "时间", "工作", "文件",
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
pub(crate) fn tokenize_for_explosion(text: &str) -> Vec<ExplodeToken> {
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
pub(crate) fn selected_text(tokens: &[ExplodeToken], selected: &[bool]) -> String {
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

fn hit_token(rects: &[egui::Rect], pos: egui::Pos2) -> Option<usize> {
    rects.iter().position(|r| r.contains(pos))
}

fn recognize_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("craftools_recognize_window")
}

/// 主窗口每帧调用：同步调色板并声明/销毁识别结果视口。
pub(crate) fn render_window(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let shared = app.recognize_window.clone();
    {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().map(|s| s.request_close).unwrap_or(false) {
            *guard = None;
        }
        let Some(state) = guard.as_mut() else {
            return;
        };
        state.palette = p.clone();
    }
    let id = recognize_viewport_id();
    let kind = {
        let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|s| s.kind).unwrap_or(RecognizeKind::Text)
    };
    let builder = egui::ViewportBuilder::default()
        .with_title(kind.window_title())
        .with_inner_size([660.0, 580.0])
        .with_min_inner_size([420.0, 340.0])
        .with_resizable(true)
        .with_always_on_top();
    let child = shared.clone();
    ctx.show_viewport_deferred(id, builder, move |pctx, _class| {
        recognize_window_ui(pctx, &child);
    });
    ctx.request_repaint_of(id);
}

fn recognize_window_ui(
    ctx: &egui::Context,
    shared: &std::sync::Arc<std::sync::Mutex<Option<RecognizeWindowState>>>,
) {
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    let p = state.palette.clone();
    if !state.initialized {
        state.initialized = true;
        crate::app::setup_fonts(ctx);
    }
    theme::apply(ctx, &p);

    if ctx.input(|i| i.viewport().close_requested()) {
        state.request_close = true;
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        state.request_close = true;
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    if state.focus_first {
        state.focus_first = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    let frame = egui::Frame::NONE
        .fill(p.bg)
        .inner_margin(egui::Margin::same(14));
    egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;

        // 标题栏
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let ictx = ui.ctx().clone();
            let icon = match state.kind {
                RecognizeKind::Text => Icon::Scan,
                RecognizeKind::Qr => Icon::QrCode,
            };
            let (icon_rect, _) =
                ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
            state.icons.image_tinted(&ictx, icon, 18.0, p.accent).paint_at(
                ui,
                egui::Rect::from_center_size(icon_rect.center(), egui::vec2(18.0, 18.0)),
            );
            ui.label(
                egui::RichText::new(state.kind.heading())
                    .strong()
                    .size(16.0)
                    .color(p.text),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon_button(ui, &mut state.icons, Icon::Close, 12.0, &p, "关闭（Esc）")
                    .clicked()
                {
                    state.request_close = true;
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            });
        });
        let hint = match &state.engine {
            Some(engine) if state.kind == RecognizeKind::Text => {
                format!("识别引擎：{engine} · {}", state.kind.hint())
            }
            _ => state.kind.hint().to_string(),
        };
        ui.label(
            egui::RichText::new(hint)
                .size(11.5)
                .color(p.text_muted),
        );

        // 可编辑文本域
        let mut edited = false;
        egui::Frame::default()
            .fill(p.surface_alt)
            .stroke(egui::Stroke::new(1.0_f32, p.border))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let resp = ui.add(
                    egui::TextEdit::multiline(&mut state.text)
                        .id(egui::Id::new("craftools_recognize_text_edit"))
                        .frame(false)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY)
                        .text_color(p.text)
                        .hint_text("在此编辑识别结果…"),
                );
                if std::mem::take(&mut state.focus_edit) {
                    resp.request_focus();
                }
                edited = resp.changed();
            });
        if edited {
            state.retokenize();
        }

        // 操作栏
        let selected_count = state.selected_count();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if theme::accent_button(ui, &mut state.icons, Icon::Copy, "复制全文", &p, true)
                .clicked()
            {
                let text = state.text.clone();
                state.copy_text(&text, "全文");
            }
            let selected_label = if selected_count > 0 {
                format!("复制选中 ({selected_count})")
            } else {
                "复制选中".to_string()
            };
            if theme::accent_button_enabled(
                ui,
                &mut state.icons,
                Icon::Copy,
                &selected_label,
                &p,
                false,
                selected_count > 0,
            )
            .clicked()
            {
                let text = state.selected_text();
                state.copy_text(&text, "选中词语");
            }
            if theme::text_button(ui, "全选", &p, ButtonKind::Ghost).clicked() {
                state.select_all();
            }
            if themed_clear_button(ui, &p, selected_count > 0) {
                state.clear_selection();
            }
            if state.kind == RecognizeKind::Qr
                && is_http_url(state.text.trim())
                && theme::accent_button(
                    ui,
                    &mut state.icons,
                    Icon::ExternalLink,
                    "打开链接",
                    &p,
                    false,
                )
                .clicked()
            {
                state.open_link();
            }
            if !state.status.is_empty() {
                let color = if state.status_ok { p.success } else { p.danger };
                ui.label(egui::RichText::new(&state.status).size(11.5).color(color));
            }
        });

        // 大爆炸词块区域
        ui.label(
            egui::RichText::new(format!(
                "大爆炸分词 · 点击或按住拖动选择（已选 {} / {}）",
                selected_count,
                state.tokens.len()
            ))
            .size(11.5)
            .color(p.text_secondary),
        );
        let old_rects = std::mem::take(&mut state.token_rects);
        apply_token_pointer_input(ui, state, &old_rects);
        let tokens_area = egui::Frame::default()
            .fill(p.surface)
            .stroke(egui::Stroke::new(1.0_f32, p.border))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::same(8));
        tokens_area.show(ui, |ui| {
            ui.set_width(ui.available_width());
            if state.tokens.is_empty() {
                ui.label(
                    egui::RichText::new("没有可拆分的文字")
                        .size(12.0)
                        .color(p.text_muted),
                );
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt("craftools_recognize_tokens_scroll")
                .auto_shrink([false, false])
                .max_height(280.0)
                .show(ui, |ui| {
                    let mut rects = Vec::with_capacity(state.tokens.len());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        let pointer = ui.ctx().pointer_hover_pos();
                        let mut hovered_any = false;
                        for (i, token) in state.tokens.iter().enumerate() {
                            let selected = state.selected.get(i).copied().unwrap_or(false);
                            let color = if selected { p.accent_text } else { p.text };
                            let font = egui::FontId::proportional(13.5);
                            let galley = ui.fonts(|f| {
                                f.layout_no_wrap(token.text.clone(), font.clone(), color)
                            });
                            let size = egui::vec2(galley.size().x + 16.0, 28.0);
                            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                            let hovered = pointer.map(|pos| rect.contains(pos)).unwrap_or(false);
                            hovered_any |= hovered;
                            let fill = if selected {
                                p.accent
                            } else if hovered {
                                p.surface_hover
                            } else {
                                p.surface_alt
                            };
                            let stroke = if selected {
                                egui::Stroke::new(1.0_f32, p.accent)
                            } else {
                                egui::Stroke::new(1.0_f32, p.border)
                            };
                            let painter = ui.painter();
                            painter.rect_filled(rect, 6.0, fill);
                            painter.rect_stroke(rect, 6.0, stroke, egui::StrokeKind::Inside);
                            let pos = egui::pos2(
                                rect.center().x - galley.size().x * 0.5,
                                rect.center().y - galley.size().y * 0.5,
                            );
                            painter.galley(pos, galley, color);
                            rects.push(rect);
                        }
                        if hovered_any {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                    });
                    state.token_rects = rects;
                });
        });
        ui.label(
            egui::RichText::new("提示：Shift+点击 连选；Ctrl+点击 加选/取消；Esc 关闭。")
                .size(10.5)
                .color(p.text_muted),
        );
    });

    if state.request_close {
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        // 主窗口可能处于隐藏状态：投递 WM_PAINT 让根视图执行一帧以销毁子视口。
        crate::winutil::wake_main_window();
    }
}

fn themed_clear_button(ui: &mut egui::Ui, p: &Palette, enabled: bool) -> bool {
    let resp = theme::text_button(ui, "清空", p, ButtonKind::Ghost);
    if enabled {
        resp.clicked()
    } else {
        false
    }
}

fn apply_token_pointer_input(
    ui: &egui::Ui,
    state: &mut RecognizeWindowState,
    rects: &[egui::Rect],
) {
    let (pressed, down, released, pos, modifiers) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
            i.pointer.interact_pos(),
            i.modifiers,
        )
    });
    if let Some(pos) = pos {
        if pressed {
            if let Some(idx) = hit_token(rects, pos) {
                if modifiers.shift {
                    let anchor = state.last_click.unwrap_or(idx);
                    state.select_range(anchor, idx);
                    state.drag_anchor = Some(anchor);
                } else if modifiers.command {
                    state.toggle(idx);
                    state.last_click = Some(idx);
                    state.drag_anchor = None;
                } else {
                    state.clear_selection();
                    if let Some(s) = state.selected.get_mut(idx) {
                        *s = true;
                    }
                    state.drag_anchor = Some(idx);
                    state.last_click = Some(idx);
                }
            }
        } else if down {
            if let Some(anchor) = state.drag_anchor {
                if let Some(idx) = hit_token(rects, pos) {
                    state.select_range(anchor, idx);
                }
            }
        }
    }
    if released {
        state.drag_anchor = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_texts(text: &str) -> Vec<String> {
        tokenize_for_explosion(text)
            .into_iter()
            .map(|t| t.text)
            .collect()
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
    fn recognize_window_renders_text_area_and_tokens_without_panicking() {
        let state = RecognizeWindowState::new(
            RecognizeKind::Text,
            Some("系统 OCR".to_string()),
            "你好 世界\nHello World".to_string(),
            Palette::dark(),
        );
        let shared = std::sync::Arc::new(std::sync::Mutex::new(Some(state)));
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(660.0, 580.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            recognize_window_ui(ctx, &shared);
        });
        assert!(!out.shapes.is_empty());
        let guard = shared.lock().unwrap();
        let state = guard.as_ref().unwrap();
        assert_eq!(state.tokens.len(), 4, "你好/世界/Hello/World 四个词块");
        assert_eq!(state.token_rects.len(), 4, "词块应完成布局并记录命中矩形");
        assert_eq!(
            state.tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            vec!["你好", "世界", "Hello", "World"]
        );
    }
}
