//! 协议级回环测试：直接调用内部客户端构造恶意/边界请求，验证服务端拒绝与清理行为。
//!
//! 这些用例不能只走 `DropService` 公共 API（公共发送端不会故意发送错误 token、错误长度或
//! 超限 JSON），因此使用内部 `client` + 固定回环端口覆盖安全边界。

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::client::{self, Timeouts};
use crate::model::{
    DeviceInfo, DropCommand, DropEvent, DropOptions, FileMetadata, IncomingFile, IncomingRequest,
    PrepareUploadResponse, WireInfo, MAX_INLINE_TEXT_PREVIEW_BYTES, PROTOCOL_VERSION,
};
use crate::server::expire_idle_session;
use crate::util::{lock, sha256_hex, unix_now_secs};
use crate::DropService;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "craftools-drop-internal-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn free_port() -> u16 {
    for _ in 0..100 {
        let Ok(tcp) = TcpListener::bind(("127.0.0.1", 0)) else {
            continue;
        };
        let port = tcp.local_addr().unwrap().port();
        let udp_ok = UdpSocket::bind(("127.0.0.1", port)).is_ok();
        drop(tcp);
        if udp_ok {
            return port;
        }
    }
    panic!("无法分配回环测试端口");
}

struct Node {
    svc: DropService,
    rx: Receiver<DropEvent>,
    port: u16,
    _dir: TempDir,
    receive_dir: PathBuf,
}

impl Node {
    fn start(tag: &str, configure: impl FnOnce(&mut DropOptions)) -> Self {
        let port = free_port();
        let dir = TempDir::new(tag);
        let receive_dir = dir.path().join("receive");
        let data_dir = dir.path().join("data");
        let mut opts = DropOptions::new("Receiver", receive_dir.clone(), data_dir);
        opts.port = port;
        opts.bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
        opts.encryption = true;
        opts.require_confirm = false;
        configure(&mut opts);
        let (tx, rx) = mpsc::channel();
        let svc = DropService::start(opts, tx).expect("启动 DropService 失败");
        Self {
            svc,
            rx,
            port,
            _dir: dir,
            receive_dir,
        }
    }

    fn fingerprint(&self) -> String {
        self.svc.snapshot().local_fingerprint
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.svc.shutdown();
    }
}

fn fake_sender(protocol: &str) -> WireInfo {
    WireInfo {
        alias: "Sender".to_string(),
        version: PROTOCOL_VERSION.to_string(),
        device_model: Some("Windows".to_string()),
        device_type: Some("desktop".to_string()),
        fingerprint: "peer-fingerprint".to_string(),
        port: 40_001,
        protocol: protocol.to_string(),
        download: false,
    }
}

fn metadata(id: &str, name: &str, bytes: &[u8], sha256: Option<String>) -> FileMetadata {
    FileMetadata {
        id: id.to_string(),
        file_name: name.to_string(),
        size: bytes.len() as u64,
        file_type: Some("application/octet-stream".to_string()),
        sha256,
        preview: None,
        metadata: None,
    }
}

fn prepare(
    port: u16,
    fingerprint: &str,
    files: BTreeMap<String, FileMetadata>,
    pin: Option<&str>,
) -> client::ClientResponse {
    client::prepare_upload(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        port,
        "https",
        Some(fingerprint),
        &fake_sender("https"),
        files,
        pin,
        Timeouts::PREPARE,
    )
    .expect("prepare 请求传输失败")
}

#[allow(clippy::too_many_arguments)]
fn upload(
    port: u16,
    fingerprint: &str,
    session_id: &str,
    file_id: &str,
    token: &str,
    path: &Path,
    size: u64,
) -> client::ClientResponse {
    client::upload_file(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        port,
        "https",
        Some(fingerprint),
        session_id,
        file_id,
        token,
        path,
        size,
        Timeouts::UPLOAD,
        Arc::new(AtomicBool::new(false)),
        |_| {},
    )
    .expect("upload 请求传输失败")
}

fn parse_prepare(resp: &client::ClientResponse) -> PrepareUploadResponse {
    assert_eq!(resp.status, 200, "prepare 应成功");
    serde_json::from_slice(&resp.body).expect("解析 prepare 响应失败")
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn dir_has_no_part_files(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|entries| {
            entries.flatten().all(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                !(name.starts_with('.') && name.ends_with(".craftools-part"))
            })
        })
        .unwrap_or(true)
}

fn wait_incoming_finished(rx: &Receiver<DropEvent>, timeout: Duration) -> (bool, Option<String>) {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("等待 IncomingFinished 超时");
        }
        match rx.recv_timeout(remaining) {
            Ok(DropEvent::IncomingFinished { ok, error, .. }) => return (ok, error),
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => panic!("等待 IncomingFinished 超时"),
            Err(RecvTimeoutError::Disconnected) => panic!("事件通道已关闭"),
        }
    }
}

fn raw_http_exchange(port: u16, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request).unwrap();
    stream.flush().unwrap();
    let mut response = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                response.extend_from_slice(&buf[..n]);
                if response.windows(4).any(|w| w == b"\r\n\r\n") && response.len() > 4096 {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&response).to_string()
}

#[test]
fn sha256_mismatch_returns_422_without_publishing_partial_file() {
    let node = Node::start("sha", |_| {});
    let fp = node.fingerprint();
    let out = TempDir::new("sha-out");
    let file = write_file(out.path(), "bad.txt", b"hello");
    let mut files = BTreeMap::new();
    files.insert(
        "f1".to_string(),
        metadata("f1", "bad.txt", b"hello", Some("00".repeat(32))),
    );
    let resp = parse_prepare(&prepare(node.port, &fp, files, None));
    let token = resp.files.get("f1").unwrap();
    let uploaded = upload(
        node.port,
        &fp,
        &resp.session_id,
        "f1",
        token,
        &file,
        5,
    );
    assert_eq!(uploaded.status, 422);
    assert!(!node.receive_dir.join("bad.txt").exists());
    assert!(dir_has_no_part_files(&node.receive_dir));

    let cancelled = client::cancel_upload(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        node.port,
        "https",
        Some(&fp),
        &resp.session_id,
        Timeouts::CANCEL,
    )
    .unwrap();
    assert_eq!(cancelled.status, 200);
    assert!(node.svc.snapshot().active_incoming.is_none());

    let mut files = BTreeMap::new();
    files.insert(
        "f2".to_string(),
        metadata("f2", "next.txt", b"next", Some(sha256_hex(b"next"))),
    );
    let resp = parse_prepare(&prepare(node.port, &fp, files.clone(), None));
    assert_eq!(resp.files.len(), 1);
    let _ = client::cancel_upload(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        node.port,
        "https",
        Some(&fp),
        &resp.session_id,
        Timeouts::CANCEL,
    );
}

#[test]
fn malicious_paths_and_reserved_names_are_saved_inside_receive_dir() {
    let node = Node::start("names", |_| {});
    let fp = node.fingerprint();
    let out = TempDir::new("names-out");
    let path_escape = write_file(out.path(), "evil.txt", b"evil");
    let path_reserved = write_file(out.path(), "_CON", b"reserved");
    let mut files = BTreeMap::new();
    files.insert(
        "escape".to_string(),
        metadata(
            "escape",
            "..\\..\\evil.txt",
            b"evil",
            Some(sha256_hex(b"evil")),
        ),
    );
    files.insert(
        "reserved".to_string(),
        metadata(
            "reserved",
            "CON",
            b"reserved",
            Some(sha256_hex(b"reserved")),
        ),
    );
    let resp = parse_prepare(&prepare(node.port, &fp, files, None));

    let r1 = upload(
        node.port,
        &fp,
        &resp.session_id,
        "escape",
        resp.files.get("escape").unwrap(),
        &path_escape,
        4,
    );
    assert_eq!(r1.status, 200);
    let r2 = upload(
        node.port,
        &fp,
        &resp.session_id,
        "reserved",
        resp.files.get("reserved").unwrap(),
        &path_reserved,
        8,
    );
    assert_eq!(r2.status, 200);

    assert_eq!(
        fs::read(node.receive_dir.join("evil.txt")).unwrap(),
        b"evil"
    );
    assert_eq!(
        fs::read(node.receive_dir.join("_CON")).unwrap(),
        b"reserved"
    );
    let parent = node.receive_dir.parent().unwrap();
    assert!(!parent.join("evil.txt").exists());
    assert!(dir_has_no_part_files(&node.receive_dir));
    assert!(node.svc.snapshot().active_incoming.is_none());
}

#[test]
fn upload_rejects_wrong_token_size_mismatch_and_foreign_ip() {
    let node = Node::start("upload-guard", |_| {});
    let fp = node.fingerprint();
    let out = TempDir::new("upload-guard-out");
    let good = write_file(out.path(), "ok.txt", b"hello");
    let short = write_file(out.path(), "short.txt", b"hell");
    let mut files = BTreeMap::new();
    files.insert(
        "f1".to_string(),
        metadata("f1", "ok.txt", b"hello", Some(sha256_hex(b"hello"))),
    );
    let resp = parse_prepare(&prepare(node.port, &fp, files, None));
    let token = resp.files.get("f1").unwrap();

    let wrong_token = upload(
        node.port,
        &fp,
        &resp.session_id,
        "f1",
        "wrong-token",
        &good,
        5,
    );
    assert_eq!(wrong_token.status, 403);

    let bad_length = upload(node.port, &fp, &resp.session_id, "f1", token, &short, 4);
    assert_eq!(bad_length.status, 400);
    assert!(!node.receive_dir.join("ok.txt").exists());
    assert!(dir_has_no_part_files(&node.receive_dir));

    {
        let inner = node.svc.inner_for_test();
        let mut guard = lock(&inner.active_incoming);
        guard.as_mut().unwrap().sender_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 55));
    }
    let foreign_ip = upload(node.port, &fp, &resp.session_id, "f1", token, &good, 5);
    assert_eq!(foreign_ip.status, 403);
    {
        let inner = node.svc.inner_for_test();
        let mut guard = lock(&inner.active_incoming);
        guard.as_mut().unwrap().sender_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    }
    let ok = upload(node.port, &fp, &resp.session_id, "f1", token, &good, 5);
    assert_eq!(ok.status, 200);
    assert_eq!(fs::read(node.receive_dir.join("ok.txt")).unwrap(), b"hello");
}

#[test]
fn oversized_json_and_chunked_uploads_are_rejected_by_http_limits() {
    let node = Node::start("limits-http", |opts| {
        opts.encryption = false;
        opts.allow_legacy_http = true;
    });
    let oversized = raw_http_exchange(
        node.port,
        b"POST /api/localsend/v2/prepare-upload HTTP/1.1\r\nHost: x\r\nContent-Length: 1048577\r\n\r\n",
    );
    assert!(
        oversized.starts_with("HTTP/1.1 413"),
        "超大 JSON 应返回 413: {oversized}"
    );
    let chunked = raw_http_exchange(
        node.port,
        b"POST /api/localsend/v2/register HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip\r\n\r\n",
    );
    assert!(
        chunked.starts_with("HTTP/1.1 400"),
        "不支持的 Transfer-Encoding 应返回 400: {chunked}"
    );
    let not_found = raw_http_exchange(
        node.port,
        b"GET / HTTP/1.1\r\nHost: x\r\n\r\n",
    );
    assert!(
        not_found.starts_with("HTTP/1.1 404"),
        "未开放网页下载应返回 404: {not_found}"
    );
}

#[test]
fn chunked_upload_without_content_length_is_accepted_and_saved() {
    let node = Node::start("chunked-upload", |opts| {
        opts.encryption = false;
        opts.allow_legacy_http = true;
    });
    let mut files = BTreeMap::new();
    files.insert(
        "f1".to_string(),
        metadata("f1", "chunked.txt", b"hello world", Some(sha256_hex(b"hello world"))),
    );
    let prepare_body = serde_json::to_vec(&crate::model::PrepareUploadRequest {
        info: fake_sender("http"),
        files,
    })
    .unwrap();
    let mut request = b"POST /api/localsend/v2/prepare-upload HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    let (first, second) = prepare_body.split_at(prepare_body.len() / 2);
    for part in [first, second] {
        request.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        request.extend_from_slice(part);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"0\r\n\r\n");
    let response = raw_http_exchange(node.port, &request);
    assert!(response.starts_with("HTTP/1.1 200"), "prepare 应成功: {response}");
    let body = response.split_once("\r\n\r\n").unwrap().1;
    let prepared: PrepareUploadResponse = serde_json::from_str(body).unwrap();
    let token = prepared.files.get("f1").unwrap();

    let upload_req = format!(
        "POST /api/localsend/v2/upload?sessionId={}&fileId=f1&token={} HTTP/1.1\r\nHost: x\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        prepared.session_id, token
    );
    let uploaded = raw_http_exchange(node.port, upload_req.as_bytes());
    assert!(uploaded.starts_with("HTTP/1.1 200"), "chunked 上传应成功: {uploaded}");
    assert_eq!(
        fs::read(node.receive_dir.join("chunked.txt")).unwrap(),
        b"hello world"
    );
    assert!(dir_has_no_part_files(&node.receive_dir));
}

#[test]
fn chunked_upload_with_mismatched_body_size_is_rejected_without_publishing() {
    let failed_upload = |tag: &str, name: &str, declared: &[u8], chunks: &str| {
        let node = Node::start(tag, |opts| {
            opts.encryption = false;
            opts.allow_legacy_http = true;
        });
        let mut files = BTreeMap::new();
        files.insert(
            "f1".to_string(),
            metadata("f1", name, declared, Some(sha256_hex(declared))),
        );
        let json = serde_json::to_vec(&crate::model::PrepareUploadRequest {
            info: fake_sender("http"),
            files,
        })
        .unwrap();
        let mut req = format!(
            "POST /api/localsend/v2/prepare-upload HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            json.len()
        )
        .into_bytes();
        req.extend_from_slice(&json);
        let resp = raw_http_exchange(node.port, &req);
        assert!(resp.starts_with("HTTP/1.1 200"), "prepare 应成功: {resp}");
        let body = resp.split_once("\r\n\r\n").unwrap().1;
        let prepared: PrepareUploadResponse = serde_json::from_str(body).unwrap();
        let token = prepared.files.get("f1").unwrap();
        let upload_req = format!(
            "POST /api/localsend/v2/upload?sessionId={}&fileId=f1&token={} HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}",
            prepared.session_id, token
        );
        let uploaded = raw_http_exchange(node.port, upload_req.as_bytes());
        assert!(
            uploaded.starts_with("HTTP/1.1 400"),
            "{tag} 应返回 400: {uploaded}"
        );
        assert!(!node.receive_dir.join(name).exists());
        assert!(dir_has_no_part_files(&node.receive_dir));
    };

    failed_upload("chunked-short", "short.txt", b"hello", "3\r\nhel\r\n0\r\n\r\n");
    failed_upload(
        "chunked-oversize",
        "long.txt",
        b"hello",
        "6\r\nhello!\r\n0\r\n\r\n",
    );
}

#[test]
fn prepare_rejects_excessive_file_count_and_invalid_names() {
    let node = Node::start("prepare-limits", |_| {});
    let fp = node.fingerprint();

    let mut many = BTreeMap::new();
    for i in 0..1001 {
        let id = format!("f{i}");
        many.insert(
            id.clone(),
            FileMetadata {
                id,
                file_name: "x.txt".to_string(),
                size: 0,
                file_type: None,
                sha256: None,
                preview: None,
                metadata: None,
            },
        );
    }
    assert_eq!(prepare(node.port, &fp, many, None).status, 400);

    for bad_name in [
        "/etc/passwd".to_string(),
        "C:\\Windows\\x.txt".to_string(),
        "..".to_string(),
        "a".repeat(256),
    ] {
        let mut files = BTreeMap::new();
        files.insert(
            "f1".to_string(),
            FileMetadata {
                id: "f1".to_string(),
                file_name: bad_name.clone(),
                size: 0,
                file_type: None,
                sha256: None,
                preview: None,
                metadata: None,
            },
        );
        assert_eq!(
            prepare(node.port, &fp, files, None).status,
            400,
            "非法文件名应被拒绝: {bad_name:?}"
        );
    }
    assert!(node.svc.snapshot().active_incoming.is_none());
}

fn wait_incoming_request(rx: &Receiver<DropEvent>, timeout: Duration) -> IncomingRequest {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("等待 IncomingRequest 超时");
        }
        match rx.recv_timeout(remaining) {
            Ok(DropEvent::IncomingRequest(req)) => return req,
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => panic!("等待 IncomingRequest 超时"),
            Err(RecvTimeoutError::Disconnected) => panic!("事件通道已关闭"),
        }
    }
}

#[test]
fn inline_text_detection_requires_single_plain_text_preview_within_limit() {
    let sender = DeviceInfo {
        alias: "Peer".to_string(),
        device_model: None,
        device_type: "desktop".to_string(),
        version: PROTOCOL_VERSION.to_string(),
        fingerprint: "fp".to_string(),
        port: 53317,
        protocol: "https".to_string(),
        ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        last_seen: 0,
    };
    let file = |name: &str, mime: Option<&str>, preview: Option<String>| IncomingFile {
        id: "f1".to_string(),
        file_name: name.to_string(),
        size: 5,
        file_type: mime.map(str::to_string),
        sha256: None,
        preview,
    };
    let request = |files: Vec<IncomingFile>| IncomingRequest {
        session_id: "s".to_string(),
        sender: sender.clone(),
        files,
        pin_required: false,
        deadline_unix: 0,
    };
    assert_eq!(
        request(vec![file("uuid.txt", Some("text/plain"), Some("hello".into()))]).inline_text_preview(),
        Some("hello")
    );
    assert_eq!(
        request(vec![file("uuid.txt", Some("text/plain; charset=utf-8"), Some("hi".into()))]).inline_text_preview(),
        Some("hi")
    );
    assert_eq!(
        request(vec![file("note.txt", None, Some("plain".into()))]).inline_text_preview(),
        Some("plain")
    );
    assert!(request(vec![file("uuid.txt", Some("text/plain"), None)]).inline_text_preview().is_none());
    assert!(request(vec![file("uuid.txt", Some("text/plain"), Some(String::new()))])
        .inline_text_preview()
        .is_none());
    assert!(request(vec![file("pic.png", Some("image/png"), Some("base64".into()))])
        .inline_text_preview()
        .is_none());
    assert!(request(vec![
        file("a.txt", Some("text/plain"), Some("a".into())),
        file("b.txt", Some("text/plain"), Some("b".into())),
    ])
    .inline_text_preview()
    .is_none());
    let too_long = "x".repeat(MAX_INLINE_TEXT_PREVIEW_BYTES + 1);
    assert!(request(vec![file("uuid.txt", Some("text/plain"), Some(too_long))])
        .inline_text_preview()
        .is_none());
}

#[test]
fn inline_text_message_is_not_saved_to_receive_dir_and_returns_204_without_upload() {
    let node = Node::start("inline-auto", |_| {});
    let fp = node.fingerprint();
    let text = "你好，LocalSend 文字消息\n第二行";
    let mut files = BTreeMap::new();
    files.insert(
        "m1".to_string(),
        FileMetadata {
            id: "m1".to_string(),
            file_name: "582d636e-0000-4000-8000-000000000000.txt".to_string(),
            size: text.len() as u64,
            file_type: Some("text/plain".to_string()),
            sha256: None,
            preview: Some(text.to_string()),
            metadata: None,
        },
    );
    let resp = prepare(node.port, &fp, files, None);
    assert_eq!(resp.status, 204, "文字消息应返回 204 无需上传");
    assert!(resp.body.is_empty());
    let entries: Vec<_> = fs::read_dir(&node.receive_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert!(
        entries.is_empty(),
        "内联文字消息应一次性接收，不写入接收目录: {entries:?}"
    );
    assert!(dir_has_no_part_files(&node.receive_dir));
    assert!(node.svc.snapshot().active_incoming.is_none());
    let (ok, err) = wait_incoming_finished(&node.rx, Duration::from_secs(5));
    assert!(ok);
    assert!(err.is_none());
}

#[test]
fn inline_text_message_shows_preview_before_accept_and_copies_content_after_accept() {
    let node = Node::start("inline-confirm", |opts| opts.require_confirm = true);
    let fp = node.fingerprint();
    let text = "待确认的文字消息";
    let files = {
        let mut files = BTreeMap::new();
        files.insert(
            "m2".to_string(),
            FileMetadata {
                id: "m2".to_string(),
                file_name: "message.txt".to_string(),
                size: text.len() as u64,
                file_type: Some("text/plain".to_string()),
                sha256: None,
                preview: Some(text.to_string()),
                metadata: None,
            },
        );
        files
    };
    let port = node.port;
    let handle = std::thread::spawn(move || prepare(port, &fp, files, None));
    let request = wait_incoming_request(&node.rx, Duration::from_secs(5));
    assert_eq!(request.files[0].preview.as_deref(), Some(text));
    assert_eq!(request.inline_text_preview(), Some(text));
    assert_eq!(request.files[0].file_type.as_deref(), Some("text/plain"));
    assert!(!node.receive_dir.join("message.txt").exists());

    node.svc.command(DropCommand::AcceptIncoming(request.session_id.clone()));
    let resp = handle.join().expect("prepare 线程结束");
    assert_eq!(resp.status, 204);
    assert!(
        !node.receive_dir.join("message.txt").exists(),
        "接受内联文字消息只做一次性传输，不应落盘"
    );
    assert!(dir_has_no_part_files(&node.receive_dir));
    match wait_for_inline_finished(&node.rx, Duration::from_secs(5)) {
        (ok, error, inline) => {
            assert!(ok);
            assert!(error.is_none());
            assert_eq!(inline.as_deref(), Some(text));
        }
    }
}

fn wait_for_inline_finished(
    rx: &Receiver<DropEvent>,
    timeout: Duration,
) -> (bool, Option<String>, Option<String>) {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("等待 IncomingFinished 超时");
        }
        match rx.recv_timeout(remaining) {
            Ok(DropEvent::IncomingFinished { ok, error, inline_text, .. }) => {
                return (ok, error, inline_text)
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => panic!("等待 IncomingFinished 超时"),
            Err(RecvTimeoutError::Disconnected) => panic!("事件通道已关闭"),
        }
    }
}

#[test]
fn cancel_releases_session_and_old_token_cannot_upload() {
    let node = Node::start("cancel", |_| {});
    let fp = node.fingerprint();
    let out = TempDir::new("cancel-out");
    let file = write_file(out.path(), "c.txt", b"hello");
    let mut files = BTreeMap::new();
    files.insert(
        "f1".to_string(),
        metadata("f1", "c.txt", b"hello", Some(sha256_hex(b"hello"))),
    );
    let resp = parse_prepare(&prepare(node.port, &fp, files.clone(), None));
    let token = resp.files.get("f1").unwrap().clone();
    let cancelled = client::cancel_upload(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        node.port,
        "https",
        Some(&fp),
        &resp.session_id,
        Timeouts::CANCEL,
    )
    .unwrap();
    assert_eq!(cancelled.status, 200);
    assert!(node.svc.snapshot().active_incoming.is_none());

    let old = upload(node.port, &fp, &resp.session_id, "f1", &token, &file, 5);
    assert_eq!(old.status, 403);
    assert!(!node.receive_dir.join("c.txt").exists());

    let next = parse_prepare(&prepare(node.port, &fp, files, None));
    assert_eq!(next.files.len(), 1);
    let _ = client::cancel_upload(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        node.port,
        "https",
        Some(&fp),
        &next.session_id,
        Timeouts::CANCEL,
    );
}

#[test]
fn idle_accepted_session_is_expired_and_reported() {
    let node = Node::start("idle", |_| {});
    let fp = node.fingerprint();
    let mut files = BTreeMap::new();
    files.insert(
        "f1".to_string(),
        metadata("f1", "idle.txt", b"hello", Some(sha256_hex(b"hello"))),
    );
    let resp = parse_prepare(&prepare(node.port, &fp, files, None));
    assert!(node.svc.snapshot().active_incoming.is_some());
    {
        let inner = node.svc.inner_for_test();
        let mut guard = lock(&inner.active_incoming);
        let state = guard.as_mut().unwrap();
        state.last_activity = Instant::now() - Duration::from_secs(301);
        assert_eq!(state.session_id, resp.session_id);
    }
    assert!(expire_idle_session(node.svc.inner_for_test()));
    assert!(node.svc.snapshot().active_incoming.is_none());
    let (ok, error) = wait_incoming_finished(&node.rx, Duration::from_secs(3));
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("超时"));
    assert!(unix_now_secs() > 0);
}
