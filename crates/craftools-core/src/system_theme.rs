//! Windows 系统浅色/深色主题与系统强调色探测。
//!
//! 只读取当前用户 `Personalize\AppsUseLightTheme`（Windows 10 1903+ 与 Windows 11
//! 应用主题开关的实际落盘位置）与 `DWM\AccentColor`（Windows 强调色，Win32
//! COLORREF 低字节为 R），不写任何注册表键，也不依赖管理员权限。为什么不
//! 用 `UISettings.ColorValuesChanged`：该 WinRT 事件需要独立线程保持对象存活且对
//! 无包标识的传统 Win32 进程常出现丢事件；项目已有轻量轮询/唤醒通道，读取两个
//! DWORD 的代价远低于维护 COM/WinRT 对象。
//!
//! 读取失败（键缺失、类型不符、权限受限）返回 `None`，由调用方按深色兜底——与历史
//! 默认主题一致，避免在异常环境里突然切成浅色。

use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const APPS_USE_LIGHT_THEME: &str = "AppsUseLightTheme";
const DWM_KEY: &str = r"Software\Microsoft\Windows\DWM";
const DWM_ACCENT_COLOR: &str = "AccentColor";
const EXPLORER_ACCENT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const ACCENT_COLOR_MENU: &str = "AccentColorMenu";

/// 注册表 DWORD 值到主题的纯转换：非零即浅色，零即深色。
pub fn light_theme_from_value(value: u32) -> bool {
    value != 0
}

fn read_hkcu_dword(subkey: &str, value: &str) -> Option<u32> {
    let subkey: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(subkey.as_ptr()),
            windows::core::PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        )
    };
    if status.is_ok() && size == std::mem::size_of::<u32>() as u32 {
        Some(data)
    } else {
        None
    }
}

/// 读取系统应用主题是否处于浅色；注册表不可用时返回 `None`。
pub fn read_apps_use_light_theme() -> Option<bool> {
    read_hkcu_dword(PERSONALIZE_KEY, APPS_USE_LIGHT_THEME).map(light_theme_from_value)
}

/// Win32 COLORREF / 注册表 `AccentColor` DWORD（0xAABBGGRR）到 sRGB：低字节是 R。
pub fn accent_rgb_from_win32_colorref(value: u32) -> [u8; 3] {
    [
        (value & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        ((value >> 16) & 0xFF) as u8,
    ]
}

/// 读取 Windows 当前强调色；优先 DWM\AccentColor（会随“自动取色”更新），
/// 缺失时回退 Explorer\Accent\AccentColorMenu；读取失败返回 `None` 由调用方用品牌蓝兜底。
pub fn read_system_accent_rgb() -> Option<[u8; 3]> {
    read_hkcu_dword(DWM_KEY, DWM_ACCENT_COLOR)
        .or_else(|| read_hkcu_dword(EXPLORER_ACCENT_KEY, ACCENT_COLOR_MENU))
        .map(accent_rgb_from_win32_colorref)
        .filter(|rgb| *rgb != [0, 0, 0])
}

/// 系统应用主题是否为浅色；读取失败按深色处理。
pub fn system_uses_light_theme() -> bool {
    read_apps_use_light_theme().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_dword_nonzero_means_light_theme() {
        assert!(!light_theme_from_value(0));
        assert!(light_theme_from_value(1));
        assert!(light_theme_from_value(0xFFFF_FFFF));
    }

    #[test]
    fn system_theme_probe_is_stable_and_never_panics() {
        let first = read_apps_use_light_theme();
        let second = read_apps_use_light_theme();
        assert_eq!(first, second);
        // 无论键是否存在都应给出确定值，不能因读取失败而 panic。
        let _ = system_uses_light_theme();
    }

    #[test]
    fn win32_colorref_packs_red_low_green_middle_blue_high_and_ignores_alpha() {
        assert_eq!(accent_rgb_from_win32_colorref(0xFF_D4_78_00), [0x00, 0x78, 0xD4]);
        assert_eq!(accent_rgb_from_win32_colorref(0x12_D4_78_00), [0x00, 0x78, 0xD4]);
        assert_eq!(accent_rgb_from_win32_colorref(0x00_00_00_00), [0, 0, 0]);
    }

    #[test]
    fn system_accent_probe_is_stable_and_never_panics() {
        let first = read_system_accent_rgb();
        let second = read_system_accent_rgb();
        assert_eq!(first, second);
        if let Some(rgb) = first {
            assert_ne!(rgb, [0, 0, 0], "注册表 0 应被视为无效强调色");
        }
    }
}
