//! 更新器：检查版本 → 按安装来源与架构选择发布资产 → SHA-256 校验 → 覆盖安装或暂存替换 → 重启。
//! 安装来源（便携 / NSIS / MSI）决定下载的资产类型：便携版解压 zip 原地换 exe，NSIS/MSI 版下载并静默执行对应安装器，
//! 避免绕过安装器导致卸载项版本、MSI 安装记录与磁盘文件不一致。不做增量、灰度或后台静默下载；断网时调用方直接忽略错误即可。

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 当前程序的安装来源，由注册表标记与当前 exe 所在目录共同判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// 便携 zip 解压版（或无法确认来源时的兜底）。
    Portable,
    /// NSIS 单用户安装包。
    Nsis,
    /// WiX MSI 单用户安装包。
    Msi,
}

impl InstallKind {
    /// 该来源对应的发布资产名称后缀（不含版本号）。
    fn asset_suffix(self, arch: &str) -> String {
        match self {
            InstallKind::Portable => format!("-win-{arch}.zip"),
            InstallKind::Nsis => format!("-win-{arch}-setup.exe"),
            InstallKind::Msi => format!("-win-{arch}.msi"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            InstallKind::Portable => "portable zip",
            InstallKind::Nsis => "NSIS setup.exe",
            InstallKind::Msi => "MSI",
        }
    }
}

/// 已下载并通过 SHA-256 校验的升级包；`kind` 决定如何应用。
#[derive(Clone, Debug)]
pub struct StagedUpdate {
    kind: InstallKind,
    path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub newer: bool,
    pub notes: String,
    pub install_kind: InstallKind,
    pub package_url: Option<String>,
    pub sha256_url: Option<String>,
    pub page_url: String,
}

pub fn repo_slug() -> String {
    std::env::var("CRAFTOOLS_REPO").unwrap_or_else(|_| "KrisShin/Craftools".to_string())
}

/// 仓库「最新 Release」网页地址。直连 GitHub API 失败时作为手动下载入口，
/// 由浏览器完成跳转与下载，不依赖 API 限流或更新器自身的网络栈。
pub fn latest_release_page_url() -> String {
    latest_release_page_url_for(&repo_slug())
}

fn latest_release_page_url_for(slug: &str) -> String {
    format!("https://github.com/{slug}/releases/latest")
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

/// 当前进程需要下载的发布资产架构后缀。未识别的架构返回 `None`，
/// 宁可拒绝更新也不能回退到任意资产（曾因此把 x64 进程指向 arm64 资产）。
fn current_arch_suffix() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

const MSI_MARKER_KEY: &str = r"Software\Craftools";
const NSIS_UNINSTALL_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Craftools";

fn reg_get_hkcu_string(key: &str, value: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let key_w: Vec<u16> = key.encode_utf16().chain(std::iter::once(0)).collect();
    let value_w: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut size: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(key_w.as_ptr()),
            windows::core::PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if status.is_err() || size == 0 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(key_w.as_ptr()),
            windows::core::PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = ((size as usize) / 2).min(buf.len());
    let slice = &buf[..len];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

/// 从注册表读到的安装来源线索，与文件系统探测结果合并后交给纯函数判定。
#[derive(Debug, Default)]
struct InstallMarkers {
    msi_kind: Option<String>,
    msi_location: Option<String>,
    nsis_location: Option<String>,
    nsis_registered: bool,
    nsis_uninstaller_present: bool,
}

fn normalize_dir(raw: &str) -> String {
    let s = raw.trim().trim_matches('"');
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    s.trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn same_dir(a: &Path, b: &str) -> bool {
    let left = a.to_string_lossy();
    let left = normalize_dir(&left);
    !left.is_empty() && left == normalize_dir(b)
}

/// 仅依据标记判定来源：MSI 必须 `InstallKind=MSI` 且安装目录与当前 exe 一致；
/// NSIS 必须卸载项安装目录一致（或旧式仅登记卸载器且同目录有 `Uninstall.exe`）。
/// 目录不一致的残留注册表不能让便携版被误判成安装版。
fn classify_install_kind(exe_dir: &Path, markers: &InstallMarkers) -> InstallKind {
    let msi_matches = markers
        .msi_kind
        .as_deref()
        .map(|k| k.eq_ignore_ascii_case("MSI"))
        .unwrap_or(false)
        && markers
            .msi_location
            .as_deref()
            .map(|loc| same_dir(exe_dir, loc))
            .unwrap_or(false);
    if msi_matches {
        return InstallKind::Msi;
    }
    let nsis_matches = markers
        .nsis_location
        .as_deref()
        .map(|loc| same_dir(exe_dir, loc))
        .unwrap_or(false);
    let legacy_nsis = markers.nsis_registered
        && markers.nsis_location.is_none()
        && markers.nsis_uninstaller_present;
    if nsis_matches || legacy_nsis {
        return InstallKind::Nsis;
    }
    InstallKind::Portable
}

fn detect_install_kind_for_exe(exe: &Path) -> InstallKind {
    let exe_dir = exe.parent().unwrap_or_else(|| Path::new(""));
    let nsis_location = reg_get_hkcu_string(NSIS_UNINSTALL_KEY, "InstallLocation");
    let nsis_uninstall = reg_get_hkcu_string(NSIS_UNINSTALL_KEY, "UninstallString");
    let markers = InstallMarkers {
        msi_kind: reg_get_hkcu_string(MSI_MARKER_KEY, "InstallKind"),
        msi_location: reg_get_hkcu_string(MSI_MARKER_KEY, "InstallLocation"),
        nsis_registered: nsis_location.is_some() || nsis_uninstall.is_some(),
        nsis_location,
        nsis_uninstaller_present: exe_dir.join("Uninstall.exe").is_file(),
    };
    classify_install_kind(exe_dir, &markers)
}

fn detect_install_kind() -> InstallKind {
    match std::env::current_exe() {
        Ok(exe) => detect_install_kind_for_exe(&exe),
        Err(_) => InstallKind::Portable,
    }
}

/// 按安装来源与当前架构从 Release 资产列表中选择安装包与对应的校验和文件。
/// x64 对应 `SHA256SUMS.txt`，arm64 对应 `SHA256SUMS-arm64.txt`，两者必须成对；
/// 找不到来源对应的资产时返回 `None`，不回退到其他格式。
fn select_update_assets(
    assets: &[serde_json::Value],
    arch_suffix: Option<&str>,
    kind: InstallKind,
) -> (Option<String>, Option<String>) {
    let Some(arch) = arch_suffix else {
        return (None, None);
    };
    let package_suffix = kind.asset_suffix(arch);
    let sums_name = if arch == "x64" {
        "SHA256SUMS.txt".to_string()
    } else {
        format!("SHA256SUMS-{arch}.txt")
    };
    let mut package_url = None;
    let mut sha256_url = None;
    for a in assets {
        let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
        let dl = a.get("browser_download_url").and_then(|x| x.as_str());
        if package_url.is_none() && name.to_ascii_lowercase().ends_with(&package_suffix) {
            package_url = dl.map(str::to_string);
        }
        if name.eq_ignore_ascii_case(&sums_name) {
            sha256_url = dl.map(str::to_string);
        }
    }
    (package_url, sha256_url)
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
    let empty = Vec::new();
    let assets = v.get("assets").and_then(|x| x.as_array()).unwrap_or(&empty);
    let install_kind = detect_install_kind();
    let (package_url, sha256_url) =
        select_update_assets(assets, current_arch_suffix(), install_kind);
    Ok(UpdateInfo {
        current: current.to_string(),
        newer: compare_versions(&latest, current) == Ordering::Greater,
        latest,
        notes,
        install_kind,
        package_url,
        sha256_url,
        page_url,
    })
}

fn download_verified_asset(
    url: &str,
    sums_url: &str,
    dest: &std::path::Path,
    expected_name: &str,
) -> Result<()> {
    let sums = http_get_string(sums_url).context("fetch SHA256SUMS.txt")?;
    let expected = expected_sha256(&sums, expected_name)?;
    let resp = ureq::get(url)
        .set("User-Agent", "Craftools-Updater")
        .timeout(std::time::Duration::from_secs(120))
        .call()
        .map_err(|e| anyhow!("download failed: {e}"))?;
    let write_and_verify = (|| -> Result<()> {
        {
            let mut out = std::fs::File::create(dest)?;
            let mut reader = resp.into_reader().take(MAX_ASSET_BYTES + 1);
            let copied = std::io::copy(&mut reader, &mut out).context("read package body")?;
            if copied > MAX_ASSET_BYTES {
                bail!("update package exceeds {} bytes", MAX_ASSET_BYTES);
            }
        }
        verify_sha256_file(dest, &expected)
    })();
    if let Err(e) = write_and_verify {
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    Ok(())
}

/// 按安装来源下载对应发布资产到暂存目录并校验 SHA-256。
/// 便携版解压出 `Craftools.exe`；NSIS/MSI 版原样暂存安装包。
pub fn download_and_stage(current: &str, info: &UpdateInfo) -> Result<StagedUpdate> {
    if !info.newer {
        bail!("already up to date ({current})");
    }
    let kind = info.install_kind;
    let package_url = info.package_url.as_deref().ok_or_else(|| {
        anyhow!(
            "no {} package asset in release for this architecture",
            kind.label()
        )
    })?;
    let sums_url = info
        .sha256_url
        .as_deref()
        .ok_or_else(|| anyhow!("no checksum manifest in release; refusing unverified update"))?;
    let asset_name = package_url
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("update-package");
    let dir = crate::paths::ensure_dir(&crate::paths::update_dir());

    match kind {
        InstallKind::Portable => {
            let zip_path = dir.join("staged.zip");
            download_verified_asset(package_url, sums_url, &zip_path, asset_name)?;
            let file = std::fs::File::open(&zip_path)?;
            let mut archive = zip::ZipArchive::new(file).context("open zip")?;
            let mut target_name = None;
            for i in 0..archive.len() {
                let entry = archive.by_index(i)?;
                let name = entry.name().replace('\\', "/");
                if name.eq_ignore_ascii_case("Craftools.exe")
                    || name.to_lowercase().ends_with("/craftools.exe")
                {
                    target_name = Some(name);
                    break;
                }
            }
            let target_name =
                target_name.ok_or_else(|| anyhow!("Craftools.exe not found in zip"))?;
            let mut entry = archive.by_name(&target_name)?;
            if entry.size() > MAX_ASSET_BYTES {
                bail!("Craftools.exe in zip exceeds {} bytes", MAX_ASSET_BYTES);
            }
            let staged_exe = dir.join("Craftools.exe.new");
            let mut out = std::fs::File::create(&staged_exe)?;
            std::io::copy(&mut entry, &mut out)?;
            Ok(StagedUpdate {
                kind,
                path: staged_exe,
            })
        }
        InstallKind::Nsis => {
            let staged_setup = dir.join("staged-setup.exe");
            download_verified_asset(package_url, sums_url, &staged_setup, asset_name)?;
            Ok(StagedUpdate {
                kind,
                path: staged_setup,
            })
        }
        InstallKind::Msi => {
            let staged_msi = dir.join("staged.msi");
            download_verified_asset(package_url, sums_url, &staged_msi, asset_name)?;
            Ok(StagedUpdate {
                kind,
                path: staged_msi,
            })
        }
    }
}

/// 应用暂存升级包并启动新版本。调用方随后应立即退出。
pub fn apply_update_and_restart(staged: &StagedUpdate) -> Result<()> {
    match staged.kind {
        InstallKind::Portable => replace_exe_and_restart(&staged.path),
        InstallKind::Nsis => {
            // 静默覆盖安装：安装器按 HKCU Uninstall\Craftools 的 InstallLocation 写回原目录并自动启动新版。
            std::process::Command::new(&staged.path)
                .arg("/S")
                .spawn()
                .with_context(|| format!("launch installer {} failed", staged.path.display()))?;
            Ok(())
        }
        InstallKind::Msi => {
            let system_root = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            let msiexec = system_root.join("System32").join("msiexec.exe");
            let log_path = staged.path.with_file_name("msi-update.log");
            std::process::Command::new(&msiexec)
                .arg("/i")
                .arg(&staged.path)
                .arg("/qn")
                .arg("/norestart")
                .arg("/l*v")
                .arg(&log_path)
                .spawn()
                .with_context(|| format!("launch msiexec for {} failed", staged.path.display()))?;
            Ok(())
        }
    }
}

/// 用暂存的新 exe 替换当前 exe 并启动新进程（仅便携版）。
fn replace_exe_and_restart(staged_exe: &Path) -> Result<()> {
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

    fn release_assets(names: &[&str]) -> Vec<serde_json::Value> {
        names
            .iter()
            .map(|n| {
                serde_json::json!({
                    "name": n,
                    "browser_download_url": format!("https://example.com/{n}"),
                })
            })
            .collect()
    }

    #[test]
    fn portable_x64_updater_selects_x64_zip_when_arm64_zip_is_listed_first() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-arm64.msix",
            "Craftools-v0.9.3-win-arm64.zip",
            "Craftools-v0.9.3-win-x64.msix",
            "Craftools-v0.9.3-win-x64.zip",
            "SHA256SUMS-arm64.txt",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("x64"), InstallKind::Portable);
        assert_eq!(
            pkg.as_deref(),
            Some("https://example.com/Craftools-v0.9.3-win-x64.zip")
        );
        assert_eq!(
            sums.as_deref(),
            Some("https://example.com/SHA256SUMS.txt")
        );
    }

    #[test]
    fn portable_arm64_updater_selects_arm64_zip_and_matching_sums_file() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-x64.zip",
            "Craftools-v0.9.3-win-arm64.zip",
            "SHA256SUMS.txt",
            "SHA256SUMS-arm64.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("arm64"), InstallKind::Portable);
        assert_eq!(
            pkg.as_deref(),
            Some("https://example.com/Craftools-v0.9.3-win-arm64.zip")
        );
        assert_eq!(
            sums.as_deref(),
            Some("https://example.com/SHA256SUMS-arm64.txt")
        );
    }

    #[test]
    fn nsis_x64_updater_selects_x64_setup_exe_and_matching_sums_file() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-arm64-setup.exe",
            "Craftools-v0.9.3-win-arm64.zip",
            "Craftools-v0.9.3-win-x64-setup.exe",
            "Craftools-v0.9.3-win-x64.msi",
            "Craftools-v0.9.3-win-x64.zip",
            "SHA256SUMS-arm64.txt",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("x64"), InstallKind::Nsis);
        assert_eq!(
            pkg.as_deref(),
            Some("https://example.com/Craftools-v0.9.3-win-x64-setup.exe")
        );
        assert_eq!(
            sums.as_deref(),
            Some("https://example.com/SHA256SUMS.txt")
        );
    }

    #[test]
    fn msi_x64_updater_selects_x64_msi_and_matching_sums_file() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-arm64.msix",
            "Craftools-v0.9.3-win-x64-setup.exe",
            "Craftools-v0.9.3-win-x64.msix",
            "Craftools-v0.9.3-win-x64.msi",
            "Craftools-v0.9.3-win-x64.zip",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("x64"), InstallKind::Msi);
        assert_eq!(
            pkg.as_deref(),
            Some("https://example.com/Craftools-v0.9.3-win-x64.msi")
        );
        assert_eq!(
            sums.as_deref(),
            Some("https://example.com/SHA256SUMS.txt")
        );
    }

    #[test]
    fn msi_arm64_updater_uses_arm64_msi_and_arm64_sums_file() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-x64.msi",
            "Craftools-v0.9.3-win-arm64.msi",
            "SHA256SUMS.txt",
            "SHA256SUMS-arm64.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("arm64"), InstallKind::Msi);
        assert_eq!(
            pkg.as_deref(),
            Some("https://example.com/Craftools-v0.9.3-win-arm64.msi")
        );
        assert_eq!(
            sums.as_deref(),
            Some("https://example.com/SHA256SUMS-arm64.txt")
        );
    }

    #[test]
    fn nsis_install_without_setup_asset_is_refused_instead_of_falling_back_to_zip() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-x64.msi",
            "Craftools-v0.9.3-win-x64.zip",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("x64"), InstallKind::Nsis);
        assert!(pkg.is_none(), "NSIS install must not fall back to msi/zip");
        assert!(sums.is_some());
    }

    #[test]
    fn msi_install_without_msi_asset_is_refused_instead_of_falling_back_to_setup_exe() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-x64-setup.exe",
            "Craftools-v0.9.3-win-x64.zip",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("x64"), InstallKind::Msi);
        assert!(pkg.is_none(), "MSI install must not fall back to setup.exe/zip");
        assert!(sums.is_some());
    }

    #[test]
    fn portable_x64_update_does_not_fall_back_to_arm64_package() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-arm64.zip",
            "SHA256SUMS-arm64.txt",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("x64"), InstallKind::Portable);
        assert!(pkg.is_none(), "x64 must not select arm64 zip");
        assert!(sums.is_some());
        let (pkg, sums) = select_update_assets(&assets, Some("arm64"), InstallKind::Portable);
        assert_eq!(
            pkg.as_deref(),
            Some("https://example.com/Craftools-v0.9.3-win-arm64.zip")
        );
        assert_eq!(
            sums.as_deref(),
            Some("https://example.com/SHA256SUMS-arm64.txt")
        );
    }

    #[test]
    fn unknown_architecture_refuses_update_instead_of_guessing_asset() {
        let assets = release_assets(&["Craftools-v0.9.3-win-x64.zip", "SHA256SUMS.txt"]);
        let (pkg, sums) = select_update_assets(&assets, None, InstallKind::Portable);
        assert!(pkg.is_none());
        assert!(sums.is_none());
    }

    #[test]
    fn arch_package_without_matching_sums_file_is_refused() {
        let assets = release_assets(&[
            "Craftools-v0.9.3-win-arm64.zip",
            "SHA256SUMS.txt",
        ]);
        let (pkg, sums) = select_update_assets(&assets, Some("arm64"), InstallKind::Portable);
        assert!(pkg.is_some());
        assert!(sums.is_none(), "arm64 must not use x64 SHA256SUMS.txt");
    }

    #[test]
    fn msi_marker_with_matching_install_dir_is_detected_as_msi() {
        let dir = Path::new(r"C:\Users\Kris\AppData\Local\Programs\Craftools");
        let markers = InstallMarkers {
            msi_kind: Some("MSI".to_string()),
            msi_location: Some(r"C:\Users\Kris\AppData\Local\Programs\Craftools".to_string()),
            ..Default::default()
        };
        assert_eq!(classify_install_kind(dir, &markers), InstallKind::Msi);
        let case_insensitive = InstallMarkers {
            msi_kind: Some("msi".to_string()),
            msi_location: Some(
                r#""c:\users\kris\appdata\local\programs\craftools\""#.to_string(),
            ),
            ..Default::default()
        };
        assert_eq!(
            classify_install_kind(dir, &case_insensitive),
            InstallKind::Msi
        );
    }

    #[test]
    fn msi_marker_from_other_directory_does_not_misclassify_portable_copy() {
        let portable_dir = Path::new(r"D:\Tools\Craftools");
        let markers = InstallMarkers {
            msi_kind: Some("MSI".to_string()),
            msi_location: Some(r"C:\Users\Kris\AppData\Local\Programs\Craftools".to_string()),
            ..Default::default()
        };
        assert_eq!(
            classify_install_kind(portable_dir, &markers),
            InstallKind::Portable
        );
    }

    #[test]
    fn nsis_uninstall_registry_matching_dir_is_detected_as_nsis() {
        let dir = Path::new(r"C:\Users\Kris\AppData\Local\Programs\Craftools");
        let markers = InstallMarkers {
            nsis_registered: true,
            nsis_location: Some(r"C:\Users\Kris\AppData\Local\Programs\Craftools".to_string()),
            ..Default::default()
        };
        assert_eq!(classify_install_kind(dir, &markers), InstallKind::Nsis);
    }

    #[test]
    fn legacy_nsis_install_without_location_marker_is_detected_by_uninstaller_file() {
        let dir = Path::new(r"C:\Program Files\Craftools");
        let markers = InstallMarkers {
            nsis_registered: true,
            nsis_uninstaller_present: true,
            ..Default::default()
        };
        assert_eq!(classify_install_kind(dir, &markers), InstallKind::Nsis);
    }

    #[test]
    fn leftover_nsis_marker_for_other_directory_does_not_misclassify_portable_copy() {
        let dir = Path::new(r"D:\Tools\Craftools");
        let markers = InstallMarkers {
            nsis_registered: true,
            nsis_location: Some(r"C:\Users\Kris\AppData\Local\Programs\Craftools".to_string()),
            nsis_uninstaller_present: true,
            ..Default::default()
        };
        assert_eq!(classify_install_kind(dir, &markers), InstallKind::Portable);
    }

    #[test]
    fn portable_copy_without_install_markers_is_detected_as_portable() {
        let dir = Path::new(r"D:\Tools\Craftools");
        let markers = InstallMarkers::default();
        assert_eq!(classify_install_kind(dir, &markers), InstallKind::Portable);
    }

    #[test]
    fn latest_release_page_url_uses_releases_latest_path_without_api() {
        assert_eq!(
            latest_release_page_url_for("KrisShin/Craftools"),
            "https://github.com/KrisShin/Craftools/releases/latest"
        );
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
