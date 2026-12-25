//! 跨线程主题同步：应用主循环（egui/托盘/热键）与独立线程运行的原生窗口共享当前
//! 解析后的主题（深色/浅色、液态玻璃是否可用、是否需要 DWM 亚克力）。
//!
//! 为什么不在原生窗口里各自轮询注册表：托盘/热键线程已经唤醒应用事件循环，系统主题
//! 监听只保留一处，避免多个窗口对同一注册表键轮询产生相位差；原生窗口每帧读取三个
//! 原子量即可判断是否需要重建调色板与更新 DWM 属性，代价可忽略。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::palette::{Palette, ThemeMode};

/// 某一时刻解析后的主题快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeSnapshot {
    pub mode: ThemeMode,
    pub liquid: bool,
    pub backdrop: bool,
}

impl ThemeSnapshot {
    pub fn is_dark(self) -> bool {
        self.mode == ThemeMode::Dark
    }

    /// 按当前快照构建调色板。
    pub fn palette(self) -> Palette {
        Palette::for_mode(self.mode).with_liquid(self.liquid)
    }
}

/// 线程安全的应用主题同步槽。写入由应用主线程完成，原生窗口线程只读。
#[derive(Debug)]
pub struct ThemeSync {
    /// 0 = 深色，1 = 浅色。
    mode: AtomicU8,
    liquid: AtomicBool,
    backdrop: AtomicBool,
}

impl ThemeSync {
    pub fn new(mode: ThemeMode, liquid: bool, backdrop: bool) -> Self {
        Self {
            mode: AtomicU8::new(mode_to_u8(mode)),
            liquid: AtomicBool::new(liquid),
            backdrop: AtomicBool::new(backdrop),
        }
    }

    pub fn snapshot(&self) -> ThemeSnapshot {
        ThemeSnapshot {
            mode: u8_to_mode(self.mode.load(Ordering::Relaxed)),
            liquid: self.liquid.load(Ordering::Relaxed),
            backdrop: self.backdrop.load(Ordering::Relaxed),
        }
    }

    pub fn set(&self, mode: ThemeMode, liquid: bool, backdrop: bool) {
        self.mode.store(mode_to_u8(mode), Ordering::Relaxed);
        self.liquid.store(liquid, Ordering::Relaxed);
        self.backdrop.store(backdrop, Ordering::Relaxed);
    }

    pub fn set_mode(&self, mode: ThemeMode) {
        self.mode.store(mode_to_u8(mode), Ordering::Relaxed);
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
}
