//! 保持唤醒（类似 PowerToys Awake）：通过 `SetThreadExecutionState` 临时阻止系统睡眠/关闭屏幕，
//! 不修改 Windows 电源计划或睡眠超时设置。状态绑定在专用线程上，退出/关闭后自动恢复。
//! 定时模式以系统空闲时间（`GetLastInputInfo`）计时：鼠标/键盘活动会重置倒计时，
//! 停止活跃并空闲满设定时长后自动关闭，界面不显示倒计时。

use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// 保持唤醒模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AwakeMode {
    /// 关闭
    #[default]
    Off,
    /// 保持系统唤醒，允许关闭屏幕
    System,
    /// 保持系统与屏幕唤醒
    SystemAndDisplay,
}

impl AwakeMode {
    pub fn is_on(self) -> bool {
        !matches!(self, AwakeMode::Off)
    }

    /// 从配置字符串解析模式（未知值回退为系统与屏幕唤醒）。
    pub fn from_label(s: &str) -> Self {
        match s {
            "off" => AwakeMode::Off,
            "system" => AwakeMode::System,
            _ => AwakeMode::SystemAndDisplay,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AwakeMode::Off => "off",
            AwakeMode::System => "system",
            AwakeMode::SystemAndDisplay => "system_and_display",
        }
    }

    /// 中文显示名。
    pub fn label(self) -> &'static str {
        match self {
            AwakeMode::Off => "不启用",
            AwakeMode::System => "保持系统唤醒（屏幕可关闭）",
            AwakeMode::SystemAndDisplay => "保持系统与屏幕唤醒",
        }
    }
}

/// 当前保持唤醒状态快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AwakeStatus {
    pub mode: AwakeMode,
    /// 兼容字段：定时模式改为基于系统空闲时间的自动到期，不再对外显示倒计时，恒为 `None`。
    pub remaining_secs: Option<u64>,
    /// 系统 API 是否调用成功（失败时为 false，mode 会回到 Off）。
    pub supported: bool,
}

impl AwakeStatus {
    pub fn is_on(&self) -> bool {
        self.mode.is_on()
    }
}

struct InnerStatus {
    mode: AwakeMode,
    supported: bool,
}

enum Command {
    Set {
        mode: AwakeMode,
        duration: Option<Duration>,
    },
    Shutdown,
}

/// 保持唤醒控制器：持有专用工作线程，Drop 时自动关闭并恢复系统电源行为。
pub struct AwakeController {
    tx: mpsc::Sender<Command>,
    shared: Arc<Mutex<InnerStatus>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl AwakeController {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let shared = Arc::new(Mutex::new(InnerStatus {
            mode: AwakeMode::Off,
            supported: true,
        }));
        let shared_worker = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("craftools-awake".to_string())
            .spawn(move || worker(rx, shared_worker))
            .ok();
        Self {
            tx,
            shared,
            join: Mutex::new(join),
        }
    }

    /// 设置模式与持续时间（分钟；`None` 或 `Some(0)` 表示无限期）。
    /// 定时模式下持续时长按“最后一次鼠标/键盘输入后的空闲时长”计算，期间有输入会自动重新计时。
    pub fn set(&self, mode: AwakeMode, duration_minutes: Option<u32>) {
        let duration = duration_minutes
            .filter(|m| *m > 0)
            .map(|m| Duration::from_secs(m as u64 * 60));
        self.set_for(mode, duration);
    }

    /// 设置模式与任意持续时间（主要供测试/内部使用）。
    /// 先把共享状态乐观更新为请求值（工作线程异步执行 `SetThreadExecutionState`，
    /// 若系统调用失败会立即纠正为 Off/supported=false），使界面、托盘菜单在隐藏窗口
    /// 或同帧内都能立刻显示最新状态，不受工作线程调度时序影响。
    pub fn set_for(&self, mode: AwakeMode, duration: Option<Duration>) {
        {
            let mut g = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            g.mode = mode;
        }
        let _ = self.tx.send(Command::Set { mode, duration });
    }

    /// 读取当前状态（定时模式由系统空闲时间驱动，不提供倒计时）。
    pub fn status(&self) -> AwakeStatus {
        let g = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        AwakeStatus {
            mode: g.mode,
            remaining_secs: None,
            supported: g.supported,
        }
    }

    /// 主动关闭并等待工作线程退出（幂等）。
    pub fn shutdown(&self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Some(j) = self.join.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = j.join();
        }
    }
}

impl Default for AwakeController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AwakeController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn apply_execution_state(mode: AwakeMode) -> bool {
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        EXECUTION_STATE,
    };
    let bits = match mode {
        AwakeMode::Off => ES_CONTINUOUS.0,
        AwakeMode::System => ES_CONTINUOUS.0 | ES_SYSTEM_REQUIRED.0,
        AwakeMode::SystemAndDisplay => ES_CONTINUOUS.0 | ES_SYSTEM_REQUIRED.0 | ES_DISPLAY_REQUIRED.0,
    };
    unsafe { SetThreadExecutionState(EXECUTION_STATE(bits)).0 != 0 }
}

const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[repr(C)]
struct LastInputInfo {
    cb_size: u32,
    dw_time: u32,
}

#[cfg(windows)]
#[allow(dead_code)]
fn platform_idle_ms() -> Option<u64> {
    #[link(name = "user32")]
    extern "system" {
        fn GetLastInputInfo(plii: *mut LastInputInfo) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTickCount() -> u32;
    }
    unsafe {
        let mut info = LastInputInfo {
            cb_size: std::mem::size_of::<LastInputInfo>() as u32,
            dw_time: 0,
        };
        if GetLastInputInfo(&mut info) == 0 {
            return None;
        }
        Some(GetTickCount().wrapping_sub(info.dw_time) as u64)
    }
}

#[cfg(not(windows))]
#[allow(dead_code)]
fn platform_idle_ms() -> Option<u64> {
    None
}

#[cfg(test)]
static TEST_IDLE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// 系统级最近一次鼠标/键盘输入到现在的空闲毫秒数。定时保持唤醒以此重新计时：
/// 用户只要还在操作电脑，空闲时间不断归零，不会到期；停止操作并超过设定时长后自动关闭。
fn idle_ms() -> u64 {
    #[cfg(test)]
    {
        let v = TEST_IDLE_MS.load(std::sync::atomic::Ordering::Relaxed);
        if v != u64::MAX {
            return v;
        }
        0
    }
    #[cfg(not(test))]
    {
        platform_idle_ms().unwrap_or(0)
    }
}

fn worker(rx: mpsc::Receiver<Command>, shared: Arc<Mutex<InnerStatus>>) {
    let mut mode = AwakeMode::Off;
    let mut duration: Option<Duration> = None;
    let mut supported = true;
    let mut refresh_at = Instant::now() + REFRESH_INTERVAL;

    loop {
        // 定时模式：从最后一次系统输入（鼠标/键盘）开始计时，空闲满设定时长即到期。
        let now = Instant::now();
        if mode.is_on() {
            if let Some(limit) = duration {
                if Duration::from_millis(idle_ms()) >= limit {
                    let _ = apply_execution_state(AwakeMode::Off);
                    mode = AwakeMode::Off;
                    duration = None;
                    update_shared(&shared, mode, supported);
                    crate::log_info!("保持唤醒已到期（系统已闲置），自动关闭");
                    continue;
                }
            }
            if now >= refresh_at {
                if !apply_execution_state(mode) {
                    crate::log_warn!("SetThreadExecutionState 周期重申失败");
                }
                refresh_at = now + REFRESH_INTERVAL;
            }
        }
        let now = Instant::now();
        let mut timeout = Duration::from_secs(3600);
        if mode.is_on() {
            timeout = timeout.min(refresh_at.saturating_duration_since(now));
            if let Some(limit) = duration {
                let idle = Duration::from_millis(idle_ms());
                timeout = timeout
                    .min(limit.saturating_sub(idle))
                    .min(IDLE_POLL_INTERVAL);
            }
            timeout = timeout.max(Duration::from_millis(5));
        }

        match rx.recv_timeout(timeout) {
            Ok(Command::Set {
                mode: new_mode,
                duration: new_duration,
            }) => {
                if new_mode.is_on() {
                    let ok = apply_execution_state(new_mode);
                    if ok {
                        mode = new_mode;
                        duration = new_duration;
                        supported = true;
                        refresh_at = Instant::now() + REFRESH_INTERVAL;
                        match duration {
                            Some(_) => crate::log_info!(
                                "保持唤醒已开启：{}（定时，空闲计时）",
                                mode.label()
                            ),
                            None => {
                                crate::log_info!("保持唤醒已开启：{}（无限期）", mode.label())
                            }
                        }
                    } else {
                        let _ = apply_execution_state(AwakeMode::Off);
                        mode = AwakeMode::Off;
                        duration = None;
                        supported = false;
                        crate::log_warn!("SetThreadExecutionState 调用失败，保持唤醒未生效");
                    }
                } else {
                    let _ = apply_execution_state(AwakeMode::Off);
                    mode = AwakeMode::Off;
                    duration = None;
                    supported = true;
                    crate::log_info!("保持唤醒已关闭");
                }
                update_shared(&shared, mode, supported);
            }
            Ok(Command::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    // 线程退出前恢复默认电源行为。
    let _ = apply_execution_state(AwakeMode::Off);
}

fn update_shared(shared: &Arc<Mutex<InnerStatus>>, mode: AwakeMode, supported: bool) {
    let mut g = shared.lock().unwrap_or_else(|p| p.into_inner());
    g.mode = mode;
    g.supported = supported;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for<F: FnMut() -> bool>(timeout: Duration, mut cond: F) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if cond() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn toggle_and_shutdown() {
        let ctl = AwakeController::new();
        assert_eq!(ctl.status().mode, AwakeMode::Off);
        ctl.set(AwakeMode::SystemAndDisplay, None);
        // 共享状态乐观更新：工作线程尚未确认前 UI/托盘已能看到请求的新模式。
        assert_eq!(ctl.status().mode, AwakeMode::SystemAndDisplay);
        assert!(wait_for(Duration::from_secs(2), || ctl.status().mode
            == AwakeMode::SystemAndDisplay));
        let st = ctl.status();
        assert!(st.supported && st.is_on() && st.remaining_secs.is_none());

        ctl.set(AwakeMode::System, Some(60));
        assert!(wait_for(Duration::from_secs(2), || ctl.status().mode
            == AwakeMode::System));
        // 定时模式不再对外暴露倒计时。
        assert!(ctl.status().remaining_secs.is_none());

        ctl.set(AwakeMode::Off, None);
        assert!(wait_for(Duration::from_secs(2), || ctl.status().mode
            == AwakeMode::Off));
        assert!(ctl.status().remaining_secs.is_none());
        ctl.shutdown();
        // 幂等
        ctl.shutdown();
    }

    static IDLE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn set_test_idle(ms: u64) {
        TEST_IDLE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn timed_mode_expires_automatically_after_user_idle() {
        let _guard = IDLE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_test_idle(0);
        let ctl = AwakeController::new();
        ctl.set_for(AwakeMode::SystemAndDisplay, Some(Duration::from_millis(150)));
        assert!(wait_for(Duration::from_secs(2), || ctl.status().is_on()));
        // 模拟用户停止操作：系统空闲超过设定时长后自动关闭。
        set_test_idle(500);
        assert!(
            wait_for(Duration::from_secs(3), || !ctl.status().is_on()),
            "timed awake mode did not expire after idle"
        );
        assert!(ctl.status().supported);
        set_test_idle(u64::MAX);
    }

    #[test]
    fn timed_mode_resets_countdown_while_user_remains_active() {
        let _guard = IDLE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_test_idle(0);
        let ctl = AwakeController::new();
        ctl.set_for(AwakeMode::SystemAndDisplay, Some(Duration::from_millis(150)));
        assert!(wait_for(Duration::from_secs(2), || ctl.status().is_on()));
        // 持续有输入（空闲为 0）时，即使超过设定时长也不会到期。
        thread::sleep(Duration::from_millis(320));
        assert!(ctl.status().is_on(), "active user should keep awake alive");
        // 停止操作但空闲尚未达到时长，仍保持唤醒。
        set_test_idle(80);
        thread::sleep(Duration::from_millis(120));
        assert!(ctl.status().is_on(), "short idle should not expire yet");
        // 空闲超过时长后到期。
        set_test_idle(400);
        assert!(
            wait_for(Duration::from_secs(3), || !ctl.status().is_on()),
            "awake should expire once idle exceeds duration"
        );
        set_test_idle(u64::MAX);
    }
}
