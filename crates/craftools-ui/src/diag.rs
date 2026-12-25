//! 进程内存统计（用于阶段迁移前后对比与示例探针输出）。
//!
//! 使用 `GetProcessMemoryInfo` + `PROCESS_MEMORY_COUNTERS_EX2` 读取私有工作集、总工作集与
//! 私有提交；不依赖 PowerShell 或性能计数器，离线可用。

use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2};
use windows::Win32::System::Threading::GetCurrentProcess;

/// 当前进程内存（单位 MB，十进制 1024²）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessMemory {
    /// 私有工作集（Private Working Set）。
    pub private_ws_mb: f64,
    /// 进程工作集总量（含共享页）。
    pub total_ws_mb: f64,
    /// 私有提交字节（PrivateUsage / Pagefile）。
    pub private_commit_mb: f64,
}

/// 读取当前进程内存统计。
pub fn process_memory() -> Option<ProcessMemory> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX2 as *mut PROCESS_MEMORY_COUNTERS,
            counters.cb,
        )
    }
    .ok()?;
    let mb = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    let mb64 = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    Some(ProcessMemory {
        private_ws_mb: mb(counters.PrivateWorkingSetSize),
        total_ws_mb: mb(counters.WorkingSetSize),
        private_commit_mb: mb64(counters.PrivateUsage as u64 + counters.SharedCommitUsage),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_reports_plausible_positive_working_set() {
        let mem = process_memory().expect("当前进程内存应可读取");
        assert!(mem.total_ws_mb > 0.5, "工作集应大于 0.5 MB: {mem:?}");
        assert!(mem.private_ws_mb > 0.0, "私有工作集应大于 0: {mem:?}");
        assert!(mem.private_ws_mb <= mem.total_ws_mb + 64.0, "私有工作集不应远大于总工作集: {mem:?}");
    }
}
