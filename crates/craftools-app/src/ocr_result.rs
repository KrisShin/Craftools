//! 识别结果窗口的应用侧生命周期管理：界面与状态机已迁移到 `craftools-ui::recognize`，
//! 这里只负责在独立线程里启动原生窗口，并确定地关闭旧窗口。
//!
//! 设计取舍：
//! - 原实现依赖 eframe 子视口：主窗口隐藏在托盘时必须靠 `WM_PAINT` 唤醒主循环才能创建/销毁；
//!   原生窗口由独立线程持有自己的消息循环与 D2D/DComp 设备，主窗口隐藏时也能显示并接收
//!   键盘/IME 输入，不再与 eframe event loop 耦合。
//! - 同一时间只保留一个结果窗口：新的识别结果到来时先关闭并 join 旧线程，再打开新窗口；
//!   关闭流程显式置位 `AtomicBool` 并 join，避免残留窗口或线程。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use craftools_ui::recognize::RecognizeConfig;
pub(crate) use craftools_ui::recognize::RecognizeKind;

pub(crate) struct RecognizeWindowHandle {
    close: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl RecognizeWindowHandle {
    pub(crate) fn spawn(config: RecognizeConfig) -> Self {
        let close = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&close);
        let spawned = std::thread::Builder::new()
            .name("craftools-recognize".to_string())
            .spawn(move || {
                if let Err(e) = craftools_ui::run_window(config, &flag) {
                    craftools_core::log_error!("识别结果窗口异常: {e:#}");
                }
            });
        let join = match spawned {
            Ok(handle) => Some(handle),
            Err(e) => {
                craftools_core::log_error!("启动识别结果窗口线程失败: {e}");
                None
            }
        };
        Self { close, join }
    }

    /// 请求关闭并等待窗口线程退出（消息循环最多延迟约 8ms 检查标志）。
    pub(crate) fn close(&mut self) {
        self.close.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for RecognizeWindowHandle {
    fn drop(&mut self) {
        self.close();
    }
}
