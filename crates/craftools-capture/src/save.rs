//! 保存目录/文件名生成等辅助（纯函数部分可单测）。

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use crate::bgra::ImageBuf;

/// 本地时间字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeParts {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// 读取当前本地时间。
pub fn now_parts() -> TimeParts {
    unsafe {
        let st = windows::Win32::System::SystemInformation::GetLocalTime();
        TimeParts {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
            second: st.wSecond,
        }
    }
}

impl TimeParts {
    /// `YYYYMMDD_HHMMSS`
    pub fn stamp(&self) -> String {
        format!(
            "{:04}{:02}{:02}_{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// 截图文件名主体：`Screenshot_YYYYMMDD_HHMMSS`
pub fn screenshot_stem(t: &TimeParts) -> String {
    format!("Screenshot_{}", t.stamp())
}

/// 滚动长截图文件名主体：`LongScreenshot_YYYYMMDD_HHMMSS`
pub fn long_screenshot_stem(t: &TimeParts) -> String {
    format!("LongScreenshot_{}", t.stamp())
}

/// 贴图文件名主体：`Pin_YYYYMMDD_HHMMSS`
pub fn pin_stem(t: &TimeParts) -> String {
    format!("Pin_{}", t.stamp())
}

/// 返回 `dir/<stem>.png`；若已存在则依次尝试 `<stem>_1.png`、`<stem>_2.png` …
pub fn unique_png_path(dir: &Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.png"));
    if !first.exists() {
        return first;
    }
    for i in 1..=9999u32 {
        let p = dir.join(format!("{stem}_{i}.png"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}_{}.png", std::process::id()))
}

/// 把图像保存为 PNG（自动创建目录、避免重名）。
pub fn save_png(dir: &Path, stem: &str, img: &ImageBuf) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("无法创建目录: {}", dir.display()))?;
    let png = img.encode_png()?;
    let path = unique_png_path(dir, stem);
    std::fs::write(&path, &png).with_context(|| format!("写入 PNG 失败: {}", path.display()))?;
    Ok(path)
}

/// 贴图默认保存目录：`%USERPROFILE%\Pictures\Craftools\Screenshots`
pub fn default_pin_dir() -> PathBuf {
    match std::env::var_os("USERPROFILE") {
        Some(p) if !p.is_empty() => PathBuf::from(p).join("Pictures").join("Craftools").join("Screenshots"),
        _ => std::env::temp_dir().join("Craftools").join("Screenshots"),
    }
}

/// 保存贴图：优先 `%USERPROFILE%\Pictures\Craftools\Screenshots`，不可用时降级到临时目录。
pub fn save_pin_png(img: &ImageBuf) -> Result<PathBuf> {
    let stem = pin_stem(&now_parts());
    let dir = default_pin_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(p) = save_png(&dir, &stem, img) {
            return Ok(p);
        }
    }
    let fallback = std::env::temp_dir().join("Craftools").join("Screenshots");
    save_png(&fallback, &stem, img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_format() {
        let t = TimeParts { year: 2026, month: 3, day: 7, hour: 9, minute: 5, second: 42 };
        assert_eq!(t.stamp(), "20260307_090542");
        assert_eq!(screenshot_stem(&t), "Screenshot_20260307_090542");
        assert_eq!(long_screenshot_stem(&t), "LongScreenshot_20260307_090542");
        assert_eq!(pin_stem(&t), "Pin_20260307_090542");
    }

    #[test]
    fn unique_path_and_save_png() {
        let dir = std::env::temp_dir().join(format!("craftools-capture-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = ImageBuf::new_filled(4, 3, [10, 20, 30, 255]);
        let p1 = save_png(&dir, "Shot", &img).unwrap();
        let p2 = save_png(&dir, "Shot", &img).unwrap();
        let p3 = save_png(&dir, "Shot", &img).unwrap();
        assert_eq!(p1.file_name().unwrap().to_str().unwrap(), "Shot.png");
        assert_eq!(p2.file_name().unwrap().to_str().unwrap(), "Shot_1.png");
        assert_eq!(p3.file_name().unwrap().to_str().unwrap(), "Shot_2.png");
        let bytes = std::fs::read(&p1).unwrap();
        let back = crate::bgra::decode_png(&bytes).unwrap();
        assert_eq!(back, img);
        // 也覆盖不存在的子目录自动创建
        let sub = dir.join("nested").join("dir");
        let p4 = save_png(&sub, "X", &img).unwrap();
        assert!(p4.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
