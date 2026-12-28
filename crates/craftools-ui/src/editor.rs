//! 文本编辑器：UTF-16 缓冲、选区、撤销/重做、剪贴板、IME 组合与 DirectWrite 光标命中。
//!
//! 设计取舍：
//! - 文本使用 UTF-16 偏移，与 DirectWrite 命中测试及 IMM32 组合串保持一致，避免每次移动
//!   光标都做编码转换；光标左右移动与退格删除跳过代理对边界，不会拆开 emoji。
//! - 编辑操作前压入快照实现撤销/重做（上限 200 步），连续输入按每次字符一步撤销，行为可预期；
//!   IME 组合串尚未提交时不进入文本，只参与显示布局，提交时一次性替换选区并记一步撤销。
//! - 单行/多行、自动换行、是否画边框由 `EditorOptions` 控制；未聚焦时只展示，不消费键盘事件。
//! - 剪贴板读写为系统级副作用操作，相关测试标记 `#[ignore]`，默认测试不触碰系统剪贴板。

use std::time::Instant;

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_HIT_TEST_METRICS,
    DWRITE_TEXT_METRICS,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

use crate::color::Color;
use crate::input::{InputEvent, Modifiers, PointerButton};
use crate::ui::{Rect, Response, TextAlign, Ui, WidgetId};

const CF_UNICODETEXT: u32 = 13;

pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0D;
pub const VK_END: u32 = 0x23;
pub const VK_HOME: u32 = 0x24;
pub const VK_LEFT: u32 = 0x25;
pub const VK_UP: u32 = 0x26;
pub const VK_RIGHT: u32 = 0x27;
pub const VK_DOWN: u32 = 0x28;
pub const VK_DELETE: u32 = 0x2E;
pub const VK_A: u32 = 0x41;
pub const VK_C: u32 = 0x43;
pub const VK_V: u32 = 0x56;
pub const VK_X: u32 = 0x58;
pub const VK_Y: u32 = 0x59;
pub const VK_Z: u32 = 0x5A;

const UNDO_LIMIT: usize = 200;

/// 编辑器外观与行为选项。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorOptions {
    pub multiline: bool,
    /// 多行时是否按宽度自动换行。
    pub wrap: bool,
    pub font_size: f32,
    /// 是否由编辑器自己绘制嵌入玻璃底板与聚焦强调描边。
    pub framed: bool,
    pub placeholder: &'static str,
}

impl Default for EditorOptions {
    fn default() -> Self {
        Self { multiline: true, wrap: true, font_size: 13.5, framed: true, placeholder: "" }
    }
}

impl EditorOptions {
    pub fn single_line(placeholder: &'static str) -> Self {
        Self { multiline: false, wrap: false, font_size: 13.5, framed: true, placeholder }
    }

    pub fn multiline(placeholder: &'static str) -> Self {
        Self { multiline: true, wrap: true, font_size: 13.5, framed: true, placeholder }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EditSnapshot {
    text: Vec<u16>,
    caret: usize,
    anchor: usize,
}

/// 可编辑文本状态（单行/多行共用）。
#[derive(Clone, Debug)]
pub struct TextEditor {
    text: Vec<u16>,
    caret: usize,
    anchor: usize,
    composing: Vec<u16>,
    composing_active: bool,
    composing_cursor: usize,
    dragging: bool,
    revision: u64,
    undo: Vec<EditSnapshot>,
    redo: Vec<EditSnapshot>,
    last_edit: Instant,
}

impl Default for TextEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEditor {
    pub fn new() -> Self {
        Self {
            text: Vec::new(),
            caret: 0,
            anchor: 0,
            composing: Vec::new(),
            composing_active: false,
            composing_cursor: 0,
            dragging: false,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: Instant::now(),
        }
    }

    pub fn with_text(s: &str) -> Self {
        let mut e = Self::new();
        e.set_text(s);
        e
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }

    pub fn text_utf16(&self) -> &[u16] {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// 最近一次文本变更时间（用于光标闪烁/外部判断是否有编辑）。
    pub fn last_edit(&self) -> Instant {
        self.last_edit
    }

    /// 文本修订号：每次文本内容变化递增，调用方据此判断是否重新分词/刷新。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn touch(&mut self) {
        self.last_edit = Instant::now();
    }

    fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.touch();
    }

    /// 设置全新文本并清空撤销栈（光标移到末尾）。
    pub fn set_text(&mut self, s: &str) {
        self.text = s.encode_utf16().collect();
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.composing.clear();
        self.composing_active = false;
        self.composing_cursor = 0;
        self.dragging = false;
        self.undo.clear();
        self.redo.clear();
        self.bump();
    }

    pub fn clear(&mut self) {
        self.snapshot();
        if !self.text.is_empty() {
            self.text.clear();
            self.caret = 0;
            self.anchor = 0;
            self.bump();
        }
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    pub fn selection_range(&self) -> (usize, usize) {
        if self.caret < self.anchor {
            (self.caret, self.anchor)
        } else {
            (self.anchor, self.caret)
        }
    }

    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection_range();
        (a < b).then(|| String::from_utf16_lossy(&self.text[a..b]))
    }

    /// 直接设置选区（偏移会钳制到文本范围并落到代理对边界）。
    pub fn set_selection(&mut self, anchor: usize, caret: usize) {
        self.anchor = floor_boundary(&self.text, anchor.min(self.text.len()));
        self.caret = floor_boundary(&self.text, caret.min(self.text.len()));
        self.touch();
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
        self.touch();
    }

    pub fn clear_selection(&mut self) {
        self.anchor = self.caret;
        self.touch();
    }

    fn snapshot(&mut self) {
        self.undo.push(EditSnapshot { text: self.text.clone(), caret: self.caret, anchor: self.anchor });
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.redo.push(EditSnapshot { text: self.text.clone(), caret: self.caret, anchor: self.anchor });
        self.text = prev.text;
        self.caret = prev.caret.min(self.text.len());
        self.anchor = prev.anchor.min(self.text.len());
        self.composing.clear();
        self.composing_active = false;
        self.bump();
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(EditSnapshot { text: self.text.clone(), caret: self.caret, anchor: self.anchor });
        self.text = next.text;
        self.caret = next.caret.min(self.text.len());
        self.anchor = next.anchor.min(self.text.len());
        self.composing.clear();
        self.composing_active = false;
        self.bump();
        true
    }

    pub fn insert_utf16(&mut self, units: &[u16]) {
        if units.is_empty() {
            return;
        }
        self.snapshot();
        let (a, b) = self.selection_range();
        self.text.splice(a..b, units.iter().copied());
        self.caret = a + units.len();
        self.anchor = self.caret;
        self.bump();
    }

    pub fn insert_str(&mut self, s: &str) {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.insert_utf16(&units);
    }

    pub fn backspace(&mut self) {
        if !self.has_selection() && self.caret == 0 {
            return;
        }
        self.snapshot();
        if self.has_selection() {
            let (a, b) = self.selection_range();
            self.text.drain(a..b);
            self.caret = a;
            self.anchor = a;
        } else {
            let from = prev_boundary(&self.text, self.caret);
            self.text.drain(from..self.caret);
            self.caret = from;
            self.anchor = from;
        }
        self.bump();
    }

    pub fn delete_forward(&mut self) {
        if !self.has_selection() && self.caret >= self.text.len() {
            return;
        }
        self.snapshot();
        if self.has_selection() {
            let (a, b) = self.selection_range();
            self.text.drain(a..b);
            self.caret = a;
            self.anchor = a;
        } else {
            let to = next_boundary(&self.text, self.caret);
            self.text.drain(self.caret..to);
        }
        self.bump();
    }

    fn set_caret_inner(&mut self, pos: usize, shift: bool) {
        let pos = floor_boundary(&self.text, pos.min(self.text.len()));
        self.caret = pos;
        if !shift {
            self.anchor = pos;
        }
        self.touch();
    }

    pub fn move_left(&mut self, shift: bool, ctrl: bool) {
        if !shift && self.has_selection() {
            self.set_caret_inner(self.selection_range().0, false);
        } else {
            let cur = self.caret;
            let p = if ctrl { prev_word_boundary(&self.text, cur) } else { prev_boundary(&self.text, cur) };
            self.set_caret_inner(p, shift);
        }
    }

    pub fn move_right(&mut self, shift: bool, ctrl: bool) {
        if !shift && self.has_selection() {
            self.set_caret_inner(self.selection_range().1, false);
        } else {
            let cur = self.caret;
            let p = if ctrl { next_word_boundary(&self.text, cur) } else { next_boundary(&self.text, cur) };
            self.set_caret_inner(p, shift);
        }
    }

    pub fn move_home(&mut self, shift: bool, ctrl: bool, layout: Option<&IDWriteTextLayout>) {
        if ctrl || layout.is_none() {
            self.set_caret_inner(0, shift);
            return;
        }
        let pos = match self.caret_point(layout) {
            Some((_, top, h, _)) => line_bound_at(layout.unwrap(), top + h * 0.5, false),
            None => 0,
        };
        self.set_caret_inner(pos, shift);
    }

    pub fn move_end(&mut self, shift: bool, ctrl: bool, layout: Option<&IDWriteTextLayout>) {
        if ctrl || layout.is_none() {
            let end = self.text.len();
            self.set_caret_inner(end, shift);
            return;
        }
        let pos = match self.caret_point(layout) {
            Some((_, top, h, _)) => line_bound_at(layout.unwrap(), top + h * 0.5, true),
            None => self.text.len(),
        };
        self.set_caret_inner(pos, shift);
    }

    pub fn move_vertical(&mut self, down: bool, shift: bool, layout: &IDWriteTextLayout) {
        let Some((x, top, h, _)) = self.caret_point(Some(layout)) else {
            return;
        };
        let target_y = if down {
            top + h * 1.5
        } else if top <= 0.5 {
            0.0
        } else {
            (top - h * 0.5).max(0.0)
        };
        let pos = hit_test(layout, x, target_y);
        self.set_caret_inner(pos, shift);
    }

    /// 双击选词：ASCII 单词（字母/数字/下划线）整体、连续空白整体、其余连续字符（含中文）整体。
    pub fn select_word_at(&mut self, pos: usize) {
        if self.text.is_empty() {
            return;
        }
        let pos = pos.min(self.text.len());
        let class = |u: u16| -> u8 {
            match char::from_u32(u as u32) {
                Some(c) if c.is_ascii_alphanumeric() || c == '_' => 0,
                Some(c) if c.is_whitespace() => 1,
                Some(c) if is_cjk(c) => 2,
                _ => 3,
            }
        };
        let mut a = pos;
        while a > 0 {
            let p = prev_boundary(&self.text, a);
            if class(self.text[p]) != class(self.text[a.min(self.text.len() - 1)]) {
                break;
            }
            a = p;
        }
        let mut b = pos;
        if pos < self.text.len() {
            let cls = class(self.text[pos]);
            while b < self.text.len() && class(self.text[b]) == cls {
                b = next_boundary(&self.text, b);
            }
        }
        self.anchor = a;
        self.caret = b;
        self.touch();
    }

    // ---------- 剪贴板 ----------

    pub fn copy_selection(&mut self) -> bool {
        match self.selected_text() {
            Some(sel) => clipboard_set_text(&sel),
            None => false,
        }
    }

    pub fn cut_selection(&mut self) -> bool {
        if self.selected_text().is_some() && self.copy_selection() {
            self.snapshot();
            let (a, b) = self.selection_range();
            self.text.drain(a..b);
            self.caret = a;
            self.anchor = a;
            self.bump();
            true
        } else {
            false
        }
    }

    pub fn paste_clipboard(&mut self) -> bool {
        match clipboard_get_text() {
            Some(s) => {
                self.insert_str(&s);
                true
            }
            None => false,
        }
    }

    // ---------- 键盘 ----------

    /// 处理 WM_KEYDOWN（不含回车/字符输入，它们由 `handle_char` 处理）。
    pub fn handle_key(&mut self, vk: u32, modifiers: Modifiers, layout: Option<&IDWriteTextLayout>, multiline: bool) -> bool {
        if modifiers.ctrl {
            match vk {
                VK_A => {
                    self.select_all();
                    return true;
                }
                VK_C => {
                    self.copy_selection();
                    return true;
                }
                VK_X => {
                    self.cut_selection();
                    return true;
                }
                VK_V => {
                    self.paste_clipboard();
                    return true;
                }
                VK_Z => {
                    if modifiers.shift {
                        self.redo();
                    } else {
                        self.undo();
                    }
                    return true;
                }
                VK_Y => {
                    self.redo();
                    return true;
                }
                _ => {}
            }
        }
        match vk {
            VK_LEFT => self.move_left(modifiers.shift, modifiers.ctrl),
            VK_RIGHT => self.move_right(modifiers.shift, modifiers.ctrl),
            VK_UP => {
                if multiline {
                    if let Some(l) = layout {
                        self.move_vertical(false, modifiers.shift, l);
                    }
                }
            }
            VK_DOWN => {
                if multiline {
                    if let Some(l) = layout {
                        self.move_vertical(true, modifiers.shift, l);
                    }
                }
            }
            VK_HOME => self.move_home(modifiers.shift, modifiers.ctrl, layout),
            VK_END => self.move_end(modifiers.shift, modifiers.ctrl, layout),
            VK_BACK => self.backspace(),
            VK_DELETE => self.delete_forward(),
            VK_TAB => return false,
            VK_RETURN => return false,
            _ => return false,
        }
        true
    }

    /// 处理 WM_CHAR：回车统一存为 '\n'（单行忽略），Tab 在可换行时展开为 4 空格，忽略控制字符。
    pub fn handle_char(&mut self, ch: u16, multiline: bool) -> bool {
        if ch == b'\r' as u16 || ch == b'\n' as u16 {
            if multiline {
                self.insert_utf16(&[b'\n' as u16]);
            }
            return true;
        }
        if ch == b'\t' as u16 {
            if multiline {
                self.insert_utf16(&[b' ' as u16, b' ' as u16, b' ' as u16, b' ' as u16]);
            }
            return true;
        }
        if ch >= 0x20 && ch != 0x7F {
            self.insert_utf16(&[ch]);
            true
        } else {
            // 控制字符（Ctrl+A 等经 WM_CHAR 回传）不插入文本
            false
        }
    }

    // ---------- IME ----------

    pub fn composing_active(&self) -> bool {
        self.composing_active
    }

    pub fn composing_text(&self) -> String {
        String::from_utf16_lossy(&self.composing)
    }

    pub fn set_composition(&mut self, comp: &str, cursor: usize) {
        self.composing = comp.encode_utf16().collect();
        self.composing_cursor = cursor.min(self.composing.len());
        self.composing_active = !self.composing.is_empty() || cursor > 0;
        self.touch();
    }

    pub fn end_composition(&mut self) {
        self.composing.clear();
        self.composing_cursor = 0;
        self.composing_active = false;
        self.touch();
    }

    pub fn commit_composition(&mut self, result: &str) {
        if !result.is_empty() {
            self.insert_str(result);
        }
        self.end_composition();
    }

    /// 显示用文本：组合中时把组合串插入到选区位置（替换选区），并给出显示光标与下划线范围。
    pub fn display_units(&self) -> (Vec<u16>, usize, Option<(usize, usize)>) {
        if !self.composing_active {
            return (self.text.clone(), self.caret.min(self.text.len()), None);
        }
        let (a, b) = self.selection_range();
        let mut out = Vec::with_capacity(self.text.len() + self.composing.len());
        out.extend_from_slice(&self.text[..a]);
        out.extend_from_slice(&self.composing);
        let comp = (a, a + self.composing.len());
        let caret = a + self.composing_cursor.min(self.composing.len());
        out.extend_from_slice(&self.text[b..]);
        (out, caret, Some(comp))
    }

    /// 布局内的光标位置 (x, top, height, layout_width)。布局失败返回 None。
    pub fn caret_point(&self, layout: Option<&IDWriteTextLayout>) -> Option<(f32, f32, f32, f32)> {
        let (_, caret, _) = self.display_units();
        caret_point_at(layout?, caret)
    }
}

pub(crate) fn caret_point_at(layout: &IDWriteTextLayout, pos: usize) -> Option<(f32, f32, f32, f32)> {
    let mut x = 0.0f32;
    let mut y = 0.0f32;
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    let ok = unsafe { layout.HitTestTextPosition(pos as u32, false, &mut x, &mut y, &mut m) }.is_ok();
    if !ok {
        return None;
    }
    let mut tm = DWRITE_TEXT_METRICS::default();
    let width = unsafe { layout.GetMetrics(&mut tm).ok().map(|_| tm.width).unwrap_or(0.0) };
    Some((x, y, m.height.max(1.0), width))
}

pub(crate) fn layout_height(layout: &IDWriteTextLayout) -> f32 {
    let mut tm = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut tm).ok() };
    tm.height
}

fn is_low_surrogate(u: u16) -> bool {
    (0xDC00..=0xDFFF).contains(&u)
}

fn is_high_surrogate(u: u16) -> bool {
    (0xD800..=0xDBFF).contains(&u)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F)
}

fn prev_boundary(text: &[u16], pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut p = pos.min(text.len()) - 1;
    if is_low_surrogate(text[p]) && p > 0 && is_high_surrogate(text[p - 1]) {
        p -= 1;
    }
    p
}

fn next_boundary(text: &[u16], pos: usize) -> usize {
    if pos >= text.len() {
        return text.len();
    }
    let mut p = pos + 1;
    if is_high_surrogate(text[pos]) && p < text.len() && is_low_surrogate(text[p]) {
        p += 1;
    }
    p
}

/// 把任意偏移吸附到不拆开代理对的边界。
fn floor_boundary(text: &[u16], pos: usize) -> usize {
    if pos > 0 && pos < text.len() && is_low_surrogate(text[pos]) && is_high_surrogate(text[pos - 1]) {
        pos - 1
    } else {
        pos
    }
}

fn prev_word_boundary(text: &[u16], pos: usize) -> usize {
    let mut p = prev_boundary(text, pos);
    while p > 0 {
        let c = char::from_u32(text[p] as u32).unwrap_or(' ');
        if !c.is_whitespace() {
            break;
        }
        p = prev_boundary(text, p);
    }
    while p > 0 {
        let prev = prev_boundary(text, p);
        let c = char::from_u32(text[prev] as u32).unwrap_or(' ');
        if c.is_whitespace() {
            break;
        }
        p = prev;
    }
    p
}

fn next_word_boundary(text: &[u16], pos: usize) -> usize {
    let mut p = next_boundary(text, pos.min(text.len()));
    while p < text.len() {
        let c = char::from_u32(text[p] as u32).unwrap_or(' ');
        if !c.is_whitespace() {
            break;
        }
        p = next_boundary(text, p);
    }
    while p < text.len() {
        let c = char::from_u32(text[p] as u32).unwrap_or(' ');
        if c.is_whitespace() {
            break;
        }
        p = next_boundary(text, p);
    }
    p
}

/// DirectWrite 命中测试：布局局部坐标 → UTF-16 偏移。
pub fn hit_test(layout: &IDWriteTextLayout, x: f32, y: f32) -> usize {
    let mut trailing = windows::Win32::Foundation::BOOL(0);
    let mut inside = windows::Win32::Foundation::BOOL(0);
    let mut m = DWRITE_HIT_TEST_METRICS::default();
    let ok = unsafe { layout.HitTestPoint(x, y, &mut trailing, &mut inside, &mut m) }.is_ok();
    if !ok {
        return 0;
    }
    let pos = m.textPosition + if trailing.as_bool() { m.length } else { 0 };
    (pos as usize).min(m.textPosition as usize + m.length as usize)
}

fn line_bound_at(layout: &IDWriteTextLayout, y: f32, to_end: bool) -> usize {
    hit_test(layout, if to_end { 1.0e6 } else { 0.0 }, y)
}

/// 选区高亮矩形（布局局部坐标）：支持跨行，每行一个矩形。
pub fn selection_rects(layout: &IDWriteTextLayout, start: usize, end: usize) -> Vec<(f32, f32, f32, f32)> {
    if start >= end {
        return Vec::new();
    }
    let mut count = 0u32;
    unsafe {
        let _ = layout.HitTestTextRange(start as u32, (end - start) as u32, 0.0, 0.0, None, &mut count);
    }
    if count == 0 {
        return Vec::new();
    }
    let mut metrics = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
    let mut actual = 0u32;
    let ok = unsafe {
        layout.HitTestTextRange(
            start as u32,
            (end - start) as u32,
            0.0,
            0.0,
            Some(&mut metrics),
            &mut actual,
        )
    }
    .is_ok();
    if !ok {
        return Vec::new();
    }
    let n = (actual as usize).min(metrics.len());
    metrics[..n]
        .iter()
        .filter(|m| m.isText.as_bool() && m.length > 0)
        .map(|m| (m.left, m.top, m.width.max(1.0), m.height))
        .collect()
}

fn make_layout(
    dwrite: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    units: &[u16],
    fmt: &IDWriteTextFormat,
    width: f32,
    height: f32,
) -> Option<IDWriteTextLayout> {
    // 空文本用单个空格建布局，才能拿到首行行高与光标位置
    let empty = [0x20u16];
    let slice = if units.is_empty() { &empty[..] } else { units };
    unsafe { dwrite.CreateTextLayout(slice, fmt, width.max(1.0), height.max(1.0)) }.ok()
}

/// 绘制并处理交互与输入；返回 `changed` 表示文本内容发生变化。
impl<'a, 'b> Ui<'a, 'b> {
    pub fn text_editor(&mut self, id: WidgetId, editor: &mut TextEditor, rect: Rect, opts: EditorOptions) -> Response {
        let it = self.interact(id, rect, true);
        let pad_x = 10.0;
        let pad_y = 8.0;
        let content = Rect {
            x: rect.x + pad_x,
            y: rect.y + pad_y,
            w: (rect.w - pad_x * 2.0).max(1.0),
            h: (rect.h - pad_y * 2.0).max(1.0),
        };
        let wrap = opts.multiline && opts.wrap;
        let weight = DWRITE_FONT_WEIGHT_NORMAL;
        let dwrite = self.canvas.device.dwrite.clone();
        let line_h = opts.font_size * 1.45;
        let before_rev = editor.revision;

        let build = |ui: &Ui<'a, 'b>, editor: &TextEditor| -> Option<IDWriteTextLayout> {
            let fmt = ui.text_format(opts.font_size, weight, TextAlign::Leading, wrap)?;
            let (units, _, _) = editor.display_units();
            make_layout(&dwrite, &units, &fmt, content.w, 100_000.0)
        };
        let mut layout = build(self, editor);

        // 1) 处理输入事件（先处理再绘制，本帧即可看到结果）
        let focused_before = self.state.focus == Some(id);
        let events: Vec<InputEvent> = self.input.events.clone();
        for ev in &events {
            match ev {
                InputEvent::Focus(false) => {
                    editor.dragging = false;
                    editor.end_composition();
                }
                InputEvent::PointerDown { button: PointerButton::Left, x, y, modifiers } => {
                    let (cx, cy) = self.content_point(*x, *y);
                    if rect.contains(cx, cy) {
                        self.state.focus = Some(id);
                        editor.dragging = true;
                        if let Some(l) = layout.as_ref() {
                            let pos = hit_test(l, (cx - content.x).clamp(0.0, content.w), (cy - content.y).clamp(0.0, 100_000.0))
                                .min(editor.text.len());
                            let pos = floor_boundary(&editor.text, pos);
                            if modifiers.shift {
                                editor.caret = pos;
                            } else {
                                editor.anchor = pos;
                                editor.caret = pos;
                            }
                        }
                    }
                }
                InputEvent::PointerMove { x, y } => {
                    if editor.dragging && self.input.pointer_down {
                        if let Some(l) = layout.as_ref() {
                            let (cx, cy) = self.content_point(*x, *y);
                            let lx = (cx - content.x).clamp(0.0, content.w);
                            let ly = (cy - content.y).clamp(0.0, 100_000.0);
                            // 空文本用单个空格建布局，命中结果需要钳回真实文本长度
                            let pos = hit_test(l, lx, ly).min(editor.text.len());
                            editor.caret = floor_boundary(&editor.text, pos);
                            editor.touch();
                        }
                    }
                }
                InputEvent::PointerUp { button: PointerButton::Left, x, y, .. } => {
                    if editor.dragging {
                        editor.dragging = false;
                        if it.double_clicked {
                            if let Some(l) = layout.as_ref() {
                                let (cx, cy) = self.content_point(*x, *y);
                                let lx = (cx - content.x).clamp(0.0, content.w);
                                let ly = (cy - content.y).clamp(0.0, 100_000.0);
                                let pos = hit_test(l, lx, ly).min(editor.text.len());
                                editor.select_word_at(pos);
                            }
                        }
                    }
                }
                InputEvent::ImeStart => {}
                InputEvent::ImeCompose { text, cursor } => {
                    editor.set_composition(text, *cursor);
                }
                InputEvent::ImeCommit { text } => {
                    if text.is_empty() {
                        editor.end_composition();
                    } else {
                        editor.commit_composition(text);
                    }
                }
                InputEvent::ImeEnd => editor.end_composition(),
                InputEvent::KeyDown { vk, modifiers } => {
                    if focused_before || self.state.focus == Some(id) {
                        editor.handle_key(*vk, *modifiers, layout.as_ref(), opts.multiline);
                    }
                }
                InputEvent::Char { ch }
                    if (focused_before || self.state.focus == Some(id)) && !editor.composing_active() =>
                {
                    editor.handle_char(*ch, opts.multiline);
                }
                _ => {}
            }
        }

        if editor.revision != before_rev {
            layout = build(self, editor);
        }

        // 2) 滚动：滚轮 + 光标保持在可视范围内
        let layout_h = layout.as_ref().map(|l| layout_height(l).max(line_h)).unwrap_or(line_h);
        let content_height = layout_h + pad_y * 2.0;
        let max_scroll = if opts.multiline { (content_height - rect.h).max(0.0) } else { 0.0 };
        let mut offset = self.state.scroll_offset(id).clamp(0.0, max_scroll);
        if it.hovered && max_scroll > 0.0 {
            let delta = self.input.wheel_delta();
            if delta != 0.0 {
                offset = (offset - delta).clamp(0.0, max_scroll);
            }
        }
        let focused = self.state.focus == Some(id);
        let display_caret = editor.display_units().1;
        if focused && max_scroll > 0.0 {
            if let Some(l) = layout.as_ref() {
                if let Some((_, cy, ch, _)) = caret_point_at(l, display_caret) {
                    let caret_top = cy;
                    let caret_bottom = cy + ch;
                    if caret_top < offset {
                        offset = caret_top;
                    }
                    if caret_bottom > offset + content.h {
                        offset = caret_bottom - content.h;
                    }
                    offset = offset.clamp(0.0, max_scroll);
                }
            }
        }
        if opts.multiline {
            self.state.set_scroll(id, offset);
        } else {
            offset = 0.0;
        }

        // 3) 嵌入玻璃底板
        if opts.framed {
            let mut spec = self.palette.glass.recessed.clone();
            if focused {
                let a = self.palette.accent;
                let accent_rim = Color::premul(a.r, a.g, a.b, 200);
                let accent_soft = Color::premul(a.r, a.g, a.b, 92);
                let accent_glow = Color::premul(a.r, a.g, a.b, 42);
                spec.rim_a = Color::lerp(spec.rim_a, accent_rim, 1.0);
                spec.rim_b = Color::lerp(spec.rim_b, accent_soft, 0.85);
                spec.inner_glow = Color::lerp(spec.inner_glow, accent_glow, 0.75);
                spec.bevel += 0.45;
            } else if it.hovered {
                spec = spec.hovered(0.35);
            }
            self.glass(rect, 8.0, &spec);
        }

        // 4) 绘制内容（裁剪到内容区域）
        let rt = self.canvas.rt;
        unsafe {
            let clip = content.d2d();
            rt.PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        if let Some(l) = layout.as_ref() {
            let origin_x = content.x;
            let origin_y = content.y - offset;
            let text_color = self.palette.text;
            if !editor.composing_active() && editor.has_selection() {
                let (a, b) = editor.selection_range();
                let ac = self.palette.accent;
                let sel_color = Color::premul(ac.r, ac.g, ac.b, 92);
                for (rx, ry, rw, rh) in selection_rects(l, a, b) {
                    self.fill_rounded(Rect::new(origin_x + rx, origin_y + ry, rw, rh), 2.0, sel_color);
                }
            }
            if editor.is_empty() && !editor.composing_active() && !opts.placeholder.is_empty() {
                if let Some(fmt) = self.text_format(opts.font_size, weight, TextAlign::Leading, false) {
                    let muted = self.palette.text_muted;
                    let ph_color = Color::premul(muted.r, muted.g, muted.b, 170);
                    let placeholder = craftools_core::i18n::translate(opts.placeholder);
                    self.draw_text(&placeholder, Rect::new(origin_x, origin_y, content.w, content.h), &fmt, ph_color);
                }
            }
            self.draw_layout(l, origin_x, origin_y, text_color);
            let (_, display_caret, comp_range) = editor.display_units();
            if let Some((cs, ce)) = comp_range {
                // 组合串下划线
                for (rx, ry, rw, rh) in selection_rects(l, cs, ce) {
                    let y = origin_y + ry + rh - 1.0;
                    self.line(origin_x + rx, y, origin_x + rx + rw, y, text_color, 1.0);
                }
            }
            if focused {
                if let Some((cx, cy, ch, _)) = caret_point_at(l, display_caret) {
                    let caret_color = self.palette.accent;
                    self.fill_rect(Rect::new(origin_x + cx, origin_y + cy, 1.5, ch), caret_color);
                    self.state.ime_caret = Some((origin_x + cx, origin_y + cy + ch));
                }
            }
        }
        unsafe {
            rt.PopAxisAlignedClip();
        }
        if it.hovered {
            self.state.cursor = crate::input::CursorKind::IBeam;
        }
        let changed = editor.revision != before_rev;
        Response {
            rect,
            hovered: it.hovered,
            pressed: it.active,
            clicked: it.clicked,
            double_clicked: it.double_clicked,
            changed,
            focused,
            enabled: true,
        }
    }
}

/// 读出系统剪贴板的 Unicode 文本；失败或非文本格式返回 None。
pub fn clipboard_get_text() -> Option<String> {
    unsafe {
        OpenClipboard(HWND(std::ptr::null_mut())).ok()?;
        let result = (|| {
            IsClipboardFormatAvailable(CF_UNICODETEXT).ok()?;
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let hg = HGLOBAL(handle.0);
            let ptr = GlobalLock(hg) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let size = GlobalSize(hg);
            let max_units = size / 2;
            let mut len = 0usize;
            while len < max_units && *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(hg);
            Some(s)
        })();
        let _ = CloseClipboard();
        result
    }
}

/// 写入系统剪贴板；成功后内存归系统所有，不再释放。
pub fn clipboard_set_text(text: &str) -> bool {
    unsafe {
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = units.len() * 2;
        let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            return false;
        };
        let ptr = GlobalLock(hglobal) as *mut u16;
        if ptr.is_null() {
            let _ = windows::Win32::Foundation::GlobalFree(hglobal);
            return false;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
        let _ = GlobalUnlock(hglobal);
        if OpenClipboard(HWND(std::ptr::null_mut())).is_err() {
            let _ = windows::Win32::Foundation::GlobalFree(hglobal);
            return false;
        }
        let mut owned = true;
        let ok = if EmptyClipboard().is_ok() {
            match SetClipboardData(CF_UNICODETEXT, HANDLE(hglobal.0)) {
                Ok(_) => {
                    owned = false;
                    true
                }
                Err(_) => false,
            }
        } else {
            false
        };
        let _ = CloseClipboard();
        if owned {
            let _ = windows::Win32::Foundation::GlobalFree(hglobal);
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_characters_and_backspace_edit_text_and_undo_redo_restore_states() {
        let mut e = TextEditor::new();
        assert!(e.handle_char('a' as u16, true));
        assert!(e.handle_char('b' as u16, true));
        assert_eq!(e.text(), "ab");
        e.backspace();
        assert_eq!(e.text(), "a");
        assert!(e.undo());
        assert_eq!(e.text(), "ab");
        assert!(e.undo());
        assert_eq!(e.text(), "a");
        assert!(e.undo());
        assert_eq!(e.text(), "");
        assert!(!e.can_undo());
        assert!(e.redo());
        assert_eq!(e.text(), "a");
        assert!(e.redo());
        assert_eq!(e.text(), "ab");
        assert!(e.redo());
        assert_eq!(e.text(), "a", "重做重放退格后的最终状态");
        assert!(!e.can_redo());
    }

    #[test]
    fn select_word_at_picks_ascii_digits_cjk_and_punctuation_clusters() {
        let mut e = TextEditor::with_text("hello world 你好！");
        e.select_word_at(1);
        assert_eq!(e.selected_text().as_deref(), Some("hello"));
        e.select_word_at(8);
        assert_eq!(e.selected_text().as_deref(), Some("world"));
        e.select_word_at(12);
        assert_eq!(e.selected_text().as_deref(), Some("你好"));
        e.select_word_at(14);
        assert_eq!(e.selected_text().as_deref(), Some("！"), "全角标点自成孤立簇");
        e.select_word_at(0);
        assert_eq!(e.selected_text().as_deref(), Some("hello"));

        let mut empty = TextEditor::new();
        empty.select_word_at(0);
        assert!(!empty.has_selection());
    }

    #[test]
    fn enter_inserts_newline_only_in_multiline_mode_and_tab_expands_to_spaces() {
        let mut multi = TextEditor::new();
        assert!(multi.handle_char(b'\r' as u16, true));
        assert_eq!(multi.text(), "\n");
        assert!(multi.handle_char(b'\t' as u16, true));
        assert_eq!(multi.text(), "\n    ");

        let mut single = TextEditor::new();
        single.handle_char(b'\r' as u16, false);
        single.handle_char(b'\n' as u16, false);
        single.handle_char(b'\t' as u16, false);
        assert_eq!(single.text(), "");
    }

    #[test]
    fn surrogate_pairs_are_never_split_by_arrow_or_backspace() {
        let mut e = TextEditor::with_text("a😀b");
        // "a"=1 + emoji 2 units + "b"=1 => len 4, caret 4
        assert_eq!(e.caret(), 4);
        e.backspace();
        assert_eq!(e.text(), "a😀");
        e.backspace();
        assert_eq!(e.text(), "a");
        e.insert_str("😀");
        assert_eq!(e.caret(), 3);
        e.move_left(false, false);
        assert_eq!(e.caret(), 1, "左移应跳过整个代理对");
        e.move_right(false, false);
        assert_eq!(e.caret(), 3);
        e.set_selection(0, 2);
        assert_eq!(e.caret(), 1, "选区端点不应落在代理对中间");
    }

    #[test]
    fn ctrl_word_navigation_moves_across_words_and_spaces() {
        let mut e = TextEditor::with_text("hello world 你好");
        e.move_left(false, true);
        assert_eq!(e.caret(), 12);
        e.move_left(false, true);
        assert_eq!(e.caret(), 6);
        e.move_left(false, true);
        assert_eq!(e.caret(), 0);
        e.move_right(false, true);
        assert_eq!(e.caret(), 5);
        e.move_right(false, true);
        assert_eq!(e.caret(), 11);
    }

    #[test]
    fn shift_arrows_select_text_and_backspace_deletes_selection() {
        let mut e = TextEditor::with_text("abcdef");
        e.move_left(true, false);
        e.move_left(true, false);
        assert_eq!(e.selection_range(), (4, 6));
        assert_eq!(e.selected_text().as_deref(), Some("ef"));
        e.backspace();
        assert_eq!(e.text(), "abcd");
        assert_eq!(e.caret(), 4);
        assert!(!e.has_selection());
    }

    #[test]
    fn ime_composition_is_inserted_into_display_text_and_commit_replaces_selection() {
        let mut e = TextEditor::with_text("abXYZ");
        e.set_selection(2, 5);
        e.set_composition("ni", 2);
        assert!(e.composing_active());
        let (units, caret, range) = e.display_units();
        assert_eq!(String::from_utf16_lossy(&units), "abni");
        assert_eq!(caret, 4);
        assert_eq!(range, Some((2, 4)));
        assert_eq!(e.text(), "abXYZ", "组合串未提交前不进入正文");
        e.commit_composition("你");
        assert_eq!(e.text(), "ab你");
        assert!(!e.composing_active());
        assert!(e.undo());
        assert_eq!(e.text(), "abXYZ", "提交组合串算一步可撤销编辑");
    }

    #[test]
    fn undo_then_new_edit_clears_redo_stack() {
        let mut e = TextEditor::new();
        e.insert_str("a");
        e.insert_str("b");
        e.undo();
        assert!(e.can_redo());
        e.insert_str("c");
        assert!(!e.can_redo());
        assert_eq!(e.text(), "ac");
    }

    #[test]
    #[ignore = "覆盖系统剪贴板：需要桌面会话，运行后不恢复原剪贴板内容"]
    fn paste_and_copy_touch_system_clipboard() {
        // 覆盖系统剪贴板，需在桌面会话中显式运行（cargo test -p craftools-ui -- --ignored）
        assert!(clipboard_set_text("craftools-clipboard-test"));
        assert_eq!(clipboard_get_text().as_deref(), Some("craftools-clipboard-test"));
        let mut e = TextEditor::with_text("hello");
        e.set_selection(0, 5);
        assert!(e.copy_selection());
        e.set_selection(5, 5);
        assert!(e.paste_clipboard());
        assert_eq!(e.text(), "hellohello");
    }
}
