//! 跨线程主题同步：应用主循环（egui/托盘/热键）与独立线程运行的原生窗口共享当前
//! 解析后的主题（深色/浅色、液态玻璃是否可用、是否需要 DWM 亚克力、Windows 系统强调色）。
//!
//! 为什么不在原生窗口里各自轮询注册表：托盘/热键线程已经唤醒应用事件循环，系统主题
//! 监听只保留一处，避免多个窗口对同一注册表键轮询产生相位差；原生窗口每帧读取几个
//! 原子量即可判断是否需要重建调色板与更新 DWM 属性，代价可忽略。强调色打包成 u32
//! （`u32::MAX` 表示未读取到，回退品牌蓝），避免锁或每秒分配。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use crate::palette::{Palette, ThemeMode};

/// 某一时刻解析后的主题快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeSnapshot {
    pub mode: ThemeMode,
    pub liquid: bool,
    pub backdrop: bool,
    /// Windows 系统强调色的 sRGB 分量；`None` 时使用品牌蓝默认调色板。
    pub accent: Option<[u8; 3]>,
    /// 背景不透明度偏好（0–100，50 为默认基准）。
    pub glass_opacity: u8,
    /// 背景模糊强度偏好（0–100，0 关闭，1–100 逐级增强磨砂模糊）。
    pub glass_blur: u8,
}

impl ThemeSnapshot {
    pub fn is_dark(self) -> bool {
        self.mode == ThemeMode::Dark
    }

    /// 按当前快照构建调色板。Ember 使用固定的珊瑚橙 → 琥珀金品牌强调色，
    /// 不再被 Windows 系统强调色覆盖，保证深浅主题与设计稿观感一致。
    pub fn palette(self) -> Palette {
        Palette::for_mode(self.mode)
            .with_liquid(self.liquid)
            .with_glass_tuning(self.glass_opacity)
            .with_glass_blur(self.glass_blur)
    }
}

/// 线程安全的应用主题同步槽。写入由应用主线程完成，原生窗口线程只读。
#[derive(Debug)]
pub struct ThemeSync {
    /// 0 = 深色，1 = 浅色。
    mode: AtomicU8,
    liquid: AtomicBool,
    backdrop: AtomicBool,
    /// 打包的 sRGB 强调色；`NO_ACCENT` 表示未读取到。
    accent: AtomicU32,
    glass_opacity: AtomicU8,
    glass_blur: AtomicU8,
}

/// 打包哨兵：合法 RGB 只占低 24 位（含黑色 0），不会与全 1 冲突。
const NO_ACCENT: u32 = u32::MAX;

impl ThemeSync {
    pub fn new(mode: ThemeMode, liquid: bool, backdrop: bool) -> Self {
        Self::new_with_accent(mode, liquid, backdrop, None)
    }

    pub fn new_with_accent(
        mode: ThemeMode,
        liquid: bool,
        backdrop: bool,
        accent: Option<[u8; 3]>,
    ) -> Self {
        Self {
            mode: AtomicU8::new(mode_to_u8(mode)),
            liquid: AtomicBool::new(liquid),
            backdrop: AtomicBool::new(backdrop),
            accent: AtomicU32::new(accent_to_u32(accent)),
            glass_opacity: AtomicU8::new(50),
            glass_blur: AtomicU8::new(60),
        }
    }

    pub fn snapshot(&self) -> ThemeSnapshot {
        ThemeSnapshot {
            mode: u8_to_mode(self.mode.load(Ordering::Relaxed)),
            liquid: self.liquid.load(Ordering::Relaxed),
            backdrop: self.backdrop.load(Ordering::Relaxed),
            accent: u32_to_accent(self.accent.load(Ordering::Relaxed)),
            glass_opacity: self.glass_opacity.load(Ordering::Relaxed).min(100),
            glass_blur: self.glass_blur.load(Ordering::Relaxed).min(100),
        }
    }

    /// 更新模式/玻璃开关，保留当前已同步的系统强调色。
    pub fn set(&self, mode: ThemeMode, liquid: bool, backdrop: bool) {
        self.mode.store(mode_to_u8(mode), Ordering::Relaxed);
        self.liquid.store(liquid, Ordering::Relaxed);
        self.backdrop.store(backdrop, Ordering::Relaxed);
    }

    /// 一次性更新全部主题字段（包括强调色），供应用跟随系统主题/强调色时使用。
    pub fn set_with_accent(
        &self,
        mode: ThemeMode,
        liquid: bool,
        backdrop: bool,
        accent: Option<[u8; 3]>,
    ) {
        self.set(mode, liquid, backdrop);
        self.accent.store(accent_to_u32(accent), Ordering::Relaxed);
    }

    pub fn set_mode(&self, mode: ThemeMode) {
        self.mode.store(mode_to_u8(mode), Ordering::Relaxed);
    }

    /// 更新背景不透明度与模糊强度偏好（0–100），保留其余主题字段。
    pub fn set_glass_tuning(&self, opacity: u8, blur: u8) {
        self.glass_opacity.store(opacity.min(100), Ordering::Relaxed);
        self.glass_blur.store(blur.min(100), Ordering::Relaxed);
    }
}

fn mode_to_u8(mode: ThemeMode) -> u8 {
    match mode {
        ThemeMode::Dark => 0,
        ThemeMode::Light => 1,
    }
}

fn u8_to_mode(v: u8) -> ThemeMode {
    if v == 1 {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    }
}

fn accent_to_u32(accent: Option<[u8; 3]>) -> u32 {
    match accent {
        None => NO_ACCENT,
        Some([r, g, b]) => ((r as u32) << 16) | ((g as u32) << 8) | b as u32,
    }
}

fn u32_to_accent(v: u32) -> Option<[u8; 3]> {
    if v == NO_ACCENT {
        None
    } else {
        Some([((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_sync_round_trips_mode_and_liquid_flags_across_threads() {
        let sync = std::sync::Arc::new(ThemeSync::new(ThemeMode::Dark, true, true));
        let reader = {
            let sync = std::sync::Arc::clone(&sync);
            std::thread::spawn(move || {
                let snap = sync.snapshot();
                (snap.is_dark(), snap.liquid, snap.backdrop)
            })
        };
        let (dark, liquid, backdrop) = reader.join().unwrap();
        assert!(dark && liquid && backdrop);

        sync.set(ThemeMode::Light, false, false);
        let snap = sync.snapshot();
        assert_eq!(snap.mode, ThemeMode::Light);
        assert!(!snap.is_dark());
        assert!(!snap.liquid);
        assert!(!snap.backdrop);
        // 浅色 + 毛玻璃兜底的调色板必须与直接构建一致。
        let palette = snap.palette();
        assert!(!palette.is_dark());
        assert!(!palette.liquid);
    }

    #[test]
    fn theme_sync_mode_only_update_preserves_liquid_and_backdrop() {
        let sync = ThemeSync::new(ThemeMode::Dark, true, true);
        sync.set_mode(ThemeMode::Light);
        let snap = sync.snapshot();
        assert_eq!(snap.mode, ThemeMode::Light);
        assert!(snap.liquid);
        assert!(snap.backdrop);
    }

    #[test]
    fn ember_brand_palette_is_not_overridden_by_system_accent() {
        let sync = std::sync::Arc::new(ThemeSync::new_with_accent(
            ThemeMode::Light,
            true,
            true,
            Some([0, 120, 212]),
        ));
        let snapshot = std::sync::Arc::clone(&sync);
        let accent = std::thread::spawn(move || snapshot.snapshot().accent)
            .join()
            .unwrap();
        assert_eq!(accent, Some([0, 120, 212]));
        let palette = sync.snapshot().palette();
        assert_eq!(
            palette.accent,
            crate::color::Color::from_rgb(255, 112, 80),
            "界面强调色应固定为 Ember 珊瑚橙，而不是被系统强调色替换"
        );
        assert_eq!(palette.accent2, crate::color::Color::from_rgb(255, 186, 80));

        sync.set_with_accent(ThemeMode::Dark, true, true, Some([255, 255, 0]));
        let snap = sync.snapshot();
        assert_eq!(snap.accent, Some([255, 255, 0]));
        assert_eq!(snap.mode, ThemeMode::Dark);
        assert_eq!(snap.palette().accent, palette.accent, "切换深浅主题仍共享同一品牌强调色");

        sync.set(ThemeMode::Light, false, false);
        assert_eq!(sync.snapshot().accent, Some([255, 255, 0]), "set 保留强调色");
        sync.set_with_accent(ThemeMode::Light, false, false, None);
        assert_eq!(sync.snapshot().accent, None);
    }

    #[test]
    fn theme_sync_carries_glass_tuning_and_applies_it_to_palette() {
        let sync = ThemeSync::new(ThemeMode::Dark, true, true);
        sync.set_glass_tuning(10, 30);
        let snap = sync.snapshot();
        assert_eq!((snap.glass_opacity, snap.glass_blur), (10, 30));
        let p = snap.palette();
        assert_eq!(p.glass_opacity, 10);
        assert_eq!(p.glass_blur, 30);
        let default = Palette::dark();
        assert!(p.glass.window.top.a < default.glass.window.top.a);
        let heavy = ThemeSync::new(ThemeMode::Dark, true, true);
        heavy.set_glass_tuning(10, 90);
        let heavy_palette = heavy.snapshot().palette();
        assert_eq!(heavy_palette.glass_blur, 90);
        assert_eq!(heavy_palette.glass.window.top, p.glass.window.top, "模糊只改变底层背景层，不抬高 D2D 底色");
    }

}
