//! craftools-drop 离线自测程序：
//! 在 127.0.0.1 上启动两个真实 `DropService`（HTTPS + 指纹 pin），走完整回环链路：
//! 1) 双向 `/register` 发现；
//! 2) 多文件发送（中文文件名 + 二进制）并校验落盘内容与临时文件清理；
//! 3) PIN 缺失/错误返回 401，正确 PIN 成功；
//! 4) 接收确认拒绝返回 403；
//! 5) 等待确认阶段取消发送，接收端清理会话。
//!
//! 运行：`cargo run -p craftools-drop --bin drop_selftest`
//! 输出目录可用环境变量 `CRAFTOOLS_DROP_SELFTEST_DIR` 覆盖。

use anyhow::{bail, Context, Result};
use craftools_drop::{
    DropCommand, DropEvent, DropOptions, DropService, TransferDirection,
};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

fn default_output_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CRAFTOOLS_DROP_SELFTEST_DIR") {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/agent-drop/selftest")
}

fn free_port() -> Result<u16> {
    for _ in 0..100 {
        let Ok(tcp) = TcpListener::bind(("127.0.0.1", 0)) else {
            continue;
        };
        let port = tcp.local_addr()?.port();
        let udp_ok = UdpSocket::bind(("127.0.0.1", port)).is_ok();
        drop(tcp);
        if udp_ok {
            return Ok(port);
        }
    }
    bail!("无法分配回环测试端口")
}

struct Node {
    svc: DropService,
    rx: Receiver<DropEvent>,
    port: u16,
    receive_dir: PathBuf,
}

impl Node {
    fn start(
        base: &Path,
        name: &str,
        tag: &str,
        configure: impl FnOnce(&mut DropOptions),
    ) -> Result<Self> {
        let port = free_port()?;
        let receive_dir = base.join(format!("{tag}-receive"));
        let data_dir = base.join(format!("{tag}-data"));
        let _ = fs::remove_dir_all(&receive_dir);
        let _ = fs::remove_dir_all(&data_dir);
        let mut opts = DropOptions::new(name, receive_dir.clone(), data_dir);
        opts.port = port;
        opts.bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
        opts.encryption = true;
        opts.require_confirm = false;
        configure(&mut opts);
        let (tx, rx) = mpsc::channel();
        let svc = DropService::start(opts, tx).with_context(|| format!("启动节点 {name} 失败"))?;
        Ok(Self {
            svc,
            rx,
            port,
            receive_dir,
        })
    }

    fn fingerprint(&self) -> String {
        self.svc.snapshot().local_fingerprint
    }

    fn register(&self, peer: &Node) -> Result<()> {
        let fp = peer.fingerprint();
        let dev = self
            .svc
            .register_peer(IpAddr::V4(Ipv4Addr::LOCALHOST), peer.port, "https", Some(&fp))
            .with_context(|| format!("注册对端 {} 失败", peer.port))?;
        if dev.fingerprint != fp {
            bail!("注册返回的指纹不一致");
        }
        Ok(())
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
) -> Result<DropEvent> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("等待事件超时");
        }
        match rx.recv_timeout(remaining) {
            Ok(event) => {
                if predicate(&event) {
                    return Ok(event);
                }
            }
            Err(RecvTimeoutError::Timeout) => bail!("等待事件超时"),
            Err(RecvTimeoutError::Disconnected) => bail!("事件通道已关闭"),
        }
    }
}

fn wait_outgoing(rx: &Receiver<DropEvent>, timeout: Duration) -> Result<(bool, Option<String>)> {
    match wait_for(rx, timeout, |event| {
        matches!(event, DropEvent::OutgoingFinished { .. })
    })? {
        DropEvent::OutgoingFinished { ok, error, .. } => Ok((ok, error)),
        _ => unreachable!(),
    }
}

fn wait_incoming(rx: &Receiver<DropEvent>, timeout: Duration) -> Result<(bool, Option<String>)> {
    match wait_for(rx, timeout, |event| {
        matches!(event, DropEvent::IncomingFinished { .. })
    })? {
        DropEvent::IncomingFinished { ok, error, .. } => Ok((ok, error)),
        _ => unreachable!(),
    }
}

fn wait_incoming_request(
    rx: &Receiver<DropEvent>,
    timeout: Duration,
) -> Result<craftools_drop::IncomingRequest> {
    match wait_for(rx, timeout, |event| {
        matches!(event, DropEvent::IncomingRequest(_))
    })? {
        DropEvent::IncomingRequest(request) => Ok(request),
        _ => unreachable!(),
    }
}

fn send(
    sender: &Node,
    receiver: &Node,
    files: Vec<PathBuf>,
    pin: Option<&str>,
) -> Result<()> {
    let fp = receiver.fingerprint();
    sender.svc.command(DropCommand::SendFiles {
        device_fingerprint: fp,
        files,
        pin: pin.map(str::to_string),
    });
    Ok(())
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

fn main() -> Result<()> {
    let out_dir = default_output_dir();
    let _ = fs::remove_dir_all(&out_dir);
    fs::create_dir_all(&out_dir).context("创建自测输出目录失败")?;
    let out_files = out_dir.join("source");
    fs::create_dir_all(&out_files)?;
    println!("== craftools-drop selftest ==");
    println!("输出目录: {}", out_dir.display());

    let text_bytes = "年度报告 — Craftools 互传自测\n".as_bytes().to_vec();
    let binary_bytes: Vec<u8> = (0u8..=255).cycle().take(512 * 1024 + 37).collect();
    let text_path = out_files.join("报告 2026.txt");
    let binary_path = out_files.join("payload.bin");
    fs::write(&text_path, &text_bytes)?;
    fs::write(&binary_path, &binary_bytes)?;

    let receiver = Node::start(&out_dir, "Selftest Receiver", "receiver", |_| {})?;
    let sender = Node::start(&out_dir, "Selftest Sender", "sender", |_| {})?;

    println!("\n[1] HTTPS 回环 /register 双向发现");
    sender.register(&receiver)?;
    receiver.register(&sender)?;
    if !sender
        .svc
        .snapshot()
        .devices
        .iter()
        .any(|d| d.alias == "Selftest Receiver")
    {
        bail!("发送端设备表未包含接收端");
    }
    if !receiver
        .svc
        .snapshot()
        .devices
        .iter()
        .any(|d| d.alias == "Selftest Sender")
    {
        bail!("接收端设备表未包含发送端");
    }
    println!("  PASS: 双向发现成功");

    println!("\n[2] 多文件发送与临时文件清理");
    let t0 = Instant::now();
    send(&sender, &receiver, vec![text_path.clone(), binary_path.clone()], None)?;
    let (ok, error) = wait_outgoing(&sender.rx, Duration::from_secs(30))?;
    if !ok {
        bail!("发送失败: {error:?}");
    }
    let (ok, error) = wait_incoming(&receiver.rx, Duration::from_secs(30))?;
    if !ok {
        bail!("接收失败: {error:?}");
    }
    let saved_text = receiver.receive_dir.join("报告 2026.txt");
    let saved_binary = receiver.receive_dir.join("payload.bin");
    if fs::read(&saved_text)? != text_bytes || fs::read(&saved_binary)? != binary_bytes {
        bail!("落盘文件内容与源文件不一致");
    }
    if !no_part_files(&receiver.receive_dir) {
        bail!("接收目录残留 .craftools-part 临时文件");
    }
    println!(
        "  PASS: 2 个文件（含中文名）校验一致，用时 {:.0} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );

    println!("\n[3] PIN 校验（缺失/错误 401，正确 PIN 成功）");
    let pin_receiver = Node::start(&out_dir, "Selftest PIN", "pin", |opts| {
        opts.require_confirm = false;
        opts.pin = Some("1234".to_string());
    })?;
    sender.register(&pin_receiver)?;
    let pin_file = out_files.join("pin-note.txt");
    fs::write(&pin_file, b"pin")?;
    send(&sender, &pin_receiver, vec![pin_file.clone()], None)?;
    let (ok, error) = wait_outgoing(&sender.rx, Duration::from_secs(15))?;
    if ok || !error.as_deref().unwrap_or("").contains("401") {
        bail!("缺少 PIN 时应返回 401，实际 ok={ok} error={error:?}");
    }
    send(&sender, &pin_receiver, vec![pin_file.clone()], Some("0000"))?;
    let (ok, error) = wait_outgoing(&sender.rx, Duration::from_secs(15))?;
    if ok || !error.as_deref().unwrap_or("").contains("401") {
        bail!("错误 PIN 应返回 401，实际 ok={ok} error={error:?}");
    }
    send(&sender, &pin_receiver, vec![pin_file], Some("1234"))?;
    let (ok, error) = wait_outgoing(&sender.rx, Duration::from_secs(15))?;
    if !ok {
        bail!("正确 PIN 发送失败: {error:?}");
    }
    let (ok, error) = wait_incoming(&pin_receiver.rx, Duration::from_secs(15))?;
    if !ok {
        bail!("PIN 接收失败: {error:?}");
    }
    if !pin_receiver.receive_dir.join("pin-note.txt").exists() {
        bail!("PIN 会话未落盘文件");
    }
    println!("  PASS: 401 拒绝与正确 PIN 传输均符合预期");

    println!("\n[4] 接收确认拒绝返回 403");
    let confirm_receiver = Node::start(&out_dir, "Selftest Confirm", "confirm", |opts| {
        opts.require_confirm = true;
    })?;
    sender.register(&confirm_receiver)?;
    let rejected_file = out_files.join("rejected.txt");
    fs::write(&rejected_file, b"rejected")?;
    send(&sender, &confirm_receiver, vec![rejected_file], None)?;
    let request = wait_incoming_request(&confirm_receiver.rx, Duration::from_secs(15))?;
    confirm_receiver
        .svc
        .command(DropCommand::RejectIncoming(request.session_id));
    let (ok, error) = wait_incoming(&confirm_receiver.rx, Duration::from_secs(15))?;
    if ok || !error.as_deref().unwrap_or("").contains("拒绝") {
        bail!("接收端拒绝事件异常: ok={ok} error={error:?}");
    }
    let (ok, error) = wait_outgoing(&sender.rx, Duration::from_secs(15))?;
    if ok || !error.as_deref().unwrap_or("").contains("403") {
        bail!("发送端未收到 403: ok={ok} error={error:?}");
    }
    if confirm_receiver.receive_dir.join("rejected.txt").exists() {
        bail!("被拒绝的文件不应落盘");
    }
    println!("  PASS: 拒绝返回 403 且无残留文件");

    println!("\n[5] 等待确认期间取消发送");
    let cancel_file = out_files.join("cancel.txt");
    fs::write(&cancel_file, b"cancel")?;
    send(&sender, &confirm_receiver, vec![cancel_file], None)?;
    let request = wait_incoming_request(&confirm_receiver.rx, Duration::from_secs(15))?;
    let transfer_id = match wait_for(&sender.rx, Duration::from_secs(15), |event| {
        matches!(
            event,
            DropEvent::Progress(progress) if progress.direction == TransferDirection::Outgoing
        )
    })? {
        DropEvent::Progress(progress) => progress.session_id,
        _ => unreachable!(),
    };
    sender.svc.command(DropCommand::CancelSession(transfer_id));
    confirm_receiver
        .svc
        .command(DropCommand::AcceptIncoming(request.session_id));
    let (_, error) = wait_incoming(&confirm_receiver.rx, Duration::from_secs(15))?;
    if !error.as_deref().unwrap_or("").contains("取消") {
        bail!("取消后接收端事件异常: {error:?}");
    }
    let (ok, error) = wait_outgoing(&sender.rx, Duration::from_secs(15))?;
    if ok || !error.as_deref().unwrap_or("").contains("取消") {
        bail!("取消后发送端事件异常: ok={ok} error={error:?}");
    }
    if confirm_receiver.receive_dir.join("cancel.txt").exists() {
        bail!("已取消文件不应落盘");
    }
    println!("  PASS: 取消发送后双方会话清理完成");

    drop(sender);
    drop(receiver);
    drop(pin_receiver);
    drop(confirm_receiver);
    println!("\n== 自测结果: 全部通过 ==");
    Ok(())
}
