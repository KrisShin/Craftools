//! 原生设置窗口生命周期封装：负责创建桥、启动独立 UI 线程，并在退出时关闭窗口线程。
//!
//! 线程本身运行在 `craftools-ui` 内，只通过 `SettingsBridge` 与主线程交换模型快照和命令；
//! 唤醒回调向隐藏的 eframe 主窗口投递 WM_PAINT，确保托盘/隐藏状态下也能及时处理输入、
//! 目录选择结果与后台导出/更新回调。

use std::sync::Arc;

use craftools_ui::{SettingsBridge, SettingsModel, ThemeSync};

pub(crate) struct SettingsWindowHandle {
    pub(crate) bridge: Arc<SettingsBridge>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SettingsWindowHandle {
    pub(crate) fn spawn(
        model: SettingsModel,
        theme_sync: Arc<ThemeSync>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let bridge = SettingsBridge::new(model, wake);
        let thread_bridge = Arc::clone(&bridge);
        let join = std::thread::Builder::new()
            .name("craftools-settings".to_string())
            .spawn(move || {
                if let Err(e) = craftools_ui::run_settings_window(thread_bridge, theme_sync) {
                    craftools_core::log_error!("原生设置窗口异常退出: {e:#}");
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

impl Drop for SettingsWindowHandle {
    fn drop(&mut self) {
        self.close();
    }
}
