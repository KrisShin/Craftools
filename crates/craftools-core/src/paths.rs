use std::path::{Path, PathBuf};

/// 根数据目录：`%LOCALAPPDATA%\Craftools`
pub fn data_dir() -> PathBuf {
    base_data_dir().join("Craftools")
}

fn base_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// 旧版项目名为 `Tools10`，数据目录为 `%LOCALAPPDATA%\Tools10`。
/// 首次启动 Craftools 时把旧目录迁移到新目录，保留配置、索引、组件包与书签。
/// 新目录已存在且含用户数据（配置/索引/组件包/更新缓存/笔记）时不做覆盖，避免丢数据；
/// 若新目录只有零散文件（例如测试或早期运行留下的 `logs`），仅搬迁旧目录中缺失的顶层项。
/// 重命名失败（如文件被占用）时退回递归复制，旧目录保留。
pub fn migrate_legacy_data_dir() -> bool {
    migrate_legacy_in(&base_data_dir())
}

fn has_user_data(dir: &Path) -> bool {
    ["config", "index", "packs", "update", "notes.json"]
        .iter()
        .any(|name| dir.join(name).exists())
}

fn migrate_legacy_in(base: &Path) -> bool {
    let old = base.join("Tools10");
    let new = base.join("Craftools");
    if !old.is_dir() {
        return false;
    }
    if !new.exists() {
        if std::fs::rename(&old, &new).is_ok() {
            return true;
        }
        if copy_dir_recursive(&old, &new).is_err() {
            return false;
        }
        // 复制成功但旧目录删除失败时保留旧目录，下次启动新目录已存在不会重复迁移。
        let _ = std::fs::remove_dir_all(&old);
        return true;
    }
    if has_user_data(&new) {
        return false;
    }
    let mut migrated = false;
    if let Ok(entries) = std::fs::read_dir(&old) {
        for entry in entries.flatten() {
            let target = new.join(entry.file_name());
            if target.exists() {
                continue;
            }
            let src = entry.path();
            if std::fs::rename(&src, &target).is_ok() {
                migrated = true;
            } else if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if copy_dir_recursive(&src, &target).is_ok() {
                    let _ = std::fs::remove_dir_all(&src);
                    migrated = true;
                }
            } else if std::fs::copy(&src, &target).is_ok() {
                let _ = std::fs::remove_file(&src);
                migrated = true;
            }
        }
    }
    if std::fs::read_dir(&old).map(|mut it| it.next().is_none()).unwrap_or(false) {
        let _ = std::fs::remove_dir_all(&old);
    }
    migrated
}

fn copy_dir_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

pub fn config_dir() -> PathBuf {
    data_dir().join("config")
}

pub fn index_dir() -> PathBuf {
    data_dir().join("index")
}

pub fn packs_dir() -> PathBuf {
    data_dir().join("packs")
}

/// MSIX 包内置组件包目录：安装包根目录下的 `Packs/`（与 `Craftools.exe` 同级）。
///
/// 只有从 `...\WindowsApps\...` 运行且 `Packs/` 实际存在时才返回 `Some`：
/// 这样商店版可把 ONNX Runtime 与模型随包分发、以只读方式直接使用；
/// NSIS/MSI/便携版没有该目录，继续使用 `%LOCALAPPDATA%\Craftools\packs` 的按需安装行为。
pub fn bundled_packs_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    bundled_packs_dir_for_exe(&exe)
}

fn bundled_packs_dir_for_exe(exe: &Path) -> Option<PathBuf> {
    if !crate::autostart::path_is_packaged(exe) {
        return None;
    }
    let dir = exe.parent()?.join("Packs");
    dir.is_dir().then_some(dir)
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

pub fn update_dir() -> PathBuf {
    data_dir().join("update")
}

/// 局域网互传的本地数据目录（自签证书/私钥等）。
pub fn drop_data_dir() -> PathBuf {
    data_dir().join("drop")
}

fn user_profile() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(data_dir)
}

pub fn default_screenshot_dir() -> PathBuf {
    user_profile().join("Pictures").join("Craftools").join("Screenshots")
}

pub fn default_recording_dir() -> PathBuf {
    user_profile().join("Videos").join("Craftools").join("Recordings")
}

/// 局域网互传默认接收目录。
pub fn default_drop_receive_dir() -> PathBuf {
    user_profile().join("Downloads").join("Craftools")
}

/// 确保目录存在后返回它。
pub fn ensure_dir(p: &std::path::Path) -> PathBuf {
    let _ = std::fs::create_dir_all(p);
    p.to_path_buf()
}

/// 当前 Unix 秒。
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "craftools-paths-{tag}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn legacy_tools10_data_dir_is_migrated_to_craftools_on_first_start() {
        let base = temp_base("migrate");
        let old = base.join("Tools10");
        std::fs::create_dir_all(old.join("config")).unwrap();
        std::fs::write(old.join("config").join("config.json"), b"{\"theme\":\"dark\"}").unwrap();

        assert!(migrate_legacy_in(&base));
        assert!(!old.exists());
        assert_eq!(
            std::fs::read(base.join("Craftools").join("config").join("config.json")).unwrap(),
            b"{\"theme\":\"dark\"}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn existing_craftools_data_dir_is_not_overwritten_by_legacy_dir() {
        let base = temp_base("keep");
        let old = base.join("Tools10");
        let new = base.join("Craftools");
        std::fs::create_dir_all(old.join("config")).unwrap();
        std::fs::write(old.join("config").join("config.json"), b"old").unwrap();
        std::fs::create_dir_all(new.join("config")).unwrap();
        std::fs::write(new.join("config").join("config.json"), b"new").unwrap();

        assert!(!migrate_legacy_in(&base));
        assert_eq!(
            std::fs::read(new.join("config").join("config.json")).unwrap(),
            b"new"
        );
        assert!(old.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn incidental_new_dir_without_user_data_still_merges_legacy_data() {
        let base = temp_base("merge");
        let old = base.join("Tools10");
        let new = base.join("Craftools");
        std::fs::create_dir_all(old.join("config")).unwrap();
        std::fs::write(old.join("config").join("config.json"), b"legacy").unwrap();
        std::fs::create_dir_all(new.join("logs")).unwrap();
        std::fs::write(new.join("logs").join("craftools.log"), b"log").unwrap();

        assert!(migrate_legacy_in(&base));
        assert_eq!(
            std::fs::read(new.join("config").join("config.json")).unwrap(),
            b"legacy"
        );
        assert_eq!(std::fs::read(new.join("logs").join("craftools.log")).unwrap(), b"log");
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bundled_packs_dir_is_only_exposed_for_packaged_exe_with_packs_folder() {
        let base = temp_base("bundledpacks");
        let package_root = base.join("WindowsApps").join("KrisLyu.Craftools_test");
        let packs = package_root.join("Packs");
        std::fs::create_dir_all(&packs).unwrap();
        let packaged_exe = package_root.join("Craftools.exe");
        assert_eq!(bundled_packs_dir_for_exe(&packaged_exe), Some(packs.clone()));

        let unpackaged_root = base.join("Programs").join("Craftools");
        std::fs::create_dir_all(unpackaged_root.join("Packs")).unwrap();
        let unpackaged_exe = unpackaged_root.join("Craftools.exe");
        assert_eq!(bundled_packs_dir_for_exe(&unpackaged_exe), None);

        std::fs::remove_dir_all(&packs).unwrap();
        assert_eq!(bundled_packs_dir_for_exe(&packaged_exe), None);
        let _ = std::fs::remove_dir_all(&base);
    }
}
