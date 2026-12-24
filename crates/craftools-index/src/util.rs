//! 路径键、原子写文件、时间与哈希等通用工具。

use crate::{ExclusionRule, RuleKind};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[inline]
pub fn align8(x: usize) -> usize {
    (x + 7) & !7
}

/// 归一化根路径：统一 `\` 分隔符，去掉末尾分隔符（盘符根 `C:\` 保留）。
pub fn normalize_root(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().replace('/', "\\");
    let t = strip_trailing_sep(&s);
    if t.len() == 2 && t.as_bytes()[1] == b':' {
        return PathBuf::from(format!("{}\\", t));
    }
    PathBuf::from(t)
}

/// 去掉末尾分隔符（盘符根/UNC 根级别保留）。
pub fn strip_trailing_sep(s: &str) -> &str {
    let mut t = s.trim();
    while t.len() > 3 && (t.ends_with('\\') || t.ends_with('/')) {
        t = &t[..t.len() - 1];
    }
    t
}

/// 路径显示字符串（`\` 分隔、原始大小写）。
pub fn path_display(p: &Path) -> Cow<'_, str> {
    p.to_string_lossy()
}

/// 归一化小写路径键：`\` 分隔、ASCII 小写、无末尾分隔符（盘符根除外）。
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    str_key(&s)
}

pub fn str_key(s: &str) -> String {
    let t = strip_trailing_sep(s);
    let mut out = String::with_capacity(t.len());
    for ch in t.chars() {
        let c = if ch == '/' { '\\' } else { ch };
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// 子项名字的键（小写、`/` 转 `\`）。
pub fn name_key(name: &str) -> String {
    name.chars()
        .map(|ch| if ch == '/' { '\\' } else { ch }.to_ascii_lowercase())
        .collect()
}

/// 目录键 + 子项名 → 子项键。
pub fn key_add_child(dir_key: &str, name: &str) -> String {
    let nk = name_key(name);
    let mut s = String::with_capacity(dir_key.len() + 1 + nk.len());
    s.push_str(dir_key);
    if !dir_key.ends_with('\\') {
        s.push('\\');
    }
    s.push_str(&nk);
    s
}

/// 路径字符串拼接（保持原始大小写）。
pub fn join_path_str(dir: &str, name: &str) -> String {
    let mut s = String::with_capacity(dir.len() + 1 + name.len());
    let d = strip_trailing_sep(dir);
    s.push_str(d);
    if !d.ends_with('\\') {
        s.push('\\');
    }
    s.push_str(name);
    s
}

/// `key` 是否等于 `dir_key` 或位于其下（按路径段边界）。
pub fn key_is_within(key: &str, dir_key: &str) -> bool {
    if key == dir_key {
        return true;
    }
    if dir_key.ends_with('\\') {
        key.starts_with(dir_key)
    } else {
        key.len() > dir_key.len()
            && key.starts_with(dir_key)
            && key.as_bytes()[dir_key.len()] == b'\\'
    }
}

/// 由 `top` 路径生成 chunk id，如 `D:\WorkSpace` → `d_workspace`、`C:\` → `c`。
pub fn sanitize_id(top_key: &str) -> String {
    let mut out = String::new();
    let mut last_us = false;
    for ch in top_key.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_us = false;
        } else if !last_us {
            out.push('_');
            last_us = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    let base = if trimmed.is_empty() {
        "root".to_string()
    } else {
        trimmed
    };
    if base.len() > 48 {
        let h = fnv1a64(top_key.as_bytes());
        format!("{}_{:08x}", &base[..40], (h & 0xffff_ffff) as u32)
    } else {
        base
    }
}

pub fn fnv1a64(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[inline]
pub fn cmp_ignore_ascii_case(a: &[u8], b: &[u8]) -> Ordering {
    let n = a.len().min(b.len());
    for i in 0..n {
        let x = a[i].to_ascii_lowercase();
        let y = b[i].to_ascii_lowercase();
        if x != y {
            return x.cmp(&y);
        }
    }
    a.len().cmp(&b.len())
}

/// FILETIME（100ns since 1601）→ Unix 秒。
pub fn unix_from_filetime(ft: u64) -> u32 {
    const EPOCH_DIFF: u64 = 11_644_473_600;
    let secs = ft / 10_000_000;
    secs.saturating_sub(EPOCH_DIFF).min(u32::MAX as u64) as u32
}

/// 原子写文件：先写 `.tmp`、flush + sync，再 rename 覆盖。Windows 上 rename 短暂被占用时重试。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
    }
    let mut last_err = None;
    for attempt in 0..8 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| io::Error::other("rename failed")))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

/// 配置哈希：由 roots + 启用的排除规则 + 白名单计算得到（SHA-256 十六进制）。
pub fn compute_config_hash(
    roots: &[PathBuf],
    rules: &[ExclusionRule],
    whitelist: &[PathBuf],
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut root_keys: Vec<String> = roots
        .iter()
        .map(|r| path_key(&normalize_root(r)))
        .collect();
    root_keys.sort();
    root_keys.dedup();
    h.update(b"roots\n");
    for r in &root_keys {
        h.update(r.as_bytes());
        h.update(b"\n");
    }
    let mut rl: Vec<String> = rules
        .iter()
        .filter(|r| r.enabled)
        .map(|r| {
            let kind = match r.kind {
                RuleKind::DirName => "dir",
                RuleKind::PathPrefix => "path",
            };
            format!("{}|{}|{}", r.id, kind, r.pattern.to_lowercase())
        })
        .collect();
    rl.sort();
    rl.dedup();
    h.update(b"rules\n");
    for r in &rl {
        h.update(r.as_bytes());
        h.update(b"\n");
    }
    let mut wl: Vec<String> = whitelist.iter().map(|w| path_key(w)).collect();
    wl.sort();
    wl.dedup();
    h.update(b"whitelist\n");
    for w in &wl {
        h.update(w.as_bytes());
        h.update(b"\n");
    }
    hex_encode(&h.finalize())
}

/// 目录/文件名字节（可能被截断到 255 字节时的 UTF-8 安全截断）。
pub fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
