//! 原生启动器窗口生命周期封装：负责创建桥、启动独立 UI 线程，并在退出时关闭窗口线程。
//!
//! 线程本身运行在 `craftools-ui` 内，只通过 `LauncherBridge` 与主线程交换模型快照和命令；
//! 唤醒回调向隐藏的 eframe 主窗口投递 WM_PAINT，确保托盘/隐藏状态下也能及时处理用户输入。

use std::sync::Arc;

use craftools_ui::{LauncherBridge, LauncherModel, ThemeSync};

pub(crate) struct LauncherWindowHandle {
    pub(crate) bridge: Arc<LauncherBridge>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl LauncherWindowHandle {
    pub(crate) fn spawn(
        model: LauncherModel,
        theme_sync: Arc<ThemeSync>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let bridge = LauncherBridge::new(model, wake);
        let thread_bridge = Arc::clone(&bridge);
        let join = std::thread::Builder::new()
            .name("craftools-launcher".to_string())
            .spawn(move || {
                if let Err(e) = craftools_ui::run_launcher_window(thread_bridge, theme_sync) {
                    craftools_core::log_error!("原生启动器窗口异常退出: {e:#}");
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

impl Drop for LauncherWindowHandle {
    fn drop(&mut self) {
        self.close();
    }
}
