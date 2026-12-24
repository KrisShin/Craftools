//! 来源解析与下载：`http(s)://`、`file:///`、本地路径（绝对/相对），以及 SHA-256 计算与校验。
//!
//! 所有远程/本地来源最终都会落成一个临时 zip 文件（位于 `<root_dir>/.tmp/`），
//! 校验通过后才进入解压步骤；任意失败都会清理临时文件。

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const USER_AGENT: &str = concat!(
    "Craftools-Packs/",
    env!("CARGO_PKG_VERSION"),
    " (Windows; +https://github.com/KrisShin/Craftools)"
);
const COPY_BUF: usize = 64 * 1024;
/// 单个组件包下载体积上限（2 GiB），防止恶意/失控响应耗尽磁盘。
const MAX_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// 未知长度下载的进度渐近尺度：读完 8 MiB 时约到 0.5。
const UNKNOWN_LEN_SCALE_BYTES: f64 = 8.0 * 1024.0 * 1024.0;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unique_suffix() -> String {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{}-{}", std::process::id(), nanos, seq)
}

/// 临时压缩包文件。离开作用域时自动删除文件，并在 `.tmp` 目录为空时顺手移除该目录。
pub(crate) struct TempArchive {
    path: PathBuf,
}

impl TempArchive {
    /// 在 `<root_dir>/.tmp/` 下预留一个唯一的临时 zip 路径（此时尚未创建文件）。
    pub fn create(root_dir: &Path, id: &str) -> Result<Self> {
        let tmp_dir = root_dir.join(".tmp");
        fs::create_dir_all(&tmp_dir)
            .with_context(|| format!("无法创建临时目录 {}", tmp_dir.display()))?;
        let path = tmp_dir.join(format!("{id}-{}.zip", unique_suffix()));
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempArchive {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        if let Some(parent) = self.path.parent() {
            // 仅在目录为空时才会成功，不会影响并发安装。
            let _ = fs::remove_dir(parent);
        }
    }
}

/// 解析后的下载来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Http(String),
    Local(PathBuf),
}

/// 解析单个来源字符串：
/// - `http://` / `https://` → HTTP(S) 下载
/// - `file://...` → 本地文件（支持 `file:///C:/...`、`file://localhost/C:/...`、`file://server/share/...` 及 `%XX` 转义）
/// - 其他 → 普通本地路径（Windows 绝对路径、UNC 或相对路径）
pub(crate) fn classify(url: &str) -> Result<Source> {
    let s = url.trim();
    if s.is_empty() {
        bail!("下载地址为空");
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(Source::Http(s.to_owned()));
    }
    if lower.starts_with("file://") {
        return Ok(Source::Local(file_url_to_path(s)?));
    }
    if s.contains("://") {
        bail!("不支持的下载地址协议（仅支持 http/https/file 或本地路径）: {s}");
    }
    Ok(Source::Local(PathBuf::from(s)))
}

/// 把 `file://` URL 转成本地路径。
pub(crate) fn file_url_to_path(url: &str) -> Result<PathBuf> {
    let rest = url
        .get(7..)
        .ok_or_else(|| anyhow!("无效的 file:// 地址: {url}"))?;
    // 去掉查询串/片段（路径中的 `?`、`#` 应写成 %3F / %23）。
    let rest = match rest.find(['?', '#']) {
        Some(i) => &rest[..i],
        None => rest,
    };
    let rb = rest.as_bytes();
    // 非标准但常见的写法：file://C:/dir/x.zip
    if rb.len() >= 2 && rb[0].is_ascii_alphabetic() && rb[1] == b':' {
        return Ok(PathBuf::from(percent_decode(rest)?));
    }
    let (host, path_part) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => ("", rest),
    };
    let decoded = percent_decode(path_part)?;
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        let bytes = decoded.as_bytes();
        // file:///C:/dir/x.zip → /C:/dir/x.zip → C:/dir/x.zip
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':'
        {
            return Ok(PathBuf::from(&decoded[1..]));
        }
        if decoded.is_empty() {
            bail!("file:// 地址缺少路径: {url}");
        }
        Ok(PathBuf::from(decoded))
    } else {
        // UNC：file://server/share/x.zip → //server/share/x.zip
        let host = percent_decode(host)?;
        Ok(PathBuf::from(format!("//{host}{decoded}")))
    }
}

fn percent_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                bail!("file:// 地址中的百分号转义不完整: {input}");
            }
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            match (hi, lo) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => bail!("file:// 地址中的百分号转义无效: {input}"),
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).map_err(|_| anyhow!("file:// 地址包含非 UTF-8 字节序列: {input}"))
}

/// 按 `urls` 顺序尝试每个来源，第一个成功的落到临时 zip 并返回；全部失败则汇总错误。
///
/// `progress` 接收 0.0..=1.0 的“下载阶段”进度（由调用方再映射到整体进度区间）。
pub(crate) fn fetch_archive(
    root_dir: &Path,
    id: &str,
    urls: &[String],
    progress: &dyn Fn(f32),
) -> Result<TempArchive> {
    if urls.is_empty() {
        bail!("组件包 {id} 没有配置任何下载地址");
    }
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        let temp = TempArchive::create(root_dir, id)?;
        progress(0.0);
        let attempt = match classify(url) {
            Ok(Source::Http(u)) => download_http(&u, temp.path(), progress),
            Ok(Source::Local(p)) => copy_local(&p, temp.path(), progress),
            Err(e) => Err(e),
        };
        match attempt {
            Ok(()) => return Ok(temp),
            Err(e) => {
                errors.push(format!("{url}: {e:#}"));
                // temp 在此处 drop：删除半成品并尝试清理 .tmp 目录，随后尝试下一个镜像。
                drop(temp);
            }
        }
    }
    bail!(
        "组件包 {id} 的所有下载来源均失败:\n  {}",
        errors.join("\n  ")
    );
}

fn download_http(url: &str, dest: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .timeout_write(Duration::from_secs(30))
        .user_agent(USER_AGENT)
        .build();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| anyhow!("HTTP 请求失败: {e}"))?;
    let status = resp.status();
    if !(200..300).contains(&status) {
        bail!("HTTP 状态码 {status}");
    }
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0);
    let mut reader = resp.into_reader();
    let mut out = File::create(dest)
        .with_context(|| format!("无法创建临时文件 {}", dest.display()))?;
    let mut buf = vec![0u8; COPY_BUF];
    let mut received: u64 = 0;
    let mut last_reported = 0.0f32;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| anyhow!("读取响应体失败: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .with_context(|| format!("写入临时文件失败 {}", dest.display()))?;
        received = received
            .checked_add(n as u64)
            .filter(|v| *v <= MAX_DOWNLOAD_BYTES)
            .ok_or_else(|| anyhow!("下载体积超过上限 {MAX_DOWNLOAD_BYTES} 字节"))?;
        let frac = match total {
            Some(t) => (received as f64 / t as f64).min(1.0) as f32,
            None => unknown_length_fraction(received),
        };
        if frac > last_reported {
            last_reported = frac;
            progress(frac);
        }
    }
    out.flush()?;
    if total.is_none() || received == 0 {
        progress(1.0);
    }
    Ok(())
}

/// 长度未知时的单调递增进度：0 → 1 的渐近曲线。
fn unknown_length_fraction(received: u64) -> f32 {
    let r = received as f64;
    (1.0 - 1.0 / (1.0 + r / UNKNOWN_LEN_SCALE_BYTES)) as f32
}

fn copy_local(src: &Path, dest: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let meta = fs::metadata(src).with_context(|| format!("无法访问本地文件 {}", src.display()))?;
    if !meta.is_file() {
        bail!("本地路径不是文件: {}", src.display());
    }
    let total = meta.len();
    let mut input = File::open(src).with_context(|| format!("无法打开本地文件 {}", src.display()))?;
    let mut out = File::create(dest)
        .with_context(|| format!("无法创建临时文件 {}", dest.display()))?;
    let mut buf = vec![0u8; COPY_BUF];
    let mut done: u64 = 0;
    let mut last_reported = 0.0f32;
    loop {
        let n = input
            .read(&mut buf)
            .with_context(|| format!("读取本地文件失败 {}", src.display()))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .with_context(|| format!("写入临时文件失败 {}", dest.display()))?;
        done += n as u64;
        let frac = if total > 0 {
            (done as f64 / total as f64).min(1.0) as f32
        } else {
            1.0
        };
        if frac > last_reported {
            last_reported = frac;
            progress(frac);
        }
    }
    let _ = out.flush();
    if last_reported < 1.0 {
        progress(1.0);
    }
    Ok(())
}

/// 计算文件的 SHA-256，返回 64 位小写十六进制字符串。`progress` 接收已读比例 0.0..=1.0。
pub(crate) fn sha256_file(path: &Path, progress: Option<&dyn Fn(f32)>) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("无法打开文件 {}", path.display()))?;
    let total = file.metadata().ok().map(|m| m.len()).filter(|n| *n > 0);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; COPY_BUF];
    let mut done: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("读取文件失败 {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        if let (Some(p), Some(t)) = (progress, total) {
            p((done as f64 / t as f64).min(1.0) as f32);
        }
    }
    if let Some(p) = progress {
        p(1.0);
    }
    Ok(to_hex(&hasher.finalize()))
}

/// 校验文件 SHA-256（与期望值不区分大小写比较）；不一致返回 `Err`。成功返回实际哈希（小写）。
pub(crate) fn verify_sha256(
    path: &Path,
    expected: &str,
    progress: Option<&dyn Fn(f32)>,
) -> Result<String> {
    let actual = sha256_file(path, progress)?;
    let expected = expected.trim();
    if expected.is_empty() || !actual.eq_ignore_ascii_case(expected) {
        bail!(
            "SHA-256 校验失败：期望 {}，实际 {}",
            if expected.is_empty() { "<空>" } else { expected },
            actual
        );
    }
    Ok(actual)
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_http_and_https() {
        assert_eq!(
            classify("https://example.com/a.zip").unwrap(),
            Source::Http("https://example.com/a.zip".into())
        );
        assert_eq!(
            classify("HTTP://example.com/a.zip").unwrap(),
            Source::Http("HTTP://example.com/a.zip".into())
        );
    }

    #[test]
    fn classifies_local_paths() {
        assert_eq!(
            classify(r"C:\packs\demo.zip").unwrap(),
            Source::Local(PathBuf::from(r"C:\packs\demo.zip"))
        );
        assert_eq!(
            classify("relative/demo.zip").unwrap(),
            Source::Local(PathBuf::from("relative/demo.zip"))
        );
        assert!(classify("ftp://example.com/a.zip").is_err());
        assert!(classify("   ").is_err());
    }

    #[test]
    fn parses_file_urls() {
        assert_eq!(
            file_url_to_path("file:///C:/Users/a%20b/pack.zip").unwrap(),
            PathBuf::from("C:/Users/a b/pack.zip")
        );
        assert_eq!(
            file_url_to_path("file://localhost/C:/dir/x.zip").unwrap(),
            PathBuf::from("C:/dir/x.zip")
        );
        assert_eq!(
            file_url_to_path("file://C:/dir/x.zip").unwrap(),
            PathBuf::from("C:/dir/x.zip")
        );
        assert_eq!(
            file_url_to_path("file://server/share/x.zip").unwrap(),
            PathBuf::from("//server/share/x.zip")
        );
        // UTF-8 百分号转义（中文文件名）
        assert_eq!(
            file_url_to_path("file:///D:/%E7%BB%84%E4%BB%B6/%E5%8C%85.zip").unwrap(),
            PathBuf::from("D:/组件/包.zip")
        );
        // 查询串被忽略
        assert_eq!(
            file_url_to_path("file:///C:/x.zip?token=1").unwrap(),
            PathBuf::from("C:/x.zip")
        );
        assert!(file_url_to_path("file:///C:/bad%2.zip").is_err());
        assert!(file_url_to_path("file:///C:/bad%").is_err());
    }

    #[test]
    fn unknown_length_progress_is_monotonic_and_bounded() {
        let mut prev = 0.0f32;
        for step in 0..400u64 {
            let v = unknown_length_fraction(step * 256 * 1024);
            assert!(v >= prev, "progress must be monotonic");
            assert!((0.0..=1.0).contains(&v));
            prev = v;
        }
        assert!(prev > 0.9);
    }

    #[test]
    fn hex_encoding_is_lowercase_and_padded() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
    }
}
