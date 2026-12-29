//! LocalSend v2.2 服务端路由与接收会话状态机。
//!
//! 安全边界（收到的文件名、长度、哈希、token 均不可信）：
//! - JSON 请求体 ≤ 1 MiB，文件数 ≤ 1000，文件名 UTF-8 ≤ 255 字节；超限直接拒绝而不是截断；
//! - 上传内容先写入接收目录内随机 `.craftools-part`，校验 SHA-256 后才通过
//!   `create_new` 占位 + 原子 rename 发布，重名自动编号，绝不覆盖已有文件；
//! - prepare 后同一时间只允许一个活动会话（协议要求），按来源 IP 绑定上传，token 用常量时间比较；
//! - PIN 按 IP 做 60 秒滑动窗口限流（5 次失败后返回 429），防止局域网暴力尝试；
//! - 用户确认通过 Condvar 等待，最长 60 秒；取消/超时/拒绝都会清理临时文件并只发一次完成事件。

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::http::{self, Connection, RequestHead, Response};
use crate::model::{
    validate_wire_info, DeviceInfo, DropEvent, IncomingFile, IncomingRequest, PrepareUploadRequest,
    PrepareUploadResponse, PublicInfoResponse, TransferDirection, TransferProgress, WireInfo,
    CONFIRM_TIMEOUT, DISK_MARGIN_BYTES, MAX_FILENAME_BYTES, MAX_FILES, MAX_INLINE_TEXT_PREVIEW_BYTES,
    MAX_JSON_BODY, SESSION_IDLE_TIMEOUT,
};
use crate::service::Inner;
use crate::util::{
    constant_time_eq, ensure_dir, free_disk_space, hex_encode, lock, random_hex, unix_now_secs,
};

pub(crate) const ROUTE_REGISTER: &str = "/api/localsend/v2/register";
pub(crate) const ROUTE_PREPARE: &str = "/api/localsend/v2/prepare-upload";
pub(crate) const ROUTE_UPLOAD: &str = "/api/localsend/v2/upload";
pub(crate) const ROUTE_CANCEL: &str = "/api/localsend/v2/cancel";
pub(crate) const ROUTE_INFO: &str = "/api/localsend/v2/info";

const PIN_WINDOW: Duration = Duration::from_secs(60);
const PIN_MAX_FAILURES: usize = 5;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    Preparing,
    Accepted,
    Uploading,
    Completed,
    Rejected,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Accepted,
    Rejected,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileStatus {
    Pending,
    Uploading,
    Completed,
}

pub(crate) struct IncomingFileState {
    pub id: String,
    pub file_name: String,
    pub safe_name: String,
    pub size: u64,
    pub file_type: Option<String>,
    pub sha256: Option<String>,
    pub preview: Option<String>,
    pub token: Option<String>,
    pub status: FileStatus,
    pub temp_path: Option<PathBuf>,
    pub final_path: Option<PathBuf>,
}

pub(crate) struct IncomingState {
    pub session_id: String,
    pub sender: DeviceInfo,
    pub sender_ip: IpAddr,
    pub files: Vec<IncomingFileState>,
    pub state: SessionState,
    pub decision: Option<Decision>,
    pub cancel: Arc<AtomicBool>,
    pub deadline: Instant,
    pub deadline_unix: u32,
    pub last_activity: Instant,
}

impl IncomingState {
    pub(crate) fn to_public_request(&self, pin_required: bool) -> IncomingRequest {
        IncomingRequest {
            session_id: self.session_id.clone(),
            sender: self.sender.clone(),
            files: self
                .files
                .iter()
                .map(|f| IncomingFile {
                    id: f.id.clone(),
                    file_name: f.file_name.clone(),
                    size: f.size,
                    file_type: f.file_type.clone(),
                    sha256: f.sha256.clone(),
                    preview: inline_preview_for_file(f),
                })
                .collect(),
            pin_required,
            deadline_unix: self.deadline_unix,
        }
    }
}

/// 仅保留可安全内联展示的短文本 preview，避免把图片 base64 或超长数据重复带入 UI/事件。
fn inline_preview_for_file(file: &IncomingFileState) -> Option<String> {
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
        Some(preview.to_string())
    } else {
        None
    }
}

fn inline_text_for_state(state: &IncomingState) -> Option<String> {
    if state.files.len() != 1 {
        return None;
    }
    inline_preview_for_file(&state.files[0])
}

pub(crate) fn handle_connection(inner: &Arc<Inner>, stream: TcpStream, peer_ip: IpAddr) {
    let conn = match Connection::new(stream, inner.tls_server.as_ref()) {
        Ok(conn) => conn,
        Err(_) => return,
    };
    let mut reader = BufReader::new(conn);
    let head = match http::read_request_head(&mut reader) {
        Ok(head) => head,
        Err(err) => {
            if err.status != 0 {
                let _ = http::write_response(
                    reader.get_mut(),
                    &Response::text(err.status, &err.message),
                );
            }
            return;
        }
    };
    let response = dispatch(inner, &head, &mut reader, peer_ip);
    let _ = http::write_response(reader.get_mut(), &response);
}

fn dispatch(
    inner: &Arc<Inner>,
    head: &RequestHead,
    reader: &mut BufReader<Connection>,
    peer_ip: IpAddr,
) -> Response {
    match (head.method.as_str(), head.path.as_str()) {
        ("POST", ROUTE_REGISTER) => handle_register(inner, head, reader, peer_ip),
        ("GET", ROUTE_INFO) => {
            Response::json(200, &PublicInfoResponse::from_wire(&inner.wire_info()))
        }
        ("POST", ROUTE_PREPARE) => handle_prepare(inner, head, reader, peer_ip),
        ("POST", ROUTE_UPLOAD) => handle_upload(inner, head, reader, peer_ip),
        ("POST", ROUTE_CANCEL) => handle_cancel(inner, head),
        (_, ROUTE_REGISTER | ROUTE_PREPARE | ROUTE_UPLOAD | ROUTE_CANCEL | ROUTE_INFO) => {
            Response::text(405, "method not allowed")
        }
        _ => Response::text(404, "not found"),
    }
}

fn wants_continue(head: &RequestHead) -> bool {
    head.header("expect")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("100-continue"))
}

fn read_json_body(
    head: &RequestHead,
    reader: &mut BufReader<Connection>,
) -> Result<Vec<u8>, Response> {
    if head.chunked {
        if wants_continue(head) && http::write_continue(reader.get_mut()).is_err() {
            return Err(Response::text(400, "failed to send 100 Continue"));
        }
        let mut body = Vec::new();
        let mut chunked = http::ChunkedBody::new(&mut *reader).take(MAX_JSON_BODY as u64 + 1);
        chunked
            .read_to_end(&mut body)
            .map_err(|_| Response::text(400, "读取请求体失败"))?;
        if body.len() > MAX_JSON_BODY {
            return Err(Response::text(413, "request body too large"));
        }
        return Ok(body);
    }
    let Some(len) = head.content_length else {
        return Err(Response::text(400, "Content-Length required"));
    };
    if len > MAX_JSON_BODY as u64 {
        return Err(Response::text(413, "request body too large"));
    }
    if len == 0 {
        return Ok(Vec::new());
    }
    if wants_continue(head) && http::write_continue(reader.get_mut()).is_err() {
        return Err(Response::text(400, "failed to send 100 Continue"));
    }
    let mut body = vec![0u8; len as usize];
    reader
        .read_exact(&mut body)
        .map_err(|_| Response::text(400, "读取请求体失败"))?;
    Ok(body)
}

fn check_pin(inner: &Inner, peer_ip: IpAddr, provided: Option<&str>) -> Result<(), Response> {
    let Some(required) = inner.opts.pin.as_deref() else {
        return Ok(());
    };
    let now = Instant::now();
    let mut attempts = lock(&inner.pin_attempts);
    let entry = attempts.entry(peer_ip).or_default();
    entry.retain(|t| now.duration_since(*t) < PIN_WINDOW);
    if entry.len() >= PIN_MAX_FAILURES {
        return Err(Response::empty(429).with_header("Retry-After", "60"));
    }
    let ok = provided.is_some_and(|p| constant_time_eq(p.as_bytes(), required.as_bytes()));
    if ok {
        attempts.remove(&peer_ip);
        Ok(())
    } else {
        entry.push(now);
        Err(Response::text(401, "PIN required or invalid"))
    }
}

fn handle_register(
    inner: &Arc<Inner>,
    head: &RequestHead,
    reader: &mut BufReader<Connection>,
    peer_ip: IpAddr,
) -> Response {
    let body = match read_json_body(head, reader) {
        Ok(body) => body,
        Err(resp) => return resp,
    };
    let wire: WireInfo = match serde_json::from_slice(&body) {
        Ok(wire) => wire,
        Err(_) => return Response::text(400, "invalid register body"),
    };
    if let Err(msg) = validate_wire_info(&wire) {
        return Response::text(400, &msg);
    }
    if wire.fingerprint != inner.identity.fingerprint {
        let device = DeviceInfo::from_wire(&wire, peer_ip, unix_now_secs());
        inner.upsert_device(device);
    }
    Response::json(200, &PublicInfoResponse::from_wire(&inner.wire_info()))
}

fn handle_prepare(
    inner: &Arc<Inner>,
    head: &RequestHead,
    reader: &mut BufReader<Connection>,
    peer_ip: IpAddr,
) -> Response {
    let body = match read_json_body(head, reader) {
        Ok(body) => body,
        Err(resp) => return resp,
    };
    let req: PrepareUploadRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(_) => return Response::text(400, "invalid prepare body"),
    };
    if let Err(msg) = validate_wire_info(&req.info) {
        return Response::text(400, &msg);
    }
    if req.files.is_empty() || req.files.len() > MAX_FILES {
        return Response::text(400, "invalid file count");
    }

    let sender = DeviceInfo::from_wire(&req.info, peer_ip, unix_now_secs());
    inner.upsert_device(sender.clone());

    let mut files = Vec::with_capacity(req.files.len());
    let mut total_size: u64 = 0;
    for (key, meta) in &req.files {
        if meta.id.is_empty() || meta.id.len() > 128 || key != &meta.id {
            return Response::text(400, "invalid file id");
        }
        if meta.file_name.is_empty() || meta.file_name.len() > MAX_FILENAME_BYTES {
            return Response::text(400, "invalid file name");
        }
        let Some(safe_name) = sanitize_file_name(&meta.file_name) else {
            return Response::text(400, "invalid file name");
        };
        let sha256 = match &meta.sha256 {
            Some(value) if !value.is_empty() => {
                if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Response::text(400, "invalid sha256");
                }
                Some(value.to_ascii_lowercase())
            }
            _ => None,
        };
        if meta.file_type.as_ref().is_some_and(|ft| ft.len() > 128) {
            return Response::text(400, "invalid fileType");
        }
        let Some(next_total) = total_size.checked_add(meta.size) else {
            return Response::text(400, "file sizes overflow");
        };
        total_size = next_total;
        files.push(IncomingFileState {
            id: meta.id.clone(),
            file_name: meta.file_name.clone(),
            safe_name,
            size: meta.size,
            file_type: meta.file_type.clone(),
            sha256,
            preview: meta.preview.clone(),
            token: None,
            status: FileStatus::Pending,
            temp_path: None,
            final_path: None,
        });
    }

    if let Err(resp) = check_pin(inner, peer_ip, head.query_param("pin")) {
        return resp;
    }
    if ensure_dir(&inner.opts.receive_dir).is_err() {
        return Response::text(500, "receive directory unavailable");
    }
    if let Some(free) = free_disk_space(&inner.opts.receive_dir) {
        if free < total_size.saturating_add(DISK_MARGIN_BYTES) {
            return Response::text(403, "insufficient disk space");
        }
    }

    let session_id = match random_hex(16) {
        Ok(id) => id,
        Err(_) => return Response::text(500, "failed to generate session id"),
    };
    let now = Instant::now();
    let deadline_unix = unix_now_secs().saturating_add(CONFIRM_TIMEOUT.as_secs() as u32);
    {
        let mut guard = lock(&inner.active_incoming);
        if guard.is_some() {
            return Response::text(409, "another session is active");
        }
        *guard = Some(IncomingState {
            session_id: session_id.clone(),
            sender: sender.clone(),
            sender_ip: peer_ip,
            files,
            state: SessionState::Preparing,
            decision: None,
            cancel: Arc::new(AtomicBool::new(false)),
            deadline: now + CONFIRM_TIMEOUT,
            deadline_unix,
            last_activity: now,
        });
    }

    if !inner.opts.require_confirm {
        if !inner.accept_incoming(&session_id) {
            discard_incoming_session(inner, &session_id, "接收方未接受", true);
            return Response::text(403, "rejected");
        }
        if let Some(resp) = try_finish_inline_text(inner, &session_id) {
            return resp;
        }
        return prepare_ok_response(inner, &session_id);
    }

    let incoming_request = {
        let guard = lock(&inner.active_incoming);
        guard
            .as_ref()
            .filter(|s| s.session_id == session_id)
            .map(|s| s.to_public_request(inner.opts.pin.is_some()))
    };
    if let Some(request) = incoming_request {
        inner.emit(DropEvent::IncomingRequest(request));
    }

    let outcome = wait_for_confirmation(inner, &session_id);
    match outcome {
        WaitOutcome::Accepted => {
            if let Some(resp) = try_finish_inline_text(inner, &session_id) {
                resp
            } else {
                prepare_ok_response(inner, &session_id)
            }
        }
        WaitOutcome::Rejected => {
            discard_incoming_session(inner, &session_id, "接收方已拒绝", true);
            Response::text(403, "rejected")
        }
        WaitOutcome::TimedOut => {
            discard_incoming_session(inner, &session_id, "接收确认超时", true);
            Response::text(403, "confirmation timed out")
        }
        WaitOutcome::Cancelled => {
            discard_incoming_session(inner, &session_id, "接收会话已取消", true);
            Response::text(403, "cancelled")
        }
        WaitOutcome::Shutdown => {
            discard_incoming_session(inner, &session_id, "服务正在关闭", true);
            Response::text(403, "server shutting down")
        }
    }
}

enum WaitOutcome {
    Accepted,
    Rejected,
    TimedOut,
    Cancelled,
    Shutdown,
}

fn wait_for_confirmation(inner: &Inner, session_id: &str) -> WaitOutcome {
    let mut guard = lock(&inner.active_incoming);
    loop {
        let Some(current) = guard.as_ref() else {
            return WaitOutcome::Cancelled;
        };
        if current.session_id != session_id {
            return WaitOutcome::Cancelled;
        }
        if let Some(decision) = current.decision {
            return match decision {
                Decision::Accepted => WaitOutcome::Accepted,
                Decision::Rejected => WaitOutcome::Rejected,
                Decision::Cancelled => WaitOutcome::Cancelled,
            };
        }
        if inner.shutdown.load(Ordering::Relaxed) {
            if let Some(s) = guard.as_mut() {
                s.state = SessionState::Cancelled;
                s.decision = Some(Decision::Cancelled);
            }
            return WaitOutcome::Shutdown;
        }
        let now = Instant::now();
        if now >= current.deadline {
            if let Some(s) = guard.as_mut() {
                s.state = SessionState::Cancelled;
                s.decision = Some(Decision::Rejected);
            }
            return WaitOutcome::TimedOut;
        }
        let wait = current
            .deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(500));
        let (next, _) = inner
            .incoming_cv
            .wait_timeout(guard, wait)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard = next;
    }
}

/// 文字消息内联 preview 已包含完整内容：接受后不落盘（一次性接收，只通过事件交给界面展示/复制），
/// 并向发送端返回 204 跳过上传阶段。
fn try_finish_inline_text(inner: &Inner, session_id: &str) -> Option<Response> {
    let (state, text) = {
        let mut guard = lock(&inner.active_incoming);
        let inline = guard.as_ref().and_then(|state| {
            if state.session_id != session_id
                || !matches!(state.state, SessionState::Accepted | SessionState::Uploading)
            {
                return None;
            }
            inline_text_for_state(state)
        });
        let Some(text) = inline else {
            return None;
        };
        let state = guard.take()?;
        (state, text)
    };
    cleanup_session_temp_files(&state);
    inner.remove_progress(session_id);
    inner.emit(DropEvent::IncomingFinished {
        session_id: session_id.to_string(),
        files: Vec::new(),
        ok: true,
        error: None,
        inline_text: Some(text),
    });
    Some(Response::empty(204))
}

fn prepare_ok_response(inner: &Inner, session_id: &str) -> Response {
    let guard = lock(&inner.active_incoming);
    let Some(state) = guard
        .as_ref()
        .filter(|s| s.session_id == session_id && matches!(s.state, SessionState::Accepted | SessionState::Uploading))
    else {
        return Response::text(409, "session is no longer active");
    };
    let files: BTreeMap<String, String> = state
        .files
        .iter()
        .filter_map(|f| f.token.clone().map(|token| (f.id.clone(), token)))
        .collect();
    if files.is_empty() {
        return Response::text(403, "no files accepted");
    }
    Response::json(
        200,
        &PrepareUploadResponse {
            session_id: session_id.to_string(),
            files,
        },
    )
}

fn discard_incoming_session(inner: &Inner, session_id: &str, error: &str, emit: bool) {
    let removed = {
        let mut guard = lock(&inner.active_incoming);
        if guard
            .as_ref()
            .is_some_and(|s| s.session_id == session_id)
        {
            guard.take()
        } else {
            None
        }
    };
    if let Some(state) = removed {
        state.cancel.store(true, Ordering::Relaxed);
        cleanup_session_temp_files(&state);
        inner.remove_progress(session_id);
        if emit {
            inner.emit(DropEvent::IncomingFinished {
                session_id: session_id.to_string(),
                files: Vec::new(),
                ok: false,
                error: Some(error.to_string()),
                inline_text: None,
            });
        }
    }
}

struct UploadPlan {
    session_id: String,
    file_id: String,
    file_name: String,
    safe_name: String,
    size: u64,
    sha256: Option<String>,
    cancel: Arc<AtomicBool>,
    temp_path: PathBuf,
    file: File,
}

enum UploadBody<'a> {
    Raw(&'a mut BufReader<Connection>),
    Chunked(http::ChunkedBody<&'a mut BufReader<Connection>>),
}

impl Read for UploadBody<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Raw(reader) => reader.read(buf),
            Self::Chunked(body) => body.read(buf),
        }
    }
}

#[allow(clippy::too_many_lines)]
fn discard_small_request_body(head: &RequestHead, reader: &mut BufReader<Connection>) {
    const MAX_DRAIN_BYTES: u64 = 4 * 1024 * 1024;
    let Some(mut remaining) = head.content_length else {
        return;
    };
    if remaining == 0 || remaining > MAX_DRAIN_BYTES {
        return;
    }
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        match reader.read(&mut buffer[..want]) {
            Ok(0) => break,
            Ok(n) => remaining -= n as u64,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn create_upload_plan(
    inner: &Inner,
    head: &RequestHead,
    peer_ip: IpAddr,
    session_id: &str,
    file_id: &str,
    token: &str,
) -> Result<UploadPlan, Response> {
    let mut guard = lock(&inner.active_incoming);
    let Some(state) = guard.as_mut() else {
        return Err(Response::text(403, "invalid token or session"));
    };
    if state.session_id != session_id {
        return Err(Response::text(409, "blocked by another session"));
    }
    if !matches!(state.state, SessionState::Accepted | SessionState::Uploading) {
        return Err(Response::text(409, "session is not accepting uploads"));
    }
    if state.sender_ip != peer_ip {
        return Err(Response::text(403, "invalid IP address"));
    }
    let Some(idx) = state.files.iter().position(|f| f.id == file_id) else {
        return Err(Response::text(403, "invalid file id"));
    };
    let token_ok = state.files[idx]
        .token
        .as_deref()
        .is_some_and(|expected| constant_time_eq(expected.as_bytes(), token.as_bytes()));
    if !token_ok {
        return Err(Response::text(403, "invalid token"));
    }
    if state.files[idx].status != FileStatus::Pending {
        return Err(Response::text(409, "file is not pending"));
    }
    if !head.chunked {
        let Some(body_len) = head.content_length else {
            return Err(Response::text(411, "Content-Length required"));
        };
        if body_len != state.files[idx].size {
            return Err(Response::text(400, "Content-Length does not match file size"));
        }
    }
    let Ok(rand) = random_hex(8) else {
        return Err(Response::text(500, "failed to generate temp name"));
    };
    let temp_path = inner
        .opts
        .receive_dir
        .join(format!(".{rand}.craftools-part"));
    let file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
    {
        Ok(file) => file,
        Err(_) => return Err(Response::text(500, "failed to create temp file")),
    };
    let session_id = state.session_id.clone();
    let cancel = state.cancel.clone();
    let file_state = &mut state.files[idx];
    let plan = UploadPlan {
        session_id,
        file_id: file_state.id.clone(),
        file_name: file_state.file_name.clone(),
        safe_name: file_state.safe_name.clone(),
        size: file_state.size,
        sha256: file_state.sha256.clone(),
        cancel,
        temp_path,
        file,
    };
    file_state.status = FileStatus::Uploading;
    file_state.temp_path = Some(plan.temp_path.clone());
    state.state = SessionState::Uploading;
    state.last_activity = Instant::now();
    Ok(plan)
}

fn handle_upload(
    inner: &Arc<Inner>,
    head: &RequestHead,
    reader: &mut BufReader<Connection>,
    peer_ip: IpAddr,
) -> Response {
    let session_id = head
        .query_param("sessionId")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let file_id = head
        .query_param("fileId")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let token = head
        .query_param("token")
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (Some(session_id), Some(file_id), Some(token)) = (session_id, file_id, token) else {
        return Response::text(400, "missing parameters");
    };

    let plan = match create_upload_plan(inner, head, peer_ip, &session_id, &file_id, &token) {
        Ok(plan) => plan,
        Err(resp) => {
            // 提前拒绝时若不读取小请求体就关闭连接，Windows 可能发 RST 导致客户端读不到 403/400。
            discard_small_request_body(head, reader);
            return resp;
        }
    };

    if wants_continue(head) && http::write_continue(reader.get_mut()).is_err() {
        fail_upload(inner, &plan.session_id, &plan.file_id, &plan.temp_path);
        return Response::text(400, "failed to send 100 Continue");
    }

    let mut file = plan.file;
    let start = Instant::now();
    let mut last_emit: Option<Instant> = None;
    emit_incoming_progress(
        inner,
        &plan.session_id,
        &plan.file_id,
        &plan.file_name,
        0,
        plan.size,
        start,
    );

    enum StreamError {
        Cancelled,
        Shutdown,
        Truncated,
        Io,
    }

    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut stream_error: Option<StreamError> = None;
    let mut body = if head.chunked {
        UploadBody::Chunked(http::ChunkedBody::new(&mut *reader))
    } else {
        UploadBody::Raw(reader)
    };
    while done < plan.size {
        if plan.cancel.load(Ordering::Relaxed) {
            stream_error = Some(StreamError::Cancelled);
            break;
        }
        if inner.shutdown.load(Ordering::Relaxed) {
            stream_error = Some(StreamError::Shutdown);
            break;
        }
        let want = ((plan.size - done) as usize).min(buffer.len());
        match body.read(&mut buffer[..want]) {
            Ok(0) => {
                stream_error = Some(StreamError::Truncated);
                break;
            }
            Ok(n) => {
                if file.write_all(&buffer[..n]).is_err() {
                    stream_error = Some(StreamError::Io);
                    break;
                }
                hasher.update(&buffer[..n]);
                done += n as u64;
                let should_emit = done == plan.size
                    || last_emit.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL);
                if should_emit {
                    emit_incoming_progress(
                        inner,
                        &plan.session_id,
                        &plan.file_id,
                        &plan.file_name,
                        done,
                        plan.size,
                        start,
                    );
                    last_emit = Some(Instant::now());
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                stream_error = Some(StreamError::Io);
                break;
            }
        }
    }

    if let Some(err) = stream_error {
        let _ = file.flush();
        drop(file);
        fail_upload(inner, &plan.session_id, &plan.file_id, &plan.temp_path);
        return match err {
            StreamError::Cancelled => Response::text(409, "transfer cancelled"),
            StreamError::Shutdown => Response::text(409, "server shutting down"),
            StreamError::Truncated => Response::text(400, "request body truncated"),
            StreamError::Io => Response::text(500, "failed to write temp file"),
        };
    }
    if file.flush().is_err() {
        drop(file);
        fail_upload(inner, &plan.session_id, &plan.file_id, &plan.temp_path);
        return Response::text(500, "failed to flush temp file");
    }
    drop(file);

    // chunked 请求没有长度头：声明大小读满后必须确认流恰好结束，防止对端发来超出文件声明的数据。
    if head.chunked {
        let mut probe = [0u8; 1];
        match body.read(&mut probe) {
            Ok(0) => {}
            _ => {
                fail_upload(inner, &plan.session_id, &plan.file_id, &plan.temp_path);
                return Response::text(400, "request body does not match file size");
            }
        }
    }

    if let Some(expected) = &plan.sha256 {
        let actual = hex_encode(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            fail_upload(inner, &plan.session_id, &plan.file_id, &plan.temp_path);
            return Response::text(422, "sha256 mismatch");
        }
    }

    let mut finished_paths: Option<Vec<PathBuf>> = None;
    let publish_response = {
        let mut guard = lock(&inner.active_incoming);
        let mut response: Option<Response> = None;
        let mut session_completed = false;
        if let Some(state) = guard.as_mut() {
            if state.session_id != plan.session_id
                || state.cancel.load(Ordering::Relaxed)
                || !matches!(state.state, SessionState::Accepted | SessionState::Uploading)
            {
                response = Some(Response::text(409, "session state changed"));
            } else if let Some(idx) = state
                .files
                .iter()
                .position(|f| f.id == plan.file_id && f.status == FileStatus::Uploading)
            {
                match publish_file(&plan.temp_path, &inner.opts.receive_dir, &plan.safe_name) {
                    Ok(final_path) => {
                        state.files[idx].status = FileStatus::Completed;
                        state.files[idx].temp_path = None;
                        state.files[idx].final_path = Some(final_path);
                        state.last_activity = Instant::now();
                        if state
                            .files
                            .iter()
                            .all(|f| f.status == FileStatus::Completed)
                        {
                            state.state = SessionState::Completed;
                            let paths = state
                                .files
                                .iter()
                                .filter_map(|f| f.final_path.clone())
                                .collect::<Vec<_>>();
                            finished_paths = Some(paths);
                            session_completed = true;
                        }
                    }
                    Err(_) => {
                        state.files[idx].status = FileStatus::Pending;
                        state.files[idx].temp_path = None;
                        state.last_activity = Instant::now();
                        response = Some(Response::text(500, "failed to publish file"));
                    }
                }
            } else {
                response = Some(Response::text(409, "file is not uploading"));
            }
        } else {
            response = Some(Response::text(409, "session state changed"));
        }
        if session_completed {
            *guard = None;
        }
        response
    };

    if let Some(resp) = publish_response {
        fail_upload(inner, &plan.session_id, &plan.file_id, &plan.temp_path);
        return resp;
    }

    if let Some(paths) = finished_paths {
        inner.remove_progress(&plan.session_id);
        inner.emit(DropEvent::IncomingFinished {
            session_id: plan.session_id.clone(),
            files: paths,
            ok: true,
            error: None,
            inline_text: None,
        });
    }
    Response::empty(200)
}

fn fail_upload(inner: &Inner, session_id: &str, file_id: &str, temp_path: &Path) {
    let _ = fs::remove_file(temp_path);
    let mut guard = lock(&inner.active_incoming);
    if let Some(state) = guard
        .as_mut()
        .filter(|s| s.session_id == session_id)
    {
        if let Some(file) = state
            .files
            .iter_mut()
            .find(|f| f.id == file_id && f.status == FileStatus::Uploading)
        {
            file.status = FileStatus::Pending;
            file.temp_path = None;
            state.last_activity = Instant::now();
        }
    }
    inner.remove_progress_file(session_id, file_id);
}

fn emit_incoming_progress(
    inner: &Inner,
    session_id: &str,
    file_id: &str,
    file_name: &str,
    done: u64,
    total: u64,
    start: Instant,
) {
    let elapsed = start.elapsed().as_secs_f64();
    let speed = if elapsed > 0.001 {
        (done as f64 / elapsed) as u64
    } else {
        0
    };
    inner.emit_progress(TransferProgress {
        session_id: session_id.to_string(),
        direction: TransferDirection::Incoming,
        file_id: file_id.to_string(),
        file_name: file_name.to_string(),
        bytes_done: done,
        bytes_total: total,
        speed_bps: speed,
    });
}

fn handle_cancel(inner: &Arc<Inner>, head: &RequestHead) -> Response {
    let Some(session_id) = head.query_param("sessionId").filter(|s| !s.is_empty()) else {
        return Response::text(400, "missing sessionId");
    };
    inner.cancel_incoming(session_id);
    Response::empty(200)
}

pub(crate) fn cleanup_session_temp_files(state: &IncomingState) {
    for file in &state.files {
        if let Some(path) = &file.temp_path {
            let _ = fs::remove_file(path);
        }
    }
}

/// 清理异常退出遗留的 `.craftools-part`；正常取消/失败路径已即时删除，这里只兜底。
pub(crate) fn cleanup_stale_part_files(receive_dir: &Path) {
    let Ok(entries) = fs::read_dir(receive_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".craftools-part") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 维护线程调用：超时未活动的已接受会话自动中止并清理临时文件。
pub(crate) fn expire_idle_session(inner: &Inner) -> bool {
    let removed = {
        let mut guard = lock(&inner.active_incoming);
        let expired = guard.as_ref().is_some_and(|s| {
            matches!(s.state, SessionState::Accepted | SessionState::Uploading)
                && s.last_activity.elapsed() >= SESSION_IDLE_TIMEOUT
        });
        if expired {
            guard.take()
        } else {
            None
        }
    };
    let Some(state) = removed else {
        return false;
    };
    state.cancel.store(true, Ordering::Relaxed);
    cleanup_session_temp_files(&state);
    inner.remove_progress(&state.session_id);
    inner.emit(DropEvent::IncomingFinished {
        session_id: state.session_id.clone(),
        files: Vec::new(),
        ok: false,
        error: Some("接收会话超时".to_string()),
        inline_text: None,
    });
    true
}

/// 净化不可信文件名并生成安全落盘名。
///
/// 规则：拒绝空名、`.`/`..`、绝对路径（以 `/`、`\` 开头）与盘符路径（`C:...`）；
/// 相对路径只取最后一段；替换 Windows 非法字符与控制字符为 `_`；去掉末尾空格/点；
/// 对 `CON`/`PRN`/`AUX`/`NUL`/`COM1..9`/`LPT1..9` 及其带扩展名形式前加 `_`；
/// 最终 UTF-8 字节数不得超过 255。
pub(crate) fn sanitize_file_name(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_FILENAME_BYTES {
        return None;
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let segment = raw.rsplit(['/', '\\']).next().unwrap_or("");
    if segment.is_empty() || segment == "." || segment == ".." {
        return None;
    }
    let mut cleaned = String::with_capacity(segment.len());
    for ch in segment.chars() {
        let bad = ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\');
        cleaned.push(if bad { '_' } else { ch });
    }
    let trimmed = cleaned.trim_end_matches([' ', '.']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    let mut name = trimmed.to_string();
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&base.as_str()) {
        name.insert(0, '_');
    }
    if name.is_empty() || name.len() > MAX_FILENAME_BYTES {
        return None;
    }
    Some(name)
}

fn numbered_name(safe_name: &str, index: u32) -> String {
    if index == 0 {
        return safe_name.to_string();
    }
    match safe_name.rfind('.') {
        Some(pos) if pos > 0 => {
            format!("{} ({index}){}", &safe_name[..pos], &safe_name[pos..])
        }
        _ => format!("{safe_name} ({index})"),
    }
}

/// 原子发布：先 `create_new` 占住最终名（已存在则尝试 `name (1).ext`），再 rename 覆盖自己的占位。
/// 这样并发/外部进程同名文件不会被覆盖，失败时清理占位并保留原始临时文件供调用方删除。
fn publish_file(temp: &Path, dir: &Path, safe_name: &str) -> io::Result<PathBuf> {
    for index in 0..=10_000u32 {
        let candidate = dir.join(numbered_name(safe_name, index));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(placeholder) => {
                drop(placeholder);
                return match fs::rename(temp, &candidate) {
                    Ok(()) => Ok(candidate),
                    Err(err) => {
                        let _ = fs::remove_file(&candidate);
                        Err(err)
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many name collisions",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::AtomicUsize;
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "craftools-drop-server-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn incoming_file_names_cannot_escape_receive_dir() {
        assert_eq!(sanitize_file_name("../../evil.txt").as_deref(), Some("evil.txt"));
        assert_eq!(
            sanitize_file_name("..\\..\\windows\\evil.txt").as_deref(),
            Some("evil.txt")
        );
        assert_eq!(sanitize_file_name("sub/dir/report.pdf").as_deref(), Some("report.pdf"));
        for rejected in [
            "", ".", "..", "/etc/passwd", "\\server\\share\\x.txt", "C:\\Windows\\x.txt",
            "C:relative.txt", "sub/", "sub\\",
        ] {
            assert_eq!(sanitize_file_name(rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn reserved_device_names_and_illegal_characters_are_sanitized() {
        assert_eq!(sanitize_file_name("CON").as_deref(), Some("_CON"));
        assert_eq!(sanitize_file_name("nul.txt").as_deref(), Some("_nul.txt"));
        assert_eq!(sanitize_file_name("COM1.log").as_deref(), Some("_COM1.log"));
        assert_eq!(
            sanitize_file_name("report<1>:x?.txt").as_deref(),
            Some("report_1__x_.txt")
        );
        assert_eq!(
            sanitize_file_name("trailing. . ").as_deref(),
            Some("trailing")
        );
        assert_eq!(sanitize_file_name("   "), None);
    }

    #[test]
    fn publish_file_never_overwrites_existing_and_adds_numbered_suffix() {
        let dir = TempDir::new("publish");
        let existing = dir.0.join("a.txt");
        fs::write(&existing, b"old").unwrap();

        let t1 = dir.0.join(".t1.craftools-part");
        fs::write(&t1, b"one").unwrap();
        let p1 = publish_file(&t1, &dir.0, "a.txt").unwrap();
        assert_eq!(p1.file_name().unwrap(), "a (1).txt");
        assert_eq!(fs::read(&existing).unwrap(), b"old");
        assert_eq!(fs::read(&p1).unwrap(), b"one");
        assert!(!t1.exists());

        let t2 = dir.0.join(".t2.craftools-part");
        fs::write(&t2, b"two").unwrap();
        let p2 = publish_file(&t2, &dir.0, "a.txt").unwrap();
        assert_eq!(p2.file_name().unwrap(), "a (2).txt");
        assert_eq!(fs::read(&p2).unwrap(), b"two");
    }
}
