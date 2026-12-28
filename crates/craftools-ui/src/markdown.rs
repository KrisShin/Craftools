//! 轻量 Markdown 预览解析与原生 D2D 渲染：纯 Rust 解析，不引入第三方解析库。
//!
//! 设计取舍：
//! - 预览只面向本地说明文档，覆盖最常用子集：标题、段落、强调 / 行内代码 / 删除线 / 链接、
//!   围栏代码块、引用、有序 / 无序 / 任务列表、分隔线与管道表格；未识别或残缺语法按普通文本
//!   原样显示，绝不吞内容、不执行 HTML。
//! - 解析与排版分离：解析结果可用纯单测覆盖；原生窗口用 DirectWrite 测量换行并按行内样式
//!   逐段绘制（粗体/斜体/行内代码/删除线/链接下划线），链接命中区域参与点击检测。
//! - 渲染遵循当前液态玻璃调色板：正文用次要文字色、标题/加粗用主文字色增强层次，
//!   链接强调色加下划线并可点击打开，代码块等宽；长行与表格自动换行，不再横向滚动。

use windows::core::w;
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_LINE_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};

use crate::color::Color;
use crate::draw;
use crate::input::CursorKind;
use crate::palette::Palette;
use crate::ui::{Rect, TextAlign, Ui, WidgetId};

/// 用给定不透明度重建颜色（`scale_alpha` 只调预乘亮度，不会降低不透明色的 alpha）。
fn with_opacity(c: Color, factor: f32) -> Color {
    let (r, g, b) = c.straight_rgb();
    Color::from_rgba_unmultiplied(r, g, b, (factor.clamp(0.0, 1.0) * 255.0).round() as u8)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(String),
    Code {
        lang: Option<String>,
        code: String,
    },
    List(Vec<ListItem>),
    Quote(Vec<Block>),
    Rule,
    Table {
        aligns: Vec<TableAlign>,
        header: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ListItem {
    pub depth: usize,
    pub kind: ListKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListKind {
    Bullet,
    Ordered(u64),
    Task(bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InlineRun {
    pub text: String,
    pub style: InlineStyle,
    pub link: Option<String>,
}

pub fn parse(source: &str) -> Vec<Block> {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    parse_blocks(&lines)
}

fn parse_blocks(lines: &[&str]) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some((fence_char, fence_len, lang)) = fence_start(line) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if is_fence_close(lines[i], fence_char, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(Block::Code {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }
        if let Some((level, text)) = heading(line) {
            blocks.push(Block::Heading { level, text });
            i += 1;
            continue;
        }
        if is_rule(line) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }
        if line.trim_start().starts_with('>') {
            let mut inner_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    inner_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::Quote(parse_blocks(&inner_lines)));
            continue;
        }
        if let Some(aligns) = table_start(lines, i) {
            let header = split_table_row(lines[i]);
            let cols = header.len();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() && lines[i].contains('|') {
                let mut cells = split_table_row(lines[i]);
                cells.resize(cols, String::new());
                rows.push(cells);
                i += 1;
            }
            blocks.push(Block::Table {
                aligns,
                header,
                rows,
            });
            continue;
        }
        if parse_list_item(line).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                if lines[i].trim().is_empty() {
                    break;
                }
                if let Some((indent, kind, text)) = parse_list_item(lines[i]) {
                    items.push(ListItem {
                        depth: (indent / 2).min(4),
                        kind,
                        text,
                    });
                    i += 1;
                } else if leading_width(lines[i]) >= 2 {
                    if let Some(last) = items.last_mut() {
                        last.text.push(' ');
                        last.text.push_str(lines[i].trim());
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            blocks.push(Block::List(items));
            continue;
        }

        // 普通段落：连续行合并，行尾两个空格或反斜杠表示硬换行。
        let mut text = String::new();
        while i < lines.len() {
            let current = lines[i];
            if current.trim().is_empty() {
                break;
            }
            if !text.is_empty() && starts_block(lines, i) {
                break;
            }
            let trimmed_end = current.trim_end();
            let hard_break = current.ends_with("  ") || trimmed_end.ends_with('\\');
            let piece = if trimmed_end.ends_with('\\') {
                trimmed_end.trim_end_matches('\\').trim_end()
            } else {
                current.trim()
            };
            if !text.is_empty() && !text.ends_with('\n') {
                text.push(' ');
            }
            text.push_str(piece);
            if hard_break {
                text.push('\n');
            }
            i += 1;
        }
        if !text.trim().is_empty() {
            blocks.push(Block::Paragraph(text.trim_end().to_string()));
        }
    }
    blocks
}

fn starts_block(lines: &[&str], i: usize) -> bool {
    let line = lines[i];
    fence_start(line).is_some()
        || heading(line).is_some()
        || is_rule(line)
        || line.trim_start().starts_with('>')
        || parse_list_item(line).is_some()
        || table_start(lines, i).is_some()
}

fn leading_width(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn heading(line: &str) -> Option<(u8, String)> {
    let t = line.trim_start();
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &t[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let mut text = rest.trim();
    let without_closing = text.trim_end_matches('#');
    if without_closing.len() != text.len()
        && (without_closing.is_empty() || without_closing.ends_with(' '))
    {
        text = without_closing.trim_end();
    }
    Some((hashes as u8, text.to_string()))
}

fn is_rule(line: &str) -> bool {
    let html = line.trim().to_ascii_lowercase();
    if html == "<hr>" || html == "<hr/>" || html == "<hr />" {
        return true;
    }
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let Some(first) = compact.chars().next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && compact.chars().all(|c| c == first)
}

fn fence_start(line: &str) -> Option<(char, usize, Option<String>)> {
    let t = line.trim_start();
    let ch = t.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let n = t.chars().take_while(|c| *c == ch).count();
    if n < 3 {
        return None;
    }
    let info = t[n..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    let lang = info
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    Some((ch, n, lang))
}

fn is_fence_close(line: &str, ch: char, min_len: usize) -> bool {
    let t = line.trim_start();
    let n = t.chars().take_while(|c| *c == ch).count();
    n >= min_len && t[n..].trim().is_empty()
}

fn parse_list_item(line: &str) -> Option<(usize, ListKind, String)> {
    let indent = leading_width(line);
    let t = line.trim_start_matches([' ', '\t']);
    if t.len() >= 2 {
        let first = t.as_bytes()[0];
        if matches!(first, b'-' | b'*' | b'+') && t.as_bytes()[1] == b' ' {
            let rest = t[2..].trim_start();
            if let Some(task) = task_marker(rest) {
                return Some((indent, ListKind::Task(task.0), task.1.to_string()));
            }
            return Some((indent, ListKind::Bullet, rest.to_string()));
        }
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 && digits <= 9 {
        let after = &t[digits..];
        if after.starts_with('.') || after.starts_with(')') {
            let after_num = &after[1..];
            if after_num.is_empty() || after_num.starts_with(' ') || after_num.starts_with('\t') {
                let number = t[..digits].parse::<u64>().unwrap_or(1);
                return Some((indent, ListKind::Ordered(number), after_num.trim().to_string()));
            }
        }
    }
    None
}

fn task_marker(rest: &str) -> Option<(bool, &str)> {
    let lower = rest.get(..3)?;
    let bytes = lower.as_bytes();
    if bytes[0] == b'[' && bytes[2] == b']' {
        let marker = match bytes[1] {
            b' ' => Some(false),
            b'x' | b'X' => Some(true),
            _ => None,
        };
        if let Some(done) = marker {
            if rest.len() > 3
                && (rest.as_bytes()[3] == b' ' || rest.as_bytes()[3] == b'\t')
            {
                return Some((done, rest[4..].trim_start()));
            }
        }
    }
    None
}

fn table_start(lines: &[&str], i: usize) -> Option<Vec<TableAlign>> {
    if i + 1 >= lines.len() || !lines[i].contains('|') {
        return None;
    }
    let header_cells = split_table_row(lines[i]);
    let sep_cells = split_table_row(lines[i + 1]);
    if header_cells.is_empty() || header_cells.len() != sep_cells.len() {
        return None;
    }
    let mut aligns = Vec::with_capacity(sep_cells.len());
    for cell in sep_cells {
        let t = cell.trim();
        if t.is_empty() || !t.chars().all(|c| matches!(c, ':' | '-' | ' ')) {
            return None;
        }
        let core = t.trim_matches(|c| c == ':' || c == ' ');
        if core.len() < 3 || !core.chars().all(|c| c == '-') {
            return None;
        }
        let left = t.starts_with(':');
        let right = t.ends_with(':');
        aligns.push(match (left, right) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::Right,
            _ => TableAlign::Left,
        });
    }
    Some(aligns)
}

fn split_table_row(line: &str) -> Vec<String> {
    let mut t = line.trim();
    if let Some(rest) = t.strip_prefix('|') {
        t = rest;
    }
    if let Some(rest) = t.strip_suffix('|') {
        t = rest;
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if c == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

pub fn parse_inline(text: &str) -> Vec<InlineRun> {
    let mut out = Vec::new();
    parse_inline_into(text, InlineStyle::default(), None, &mut out);
    out
}

enum HtmlInline {
    Break,
    Image(String),
    Ignored,
}

/// 离线预览不执行或渲染 HTML，只识别常见排版标签：图片显示替代文字，换行转为换行，
/// `<details>`/`<summary>`/`<p>`/`<div>`/`<span>` 等无样式容器标签直接忽略，避免把源码当正文展示。
fn html_inline(inner: &str) -> Option<HtmlInline> {
    let trimmed = inner.trim();
    let tag = trimmed.trim_end_matches('/').trim();
    let lower = tag.to_ascii_lowercase();
    let name_end = lower
        .find(|c: char| c.is_whitespace())
        .unwrap_or(lower.len());
    let name = &lower[..name_end];
    match name {
        "img" => Some(HtmlInline::Image(
            html_attr(trimmed, "alt").unwrap_or_default().trim().to_string(),
        )),
        "br" => Some(HtmlInline::Break),
        "hr" => Some(HtmlInline::Break),
        "details" | "/details" | "summary" | "/summary" | "p" | "/p" | "div" | "/div"
        | "span" | "/span" | "center" | "/center" => Some(HtmlInline::Ignored),
        _ => None,
    }
}

fn html_attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
        {
            i += 1;
        }
        let key = &tag[start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let value_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let value = &tag[value_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                if key.eq_ignore_ascii_case(name) {
                    return Some(value.to_string());
                }
            } else {
                let value_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if key.eq_ignore_ascii_case(name) {
                    return Some(tag[value_start..i].to_string());
                }
            }
        } else if key.eq_ignore_ascii_case(name) {
            return Some(String::new());
        }
    }
    None
}

fn parse_inline_into(
    s: &str,
    style: InlineStyle,
    link: Option<&str>,
    out: &mut Vec<InlineRun>,
) {
    let mut plain = String::new();
    let mut i = 0usize;
    while i < s.len() {
        let rest = &s[i..];
        let ch = rest.chars().next().unwrap_or('\0');
        if ch == '\\' {
            let mut it = rest.chars();
            it.next();
            if let Some(next) = it.next() {
                if next.is_ascii_punctuation() {
                    plain.push(next);
                    i += 1 + next.len_utf8();
                    continue;
                }
            }
            plain.push('\\');
            i += 1;
            continue;
        }
        if ch == '`' {
            let ticks = rest.chars().take_while(|c| *c == '`').count();
            let delim = "`".repeat(ticks);
            let after = &rest[ticks..];
            if let Some(end_rel) = after.find(&delim) {
                flush_plain(&mut plain, style, link, out);
                let mut content = after[..end_rel].replace('\n', " ");
                if content.len() >= 2
                    && content.starts_with(' ')
                    && content.ends_with(' ')
                    && !content.trim().is_empty()
                {
                    content = content[1..content.len() - 1].to_string();
                }
                let mut st = style;
                st.code = true;
                push_run(out, content, st, link);
                i += ticks + end_rel + ticks;
                continue;
            }
        }
        if ch == '!' && rest.starts_with("![") {
            if let Some((label, url, consumed)) = parse_link(rest) {
                flush_plain(&mut plain, style, link, out);
                let mut st = style;
                st.italic = true;
                let label = if label.trim().is_empty() {
                    "图片".to_string()
                } else {
                    format!("[图片] {}", label)
                };
                let _ = url;
                push_run(out, label, st, link);
                i += consumed;
                continue;
            }
        }
        if ch == '[' {
            if let Some((label, url, consumed)) = parse_link(rest) {
                flush_plain(&mut plain, style, link, out);
                let mut st = style;
                st.link = url.is_some();
                parse_inline_into(&label, st, url.as_deref(), out);
                i += consumed;
                continue;
            }
        }
        if ch == '<' {
            if let Some(close) = rest.find('>') {
                let inner = &rest[1..close];
                if inner.starts_with("http://") || inner.starts_with("https://") {
                    flush_plain(&mut plain, style, link, out);
                    let mut st = style;
                    st.link = true;
                    push_run(out, inner.to_string(), st, Some(inner));
                    i += close + 1;
                    continue;
                }
                if inner.contains('@') && !inner.contains(' ') && !inner.contains('<') {
                    flush_plain(&mut plain, style, link, out);
                    let mut st = style;
                    st.link = true;
                    let url = format!("mailto:{inner}");
                    push_run(out, inner.to_string(), st, Some(&url));
                    i += close + 1;
                    continue;
                }
                if let Some(html) = html_inline(inner) {
                    match html {
                        HtmlInline::Break => plain.push('\n'),
                        HtmlInline::Image(alt) => {
                            flush_plain(&mut plain, style, link, out);
                            let mut st = style;
                            st.italic = true;
                            let label = if alt.is_empty() {
                                "[图片]".to_string()
                            } else {
                                format!("[图片] {alt}")
                            };
                            push_run(out, label, st, link);
                        }
                        HtmlInline::Ignored => {}
                    }
                    i += close + 1;
                    continue;
                }
            }
        }
        if rest.starts_with("**") || rest.starts_with("__") {
            let delim = &rest[..2];
            if let Some(end_rel) = rest[2..].find(delim) {
                let inner = &rest[2..2 + end_rel];
                if !inner.trim().is_empty() {
                    flush_plain(&mut plain, style, link, out);
                    let mut st = style;
                    st.bold = true;
                    parse_inline_into(inner, st, link, out);
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }
        if let Some(struck) = rest.strip_prefix("~~") {
            if let Some(end_rel) = struck.find("~~") {
                let inner = &struck[..end_rel];
                if !inner.trim().is_empty() {
                    flush_plain(&mut plain, style, link, out);
                    let mut st = style;
                    st.strike = true;
                    parse_inline_into(inner, st, link, out);
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }
        if ch == '*' {
            if let Some(end_rel) = find_emphasis_close(&rest[1..], '*') {
                let inner = &rest[1..1 + end_rel];
                if !inner.trim().is_empty() {
                    flush_plain(&mut plain, style, link, out);
                    let mut st = style;
                    st.italic = true;
                    parse_inline_into(inner, st, link, out);
                    i += 1 + end_rel + 1;
                    continue;
                }
            }
        }
        if ch == '_' {
            let prev_alnum = s[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric());
            let next = rest[1..].chars().next();
            let next_not_space = next.is_some_and(|c| !c.is_whitespace());
            if !prev_alnum && next_not_space {
                if let Some(end_rel) = find_emphasis_close(&rest[1..], '_') {
                    let inner = &rest[1..1 + end_rel];
                    if !inner.trim().is_empty() {
                        flush_plain(&mut plain, style, link, out);
                        let mut st = style;
                        st.italic = true;
                        parse_inline_into(inner, st, link, out);
                        i += 1 + end_rel + 1;
                        continue;
                    }
                }
            }
        }
        plain.push(ch);
        i += ch.len_utf8();
    }
    flush_plain(&mut plain, style, link, out);
}

fn find_emphasis_close(s: &str, delim: char) -> Option<usize> {
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == delim {
            if idx == 0 {
                continue;
            }
            let next_is_delim = s[idx + ch.len_utf8()..].starts_with(delim);
            let prev_is_delim = s[..idx].ends_with(delim);
            if next_is_delim || prev_is_delim {
                continue;
            }
            if delim == '_' {
                let next_alnum = s[idx + 1..].chars().next().is_some_and(|c| c.is_alphanumeric());
                if next_alnum {
                    continue;
                }
            }
            return Some(idx);
        }
    }
    None
}

fn parse_link(s: &str) -> Option<(String, Option<String>, usize)> {
    let start = if s.starts_with("![") {
        2
    } else if s.starts_with('[') {
        1
    } else {
        return None;
    };
    let mut depth = 0usize;
    let mut label_end = None;
    for (idx, ch) in s[start..].char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    label_end = Some(start + idx);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let label_end = label_end?;
    if !s[label_end + 1..].starts_with('(') {
        return None;
    }
    let content_start = label_end + 2;
    let mut paren = 0usize;
    let mut close = None;
    for (idx, ch) in s[content_start..].char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => {
                if paren == 0 {
                    close = Some(content_start + idx);
                    break;
                }
                paren -= 1;
            }
            _ => {}
        }
    }
    let close = close?;
    let label = s[start..label_end].to_string();
    let target = s[content_start..close].trim();
    let raw_url = target.split_whitespace().next().unwrap_or("");
    let url = raw_url.trim_matches(|c| c == '<' || c == '>').to_string();
    let url = if url.is_empty() { None } else { Some(url) };
    Some((label, url, close + 1))
}

fn flush_plain(
    plain: &mut String,
    style: InlineStyle,
    link: Option<&str>,
    out: &mut Vec<InlineRun>,
) {
    if plain.is_empty() {
        return;
    }
    let text = std::mem::take(plain);
    push_run(out, text, style, link);
}

fn push_run(out: &mut Vec<InlineRun>, text: String, style: InlineStyle, link: Option<&str>) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut() {
        if last.style == style && last.link.as_deref() == link {
            last.text.push_str(&text);
            return;
        }
    }
    out.push(InlineRun {
        text,
        style,
        link: link.map(str::to_string),
    });
}

/// 渲染后的可交互动作：点击链接时回传给预览窗口以用系统默认方式打开。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownAction {
    OpenUrl(String),
}

fn make_fmt(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    italic: bool,
    mono: bool,
    wrap: bool,
) -> Option<IDWriteTextFormat> {
    let family = if mono { w!("Consolas") } else { w!("Microsoft YaHei UI") };
    let style = if italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL };
    let fmt = unsafe {
        dwrite.CreateTextFormat(
            family,
            None::<&windows::Win32::Graphics::DirectWrite::IDWriteFontCollection>,
            weight,
            style,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-cn"),
        )
    }
    .ok()?;
    let _ = unsafe { fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING) };
    let _ = unsafe { fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR) };
    let _ = unsafe { fmt.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP }) };
    Some(fmt)
}

fn layout_metrics(layout: &IDWriteTextLayout) -> (f32, f32) {
    let mut m = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_ok() {
        (m.widthIncludingTrailingWhitespace, m.height)
    } else {
        (0.0, 0.0)
    }
}

fn line_metrics(layout: &IDWriteTextLayout) -> Vec<DWRITE_LINE_METRICS> {
    let mut count = 0u32;
    // 查询行数时 DWrite 返回 E_NOT_SUFFICIENT_BUFFER 并写入所需行数，不能按错误提前返回。
    let _ = unsafe { layout.GetLineMetrics(None, &mut count) };
    if count == 0 {
        return Vec::new();
    }
    let mut lines = vec![DWRITE_LINE_METRICS::default(); count as usize];
    let mut actual = 0u32;
    let _ = unsafe { layout.GetLineMetrics(Some(&mut lines), &mut actual) };
    lines.truncate(actual.min(count) as usize);
    lines
}

/// 单个行内样式片段在行内的绘制布局（坐标相对块左上角）。
pub struct InlineSegment {
    pub layout: IDWriteTextLayout,
    pub style: InlineStyle,
    pub color: Color,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub link: Option<String>,
}

/// 一段行内文本的换行与样式排版结果。
pub struct InlineLayout {
    pub width: f32,
    pub height: f32,
    pub segments: Vec<InlineSegment>,
}

impl InlineLayout {
    pub fn empty() -> Self {
        Self { width: 0.0, height: 0.0, segments: Vec::new() }
    }
}

struct SpanRun {
    start: usize,
    end: usize,
    style: InlineStyle,
    link: Option<String>,
}

/// 按 DirectWrite 实际换行结果排版行内文本：主布局负责换行与行高，片段按各自样式与颜色绘制。
pub fn layout_inline(
    ui: &Ui,
    text: &str,
    size: f32,
    base_color: Color,
    p: &Palette,
    wrap_width: f32,
    force_bold: bool,
) -> InlineLayout {
    let parsed = parse_inline(text);
    if parsed.is_empty() {
        return InlineLayout::empty();
    }
    let dwrite = &ui.canvas.device.dwrite;
    let width = wrap_width.max(32.0);
    let Some(base_fmt) = make_fmt(dwrite, size, DWRITE_FONT_WEIGHT_NORMAL, false, false, true) else {
        return InlineLayout::empty();
    };
    let mut full = String::new();
    let mut runs: Vec<SpanRun> = Vec::new();
    let mut utf16_len = 0usize;
    for run in &parsed {
        let len = run.text.encode_utf16().count();
        if len == 0 {
            continue;
        }
        full.push_str(&run.text);
        runs.push(SpanRun {
            start: utf16_len,
            end: utf16_len + len,
            style: run.style,
            link: run.link.clone(),
        });
        utf16_len += len;
    }
    if runs.is_empty() {
        return InlineLayout::empty();
    }
    let units: Vec<u16> = full.encode_utf16().collect();
    let Ok(main_layout) = (unsafe { dwrite.CreateTextLayout(&units, &base_fmt, width, 100_000.0) }) else {
        return InlineLayout::empty();
    };
    for r in &runs {
        let range = DWRITE_TEXT_RANGE { startPosition: r.start as u32, length: (r.end - r.start) as u32 };
        let bold = r.style.bold || force_bold;
        if bold {
            let _ = unsafe { main_layout.SetFontWeight(DWRITE_FONT_WEIGHT_BOLD, range) };
        }
        if r.style.italic {
            let _ = unsafe { main_layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range) };
        }
        if r.style.code {
            let _ = unsafe { main_layout.SetFontFamilyName(w!("Consolas"), range) };
            let _ = unsafe { main_layout.SetFontSize((size - 0.5).max(10.0), range) };
        }
        if r.style.link || r.link.is_some() {
            let _ = unsafe { main_layout.SetUnderline(windows::Win32::Foundation::BOOL(1), range) };
        }
        if r.style.strike {
            let _ = unsafe { main_layout.SetStrikethrough(windows::Win32::Foundation::BOOL(1), range) };
        }
    }
    let lines = line_metrics(&main_layout);
    let mut segments = Vec::new();
    let mut utf16_pos = 0usize;
    let mut top = 0.0f32;
    for line in &lines {
        let vis_len = line.length.saturating_sub(line.newlineLength) as usize;
        let line_start = utf16_pos;
        let line_end = (utf16_pos + vis_len).min(utf16_len);
        let mut x = 0.0f32;
        if line_end > line_start {
            for r in &runs {
                if r.end <= line_start || r.start >= line_end {
                    continue;
                }
                let s = r.start.max(line_start);
                let e = r.end.min(line_end);
                if s >= e {
                    continue;
                }
                let seg_units = &units[s..e];
                let bold = r.style.bold || force_bold;
                let weight = if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
                let seg_size = if r.style.code { (size - 0.5).max(10.0) } else { size };
                let Some(fmt) = make_fmt(dwrite, seg_size, weight, r.style.italic, r.style.code, false) else {
                    continue;
                };
                let Ok(seg_layout) = (unsafe { dwrite.CreateTextLayout(seg_units, &fmt, 1_000_000.0, 1000.0) }) else {
                    continue;
                };
                let range = DWRITE_TEXT_RANGE { startPosition: 0, length: seg_units.len() as u32 };
                if r.style.link || r.link.is_some() {
                    let _ = unsafe { seg_layout.SetUnderline(windows::Win32::Foundation::BOOL(1), range) };
                }
                if r.style.strike {
                    let _ = unsafe { seg_layout.SetStrikethrough(windows::Win32::Foundation::BOOL(1), range) };
                }
                let (seg_w, _) = layout_metrics(&seg_layout);
                let color = if r.link.is_some() || r.style.link {
                    p.accent
                } else if r.style.code || bold {
                    p.text
                } else {
                    base_color
                };
                segments.push(InlineSegment {
                    layout: seg_layout,
                    style: r.style,
                    color,
                    x,
                    y: top,
                    w: seg_w,
                    h: line.height,
                    link: r.link.clone(),
                });
                x += seg_w;
            }
        }
        utf16_pos += line.length as usize;
        top += line.height;
    }
    let height = if lines.is_empty() {
        layout_metrics(&main_layout).1
    } else {
        top
    };
    InlineLayout { width, height, segments }
}


/// 布局后的一个绘制项（坐标相对 Markdown 内容左上角）。
pub enum PlanItem {
    Inline { x: f32, y: f32, layout: InlineLayout },
    Rule { x: f32, y: f32, w: f32, color: Color },
    CodeBox {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        lang: Option<String>,
        lang_h: f32,
        text: IDWriteTextLayout,
        text_y: f32,
    },
    QuoteBar { x: f32, y: f32, h: f32 },
    Marker { x: f32, y: f32, kind: ListKind, box_w: f32 },
    TableRow {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        striped: bool,
        cells: Vec<(f32, f32, InlineLayout)>,
    },
}

/// 完整 Markdown 排版计划；窗口可缓存并在滚动/重绘时复用。
pub struct MarkdownPlan {
    pub items: Vec<PlanItem>,
    pub width: f32,
    pub height: f32,
}

fn code_layout(dwrite: &IDWriteFactory, code: &str, width: f32) -> Option<IDWriteTextLayout> {
    let fmt = make_fmt(dwrite, 11.5, DWRITE_FONT_WEIGHT_NORMAL, false, true, true)?;
    let units: Vec<u16> = code.encode_utf16().collect();
    let units = if units.is_empty() { vec![b' ' as u16] } else { units };
    unsafe { dwrite.CreateTextLayout(&units, &fmt, width.max(8.0), 100_000.0) }.ok()
}

fn build_blocks(
    ui: &Ui,
    blocks: &[Block],
    p: &Palette,
    x0: f32,
    width: f32,
    y: &mut f32,
    items: &mut Vec<PlanItem>,
) {
    for block in blocks {
        match block {
            Block::Heading { level, text } => {
                let size = match level {
                    1 => 20.0,
                    2 => 17.0,
                    3 => 15.0,
                    4 => 13.5,
                    _ => 12.5,
                };
                *y += if *level <= 2 { if *level == 1 { 8.0 } else { 6.0 } } else { 4.0 };
                let layout = layout_inline(ui, text, size, p.text, p, width, true);
                let h = layout.height;
                items.push(PlanItem::Inline { x: x0, y: *y, layout });
                *y += h;
                if *level <= 2 {
                    *y += 2.0;
                    items.push(PlanItem::Rule {
                        x: x0,
                        y: *y,
                        w: width,
                        color: with_opacity(p.text_muted, if *level == 1 { 0.30 } else { 0.20 }),
                    });
                    *y += 1.0 + 5.0;
                } else {
                    *y += 3.0;
                }
            }
            Block::Paragraph(text) => {
                let layout = layout_inline(ui, text, 12.5, p.text_secondary, p, width, false);
                let h = layout.height;
                if h > 0.0 {
                    items.push(PlanItem::Inline { x: x0, y: *y, layout });
                    *y += h;
                }
                *y += 7.0;
            }
            Block::Code { lang, code } => {
                *y += 2.0;
                let pad = 10.0f32;
                let inner_w = (width - pad * 2.0).max(40.0);
                let text_layout = code_layout(&ui.canvas.device.dwrite, code, inner_w);
                let text_h = text_layout.as_ref().map(|l| layout_metrics(l).1).unwrap_or(16.0).max(16.0);
                let lang_h = if lang.is_some() { 14.0 } else { 0.0 };
                let box_h = 8.0 + lang_h + text_h + 8.0;
                let Some(text) = text_layout else {
                    *y += box_h + 8.0;
                    continue;
                };
                items.push(PlanItem::CodeBox {
                    x: x0,
                    y: *y,
                    w: width,
                    h: box_h,
                    lang: lang.clone(),
                    lang_h,
                    text,
                    text_y: 8.0 + lang_h,
                });
                *y += box_h + 8.0;
            }
            Block::Quote(inner) => {
                *y += 2.0;
                let bar_idx = items.len();
                items.push(PlanItem::QuoteBar { x: x0, y: *y, h: 0.0 });
                let inner_x = x0 + 11.0;
                let inner_w = (width - 11.0).max(40.0);
                let inner_top = *y;
                build_blocks(ui, inner, p, inner_x, inner_w, y, items);
                if let PlanItem::QuoteBar { h, .. } = &mut items[bar_idx] {
                    *h = (*y - inner_top).max(8.0);
                }
                *y += 4.0;
            }
            Block::List(list_items) => {
                *y += 1.0;
                for item in list_items {
                    let indent = item.depth as f32 * 16.0 + 4.0;
                    let x = x0 + indent;
                    let (kind, marker_w) = match item.kind {
                        ListKind::Ordered(n) => {
                            let s = format!("{n}.");
                            (ListKind::Ordered(n), 18.0 + (s.len() as f32 - 2.0).max(0.0) * 4.0)
                        }
                        ListKind::Bullet => (ListKind::Bullet, 14.0),
                        ListKind::Task(done) => (ListKind::Task(done), 18.0),
                    };
                    let row_top = *y;
                    items.push(PlanItem::Marker { x, y: row_top, kind, box_w: marker_w });
                    let text_x = x + marker_w;
                    let text_w = (x0 + width - text_x).max(40.0);
                    let layout = layout_inline(ui, &item.text, 12.5, p.text_secondary, p, text_w, false);
                    let h = layout.height.max(16.0);
                    items.push(PlanItem::Inline { x: text_x, y: row_top, layout });
                    *y += h + 3.5;
                }
                *y += 4.0;
            }
            Block::Rule => {
                *y += 6.0;
                items.push(PlanItem::Rule { x: x0, y: *y, w: width, color: with_opacity(p.text_muted, 0.30) });
                *y += 1.0 + 8.0;
            }
            Block::Table { aligns, header, rows } => {
                *y += 2.0;
                let cols = header.len().max(1);
                let cell_pad = 8.0f32;
                let gap = 12.0f32;
                let mut natural = vec![56.0f32; cols];
                let mut measure_row = |row: &[String], header_row: bool| {
                    for (i, cell) in row.iter().enumerate().take(cols) {
                        let plain: String = parse_inline(cell).into_iter().map(|r| r.text).collect();
                        let w = ui.measure_raw(
                            &plain,
                            if header_row { 12.5 } else { 12.0 },
                            DWRITE_FONT_WEIGHT_NORMAL,
                        );
                        natural[i] = natural[i].max(w + cell_pad * 2.0);
                    }
                };
                measure_row(header, true);
                for row in rows {
                    measure_row(row, false);
                }
                let total_gap = gap * (cols.saturating_sub(1)) as f32;
                let avail = (width - total_gap).max(40.0 * cols as f32);
                let natural_sum: f32 = natural.iter().sum();
                let col_w: Vec<f32> = if natural_sum <= avail {
                    natural.clone()
                } else {
                    let scale = avail / natural_sum;
                    natural.iter().map(|w| (w * scale).max(40.0)).collect()
                };
                let row_total_w: f32 = col_w.iter().sum::<f32>() + total_gap;
                let mut col_x = Vec::with_capacity(cols);
                let mut cx = x0;
                for w in &col_w {
                    col_x.push(cx);
                    cx += *w + gap;
                }
                let build_row = |cells: &[String], header_row: bool, striped: bool, items: &mut Vec<PlanItem>, y: &mut f32| {
                    let mut laid = Vec::with_capacity(cols);
                    let mut row_h = 18.0f32;
                    for col in 0..cols {
                        let text = cells.get(col).map(String::as_str).unwrap_or("");
                        let wrap_w = (col_w[col] - cell_pad * 2.0).max(24.0);
                        let color = if header_row { p.text } else { p.text_secondary };
                        let layout = layout_inline(
                            ui,
                            text,
                            if header_row { 12.5 } else { 12.0 },
                            color,
                            p,
                            wrap_w,
                            false,
                        );
                        row_h = row_h.max(layout.height);
                        // 单元格内边距：绘制时在 col_x + cell_pad 处开始。
                        laid.push((col_x[col] + cell_pad, wrap_w + cell_pad, layout));
                    }
                    let h = row_h + 6.0;
                    items.push(PlanItem::TableRow {
                        x: x0,
                        y: *y,
                        w: row_total_w,
                        h,
                        striped,
                        cells: laid,
                    });
                    *y += h;
                };
                build_row(header, true, false, items, y);
                for (idx, row) in rows.iter().enumerate() {
                    let mut padded = row.clone();
                    padded.resize(cols, String::new());
                    build_row(&padded, false, idx % 2 == 1, items, y);
                }
                let _ = aligns;
                *y += 8.0;
            }
        }
    }
}

/// 对解析后的 Markdown 块做一次排版（供预览窗口缓存）；坐标从 (0,0) 开始。
pub fn layout_markdown(ui: &Ui, blocks: &[Block], p: &Palette, width: f32) -> MarkdownPlan {
    let mut items = Vec::new();
    let mut y = 0.0f32;
    build_blocks(ui, blocks, p, 0.0, width.max(64.0), &mut y, &mut items);
    y += 4.0;
    MarkdownPlan { items, width, height: y }
}

fn draw_inline_layout(
    ui: &mut Ui,
    layout: &InlineLayout,
    ox: f32,
    oy: f32,
    p: &Palette,
    link_seq: &mut u32,
    action: &mut Option<MarkdownAction>,
) {
    // 先画行内代码底色，再画文字，避免底色覆盖相邻片段的字形。
    for seg in &layout.segments {
        if seg.style.code {
            let bg = if p.is_dark() {
                Color::white_a(20)
            } else {
                Color::white_a(120)
            };
            let r = Rect::new(ox + seg.x - 1.5, oy + seg.y + 1.0, seg.w + 3.0, (seg.h - 2.0).max(4.0));
            ui.fill_rounded(r, 3.0, bg);
        }
    }
    for seg in &layout.segments {
        let x = ox + seg.x;
        let y = oy + seg.y;
        unsafe { draw::draw_layout(ui.canvas.rt, &seg.layout, x, y, seg.color) };
        if let Some(url) = &seg.link {
            let rect = Rect::new(x, y, seg.w.max(4.0), seg.h.max(12.0));
            let id = WidgetId::new(&format!("md_link_{}", *link_seq));
            *link_seq = link_seq.wrapping_add(1);
            let resp = ui.interact(id, rect, true);
            if resp.hovered {
                ui.state.cursor = CursorKind::Hand;
            }
            if resp.clicked && action.is_none() {
                *action = Some(MarkdownAction::OpenUrl(url.clone()));
            }
        }
    }
}

/// 绘制排版计划；返回被点击的链接动作。
pub fn draw_markdown(ui: &mut Ui, plan: &MarkdownPlan, ox: f32, oy: f32, p: &Palette) -> Option<MarkdownAction> {
    let mut action: Option<MarkdownAction> = None;
    let mut link_seq = 0u32;
    for item in &plan.items {
        match item {
            PlanItem::Inline { x, y, layout } => {
                draw_inline_layout(ui, layout, ox + *x, oy + *y, p, &mut link_seq, &mut action);
            }
            PlanItem::Rule { x, y, w, color } => {
                let r = Rect::new(ox + *x, oy + *y, *w, 1.0);
                ui.fill_rect(r, *color);
            }
            PlanItem::CodeBox { x, y, w, h, lang, lang_h, text, text_y } => {
                let box_rect = Rect::new(ox + *x, oy + *y, *w, *h);
                let fill = if p.is_dark() { Color::black_a(46) } else { Color::black_a(14) };
                let stroke = with_opacity(p.text_muted, 0.35);
                ui.fill_rounded(box_rect, 8.0, fill);
                ui.stroke_rounded(box_rect, 8.0, stroke, 1.0);
                if let Some(lang_text) = lang {
                    let lr = Rect::new(ox + *x + 10.0, oy + *y + 8.0, (*w - 20.0).max(10.0), 13.0);
                    ui.text(lang_text, lr, 10.0, DWRITE_FONT_WEIGHT_NORMAL, p.text_muted, TextAlign::Leading);
                }
                let _ = lang_h;
                unsafe { draw::draw_layout(ui.canvas.rt, text, ox + *x + 10.0, oy + *y + *text_y, p.text) };
            }
            PlanItem::QuoteBar { x, y, h } => {
                let r = Rect::new(ox + *x, oy + *y, 3.0, *h);
                ui.fill_rounded(r, 2.0, with_opacity(p.accent, 0.75));
            }
            PlanItem::Marker { x, y, kind, box_w } => {
                let mx = ox + *x;
                let my = oy + *y;
                match kind {
                    ListKind::Bullet => {
                        ui.ellipse_fill(mx + 5.0, my + 8.0, 2.2, 2.2, p.text_muted);
                    }
                    ListKind::Ordered(n) => {
                        let label = format!("{n}.");
                        ui.text(
                            &label,
                            Rect::new(mx, my + 1.0, *box_w, 16.0),
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            p.text_muted,
                            TextAlign::Leading,
                        );
                    }
                    ListKind::Task(done) => {
                        let box_rect = Rect::new(mx + 1.0, my + 2.5, 11.0, 11.0);
                        if *done {
                            ui.fill_rounded(box_rect, 3.0, p.accent);
                            let c = box_rect.center();
                            ui.line(c.0 - 3.0, c.1 + 0.2, c.0 - 0.8, c.1 + 2.5, p.bg, 1.6);
                            ui.line(c.0 - 0.8, c.1 + 2.5, c.0 + 3.2, c.1 - 2.2, p.bg, 1.6);
                        } else {
                            ui.stroke_rounded(box_rect, 3.0, with_opacity(p.text_muted, 0.8), 1.2);
                        }
                    }
                }
            }
            PlanItem::TableRow { x, y, w, h, striped, cells } => {
                if *striped {
                    let r = Rect::new(ox + *x, oy + *y, *w, *h);
                    ui.fill_rounded(r, 4.0, with_opacity(p.text_muted, 0.07));
                }
                for (cx, _cell_w, layout) in cells {
                    draw_inline_layout(ui, layout, ox + *cx, oy + *y + 3.0, p, &mut link_seq, &mut action);
                }
            }
        }
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_and_paragraphs_parse_into_separate_blocks() {
        let blocks = parse("# 标题一\n\n正文第一行\n第二行\n\n## 二级 ##\n");
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 1,
                    text: "标题一".to_string()
                },
                Block::Paragraph("正文第一行 第二行".to_string()),
                Block::Heading {
                    level: 2,
                    text: "二级".to_string()
                },
            ]
        );
    }

    #[test]
    fn fenced_code_preserves_raw_content_without_parsing_inner_markdown() {
        let blocks = parse("```rust\nlet a = **b**;\n// # not heading\n```\n");
        assert_eq!(
            blocks,
            vec![Block::Code {
                lang: Some("rust".to_string()),
                code: "let a = **b**;\n// # not heading".to_string()
            }]
        );
    }

    #[test]
    fn inline_emphasis_code_strike_and_links_produce_styled_runs() {
        let runs = parse_inline("普通 **粗体** *斜体* `code` ~~删除~~ [链接](https://example.com)");
        let texts: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["普通 ", "粗体", " ", "斜体", " ", "code", " ", "删除", " ", "链接"]
        );
        assert!(runs[1].style.bold);
        assert!(runs[3].style.italic);
        assert!(runs[5].style.code);
        assert!(runs[7].style.strike);
        assert!(runs[9].style.link);
        assert_eq!(runs[9].link.as_deref(), Some("https://example.com"));
    }

    #[test]
    fn escaped_markdown_characters_render_literally() {
        let runs = parse_inline(r"\*不是斜体\* \[不是链接\]");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "*不是斜体* [不是链接]");
        assert!(!runs[0].style.italic);
        assert!(!runs[0].style.link);
    }

    #[test]
    fn pipe_tables_parse_alignment_and_escaped_pipes() {
        let blocks = parse("| 名称 | 数量 | 备注 |\n| :--- | ---: | :---: |\n| A\\|B | 12 | 中间 |\n");
        assert_eq!(
            blocks,
            vec![Block::Table {
                aligns: vec![TableAlign::Left, TableAlign::Right, TableAlign::Center],
                header: vec!["名称".to_string(), "数量".to_string(), "备注".to_string()],
                rows: vec![vec!["A|B".to_string(), "12".to_string(), "中间".to_string()]],
            }]
        );
    }

    #[test]
    fn nested_task_and_ordered_list_items_keep_indent_level() {
        let blocks = parse("- [x] 完成\n  - 子项\n1. 第一\n2. 第二\n");
        let Some(Block::List(items)) = blocks.first() else {
            panic!("expected list block");
        };
        assert_eq!(
            items,
            &vec![
                ListItem {
                    depth: 0,
                    kind: ListKind::Task(true),
                    text: "完成".to_string()
                },
                ListItem {
                    depth: 1,
                    kind: ListKind::Bullet,
                    text: "子项".to_string()
                },
                ListItem {
                    depth: 0,
                    kind: ListKind::Ordered(1),
                    text: "第一".to_string()
                },
                ListItem {
                    depth: 0,
                    kind: ListKind::Ordered(2),
                    text: "第二".to_string()
                },
            ]
        );
    }

    #[test]
    fn quote_blocks_and_horizontal_rules_parse() {
        let blocks = parse("> 引用一\n> **引用二**\n\n---\n");
        assert_eq!(
            blocks,
            vec![
                Block::Quote(vec![Block::Paragraph("引用一 **引用二**".to_string())]),
                Block::Rule,
            ]
        );
    }

    #[test]
    fn image_alt_text_is_rendered_without_external_fetch() {
        let runs = parse_inline("前 ![示意图](https://example.com/a.png) 后");
        let all: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(all, "前 [图片] 示意图 后");
        assert!(runs.iter().all(|r| r.link.is_none()));
        assert!(runs.iter().any(|r| r.style.italic && r.text == "[图片] 示意图"));
    }

    #[test]
    fn autolinks_become_clickable_urls() {
        let runs = parse_inline("访问 <https://example.com/docs> 或 <a@b.com>");
        let links: Vec<&str> = runs.iter().filter_map(|r| r.link.as_deref()).collect();
        assert_eq!(links, vec!["https://example.com/docs", "mailto:a@b.com"]);
    }

    #[test]
    fn html_image_shows_alt_text_and_html_containers_do_not_leak_as_source() {
        let runs = parse_inline(
            "<img src=\"a.png\" alt=\"Craftools 图标\" width=\"88\" align=\"right\" /><br><details><summary>标题</summary>正文</details>",
        );
        let all: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert!(all.contains("[图片] Craftools 图标"), "got {all:?}");
        assert!(all.contains('\n'), "br should produce a line break: {all:?}");
        assert!(all.contains("标题") && all.contains("正文"));
        assert!(!all.contains("<img") && !all.contains("<details") && !all.contains("<summary"));
    }

    #[test]
    fn html_hr_and_container_only_lines_are_not_rendered_as_raw_paragraphs() {
        let blocks = parse("段落一\n\n<hr>\n\n<details>\n<summary>摘要</summary>\n</details>\n");
        assert!(blocks.contains(&Block::Rule));
        let rendered: String = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Paragraph(text) => Some(text.as_str()),
                _ => None,
            })
            .flat_map(parse_inline)
            .map(|r| r.text)
            .collect();
        assert!(rendered.contains("摘要"), "rendered: {rendered:?}");
        assert!(
            !rendered.contains("<hr>")
                && !rendered.contains("<details>")
                && !rendered.contains("<summary>"),
            "raw html leaked: {rendered:?}"
        );
    }

    #[test]
    fn repository_readme_fits_preview_limit_and_parses_rich_blocks() {
        let readme = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../README.md"
        ))
        .expect("read repository README.md");
        assert!(
            readme.len() as u64 <= 256 * 1024,
            "README.md ({} bytes) must fit within the 256 KB text preview limit",
            readme.len()
        );
        let blocks = parse(&readme);
        assert!(blocks
            .iter()
            .any(|b| matches!(b, Block::Heading { level: 1, text } if text == "Craftools")));
        assert!(blocks.iter().any(|b| matches!(b, Block::Code { .. })));
        assert!(blocks.iter().any(|b| matches!(b, Block::Table { .. })));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, Block::List(items) if items.len() > 5)));
        let image_line = readme
            .lines()
            .find(|line| line.contains("<img"))
            .expect("README image line");
        let rendered: String = parse_inline(image_line).into_iter().map(|r| r.text).collect();
        assert!(rendered.contains("[图片] Craftools"), "rendered: {rendered:?}");
        assert!(!rendered.contains("<img"), "raw img tag leaked: {rendered:?}");
    }
    #[test]
    fn clicking_markdown_link_emits_open_url_action() {
        use crate::gfx::GfxDevice;
        use crate::icon::IconCache;
        use crate::input::{FrameInput, InputEvent, Modifiers, PointerButton};
        use crate::ui::{Ui, UiState};

        let gfx = GfxDevice::new().expect("D3D11/D2D device");
        let palette = Palette::for_mode(crate::ThemeMode::Dark).with_liquid(true);
        let blocks = parse("访问 [链接](https://example.com/docs)");
        let mut icons = IconCache::new();
        let mut state = UiState::new();
        let empty = FrameInput::default();
        let mut origin = (0.0f32, 0.0f32);
        let _ = gfx
            .render_offscreen(400.0, 120.0, 1.0, Color::TRANSPARENT, |canvas| {
                let mut ui = Ui::new(canvas, &palette, &mut icons, &empty, &mut state);
                let plan = layout_markdown(&ui, &blocks, &palette, 360.0);
                for item in &plan.items {
                    if let PlanItem::Inline { x, y, layout } = item {
                        if let Some(seg) = layout.segments.iter().find(|s| s.link.is_some()) {
                            origin = (
                                16.0 + x + seg.x + seg.w * 0.5,
                                16.0 + y + seg.y + seg.h * 0.5,
                            );
                        }
                    }
                }
                ui.end_frame();
            })
            .expect("offscreen layout");
        assert!(origin.0 > 16.0, "link hit rect should be laid out");
        let down = FrameInput {
            events: vec![InputEvent::PointerDown {
                button: PointerButton::Left,
                x: origin.0,
                y: origin.1,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some(origin),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        };
        let up = FrameInput {
            events: vec![InputEvent::PointerUp {
                button: PointerButton::Left,
                x: origin.0,
                y: origin.1,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some(origin),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        };
        let mut action = None;
        for input in [&down, &up] {
            let mut frame_action = None;
            let _ = gfx
                .render_offscreen(400.0, 120.0, 1.0, Color::TRANSPARENT, |canvas| {
                    let mut ui = Ui::new(canvas, &palette, &mut icons, input, &mut state);
                    let plan = layout_markdown(&ui, &blocks, &palette, 360.0);
                    frame_action = draw_markdown(&mut ui, &plan, 16.0, 16.0, &palette);
                    ui.end_frame();
                })
                .expect("offscreen click");
            if frame_action.is_some() {
                action = frame_action;
            }
        }
        assert!(
            matches!(action, Some(MarkdownAction::OpenUrl(ref url)) if url == "https://example.com/docs"),
            "clicking link should report its URL, got {action:?}"
        );
    }

}
