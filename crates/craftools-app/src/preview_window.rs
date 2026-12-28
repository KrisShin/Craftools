//! 原生预览窗口生命周期与摆放计算：启动独立 UI 线程承载 `craftools-ui::preview`，
//! 并把应用侧选中项/预览内容映射为 `PreviewModel`。
//!
//! 设计取舍：
//! - 与启动器/设置窗口相同，只通过 `PreviewBridge` 交换快照与命令；窗口隐藏时不销毁线程，
//!   避免每次 Tab/Space 都重新创建窗口与等待首帧。
//! - 摆放几何保持原 egui 子视口的纯几何算法（优先贴启动器右侧/左侧剩余空间，否则贴工作区
//!   右缘），但改为物理像素换算，窗口拖动后位置由 Win32 窗口自身保留。

use std::sync::Arc;

use craftools_icons::Icon;
use craftools_ui::{
    IconSlot, PreviewBridge, PreviewLayout, PreviewModel, ThemeSync,
};

use crate::launcher::LauncherItem;
use crate::preview::PreviewKind;

pub(crate) struct PreviewWindowHandle {
    pub(crate) bridge: Arc<PreviewBridge>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl PreviewWindowHandle {
    pub(crate) fn spawn(
        model: PreviewModel,
        theme_sync: Arc<ThemeSync>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let bridge = PreviewBridge::new(model, wake);
        let thread_bridge = Arc::clone(&bridge);
        let join = std::thread::Builder::new()
            .name("craftools-preview".to_string())
            .spawn(move || {
                if let Err(e) = craftools_ui::run_preview_window(thread_bridge, theme_sync) {
                    craftools_core::log_error!("原生预览窗口异常退出: {e:#}");
                }
            })
            .ok();
        Self { bridge, join }
    }

    pub(crate) fn close(&mut self) {
        self.bridge.shutdown();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for PreviewWindowHandle {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) fn preview_icon_slot(icon: Icon) -> IconSlot {
    match icon {
        Icon::Folder => IconSlot::RowFolder,
        Icon::Image => IconSlot::RowImage,
        Icon::Video => IconSlot::RowVideo,
        Icon::Code => IconSlot::RowCode,
        Icon::Archive => IconSlot::RowArchive,
        Icon::Doc => IconSlot::RowDoc,
        Icon::App => IconSlot::RowApp,
        Icon::Bookmark => IconSlot::RowBookmark,
        Icon::File => IconSlot::RowFile,
        Icon::Text => IconSlot::RowNote,
        _ => IconSlot::PreviewDoc,
    }
}

pub(crate) fn preview_model_for(item: &LauncherItem, kind: &PreviewKind) -> PreviewModel {
    PreviewModel {
        item_name: item.name.clone(),
        path: Some(item.path.clone()),
        icon: preview_icon_slot(item.icon),
        content: kind.clone(),
    }
}

/// 独立预览窗口的初始尺寸与位置（全部为逻辑 DIP；结构与原 `ui::preview_window_layout` 一致）：
/// 优先摆在启动器右侧/左侧的显示器剩余空间里，并随剩余宽度放大；两侧都放不下时
/// 取较宽的 460 点窗口贴工作区右缘，仍明显大于原先内嵌的约 326 点面板。
pub(crate) fn preview_window_layout(
    main: (f32, f32, f32, f32),
    work: (f32, f32, f32, f32),
) -> (f32, f32, f32, f32) {
    let (mx, my, mw, mh) = main;
    let (wx, wy, ww, wh) = work;
    let gap = 12.0;
    let margin = 14.0;
    let target_w = (ww * 0.42).clamp(520.0, 820.0);
    let target_h = (wh - 120.0).clamp(420.0, 760.0);
    let min_side = 400.0;
    let main_right = mx + mw;
    let main_bottom = my + mh;
    let work_right = wx + ww;
    let work_bottom = wy + wh;
    let right_space = work_right - (main_right + gap + margin);
    let left_space = mx - (wx + gap + margin);
    let (width, x) = if right_space >= min_side {
        (target_w.min(right_space), main_right + gap)
    } else if left_space >= min_side {
        let w = target_w.min(left_space);
        (w, mx - gap - w)
    } else {
        let w = target_w.min(460.0).min(ww - margin * 2.0);
        (w, (work_right - margin - w).max(wx + margin))
    };
    let height = target_h.min(wh - margin * 2.0).max(280.0);
    let min_y = wy + margin;
    let max_y = (work_bottom - height - margin).max(min_y);
    let y = my.clamp(min_y, max_y);
    let _ = main_bottom;
    (x, y, width, height)
}

/// 按当前活动主窗口与所在显示器工作区计算预览窗口的物理像素布局。
/// 没有可见主窗口或取不到显示器信息时退回主屏居中 640×560。
pub(crate) fn compute_preview_layout() -> PreviewLayout {
    let Some((main_px, work_px)) = crate::winutil::main_and_work_area_rects() else {
        return PreviewLayout { x: 80, y: 80, w: 640, h: 560 };
    };
    let scale = crate::winutil::preview_dpi_scale().max(1.0);
    let to_dip = |r: (i32, i32, i32, i32)| -> (f32, f32, f32, f32) {
        (
            r.0 as f32 / scale,
            r.1 as f32 / scale,
            (r.2 - r.0) as f32 / scale,
            (r.3 - r.1) as f32 / scale,
        )
    };
    let main = to_dip(main_px);
    let work = to_dip(work_px);
    let (x, y, w, h) = preview_window_layout(main, work);
    PreviewLayout {
        x: (x * scale).round() as i32,
        y: (y * scale).round() as i32,
        w: (w * scale).round().max(160.0) as i32,
        h: (h * scale).round().max(120.0) as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_window_uses_full_side_space_next_to_centered_launcher() {
        let main = (530.0, 250.0, 860.0, 580.0);
        let work = (0.0, 0.0, 1920.0, 1040.0);
        let (x, y, w, h) = preview_window_layout(main, work);
        assert!(x >= main.0 + main.2 + 12.0);
        assert!(x + w <= work.2);
        assert!(w >= 400.0 && h >= 420.0);
        assert!(y >= 14.0);
    }

    #[test]
    fn preview_window_moves_to_left_when_right_side_is_crowded() {
        let main = (900.0, 200.0, 860.0, 580.0);
        let work = (0.0, 0.0, 1920.0, 1040.0);
        let (x, _y, w, _h) = preview_window_layout(main, work);
        assert!(x + w <= main.0 - 12.0, "x={x} w={w}");
        assert!(x >= work.0);
    }

    #[test]
    fn preview_window_stays_readable_and_on_screen_when_no_side_room_exists() {
        let main = (180.0, 150.0, 860.0, 580.0);
        let work = (0.0, 0.0, 1220.0, 800.0);
        let (x, y, w, h) = preview_window_layout(main, work);
        assert!((400.0..=460.0).contains(&w));
        assert!(x >= work.0 && x + w <= work.2);
        assert!(y >= work.1 && y + h <= work.3);
    }
}
