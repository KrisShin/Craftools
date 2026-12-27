//! 服务生命周期、局域网发现（多播 + 单播注册 + 网段回退扫描）、发送任务与会话取消。
//!
//! 进程模型遵循设计 §4.2：所有后台工作都在主程序进程内的标准线程中运行，
//! `DropService::shutdown` 负责停止监听、唤醒等待确认的请求并释放端口。
//! 服务默认关闭由调用方控制；`DropService` 自身不读配置文件、不依赖 UI。
//!
//! 发送流程中 `Outgoing` 事件使用本地随机 `transfer_id` 作为 `session_id`（便于在收到
//! prepare 响应前也能取消准备/哈希阶段）；与对端协议 sessionId 分开保存在内部状态中。

use anyhow::{anyhow, bail, Context, Result};
use rustls::ServerConfig;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::cert::{self, Identity};
use crate::client::{self, Timeouts};
use crate::model::{
    protocol_for, transfer_error_text, validate_multicast, validate_pin, DeviceInfo, DropCommand,
    DropEvent, DropOptions, DropSnapshot, DropStatus, FileMetadata, MulticastMessage,
    PrepareUploadResponse, PublicInfoResponse, TransferDirection, TransferProgress, WireInfo,
    ANNOUNCE_INTERVAL, DEVICE_TIMEOUT, MAX_CONNECTIONS, MAX_FILES, MAX_FILENAME_BYTES,
    MULTICAST_ADDR, PROTOCOL_HTTP, PROTOCOL_HTTPS, PROTOCOL_VERSION,
};
use crate::net;
use crate::server::{
    self, Decision, IncomingState, SessionState,
};
use crate::util::{
    ensure_dir, hex_encode, lock, mime_from_filename, random_hex, unix_now_secs,
};

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const PIN_WINDOW: Duration = Duration::from_secs(60);
const MAX_SCAN_WORKERS: usize = 16;

pub(crate) struct OutgoingEntry {
    pub abort: Arc<AtomicBool>,
    pub peer: DeviceInfo,
    pub peer_session_id: Arc<Mutex<Option<String>>>,
}

pub(crate) struct Inner {
    pub opts: DropOptions,
    pub identity: Identity,
    pub events: Sender<DropEvent>,
    pub shutdown: AtomicBool,
    pub status: Mutex<DropStatus>,
    pub tls_server: Option<Arc<ServerConfig>>,
    pub devices: Mutex<HashMap<String, DeviceInfo>>,
    pub active_incoming: Mutex<Option<IncomingState>>,
    pub incoming_cv: Condvar,
    pub pin_attempts: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    pub progress: Mutex<Vec<TransferProgress>>,
    pub outgoing: Mutex<HashMap<String, OutgoingEntry>>,
    pub scanning: AtomicBool,
}

impl Inner {
    pub(crate) fn wire_info(&self) -> WireInfo {
        WireInfo {
            alias: self.opts.device_name.clone(),
            version: PROTOCOL_VERSION.to_string(),
            device_model: Some("Windows".to_string()),
            device_type: Some("desktop".to_string()),
            fingerprint: self.identity.fingerprint.clone(),
            port: self.opts.port,
            protocol: protocol_for(self.opts.encryption).to_string(),
            download: false,
        }
    }

    pub(crate) fn emit(&self, event: DropEvent) {
        let _ = self.events.send(event);
    }

    fn set_status(&self, status: DropStatus) {
        *lock(&self.status) = status;
    }

    pub(crate) fn upsert_device(&self, device: DeviceInfo) {
        if device.fingerprint.is_empty() || device.fingerprint == self.identity.fingerprint {
            return;
        }
        let changed = {
            let mut map = lock(&self.devices);
            match map.get(&device.fingerprint) {
                Some(existing) if existing.same_identity_fields(&device) => {
                    map.insert(device.fingerprint.clone(), device.clone());
                    false
                }
                _ => {
                    map.insert(device.fingerprint.clone(), device.clone());
                    true
                }
            }
        };
        if changed {
            self.emit(DropEvent::DeviceFound(device));
        }
    }

    pub(crate) fn emit_progress(&self, progress: TransferProgress) {
        {
            let mut list = lock(&self.progress);
            if let Some(existing) = list.iter_mut().find(|p| {
                p.session_id == progress.session_id
                    && p.direction == progress.direction
                    && p.file_id == progress.file_id
            }) {
                *existing = progress.clone();
            } else {
                list.push(progress.clone());
            }
        }
        self.emit(DropEvent::Progress(progress));
    }

    pub(crate) fn remove_progress(&self, session_id: &str) {
        lock(&self.progress).retain(|p| p.session_id != session_id);
    }

    pub(crate) fn remove_progress_file(&self, session_id: &str, file_id: &str) {
        lock(&self.progress).retain(|p| {
            !(p.session_id == session_id && p.file_id == file_id && p.direction == TransferDirection::Incoming)
        });
    }

    pub(crate) fn accept_incoming(&self, session_id: &str) -> bool {
        let mut guard = lock(&self.active_incoming);
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if state.session_id != session_id
            || state.state != SessionState::Preparing
            || state.decision.is_some()
        {
            return false;
        }
        let mut tokens = Vec::with_capacity(state.files.len());
        for _ in &state.files {
            match random_hex(16) {
                Ok(token) => tokens.push(token),
                Err(_) => {
                    state.state = SessionState::Rejected;
                    state.decision = Some(Decision::Rejected);
                    self.incoming_cv.notify_all();
                    return false;
                }
            }
        }
        for (file, token) in state.files.iter_mut().zip(tokens) {
            file.token = Some(token);
        }
        state.state = SessionState::Accepted;
        state.decision = Some(Decision::Accepted);
        state.last_activity = Instant::now();
        self.incoming_cv.notify_all();
        true
    }

    pub(crate) fn reject_incoming(&self, session_id: &str) {
        let mut guard = lock(&self.active_incoming);
        if let Some(state) = guard
            .as_mut()
            .filter(|s| s.session_id == session_id && s.state == SessionState::Preparing)
        {
            state.state = SessionState::Rejected;
            state.decision = Some(Decision::Rejected);
            self.incoming_cv.notify_all();
        }
    }

    /// 返回是否找到并处理了对应会话。
    pub(crate) fn cancel_incoming(&self, session_id: &str) -> bool {
        let mut removed: Option<IncomingState> = None;
        let mut notified_prepare = false;
        {
            let mut guard = lock(&self.active_incoming);
            match guard.as_mut() {
                Some(state) if state.session_id == session_id => match state.state {
                    SessionState::Preparing => {
                        state.state = SessionState::Cancelled;
                        state.decision = Some(Decision::Cancelled);
                        self.incoming_cv.notify_all();
                        notified_prepare = true;
                    }
                    SessionState::Accepted | SessionState::Uploading => {
                        state.cancel.store(true, Ordering::Relaxed);
                        state.state = SessionState::Cancelled;
                        state.decision = Some(Decision::Cancelled);
                        removed = guard.take();
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        let had_removed = removed.is_some();
        if let Some(state) = removed {
            server::cleanup_session_temp_files(&state);
            self.remove_progress(&state.session_id);
            self.emit(DropEvent::IncomingFinished {
                session_id: state.session_id,
                files: Vec::new(),
                ok: false,
                error: Some("接收会话已取消".to_string()),
                inline_text: None,
            });
            self.incoming_cv.notify_all();
        }
        notified_prepare || had_removed
    }

    pub(crate) fn cancel_outgoing(&self, transfer_id: &str) -> bool {
        let info = {
            let map = lock(&self.outgoing);
            map.get(transfer_id).map(|entry| {
                (
                    entry.abort.clone(),
                    entry.peer.clone(),
                    entry.peer_session_id.clone(),
                )
            })
        };
        let Some((abort, peer, peer_session_id)) = info else {
            return false;
        };
        abort.store(true, Ordering::Relaxed);
        if let Some(peer_session) = lock(&peer_session_id).clone() {
            thread::spawn(move || {
                let expected = (peer.protocol == PROTOCOL_HTTPS).then_some(peer.fingerprint.as_str());
                let _ = client::cancel_upload(
                    peer.ip,
                    peer.port,
                    &peer.protocol,
                    expected,
                    &peer_session,
                    Timeouts::CANCEL,
                );
            });
        }
        true
    }

    fn expire_devices(&self) {
        let now = unix_now_secs();
        let timeout = DEVICE_TIMEOUT.as_secs() as u32;
        let expired = {
            let mut map = lock(&self.devices);
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, d)| now.saturating_sub(d.last_seen) >= timeout)
                .map(|(fp, _)| fp.clone())
                .collect();
            for key in &keys {
                map.remove(key);
            }
            keys
        };
        for fingerprint in expired {
            self.emit(DropEvent::DeviceLost(fingerprint));
        }
    }

    fn prune_pin_attempts(&self) {
        let now = Instant::now();
        let mut map = lock(&self.pin_attempts);
        map.retain(|_, attempts| {
            attempts.retain(|t| now.duration_since(*t) < PIN_WINDOW);
            !attempts.is_empty()
        });
    }

    fn cancel_all_for_shutdown(&self) {
        if let Ok(map) = self.outgoing.lock() {
            for entry in map.values() {
                entry.abort.store(true, Ordering::Relaxed);
            }
        }
        let removed = {
            let mut guard = lock(&self.active_incoming);
            match guard.as_mut() {
                Some(state) if state.state == SessionState::Preparing => {
                    state.state = SessionState::Cancelled;
                    state.decision = Some(Decision::Cancelled);
                    self.incoming_cv.notify_all();
                    None
                }
                Some(state) => {
                    state.cancel.store(true, Ordering::Relaxed);
                    state.state = SessionState::Cancelled;
                    guard.take()
                }
                None => None,
            }
        };
        if let Some(state) = removed {
            server::cleanup_session_temp_files(&state);
            self.remove_progress(&state.session_id);
            self.emit(DropEvent::IncomingFinished {
                session_id: state.session_id,
                files: Vec::new(),
                ok: false,
                error: Some("服务正在关闭".to_string()),
                inline_text: None,
            });
        }
        self.incoming_cv.notify_all();
    }
}

pub struct DropService {
    inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    stopped: AtomicBool,
}

impl DropService {
    pub fn start(opts: DropOptions, events: Sender<DropEvent>) -> Result<Self> {
        let mut opts = opts;
        let name = opts.device_name.trim().to_string();
        opts.device_name = if name.is_empty() {
            "Craftools".to_string()
        } else {
            name
        };
        if opts.port == 0 {
            bail!("互传端口不能为 0");
        }
        opts.pin = validate_pin(opts.pin.as_deref()).map_err(|e| anyhow!(e))?;
        let IpAddr::V4(bind_v4) = opts.bind_addr else {
            bail!("互传服务目前仅支持 IPv4 监听地址");
        };
        ensure_dir(&opts.data_dir)?;
        ensure_dir(&opts.receive_dir)?;
        server::cleanup_stale_part_files(&opts.receive_dir);
        let identity = cert::load_or_create_identity(&opts.data_dir)?;
        let tls_server = if opts.encryption {
            Some(cert::server_config(&identity)?)
        } else {
            None
        };

        let listen_addr = SocketAddr::new(IpAddr::V4(bind_v4), opts.port);
        let listener = match TcpListener::bind(listen_addr) {
            Ok(listener) => listener,
            Err(err) => {
                let _ = events.send(DropEvent::Status(DropStatus::PortInUse {
                    port: opts.port,
                }));
                return Err(anyhow!(
                    "无法监听 TCP {}:{}（端口可能被官方 LocalSend 或其他程序占用）: {err}",
                    bind_v4,
                    opts.port
                ));
            }
        };
        let udp = match UdpSocket::bind(listen_addr) {
            Ok(socket) => socket,
            Err(err) => {
                let _ = events.send(DropEvent::Status(DropStatus::PortInUse {
                    port: opts.port,
                }));
                return Err(anyhow!(
                    "无法监听 UDP {}:{}（端口可能被占用）: {err}",
                    bind_v4,
                    opts.port
                ));
            }
        };
        listener
            .set_nonblocking(true)
            .context("设置 TCP 非阻塞模式失败")?;
        udp.set_read_timeout(Some(Duration::from_millis(250)))
            .context("设置 UDP 读超时失败")?;
        let _ = udp.set_multicast_loop_v4(true);
        let _ = udp.set_multicast_ttl_v4(1);
        let interfaces = net::local_ipv4_interfaces();
        let mut joined = false;
        if bind_v4.is_unspecified() {
            for iface in &interfaces {
                if udp.join_multicast_v4(&MULTICAST_ADDR, &iface.ip).is_ok() {
                    joined = true;
                }
            }
        }
        if !joined {
            let iface = if bind_v4.is_unspecified() {
                Ipv4Addr::UNSPECIFIED
            } else {
                bind_v4
            };
            let _ = udp.join_multicast_v4(&MULTICAST_ADDR, &iface);
        }

        let port = opts.port;
        let encrypted = opts.encryption;
        let inner = Arc::new(Inner {
            opts,
            identity,
            events,
            shutdown: AtomicBool::new(false),
            status: Mutex::new(DropStatus::Listening { port, encrypted }),
            tls_server,
            devices: Mutex::new(HashMap::new()),
            active_incoming: Mutex::new(None),
            incoming_cv: Condvar::new(),
            pin_attempts: Mutex::new(HashMap::new()),
            progress: Mutex::new(Vec::new()),
            outgoing: Mutex::new(HashMap::new()),
            scanning: AtomicBool::new(false),
        });
        inner.emit(DropEvent::Status(DropStatus::Listening { port, encrypted }));

        let mut handles: Vec<JoinHandle<()>> = Vec::new();
        let (tx, rx): (SyncSender<TcpStream>, Receiver<TcpStream>) =
            mpsc::sync_channel(MAX_CONNECTIONS);
        let shared_rx = Arc::new(Mutex::new(rx));
        for i in 0..MAX_CONNECTIONS {
            let worker_inner = inner.clone();
            let worker_rx = shared_rx.clone();
            let handle = thread::Builder::new()
                .name(format!("craftools-drop-worker-{i}"))
                .stack_size(512 * 1024)
                .spawn(move || worker_loop(worker_inner, worker_rx))
                .context("启动互传工作线程失败")?;
            handles.push(handle);
        }
        {
            let listener_inner = inner.clone();
            let handle = thread::Builder::new()
                .name("craftools-drop-tcp".to_string())
                .spawn(move || tcp_accept_loop(listener_inner, listener, tx))
                .context("启动互传监听线程失败")?;
            handles.push(handle);
        }
        let responder_socket = udp.try_clone().ok();
        let (responder_tx, responder_rx) = mpsc::channel::<(MulticastMessage, IpAddr)>();
        {
            let udp_inner = inner.clone();
            let handle = thread::Builder::new()
                .name("craftools-drop-udp".to_string())
                .spawn(move || udp_discovery_loop(udp_inner, udp, responder_tx))
                .context("启动互传发现线程失败")?;
            handles.push(handle);
        }
        {
            let responder_inner = inner.clone();
            let handle = thread::Builder::new()
                .name("craftools-drop-responder".to_string())
                .spawn(move || responder_loop(responder_inner, responder_rx, responder_socket))
                .context("启动互传应答线程失败")?;
            handles.push(handle);
        }
        {
            let maintain_inner = inner.clone();
            let handle = thread::Builder::new()
                .name("craftools-drop-maint".to_string())
                .spawn(move || maintenance_loop(maintain_inner))
                .context("启动互传维护线程失败")?;
            handles.push(handle);
        }

        Ok(Self {
            inner,
            threads: Mutex::new(handles),
            stopped: AtomicBool::new(false),
        })
    }

    pub fn snapshot(&self) -> DropSnapshot {
        let inner = &self.inner;
        let status = lock(&inner.status).clone();
        let devices = {
            let mut list: Vec<DeviceInfo> = lock(&inner.devices).values().cloned().collect();
            list.sort_by(|a, b| {
                a.alias
                    .to_lowercase()
                    .cmp(&b.alias.to_lowercase())
                    .then_with(|| a.fingerprint.cmp(&b.fingerprint))
            });
            list
        };
        let active_incoming = lock(&inner.active_incoming)
            .as_ref()
            .map(|s| s.to_public_request(inner.opts.pin.is_some()));
        let (outgoing, incoming) = {
            let list = lock(&inner.progress);
            let mut outgoing = Vec::new();
            let mut incoming = Vec::new();
            for p in list.iter().cloned() {
                match p.direction {
                    TransferDirection::Outgoing => outgoing.push(p),
                    TransferDirection::Incoming => incoming.push(p),
                }
            }
            (outgoing, incoming)
        };
        DropSnapshot {
            status,
            local_alias: inner.opts.device_name.clone(),
            local_fingerprint: inner.identity.fingerprint.clone(),
            devices,
            active_incoming,
            outgoing,
            incoming,
        }
    }

    pub fn command(&self, command: DropCommand) {
        match command {
            DropCommand::AcceptIncoming(session_id) => {
                let _ = self.inner.accept_incoming(&session_id);
            }
            DropCommand::RejectIncoming(session_id) => {
                self.inner.reject_incoming(&session_id);
            }
            DropCommand::CancelSession(session_id) => {
                if !self.inner.cancel_outgoing(&session_id) {
                    let _ = self.inner.cancel_incoming(&session_id);
                }
            }
            DropCommand::RefreshDevices => {
                self.spawn_refresh_scan();
            }
            DropCommand::SendFiles {
                device_fingerprint,
                files,
                pin,
            } => {
                self.start_send(device_fingerprint, files, pin);
            }
        }
    }

    pub fn shutdown(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.inner.cancel_all_for_shutdown();
        let handles: Vec<JoinHandle<()>> = std::mem::take(&mut *lock(&self.threads));
        for handle in handles {
            let _ = handle.join();
        }
        self.inner.set_status(DropStatus::Stopped);
        self.inner.emit(DropEvent::Status(DropStatus::Stopped));
    }

    #[cfg(test)]
    pub(crate) fn inner_for_test(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// 主动探测一个已知/手动输入的设备地址：发送 `/register` 并把结果写入设备表。
    /// 回环测试、`drop_selftest` 与未来 UI 的“手动添加 IP”都复用该入口。
    pub fn register_peer(
        &self,
        ip: IpAddr,
        port: u16,
        protocol: &str,
        expected_fingerprint: Option<&str>,
    ) -> Result<DeviceInfo> {
        if port == 0 {
            bail!("端口不能为 0");
        }
        if protocol != PROTOCOL_HTTPS && protocol != PROTOCOL_HTTP {
            bail!("protocol 只能是 http 或 https");
        }
        if protocol == PROTOCOL_HTTP
            && !(self.inner.opts.allow_legacy_http || !self.inner.opts.encryption)
        {
            bail!("对端为明文 HTTP，但 allow_legacy_http=false");
        }
        let expected = if protocol == PROTOCOL_HTTPS {
            expected_fingerprint
        } else {
            None
        };
        let (resp, captured) = client::register_with_fingerprint(
            ip,
            port,
            protocol,
            expected,
            &self.inner.wire_info(),
            Timeouts::REGISTER,
        )
        .with_context(|| format!("注册对端 {ip}:{port} 失败"))?;
        let fingerprint = if protocol == PROTOCOL_HTTPS {
            captured
                .or_else(|| expected_fingerprint.map(str::to_string))
                .unwrap_or_default()
        } else {
            resp.fingerprint
        };
        if fingerprint.is_empty() {
            bail!("对端未提供有效设备指纹");
        }
        let device = DeviceInfo {
            alias: resp.alias,
            device_model: resp.device_model,
            device_type: resp
                .device_type
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "desktop".to_string()),
            version: resp.version,
            fingerprint,
            port,
            protocol: protocol.to_string(),
            ip,
            last_seen: unix_now_secs(),
        };
        if device.fingerprint == self.inner.identity.fingerprint {
            bail!("不能把本机添加为对端设备");
        }
        self.inner.upsert_device(device.clone());
        Ok(device)
    }

    fn start_send(&self, device_fingerprint: String, files: Vec<PathBuf>, pin: Option<String>) {
        let inner = self.inner.clone();
        let transfer_id = match random_hex(16) {
            Ok(id) => id,
            Err(_) => {
                inner.emit(DropEvent::OutgoingFinished {
                    session_id: String::new(),
                    ok: false,
                    error: Some("生成传输 ID 失败".to_string()),
                    skipped_files: Vec::new(),
                });
                return;
            }
        };
        let device = lock(&inner.devices).get(&device_fingerprint).cloned();
        let Some(device) = device else {
            inner.emit(DropEvent::OutgoingFinished {
                session_id: transfer_id,
                ok: false,
                error: Some("未找到目标设备，请刷新附近设备".to_string()),
                skipped_files: Vec::new(),
            });
            return;
        };
        let abort = Arc::new(AtomicBool::new(false));
        let peer_session_id = Arc::new(Mutex::new(None));
        lock(&inner.outgoing).insert(
            transfer_id.clone(),
            OutgoingEntry {
                abort: abort.clone(),
                peer: device.clone(),
                peer_session_id: peer_session_id.clone(),
            },
        );
        let thread_inner = inner.clone();
        let thread_transfer_id = transfer_id.clone();
        let result = thread::Builder::new()
            .name("craftools-drop-send".to_string())
            .spawn(move || {
                let run_inner = thread_inner.clone();
                run_outgoing(
                    &run_inner,
                    &thread_transfer_id,
                    device,
                    files,
                    pin,
                    abort,
                    peer_session_id,
                );
                lock(&thread_inner.outgoing).remove(&thread_transfer_id);
            });
        if result.is_err() {
            lock(&inner.outgoing).remove(&transfer_id);
            inner.emit(DropEvent::OutgoingFinished {
                session_id: transfer_id,
                ok: false,
                error: Some("启动发送线程失败".to_string()),
                skipped_files: Vec::new(),
            });
        }
    }

    fn spawn_refresh_scan(&self) {
        if self.inner.scanning.swap(true, Ordering::SeqCst) {
            return;
        }
        let inner = self.inner.clone();
        let _ = thread::Builder::new()
            .name("craftools-drop-scan".to_string())
            .spawn(move || {
                struct ResetFlag(Arc<Inner>);
                impl Drop for ResetFlag {
                    fn drop(&mut self) {
                        self.0.scanning.store(false, Ordering::SeqCst);
                    }
                }
                let _reset = ResetFlag(inner.clone());
                scan_lan(&inner);
            });
    }
}

impl Drop for DropService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(inner: Arc<Inner>, rx: Arc<Mutex<Receiver<TcpStream>>>) {
    loop {
        let stream = { lock(&rx).recv() };
        let Ok(stream) = stream else {
            break;
        };
        if inner.shutdown.load(Ordering::Relaxed) {
            drop(stream);
            break;
        }
        let peer_ip = stream
            .peer_addr()
            .map(|addr| addr.ip())
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let handler_inner = inner.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            server::handle_connection(&handler_inner, stream, peer_ip);
        }));
    }
}

fn tcp_accept_loop(
    inner: Arc<Inner>,
    listener: TcpListener,
    tx: SyncSender<TcpStream>,
) {
    while !inner.shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                if inner.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                let _ = stream.set_nonblocking(false);
                match tx.try_send(stream) {
                    Ok(()) => {}
                    Err(TrySendError::Full(stream)) => drop(stream),
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                if inner.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn send_multicast(inner: &Inner, socket: &UdpSocket, announce: bool) {
    let message = MulticastMessage::from_wire(&inner.wire_info(), announce);
    let Ok(bytes) = serde_json::to_vec(&message) else {
        return;
    };
    let dest = SocketAddrV4::new(MULTICAST_ADDR, inner.opts.port);
    // 绑定 0.0.0.0 的真实服务按网卡逐个设置多播出口；回环测试/自测直接走系统路由，
    // 避免在测试机上往真实网卡发多播包。
    if inner.opts.bind_addr.is_unspecified() {
        let interfaces = net::local_ipv4_interfaces();
        let mut sent = false;
        for iface in interfaces {
            if net::set_multicast_interface_v4(socket, iface.ip) {
                let _ = socket.send_to(&bytes, dest);
                sent = true;
            }
        }
        if sent {
            return;
        }
    }
    let _ = socket.send_to(&bytes, dest);
}

fn udp_discovery_loop(
    inner: Arc<Inner>,
    socket: UdpSocket,
    responder_tx: Sender<(MulticastMessage, IpAddr)>,
) {
    let mut buffer = vec![0u8; 8192];
    let mut next_announce = Instant::now();
    while !inner.shutdown.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= next_announce {
            send_multicast(&inner, &socket, true);
            next_announce = now + ANNOUNCE_INTERVAL;
        }
        match socket.recv_from(&mut buffer) {
            Ok((n, src)) => {
                handle_multicast_datagram(&inner, &buffer[..n], src.ip(), &responder_tx);
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(_) => {
                if inner.shutdown.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn handle_multicast_datagram(
    inner: &Inner,
    data: &[u8],
    src_ip: IpAddr,
    responder_tx: &Sender<(MulticastMessage, IpAddr)>,
) {
    let Ok(message) = serde_json::from_slice::<MulticastMessage>(data) else {
        return;
    };
    let Ok(wire) = validate_multicast(&message) else {
        return;
    };
    if wire.fingerprint == inner.identity.fingerprint {
        return;
    }
    let device = DeviceInfo::from_wire(&wire, src_ip, unix_now_secs());
    inner.upsert_device(device);
    if message.announce {
        let _ = responder_tx.send((message, src_ip));
    }
}

fn device_from_public(
    resp: &PublicInfoResponse,
    port: u16,
    protocol: &str,
    fingerprint: String,
    ip: IpAddr,
) -> DeviceInfo {
    DeviceInfo {
        alias: resp.alias.clone(),
        device_model: resp.device_model.clone(),
        device_type: resp
            .device_type
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "desktop".to_string()),
        version: resp.version.clone(),
        fingerprint,
        port,
        protocol: protocol.to_string(),
        ip,
        last_seen: unix_now_secs(),
    }
}

fn responder_loop(
    inner: Arc<Inner>,
    rx: Receiver<(MulticastMessage, IpAddr)>,
    socket: Option<UdpSocket>,
) {
    while let Ok((message, src_ip)) = rx.recv() {
        if inner.shutdown.load(Ordering::Relaxed) {
            break;
        }
        let allow_plain = inner.opts.allow_legacy_http || !inner.opts.encryption;
        let allowed = message.protocol == PROTOCOL_HTTPS
            || (message.protocol == PROTOCOL_HTTP && allow_plain);
        if allowed {
            let expected = (message.protocol == PROTOCOL_HTTPS)
                .then_some(message.fingerprint.as_str());
            if let Ok((resp, captured)) = client::register_with_fingerprint(
                src_ip,
                message.port,
                &message.protocol,
                expected,
                &inner.wire_info(),
                Timeouts::REGISTER,
            ) {
                let fingerprint = if message.protocol == PROTOCOL_HTTPS {
                    captured.unwrap_or_else(|| message.fingerprint.clone())
                } else {
                    resp.fingerprint.clone()
                };
                if !fingerprint.is_empty() && fingerprint != inner.identity.fingerprint {
                    let device = device_from_public(
                        &resp,
                        message.port,
                        &message.protocol,
                        fingerprint,
                        src_ip,
                    );
                    inner.upsert_device(device);
                }
                continue;
            }
        }
        if let Some(socket) = &socket {
            send_multicast(&inner, socket, false);
        }
    }
}

fn maintenance_loop(inner: Arc<Inner>) {
    let mut last_cleanup = Instant::now();
    while !inner.shutdown.load(Ordering::Relaxed) {
        inner.expire_devices();
        inner.prune_pin_attempts();
        let _ = server::expire_idle_session(&inner);
        if last_cleanup.elapsed() >= Duration::from_secs(60) {
            server::cleanup_stale_part_files(&inner.opts.receive_dir);
            last_cleanup = Instant::now();
        }
        let mut waited = Duration::ZERO;
        while waited < Duration::from_millis(500) && !inner.shutdown.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
            waited += Duration::from_millis(50);
        }
    }
}

fn scan_lan(inner: &Arc<Inner>) {
    let interfaces = net::local_ipv4_interfaces();
    let mut seen = HashSet::new();
    let mut queue: VecDeque<(Ipv4Addr, u16)> = VecDeque::new();
    for iface in interfaces {
        for host in net::subnet_candidates(iface.ip, iface.prefix_len) {
            if seen.insert(host) {
                queue.push_back((host, inner.opts.port));
            }
        }
    }
    if queue.is_empty() {
        return;
    }
    let queue = Arc::new(Mutex::new(queue));
    let mut workers = Vec::new();
    for _ in 0..MAX_SCAN_WORKERS.min(queue.lock().map(|q| q.len()).unwrap_or(1)) {
        let worker_inner = inner.clone();
        let worker_queue = queue.clone();
        if let Ok(handle) = thread::Builder::new()
            .name("craftools-drop-scan-worker".to_string())
            .spawn(move || {
                loop {
                    if worker_inner.shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some((host, port)) = lock(&worker_queue).pop_front() else {
                        break;
                    };
                    let mut protocols: Vec<&str> = Vec::new();
                    if worker_inner.opts.encryption {
                        protocols.push(PROTOCOL_HTTPS);
                        if worker_inner.opts.allow_legacy_http {
                            protocols.push(PROTOCOL_HTTP);
                        }
                    } else {
                        protocols.push(PROTOCOL_HTTP);
                    }
                    for protocol in protocols {
                        if worker_inner.shutdown.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Ok((resp, captured)) = client::register_with_fingerprint(
                            IpAddr::V4(host),
                            port,
                            protocol,
                            None,
                            &worker_inner.wire_info(),
                            Timeouts::PROBE,
                        ) {
                            let fingerprint = if protocol == PROTOCOL_HTTPS {
                                captured.unwrap_or_else(|| resp.fingerprint.clone())
                            } else {
                                resp.fingerprint.clone()
                            };
                            if !fingerprint.is_empty()
                                && fingerprint != worker_inner.identity.fingerprint
                            {
                                let device = device_from_public(
                                    &resp,
                                    port,
                                    protocol,
                                    fingerprint,
                                    IpAddr::V4(host),
                                );
                                worker_inner.upsert_device(device);
                            }
                            break;
                        }
                    }
                }
            })
        {
            workers.push(handle);
        }
    }
    for handle in workers {
        let _ = handle.join();
    }
}

struct SendFile {
    id: String,
    path: PathBuf,
    name: String,
    size: u64,
    sha256: Option<String>,
}

impl SendFile {
    fn metadata(&self) -> FileMetadata {
        FileMetadata {
            id: self.id.clone(),
            file_name: self.name.clone(),
            size: self.size,
            file_type: Some(mime_from_filename(&self.name)),
            sha256: self.sha256.clone(),
            preview: None,
            metadata: None,
        }
    }
}

fn speed_bps(done: u64, start: Instant) -> u64 {
    let elapsed = start.elapsed().as_secs_f64();
    if elapsed > 0.001 {
        (done as f64 / elapsed) as u64
    } else {
        0
    }
}

fn emit_outgoing_progress(
    inner: &Inner,
    transfer_id: &str,
    file: &SendFile,
    done: u64,
    start: Instant,
) {
    inner.emit_progress(TransferProgress {
        session_id: transfer_id.to_string(),
        direction: TransferDirection::Outgoing,
        file_id: file.id.clone(),
        file_name: file.name.clone(),
        bytes_done: done.min(file.size),
        bytes_total: file.size,
        speed_bps: speed_bps(done, start),
    });
}

fn hash_file(
    inner: &Inner,
    transfer_id: &str,
    file: &SendFile,
    abort: &AtomicBool,
) -> Result<String> {
    let mut handle =
        File::open(&file.path).with_context(|| format!("打开文件失败: {}", file.path.display()))?;
    let start = Instant::now();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let mut last_emit: Option<Instant> = None;
    emit_outgoing_progress(inner, transfer_id, file, 0, start);
    loop {
        if abort.load(Ordering::Relaxed) {
            bail!("已取消");
        }
        let n = handle
            .read(&mut buffer)
            .with_context(|| format!("读取文件失败: {}", file.path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        done += n as u64;
        if done >= file.size || last_emit.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
            emit_outgoing_progress(inner, transfer_id, file, done, start);
            last_emit = Some(Instant::now());
        }
    }
    if done != file.size {
        bail!("文件在发送前发生变化: {}", file.path.display());
    }
    Ok(hex_encode(&hasher.finalize()))
}

#[allow(clippy::too_many_arguments)]
fn run_outgoing(
    inner: &Arc<Inner>,
    transfer_id: &str,
    device: DeviceInfo,
    paths: Vec<PathBuf>,
    pin: Option<String>,
    abort: Arc<AtomicBool>,
    peer_session_id: Arc<Mutex<Option<String>>>,
) {
    let result = run_outgoing_inner(
        inner,
        transfer_id,
        &device,
        &paths,
        pin.as_deref(),
        &abort,
        &peer_session_id,
    );
    match result {
        Ok(skipped_files) => {
            inner.remove_progress(transfer_id);
            inner.emit(DropEvent::OutgoingFinished {
                session_id: transfer_id.to_string(),
                ok: true,
                error: None,
                skipped_files,
            });
        }
        Err(err) => {
            if let Some(peer_session) = lock(&peer_session_id).clone() {
                let expected =
                    (device.protocol == PROTOCOL_HTTPS).then_some(device.fingerprint.as_str());
                let _ = client::cancel_upload(
                    device.ip,
                    device.port,
                    &device.protocol,
                    expected,
                    &peer_session,
                    Timeouts::CANCEL,
                );
            }
            inner.remove_progress(transfer_id);
            inner.emit(DropEvent::OutgoingFinished {
                session_id: transfer_id.to_string(),
                ok: false,
                error: Some(format!("{err:#}")),
                skipped_files: Vec::new(),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_outgoing_inner(
    inner: &Arc<Inner>,
    transfer_id: &str,
    device: &DeviceInfo,
    paths: &[PathBuf],
    pin: Option<&str>,
    abort: &Arc<AtomicBool>,
    peer_session_id: &Arc<Mutex<Option<String>>>,
) -> Result<Vec<String>> {
    if paths.is_empty() {
        bail!("没有选择要发送的文件");
    }
    if paths.len() > MAX_FILES {
        bail!("一次最多发送 {MAX_FILES} 个文件");
    }
    let allowed_protocol = device.protocol == PROTOCOL_HTTPS
        || (device.protocol == PROTOCOL_HTTP
            && (inner.opts.allow_legacy_http || !inner.opts.encryption));
    if !allowed_protocol {
        bail!("对端为明文 HTTP，当前配置不允许兼容模式（allow_legacy_http=false）");
    }
    let expected_fingerprint = (device.protocol == PROTOCOL_HTTPS)
        .then_some(device.fingerprint.as_str());

    let mut send_files: Vec<SendFile> = Vec::with_capacity(paths.len());
    let mut ids = HashSet::new();
    for path in paths {
        let meta = std::fs::metadata(path)
            .with_context(|| format!("读取文件元数据失败: {}", path.display()))?;
        if !meta.is_file() {
            bail!("只能发送普通文件: {}", path.display());
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| anyhow!("文件名无效: {}", path.display()))?;
        if name.len() > MAX_FILENAME_BYTES {
            bail!("文件名超过 255 字节限制: {}", path.display());
        }
        let id = loop {
            let id = random_hex(8)?;
            if ids.insert(id.clone()) {
                break id;
            }
        };
        send_files.push(SendFile {
            id,
            path: path.clone(),
            name,
            size: meta.len(),
            sha256: None,
        });
    }

    for file in &mut send_files {
        if abort.load(Ordering::Relaxed) {
            bail!("已取消");
        }
        file.sha256 = Some(hash_file(inner, transfer_id, file, abort)?);
    }

    let mut metadata = BTreeMap::new();
    for file in &send_files {
        metadata.insert(file.id.clone(), file.metadata());
    }

    let prepare = client::prepare_upload(
        device.ip,
        device.port,
        &device.protocol,
        expected_fingerprint,
        &inner.wire_info(),
        metadata,
        pin,
        Timeouts::PREPARE,
    )
    .context("准备传输请求失败")?;

    match prepare.status {
        200 => {}
        204 => {
            return Ok(send_files.iter().map(|f| f.name.clone()).collect());
        }
        status => bail!("{}", transfer_error_text(status)),
    }
    let response: PrepareUploadResponse =
        serde_json::from_slice(&prepare.body).context("解析 prepare-upload 响应失败")?;
    if response.session_id.is_empty() {
        bail!("接收方返回了空 sessionId");
    }
    *lock(peer_session_id) = Some(response.session_id.clone());
    if abort.load(Ordering::Relaxed) {
        bail!("已取消");
    }

    let mut accepted: VecDeque<(usize, String)> = VecDeque::new();
    let mut skipped_files = Vec::new();
    for (index, file) in send_files.iter().enumerate() {
        match response.files.get(&file.id) {
            Some(token) if !token.is_empty() => accepted.push_back((index, token.clone())),
            _ => skipped_files.push(file.name.clone()),
        }
    }
    if accepted.is_empty() {
        bail!("接收方未接受任何文件");
    }

    let queue = Arc::new(Mutex::new(accepted));
    let first_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let worker_count = queue.lock().map(|q| q.len()).unwrap_or(1).clamp(1, 2);
    let mut workers = Vec::new();
    for i in 0..worker_count {
        let worker_inner = inner.clone();
        let worker_queue = queue.clone();
        let worker_abort = abort.clone();
        let worker_error = first_error.clone();
        let worker_device = device.clone();
        let worker_transfer_id = transfer_id.to_string();
        let worker_peer_session = response.session_id.clone();
        let worker_files = send_files
            .iter()
            .map(|f| (f.id.clone(), f.path.clone(), f.name.clone(), f.size))
            .collect::<Vec<_>>();
        let handle = thread::Builder::new()
            .name(format!("craftools-drop-upload-{i}"))
            .spawn(move || loop {
                if worker_abort.load(Ordering::Relaxed) {
                    break;
                }
                let Some((index, token)) = lock(&worker_queue).pop_front() else {
                    break;
                };
                let file = SendFile {
                    id: worker_files[index].0.clone(),
                    path: worker_files[index].1.clone(),
                    name: worker_files[index].2.clone(),
                    size: worker_files[index].3,
                    sha256: None,
                };
                let mut attempt = 0;
                loop {
                    let outcome = upload_with_progress(
                        &worker_inner,
                        &worker_transfer_id,
                        &worker_device,
                        &worker_peer_session,
                        &file,
                        &token,
                        worker_abort.clone(),
                    );
                    match outcome {
                        Ok(200) => break,
                        Ok(422) if attempt == 0 && !worker_abort.load(Ordering::Relaxed) => {
                            attempt += 1;
                            continue;
                        }
                        Ok(status) => {
                            let message = transfer_error_text(status);
                            store_upload_error(&worker_error, &worker_abort, message);
                            break;
                        }
                        Err(err) => {
                            if worker_abort.load(Ordering::Relaxed) {
                                break;
                            }
                            store_upload_error(
                                &worker_error,
                                &worker_abort,
                                format!("上传 {} 失败: {err:#}", file.name),
                            );
                            break;
                        }
                    }
                }
            })?;
        workers.push(handle);
    }
    for handle in workers {
        let _ = handle.join();
    }
    if let Some(message) = lock(&first_error).clone() {
        bail!("{message}");
    }
    if abort.load(Ordering::Relaxed) {
        bail!("已取消");
    }
    Ok(skipped_files)
}

fn store_upload_error(
    first_error: &Mutex<Option<String>>,
    abort: &AtomicBool,
    message: String,
) {
    {
        let mut slot = lock(first_error);
        if slot.is_none() {
            *slot = Some(message);
        }
    }
    abort.store(true, Ordering::Relaxed);
}

fn upload_with_progress(
    inner: &Arc<Inner>,
    transfer_id: &str,
    device: &DeviceInfo,
    peer_session_id: &str,
    file: &SendFile,
    token: &str,
    abort: Arc<AtomicBool>,
) -> Result<u16> {
    let expected = (device.protocol == PROTOCOL_HTTPS).then_some(device.fingerprint.as_str());
    let start = Instant::now();
    let mut done = 0u64;
    let mut last_emit: Option<Instant> = None;
    emit_outgoing_progress(inner, transfer_id, file, 0, start);
    let response = client::upload_file(
        device.ip,
        device.port,
        &device.protocol,
        expected,
        peer_session_id,
        &file.id,
        token,
        &file.path,
        file.size,
        Timeouts::UPLOAD,
        abort,
        |n| {
            done = done.saturating_add(n);
            let should_emit =
                done >= file.size || last_emit.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL);
            if should_emit {
                emit_outgoing_progress(inner, transfer_id, file, done, start);
                last_emit = Some(Instant::now());
            }
        },
    )?;
    Ok(response.status)
}

pub fn probe_port_available(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    let tcp_ok = TcpListener::bind(addr).is_ok();
    let udp_ok = UdpSocket::bind(addr).is_ok();
    tcp_ok && udp_ok
}
