//! 极简更新器：检查版本 → 下载 zip → SHA-256 校验 → 暂存替换 → 重启。
//! 不做增量、灰度或后台静默下载；断网时调用方直接忽略错误即可。

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub newer: bool,
    pub notes: String,
    pub zip_url: Option<String>,
    pub sha256_url: Option<String>,
    pub page_url: String,
}

pub fn repo_slug() -> String {
    std::env::var("CRAFTOOLS_REPO").unwrap_or_else(|_| "KrisShin/Craftools".to_string())
}

/// 解析版本号为数字段（忽略前导 v 与预发布后缀）。缺失段视为 0。
fn parse_ver(v: &str) -> Vec<u64> {
    let core = v.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next().unwrap_or(core);
    core.split('.')
        .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
        .map(|s| s.parse::<u64>().unwrap_or(0))
        .collect()
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = parse_ver(a);
    let pb = parse_ver(b);
    let n = pa.len().max(pb.len());
    for i in 0..n {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// 下载/解压体积上限（128 MiB），避免恶意或损坏资产耗尽磁盘/内存。
const MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;

/// 流式计算文件 SHA-256，避免整包读入内存。
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<()> {
    let expected = expected_hex.trim();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid sha256 hex: {expected_hex}");
    }
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).with_context(|| format!("read {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let got = hex(&hasher.finalize());
    if !got.eq_ignore_ascii_case(expected) {
        bail!("sha256 mismatch: expected {expected}, got {got}");
    }
    Ok(())
}

/// 从 `SHA256SUMS.txt` 中按资产文件名查找对应哈希（大小写不敏感）。
/// 找不到或格式非法时返回错误，绝不静默跳过校验。
pub fn expected_sha256(sums: &str, asset_name: &str) -> Result<String> {
    let target = asset_name.rsplit(['/', '\\']).next().unwrap_or(asset_name);
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        let (Some(hash), Some(name)) = (it.next(), it.next()) else {
            continue;
        };
        let name = name.trim_start_matches(['*', '.', '/', '\\']);
        if name.eq_ignore_ascii_case(target) {
            let hash = hash.trim();
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("invalid sha256 for {name}: {hash}");
            }
            return Ok(hash.to_string());
        }
    }
    bail!("SHA256SUMS.txt does not contain an entry for {target}")
}

fn http_get_string(url: &str) -> Result<String> {
    let resp = ureq::get(url)
        .set("User-Agent", "Craftools-Updater")
        .timeout(std::time::Duration::from_secs(15))
        .call()
        .map_err(|e| anyhow!("request failed: {e}"))?;
    resp.into_string().map_err(|e| anyhow!("read body: {e}"))
}

/// 请求 GitHub Release 最新版本并与当前版本比较。
pub fn check_latest(current: &str) -> Result<UpdateInfo> {
    let slug = repo_slug();
    let url = format!("https://api.github.com/repos/{slug}/releases/latest");
    let body = http_get_string(&url)?;
    let v: serde_json::Value = serde_json::from_str(&body).context("parse release json")?;
    let latest = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if latest.is_empty() {
        bail!("release has no tag_name");
    }
    let notes = v.get("body").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let page_url = v
        .get("html_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let mut zip_url = None;
    let mut sha256_url = None;
    if let Some(assets) = v.get("assets").and_then(|x| x.as_array()) {
        for a in assets {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let dl = a.get("browser_download_url").and_then(|x| x.as_str());
            if name.ends_with(".zip") && zip_url.is_none() {
                zip_url = dl.map(str::to_string);
            }
            if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
                sha256_url = dl.map(str::to_string);
            }
        }
    }
    Ok(UpdateInfo {
        current: current.to_string(),
        newer: compare_versions(&latest, current) == Ordering::Greater,
        latest,
        notes,
        zip_url,
        sha256_url,
        page_url,
    })
}

/// 下载发布 zip 到暂存目录并解压出 `Craftools.exe`（返回解压后的新 exe 路径）。
pub fn download_and_stage(current: &str, info: &UpdateInfo) -> Result<PathBuf> {
    if !info.newer {
        bail!("already up to date ({current})");
    }
    let zip_url = info.zip_url.as_deref().ok_or_else(|| anyhow!("no zip asset in release"))?;
    let sums_url = info.sha256_url.as_deref().ok_or_else(|| anyhow!("no SHA256SUMS.txt in release; refusing unverified update"))?;
    let asset_name = zip_url.rsplit(['/', '\\']).next().unwrap_or("staged.zip");
    let sums = http_get_string(sums_url).context("fetch SHA256SUMS.txt")?;
    let expected = expected_sha256(&sums, asset_name)?;

    let dir = crate::paths::ensure_dir(&crate::paths::update_dir());
    let zip_path = dir.join("staged.zip");
    let resp = ureq::get(zip_url)
        .set("User-Agent", "Craftools-Updater")
        .timeout(std::time::Duration::from_secs(120))
        .call()
        .map_err(|e| anyhow!("download failed: {e}"))?;
    {
        let mut out = std::fs::File::create(&zip_path)?;
        let mut reader = resp.into_reader().take(MAX_ASSET_BYTES + 1);
        let copied = std::io::copy(&mut reader, &mut out).context("read zip body")?;
        if copied > MAX_ASSET_BYTES {
            bail!("zip asset exceeds {} bytes", MAX_ASSET_BYTES);
        }
    }
    verify_sha256_file(&zip_path, &expected)?;

    let file = std::fs::File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(file).context("open zip")?;
    let mut target_name = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name().replace('\\', "/");
        if name.eq_ignore_ascii_case("Craftools.exe") || name.to_lowercase().ends_with("/craftools.exe") {
            target_name = Some(name);
            break;
        }
    }
    let target_name = target_name.ok_or_else(|| anyhow!("Craftools.exe not found in zip"))?;
    let mut entry = archive.by_name(&target_name)?;
    if entry.size() > MAX_ASSET_BYTES {
        bail!("Craftools.exe in zip exceeds {} bytes", MAX_ASSET_BYTES);
    }
    let staged_exe = dir.join("Craftools.exe.new");
    let mut out = std::fs::File::create(&staged_exe)?;
    std::io::copy(&mut entry, &mut out)?;
    Ok(staged_exe)
}

/// 用暂存的 exe 替换当前 exe 并启动新进程。调用方随后应立即退出。
pub fn apply_update_and_restart(staged_exe: &Path) -> Result<()> {
    let current = std::env::current_exe()?;
    let old = current.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&current, &old)
        .with_context(|| format!("rename {} -> {}", current.display(), old.display()))?;
    if let Err(e) = std::fs::rename(staged_exe, &current) {
        // 尝试恢复
        let _ = std::fs::rename(&old, &current);
        return Err(anyhow!("replace exe failed: {e}"));
    }
    if let Err(e) = std::process::Command::new(&current).spawn() {
        let _ = std::fs::rename(&current, staged_exe);
        let _ = std::fs::rename(&old, &current);
        return Err(anyhow!("launch new exe failed: {e} (rolled back)"));
    }
    Ok(())
}

/// 启动时清理上次更新留下的 `.old.exe`（尽力而为）。
pub fn cleanup_old_exe() {
    if let Ok(current) = std::env::current_exe() {
        let old = current.with_extension("old.exe");
        let _ = std::fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert_eq!(compare_versions("0.1.0", "0.1.0"), Ordering::Equal);
        assert_eq!(compare_versions("v0.2.0", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("0.1.0", "0.1.1"), Ordering::Less);
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("0.1.10", "0.1.9"), Ordering::Greater);
    }

    #[test]
    fn sha_roundtrip() {
        let h = sha256_hex(b"abc");
        assert_eq!(
            h,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dir = std::env::temp_dir().join(format!("craftools-updater-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("abc.bin");
        std::fs::write(&p, b"abc").unwrap();
        verify_sha256_file(&p, &h).unwrap();
        assert!(verify_sha256_file(&p, &"0".repeat(64)).is_err());
        assert!(verify_sha256_file(&p, "not-hex").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expected_sha256_matches_asset_name() {
        let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  Craftools-v0.1.0-win-x64.zip\n\
                    bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  Craftools.exe\n";
        assert_eq!(
            expected_sha256(sums, "https://example.com/Craftools-v0.1.0-win-x64.zip").unwrap(),
            "a".repeat(64)
        );
        assert_eq!(expected_sha256(sums, "Craftools.exe").unwrap(), "b".repeat(64));
        assert!(expected_sha256(sums, "missing.zip").is_err());
        assert!(expected_sha256(
            "badhash  Craftools.zip\n",
            "Craftools.zip"
        )
        .is_err());
    }
}
