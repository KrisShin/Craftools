//! 智能词项匹配：字面量子串、拼音（全拼/首字母/多音字）与模糊匹配（有序子序列/单字符容错）。
//!
//! 设计取舍：
//! - 不修改 chunk/manifest 格式：拼音在查询时按需计算，且只对非 ASCII 文件名查表，
//!   ASCII 名继续走字节快路径；避免为少数中文名整体放大缓存体积与全量构建耗时。
//! - 质量分层而非混合打分：字面量 (0..2) > 拼音 (3..4) > 模糊 (5..6)。引擎先跑不含
//!   模糊的第一阶段，只有字面量/拼音零命中时才跑只产出模糊命中的第二阶段，常见查询
//!   不付模糊扫描成本，模糊结果也不会在有直接命中时混入噪声。
//! - 拼音按字符消费 1..=整音节前缀并枚举多音字读音，支持 "wx"、"weixin"、"weix"、
//!   "wxin"（首字母与全拼混合）以及 "cq"→重庆；ü 统一归一为 v 以匹配键盘输入习惯。
//! - 模糊只对 ≥3 位 ASCII 字母数字词项生效（3 位起子序列、4 位起单字符容错）：更短的
//!   词项做子序列会淹没结果；中文词项由拼音覆盖，不做汉字子序列。

use crate::query::contains_ignore_ascii_case;

/// 完全相等的字面量命中。
pub const Q_EXACT: u8 = 0;
/// 字面量前缀命中。
pub const Q_PREFIX: u8 = 1;
/// 字面量中间子串命中。
pub const Q_SUBSTR: u8 = 2;
/// 拼音从文件名首个有效字符开始命中（首字母/全拼/混合/部分音节）。
pub const Q_PINYIN_PREFIX: u8 = 3;
/// 拼音从文件名中间开始命中。
pub const Q_PINYIN_SUBSTR: u8 = 4;
/// 模糊有序子序列命中（允许跳过字符）。
pub const Q_FUZZY_SUBSEQ: u8 = 5;
/// 模糊单字符错漏/替换/相邻换位命中。
pub const Q_FUZZY_TYPO: u8 = 6;

pub const FUZZY_SUBSEQ_MIN_LEN: usize = 3;
pub const FUZZY_TYPO_MIN_LEN: usize = 4;

const MAX_READINGS: usize = 8;
const MAX_PINYIN_LEN: usize = 8;
/// 拼音 DP 用 u64 位图表示已消费的词项前缀长度，最长 63 字节（足够覆盖常规查询）。
const MAX_PINYIN_TOKEN_LEN: usize = 63;

#[derive(Clone, Copy)]
struct Readings {
    bytes: [[u8; MAX_PINYIN_LEN]; MAX_READINGS],
    lens: [u8; MAX_READINGS],
    count: u8,
}

impl Readings {
    fn empty() -> Self {
        Self {
            bytes: [[0u8; MAX_PINYIN_LEN]; MAX_READINGS],
            lens: [0u8; MAX_READINGS],
            count: 0,
        }
    }

    fn push(&mut self, b: &[u8]) {
        if b.is_empty() || b.len() > MAX_PINYIN_LEN || self.count as usize >= MAX_READINGS {
            return;
        }
        let n = self.count as usize;
        for i in 0..n {
            if &self.bytes[i][..self.lens[i] as usize] == b {
                return;
            }
        }
        self.bytes[n][..b.len()].copy_from_slice(b);
        self.lens[n] = b.len() as u8;
        self.count += 1;
    }

    fn get(&self, i: usize) -> &[u8] {
        &self.bytes[i][..self.lens[i] as usize]
    }
}

/// 扫描时复用的拼音读音缓冲区，避免每条非 ASCII 文件名都新建 `Vec`。
pub(crate) struct Scratch {
    chars: Vec<Readings>,
}

impl Scratch {
    pub(crate) fn new() -> Self {
        Self { chars: Vec::new() }
    }
}

fn normalize_plain(s: &str) -> Option<([u8; MAX_PINYIN_LEN], u8)> {
    let mut out = [0u8; MAX_PINYIN_LEN];
    let mut len = 0usize;
    for ch in s.chars() {
        let b = match ch {
            'a'..='z' => ch as u8,
            'A'..='Z' => ch.to_ascii_lowercase() as u8,
            '0'..='9' => ch as u8,
            '\u{00fc}' | '\u{00dc}' | '\u{01d6}' | '\u{01d8}' | '\u{01da}' | '\u{01dc}' => b'v',
            _ => return None,
        };
        if len >= MAX_PINYIN_LEN {
            return None;
        }
        out[len] = b;
        len += 1;
    }
    if len == 0 {
        None
    } else {
        Some((out, len as u8))
    }
}

fn readings_for_char(c: char) -> Option<Readings> {
    if c.is_ascii_alphanumeric() {
        let mut r = Readings::empty();
        r.push(&[c.to_ascii_lowercase() as u8]);
        return Some(r);
    }
    use pinyin::ToPinyinMulti;
    let multi = c.to_pinyin_multi()?;
    let mut r = Readings::empty();
    for p in multi.into_iter() {
        if let Some((bytes, len)) = normalize_plain(p.plain()) {
            r.push(&bytes[..len as usize]);
        }
    }
    if r.count == 0 {
        None
    } else {
        Some(r)
    }
}

fn build_readings(name: &str, out: &mut Vec<Readings>) {
    out.clear();
    for c in name.chars() {
        if let Some(r) = readings_for_char(c) {
            out.push(r);
        }
    }
}

fn pinyin_quality(name: &[u8], token: &[u8], scratch: &mut Scratch) -> Option<u8> {
    let s = std::str::from_utf8(name).ok()?;
    build_readings(s, &mut scratch.chars);
    pinyin_dp(&scratch.chars, token)
}

fn pinyin_dp(chars: &[Readings], token: &[u8]) -> Option<u8> {
    let n = chars.len();
    let tlen = token.len();
    if tlen == 0 || tlen > MAX_PINYIN_TOKEN_LEN || n == 0 {
        return None;
    }
    let goal = 1u64 << tlen;
    for start in 0..n {
        let first = chars[start];
        let mut states = 0u64;
        for ri in 0..first.count as usize {
            let r = first.get(ri);
            if r[0] != token[0] {
                continue;
            }
            let max_k = r.len().min(tlen);
            for k in 1..=max_k {
                if r[k - 1] != token[k - 1] {
                    break;
                }
                states |= 1u64 << k;
            }
        }
        if states == 0 {
            continue;
        }
        let quality = if start == 0 {
            Q_PINYIN_PREFIX
        } else {
            Q_PINYIN_SUBSTR
        };
        if states & goal != 0 {
            return Some(quality);
        }
        for cr in chars.iter().take(n).skip(start + 1) {
            let mut next_states = 0u64;
            let mut st = states;
            while st != 0 {
                let p = st.trailing_zeros() as usize;
                st &= st - 1;
                if p >= tlen {
                    continue;
                }
                for ri in 0..cr.count as usize {
                    let r = cr.get(ri);
                    if r[0] != token[p] {
                        continue;
                    }
                    let max_k = r.len().min(tlen - p);
                    for k in 1..=max_k {
                        if r[k - 1] != token[p + k - 1] {
                            break;
                        }
                        next_states |= 1u64 << (p + k);
                    }
                }
            }
            states = next_states;
            if states == 0 {
                break;
            }
            if states & goal != 0 {
                return Some(quality);
            }
        }
    }
    None
}

/// 字面量匹配质量（0 完全相等 / 1 前缀 / 2 子串），未命中返回 None。
pub fn literal_quality(hay: &[u8], needle_lower: &[u8]) -> Option<u8> {
    if needle_lower.is_empty() {
        return Some(Q_PREFIX);
    }
    if !contains_ignore_ascii_case(hay, needle_lower) {
        return None;
    }
    if hay.len() == needle_lower.len() && hay.eq_ignore_ascii_case(needle_lower) {
        Some(Q_EXACT)
    } else if hay.len() >= needle_lower.len()
        && hay[..needle_lower.len()].eq_ignore_ascii_case(needle_lower)
    {
        Some(Q_PREFIX)
    } else {
        Some(Q_SUBSTR)
    }
}

/// 词项是否可能命中模糊匹配（长度 ≥3 的纯 ASCII 字母数字）。
pub(crate) fn may_fuzzy(token_lower: &[u8]) -> bool {
    token_lower.len() >= FUZZY_SUBSEQ_MIN_LEN
        && token_lower.iter().all(|b| b.is_ascii_alphanumeric())
}

fn subsequence_with_gaps(seg: &[u8], token: &[u8], budget: usize) -> bool {
    if token.is_empty() || seg.len() < token.len() || !seg[0].eq_ignore_ascii_case(&token[0]) {
        return false;
    }
    let mut ti = 1usize;
    let mut last = 0usize;
    let mut skipped = 0usize;
    for (si, &sb) in seg.iter().enumerate().skip(1) {
        if sb.eq_ignore_ascii_case(&token[ti]) {
            skipped += si - last - 1;
            if skipped > budget {
                return false;
            }
            last = si;
            ti += 1;
            if ti == token.len() {
                return true;
            }
        }
    }
    ti == token.len()
}

fn within_one_edit_ci(a: &[u8], b: &[u8]) -> bool {
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let eq = |x: u8, y: u8| x.eq_ignore_ascii_case(&y);
    let n = a.len().min(b.len());
    let mut i = 0usize;
    while i < n && eq(a[i], b[i]) {
        i += 1;
    }
    if a.len() == b.len() {
        if i == n {
            return true;
        }
        if a[i + 1..].iter().zip(&b[i + 1..]).all(|(&x, &y)| eq(x, y)) {
            return true;
        }
        return i + 1 < n
            && eq(a[i], b[i + 1])
            && eq(a[i + 1], b[i])
            && a[i + 2..].iter().zip(&b[i + 2..]).all(|(&x, &y)| eq(x, y));
    }
    if a.len() > b.len() {
        a[i + 1..].iter().zip(&b[i..]).all(|(&x, &y)| eq(x, y))
    } else {
        a[i..].iter().zip(&b[i + 1..]).all(|(&x, &y)| eq(x, y))
    }
}

fn segment_typo_match(seg: &[u8], token: &[u8]) -> bool {
    let tl = token.len();
    if tl < FUZZY_TYPO_MIN_LEN || seg.is_empty() {
        return false;
    }
    let check_len = |len: usize| -> bool {
        if len == 0 || len > seg.len() {
            return false;
        }
        within_one_edit_ci(token, &seg[..len])
    };
    check_len(tl) || check_len(tl.saturating_sub(1)) || check_len(tl + 1)
}

fn fuzzy_quality(name: &[u8], token: &[u8]) -> Option<u8> {
    // 子序列只在单个 ASCII 字母数字段内、从段首开始生效，并把跳过的字符数限制在
    // token.len()-1：跨词或段中子序列（如 pdf 命中 "pin clipboard f3"、ndbg 命中
    // winedbg）会把无关结果填满列表，而单段缩略（chn→changelog、pwsh→powershell）
    // 和删字错写（repot→report）仍能命中；段内字面量/前缀命中本来就会先被字面量层捕获。
    let tl = token.len();
    let gap_budget = tl.saturating_sub(1).max(1);
    let typo_ok = tl >= FUZZY_TYPO_MIN_LEN;
    let mut typo_hit = false;
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= name.len() {
        let sep = i == name.len() || !name[i].is_ascii_alphanumeric();
        if sep {
            if i > start {
                let seg = &name[start..i];
                if seg.len() >= tl && subsequence_with_gaps(seg, token, gap_budget) {
                    return Some(Q_FUZZY_SUBSEQ);
                }
                if typo_ok && seg.len() + 1 >= tl && segment_typo_match(seg, token) {
                    typo_hit = true;
                }
            }
            start = i + 1;
        }
        i += 1;
    }
    if typo_hit {
        Some(Q_FUZZY_TYPO)
    } else {
        None
    }
}

/// 对 UTF-8 名称字节做智能匹配；`token_lower` 为 ASCII 折叠小写后的词项。
/// `scratch` 复用拼音读音列表，避免扫描海量条目时逐条分配。
pub(crate) fn match_name_buf(
    name: &[u8],
    token_lower: &[u8],
    allow_fuzzy: bool,
    scratch: &mut Scratch,
) -> Option<u8> {
    if token_lower.is_empty() {
        return Some(Q_PREFIX);
    }
    if let Some(q) = literal_quality(name, token_lower) {
        return Some(q);
    }
    if !token_lower.iter().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    if token_lower.len() <= MAX_PINYIN_TOKEN_LEN
        && token_lower.iter().any(|b| b.is_ascii_alphabetic())
        && !name.is_ascii()
    {
        if let Some(q) = pinyin_quality(name, token_lower, scratch) {
            return Some(q);
        }
    }
    if allow_fuzzy && may_fuzzy(token_lower) {
        if let Some(q) = fuzzy_quality(name, token_lower) {
            return Some(q);
        }
    }
    None
}

pub(crate) fn match_name(name: &[u8], token_lower: &[u8], allow_fuzzy: bool) -> Option<u8> {
    let mut scratch = Scratch::new();
    match_name_buf(name, token_lower, allow_fuzzy, &mut scratch)
}

/// 对单个文本字段匹配一个关键词（字面量/拼音/模糊），返回越低越好的质量值。
pub fn match_text(haystack: &str, token: &str) -> Option<u8> {
    match_text_inner(haystack, token, true)
}

/// 对单个文本字段匹配一个关键词，但只做字面量与拼音（不启用模糊）。
/// 用于应用别名词表、命令关键字、书签 URL 等长辅助字段，避免跨词偶发子序列命中产生噪声。
pub fn match_text_basic(haystack: &str, token: &str) -> Option<u8> {
    match_text_inner(haystack, token, false)
}

fn match_text_inner(haystack: &str, token: &str, allow_fuzzy: bool) -> Option<u8> {
    let token = token.trim();
    if token.is_empty() {
        return Some(Q_PREFIX);
    }
    let lower: Vec<u8> = token.bytes().map(|b| b.to_ascii_lowercase()).collect();
    match_name(haystack.as_bytes(), &lower, allow_fuzzy)
}

/// 多字段、空格分隔多关键字的 AND 匹配（每个关键词可命中任意字段，顺序无关）；
/// 返回所有关键词中最差的质量值，未命中返回 None。
pub fn match_text_query(fields: &[&str], query: &str) -> Option<u8> {
    let mut tokens = query.split_whitespace().peekable();
    if tokens.peek().is_none() {
        return Some(Q_PREFIX);
    }
    let mut worst: Option<u8> = None;
    for token in tokens {
        let mut best: Option<u8> = None;
        for f in fields {
            if let Some(q) = match_text(f, token) {
                best = Some(best.map_or(q, |b| b.min(q)));
            }
        }
        let q = best?;
        worst = Some(worst.map_or(q, |w| w.max(q)));
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name_q(name: &str, token: &str) -> Option<u8> {
        match_text(name, token)
    }

    #[test]
    fn pinyin_initials_full_spelling_and_mixed_forms_match_chinese_names() {
        let name = "年度报告.docx";
        assert_eq!(name_q(name, "ndbg"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q(name, "NDBG"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q(name, "niandubaogao"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q(name, "niandubg"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q(name, "baogao"), Some(Q_PINYIN_SUBSTR));
        assert_eq!(name_q(name, "bg"), Some(Q_PINYIN_SUBSTR));
        assert_eq!(name_q(name, "niandu"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q(name, "ndbgx"), None);
    }

    #[test]
    fn polyphonic_characters_match_any_common_reading() {
        // 重庆（chong qing）、银行（yin hang）、音乐（yin yue）
        assert_eq!(name_q("重庆火锅.txt", "cqhg"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("重庆火锅.txt", "chongqing"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("银行流水.xlsx", "yhls"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("银行流水.xlsx", "yinhang"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("音乐.mp3", "yy"), Some(Q_PINYIN_PREFIX));
    }

    #[test]
    fn umlaut_v_reading_and_literal_ranking_work_together() {
        assert_eq!(name_q("绿色出行.md", "lvse"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("绿色出行.md", "ls"), Some(Q_PINYIN_PREFIX));
        // 字面量命中总是排在拼音之前的质量层
        assert_eq!(
            name_q("wx_report.pdf", "wx"),
            Some(Q_PREFIX),
            "literal prefix must beat pinyin tiers"
        );
        const {
            assert!(
                Q_EXACT < Q_PREFIX
                    && Q_PREFIX < Q_SUBSTR
                    && Q_SUBSTR < Q_PINYIN_PREFIX
                    && Q_PINYIN_PREFIX < Q_PINYIN_SUBSTR
                    && Q_PINYIN_SUBSTR < Q_FUZZY_SUBSEQ
                    && Q_FUZZY_SUBSEQ < Q_FUZZY_TYPO
            );
        }
    }

    #[test]
    fn fuzzy_subsequence_matches_gapped_spelling_within_one_word_only() {
        assert_eq!(name_q("PowerShell.lnk", "pwsh"), Some(Q_FUZZY_SUBSEQ));
        assert_eq!(name_q("changelog.md", "chn"), Some(Q_FUZZY_SUBSEQ));
        // 2 字符不启用模糊，避免单字/双字查询噪声
        assert_eq!(name_q("changelog.md", "cg"), None);
        // 不允许跨单词拼子序列，避免无关长名/关键词被偶发命中
        assert_eq!(name_q("pin_clipboard_f3.txt", "pdf"), None);
        assert_eq!(name_q("Windows PowerShell.lnk", "wps"), None);
    }

    #[test]
    fn single_character_typo_is_tolerated_for_long_tokens() {
        assert_eq!(name_q("report.docx", "reprot"), Some(Q_FUZZY_TYPO), "swap");
        assert_eq!(name_q("report.docx", "reportt"), Some(Q_FUZZY_TYPO), "insert");
        // 删字错写天然是原词的有序子序列，走更高的模糊子序列层级
        assert_eq!(name_q("report.docx", "repot"), Some(Q_FUZZY_SUBSEQ), "delete");
        assert_eq!(name_q("report.pdf", "reporx"), Some(Q_FUZZY_TYPO), "substitute");
        assert_eq!(name_q("report.docx", "repor"), Some(Q_PREFIX), "literal prefix wins");
        assert_eq!(name_q("report.docx", "eport"), Some(Q_SUBSTR), "literal substring wins");
        assert_eq!(name_q("report.docx", "repxxt"), None, "two edits rejected");
        assert_eq!(name_q("report.docx", "rept"), Some(Q_FUZZY_SUBSEQ));
    }

    #[test]
    fn multi_keyword_query_requires_every_token_across_fields() {
        let fields = ["下午三点开会", "会议纪要 2026"];
        assert_eq!(match_text_query(&fields, "开会 2026"), Some(Q_SUBSTR));
        assert_eq!(match_text_query(&fields, "2026 开会"), Some(Q_SUBSTR));
        assert_eq!(match_text_query(&fields, "开会 hy"), Some(Q_PINYIN_PREFIX));
        assert_eq!(match_text_query(&fields, "开会 不存在"), None);
        assert_eq!(match_text_query(&fields, "   "), Some(Q_PREFIX));
    }

    #[test]
    fn pinyin_matches_mixed_ascii_and_chinese_names() {
        assert_eq!(name_q("微信.exe", "wx"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("微信.exe", "weixin"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("微信.exe", "wxin"), Some(Q_PINYIN_PREFIX));
        assert_eq!(name_q("A年度报告", "ndbg"), Some(Q_PINYIN_SUBSTR));
        assert_eq!(name_q("A年度报告", "andbg"), Some(Q_PINYIN_PREFIX));
    }
}
