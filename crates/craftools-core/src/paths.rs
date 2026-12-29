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
