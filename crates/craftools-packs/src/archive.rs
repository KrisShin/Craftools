//! 安全的 zip 解压（防 zip slip / 路径穿越）。
//!
//! 规则：
//! - 先完整扫描一遍所有条目名；条目不安全（绝对路径、`..`、盘符/冒号、空字节）
//!   则拒绝**整个压缩包**，不会写入任何文件。
//! - 同时使用 zip 自带的 `ZipFile::enclosed_name()` 做二次确认。
//! - 所有文件都按普通文件写出（zip 中的符号链接条目在 Windows 上也只是普通文件）。
//! - 解压结果先落到调用方提供的临时目录，成功后再由调用方重命名到最终目录。

use anyhow::{bail, Context, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use zip::ZipArchive;

const EXTRACT_BUF: usize = 64 * 1024;
/// 解压防护：条目数、解压后总字节、单条目压缩比上限。
const MAX_ENTRIES: usize = 10_000;
const MAX_TOTAL_UNCOMPRESSED: u64 = 2 * 1024 * 1024 * 1024;
const MAX_COMPRESSION_RATIO: u64 = 200;

/// 把 zip 条目名规范化为相对路径；不安全时返回 `None`。
///
/// 返回 `Some(空路径)` 表示该条目是压缩包根目录本身（例如 `./`），调用方应跳过。
pub(crate) fn safe_relative_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    // 绝对路径（POSIX 根或 Windows 根/UNC）一律拒绝。
    if raw.starts_with('/') || raw.starts_with('\\') {
        return None;
    }
    let mut out = PathBuf::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => continue,
            ".." => return None,
            // Windows 盘符（C:）或 NTFS 备用数据流（a:b）
            s if s.contains(':') => return None,
            s => out.push(s),
        }
    }
    Some(out)
}

/// 把 `zip_path` 解压到 `dest_dir`，返回写入的普通文件总字节数。
///
/// `progress` 接收基于“已解压字节 / 解压后总字节”的 0.0..=1.0 进度。
pub(crate) fn extract_zip(
    zip_path: &Path,
    dest_dir: &Path,
    progress: &dyn Fn(f32),
) -> Result<u64> {
    let file =
        File::open(zip_path).with_context(|| format!("无法打开压缩包 {}", zip_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("不是有效的 zip 压缩包: {}", zip_path.display()))?;

    // 第一遍：校验全部条目路径，并统计解压后总字节数（用于进度）。
    let count = archive.len();
    if count > MAX_ENTRIES {
        bail!("压缩包条目过多（{count} > {MAX_ENTRIES}）");
    }
    let mut plan: Vec<(PathBuf, bool)> = Vec::with_capacity(count);
    let mut total_uncompressed: u64 = 0;
    for i in 0..count {
        let entry = archive
            .by_index(i)
            .with_context(|| format!("读取 zip 条目 #{i} 失败"))?;
        let raw = entry.name().to_owned();
        let rel = safe_relative_path(&raw)
            .ok_or_else(|| anyhow::anyhow!("压缩包包含不安全的条目路径（绝对路径或 ..）: {raw:?}"))?;
        if entry.enclosed_name().is_none() {
            bail!("压缩包包含不安全的条目路径（enclosed_name 拒绝）: {raw:?}");
        }
        let is_dir = entry.is_dir() || raw.ends_with('/') || raw.ends_with('\\');
        if !is_dir {
            let size = entry.size();
            let compressed = entry.compressed_size();
            if size > compressed.saturating_mul(MAX_COMPRESSION_RATIO).saturating_add(4096) {
                bail!("压缩包条目压缩比异常（疑似 zip bomb）: {raw:?}");
            }
            total_uncompressed = total_uncompressed
                .checked_add(size)
                .filter(|v| *v <= MAX_TOTAL_UNCOMPRESSED)
                .ok_or_else(|| anyhow::anyhow!("压缩包解压后总体积超过上限 {MAX_TOTAL_UNCOMPRESSED} 字节"))?;
        }
        plan.push((rel, is_dir));
    }

    fs::create_dir_all(dest_dir)
        .with_context(|| format!("无法创建临时解压目录 {}", dest_dir.display()))?;

    let mut buf = vec![0u8; EXTRACT_BUF];
    let mut written_total: u64 = 0;
    let mut processed: u64 = 0;
    let mut last_reported = -1.0f32;

    // 第二遍：逐条写出。
    for (i, (rel, is_dir)) in plan.iter().enumerate() {
        let mut entry = archive
            .by_index(i)
            .with_context(|| format!("读取 zip 条目 #{i} 失败"))?;
        if rel.as_os_str().is_empty() {
            continue; // 根目录条目（如 "./"）
        }
        let target = dest_dir.join(rel);
        // 双保险：规范化后的目标必须仍在解压目录之内。
        if !target.starts_with(dest_dir) {
            bail!("压缩包条目越界: {:?}", entry.name());
        }
        if *is_dir {
            fs::create_dir_all(&target)
                .with_context(|| format!("创建目录失败 {}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建目录失败 {}", parent.display()))?;
        }
        let mut out =
            File::create(&target).with_context(|| format!("创建文件失败 {}", target.display()))?;
        let mut entry_written: u64 = 0;
        loop {
            let n = entry
                .read(&mut buf)
                .with_context(|| format!("解压条目 {} 失败", rel.display()))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .with_context(|| format!("写入文件失败 {}", target.display()))?;
            processed = processed.saturating_add(n as u64);
            entry_written = entry_written.saturating_add(n as u64);
            if total_uncompressed > 0 {
                let frac = (processed as f64 / total_uncompressed as f64).min(1.0) as f32;
                if frac > last_reported {
                    last_reported = frac;
                    progress(frac);
                }
            }
        }
        out.flush()?;
        if entry_written > entry.size() {
            bail!("压缩包条目实际字节数超过声明值: {:?}", entry.name());
        }
        written_total = written_total
            .checked_add(entry_written)
            .filter(|v| *v <= MAX_TOTAL_UNCOMPRESSED)
            .ok_or_else(|| anyhow::anyhow!("解压总体积超过上限"))?;
    }

    if last_reported < 1.0 {
        progress(1.0);
    }
    Ok(written_total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_and_nested_names() {
        assert_eq!(safe_relative_path("a.txt"), Some(PathBuf::from("a.txt")));
        assert_eq!(
            safe_relative_path("dir/sub/file.bin"),
            Some(PathBuf::from("dir").join("sub").join("file.bin"))
        );
        assert_eq!(
            safe_relative_path("dir\\sub\\file.bin"),
            Some(PathBuf::from("dir").join("sub").join("file.bin"))
        );
        assert_eq!(safe_relative_path("./a/./b.txt"), Some(PathBuf::from("a").join("b.txt")));
        // 根目录 / 空路径条目归一化为空
        assert_eq!(safe_relative_path("./"), Some(PathBuf::new()));
        assert_eq!(safe_relative_path("dir/"), Some(PathBuf::from("dir")));
    }

    #[test]
    fn rejects_traversal_and_absolute_names() {
        assert_eq!(safe_relative_path(""), None);
        assert_eq!(safe_relative_path("../evil.txt"), None);
        assert_eq!(safe_relative_path("..\\evil.txt"), None);
        assert_eq!(safe_relative_path("a/../../evil.txt"), None);
        assert_eq!(safe_relative_path("a/../b.txt"), None);
        assert_eq!(safe_relative_path("/abs.txt"), None);
        assert_eq!(safe_relative_path("\\abs.txt"), None);
        assert_eq!(safe_relative_path("C:/abs.txt"), None);
        assert_eq!(safe_relative_path("C:\\abs.txt"), None);
        assert_eq!(safe_relative_path("file.txt:stream"), None);
        assert_eq!(safe_relative_path("bad\0name.txt"), None);
    }

    #[test]
    fn rejects_zip_bomb_ratio() {
        let dir = std::env::temp_dir().join(format!("craftools-zipbomb-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("bomb.zip");
        let out_dir = dir.join("out");
        {
            let f = File::create(&zip_path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file(
                "zeros.bin",
                zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            // 1 MiB 全零压缩后仅约 1 KiB，压缩比远超 200，应被拒绝。
            w.write_all(&vec![0u8; 1024 * 1024]).unwrap();
            w.finish().unwrap();
        }
        let err = extract_zip(&zip_path, &out_dir, &|_| {}).unwrap_err();
        assert!(format!("{err:#}").contains("压缩比"), "unexpected error: {err:#}");
        assert!(!out_dir.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
