//! 回环集成测试（默认 `cargo test` 即运行，不依赖多播或真实局域网）。
//!
//! 两个 `DropService` 绑定 `127.0.0.1` 的不同端口，覆盖：
//! HTTPS 指纹 pin 注册、多文件发送与 SHA-256 校验、接收确认接受/拒绝、
//! PIN 与限流、活动会话 409、端口冲突状态以及明文 HTTP 兼容开关。

use craftools_drop::{
    probe_port_available, DropCommand, DropEvent, DropOptions, DropService, DropStatus,
    TransferDirection,
};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "craftools-drop-loopback-{tag}-{}-{n}",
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
    fn start(
        tag: &str,
        name: &str,
        configure: impl FnOnce(&mut DropOptions),
    ) -> Self {
        let port = free_port();
        let dir = TempDir::new(tag);
        let receive_dir = dir.path().join("receive");
        let data_dir = dir.path().join("data");
        let mut opts = DropOptions::new(name, receive_dir.clone(), data_dir);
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

    fn peer_ip(&self) -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.svc.shutdown();
    }
}

fn wait_for(
    rx: &Receiver<DropEvent>,
    timeout: Duration,
    mut predicate: impl FnMut(&DropEvent) -> bool,
) -> DropEvent {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("等待事件超时");
        }
        match rx.recv_timeout(remaining) {
            Ok(event) => {
                if predicate(&event) {
                    return event;
                }
            }
            Err(RecvTimeoutError::Timeout) => panic!("等待事件超时"),
            Err(RecvTimeoutError::Disconnected) => panic!("事件通道已关闭"),
        }
    }
}

fn wait_outgoing(
    rx: &Receiver<DropEvent>,
    timeout: Duration,
    mut predicate: impl FnMut(&str, bool, Option<&str>, &[String]) -> bool,
) -> (String, bool, Option<String>, Vec<String>) {
    match wait_for(rx, timeout, |event| match event {
        DropEvent::OutgoingFinished {
            session_id,
            ok,
            error,
            skipped_files,
        } => predicate(session_id, *ok, error.as_deref(), skipped_files),
        _ => false,
    }) {
        DropEvent::OutgoingFinished {
            session_id,
            ok,
            error,
            skipped_files,
        } => (session_id, ok, error, skipped_files),
        _ => unreachable!(),
    }
}

fn wait_incoming_finished(
    rx: &Receiver<DropEvent>,
    timeout: Duration,
) -> (String, Vec<PathBuf>, bool, Option<String>) {
    match wait_for(rx, timeout, |event| {
        matches!(event, DropEvent::IncomingFinished { .. })
    }) {
        DropEvent::IncomingFinished {
            session_id,
            files,
            ok,
            error,
            ..
        } => (session_id, files, ok, error),
        _ => unreachable!(),
    }
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn no_part_files(dir: &Path) -> bool {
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

#[test]
fn https_loopback_register_links_devices_and_rejects_wrong_fingerprint() {
    let a = Node::start("reg-a", "Alice", |_| {});
    let b = Node::start("reg-b", "Bob", |_| {});
    let b_fp = b.fingerprint();
    let a_fp = a.fingerprint();

    let dev = a
        .svc
        .register_peer(b.peer_ip(), b.port, "https", Some(&b_fp))
        .unwrap();
    assert_eq!(dev.alias, "Bob");
    assert_eq!(dev.fingerprint, b_fp);
    assert_eq!(dev.ip, a.peer_ip());
    assert!(a
        .svc
        .snapshot()
        .devices
        .iter()
        .any(|d| d.fingerprint == b_fp && d.alias == "Bob"));

    wait_for(&a.rx, Duration::from_secs(5), |event| {
        matches!(event, DropEvent::DeviceFound(d) if d.fingerprint == b_fp && d.alias == "Bob")
    });

    let dev = b
        .svc
        .register_peer(a.peer_ip(), a.port, "https", Some(&a_fp))
        .unwrap();
    assert_eq!(dev.alias, "Alice");
    assert_eq!(dev.fingerprint, a_fp);

    let wrong = "00".repeat(32);
    assert!(a
        .svc
        .register_peer(b.peer_ip(), b.port, "https", Some(&wrong))
        .is_err());
    assert_eq!(a.svc.snapshot().devices.len(), 1);
}

#[test]
fn multi_file_send_transfers_verified_bytes_and_cleans_temp_files() {
    let receiver = Node::start("send-b", "Bob", |_| {});
    let sender = Node::start("send-a", "Alice", |_| {});
    let b_fp = receiver.fingerprint();
    sender
        .svc
        .register_peer(receiver.peer_ip(), receiver.port, "https", Some(&b_fp))
        .unwrap();

    let out = TempDir::new("send-out");
    let text = "年度报告\nline2\n".as_bytes();
    let binary: Vec<u8> = (0u8..=255).cycle().take(200_000).collect();
    let p1 = write_file(out.path(), "报告 2026.txt", text);
    let p2 = write_file(out.path(), "photo.png", &binary);

    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp.clone(),
        files: vec![p1, p2],
        pin: None,
    });

    let mut saw_progress = false;
    let finished = wait_for(&receiver.rx, Duration::from_secs(20), |event| {
        if let DropEvent::Progress(progress) = event {
            assert_eq!(progress.direction, TransferDirection::Incoming);
            assert!(progress.bytes_total == text.len() as u64 || progress.bytes_total == binary.len() as u64);
            saw_progress = true;
        }
        matches!(event, DropEvent::IncomingFinished { .. })
    });
    assert!(saw_progress, "应至少收到一次接收进度事件");
    let DropEvent::IncomingFinished {
        files,
        ok,
        error,
        ..
    } = finished
    else {
        unreachable!()
    };
    assert!(ok, "接收失败: {error:?}");
    assert_eq!(files.len(), 2);
    let saved_text = receiver.receive_dir.join("报告 2026.txt");
    let saved_png = receiver.receive_dir.join("photo.png");
    assert!(files.contains(&saved_text));
    assert!(files.contains(&saved_png));
    assert_eq!(fs::read(&saved_text).unwrap(), text);
    assert_eq!(fs::read(&saved_png).unwrap(), binary);
    assert!(no_part_files(&receiver.receive_dir));

    let (_, ok, error, skipped) =
        wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(ok, "发送失败: {error:?}");
    assert!(error.is_none());
    assert!(skipped.is_empty());
    assert!(sender.svc.snapshot().outgoing.is_empty());
    assert!(receiver.svc.snapshot().incoming.is_empty());
    assert!(receiver.svc.snapshot().active_incoming.is_none());
}

#[test]
fn confirmation_accept_delivers_file_and_reject_reports_failure() {
    let receiver = Node::start("confirm-b", "Bob", |opts| {
        opts.require_confirm = true;
    });
    let sender = Node::start("confirm-a", "Alice", |_| {});
    let b_fp = receiver.fingerprint();
    sender
        .svc
        .register_peer(receiver.peer_ip(), receiver.port, "https", Some(&b_fp))
        .unwrap();
    let out = TempDir::new("confirm-out");
    let file1 = write_file(out.path(), "accepted.txt", b"accepted-content");

    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp.clone(),
        files: vec![file1],
        pin: None,
    });
    let request = match wait_for(&receiver.rx, Duration::from_secs(10), |event| {
        matches!(event, DropEvent::IncomingRequest(_))
    }) {
        DropEvent::IncomingRequest(request) => request,
        _ => unreachable!(),
    };
    assert_eq!(request.sender.alias, "Alice");
    assert_eq!(request.files.len(), 1);
    assert_eq!(request.files[0].file_name, "accepted.txt");
    assert!(!request.pin_required);
    assert!(receiver.svc.snapshot().active_incoming.is_some());

    receiver
        .svc
        .command(DropCommand::AcceptIncoming(request.session_id.clone()));
    let (_, files, ok, error) = wait_incoming_finished(&receiver.rx, Duration::from_secs(10));
    assert!(ok, "接收失败: {error:?}");
    assert_eq!(files, vec![receiver.receive_dir.join("accepted.txt")]);
    assert_eq!(
        fs::read(receiver.receive_dir.join("accepted.txt")).unwrap(),
        b"accepted-content"
    );
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(ok, "发送失败: {error:?}");

    let file2 = write_file(out.path(), "rejected.txt", b"rejected-content");
    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp,
        files: vec![file2],
        pin: None,
    });
    let request = match wait_for(&receiver.rx, Duration::from_secs(10), |event| {
        matches!(event, DropEvent::IncomingRequest(_))
    }) {
        DropEvent::IncomingRequest(request) => request,
        _ => unreachable!(),
    };
    receiver
        .svc
        .command(DropCommand::RejectIncoming(request.session_id));
    let (_, _, ok, error) = wait_incoming_finished(&receiver.rx, Duration::from_secs(10));
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("拒绝"));
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("403"));
    assert!(!receiver.receive_dir.join("rejected.txt").exists());
    assert!(receiver.svc.snapshot().active_incoming.is_none());
}

#[test]
fn pin_is_required_and_correct_pin_permits_transfer() {
    let receiver = Node::start("pin-b", "Bob", |opts| {
        opts.pin = Some("1234".to_string());
    });
    let sender = Node::start("pin-a", "Alice", |_| {});
    let b_fp = receiver.fingerprint();
    sender
        .svc
        .register_peer(receiver.peer_ip(), receiver.port, "https", Some(&b_fp))
        .unwrap();
    let out = TempDir::new("pin-out");
    let file = write_file(out.path(), "secret.txt", b"pin-protected");

    for (pin, expected_error) in [(None, "401"), (Some("0000"), "401")] {
        sender.svc.command(DropCommand::SendFiles {
            device_fingerprint: b_fp.clone(),
            files: vec![file.clone()],
            pin: pin.map(str::to_string),
        });
        let (_, ok, error, _) =
            wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
        assert!(!ok);
        assert!(error.as_deref().unwrap_or("").contains(expected_error));
    }
    assert!(!receiver.receive_dir.join("secret.txt").exists());

    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp,
        files: vec![file],
        pin: Some("1234".to_string()),
    });
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(ok, "正确 PIN 应成功: {error:?}");
    assert_eq!(
        fs::read(receiver.receive_dir.join("secret.txt")).unwrap(),
        b"pin-protected"
    );
}

#[test]
fn repeated_wrong_pins_are_rate_limited_with_429() {
    let receiver = Node::start("pin-limit-b", "Bob", |opts| {
        opts.pin = Some("1234".to_string());
    });
    let sender = Node::start("pin-limit-a", "Alice", |_| {});
    let b_fp = receiver.fingerprint();
    sender
        .svc
        .register_peer(receiver.peer_ip(), receiver.port, "https", Some(&b_fp))
        .unwrap();
    let out = TempDir::new("pin-limit-out");
    let file = write_file(out.path(), "x.txt", b"x");

    for _ in 0..5 {
        sender.svc.command(DropCommand::SendFiles {
            device_fingerprint: b_fp.clone(),
            files: vec![file.clone()],
            pin: Some("9999".to_string()),
        });
        let (_, ok, error, _) =
            wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
        assert!(!ok);
        assert!(error.as_deref().unwrap_or("").contains("401"), "{error:?}");
    }
    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp,
        files: vec![file],
        pin: Some("1234".to_string()),
    });
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("429"), "{error:?}");
}

#[test]
fn second_prepare_is_rejected_with_409_while_session_is_pending() {
    let receiver = Node::start("busy-b", "Bob", |opts| {
        opts.require_confirm = true;
    });
    let sender = Node::start("busy-a", "Alice", |_| {});
    let b_fp = receiver.fingerprint();
    sender
        .svc
        .register_peer(receiver.peer_ip(), receiver.port, "https", Some(&b_fp))
        .unwrap();
    let out = TempDir::new("busy-out");
    let file1 = write_file(out.path(), "first.txt", b"first");
    let file2 = write_file(out.path(), "second.txt", b"second");

    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp.clone(),
        files: vec![file1],
        pin: None,
    });
    let request = match wait_for(&receiver.rx, Duration::from_secs(10), |event| {
        matches!(event, DropEvent::IncomingRequest(_))
    }) {
        DropEvent::IncomingRequest(request) => request,
        _ => unreachable!(),
    };

    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp,
        files: vec![file2],
        pin: None,
    });
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, ok, error, _| {
        !ok && error.is_some_and(|e| e.contains("409"))
    });
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("409"));

    receiver
        .svc
        .command(DropCommand::RejectIncoming(request.session_id));
    let (_, _, ok, _) = wait_incoming_finished(&receiver.rx, Duration::from_secs(10));
    assert!(!ok);
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("403"));
}

#[test]
fn cancelling_outgoing_transfer_while_awaiting_confirmation_reports_cancelled() {
    let receiver = Node::start("cancel-b", "Bob", |opts| {
        opts.require_confirm = true;
    });
    let sender = Node::start("cancel-a", "Alice", |_| {});
    let b_fp = receiver.fingerprint();
    sender
        .svc
        .register_peer(receiver.peer_ip(), receiver.port, "https", Some(&b_fp))
        .unwrap();
    let out = TempDir::new("cancel-out");
    let file = write_file(out.path(), "cancel-me.txt", b"cancel-content");

    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: b_fp,
        files: vec![file],
        pin: None,
    });
    let request = match wait_for(&receiver.rx, Duration::from_secs(10), |event| {
        matches!(event, DropEvent::IncomingRequest(_))
    }) {
        DropEvent::IncomingRequest(request) => request,
        _ => unreachable!(),
    };
    let transfer_id = match wait_for(&sender.rx, Duration::from_secs(10), |event| {
        matches!(
            event,
            DropEvent::Progress(progress) if progress.direction == TransferDirection::Outgoing
        )
    }) {
        DropEvent::Progress(progress) => progress.session_id,
        _ => unreachable!(),
    };

    sender.svc.command(DropCommand::CancelSession(transfer_id));
    receiver
        .svc
        .command(DropCommand::AcceptIncoming(request.session_id));

    let (_, _, ok, error) = wait_incoming_finished(&receiver.rx, Duration::from_secs(10));
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("取消"), "{error:?}");
    let (_, ok, error, _) = wait_outgoing(&sender.rx, Duration::from_secs(10), |_, _, _, _| true);
    assert!(!ok);
    assert!(error.as_deref().unwrap_or("").contains("取消"), "{error:?}");
    assert!(!receiver.receive_dir.join("cancel-me.txt").exists());
    assert!(receiver.svc.snapshot().active_incoming.is_none());
    assert!(sender.svc.snapshot().outgoing.is_empty());
}

#[test]
fn port_conflict_reports_port_in_use_and_probe_detects_occupied_port() {
    let first = Node::start("port-a", "Alice", |_| {});
    let port = first.port;

    let dir = TempDir::new("port-b");
    let mut opts = DropOptions::new("Bob", dir.path().join("receive"), dir.path().join("data"));
    opts.port = port;
    opts.bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (tx, rx) = mpsc::channel();
    let err = match DropService::start(opts, tx) {
        Ok(service) => {
            service.shutdown();
            panic!("同端口第二实例必须启动失败");
        }
        Err(err) => err,
    };
    assert!(err.to_string().contains("占用") || err.to_string().contains("监听"));
    match rx.try_recv() {
        Ok(DropEvent::Status(DropStatus::PortInUse { port: p })) => assert_eq!(p, port),
        other => panic!("期望 PortInUse 状态事件，实际 {other:?}"),
    }

    // 用 0.0.0.0 同时占住 TCP/UDP，验证探测函数返回不可用；释放后可恢复。
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    let hold_tcp = TcpListener::bind(addr).unwrap();
    let probe_port = hold_tcp.local_addr().unwrap().port();
    let hold_udp = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, probe_port)));
    if let Ok(hold_udp) = hold_udp {
        assert!(!probe_port_available(probe_port));
        drop(hold_udp);
    }
    drop(hold_tcp);
    assert!(probe_port_available(probe_port));

    first.svc.shutdown();
}

#[test]
fn plain_http_legacy_peer_requires_allow_legacy_http_flag() {
    let plain = Node::start("legacy-plain", "Plain", |opts| {
        opts.encryption = false;
        opts.allow_legacy_http = true;
    });
    let https_only = Node::start("legacy-https", "HttpsOnly", |_| {});
    let allowed = Node::start("legacy-allowed", "Allowed", |opts| {
        opts.allow_legacy_http = true;
    });

    let err = https_only
        .svc
        .register_peer(plain.peer_ip(), plain.port, "http", None)
        .expect_err("未开启 allow_legacy_http 时应拒绝明文 HTTP");
    assert!(err.to_string().contains("allow_legacy_http"));
    assert!(https_only.svc.snapshot().devices.is_empty());

    let dev = allowed
        .svc
        .register_peer(plain.peer_ip(), plain.port, "http", None)
        .unwrap();
    assert_eq!(dev.alias, "Plain");
    assert_eq!(dev.protocol, "http");
    assert!(!dev.fingerprint.is_empty());
}
