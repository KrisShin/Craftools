//! LocalSend（LocalSend v2.2 兼容）应用层接入：配置解析、服务生命周期、事件泵与设置模型映射。
//!
//! 设计取舍：
//! - `DropService::start`（生成自签证书、绑定 TCP/UDP、启动监听线程）与 `shutdown`（等待工作线程）
//!   都可能阻塞数秒，统一放到后台控制线程执行；主线程只处理 `AppEvent::DropStarted` / `DropEvent`，
//!   并用单调递增的 `generation` 丢弃旧服务在重启/关闭后迟到的事件与结果。
//! - 事件通道由每条服务世代独立的 mpsc 接收端转发到主事件队列，进度、设备发现与接收请求都能
//!   立即唤醒主循环，不依赖轮询间隔；`snapshot()` 作为唯一事实源，UI 模型每次由快照重建。
//! - 配置变更（启用开关、接收确认、加密、名称/端口/接收目录/PIN）通过 `restart_drop_service`
//!   以新 `DropOptions` 重启服务；校验失败只写状态提示，不改写配置。
//! - 接收确认弹窗在设置窗口内以模态遮罩呈现：一旦收到 `IncomingRequest` 就切到「LocalSend」
//!   页并置前设置窗口，接受/拒绝/超时后由 `pending_incoming` 清空自动关闭；不伪造逐文件选择。
//! - 发送遇到 401 时保存最近一次发送尝试并提示补输 PIN 后重新发起（新 transfer_id），不自动重试。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use craftools_core::AppConfig;
use craftools_drop::{
    DropCommand, DropEvent, DropOptions, DropService, DropSnapshot, DropStatus, IncomingRequest,
    TransferDirection, TransferProgress, DEFAULT_PORT,
};
use craftools_ui::{
    DropDeviceView, DropFileView, DropIncomingView, DropPinPromptView, DropProgressView,
    DropResultView, DropStatusTone, DropTransferView, DropView,
};

use crate::app::{CraftoolsApp, View};
use crate::hotkeys::{AppEvent, DropStartOutcome};
use crate::settings::SettingsTab;
use crate::util;

/// 一次发送尝试：401 后补输 PIN 重试时需要重新携带相同设备指纹与文件列表。
#[derive(Clone, Debug)]
pub(crate) struct SendAttempt {
    pub device_fingerprint: String,
    pub device_alias: String,
    pub files: Vec<PathBuf>,
}

/// 最近一次接收结果。
#[derive(Clone, Debug)]
pub(crate) struct LastIncoming {
    pub ok: bool,
    pub files: Vec<PathBuf>,
    pub error: Option<String>,
    /// 收到的文字消息/单个文本文件的开头内容，用于结果面板直接预览与复制。
    pub preview_text: Option<String>,
    /// 是否为 LocalSend 内联文字消息（接收时已自动复制到剪贴板）。
    pub inline_message: bool,
}

/// 将 MIME/扩展名归一为友好的内容类别，便于接收确认时快速识别文件类型。
pub(crate) fn friendly_file_kind(file_type: Option<&str>, file_name: &str) -> String {
    let mime = file_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let text_ext = matches!(
        ext.as_str(),
        "txt" | "text" | "md" | "markdown" | "log" | "csv" | "tsv" | "json" | "xml" | "yaml"
            | "yml" | "toml" | "ini" | "cfg" | "conf" | "rs" | "ts" | "tsx" | "js" | "jsx"
            | "css" | "html" | "htm" | "py" | "java" | "c" | "h" | "cpp" | "go" | "sh" | "bat"
            | "ps1"
    );
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json" | "application/xml" | "application/javascript" | "application/x-sh"
        )
        || (mime.is_empty() && text_ext)
    {
        return "文字".to_string();
    }
    if mime.starts_with("image/") || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico") {
        return "图片".to_string();
    }
    if mime.starts_with("audio/") || matches!(ext.as_str(), "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a") {
        return "音频".to_string();
    }
    if mime.starts_with("video/") || matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv") {
        return "视频".to_string();
    }
    if mime == "application/pdf" || ext == "pdf" {
        return "PDF 文档".to_string();
    }
    if matches!(ext.as_str(), "zip" | "7z" | "rar" | "gz" | "tar" | "xz" | "bz2") {
        return "压缩包".to_string();
    }
    if matches!(ext.as_str(), "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp") {
        return "Office 文档".to_string();
    }
    if mime.is_empty() {
        "文件".to_string()
    } else {
        mime
    }
}

fn is_textual_file(file_type: Option<&str>, file_name: &str) -> bool {
    friendly_file_kind(file_type, file_name) == "文字"
}

/// 限制预览/结果卡片中的文本长度，避免 64 KiB 文字消息拖慢逐帧排版。
fn preview_excerpt(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= max_chars {
            out.push_str("\n…（内容较长，已省略；接收后复制并保存完整文字）");
            return out;
        }
        out.push(ch);
    }
    out
}

/// 接收完成后读取单个文本文件的开头作为结果预览；非文本或超限文件返回 None。
fn read_received_text_preview(files: &[PathBuf]) -> Option<String> {
    if files.len() != 1 {
        return None;
    }
    let path = &files[0];
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 64 * 1024 {
        return None;
    }
    let name = path.file_name()?.to_string_lossy();
    if !is_textual_file(None, &name) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(text.trim_end_matches(['\r', '\n']).to_string())
}

/// 最近一次发送结果。
#[derive(Clone, Debug)]
pub(crate) struct OutcomeNote {
    pub ok: bool,
    pub text: String,
}

/// 传输进度对话框的完成结果：对话框保留该结果直到用户手动关闭。
#[derive(Clone, Debug)]
pub(crate) struct TransferDialogDone {
    pub ok: bool,
    pub text: String,
    pub files: Vec<PathBuf>,
    pub preview_text: Option<String>,
}

/// 发送/接收进度对话框运行态。
#[derive(Clone, Debug)]
pub(crate) struct TransferDialogState {
    /// 发送端在首次进度事件前还不知道传输 ID；接收会话在创建时即已知。
    pub session_id: Option<String>,
    pub incoming: bool,
    pub peer_alias: String,
    pub done: Option<TransferDialogDone>,
}

/// 应用层互传运行态（不含配置），全部字段只由主线程读写。
pub(crate) struct DropState {
    /// 服务世代号：每次重启/关闭递增，用于丢弃旧世代事件与启动结果。
    pub(crate) generation: u64,
    pub(crate) service: Option<DropService>,
    pub(crate) starting: bool,
    pub(crate) status: DropStatus,
    pub(crate) snapshot: Option<DropSnapshot>,
    pub(crate) start_error: Option<String>,
    /// 等待用户确认的接收请求（整单接受/拒绝）。
    pub(crate) pending_incoming: Option<IncomingRequest>,
    /// 手动刷新附近设备的扫描提示截止时间（crate 暂无扫描完成事件，短时展示提示）。
    pub(crate) refreshing_until: Option<Instant>,
    pub(crate) last_send_attempt: Option<SendAttempt>,
    pub(crate) pin_prompt: Option<SendAttempt>,
    pub(crate) pin_error: Option<String>,
    pub(crate) last_incoming: Option<LastIncoming>,
    pub(crate) last_outgoing: Option<OutcomeNote>,
    pub(crate) transfer_dialog: Option<TransferDialogState>,
}

impl Default for DropState {
    fn default() -> Self {
        Self {
            generation: 0,
            service: None,
            starting: false,
            status: DropStatus::Stopped,
            snapshot: None,
            start_error: None,
            pending_incoming: None,
            refreshing_until: None,
            last_send_attempt: None,
            pin_prompt: None,
            pin_error: None,
            last_incoming: None,
            last_outgoing: None,
            transfer_dialog: None,
        }
    }
}

/// 解析互传 PIN：空串视同未启用；否则必须是 4–8 位 ASCII 数字。
pub(crate) fn parse_drop_pin(raw: &str) -> Result<Option<String>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if (4..=8).contains(&t.len()) && t.chars().all(|c| c.is_ascii_digit()) {
        Ok(Some(t.to_string()))
    } else {
        Err("PIN 需为 4–8 位数字，或留空不启用".to_string())
    }
}

/// 解析端口输入：1–65535，拒绝 0、非数字与越界值。
pub(crate) fn parse_drop_port(raw: &str) -> Result<u16, String> {
    let t = raw.trim();
    match t.parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err("端口需为 1–65535 的整数".to_string()),
    }
}

fn effective_drop_port(config: &AppConfig) -> u16 {
    if config.drop_port == 0 {
        DEFAULT_PORT
    } else {
        config.drop_port
    }
}

/// 计算机名（默认设备显示名）；环境变量缺失时回落 `Craftools`。
pub(crate) fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Craftools".to_string())
}

/// 生效设备名：配置显式非空优先，否则使用计算机名。
pub(crate) fn effective_drop_device_name(config: &AppConfig) -> String {
    config
        .drop_device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(computer_name)
}

/// 生效接收目录：配置显式非空优先，否则 `%USERPROFILE%\Downloads\Craftools`。
pub(crate) fn effective_drop_receive_dir(config: &AppConfig) -> PathBuf {
    config
        .drop_receive_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(craftools_core::paths::default_drop_receive_dir)
}

/// 按当前配置构造 `DropOptions`；PIN 非法时返回错误文案而不是静默关闭 PIN 保护。
pub(crate) fn build_drop_options(config: &AppConfig) -> Result<DropOptions, String> {
    let pin = parse_drop_pin(config.drop_pin.as_deref().unwrap_or(""))?;
    let mut opts = DropOptions::new(
        effective_drop_device_name(config),
        effective_drop_receive_dir(config),
        craftools_core::paths::drop_data_dir(),
    );
    opts.port = effective_drop_port(config);
    opts.bind_addr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    opts.require_confirm = config.drop_require_confirm;
    opts.pin = pin;
    opts.encryption = config.drop_encryption;
    opts.allow_legacy_http = !config.drop_encryption;
    Ok(opts)
}

pub(crate) fn short_fingerprint(fp: &str) -> String {
    let trimmed = fp.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.chars().count() <= 8 {
        trimmed.to_string()
    } else {
        let prefix: String = trimmed.chars().take(8).collect();
        format!("{prefix}…")
    }
}

fn now_unix_secs() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

fn last_seen_label(last_seen: u32, now: u32) -> String {
    let age = now.saturating_sub(last_seen);
    if age < 5 {
        "刚刚".to_string()
    } else if age < 60 {
        format!("{age} 秒前")
    } else {
        format!("{} 分钟前", age / 60)
    }
}

fn files_label(files: &[PathBuf]) -> String {
    match files {
        [] => "0 个文件".to_string(),
        [one] => one
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| one.display().to_string()),
        many => format!("{} 个文件", many.len()),
    }
}

fn incoming_failure_text(err: &str) -> String {
    let t = err.trim();
    if t.is_empty() {
        "接收未完成".to_string()
    } else if t.starts_with("接收") {
        craftools_core::i18n::translate(t).into_owned()
    } else {
        format!(
            "接收未完成：{}",
            craftools_core::i18n::translate(t)
        )
    }
}

/// 把服务状态映射为设置页状态文案与语义色调（与交接文档 §4.7 的状态映射一致）。
pub(crate) fn status_view(
    running: bool,
    status: &DropStatus,
    starting: bool,
    start_error: Option<&str>,
    port: u16,
) -> (String, DropStatusTone) {
    if running {
        match status {
            DropStatus::Listening { port, encrypted } => (
                format!(
                    "正在监听 0.0.0.0:{port}（{}）",
                    if *encrypted { "https" } else { "http" }
                ),
                DropStatusTone::Active,
            ),
            DropStatus::PortInUse { port } => (
                format!("端口 {port} 被占用（可能已运行 LocalSend）"),
                DropStatusTone::Error,
            ),
            DropStatus::Stopped => ("已停止".to_string(), DropStatusTone::Stopped),
            DropStatus::FirewallLikelyBlocked => (
                "连接可能被防火墙拦截，请检查 Windows 防火墙专用网络".to_string(),
                DropStatusTone::Warning,
            ),
        }
    } else if starting {
        ("正在启动…".to_string(), DropStatusTone::Starting)
    } else if let Some(err) = start_error {
        if err.contains("无法监听") || err.contains("占用") {
            (
                format!("端口 {port} 被占用（可能已运行 LocalSend）"),
                DropStatusTone::Error,
            )
        } else {
            (
                format!(
                    "启动失败：{}",
                    craftools_core::i18n::translate(err)
                ),
                DropStatusTone::Error,
            )
        }
    } else {
        ("已停止".to_string(), DropStatusTone::Stopped)
    }
}

/// 发送失败文案：连接失败时附带 Windows 防火墙专用网络提示（crate 不改防火墙规则）。
fn outgoing_error_text(err: &str) -> String {
    let t = err.trim();
    if t.contains("连接对端失败") && !t.contains("防火墙") {
        format!(
            "{}（请检查 Windows 防火墙是否允许专用网络）",
            craftools_core::i18n::translate(t)
        )
    } else {
        craftools_core::i18n::translate(t).into_owned()
    }
}

/// 把按文件上报的进度按 session 聚合为每个传输一行，保持首次出现顺序。
pub(crate) fn aggregate_progress(list: &[TransferProgress]) -> Vec<DropProgressView> {
    struct Agg {
        session_id: String,
        first_name: String,
        file_count: usize,
        bytes_done: u64,
        bytes_total: u64,
        speed_bps: u64,
    }
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Agg> = HashMap::new();
    for p in list {
        if !map.contains_key(&p.session_id) {
            order.push(p.session_id.clone());
            map.insert(
                p.session_id.clone(),
                Agg {
                    session_id: p.session_id.clone(),
                    first_name: p.file_name.clone(),
                    file_count: 0,
                    bytes_done: 0,
                    bytes_total: 0,
                    speed_bps: 0,
                },
            );
        }
        if let Some(a) = map.get_mut(&p.session_id) {
            a.file_count += 1;
            a.bytes_done = a.bytes_done.saturating_add(p.bytes_done);
            a.bytes_total = a.bytes_total.saturating_add(p.bytes_total);
            a.speed_bps = a.speed_bps.saturating_add(p.speed_bps);
        }
    }
    order
        .into_iter()
        .filter_map(|id| map.remove(&id))
        .map(|a| {
            let title = if a.file_count <= 1 {
                a.first_name
            } else {
                format!("{} 等 {} 个文件", a.first_name, a.file_count)
            };
            let fraction = if a.bytes_total == 0 {
                0.0
            } else {
                (a.bytes_done as f64 / a.bytes_total as f64).clamp(0.0, 1.0) as f32
            };
            DropProgressView {
                session_id: a.session_id,
                title,
                detail: format!(
                    "{} / {} · {}/s",
                    util::format_size(a.bytes_done),
                    util::format_size(a.bytes_total),
                    util::format_size(a.speed_bps)
                ),
                fraction,
            }
        })
        .collect()
}

/// 直接打开系统文件选择对话框挑选多个互传文件（仅普通文件，crate 会再次校验）。
fn pick_drop_files(start_dir: &Path) -> Vec<PathBuf> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, IShellItem, IShellItemArray,
        SHCreateItemFromParsingName, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| -> Option<Vec<PathBuf>> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let options = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(
                    options
                        | FOS_FORCEFILESYSTEM
                        | FOS_FILEMUSTEXIST
                        | FOS_PATHMUSTEXIST
                        | FOS_ALLOWMULTISELECT,
                )
                .ok()?;
            let all_name: Vec<u16> = craftools_core::i18n::translate("所有文件")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let all_spec: Vec<u16> = "*.*".encode_utf16().chain(Some(0)).collect();
            let filters = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(all_name.as_ptr()),
                pszSpec: PCWSTR(all_spec.as_ptr()),
            }];
            let _ = dialog.SetFileTypes(&filters);
            let title = HSTRING::from(
                craftools_core::i18n::translate("选择要通过 LocalSend 发送的文件（可多选）").as_ref(),
            );
            let _ = dialog.SetTitle(&title);
            let start_wide: Vec<u16> =
                start_dir.to_string_lossy().encode_utf16().chain(Some(0)).collect();
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start_wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
            dialog.Show(GetForegroundWindow()).ok()?;
            let items: IShellItemArray = dialog.GetResults().ok()?;
            let count = items.GetCount().ok()?;
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(item) = items.GetItemAt(i) else {
                    continue;
                };
                let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                    continue;
                };
                if let Ok(path) = windows::core::PWSTR(name.0).to_string() {
                    paths.push(PathBuf::from(path));
                }
                CoTaskMemFree(Some(name.0 as *const _));
            }
            Some(paths)
        })();
        if initialized {
            CoUninitialize();
        }
        picked.unwrap_or_default()
    }
}

/// 结束事件只写入方向与 session 均匹配的进度对话框；发送端在拿到 transfer_id 前允许空 id。
fn apply_transfer_dialog_done(
    dialog: &mut Option<TransferDialogState>,
    incoming: bool,
    session_id: &str,
    done: TransferDialogDone,
) {
    if let Some(dlg) = dialog.as_mut() {
        let matches = dlg.incoming == incoming
            && dlg
                .session_id
                .as_deref()
                .is_none_or(|id| id.is_empty() || id == session_id);
        if matches {
            dlg.done = Some(done);
        }
    }
}

impl CraftoolsApp {
    /// 初始化互传运行态：配置启用时在后台启动服务，否则保持停止且不创建任何 socket。
    pub(crate) fn init_drop_runtime(&mut self) {
        if self.config.drop_enabled {
            self.restart_drop_service();
        }
    }

    /// 按当前配置重启互传服务：旧服务在后台线程 `shutdown()` 后启动新服务。
    pub(crate) fn restart_drop_service(&mut self) {
        let old = self.drop.service.take();
        self.drop.generation = self.drop.generation.wrapping_add(1);
        let gen = self.drop.generation;
        self.drop.starting = false;
        self.drop.status = DropStatus::Stopped;
        self.drop.snapshot = None;
        self.drop.start_error = None;
        self.drop.pending_incoming = None;
        self.drop.transfer_dialog = None;
        self.sync_drop_modal_flag();
        self.drop.refreshing_until = None;
        self.drop.last_send_attempt = None;
        self.drop.pin_prompt = None;
        self.drop.pin_error = None;
        self.drop.last_incoming = None;
        self.drop.last_outgoing = None;
        if !self.config.drop_enabled {
            if let Some(svc) = old {
                let _ = std::thread::Builder::new()
                    .name("craftools-drop-stop".to_string())
                    .spawn(move || svc.shutdown());
            }
            self.sync_awake_tray_state();
            self.settings_dirty = true;
            return;
        }
        let opts = match build_drop_options(&self.config) {
            Ok(o) => o,
            Err(e) => {
                if let Some(svc) = old {
                    let _ = std::thread::Builder::new()
                        .name("craftools-drop-stop".to_string())
                        .spawn(move || svc.shutdown());
                }
                self.drop.start_error = Some(e.clone());
                self.set_status(format!("LocalSend启动失败：{e}"), false);
                self.sync_awake_tray_state();
                self.settings_dirty = true;
                return;
            }
        };
        self.drop.starting = true;
        let em = self.emitter.clone();
        let spawned = std::thread::Builder::new()
            .name("craftools-drop-ctl".to_string())
            .spawn(move || {
                if let Some(svc) = old {
                    svc.shutdown();
                }
                let (tx, rx) = mpsc::channel::<DropEvent>();
                let em_fwd = em.clone();
                let _ = std::thread::Builder::new()
                    .name("craftools-drop-events".to_string())
                    .spawn(move || {
                        while let Ok(ev) = rx.recv() {
                            em_fwd.send(AppEvent::DropEvent {
                                generation: gen,
                                event: ev,
                            });
                        }
                    });
                let outcome = match DropService::start(opts, tx) {
                    Ok(svc) => Ok(svc),
                    Err(e) => Err(format!("{e:#}")),
                };
                em.send(AppEvent::DropStarted {
                    generation: gen,
                    outcome: DropStartOutcome(outcome),
                });
            });
        if let Err(e) = spawned {
            self.drop.starting = false;
            self.drop.start_error = Some(format!("启动 LocalSend 线程失败: {e}"));
            self.set_status(format!("启动 LocalSend 失败: {e}"), false);
        }
        self.sync_awake_tray_state();
        self.settings_dirty = true;
        self.launcher_dirty = true;
    }

    /// 处理后台启动结果；过期世代的服务立即在后台关闭，不阻塞主线程。
    pub(crate) fn handle_drop_started(&mut self, generation: u64, outcome: DropStartOutcome) {
        if generation != self.drop.generation {
            if let Ok(svc) = outcome.0 {
                let _ = std::thread::Builder::new()
                    .name("craftools-drop-stale".to_string())
                    .spawn(move || svc.shutdown());
            }
            return;
        }
        self.drop.starting = false;
        match outcome.0 {
            Ok(svc) => {
                self.drop.service = Some(svc);
                self.drop.start_error = None;
                self.refresh_drop_snapshot();
                craftools_core::log_info!("LocalSend服务已启动");
            }
            Err(e) => {
                self.drop.service = None;
                self.drop.start_error = Some(e.clone());
                craftools_core::log_warn!("LocalSend启动失败: {e}");
                let port = effective_drop_port(&self.config);
                self.drop.status = if e.contains("无法监听") || e.contains("占用") {
                    DropStatus::PortInUse { port }
                } else {
                    DropStatus::Stopped
                };
                self.set_status(format!("LocalSend启动失败：{e}"), false);
                if !self.window_visible {
                    self.notify_tray_reveal("Craftools LocalSend", &format!("启动失败：{e}"), None);
                }
                self.sync_awake_tray_state();
            }
        }
        self.settings_dirty = true;
        self.launcher_dirty = true;
    }

    /// 读取服务最新快照并同步托盘可用性/设置脏标记。
    pub(crate) fn refresh_drop_snapshot(&mut self) {
        if let Some(svc) = &self.drop.service {
            let snap = svc.snapshot();
            // 注意：snapshot.active_incoming 在已接受/自动接收的传输期间也会保留，不能据此重弹确认框；
            // 待确认请求只由 IncomingRequest 事件建立，并在接受/拒绝/完成时清除。
            self.drop.status = snap.status.clone();
            self.drop.snapshot = Some(snap);
        }
        self.sync_awake_tray_state();
        self.settings_dirty = true;
        self.launcher_dirty = true;
    }

    /// 处理互传服务事件（已按世代过滤）。
    pub(crate) fn handle_drop_event(&mut self, generation: u64, event: DropEvent) {
        if generation != self.drop.generation {
            return;
        }
        let mut notify: Option<(String, Option<PathBuf>)> = None;
        match event {
            DropEvent::Status(status) => {
                self.drop.status = status;
                self.refresh_drop_snapshot();
            }
            DropEvent::IncomingRequest(req) => {
                self.drop.pending_incoming = Some(req.clone());
                self.sync_drop_modal_flag();
                self.focus_drop_settings();
                self.set_status(format!("收到来自 {} 的 LocalSend 请求", req.sender.alias), true);
                self.refresh_drop_snapshot();
            }
            DropEvent::OutgoingFinished {
                session_id,
                ok,
                error,
                skipped_files,
            } => {
                self.refresh_drop_snapshot();
                if ok {
                    self.drop.pin_prompt = None;
                    self.drop.pin_error = None;
                    self.drop.last_send_attempt = None;
                    let text = if skipped_files.is_empty() {
                        "文件发送完成".to_string()
                    } else {
                        format!("发送完成，但以下文件未被接收：{}", skipped_files.join("、"))
                    };
                    self.finish_transfer_dialog(false, &session_id, true, text.clone(), Vec::new(), None);
                    self.drop.last_outgoing = Some(OutcomeNote {
                        ok: true,
                        text: text.clone(),
                    });
                    if !self.window_visible {
                        notify = Some((text.clone(), None));
                    }
                    self.set_status(text, true);
                } else {
                    let err = error.unwrap_or_else(|| "发送失败".to_string());
                    if err.contains("401") {
                        if let Some(attempt) = self.drop.last_send_attempt.clone() {
                            self.drop.pin_prompt = Some(attempt);
                            self.drop.pin_error = Some(err);
                            self.drop.last_outgoing = None;
                            // 收起进度窗回到设置页的 PIN 补输卡片。
                            if self.drop.transfer_dialog.as_ref().is_some_and(|d| !d.incoming) {
                                self.drop.transfer_dialog = None;
                                self.sync_drop_modal_flag();
                            }
                            self.focus_drop_settings();
                            if !self.window_visible {
                                notify = Some(("对方需要 PIN，请在设置中重新发送".to_string(), None));
                            }
                            self.set_status("对方需要 PIN，请输入后重新发送", false);
                        } else {
                            self.drop.last_send_attempt = None;
                            let text = outgoing_error_text(&err);
                            self.finish_transfer_dialog(false, &session_id, false, text.clone(), Vec::new(), None);
                            self.drop.last_outgoing = Some(OutcomeNote {
                                ok: false,
                                text: text.clone(),
                            });
                            self.set_status(text, false);
                        }
                    } else {
                        self.drop.last_send_attempt = None;
                        let text = outgoing_error_text(&err);
                        self.finish_transfer_dialog(false, &session_id, false, text.clone(), Vec::new(), None);
                        self.drop.last_outgoing = Some(OutcomeNote {
                            ok: false,
                            text: text.clone(),
                        });
                        if !self.window_visible {
                            notify = Some((text.clone(), None));
                        }
                        self.set_status(text, false);
                    }
                }
            }
            DropEvent::IncomingFinished {
                session_id,
                files,
                ok,
                error,
                inline_text,
            } => {
                if self
                    .drop
                    .pending_incoming
                    .as_ref()
                    .is_some_and(|r| r.session_id == session_id)
                {
                    self.drop.pending_incoming = None;
                    self.sync_drop_modal_flag();
                }
                self.refresh_drop_snapshot();
                if ok {
                    let n = files.len();
                    let dir = effective_drop_receive_dir(&self.config).display().to_string();
                    let is_inline_message = inline_text.is_some();
                    let preview_text = inline_text
                        .as_deref()
                        .map(|t| t.trim_end_matches(['\r', '\n']).to_string())
                        .or_else(|| read_received_text_preview(&files));
                    let text = if is_inline_message {
                        let copied = inline_text
                            .as_deref()
                            .map(crate::winutil::copy_text_to_clipboard)
                            .map(|r| r.is_ok())
                            .unwrap_or(false);
                        if copied {
                            "已接收文字消息，已复制到剪贴板".to_string()
                        } else {
                            "已接收文字消息".to_string()
                        }
                    } else if n == 1 {
                        format!("已接收文件到 {dir}")
                    } else {
                        format!("已接收 {n} 个文件到 {dir}")
                    };
                    self.drop.last_incoming = Some(LastIncoming {
                        ok: true,
                        files: files.clone(),
                        error: None,
                        preview_text: preview_text.clone(),
                        inline_message: is_inline_message,
                    });
                    self.finish_transfer_dialog(
                        true,
                        &session_id,
                        true,
                        text.clone(),
                        files.clone(),
                        preview_text,
                    );
                    if !self.window_visible {
                        notify = Some((text.clone(), files.first().cloned()));
                    }
                    self.set_status(text, true);
                } else {
                    let err = error.unwrap_or_else(|| "接收未完成".to_string());
                    let neutral = err.contains("已拒绝") || err.contains("已取消");
                    self.drop.last_incoming = Some(LastIncoming {
                        ok: false,
                        files: Vec::new(),
                        error: Some(err.clone()),
                        preview_text: None,
                        inline_message: false,
                    });
                    let display = incoming_failure_text(&err);
                    self.finish_transfer_dialog(
                        true,
                        &session_id,
                        false,
                        display.clone(),
                        Vec::new(),
                        None,
                    );
                    if !neutral && !self.window_visible {
                        notify = Some((display.clone(), None));
                    }
                    self.set_status(display, neutral);
                }
            }
            DropEvent::Progress(p) => {
                self.refresh_drop_snapshot();
                let incoming = p.direction == TransferDirection::Incoming;
                if let Some(dlg) = self.drop.transfer_dialog.as_mut() {
                    if dlg.incoming == incoming && dlg.session_id.is_none() {
                        dlg.session_id = Some(p.session_id.clone());
                    }
                } else {
                    // 自动接收（未开启接收前确认）或未预期的新传输：同样弹出进度对话框。
                    let peer_alias = if incoming {
                        self.drop
                            .snapshot
                            .as_ref()
                            .and_then(|s| s.active_incoming.as_ref())
                            .map(|r| r.sender.alias.clone())
                            .unwrap_or_default()
                    } else {
                        self.drop
                            .last_send_attempt
                            .as_ref()
                            .map(|a| a.device_alias.clone())
                            .unwrap_or_default()
                    };
                    self.drop.transfer_dialog = Some(TransferDialogState {
                        session_id: Some(p.session_id.clone()),
                        incoming,
                        peer_alias,
                        done: None,
                    });
                    self.sync_drop_modal_flag();
                    if incoming {
                        self.focus_drop_settings();
                    }
                }
            }
            DropEvent::DeviceFound(_) | DropEvent::DeviceLost(_) => {
                self.drop.refreshing_until = None;
                self.refresh_drop_snapshot();
            }
            DropEvent::HistoryUpdated => {}
        }
        if let Some((text, reveal)) = notify {
            self.notify_tray_reveal("Craftools LocalSend", &text, reveal.as_deref());
        }
        self.settings_dirty = true;
    }

    /// 将对应方向的传输进度对话框切换为完成结果并保留显示，直到用户点击「关闭」。
    fn finish_transfer_dialog(
        &mut self,
        incoming: bool,
        session_id: &str,
        ok: bool,
        text: String,
        files: Vec<PathBuf>,
        preview_text: Option<String>,
    ) {
        apply_transfer_dialog_done(
            &mut self.drop.transfer_dialog,
            incoming,
            session_id,
            TransferDialogDone {
                ok,
                text,
                files,
                preview_text,
            },
        );
    }

    /// 关闭传输进度/结果对话框（不影响底部最近一次结果卡片）。
    pub(crate) fn drop_dismiss_transfer_dialog(&mut self) {
        if self.drop.transfer_dialog.take().is_some() {
            self.sync_drop_modal_flag();
            self.settings_dirty = true;
            self.refresh_drop_snapshot();
        }
    }

    /// 同步设置窗口的「接收确认/传输进度对话框」标记：对话框显示期间失焦不自动隐藏。
    fn sync_drop_modal_flag(&self) {
        if let Some(handle) = &self.settings_window {
            let active =
                self.drop.pending_incoming.is_some() || self.drop.transfer_dialog.is_some();
            handle.bridge.set_incoming_modal(active);
        }
    }

    /// 切到设置页「LocalSend」并显示窗口（接收确认弹窗共用）。
    pub(crate) fn focus_drop_settings(&mut self) {
        self.hotkey_capture = None;
        if self.settings_tab != SettingsTab::Drop {
            self.settings_tab = SettingsTab::Drop;
            self.settings_tab_nonce = self.settings_tab_nonce.wrapping_add(1);
        }
        if !(self.window_visible && self.view == View::Settings) {
            self.open_settings();
            self.show_window();
        } else {
            self.settings_dirty = true;
            self.sync_settings_model();
            if let Some(handle) = &self.settings_window {
                handle.bridge.request_focus();
            }
        }
    }

    /// 把应用态映射为设置页「LocalSend」只读视图。
    pub(crate) fn build_drop_view(&self) -> DropView {
        let cfg = &self.config;
        let state = &self.drop;
        let running = state.service.is_some() && !state.starting;
        let (status_text, status_tone) = status_view(
            running,
            &state.status,
            state.starting,
            state.start_error.as_deref(),
            effective_drop_port(cfg),
        );

        let now = now_unix_secs();
        let devices: Vec<DropDeviceView> = state
            .snapshot
            .as_ref()
            .map(|s| {
                s.devices
                    .iter()
                    .map(|d| {
                        let dtype = d.device_type.trim();
                        let dtype = if dtype.is_empty() { None } else { Some(dtype) };
                        let detail = match (
                            d.device_model.as_deref().map(str::trim).filter(|x| !x.is_empty()),
                            dtype,
                        ) {
                            (Some(model), Some(kind)) => format!("{model} · {kind}"),
                            (Some(model), None) => model.to_string(),
                            (None, Some(kind)) => kind.to_string(),
                            (None, None) => String::new(),
                        };
                        DropDeviceView {
                            fingerprint: d.fingerprint.clone(),
                            alias: d.alias.clone(),
                            detail,
                            meta: format!(
                                "{} · {} · {}",
                                d.ip,
                                d.protocol,
                                craftools_core::i18n::translate(&last_seen_label(d.last_seen, now))
                            ),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let incoming = state.pending_incoming.as_ref().map(|req| {
            let total_size: u64 = req.files.iter().map(|f| f.size).sum();
            let inline_text = req.inline_text_preview();
            let message_preview = inline_text.map(|t| preview_excerpt(t.trim_end_matches(['\r', '\n']), 4000));
            DropIncomingView {
                session_id: req.session_id.clone(),
                sender_alias: req.sender.alias.clone(),
                sender_detail: format!(
                    "{} · {} · 指纹 {}",
                    req.sender.ip,
                    req.sender.protocol,
                    short_fingerprint(&req.sender.fingerprint)
                ),
                files: req
                    .files
                    .iter()
                    .take(5)
                    .map(|f| DropFileView {
                        name: f.file_name.clone(),
                        size_label: util::format_size(f.size),
                        kind: craftools_core::i18n::translate(&friendly_file_kind(
                            f.file_type.as_deref(),
                            &f.file_name,
                        ))
                        .into_owned(),
                    })
                    .collect(),
                total_files: req.files.len(),
                total_size: util::format_size(total_size),
                pin_required: req.pin_required,
                remaining_secs: req.deadline_unix.saturating_sub(now),
                text_preview: message_preview,
                is_text_message: inline_text.is_some(),
            }
        });

        let (outgoing_raw, incoming_raw) = state
            .snapshot
            .as_ref()
            .map(|s| (s.outgoing.as_slice(), s.incoming.as_slice()))
            .unwrap_or((&[], &[]));
        // 防御性区分方向，避免底层快照字段顺序变化把发送/接收混在一起。
        let outgoing_src: Vec<TransferProgress> = outgoing_raw
            .iter()
            .filter(|p| p.direction == TransferDirection::Outgoing)
            .cloned()
            .collect();
        let incoming_src: Vec<TransferProgress> = incoming_raw
            .iter()
            .filter(|p| p.direction == TransferDirection::Incoming)
            .cloned()
            .collect();

        let pin_prompt = state.pin_prompt.as_ref().map(|a| DropPinPromptView {
            device_alias: a.device_alias.clone(),
            files_label: files_label(&a.files),
            error: state
                .pin_error
                .clone()
                .unwrap_or_else(|| "对方要求 PIN 后才能接收文件".to_string()),
        });

        let last_outgoing = state.last_outgoing.as_ref().map(|n| DropResultView {
            ok: n.ok,
            text: n.text.clone(),
            can_reveal: false,
            text_preview: None,
        });
        let last_incoming = state.last_incoming.as_ref().map(|last| {
            if last.ok {
                let n = last.files.len();
                let dir = effective_drop_receive_dir(cfg).display().to_string();
                DropResultView {
                    ok: true,
                    text: if last.inline_message {
                        "已接收文字消息（已复制到剪贴板）".to_string()
                    } else if n == 1 {
                        format!("已接收文件到 {dir}")
                    } else {
                        format!("已接收 {n} 个文件到 {dir}")
                    },
                    can_reveal: !last.files.is_empty(),
                    text_preview: last
                        .preview_text
                        .as_deref()
                        .map(|t| preview_excerpt(t, 480)),
                }
            } else {
                DropResultView {
                    ok: false,
                    text: incoming_failure_text(last.error.as_deref().unwrap_or("")),
                    can_reveal: false,
                    text_preview: None,
                }
            }
        });

        let transfer = state.transfer_dialog.as_ref().map(|dlg| {
            let source = if dlg.incoming {
                &incoming_src
            } else {
                &outgoing_src
            };
            let items = match &dlg.session_id {
                Some(id) => {
                    let filtered: Vec<TransferProgress> = source
                        .iter()
                        .filter(|p| &p.session_id == id)
                        .cloned()
                        .collect();
                    aggregate_progress(&filtered)
                }
                None => Vec::new(),
            };
            let result = dlg.done.as_ref().map(|d| DropResultView {
                ok: d.ok,
                text: d.text.clone(),
                can_reveal: d.ok && dlg.incoming && !d.files.is_empty(),
                text_preview: d.preview_text.as_deref().map(|t| preview_excerpt(t, 480)),
            });
            DropTransferView {
                session_id: dlg.session_id.clone().unwrap_or_default(),
                incoming: dlg.incoming,
                peer_alias: dlg.peer_alias.clone(),
                items,
                result,
            }
        });

        let default_receive = craftools_core::paths::default_drop_receive_dir()
            .display()
            .to_string();
        let configured_receive = cfg
            .drop_receive_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_receive.clone());
        DropView {
            enabled: cfg.drop_enabled,
            starting: state.starting,
            running,
            refreshing: state.refreshing_until.is_some_and(|t| t > Instant::now()),
            status_text,
            status_tone,
            fingerprint: state
                .snapshot
                .as_ref()
                .map(|s| short_fingerprint(&s.local_fingerprint))
                .unwrap_or_default(),
            device_name: cfg
                .drop_device_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| effective_drop_device_name(cfg)),
            device_name_placeholder: computer_name(),
            port: effective_drop_port(cfg).to_string(),
            receive_dir: configured_receive,
            receive_dir_placeholder: default_receive,
            require_confirm: cfg.drop_require_confirm,
            pin: cfg.drop_pin.clone().unwrap_or_default(),
            encryption: cfg.drop_encryption,
            devices,
            incoming,
            transfer,
            outgoing: aggregate_progress(&outgoing_src),
            incoming_progress: aggregate_progress(&incoming_src),
            pin_prompt,
            last_outgoing,
            last_incoming,
        }
    }

    /// 校验并保存名称/端口/接收目录/PIN，持久化后按新配置重启服务。
    fn apply_drop_fields(
        &mut self,
        device_name: &str,
        port: &str,
        receive_dir: &str,
        pin: &str,
        status_ok: &str,
    ) -> bool {
        let port_n = match parse_drop_port(port) {
            Ok(p) => p,
            Err(e) => {
                self.set_status(e, false);
                return false;
            }
        };
        let pin_n = match parse_drop_pin(pin) {
            Ok(p) => p,
            Err(e) => {
                self.set_status(e, false);
                return false;
            }
        };
        let dn = device_name.trim();
        let rd = receive_dir.trim();
        self.config.drop_device_name = if dn.is_empty() { None } else { Some(dn.to_string()) };
        self.config.drop_port = port_n;
        self.config.drop_receive_dir = if rd.is_empty() { None } else { Some(rd.to_string()) };
        self.config.drop_pin = pin_n;
        if !self.persist_config() {
            return false;
        }
        self.restart_drop_service();
        self.sync_settings_buffers();
        self.set_status(status_ok, true);
        true
    }

    /// 托盘右键菜单与全局热键共用的快捷开关：直接切换开启/关闭，不改设置页其他字段。
    pub(crate) fn toggle_drop_enabled(&mut self) {
        let enabled = !self.config.drop_enabled;
        self.drop_set_enabled(enabled);
        if !self.window_visible && self.config.drop_enabled == enabled {
            let text = if enabled {
                "正在开启 LocalSend…"
            } else {
                "已关闭 LocalSend"
            };
            self.notify_tray_reveal("LocalSend", text, None);
        }
    }

    pub(crate) fn drop_set_enabled(&mut self, enabled: bool) {
        if self.config.drop_enabled == enabled {
            return;
        }
        self.config.drop_enabled = enabled;
        if !self.persist_config() {
            self.config.drop_enabled = !enabled;
            return;
        }
        self.restart_drop_service();
        self.set_status(
            if enabled {
                "正在启动 LocalSend…"
            } else {
                "LocalSend 已关闭"
            },
            true,
        );
    }

    pub(crate) fn drop_save_fields(
        &mut self,
        device_name: String,
        port: String,
        receive_dir: String,
        pin: String,
    ) {
        let msg = if self.config.drop_enabled {
            "LocalSend 设置已保存，服务正在重启…"
        } else {
            "LocalSend 设置已保存"
        };
        self.apply_drop_fields(&device_name, &port, &receive_dir, &pin, msg);
    }

    pub(crate) fn drop_pick_receive_dir(
        &mut self,
        device_name: String,
        port: String,
        receive_dir: String,
        pin: String,
    ) {
        let default = craftools_core::paths::default_drop_receive_dir();
        let configured = receive_dir.trim();
        let start = if configured.is_empty() {
            default.clone()
        } else {
            PathBuf::from(configured)
        };
        let start = if start.exists() {
            start
        } else {
            start
                .parent()
                .filter(|p| p.exists())
                .map(Path::to_path_buf)
                .unwrap_or(default)
        };
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(true);
        }
        let picked = crate::settings::pick_folder(&start);
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(false);
        }
        if let Some(dir) = picked {
            let path = dir.display().to_string();
            let msg = if self.config.drop_enabled {
                "接收目录已更新，服务正在重启…"
            } else {
                "接收目录已更新"
            };
            self.apply_drop_fields(&device_name, &port, &path, &pin, msg);
        }
    }

    pub(crate) fn drop_set_require_confirm(&mut self, enabled: bool) {
        if self.config.drop_require_confirm == enabled {
            return;
        }
        self.config.drop_require_confirm = enabled;
        if !self.persist_config() {
            self.config.drop_require_confirm = !enabled;
            return;
        }
        if self.config.drop_enabled {
            self.restart_drop_service();
        }
        self.set_status(
            if enabled {
                "已开启接收前确认"
            } else {
                "已关闭接收前确认，将自动接收文件"
            },
            true,
        );
    }

    pub(crate) fn drop_set_encryption(&mut self, enabled: bool) {
        if self.config.drop_encryption == enabled {
            return;
        }
        self.config.drop_encryption = enabled;
        if !self.persist_config() {
            self.config.drop_encryption = !enabled;
            return;
        }
        let suffix = if self.config.drop_enabled { "，服务正在重启…" } else { "" };
        let suffix = craftools_core::i18n::translate(suffix);
        if self.config.drop_enabled {
            self.restart_drop_service();
        }
        self.set_status(
            if enabled {
                format!("已开启 HTTPS 加密传输{suffix}")
            } else {
                format!("已关闭加密传输（明文 HTTP）{suffix}")
            },
            true,
        );
    }

    pub(crate) fn drop_refresh_devices(&mut self) {
        if self.drop.service.is_none() {
            self.set_status("LocalSend 服务未启动", false);
            return;
        }
        if let Some(svc) = &self.drop.service {
            svc.command(DropCommand::RefreshDevices);
        }
        self.drop.refreshing_until = Some(Instant::now() + Duration::from_secs(5));
        self.set_status("正在刷新附近设备…", true);
    }

    pub(crate) fn drop_pick_and_send(&mut self, fingerprint: String) {
        if self.drop.service.is_none() {
            self.set_status("LocalSend 服务未启动", false);
            return;
        }
        let device = self
            .drop
            .snapshot
            .as_ref()
            .and_then(|s| s.devices.iter().find(|d| d.fingerprint == fingerprint).cloned());
        let Some(dev) = device else {
            self.set_status("未找到目标设备，请刷新附近设备后重试", false);
            return;
        };
        let default = craftools_core::paths::default_drop_receive_dir();
        let start = default
            .parent()
            .filter(|p| p.exists())
            .map(Path::to_path_buf)
            .unwrap_or(default);
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(true);
        }
        let files = pick_drop_files(&start);
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(false);
        }
        if files.is_empty() {
            return;
        }
        let count = files.len();
        self.drop.last_send_attempt = Some(SendAttempt {
            device_fingerprint: dev.fingerprint.clone(),
            device_alias: dev.alias.clone(),
            files: files.clone(),
        });
        self.drop.last_outgoing = None;
        // 弹出紧凑进度窗口，传输期间与完成后都停留在窗口中展示进度/结果。
        self.drop.transfer_dialog = Some(TransferDialogState {
            session_id: None,
            incoming: false,
            peer_alias: dev.alias.clone(),
            done: None,
        });
        self.sync_drop_modal_flag();
        self.focus_drop_settings();
        let cmd = DropCommand::SendFiles {
            device_fingerprint: dev.fingerprint,
            files,
            pin: None,
        };
        if let Some(svc) = &self.drop.service {
            svc.command(cmd);
        }
        self.set_status(format!("正在向 {} 发送 {} 个文件…", dev.alias, count), true);
    }

    pub(crate) fn drop_accept_incoming(&mut self, session_id: String) {
        let Some(req) = self
            .drop
            .pending_incoming
            .as_ref()
            .filter(|r| r.session_id == session_id)
            .cloned()
        else {
            return;
        };
        let is_message = req.is_inline_text_message();
        self.drop.pending_incoming = None;
        // 接受后不关闭紧凑窗口，直接切换为进度对话框；传输完成后保留结果直到用户关闭。
        self.drop.transfer_dialog = Some(TransferDialogState {
            session_id: Some(session_id.clone()),
            incoming: true,
            peer_alias: req.sender.alias,
            done: None,
        });
        self.sync_drop_modal_flag();
        if let Some(svc) = &self.drop.service {
            svc.command(DropCommand::AcceptIncoming(session_id));
        }
        self.refresh_drop_snapshot();
        self.set_status(
            if is_message {
                "已接受，正在接收文字消息…"
            } else {
                "已接受，正在接收文件…"
            },
            true,
        );
    }

    pub(crate) fn drop_reject_incoming(&mut self, session_id: String) {
        let matches = self
            .drop
            .pending_incoming
            .as_ref()
            .is_some_and(|r| r.session_id == session_id);
        if !matches {
            return;
        }
        self.drop.pending_incoming = None;
        self.sync_drop_modal_flag();
        if let Some(svc) = &self.drop.service {
            svc.command(DropCommand::RejectIncoming(session_id));
        }
        self.refresh_drop_snapshot();
        self.set_status("已拒绝接收", true);
    }

    pub(crate) fn drop_cancel_transfer(&mut self, session_id: String) {
        if let Some(svc) = &self.drop.service {
            svc.command(DropCommand::CancelSession(session_id));
            self.set_status("正在取消传输…", true);
        }
    }

    pub(crate) fn drop_submit_send_pin(&mut self, pin: String) {
        let Some(attempt) = self
            .drop
            .pin_prompt
            .clone()
            .or_else(|| self.drop.last_send_attempt.clone())
        else {
            return;
        };
        let trimmed = pin.trim();
        if trimmed.is_empty() {
            self.drop.pin_error = Some("请输入 PIN".to_string());
            self.set_status("请输入 PIN", false);
            return;
        }
        if self.drop.service.is_none() {
            self.set_status("LocalSend 服务未启动", false);
            return;
        }
        self.drop.pin_prompt = None;
        self.drop.pin_error = None;
        self.drop.last_send_attempt = Some(attempt.clone());
        self.drop.last_outgoing = None;
        self.drop.transfer_dialog = Some(TransferDialogState {
            session_id: None,
            incoming: false,
            peer_alias: attempt.device_alias.clone(),
            done: None,
        });
        self.sync_drop_modal_flag();
        self.focus_drop_settings();
        let cmd = DropCommand::SendFiles {
            device_fingerprint: attempt.device_fingerprint,
            files: attempt.files,
            pin: Some(trimmed.to_string()),
        };
        if let Some(svc) = &self.drop.service {
            svc.command(cmd);
        }
        self.set_status("正在使用 PIN 重新发送…", true);
    }

    pub(crate) fn drop_cancel_send_pin(&mut self) {
        self.drop.pin_prompt = None;
        self.drop.pin_error = None;
        self.drop.last_send_attempt = None;
        self.set_status("已取消发送", true);
    }

    pub(crate) fn drop_copy_last_incoming_text(&mut self) {
        let text = self
            .drop
            .last_incoming
            .as_ref()
            .filter(|l| l.ok)
            .and_then(|l| l.preview_text.clone());
        let Some(text) = text else {
            self.set_status("没有可复制的文字内容", false);
            return;
        };
        match crate::winutil::copy_text_to_clipboard(&text) {
            Ok(()) => self.set_status("已复制文字内容到剪贴板", true),
            Err(e) => self.set_status(format!("复制失败: {e:#}"), false),
        }
    }

    pub(crate) fn drop_reveal_last_incoming(&mut self) {
        let first = self
            .drop
            .last_incoming
            .as_ref()
            .filter(|l| l.ok)
            .and_then(|l| l.files.first().cloned());
        let Some(path) = first else {
            self.set_status("没有可定位的接收文件", false);
            return;
        };
        match crate::winutil::reveal_in_explorer(&path) {
            Ok(()) => self.set_status(format!("已定位: {}", path.display()), true),
            Err(e) => self.set_status(format!("定位失败: {e:#}"), false),
        }
    }

    /// 退出时显式关闭服务，最多等待 1.2 秒，避免阻塞退出或留下监听端口。
    pub(crate) fn shutdown_drop_blocking(&mut self) {
        self.drop.generation = self.drop.generation.wrapping_add(1);
        self.drop.starting = false;
        self.drop.pending_incoming = None;
        self.drop.transfer_dialog = None;
        self.sync_drop_modal_flag();
        if let Some(svc) = self.drop.service.take() {
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("craftools-drop-quit".to_string())
                .spawn(move || {
                    svc.shutdown();
                    let _ = tx.send(());
                });
            if spawned.is_ok() {
                let _ = rx.recv_timeout(Duration::from_millis(1200));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craftools_drop::DeviceInfo;

    fn sample_progress(session: &str, file: &str, done: u64, total: u64, speed: u64) -> TransferProgress {
        TransferProgress {
            session_id: session.to_string(),
            direction: TransferDirection::Outgoing,
            file_id: file.to_string(),
            file_name: file.to_string(),
            bytes_done: done,
            bytes_total: total,
            speed_bps: speed,
        }
    }

    #[test]
    fn transfer_dialog_result_only_applies_to_matching_direction_and_session() {
        let mut dialog = Some(TransferDialogState {
            session_id: None,
            incoming: false,
            peer_alias: "Pixel 8".to_string(),
            done: None,
        });
        apply_transfer_dialog_done(
            &mut dialog,
            false,
            "send-1",
            TransferDialogDone {
                ok: true,
                text: "文件发送完成".to_string(),
                files: Vec::new(),
                preview_text: None,
            },
        );
        assert_eq!(dialog.as_ref().unwrap().done.as_ref().unwrap().text, "文件发送完成");

        let mut incoming = Some(TransferDialogState {
            session_id: Some("recv-1".to_string()),
            incoming: true,
            peer_alias: "小米手机".to_string(),
            done: None,
        });
        apply_transfer_dialog_done(
            &mut incoming,
            true,
            "other-session",
            TransferDialogDone {
                ok: true,
                text: "不应写入".to_string(),
                files: Vec::new(),
                preview_text: None,
            },
        );
        assert!(incoming.as_ref().unwrap().done.is_none());
        apply_transfer_dialog_done(
            &mut incoming,
            false,
            "recv-1",
            TransferDialogDone {
                ok: true,
                text: "方向不匹配也不写入".to_string(),
                files: Vec::new(),
                preview_text: None,
            },
        );
        assert!(incoming.as_ref().unwrap().done.is_none());
        apply_transfer_dialog_done(
            &mut incoming,
            true,
            "recv-1",
            TransferDialogDone {
                ok: true,
                text: "已接收文字消息，已复制到剪贴板".to_string(),
                files: vec![PathBuf::from("a.txt")],
                preview_text: Some("hello".to_string()),
            },
        );
        let done = incoming.as_ref().unwrap().done.as_ref().unwrap();
        assert!(done.ok);
        assert_eq!(done.files.len(), 1);
        assert_eq!(done.preview_text.as_deref(), Some("hello"));
    }

    #[test]
    fn pin_validation_accepts_empty_or_4_to_8_digits_and_rejects_other_values() {
        assert_eq!(parse_drop_pin(""), Ok(None));
        assert_eq!(parse_drop_pin("   "), Ok(None));
        assert_eq!(parse_drop_pin("1234"), Ok(Some("1234".to_string())));
        assert_eq!(parse_drop_pin(" 87654321 "), Ok(Some("87654321".to_string())));
        assert!(parse_drop_pin("123").is_err());
        assert!(parse_drop_pin("123456789").is_err());
        assert!(parse_drop_pin("12a4").is_err());
    }

    #[test]
    fn port_validation_rejects_zero_and_non_numeric_input() {
        assert_eq!(parse_drop_port("53317"), Ok(53317));
        assert_eq!(parse_drop_port(" 1 "), Ok(1));
        assert_eq!(parse_drop_port("65535"), Ok(65535));
        assert!(parse_drop_port("0").is_err());
        assert!(parse_drop_port("65536").is_err());
        assert!(parse_drop_port("abc").is_err());
        assert!(parse_drop_port("").is_err());
    }

    #[test]
    fn effective_drop_settings_prefer_explicit_values_and_fall_back_when_blank() {
        let cfg = AppConfig {
            drop_device_name: Some(" 书房电脑 ".to_string()),
            drop_receive_dir: Some(" D:\\Drop ".to_string()),
            ..Default::default()
        };
        assert_eq!(effective_drop_device_name(&cfg), "书房电脑");
        assert_eq!(effective_drop_receive_dir(&cfg), PathBuf::from("D:\\Drop"));
        let cfg = AppConfig {
            drop_device_name: Some("   ".to_string()),
            drop_receive_dir: Some(String::new()),
            ..Default::default()
        };
        let name = effective_drop_device_name(&cfg);
        assert!(!name.trim().is_empty());
        assert_eq!(
            effective_drop_receive_dir(&cfg),
            craftools_core::paths::default_drop_receive_dir()
        );
    }

    #[test]
    fn drop_options_reject_invalid_pin_instead_of_silently_disabling_it() {
        let cfg = AppConfig {
            drop_pin: Some("12ab".to_string()),
            ..Default::default()
        };
        assert!(build_drop_options(&cfg).is_err());
        let cfg = AppConfig {
            drop_pin: Some(String::new()),
            ..Default::default()
        };
        let opts = build_drop_options(&cfg).unwrap();
        assert_eq!(opts.pin, None);
        assert_eq!(opts.port, DEFAULT_PORT);
        assert!(opts.require_confirm);
        assert!(opts.encryption);
    }

    #[test]
    fn short_fingerprint_keeps_eight_chars_with_ellipsis() {
        assert_eq!(short_fingerprint(""), "");
        assert_eq!(short_fingerprint("12345678"), "12345678");
        assert_eq!(short_fingerprint("1234567890abcdef"), "12345678…");
    }

    #[test]
    fn progress_aggregation_sums_files_in_same_session_and_keeps_sessions_separate() {
        let list = vec![
            sample_progress("s1", "a.bin", 10, 100, 10),
            sample_progress("s2", "c.bin", 5, 10, 1),
            sample_progress("s1", "b.bin", 30, 100, 20),
        ];
        let rows = aggregate_progress(&list);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].session_id, "s1");
        assert_eq!(rows[0].title, "a.bin 等 2 个文件");
        assert!((rows[0].fraction - 0.2).abs() < 0.001);
        assert_eq!(rows[1].session_id, "s2");
        assert_eq!(rows[1].title, "c.bin");
    }

    #[test]
    fn incoming_failure_text_avoids_duplicate_prefix_and_keeps_protocol_message() {
        assert_eq!(incoming_failure_text(""), "接收未完成");
        assert_eq!(incoming_failure_text("接收确认超时"), "接收确认超时");
        assert_eq!(incoming_failure_text("接收方已拒绝"), "接收方已拒绝");
        assert_eq!(incoming_failure_text("接收目录不可写"), "接收目录不可写");
        assert_eq!(incoming_failure_text("文件校验失败"), "接收未完成：文件校验失败");
    }

    #[test]
    fn status_view_maps_listening_port_conflict_and_startup_failure_texts() {
        assert_eq!(
            status_view(true, &DropStatus::Listening { port: 53317, encrypted: true }, false, None, 53317),
            ("正在监听 0.0.0.0:53317（https）".to_string(), DropStatusTone::Active)
        );
        assert_eq!(
            status_view(true, &DropStatus::Listening { port: 53317, encrypted: false }, false, None, 53317),
            ("正在监听 0.0.0.0:53317（http）".to_string(), DropStatusTone::Active)
        );
        assert_eq!(
            status_view(true, &DropStatus::PortInUse { port: 53317 }, false, None, 53317),
            ("端口 53317 被占用（可能已运行 LocalSend）".to_string(), DropStatusTone::Error)
        );
        assert_eq!(
            status_view(false, &DropStatus::Stopped, false, None, 53317),
            ("已停止".to_string(), DropStatusTone::Stopped)
        );
        assert_eq!(
            status_view(false, &DropStatus::Stopped, true, None, 53317),
            ("正在启动…".to_string(), DropStatusTone::Starting)
        );
        assert_eq!(
            status_view(false, &DropStatus::Stopped, false, Some("无法监听 TCP 0.0.0.0:53317"), 53317),
            ("端口 53317 被占用（可能已运行 LocalSend）".to_string(), DropStatusTone::Error)
        );
        assert_eq!(
            status_view(false, &DropStatus::Stopped, false, Some("PIN 需为 4–8 位数字"), 53317),
            ("启动失败：PIN 需为 4–8 位数字".to_string(), DropStatusTone::Error)
        );
    }

    #[test]
    fn outgoing_connection_error_adds_firewall_hint_once() {
        let text = outgoing_error_text("连接对端失败: 对端无响应");
        assert!(text.contains("连接对端失败"));
        assert!(text.contains("Windows 防火墙"));
        let already = "连接对端失败: 请检查 Windows 防火墙是否允许专用网络";
        assert_eq!(outgoing_error_text(already), already);
        assert_eq!(outgoing_error_text("文件校验失败（422）"), "文件校验失败（422）");
    }

    #[test]
    fn last_seen_label_formats_recent_seconds_and_minutes() {
        let now = 1_000;
        assert_eq!(last_seen_label(now, now), "刚刚");
        assert_eq!(last_seen_label(now - 12, now), "12 秒前");
        assert_eq!(last_seen_label(now - 180, now), "3 分钟前");
        assert_eq!(last_seen_label(now + 5, now), "刚刚");
    }

    #[test]
    fn sample_device_maps_alias_model_ip_protocol_and_last_seen() {
        let d = DeviceInfo {
            alias: "手机".to_string(),
            device_model: Some("Pixel 8".to_string()),
            device_type: "mobile".to_string(),
            version: "2.2".to_string(),
            fingerprint: "abcdef1234567890".to_string(),
            port: 53317,
            protocol: "https".to_string(),
            ip: "192.168.1.20".parse().unwrap(),
            last_seen: 1_000,
        };
        assert_eq!(short_fingerprint(&d.fingerprint), "abcdef12…");
        assert_eq!(last_seen_label(d.last_seen, 1_004), "刚刚");
    }
}
