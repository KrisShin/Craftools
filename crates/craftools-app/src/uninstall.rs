//! 应用「卸载」的官方通道解析与执行：
//! - Win32 应用：在后台加载应用列表时读取 HKCU/HKLM 的 Uninstall 注册表项，按快捷方式目标、
//!   安装目录、DisplayIcon、卸载器所在目录匹配官方卸载程序；匹配不到或多重歧义时不提供卸载。
//! - 打包应用（AUMID/MSIX/Store）：与系统设置「应用和功能」一致，使用 Windows
//!   `PackageManager.RemovePackageAsync` 按包全名卸载当前用户的包；系统签名（System）包不提供卸载。
//!
//! 本模块只解析并调用官方卸载入口，不自行删除任何程序文件；卸载目录清理由应用自带卸载器
//! 或 Windows 部署服务完成。

use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Management::Deployment::PackageManager;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD,
};

const UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_WOW6432_SUBKEY: &str =
    r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

/// 一条注册表卸载项中与匹配相关的字段（已展开环境变量并去除首尾空白）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UninstallEntry {
    pub display_name: String,
    pub uninstall_string: String,
    pub install_location: String,
    pub display_icon: String,
}

/// 作用域内初始化 COM STA；Drop 时配对反初始化。
struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 展开 `%VAR%` 形式的环境变量；未定义的变量原样保留，避免破坏 MsiExec 等命令行。
fn expand_env_vars(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let var = &after[..end];
        if !var.is_empty() {
            if let Ok(value) = std::env::var(var) {
                out.push_str(&value);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('%');
        out.push_str(var);
        out.push('%');
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// 读取当前用户与机器上已注册的 Win32 卸载项（只读注册表，不写任何键）。
pub fn load_uninstall_entries() -> Vec<UninstallEntry> {
    let mut out = Vec::new();
    unsafe {
        collect_uninstall_root(HKEY_CURRENT_USER, UNINSTALL_SUBKEY, &mut out);
        collect_uninstall_root(HKEY_LOCAL_MACHINE, UNINSTALL_SUBKEY, &mut out);
        collect_uninstall_root(HKEY_LOCAL_MACHINE, UNINSTALL_WOW6432_SUBKEY, &mut out);
    }
    out
}

unsafe fn collect_uninstall_root(root: HKEY, subkey: &str, out: &mut Vec<UninstallEntry>) {
    let subkey_w = wide_null(subkey);
    let mut key = HKEY::default();
    if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_READ, &mut key).is_err() {
        return;
    }
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let status = RegEnumKeyExW(
            key,
            index,
            PWSTR(name_buf.as_mut_ptr()),
            &mut name_len,
            None,
            PWSTR::null(),
            None,
            None,
        );
        if status != ERROR_SUCCESS {
            break;
        }
        index += 1;
        let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        if let Some(entry) = read_uninstall_entry(key, &name) {
            out.push(entry);
        }
    }
    let _ = RegCloseKey(key);
}

unsafe fn read_uninstall_entry(parent: HKEY, subkey: &str) -> Option<UninstallEntry> {
    let subkey_w = wide_null(subkey);
    let mut key = HKEY::default();
    if RegOpenKeyExW(parent, PCWSTR(subkey_w.as_ptr()), 0, KEY_READ, &mut key).is_err() {
        return None;
    }
    let system_component = read_dword_value(key, "SystemComponent").unwrap_or(0) != 0;
    let display_name = read_string_value(key, "DisplayName").unwrap_or_default();
    let uninstall_string = read_string_value(key, "UninstallString").unwrap_or_default();
    let install_location = read_string_value(key, "InstallLocation").unwrap_or_default();
    let display_icon = read_string_value(key, "DisplayIcon").unwrap_or_default();
    let release_type = read_string_value(key, "ReleaseType").unwrap_or_default();
    let parent_key = read_string_value(key, "ParentKeyName").unwrap_or_default();
    let _ = RegCloseKey(key);

    if system_component
        || !parent_key.trim().is_empty()
        || is_update_release(&release_type)
        || uninstall_string.trim().is_empty()
        || display_name.trim().is_empty()
    {
        return None;
    }
    Some(UninstallEntry {
        display_name: display_name.trim().to_string(),
        uninstall_string: expand_env_vars(uninstall_string.trim()),
        install_location: expand_env_vars(install_location.trim()),
        display_icon: expand_env_vars(display_icon.trim()),
    })
}

fn is_update_release(release_type: &str) -> bool {
    let lower = release_type.to_ascii_lowercase();
    lower.contains("update") || lower.contains("hotfix")
}

unsafe fn read_string_value(key: HKEY, name: &str) -> Option<String> {
    let name_w = wide_null(name);
    let mut size = 0u32;
    let status = RegQueryValueExW(
        key,
        PCWSTR(name_w.as_ptr()),
        None,
        None,
        None,
        Some(&mut size),
    );
    if status.is_err() || size == 0 {
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    let status = RegQueryValueExW(
        key,
        PCWSTR(name_w.as_ptr()),
        None,
        None,
        Some(buffer.as_mut_ptr()),
        Some(&mut size),
    );
    if status.is_err() {
        return None;
    }
    let units: Vec<u16> = buffer[..size as usize]
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    Some(String::from_utf16_lossy(&units[..end]))
}

unsafe fn read_dword_value(key: HKEY, name: &str) -> Option<u32> {
    let name_w = wide_null(name);
    let mut value_type = REG_DWORD;
    let mut size = 4u32;
    let mut buffer = [0u8; 4];
    let status = RegQueryValueExW(
        key,
        PCWSTR(name_w.as_ptr()),
        None,
        Some(&mut value_type),
        Some(buffer.as_mut_ptr()),
        Some(&mut size),
    );
    if status.is_err() || value_type != REG_DWORD || size < 4 {
        return None;
    }
    Some(u32::from_le_bytes(buffer))
}

/// 去掉引号、统一斜杠并转小写，便于比较安装路径。
fn normalize_path(raw: &str) -> String {
    raw.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn display_icon_path(raw: &str) -> Option<String> {
    let first = raw.split(',').next().unwrap_or(raw).trim().trim_matches('"');
    if first.is_empty() {
        None
    } else {
        Some(normalize_path(first))
    }
}

fn normalize_display_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// 安装目录是否为系统/程序共享根目录（`C:\Windows`、`C:\Program Files` 等），
/// 这类目录不能用来判断应用归属，否则 System32 下的任意程序都会匹配到别的卸载项。
fn is_shared_system_dir(path: &str) -> bool {
    let lower = normalize_path(path);
    let trimmed = lower.trim_end_matches('\\');
    if trimmed.is_empty() || trimmed.len() <= 3 {
        return true;
    }
    let parts: Vec<&str> = trimmed.split('\\').collect();
    matches!(
        parts.as_slice(),
        [_, "windows" | "program files" | "program files (x86)" | "programdata"]
            | [_, "windows", "system32" | "syswow64" | "winsxs"]
    )
}

fn looks_like_uninstaller_program(program: &str) -> bool {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name.contains("uninstall") || name.contains("unins")
}

/// 计算卸载项与应用的路径匹配分；0 表示不匹配。分值越大越可信。
fn entry_path_score(entry: &UninstallEntry, target: &str) -> u8 {
    let target = normalize_path(target);
    let mut best = 0u8;

    if let Some(icon) = display_icon_path(&entry.display_icon) {
        if icon == target {
            best = best.max(100);
        } else if let (Some(icon_parent), Some(target_parent)) =
            (Path::new(&icon).parent(), Path::new(&target).parent())
        {
            let icon_parent_str = icon_parent.to_string_lossy();
            if icon_parent.as_os_str().len() > 3
                && icon_parent == target_parent
                && !is_shared_system_dir(&icon_parent_str)
            {
                best = best.max(70);
            }
        }
    }

    let install = normalize_path(&entry.install_location);
    if !install.is_empty() && !is_shared_system_dir(&install) {
        let prefix = format!("{install}\\");
        if target == install || target.starts_with(&prefix) {
            best = best.max(90);
        }
    }

    if let Some((program, _)) = crate::winutil::split_command_line_program(&entry.uninstall_string)
    {
        let program = normalize_path(&program);
        if program == target {
            best = best.max(95);
        } else if looks_like_uninstaller_program(&program) {
            if let (Some(program_parent), Some(target_parent)) =
                (Path::new(&program).parent(), Path::new(&target).parent())
            {
                let target_parent_str = target_parent.to_string_lossy();
                if program_parent.as_os_str().len() > 3
                    && program_parent == target_parent
                    && !is_shared_system_dir(&target_parent_str)
                {
                    best = best.max(80);
                }
            }
        }
    }
    best
}

/// 在已读取的卸载项中为应用挑选官方卸载命令。
/// 优先使用路径强匹配（多候选取最高分）；没有路径匹配时才要求 DisplayName 与快捷方式名
/// 完全一致且唯一，避免同名或相近名称导致误卸载其它应用。
pub fn match_uninstall_command(
    app_name: &str,
    target: Option<&Path>,
    entries: &[UninstallEntry],
) -> Option<String> {
    if let Some(target) = target {
        let target_str = target.to_string_lossy();
        let mut best: Option<(u8, &str)> = None;
        for entry in entries {
            if entry.uninstall_string.trim().is_empty() {
                continue;
            }
            let score = entry_path_score(entry, &target_str);
            if score > 0 && best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, entry.uninstall_string.trim()));
            }
        }
        if let Some((_, command)) = best {
            return Some(command.to_string());
        }
    }
    let wanted = normalize_display_name(app_name);
    if wanted.is_empty() {
        return None;
    }
    let matches: Vec<&UninstallEntry> = entries
        .iter()
        .filter(|entry| {
            !entry.uninstall_string.trim().is_empty()
                && normalize_display_name(&entry.display_name) == wanted
        })
        .collect();
    if matches.len() == 1 {
        Some(matches[0].uninstall_string.trim().to_string())
    } else {
        None
    }
}

/// 解析应用快捷方式/可执行文件对应的注册表卸载命令；打包应用与无法解析的入口返回 None。
pub fn resolve_win32_uninstall(
    name: &str,
    path: &Path,
    entries: &[UninstallEntry],
) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let target: Option<PathBuf> = match ext.as_deref() {
        Some("lnk") => crate::launcher::shortcut_target_path(path),
        Some("exe") => Some(path.to_path_buf()),
        _ => None,
    };
    match_uninstall_command(name, target.as_deref(), entries)
}

/// 查询当前用户可卸载（非系统签名、非框架/资源包）的打包应用包族名（小写）。
/// 枚举失败时返回空集合（不提供打包应用卸载入口，避免展示不可用能力）。
pub fn removable_packaged_families() -> HashSet<String> {
    let _com = ComGuard::new();
    let mut out = HashSet::new();
    let Ok(manager) = PackageManager::new() else {
        return out;
    };
    // FindPackages() / FindPackagesByPackageFamilyName 需要管理员权限（普通用户返回 0x80070005）；
    // 传空 SecurityId 的 FindPackagesByUserSecurityId 返回当前用户自己的包，无需提权。
    let Ok(packages) = manager.FindPackagesByUserSecurityId(&HSTRING::from("")) else {
        return out;
    };
    let Ok(iter) = packages.First() else {
        return out;
    };
    loop {
        let Ok(package) = iter.Current() else {
            break;
        };
        let is_resource = package.IsResourcePackage().unwrap_or(false);
        let is_framework = package.IsFramework().unwrap_or(false);
        if !is_resource && !is_framework {
            if let (Ok(family), Ok(signature)) = (
                package.Id().and_then(|id| id.FamilyName()),
                package.SignatureKind(),
            ) {
                if signature != windows::ApplicationModel::PackageSignatureKind::System {
                    let family = family.to_string_lossy();
                    if !family.is_empty() {
                        out.insert(family.to_ascii_lowercase());
                    }
                }
            }
        }
        if !iter.MoveNext().unwrap_or(false) {
            break;
        }
    }
    out
}

/// 通过 PackageManager 官方通道卸载当前用户的打包应用（按包族名定位主包全名）。
pub fn remove_packaged_app(family: &str) -> Result<()> {
    let _com = ComGuard::new();
    let manager = PackageManager::new().context("创建 PackageManager 失败")?;
    // 与 removable_packaged_families 一致：按当前用户枚举（空 SecurityId），普通用户无需管理员权限。
    let packages = manager
        .FindPackagesByUserSecurityId(&HSTRING::from(""))
        .context("查询已安装应用包失败")?;
    let iter = packages.First().context("枚举应用包失败")?;
    let wanted = family.to_ascii_lowercase();
    let mut chosen: Option<(bool, String)> = None;
    loop {
        let Ok(package) = iter.Current() else {
            break;
        };
        let id = package.Id().ok();
        let package_family = id
            .as_ref()
            .and_then(|id| id.FamilyName().ok())
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        if package_family.eq_ignore_ascii_case(&wanted) {
            let is_main = !package.IsResourcePackage().unwrap_or(false)
                && !package.IsFramework().unwrap_or(false)
                && !package.IsBundle().unwrap_or(false);
            let full_name = id
                .as_ref()
                .and_then(|id| id.FullName().ok())
                .map(|name| name.to_string_lossy())
                .unwrap_or_default();
            if !full_name.is_empty()
                && chosen
                    .as_ref()
                    .is_none_or(|(current_main, _)| is_main && !*current_main)
            {
                chosen = Some((is_main, full_name));
            }
        }
        if !iter.MoveNext().unwrap_or(false) {
            break;
        }
    }
    let (_, full_name) = chosen.ok_or_else(|| anyhow!("未找到已安装的应用包"))?;
    let operation = manager
        .RemovePackageAsync(&HSTRING::from(full_name))
        .context("请求卸载应用包失败")?;
    let mut elapsed_ms = 0u32;
    loop {
        match operation.Status().ok().map(|status| status.0) {
            Some(1) => break,
            Some(0) => {
                if elapsed_ms >= 60_000 {
                    bail!("卸载超时（应用包可能仍被占用）");
                }
                std::thread::sleep(Duration::from_millis(50));
                elapsed_ms += 50;
            }
            Some(2) => bail!("卸载已取消"),
            Some(_) => bail!("卸载失败"),
            None => bail!("无法读取卸载状态"),
        }
    }
    let result = operation.GetResults().context("等待卸载结果失败")?;
    let code = result.ExtendedErrorCode().unwrap_or(HRESULT(0));
    if code.0 != 0 {
        let text = result
            .ErrorText()
            .map(|text| text.to_string_lossy())
            .unwrap_or_default();
        let detail = text.trim();
        if detail.is_empty() {
            bail!("卸载失败 (HRESULT 0x{:08X})", code.0 as u32);
        }
        bail!("卸载失败 (HRESULT 0x{:08X}): {detail}", code.0 as u32);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, uninstall: &str, location: &str, icon: &str) -> UninstallEntry {
        UninstallEntry {
            display_name: name.to_string(),
            uninstall_string: uninstall.to_string(),
            install_location: location.to_string(),
            display_icon: icon.to_string(),
        }
    }

    #[test]
    fn install_location_match_prefers_official_uninstaller_over_ambiguous_names() {
        let entries = vec![
            entry("Same Name", r"C:\Other\uninstall.exe", r"C:\Other", ""),
            entry(
                "Demo App",
                r#""C:\Program Files\Demo\uninstall.exe" /allusers"#,
                r"C:\Program Files\Demo",
                r"C:\Program Files\Demo\demo.exe,0",
            ),
        ];
        let target = PathBuf::from(r"C:\Program Files\Demo\app.exe");
        let cmd = match_uninstall_command("Same Name", Some(&target), &entries).unwrap();
        assert_eq!(cmd, r#""C:\Program Files\Demo\uninstall.exe" /allusers"#);
    }

    #[test]
    fn display_icon_exact_target_wins_over_install_location_score() {
        let entries = vec![
            entry("A", r"C:\A\uninstall.exe", r"C:\Program Files", ""),
            entry(
                "B",
                r"C:\B\uninstall.exe",
                "",
                r"C:\Apps\Tool\tool.exe,0",
            ),
        ];
        let target = PathBuf::from(r"C:\Apps\Tool\tool.exe");
        assert_eq!(
            match_uninstall_command("anything", Some(&target), &entries).as_deref(),
            Some(r"C:\B\uninstall.exe")
        );
    }

    #[test]
    fn uninstaller_in_same_directory_is_matched_when_no_other_path_info() {
        let entries = vec![entry(
            "Tool",
            r#""C:\Apps\Tool\unins000.exe""#,
            "",
            "",
        )];
        let target = PathBuf::from(r"C:\Apps\Tool\tool.exe");
        assert_eq!(
            match_uninstall_command("Tool", Some(&target), &entries).as_deref(),
            Some(r#""C:\Apps\Tool\unins000.exe""#)
        );
    }

    #[test]
    fn unique_display_name_is_used_only_as_fallback() {
        let entries = vec![entry("Demo App", r"C:\Demo\uninstall.exe", "", "")];
        assert_eq!(
            match_uninstall_command("Demo App", None, &entries).as_deref(),
            Some(r"C:\Demo\uninstall.exe")
        );
        let duplicates = vec![
            entry("Demo App", r"C:\Demo1\uninstall.exe", "", ""),
            entry("demo  app", r"C:\Demo2\uninstall.exe", "", ""),
        ];
        assert_eq!(match_uninstall_command("Demo App", None, &duplicates), None);
    }

    #[test]
    fn system_shared_directories_never_match_unrelated_uninstall_entries() {
        let entries = vec![
            entry(
                "NVIDIA 图形驱动程序",
                r#""C:\WINDOWS\SysWOW64\RunDll32.EXE" "C:\Program Files\NVIDIA\NVI2.DLL",UninstallPackage Display.Driver"#,
                r"C:\Program Files\NVIDIA Corporation\Installer2\Display.Driver",
                r"C:\Program Files\NVIDIA Corporation\Installer2\InstallerCore\NVI2.dll,0",
            ),
            entry(
                "Remote Desktop",
                r#""C:\Windows\System32\mstsc.exe" /uninstall"#,
                r"C:\Windows\System32",
                r"C:\Windows\System32\mstsc.exe,0",
            ),
        ];
        let syswow = PathBuf::from(r"C:\Windows\SysWOW64\appverif.exe");
        assert_eq!(match_uninstall_command("appverif", Some(&syswow), &entries), None);
        let system32 = PathBuf::from(r"C:\Windows\System32\appverif.exe");
        assert_eq!(match_uninstall_command("appverif", Some(&system32), &entries), None);
        let generic_same_dir = vec![entry(
            "Other Tool",
            r"C:\Apps\Tool\helper.exe",
            "",
            "",
        )];
        let target = PathBuf::from(r"C:\Apps\Tool\app.exe");
        assert_eq!(match_uninstall_command("Tool", Some(&target), &generic_same_dir), None);
    }

    #[test]
    fn missing_uninstall_string_entry_never_matches() {
        let entries = vec![entry("Demo App", "", r"C:\Apps\Demo", "")];
        let target = PathBuf::from(r"C:\Apps\Demo\app.exe");
        assert_eq!(match_uninstall_command("Demo App", Some(&target), &entries), None);
    }

    #[test]
    fn env_vars_are_expanded_and_unknown_vars_stay_untouched() {
        let value = r"%SystemRoot%\uninstall.exe";
        let expanded = expand_env_vars(value);
        assert!(!expanded.contains("%SystemRoot%"));
        assert!(expanded.ends_with(r"\uninstall.exe"));
        assert_eq!(
            expand_env_vars("%CRAFTOOLS_UNKNOWN_VAR_XYZ%\\u.exe"),
            "%CRAFTOOLS_UNKNOWN_VAR_XYZ%\\u.exe"
        );
    }
}
