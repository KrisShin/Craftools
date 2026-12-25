//! 轻量 Markdown 预览渲染：纯 Rust 单文件实现，不引入第三方解析库。
//!
//! 设计取舍：
//! - 预览只面向本地说明文档，覆盖最常用子集：标题、段落、强调 / 行内代码 / 删除线 / 链接、
//!   围栏代码块、引用、有序 / 无序 / 任务列表、分隔线与管道表格；未识别或残缺语法按普通文本
//!   原样显示，绝不吞内容、不执行 HTML。
//! - 不新增 `pulldown-cmark` 等依赖，避免为了预览功能扩大安装包与供应链面；解析与排版分离，
//!   解析结果可用纯单测覆盖，egui 只负责绘制。
//! - 渲染遵循当前液态玻璃调色板：正文用次要文字色、标题/加粗用主文字色增强层次，
//!   链接强调色加下划线并可点击打开，代码块等宽并可横向滚动。

use crate::glass;
use crate::theme::Palette;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Block {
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
pub(crate) enum TableAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ListItem {
    pub depth: usize,
    pub kind: ListKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ListKind {
    Bullet,
    Ordered(u64),
    Task(bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InlineRun {
    pub text: String,
    pub style: InlineStyle,
    pub link: Option<String>,
}

pub(crate) fn parse(source: &str) -> Vec<Block> {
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

pub(crate) fn parse_inline(text: &str) -> Vec<InlineRun> {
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
pub(crate) enum MarkdownAction {
    OpenUrl(String),
}

/// 绘制 Markdown 预览内容；`max_height` 为滚动区域可用高度。
pub(crate) fn show(
    ui: &mut egui::Ui,
    source: &str,
    p: &Palette,
    max_height: f32,
) -> Option<MarkdownAction> {
    let blocks = parse(source);
    let mut action: Option<MarkdownAction> = None;
    egui::ScrollArea::vertical()
        .id_salt("craftools_preview_markdown_scroll")
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource { drag: false, ..Default::default() })
        .max_height(max_height)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (idx, block) in blocks.iter().enumerate() {
                ui.push_id(idx, |ui| {
                    if let Some(a) = render_block(ui, block, p) {
                        if action.is_none() {
                            action = Some(a);
                        }
                    }
                });
            }
            ui.add_space(4.0);
        });
    action
}

fn render_block(ui: &mut egui::Ui, block: &Block, p: &Palette) -> Option<MarkdownAction> {
    let mut action = None;
    let wrap_width = ui.available_width();
    match block {
        Block::Heading { level, text } => {
            let size = match level {
                1 => 20.0,
                2 => 17.0,
                3 => 15.0,
                4 => 13.5,
                _ => 12.5,
            };
            if *level <= 2 {
                ui.add_space(if *level == 1 { 8.0 } else { 6.0 });
            } else {
                ui.add_space(4.0);
            }
            action = inline_text(ui, text, size, p.text, p, wrap_width, true);
            if *level <= 2 {
                let y = ui.cursor().min.y + 2.0;
                let rect = egui::Rect::from_min_size(
                    egui::pos2(ui.max_rect().min.x, y),
                    egui::vec2(ui.available_width(), 1.0),
                );
                ui.painter().rect_filled(
                    rect,
                    0.0,
                    glass::scale_alpha(p.text_muted, if *level == 1 { 0.30 } else { 0.20 }),
                );
                ui.add_space(5.0);
            } else {
                ui.add_space(3.0);
            }
        }
        Block::Paragraph(text) => {
            action = inline_text(ui, text, 12.5, p.text_secondary, p, wrap_width, false);
            ui.add_space(7.0);
        }
        Block::Code { lang, code } => {
            ui.add_space(2.0);
            egui::Frame::default()
                .fill(glass::premul(0, 0, 0, if p.bg.r() < 128 { 46 } else { 14 }))
                .stroke(egui::Stroke::new(1.0_f32, glass::scale_alpha(p.text_muted, 0.35)))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    if let Some(lang) = lang {
                        ui.label(
                            egui::RichText::new(lang.as_str())
                                .size(10.0)
                                .color(p.text_muted),
                        );
                        ui.add_space(3.0);
                    }
                    egui::ScrollArea::horizontal()
                        .id_salt("craftools_preview_md_code")
                        .auto_shrink([false, true])
                        .scroll_source(egui::scroll_area::ScrollSource { drag: false, ..Default::default() })
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(code.as_str())
                                        .monospace()
                                        .size(11.5)
                                        .color(p.text),
                                )
                                .extend(),
                            );
                        });
                });
            ui.add_space(8.0);
        }
        Block::Quote(inner) => {
            ui.add_space(2.0);
            ui.horizontal_top(|ui| {
                let (bar_rect, _) = ui.allocate_exact_size(egui::vec2(3.0, 8.0), egui::Sense::hover());
                ui.add_space(8.0);
                let mut inner_action = None;
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    for (i, b) in inner.iter().enumerate() {
                        ui.push_id(i, |ui| {
                            if let Some(a) = render_block(ui, b, p) {
                                if inner_action.is_none() {
                                    inner_action = Some(a);
                                }
                            }
                        });
                    }
                });
                // 竖线高度跟随引用块实际高度（用分配区域回填）。
                let height = ui.min_rect().height();
                let bar = egui::Rect::from_min_size(bar_rect.min, egui::vec2(3.0, height));
                ui.painter().rect_filled(
                    bar,
                    2.0,
                    glass::scale_alpha(p.accent, 0.75),
                );
                action = inner_action;
            });
            ui.add_space(4.0);
        }
        Block::List(items) => {
            ui.add_space(1.0);
            for item in items {
                let indent = (item.depth * 16) as f32;
                ui.horizontal_top(|ui| {
                    ui.add_space(indent + 4.0);
                    let marker_w = match item.kind {
                        ListKind::Ordered(n) => {
                            let s = format!("{n}.");
                            let w = 18.0 + (s.len() as f32 - 2.0).max(0.0) * 4.0;
                            ui.allocate_ui_with_layout(
                                egui::vec2(w, 16.0),
                                egui::Layout::left_to_right(egui::Align::TOP),
                                |ui| {
                                    ui.label(
                                        egui::RichText::new(s)
                                            .size(12.0)
                                            .color(p.text_muted),
                                    );
                                },
                            );
                            w
                        }
                        ListKind::Bullet => {
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                egui::pos2(rect.min.x + 5.0, rect.center().y),
                                2.2,
                                p.text_muted,
                            );
                            14.0
                        }
                        ListKind::Task(done) => {
                            let (rect, _) =
                                ui.allocate_exact_size(egui::vec2(18.0, 16.0), egui::Sense::hover());
                            let box_rect = egui::Rect::from_min_size(
                                egui::pos2(rect.min.x + 1.0, rect.center().y - 5.5),
                                egui::vec2(11.0, 11.0),
                            );
                            if done {
                                ui.painter().rect_filled(box_rect, 3.0, p.accent);
                                let c = box_rect.center();
                                ui.painter().line_segment(
                                    [egui::pos2(c.x - 3.0, c.y + 0.2), egui::pos2(c.x - 0.8, c.y + 2.5)],
                                    egui::Stroke::new(1.6_f32, p.bg),
                                );
                                ui.painter().line_segment(
                                    [egui::pos2(c.x - 0.8, c.y + 2.5), egui::pos2(c.x + 3.2, c.y - 2.2)],
                                    egui::Stroke::new(1.6_f32, p.bg),
                                );
                            } else {
                                ui.painter().rect_stroke(
                                    box_rect,
                                    3.0,
                                    egui::Stroke::new(1.2_f32, glass::scale_alpha(p.text_muted, 0.8)),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            18.0
                        }
                    };
                    let _ = marker_w;
                    let text_wrap = ui.available_width();
                    let a = inline_text(ui, &item.text, 12.5, p.text_secondary, p, text_wrap, false);
                    if action.is_none() {
                        action = a;
                    }
                });
                ui.add_space(3.5);
            }
            ui.add_space(4.0);
        }
        Block::Rule => {
            ui.add_space(6.0);
            let rect = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(ui.available_width(), 1.0),
            );
            ui.allocate_rect(rect, egui::Sense::hover());
            ui.painter().rect_filled(
                rect,
                0.0,
                glass::scale_alpha(p.text_muted, 0.30),
            );
            ui.add_space(8.0);
        }
        Block::Table {
            aligns,
            header,
            rows,
        } => {
            ui.add_space(2.0);
            egui::ScrollArea::horizontal()
                .id_salt("craftools_preview_md_table")
                .auto_shrink([false, true])
                .scroll_source(egui::scroll_area::ScrollSource { drag: false, ..Default::default() })
                .show(ui, |ui| {
                    egui::Grid::new("craftools_preview_md_grid")
                        .striped(true)
                        .spacing([16.0, 6.0])
                        .min_col_width(56.0)
                        .show(ui, |ui| {
                            for (col, cell) in header.iter().enumerate() {
                                let align = aligns.get(col).copied().unwrap_or(TableAlign::Left);
                                cell_ui(ui, cell, 12.5, p.text, p, align, true);
                            }
                            ui.end_row();
                            for row in rows {
                                for (col, cell) in row.iter().enumerate() {
                                    let align = aligns.get(col).copied().unwrap_or(TableAlign::Left);
                                    cell_ui(ui, cell, 12.0, p.text_secondary, p, align, false);
                                }
                                ui.end_row();
                            }
                        });
                });
            ui.add_space(8.0);
        }
    }
    action
}

fn cell_ui(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    color: egui::Color32,
    p: &Palette,
    align: TableAlign,
    header: bool,
) {
    let layout = match align {
        TableAlign::Left => egui::Layout::left_to_right(egui::Align::Center),
        TableAlign::Center => egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        TableAlign::Right => egui::Layout::right_to_left(egui::Align::Center),
    };
    ui.allocate_ui_with_layout(egui::vec2(120.0, 18.0), layout, |ui| {
        let _ = header;
        // 表格单元格不换行点击链接，避免改变列宽；仍按行内样式绘制。
        let runs = parse_inline(text);
        let mut job = egui::text::LayoutJob::default();
        for run in &runs {
            job.append(&run.text, 0.0, run_format(&run.style, size, color, p));
        }
        ui.add(egui::Label::new(job).selectable(false));
    });
}

fn run_format(style: &InlineStyle, size: f32, base_color: egui::Color32, p: &Palette) -> egui::TextFormat {
    let mut fmt = egui::TextFormat {
        font_id: egui::FontId::new(size, egui::FontFamily::Proportional),
        color: base_color,
        ..Default::default()
    };
    if style.bold {
        fmt.color = p.text;
        fmt.extra_letter_spacing = 0.15;
    }
    if style.italic {
        fmt.italics = true;
    }
    if style.strike {
        fmt.strikethrough = egui::Stroke::new(1.0_f32, glass::scale_alpha(p.text_muted, 0.9));
    }
    if style.link {
        fmt.color = p.accent;
        fmt.underline = egui::Stroke::new(1.0_f32, glass::scale_alpha(p.accent, 0.85));
    }
    if style.code {
        fmt.font_id = egui::FontId::new((size - 0.5).max(10.0), egui::FontFamily::Monospace);
        fmt.background = glass::premul(255, 255, 255, if p.bg.r() < 128 { 20 } else { 120 });
        fmt.color = p.text;
        fmt.expand_bg = 1.0;
    }
    fmt
}

/// 绘制一段带行内样式的文本；返回被点击的链接 URL。
fn inline_text(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    base_color: egui::Color32,
    p: &Palette,
    wrap_width: f32,
    force_bold: bool,
) -> Option<MarkdownAction> {
    let runs = parse_inline(text);
    if runs.is_empty() {
        return None;
    }
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = wrap_width.max(32.0);
    let mut links: Vec<(usize, usize, String)> = Vec::new();
    let mut char_pos = 0usize;
    for run in &runs {
        let mut style = run.style;
        if force_bold {
            style.bold = true;
        }
        let mut fmt = run_format(&style, size, base_color, p);
        if force_bold && !style.link {
            fmt.color = p.text;
        }
        let chars = run.text.chars().count();
        if let Some(url) = &run.link {
            links.push((char_pos, char_pos + chars, url.clone()));
            fmt.color = p.accent;
            fmt.underline = egui::Stroke::new(1.0_f32, glass::scale_alpha(p.accent, 0.85));
        }
        job.append(&run.text, 0.0, fmt);
        char_pos += chars;
    }
    let galley = ui.fonts(|f| f.layout_job(job));
    let desired = galley.size();
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let painter = ui.painter();
    painter.galley(rect.min, galley.clone(), base_color);
    if links.is_empty() {
        return None;
    }
    let link_at = |pos: egui::Pos2| -> Option<usize> {
        let rel = pos - rect.min;
        let c = galley.cursor_from_pos(rel);
        links
            .iter()
            .position(|(start, end, _)| c.index >= *start && c.index < *end)
    };
    if let Some(pointer) = ui.ctx().pointer_hover_pos() {
        if rect.contains(pointer) && link_at(pointer).is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
    if resp.clicked() {
        if let Some(pointer) = resp.interact_pointer_pos() {
            if let Some(idx) = link_at(pointer) {
                return Some(MarkdownAction::OpenUrl(links[idx].2.clone()));
            }
        }
    }
    None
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
            readme.len() as u64 <= crate::preview::MAX_TEXT_BYTES,
            "README.md ({} bytes) must fit within the text preview limit",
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
    fn markdown_preview_renders_in_headless_egui() {
        let source = "# 标题\n\n段落 **粗体** 与 [链接](https://example.com)\n\n> 引用\n\n- 项目一\n- [x] 已完成\n\n| A | B |\n| - | -: |\n| 1 | 2 |\n\n```\ncode\n```\n\n---\n";
        let ctx = egui::Context::default();
        let p = Palette::dark();
        let mut action = None;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                action = show(ui, source, &p, 500.0);
            });
        });
        assert!(action.is_none());
    }
}
