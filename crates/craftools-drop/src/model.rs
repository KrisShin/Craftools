//! 公共类型与 LocalSend v2.2 线上 DTO。
//!
//! 公共 `DeviceInfo` 带本机视角的来源 IP/发现时间，线上 `WireInfo` 只包含协议字段；
//! 两者分开是为了避免把本地运行态字段误发到局域网，也避免协议演进污染 UI 模型。
//! 所有线上 DTO 的未知字段按 serde 默认忽略，缺失的可选字段回退到协议默认值，
//! 以兼容不同版本的官方 LocalSend 客户端。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

pub const PROTOCOL_VERSION: &str = "2.2";
pub const DEFAULT_PORT: u16 = 53317;
pub const MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
pub const PROTOCOL_HTTPS: &str = "https";
pub const PROTOCOL_HTTP: &str = "http";

/// 多播 Announcement 周期。官方 LocalSend 默认 15 s；过长会让附近设备列表刷新太慢。
pub const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(15);
/// 发现设备过期时间。取 Announcement 周期的 4 倍，容忍少量丢包又不会长期展示离线设备。
pub const DEVICE_TIMEOUT: Duration = Duration::from_secs(60);
/// 接收确认等待上限。默认 60 s 自动拒绝，避免 HTTP 处理线程被无限占用。
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// 已接受但无活动的接收会话清理阈值。
pub const SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// JSON 元数据请求体上限。1000 个文件元数据通常远小于 1 MiB，限制主要防内存滥用。
pub const MAX_JSON_BODY: usize = 1024 * 1024;
pub const MAX_FILES: usize = 1000;
pub const MAX_CONNECTIONS: usize = 8;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_REQUEST_LINE: usize = 8 * 1024;
pub const MAX_QUERY_BYTES: usize = 8 * 1024;
pub const MAX_FILENAME_BYTES: usize = 255;
/// 接收目录磁盘余量下限，避免刚写完 Metadata 就把目标盘写满。
pub const DISK_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
/// LocalSend 文字消息内联在 prepare-upload `preview` 字段中的最大字节数（兼容旧版 64 KiB 限制）。
pub const MAX_INLINE_TEXT_PREVIEW_BYTES: usize = 64 * 1024;

/// 服务启动参数。默认关闭由调用方（配置/UI）决定，`DropService` 本身不读配置文件。
#[derive(Clone, Debug)]
pub struct DropOptions {
    /// 设备显示名；空白时回落为 `Craftools`。
    pub device_name: String,
    /// LocalSend 默认 53317；TCP 与 UDP 同时监听该端口。
    pub port: u16,
    /// 监听地址。正常使用 `0.0.0.0`；回环测试/自测用 `127.0.0.1` 可避免防火墙弹窗。
    pub bind_addr: IpAddr,
    /// 接收文件保存目录，不存在时启动时创建。
    pub receive_dir: PathBuf,
    /// 身份证书、密钥等数据目录，不存在时启动时创建。
    pub data_dir: PathBuf,
    /// 默认 true：每次 prepare-upload 都要人工确认；测试或受信场景可关闭。
    pub require_confirm: bool,
    /// 可选 4–8 位数字 PIN；空串在启动时归一化为 None。
    pub pin: Option<String>,
    /// 默认 true：HTTPS 自签证书 + 对端指纹校验；关闭后服务端和客户端均为明文 HTTP。
    pub encryption: bool,
    /// 是否允许作为客户端访问明文 HTTP 对端（仅旧版/关闭加密的对端）。
    pub allow_legacy_http: bool,
}

impl DropOptions {
    pub fn new(device_name: impl Into<String>, receive_dir: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            device_name: device_name.into(),
            port: DEFAULT_PORT,
            bind_addr: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            receive_dir,
            data_dir,
            require_confirm: true,
            pin: None,
            encryption: true,
            allow_legacy_http: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropStatus {
    Stopped,
    Listening { port: u16, encrypted: bool },
    PortInUse { port: u16 },
    FirewallLikelyBlocked,
}

/// 附近设备（由 Announcement、/register 或回退扫描发现）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub alias: String,
    pub device_model: Option<String>,
    pub device_type: String,
    pub version: String,
    pub fingerprint: String,
    pub port: u16,
    pub protocol: String,
    pub ip: IpAddr,
    pub last_seen: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingFile {
    /// 协议 fileId（发送方生成）。
    pub id: String,
    /// 发送方声明的原始文件名，仅用于界面展示；落盘前会净化。
    pub file_name: String,
    pub size: u64,
    pub file_type: Option<String>,
    pub sha256: Option<String>,
    /// LocalSend 文字消息内联预览（原始 UTF-8 文本，非 base64）；普通文件为 None。
    pub preview: Option<String>,
}

#[derive(Clone, Debug)]
pub struct IncomingRequest {
    pub session_id: String,
    pub sender: DeviceInfo,
    pub files: Vec<IncomingFile>,
    pub pin_required: bool,
    /// 确认等待截止时间（Unix 秒）。
    pub deadline_unix: u32,
}

impl IncomingRequest {
    /// 识别 LocalSend 文字消息：单文件、`text/plain`（或 .txt）且带非空内联 preview。
    /// 官方客户端以随机 UUID 文件名的形式发送文字消息，preview 即完整文本，无需再上传文件。
    pub fn inline_text_preview(&self) -> Option<&str> {
        if self.files.len() != 1 {
            return None;
        }
        let file = &self.files[0];
        let preview = file.preview.as_deref()?;
        if preview.is_empty() || preview.len() > MAX_INLINE_TEXT_PREVIEW_BYTES {
            return None;
        }
        let mime = file
            .file_type
            .as_deref()
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let txt_name = file.file_name.to_ascii_lowercase().ends_with(".txt");
        if mime == "text/plain" || (mime.is_empty() && txt_name) {
            Some(preview)
        } else {
            None
        }
    }

    pub fn is_inline_text_message(&self) -> bool {
        self.inline_text_preview().is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransferDirection {
    Incoming,
    Outgoing,
}

#[derive(Clone, Debug)]
pub struct TransferProgress {
    /// 进行中传输的关联 ID：Incoming 为协议 sessionId，Outgoing 为本地传输 ID（便于取消）。
    pub session_id: String,
    pub direction: TransferDirection,
    pub file_id: String,
    pub file_name: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub speed_bps: u64,
}

#[derive(Clone, Debug)]
pub enum DropEvent {
    Status(DropStatus),
    DeviceFound(DeviceInfo),
    DeviceLost(String),
    IncomingRequest(IncomingRequest),
    Progress(TransferProgress),
    IncomingFinished {
        session_id: String,
        files: Vec<PathBuf>,
        ok: bool,
        error: Option<String>,
        /// 文字消息内联文本（成功接收时携带，用于复制到剪贴板与界面预览）。
        inline_text: Option<String>,
    },
    OutgoingFinished {
        session_id: String,
        ok: bool,
        error: Option<String>,
        /// 接收方未接受的本地文件名（部分接受或 204 无需传输时）。
        skipped_files: Vec<String>,
    },
    HistoryUpdated,
}

#[derive(Clone, Debug)]
pub enum DropCommand {
    /// 接受等待确认的接收会话（当前实现为整单接受）。
    AcceptIncoming(String),
    /// 拒绝等待确认的接收会话。
    RejectIncoming(String),
    /// 向已发现设备发送本地文件；pin 为空表示不携带 PIN。
    SendFiles {
        device_fingerprint: String,
        files: Vec<PathBuf>,
        pin: Option<String>,
    },
    /// 取消发送中的本地传输 ID，或取消已接受的接收会话。
    CancelSession(String),
    /// 触发一次网段回退扫描。
    RefreshDevices,
}

#[derive(Clone, Debug)]
pub struct DropSnapshot {
    pub status: DropStatus,
    pub local_alias: String,
    pub local_fingerprint: String,
    pub devices: Vec<DeviceInfo>,
    pub active_incoming: Option<IncomingRequest>,
    pub outgoing: Vec<TransferProgress>,
    pub incoming: Vec<TransferProgress>,
}

// ---------- LocalSend v2.2 线上 DTO ----------

fn default_version() -> String {
    PROTOCOL_VERSION.to_string()
}

fn default_protocol() -> String {
    PROTOCOL_HTTPS.to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireInfo {
    pub alias: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    pub fingerprint: String,
    pub port: u16,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub download: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MulticastMessage {
    pub alias: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    pub fingerprint: String,
    pub port: u16,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub download: bool,
    #[serde(default)]
    pub announce: bool,
}

/// `/register` 请求体与 `WireInfo` 相同；响应与 `/info` 只返回身份字段。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PublicInfoResponse {
    pub alias: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    pub fingerprint: String,
    #[serde(default)]
    pub download: bool,
}

impl PublicInfoResponse {
    pub(crate) fn from_wire(info: &WireInfo) -> Self {
        Self {
            alias: info.alias.clone(),
            version: info.version.clone(),
            device_model: info.device_model.clone(),
            device_type: info.device_type.clone(),
            fingerprint: info.fingerprint.clone(),
            download: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileMetadata {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrepareUploadRequest {
    pub info: WireInfo,
    pub files: BTreeMap<String, FileMetadata>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrepareUploadResponse {
    pub session_id: String,
    pub files: BTreeMap<String, String>,
}

impl MulticastMessage {
    pub(crate) fn from_wire(info: &WireInfo, announce: bool) -> Self {
        Self {
            alias: info.alias.clone(),
            version: info.version.clone(),
            device_model: info.device_model.clone(),
            device_type: info.device_type.clone(),
            fingerprint: info.fingerprint.clone(),
            port: info.port,
            protocol: info.protocol.clone(),
            download: false,
            announce,
        }
    }
}

impl DeviceInfo {
    pub(crate) fn from_wire(wire: &WireInfo, ip: IpAddr, last_seen: u32) -> Self {
        Self {
            alias: wire.alias.clone(),
            device_model: wire.device_model.clone(),
            device_type: wire
                .device_type
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "desktop".to_string()),
            version: wire.version.clone(),
            fingerprint: wire.fingerprint.clone(),
            port: wire.port,
            protocol: wire.protocol.clone(),
            ip,
            last_seen,
        }
    }

    pub(crate) fn same_identity_fields(&self, other: &DeviceInfo) -> bool {
        self.alias == other.alias
            && self.device_model == other.device_model
            && self.device_type == other.device_type
            && self.version == other.version
            && self.fingerprint == other.fingerprint
            && self.port == other.port
            && self.protocol == other.protocol
            && self.ip == other.ip
    }
}

pub(crate) fn validate_wire_info(info: &WireInfo) -> Result<(), String> {
    validate_alias(&info.alias)?;
    if info.fingerprint.is_empty() || info.fingerprint.len() > 256 {
        return Err("fingerprint 长度非法".into());
    }
    if info.version.is_empty() || info.version.len() > 32 {
        return Err("version 长度非法".into());
    }
    if info.port == 0 {
        return Err("port 不能为 0".into());
    }
    if info.protocol != PROTOCOL_HTTPS && info.protocol != PROTOCOL_HTTP {
        return Err("protocol 只能是 http 或 https".into());
    }
    if info.alias.len() > 256 {
        return Err("alias 过长".into());
    }
    if let Some(model) = &info.device_model {
        if model.len() > 128 {
            return Err("deviceModel 过长".into());
        }
    }
    if let Some(kind) = &info.device_type {
        if kind.len() > 32 {
            return Err("deviceType 过长".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_alias(alias: &str) -> Result<(), String> {
    let trimmed = alias.trim();
    if trimmed.is_empty() {
        return Err("alias 不能为空".into());
    }
    if trimmed.len() > 256 {
        return Err("alias 过长".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("alias 不能包含控制字符".into());
    }
    Ok(())
}

pub(crate) fn validate_multicast(msg: &MulticastMessage) -> Result<WireInfo, String> {
    let wire = WireInfo {
        alias: msg.alias.clone(),
        version: msg.version.clone(),
        device_model: msg.device_model.clone(),
        device_type: msg.device_type.clone(),
        fingerprint: msg.fingerprint.clone(),
        port: msg.port,
        protocol: msg.protocol.clone(),
        download: msg.download,
    };
    validate_wire_info(&wire)?;
    Ok(wire)
}

pub(crate) fn validate_pin(pin: Option<&str>) -> Result<Option<String>, String> {
    match pin.map(str::trim).filter(|p| !p.is_empty()) {
        None => Ok(None),
        Some(p) => {
            if !(4..=8).contains(&p.len()) || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err("PIN 必须是 4–8 位数字".into());
            }
            Ok(Some(p.to_string()))
        }
    }
}

pub(crate) fn protocol_for(encryption: bool) -> &'static str {
    if encryption {
        PROTOCOL_HTTPS
    } else {
        PROTOCOL_HTTP
    }
}

pub(crate) fn transfer_error_text(status: u16) -> String {
    match status {
        400 => "请求参数无效（400）".to_string(),
        401 => "需要 PIN 或 PIN 错误（401）".to_string(),
        403 => "接收方拒绝接收（403）".to_string(),
        404 => "对端不支持该接口（404）".to_string(),
        409 => "接收方正忙，已有其他传输会话（409）".to_string(),
        422 => "文件校验失败（422）".to_string(),
        429 => "请求过于频繁，请稍后重试（429）".to_string(),
        other => format!("传输失败（HTTP {other}）"),
    }
}
