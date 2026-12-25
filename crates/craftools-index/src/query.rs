//! 查询解析（docs/INDEX_FORMAT.md §4）、匹配与排序键。

use crate::delta::DeltaEntry;
use crate::format::{Chunk, META_IS_DIR};
use crate::smart::{self, Scratch};
use memchr::{memchr, memchr2};
use std::cmp::Ordering;
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// 语法树
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum SizeCond {
    Gt(u64),
    Ge(u64),
    Lt(u64),
    Le(u64),
    Eq(u64),
    /// 闭区间 [lo, hi]
    Between(u64, u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct DateCond {
    /// Unix 秒，[start, end)
    pub start: i64,
    pub end: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Clause {
    /// 文件名字面量子串（needle 为 ASCII 小写字节；引号短语保持字面量）
    NameSubstr(Vec<u8>),
    /// 文件名智能词项（字面量 → 拼音 → 模糊，needle 为 ASCII 小写字节）
    NameSmart(Vec<u8>),
    /// 文件名通配符（`*`/`?`，ASCII 折叠）
    NameWildcard(Vec<u8>),
    /// 完整路径子串（needle 为小写、`/` 已归一为 `\`）
    PathSubstr(Vec<u8>),
    /// 完整路径通配符
    PathWildcard(Vec<u8>),
    /// 扩展名列表（小写、不带点）
    Ext(Vec<Vec<u8>>),
    Size(SizeCond),
    Date(DateCond),
    DirOnly,
    FileOnly,
}

#[derive(Clone, Debug)]
pub struct Term {
    pub clause: Clause,
    pub negated: bool,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub terms: Vec<Term>,
}

/// 顶层为 OR，组内为 AND。
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub groups: Vec<Group>,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
    pub fn need_cold(&self) -> bool {
        self.groups
            .iter()
            .any(|g| g.terms.iter().any(|t| matches!(t.clause, Clause::Size(_) | Clause::Date(_))))
    }
    /// 是否存在可能触发模糊匹配的智能词项（用于跳过第二阶段扫描）。
    pub fn may_fuzzy(&self) -> bool {
        self.groups.iter().any(|g| {
            g.terms
                .iter()
                .any(|t| matches!(&t.clause, Clause::NameSmart(n) if smart::may_fuzzy(n)))
        })
    }
}

fn clause_cost(c: &Clause) -> u8 {
    match c {
        Clause::DirOnly | Clause::FileOnly => 0,
        Clause::NameSubstr(_) | Clause::NameSmart(_) | Clause::NameWildcard(_) => 1,
        Clause::Ext(_) => 2,
        Clause::PathSubstr(_) | Clause::PathWildcard(_) => 3,
        Clause::Size(_) | Clause::Date(_) => 4,
    }
}

// ---------------------------------------------------------------------------
// 解析
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum RawTok {
    Word(String, bool),
    Or,
    Not,
}

fn tokenize(input: &str) -> Vec<RawTok> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted_any = false;
    let mut in_quote = false;
    for c in input.chars() {
        if in_quote {
            if c == '"' {
                in_quote = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '"' => {
                in_quote = true;
                quoted_any = true;
            }
            '|' => {
                if !cur.is_empty() || quoted_any {
                    out.push(RawTok::Word(std::mem::take(&mut cur), quoted_any));
                    quoted_any = false;
                }
                out.push(RawTok::Or);
            }
            '!' if cur.is_empty() && !quoted_any => {
                out.push(RawTok::Not);
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() || quoted_any {
                    out.push(RawTok::Word(std::mem::take(&mut cur), quoted_any));
                    quoted_any = false;
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() || quoted_any {
        out.push(RawTok::Word(cur, quoted_any));
    }
    out
}

fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    if s.len() >= p.len() && s.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()) {
        Some(&s[p.len()..])
    } else {
        None
    }
}

fn name_needle(s: &str) -> Vec<u8> {
    s.bytes().map(|b| b.to_ascii_lowercase()).collect()
}

fn path_needle(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| if c == '/' { '\\' } else { c }.to_ascii_lowercase())
        .collect::<String>()
        .into_bytes()
}

fn is_path_like(s: &str) -> bool {
    s.contains('\\') || s.contains('/')
}

fn is_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

fn term_clause(s: &str, allow_wildcard: bool) -> Clause {
    let wild = allow_wildcard && is_wildcard(s);
    if is_path_like(s) {
        if wild {
            Clause::PathWildcard(path_needle(s))
        } else {
            Clause::PathSubstr(path_needle(s))
        }
    } else if wild {
        Clause::NameWildcard(name_needle(s))
    } else if allow_wildcard {
        Clause::NameSmart(name_needle(s))
    } else {
        Clause::NameSubstr(name_needle(s))
    }
}

fn parse_word(word: &str) -> Vec<Clause> {
    if let Some(v) = strip_prefix_ci(word, "ext:") {
        let list: Vec<Vec<u8>> = v
            .split(',')
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .map(|e| e.into_bytes())
            .collect();
        if !list.is_empty() {
            return vec![Clause::Ext(list)];
        }
    }
    if let Some(v) = strip_prefix_ci(word, "size:") {
        if let Some(c) = parse_size_cond(v) {
            return vec![Clause::Size(c)];
        }
    }
    if let Some(v) = strip_prefix_ci(word, "dm:") {
        if let Some(c) = parse_date_cond(v) {
            return vec![Clause::Date(c)];
        }
    }
    if let Some(v) = strip_prefix_ci(word, "folder:") {
        let mut out = vec![Clause::DirOnly];
        if !v.trim().is_empty() {
            out.push(term_clause(v.trim(), true));
        }
        return out;
    }
    if let Some(v) = strip_prefix_ci(word, "file:") {
        let mut out = vec![Clause::FileOnly];
        if !v.trim().is_empty() {
            out.push(term_clause(v.trim(), true));
        }
        return out;
    }
    vec![term_clause(word, true)]
}

/// 解析查询串。空串/纯空白返回空查询（`is_empty()` 为 true）。
pub fn parse_query(input: &str) -> Query {
    let toks = tokenize(input);
    let mut raw_groups: Vec<Vec<Term>> = vec![Vec::new()];
    let mut neg = false;
    for t in toks {
        match t {
            RawTok::Not => {
                neg = !neg;
            }
            RawTok::Or => {
                neg = false;
                raw_groups.push(Vec::new());
            }
            RawTok::Word(text, quoted) => {
                if text.trim().is_empty() {
                    neg = false;
                    continue;
                }
                let clauses = if quoted {
                    // 引号内按字面短语处理：不解析过滤器、不启用通配符
                    vec![term_clause(&text, false)]
                } else {
                    parse_word(&text)
                };
                let g = raw_groups.last_mut().expect("at least one group");
                for c in clauses {
                    g.push(Term {
                        clause: c,
                        negated: neg,
                    });
                }
                neg = false;
            }
        }
    }
    let mut groups = Vec::new();
    for mut terms in raw_groups {
        if terms.is_empty() {
            continue;
        }
        terms.sort_by_key(|t| clause_cost(&t.clause));
        groups.push(Group { terms });
    }
    Query { groups }
}

// ---------------------------------------------------------------------------
// 大小过滤
// ---------------------------------------------------------------------------

fn parse_size_num(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let idx = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(idx);
    if num.is_empty() || num == "." {
        return None;
    }
    let v: f64 = num.parse().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    let mult: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let r = (v * mult).round();
    if r >= u64::MAX as f64 {
        Some(u64::MAX)
    } else {
        Some(r as u64)
    }
}

pub fn parse_size_cond(s: &str) -> Option<SizeCond> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pos) = s.find("..") {
        let (a, b) = (&s[..pos], &s[pos + 2..]);
        let lo = if a.trim().is_empty() {
            0
        } else {
            parse_size_num(a)?
        };
        let hi = if b.trim().is_empty() {
            u64::MAX
        } else {
            parse_size_num(b)?
        };
        if lo > hi {
            return None;
        }
        return Some(SizeCond::Between(lo, hi));
    }
    if let Some(r) = s.strip_prefix(">=") {
        return Some(SizeCond::Ge(parse_size_num(r)?));
    }
    if let Some(r) = s.strip_prefix("<=") {
        return Some(SizeCond::Le(parse_size_num(r)?));
    }
    if let Some(r) = s.strip_prefix('>') {
        return Some(SizeCond::Gt(parse_size_num(r)?));
    }
    if let Some(r) = s.strip_prefix('<') {
        return Some(SizeCond::Lt(parse_size_num(r)?));
    }
    if let Some(r) = s.strip_prefix('=') {
        return Some(SizeCond::Eq(parse_size_num(r)?));
    }
    Some(SizeCond::Eq(parse_size_num(s)?))
}

fn size_matches(c: &SizeCond, size: u64) -> bool {
    match c {
        SizeCond::Gt(v) => size > *v,
        SizeCond::Ge(v) => size >= *v,
        SizeCond::Lt(v) => size < *v,
        SizeCond::Le(v) => size <= *v,
        SizeCond::Eq(v) => size == *v,
        SizeCond::Between(lo, hi) => size >= *lo && size <= *hi,
    }
}

// ---------------------------------------------------------------------------
// 日期过滤（UTC）
// ---------------------------------------------------------------------------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn utc_ts(y: i64, m: i64, d: i64) -> i64 {
    days_from_civil(y, m, d) * 86400
}

/// 解析 `YYYY` / `YYYY-MM` / `YYYY-MM-DD` 为一个半开时间区间 `[start, end)`。
fn date_period(s: &str) -> Option<(i64, i64)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split('-').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let all_digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if !parts.iter().all(|p| all_digits(p)) {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    if !(1..=9999).contains(&y) {
        return None;
    }
    match parts.len() {
        1 => Some((utc_ts(y, 1, 1), utc_ts(y + 1, 1, 1))),
        2 => {
            let m: i64 = parts[1].parse().ok()?;
            if !(1..=12).contains(&m) {
                return None;
            }
            let start = utc_ts(y, m, 1);
            let end = if m == 12 {
                utc_ts(y + 1, 1, 1)
            } else {
                utc_ts(y, m + 1, 1)
            };
            Some((start, end))
        }
        _ => {
            let m: i64 = parts[1].parse().ok()?;
            let d: i64 = parts[2].parse().ok()?;
            if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
                return None;
            }
            let start = utc_ts(y, m, d);
            Some((start, start + 86400))
        }
    }
}

pub fn parse_date_cond(s: &str) -> Option<DateCond> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(pos) = s.find("..") {
        let (a, b) = (s[..pos].trim(), s[pos + 2..].trim());
        if a.is_empty() && b.is_empty() {
            return None;
        }
        let start = if a.is_empty() {
            0
        } else {
            date_period(a)?.0
        };
        let end = if b.is_empty() {
            i64::MAX
        } else {
            date_period(b)?.1
        };
        if start >= end {
            return None;
        }
        return Some(DateCond { start, end });
    }
    if let Some(r) = s.strip_prefix(">=") {
        let (start, _) = date_period(r)?;
        return Some(DateCond { start, end: i64::MAX });
    }
    if let Some(r) = s.strip_prefix("<=") {
        let (_, end) = date_period(r)?;
        return Some(DateCond { start: i64::MIN, end });
    }
    if let Some(r) = s.strip_prefix('>') {
        let (_, end) = date_period(r)?;
        return Some(DateCond { start: end, end: i64::MAX });
    }
    if let Some(r) = s.strip_prefix('<') {
        let (start, _) = date_period(r)?;
        return Some(DateCond { start: i64::MIN, end: start });
    }
    let r = s.strip_prefix('=').unwrap_or(s);
    let (start, end) = date_period(r)?;
    Some(DateCond { start, end })
}

fn date_matches(c: &DateCond, mtime: u32) -> bool {
    if mtime == 0 {
        return false;
    }
    let t = mtime as i64;
    t >= c.start && t < c.end
}

// ---------------------------------------------------------------------------
// 字节匹配工具
// ---------------------------------------------------------------------------

/// 不区分大小写（ASCII 折叠）子串查找；needle 必须已小写。用 memchr/memchr2 扫描首字节。
#[inline]
pub fn contains_ignore_ascii_case(hay: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    let h = hay.len();
    if n > h {
        return false;
    }
    let first = needle_lower[0];
    let alt = first.to_ascii_uppercase();
    let last = h - n;
    let mut pos = 0usize;
    while pos <= last {
        let found = if alt == first {
            memchr(first, &hay[pos..=last])
        } else {
            memchr2(first, alt, &hay[pos..=last])
        };
        match found {
            Some(k) => {
                let at = pos + k;
                if hay[at..at + n].eq_ignore_ascii_case(needle_lower) {
                    return true;
                }
                pos = at + 1;
            }
            None => return false,
        }
    }
    false
}

#[inline]
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// 通配符匹配（`*` 任意序列、`?` 单个 UTF-8 字符，ASCII 折叠）。pat 需已小写。
pub fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let mut p = 0usize;
    let mut t = 0usize;
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pat.len() && pat[p] == b'?' {
            p += 1;
            t += utf8_len(text[t]).min(text.len() - t);
        } else if p < pat.len() && pat[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if p < pat.len() && pat[p].eq_ignore_ascii_case(&text[t]) {
            p += 1;
            t += 1;
        } else if let Some((sp, st)) = star {
            let adv = utf8_len(text[st]).min(text.len() - st).max(1);
            t = st + adv;
            p = sp + 1;
            star = Some((sp, t));
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

fn ext_matches(name: &[u8], list: &[Vec<u8>]) -> bool {
    let pos = match name.iter().rposition(|&b| b == b'.') {
        Some(p) if p > 0 => p,
        _ => return false,
    };
    let ext = &name[pos + 1..];
    list.iter().any(|e| e.as_slice().eq_ignore_ascii_case(ext))
}

// ---------------------------------------------------------------------------
// 条目匹配
// ---------------------------------------------------------------------------

pub struct EntryRef<'a> {
    pub name: &'a [u8],
    pub is_dir: bool,
    pub size: u64,
    pub mtime: u32,
    pub chunk: Option<(&'a Chunk, usize)>,
    pub pre_path: Option<&'a str>,
    pub pre_path_key: Option<&'a str>,
}

pub struct EvalState<'a, 'b> {
    pub e: EntryRef<'a>,
    pub cache: &'b mut HashMap<u32, String>,
    path_buf: Option<(String, String)>,
}

impl<'a, 'b> EvalState<'a, 'b> {
    pub fn new(e: EntryRef<'a>, cache: &'b mut HashMap<u32, String>) -> Self {
        Self {
            e,
            cache,
            path_buf: None,
        }
    }

    fn path_lower(&mut self) -> &str {
        if self.path_buf.is_none() {
            let (disp, lower) = if let Some(p) = self.e.pre_path {
                (
                    p.to_string(),
                    self.e.pre_path_key.unwrap_or("").to_string(),
                )
            } else if let Some((chunk, idx)) = self.e.chunk {
                let p = chunk.path_of(idx, self.cache);
                let l = crate::util::str_key(&p);
                (p, l)
            } else {
                (String::new(), String::new())
            };
            self.path_buf = Some((disp, lower));
        }
        self.path_buf.as_ref().expect("path built").1.as_str()
    }

    fn eval_quality(
        &mut self,
        c: &Clause,
        allow_fuzzy: bool,
        scratch: &mut Scratch,
    ) -> Option<u8> {
        match c {
            Clause::NameSubstr(n) => smart::literal_quality(self.e.name, n),
            Clause::NameSmart(n) => smart::match_name_buf(self.e.name, n, allow_fuzzy, scratch),
            Clause::NameWildcard(p) => {
                if !glob_match(p, self.e.name) {
                    return None;
                }
                if !p.iter().any(|&b| b == b'*' || b == b'?')
                    && self.e.name.eq_ignore_ascii_case(p)
                {
                    Some(smart::Q_EXACT)
                } else {
                    Some(smart::Q_SUBSTR)
                }
            }
            Clause::Ext(list) => ext_matches(self.e.name, list).then_some(0),
            Clause::DirOnly => self.e.is_dir.then_some(0),
            Clause::FileOnly => (!self.e.is_dir).then_some(0),
            Clause::Size(cond) => size_matches(cond, self.e.size).then_some(0),
            Clause::Date(cond) => date_matches(cond, self.e.mtime).then_some(0),
            Clause::PathSubstr(n) => {
                let p = self.path_lower();
                contains_ignore_ascii_case(p.as_bytes(), n).then_some(0)
            }
            Clause::PathWildcard(p) => {
                let path = self.path_lower();
                glob_match(p, path.as_bytes()).then_some(0)
            }
        }
    }

    /// 命中返回匹配质量（越低越好：0 完全相等 / 1 前缀 / 2 子串 / 3 拼音前缀 /
    /// 4 拼音子串 / 5 模糊子序列 / 6 单字符容错），未命中返回 None。
    /// 多关键字组取各正向词项中最差质量，保证所有关键词都参与排序。
    pub fn matches(
        &mut self,
        q: &Query,
        allow_fuzzy: bool,
        scratch: &mut Scratch,
    ) -> Option<u8> {
        let mut best: Option<u8> = None;
        for g in &q.groups {
            let mut ok = true;
            let mut qual = 0u8;
            for t in &g.terms {
                let m = self.eval_quality(&t.clause, allow_fuzzy, scratch);
                if t.negated {
                    if m.is_some() {
                        ok = false;
                        break;
                    }
                } else {
                    let Some(qv) = m else {
                        ok = false;
                        break;
                    };
                    qual = qual.max(qv);
                }
            }
            if ok {
                best = Some(match best {
                    Some(b) => b.min(qual),
                    None => qual,
                });
                if best == Some(0) {
                    break;
                }
            }
        }
        best
    }
}

// ---------------------------------------------------------------------------
// 扫描与 Top-K 排序
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct Cand {
    pub quality: u8,
    pub chunk: u32,
    pub idx: u32,
}

/// 每个扫描分片/最终合并使用的有界 Top-K 堆（最大堆，堆顶为最差候选）。
pub struct TopK<'a> {
    chunks: &'a [std::sync::Arc<Chunk>],
    limit: usize,
    heap: Vec<Cand>,
    caches: Vec<HashMap<u32, String>>,
}

impl<'a> TopK<'a> {
    pub fn new(chunks: &'a [std::sync::Arc<Chunk>], limit: usize) -> Self {
        Self {
            chunks,
            limit,
            heap: Vec::with_capacity(limit.min(4096)),
            caches: Vec::new(),
        }
    }

    pub fn into_vec(self) -> Vec<Cand> {
        self.heap
    }

    pub fn len(&self) -> usize {
        self.heap.len()
    }

    fn ensure_cache(&mut self, ci: usize) {
        if self.caches.len() <= ci {
            self.caches.resize_with(ci + 1, HashMap::new);
        }
    }

    /// 排序键：质量 → 名称（不区分大小写）→ 路径。`Less` 表示更靠前。
    fn cmp(&mut self, a: &Cand, b: &Cand) -> Ordering {
        if a.quality != b.quality {
            return a.quality.cmp(&b.quality);
        }
        if a.chunk == b.chunk && a.idx == b.idx {
            return Ordering::Equal;
        }
        let ca = &self.chunks[a.chunk as usize];
        let cb = &self.chunks[b.chunk as usize];
        let na = ca.name_bytes(a.idx as usize, ca.meta(a.idx as usize));
        let nb = cb.name_bytes(b.idx as usize, cb.meta(b.idx as usize));
        let o = crate::util::cmp_ignore_ascii_case(na, nb);
        if o != Ordering::Equal {
            return o;
        }
        // 名称折叠后相同：以路径决胜
        let cai = a.chunk as usize;
        let cbi = b.chunk as usize;
        self.ensure_cache(cai);
        self.ensure_cache(cbi);
        let pa = self.chunks[cai].path_of(a.idx as usize, &mut self.caches[cai]);
        let pb = self.chunks[cbi].path_of(b.idx as usize, &mut self.caches[cbi]);
        crate::util::cmp_ignore_ascii_case(pa.as_bytes(), pb.as_bytes())
            .then_with(|| pa.cmp(&pb))
            .then_with(|| a.idx.cmp(&b.idx))
    }

    pub fn offer(&mut self, c: Cand) {
        if self.limit == 0 {
            return;
        }
        if self.heap.len() < self.limit {
            self.heap.push(c);
            self.sift_up(self.heap.len() - 1);
        } else {
            let root = self.heap[0];
            if self.cmp(&c, &root) == Ordering::Less {
                self.heap[0] = c;
                self.sift_down(0);
            }
        }
    }

    fn sift_up(&mut self, mut i: usize) {
        while i > 0 {
            let p = (i - 1) / 2;
            let a = self.heap[i];
            let b = self.heap[p];
            if self.cmp(&a, &b) == Ordering::Greater {
                self.heap.swap(i, p);
                i = p;
            } else {
                break;
            }
        }
    }

    fn sift_down(&mut self, mut i: usize) {
        let n = self.heap.len();
        loop {
            let l = 2 * i + 1;
            let r = l + 1;
            let mut worst = i;
            if l < n {
                let a = self.heap[l];
                let b = self.heap[worst];
                if self.cmp(&a, &b) == Ordering::Greater {
                    worst = l;
                }
            }
            if r < n {
                let a = self.heap[r];
                let b = self.heap[worst];
                if self.cmp(&a, &b) == Ordering::Greater {
                    worst = r;
                }
            }
            if worst == i {
                break;
            }
            self.heap.swap(i, worst);
            i = worst;
        }
    }
}

/// 扫描 chunk 的 [start, end) 区间，返回至多 `limit` 个最佳候选（未排序）。
/// `allow_fuzzy` 为 false 时只做字面量与拼音匹配；为 true 时启用模糊匹配，
/// 并只接受质量值 ≥ `min_quality` 的候选（第二阶段用于跳过已经命中的非模糊条目）。
#[allow(clippy::too_many_arguments)]
pub fn scan_range(
    chunk_idx: u32,
    chunk: &Chunk,
    start: usize,
    end: usize,
    q: &Query,
    delta: &crate::delta::Delta,
    _limit: usize,
    allow_fuzzy: bool,
    min_quality: u8,
    out: &mut TopK,
) {
    let mut cache: HashMap<u32, String> = HashMap::new();
    let mut scratch = Scratch::new();
    let need_cold = q.need_cold();
    let check_delta = delta.has_filter();
    let check_prefix = !delta.deleted_prefixes.is_empty();
    let uid = chunk.uid;
    for i in start..end {
        let meta = chunk.meta(i);
        let is_dir = meta & META_IS_DIR != 0;
        let name = chunk.name_bytes(i, meta);
        let (size, mtime) = if need_cold {
            (chunk.size(i), chunk.mtime(i))
        } else {
            (0, 0)
        };
        let e = EntryRef {
            name,
            is_dir,
            size,
            mtime,
            chunk: Some((chunk, i)),
            pre_path: None,
            pre_path_key: None,
        };
        let mut st = EvalState::new(e, &mut cache);
        if let Some(quality) = st.matches(q, allow_fuzzy, &mut scratch) {
            if quality < min_quality {
                continue;
            }
            if check_delta {
                if delta.is_ref_hidden(uid, i as u32) {
                    continue;
                }
                if check_prefix {
                    let p = chunk.path_of(i, &mut cache);
                    let key = crate::util::str_key(&p);
                    if delta.is_under_deleted_prefix(&key) {
                        continue;
                    }
                }
            }
            out.offer(Cand {
                quality,
                chunk: chunk_idx,
                idx: i as u32,
            });
        }
    }
}

/// delta 层条目的匹配命中。
pub struct DeltaHit {
    pub quality: u8,
    pub entry: DeltaEntry,
}

/// 匹配 delta 层的新增/更新条目（删除集不参与）。
pub fn scan_delta(
    delta: &crate::delta::Delta,
    q: &Query,
    limit: usize,
    allow_fuzzy: bool,
    min_quality: u8,
) -> Vec<DeltaHit> {
    let mut cache: HashMap<u32, String> = HashMap::new();
    let mut scratch = Scratch::new();
    let need_cold = q.need_cold();
    let mut hits: Vec<DeltaHit> = Vec::new();
    for e in delta.entries.values() {
        let er = EntryRef {
            name: e.name.as_bytes(),
            is_dir: e.is_dir,
            size: if need_cold { e.size } else { 0 },
            mtime: if need_cold { e.modified } else { 0 },
            chunk: None,
            pre_path: Some(e.path.as_str()),
            pre_path_key: Some(e.path_key.as_str()),
        };
        if delta.has_filter() && delta.is_under_deleted_prefix(&e.path_key) {
            continue;
        }
        let mut st = EvalState::new(er, &mut cache);
        if let Some(quality) = st.matches(q, allow_fuzzy, &mut scratch) {
            if quality < min_quality {
                continue;
            }
            hits.push(DeltaHit {
                quality,
                entry: e.clone(),
            });
        }
    }
    if hits.len() > limit {
        hits.sort_by(|a, b| {
            a.quality
                .cmp(&b.quality)
                .then_with(|| {
                    crate::util::cmp_ignore_ascii_case(a.entry.name.as_bytes(), b.entry.name.as_bytes())
                })
                .then_with(|| {
                    crate::util::cmp_ignore_ascii_case(
                        a.entry.path_key.as_bytes(),
                        b.entry.path_key.as_bytes(),
                    )
                })
                .then_with(|| a.entry.path.cmp(&b.entry.path))
        });
        hits.truncate(limit);
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_or_negation() {
        let q = parse_query("alpha beta");
        assert_eq!(q.groups.len(), 1);
        assert_eq!(q.groups[0].terms.len(), 2);
        assert_eq!(q.groups[0].terms[0].clause, Clause::NameSmart(b"alpha".to_vec()));
        assert!(!q.groups[0].terms[0].negated);

        let q = parse_query("a|b");
        assert_eq!(q.groups.len(), 2);
        let q = parse_query("a | b c");
        assert_eq!(q.groups.len(), 2);
        assert_eq!(q.groups[0].terms.len(), 1);
        assert_eq!(q.groups[1].terms.len(), 2);

        let q = parse_query("foo !bar");
        assert!(!q.groups[0].terms[0].negated);
        assert!(q.groups[0].terms[1].negated);
        assert_eq!(q.groups[0].terms[1].clause, Clause::NameSmart(b"bar".to_vec()));

        let q = parse_query("!\"two words\"");
        assert_eq!(q.groups[0].terms[0].clause, Clause::NameSubstr(b"two words".to_vec()));
        assert!(q.groups[0].terms[0].negated);

        assert!(parse_query("   ").is_empty());
        assert!(parse_query("").is_empty());
        assert!(parse_query("|").groups.is_empty());
        // 双否定 = 肯定
        let q = parse_query("!!foo");
        assert!(!q.groups[0].terms[0].negated);
    }

    #[test]
    fn parse_filters() {
        let q = parse_query("ext:pdf,JPG");
        assert_eq!(
            q.groups[0].terms[0].clause,
            Clause::Ext(vec![b"pdf".to_vec(), b"jpg".to_vec()])
        );
        // 过滤项与普通词项按代价排序（名称词项先求值）
        let q = parse_query("ext:pdf report");
        assert_eq!(q.groups[0].terms.len(), 2);
        assert_eq!(q.groups[0].terms[0].clause, Clause::NameSmart(b"report".to_vec()));
        assert_eq!(
            q.groups[0].terms[1].clause,
            Clause::Ext(vec![b"pdf".to_vec()])
        );
        let q = parse_query("ext:pdf,jpg");
        assert_eq!(
            q.groups[0].terms[0].clause,
            Clause::Ext(vec![b"pdf".to_vec(), b"jpg".to_vec()])
        );
        let q = parse_query("size:>10mb");
        assert_eq!(q.groups[0].terms[0].clause, Clause::Size(SizeCond::Gt(10 * 1024 * 1024)));
        let q = parse_query("size:<100kb");
        assert_eq!(q.groups[0].terms[0].clause, Clause::Size(SizeCond::Lt(100 * 1024)));
        let q = parse_query("size:1mb..10mb");
        assert_eq!(
            q.groups[0].terms[0].clause,
            Clause::Size(SizeCond::Between(1024 * 1024, 10 * 1024 * 1024))
        );
        let q = parse_query("folder:");
        assert_eq!(q.groups[0].terms[0].clause, Clause::DirOnly);
        let q = parse_query("file:");
        assert_eq!(q.groups[0].terms[0].clause, Clause::FileOnly);
        let q = parse_query("folder:docs");
        assert_eq!(q.groups[0].terms.len(), 2);
        let q = parse_query("C:\\Users\\me/file.txt");
        assert_eq!(q.groups[0].terms[0].clause, Clause::PathSubstr(b"c:\\users\\me\\file.txt".to_vec()));
        let q = parse_query("rep*.txt");
        assert_eq!(q.groups[0].terms[0].clause, Clause::NameWildcard(b"rep*.txt".to_vec()));
        // 引号内不解析过滤器/通配符
        let q = parse_query("\"ext:pdf\"");
        assert_eq!(q.groups[0].terms[0].clause, Clause::NameSubstr(b"ext:pdf".to_vec()));
        // 无法解析的过滤器退化为普通词
        let q = parse_query("size:abc");
        assert_eq!(q.groups[0].terms[0].clause, Clause::NameSmart(b"size:abc".to_vec()));
        // 未加引号的普通词项启用智能匹配（拼音/模糊），引号短语保持字面量
        assert_eq!(parse_query("wx").groups[0].terms[0].clause, Clause::NameSmart(b"wx".to_vec()));
        assert_eq!(parse_query("\"wx\"").groups[0].terms[0].clause, Clause::NameSubstr(b"wx".to_vec()));
    }

    #[test]
    fn size_and_date_parsing() {
        assert_eq!(parse_size_cond(">10mb"), Some(SizeCond::Gt(10_485_760)));
        assert_eq!(parse_size_cond(">=1kb"), Some(SizeCond::Ge(1024)));
        assert_eq!(parse_size_cond("<=0"), Some(SizeCond::Le(0)));
        assert_eq!(parse_size_cond("100"), Some(SizeCond::Eq(100)));
        assert_eq!(parse_size_cond("..1kb"), Some(SizeCond::Between(0, 1024)));
        assert_eq!(parse_size_cond("1gb.."), Some(SizeCond::Between(1 << 30, u64::MAX)));
        assert_eq!(parse_size_cond("bogus"), None);
        assert_eq!(parse_size_cond("10xb"), None);

        let c = parse_date_cond("2026").unwrap();
        assert_eq!(c.start, 1767225600);
        assert_eq!(c.end, 1798761600);
        let c = parse_date_cond("2026-12").unwrap();
        assert_eq!(c.end - c.start, 31 * 86400);
        let c = parse_date_cond("2026-02").unwrap();
        assert_eq!(c.end - c.start, 28 * 86400);
        let c = parse_date_cond("2024-02").unwrap();
        assert_eq!(c.end - c.start, 29 * 86400);
        let c = parse_date_cond("2026-01-01").unwrap();
        assert_eq!(c.end - c.start, 86400);
        let c = parse_date_cond(">2026-01-01").unwrap();
        assert_eq!(c.start, parse_date_cond("2026-01-01").unwrap().end);
        let c = parse_date_cond("<2026-01-01").unwrap();
        assert_eq!(c.end, parse_date_cond("2026-01-01").unwrap().start);
        let c = parse_date_cond("2026-01-01..2026-12-31").unwrap();
        assert_eq!(c.end, parse_date_cond("2026-12-31").unwrap().end);
        assert!(parse_date_cond("notadate").is_none());
        assert!(parse_date_cond("2026-13").is_none());
        assert!(parse_date_cond("2026-02-30").is_none());
    }

    #[test]
    fn matchers() {
        assert!(contains_ignore_ascii_case(b"Hello World", b"hello"));
        assert!(contains_ignore_ascii_case(b"Hello World", b"WORLD"));
        assert!(contains_ignore_ascii_case(b"Hello World", b"o w"));
        assert!(!contains_ignore_ascii_case(b"Hello", b"hello world"));
        assert!(contains_ignore_ascii_case("中文报告.Docx".as_bytes(), "报告".as_bytes()));
        assert!(contains_ignore_ascii_case("中文报告.Docx".as_bytes(), b".docx"));
        assert!(!contains_ignore_ascii_case(b"abc", b"abd"));
        assert!(contains_ignore_ascii_case(b"", b""));

        assert!(glob_match(b"*.txt", b"report.TXT"));
        assert!(glob_match(b"rep*", b"report"));
        assert!(glob_match(b"r?port", b"report"));
        assert!(!glob_match(b"r?port", b"repport"));
        assert!(glob_match(b"*a*b*", b"xxaxxbxx"));
        assert!(glob_match("中文*.txt".as_bytes(), "中文文档.txt".as_bytes()));
        assert!(!glob_match(b"*.txt", b"report.txt.bak"));
        assert!(glob_match(b"*", b"anything"));
        assert!(glob_match(b"", b""));
        assert!(!glob_match(b"?", b""));

        assert!(ext_matches(b"foo.TXT", &[b"txt".to_vec()]));
        assert!(ext_matches(b"foo.tar.gz", &[b"gz".to_vec()]));
        assert!(!ext_matches(b".gitignore", &[b"gitignore".to_vec()]));
        assert!(!ext_matches(b"noext", &[b"txt".to_vec()]));

        assert!(size_matches(&SizeCond::Between(10, 20), 10));
        assert!(size_matches(&SizeCond::Between(10, 20), 20));
        assert!(!size_matches(&SizeCond::Between(10, 20), 21));
        assert!(size_matches(&SizeCond::Gt(10), 11));
        assert!(!size_matches(&SizeCond::Gt(10), 10));
    }
}
