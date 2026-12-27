//! 开机自启：打包（MSIX）副本走包清单声明的启动任务，其余副本写当前用户
//! `Run` 键（无需管理员权限）。
//!
//! 为什么不能统一写 `Run` 键：MSIX 打包应用的注册表写入会被系统重定向到包私有
//! 配置单元，真实 `HKCU\...\Run` 看不到条目，用户也无从在「启动」里管理；因此
//! 打包版必须通过 `StartupTask` 让系统托管启动项（`AppxManifest.xml` 里的
//! `windows.startupTask` 扩展，`TaskId` 与 [`MSIX_TASK_ID`] 必须一致）。
//!
//! 为什么不能统一用 `StartupTask`：API 只在有包标识的进程里可用，便携版与 NSIS
//! 安装版调用 `GetAsync` 会直接失败。
//!
//! `RequestEnableAsync` 的结果不一定是请求值（用户可能在任务管理器「启动应用」里
//! 关掉、或被组策略固定），所以 [`sync`] 返回执行后的真实状态，调用方以此回填
//! 设置开关，而不是假定请求已生效。

use std::path::Path;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// 自启项名称，也是 Windows「启动应用」里显示的名字。
pub const RUN_VALUE: PCWSTR = w!("Craftools");
/// `AppxManifest.xml` 中 `uap5:StartupTask` 声明的 `TaskId`，两处必须一致。
pub const MSIX_TASK_ID: &str = "CraftoolsStartup";

/// 当前进程是否运行在 MSIX 包目录（`...\WindowsApps\...`）下。
/// 与 StatViewer 一致按安装路径判定：不依赖包标识 API，便携版/调试版也能稳定区分。
pub fn packaged() -> bool {
    match std::env::current_exe() {
        Ok(path) => path_is_packaged(&path),
        Err(_) => false,
    }
}

pub(crate) fn path_is_packaged(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    text.contains("\\windowsapps\\")
}

/// 是否在登录 Windows 时自动启动本程序（以当前实际生效的通道为准）。
pub fn enabled() -> bool {
    if packaged() {
        return msix_task()
            .and_then(|task| task.State().ok())
            .map(state_is_enabled)
            .unwrap_or(false);
    }
    run_key_holds_current_exe()
}

/// 把自启项调整为 `enable` 并返回调整后的真实状态。
/// 非打包版失败只记 WARN（请求 `false` 时目标已不存在也不算失败）。
pub fn sync(enable: bool) -> bool {
    if packaged() {
        return sync_msix_task(enable);
    }
    if let Err(e) = set_run_key(enable) {
        crate::logging::write("WARN", &format!("autostart: Run key update failed: {e}"));
    }
    run_key_holds_current_exe()
}

/// `Run` 键值应为带引号的完整 exe 路径（路径常含空格）。
fn quote_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// 注册表里记录的命令是否就是当前 exe：去引号、去结尾 NUL、忽略大小写比较。
fn command_matches_this(command: &str, current_exe: &Path) -> bool {
    let registered = command
        .trim_end_matches('\0')
        .trim()
        .trim_matches('"')
        .trim();
    let current = current_exe.to_string_lossy();
    !registered.is_empty() && registered.eq_ignore_ascii_case(&current)
}

// ---- 非打包版：HKCU Run 键 --------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn open_run_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut key = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, access, &mut key) };
    status.is_ok().then_some(key)
}

fn read_string_value(key: HKEY, value: PCWSTR) -> Option<String> {
    let mut size = 0u32;
    let queried = unsafe { RegQueryValueExW(key, value, None, None, None, Some(&mut size)) };
    if queried.is_err() || size == 0 {
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    let status = unsafe {
        RegQueryValueExW(
            key,
            value,
            None,
            None,
            Some(buffer.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let wide: Vec<u16> = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    Some(String::from_utf16_lossy(&wide))
}

fn run_key_holds_current_exe() -> bool {
    let Some(key) = open_run_key(KEY_QUERY_VALUE) else {
        return false;
    };
    let registered = read_string_value(key, RUN_VALUE);
    let _ = unsafe { RegCloseKey(key) };
    match (registered, std::env::current_exe()) {
        (Some(text), Ok(exe)) => command_matches_this(&text, &exe),
        _ => false,
    }
}

fn set_run_key(on: bool) -> std::result::Result<(), String> {
    if !on {
        // 键或值不存在都不算失败；键存在时删值即可。
        if let Some(key) = open_run_key(KEY_SET_VALUE) {
            let _ = unsafe { RegDeleteValueW(key, RUN_VALUE) };
            let _ = unsafe { RegCloseKey(key) };
        }
        return Ok(());
    }
    let key = open_create_run_key(KEY_SET_VALUE)?;
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut data: Vec<u16> = wide(&quote_command(&exe));
    data.push(0);
    let bytes: Vec<u8> = data.iter().flat_map(|u| u.to_le_bytes()).collect();
    let status = unsafe { RegSetValueExW(key, RUN_VALUE, 0, REG_SZ, Some(&bytes)) };
    let _ = unsafe { RegCloseKey(key) };
    status.ok().map_err(|e| format!("RegSetValueExW: {e}"))
}

/// 打开 `Run` 键；极少数精简系统上该键不存在时创建它（仅 HKCU，不需要管理员权限）。
fn open_create_run_key(
    access: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> std::result::Result<HKEY, String> {
    if let Some(key) = open_run_key(access) {
        return Ok(key);
    }
    let mut key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            access,
            None,
            &mut key,
            None,
        )
    };
    status.ok().map(|_| key).map_err(|e| format!("RegCreateKeyExW: {e}"))
}

// ---- 打包版（MSIX）：包清单 StartupTask ---------------------------------------

/// WinRT 异步调用需要线程已初始化 COM 公寓；已初始化过的线程重复调用无害。
fn ensure_apartment() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

/// 等待 `StartupTask` 的异步调用完成。实际几乎立即完成，因此有界轮询并短暂休眠，
/// 超时按失败处理而不是无限阻塞设置界面。
macro_rules! wait_for_task_operation {
    ($result:expr) => {{
        match $result {
            Ok(operation) => {
                let mut waited = 0u32;
                loop {
                    match operation.Status().ok().map(|status| status.0) {
                        // AsyncStatus::Completed = 1，Started = 0。
                        Some(1) => break operation.GetResults().ok(),
                        Some(0) => {}
                        _ => break None,
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    waited += 10;
                    if waited >= 2000 {
                        break None;
                    }
                }
            }
            Err(_) => None,
        }
    }};
}

fn msix_task() -> Option<windows::ApplicationModel::StartupTask> {
    ensure_apartment();
    let request = windows::ApplicationModel::StartupTask::GetAsync(&HSTRING::from(MSIX_TASK_ID));
    wait_for_task_operation!(request)
}

/// 系统「已启用」与组策略强制启用都算开启。
fn state_is_enabled(state: windows::ApplicationModel::StartupTaskState) -> bool {
    use windows::ApplicationModel::StartupTaskState;
    state == StartupTaskState::Enabled || state == StartupTaskState::EnabledByPolicy
}

fn sync_msix_task(enable: bool) -> bool {
    let Some(task) = msix_task() else {
        return false;
    };
    let on = task.State().map(state_is_enabled).unwrap_or(false);
    if enable {
        if on {
            return true;
        }
        match wait_for_task_operation!(task.RequestEnableAsync()) {
            Some(state) => state_is_enabled(state),
            None => task
                .State()
                .map(state_is_enabled)
                .unwrap_or(false),
        }
    } else {
        if !on {
            return false;
        }
        let _ = task.Disable();
        task.State().map(state_is_enabled).unwrap_or(false)
    }
}

// 测试专用：在 HKCU 下建临时子键验证读写，不触碰真实 Run 键。
#[cfg(test)]
fn test_subkey(name: &str) -> Vec<u16> {
    let path = format!(r"Software\Craftools-autostart-test-{}-{name}", std::process::id());
    let mut w = wide(&path);
    w.push(0);
    w
}

#[cfg(test)]
fn open_create_at(subkey: PCWSTR) -> HKEY {
    let mut key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
    };
    assert!(status.is_ok(), "create test key failed: {status:?}");
    key
}

#[cfg(test)]
fn delete_test_key(subkey: PCWSTR) {
    let _ = unsafe {
        windows::Win32::System::Registry::RegDeleteTreeW(HKEY_CURRENT_USER, subkey)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_under_windows_apps_is_treated_as_packaged() {
        assert!(path_is_packaged(Path::new(
            r"C:\Program Files\WindowsApps\KrisLyu.Craftools_1.0.0.0_x64__abc\Craftools.exe"
        )));
        assert!(path_is_packaged(Path::new(
            "c:/program files/windowsapps/foo/Craftools.exe"
        )));
        assert!(!path_is_packaged(Path::new(
            r"C:\Users\Kris\AppData\Local\Programs\Craftools\Craftools.exe"
        )));
    }

    #[test]
    fn msix_startup_task_only_counts_enabled_and_policy_enabled_as_on() {
        use windows::ApplicationModel::StartupTaskState;
        assert!(state_is_enabled(StartupTaskState::Enabled));
        assert!(state_is_enabled(StartupTaskState::EnabledByPolicy));
        assert!(!state_is_enabled(StartupTaskState::Disabled));
        assert!(!state_is_enabled(StartupTaskState::DisabledByUser));
        assert!(!state_is_enabled(StartupTaskState::DisabledByPolicy));
    }

    #[test]
    fn run_command_with_quotes_and_case_differences_matches_current_exe() {
        let exe = Path::new(r"C:\Users\Kris\AppData\Local\Programs\Craftools\Craftools.exe");
        let registered = "\"c:\\users\\kris\\appdata\\local\\programs\\craftools\\CRAFTOOLS.EXE\"\0";
        assert!(command_matches_this(registered, exe));
        assert!(command_matches_this(r"C:\Users\Kris\AppData\Local\Programs\Craftools\Craftools.exe", exe));
    }

    #[test]
    fn run_command_pointing_to_another_copy_does_not_count_as_enabled() {
        let exe = Path::new(r"C:\Users\Kris\AppData\Local\Programs\Craftools\Craftools.exe");
        assert!(!command_matches_this(
            "\"D:\\Tools\\Craftools\\Craftools.exe\"",
            exe
        ));
        assert!(!command_matches_this("", exe));
        assert!(!command_matches_this("\"\"", exe));
    }

    #[test]
    fn run_key_value_round_trips_and_removal_is_idempotent() {
        let subkey_w = test_subkey("roundtrip");
        let subkey = PCWSTR(subkey_w.as_ptr());
        let key = open_create_at(subkey);
        let command = quote_command(Path::new(r"C:\Program Files\Craftools\Craftools.exe"));
        let mut data: Vec<u16> = wide(&command);
        data.push(0);
        let bytes: Vec<u8> = data.iter().flat_map(|u| u.to_le_bytes()).collect();
        let status = unsafe { RegSetValueExW(key, RUN_VALUE, 0, REG_SZ, Some(&bytes)) };
        assert!(status.is_ok());
        let read = read_string_value(key, RUN_VALUE).expect("value should be readable");
        assert!(command_matches_this(
            &read,
            Path::new(r"C:\Program Files\Craftools\Craftools.exe")
        ));
        let _ = unsafe { RegDeleteValueW(key, RUN_VALUE) };
        assert!(read_string_value(key, RUN_VALUE).is_none());
        // 值已不存在时再删会返回错误码，生产代码忽略该结果（视为已关闭）。
        assert!((unsafe { RegDeleteValueW(key, RUN_VALUE) }).is_err());
        let _ = unsafe { RegCloseKey(key) };
        delete_test_key(subkey);
    }
}
