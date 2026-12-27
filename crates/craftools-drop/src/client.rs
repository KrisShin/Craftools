//! LocalSend v2.2 HTTP(S) 客户端（复用工作区已有 `ureq` + 直接依赖的 `rustls`）。
//!
//! 关键取舍：
//! - 每次请求临时构建 `Agent`：LocalSend 请求是低频控制面 + 文件流上传，连接复用收益小；
//!   这样每个目标证书指纹都能得到独立且不可变的 TLS 校验配置，不会缓存错误信任状态。
//! - 关闭 ureq 的环境代理自动探测：局域网直连 IP，系统代理会把 127.0.0.1/内网地址错误转发。
//! - 上传用自定义 `Read` 包装文件流，按 64 KiB 级别读取并回传进度；取消通过共享原子标志在
//!   下一次读取时中断，不把整文件读入内存。
//! - 4xx/5xx 不当作传输层异常，而是把状态码返回给调用方按 LocalSend 语义映射
//!   （401 需要 PIN、409 忙、422 校验失败等）。

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::cert;
use crate::model::{
    FileMetadata, PrepareUploadRequest, PublicInfoResponse, WireInfo, MAX_JSON_BODY,
};
use crate::util::percent_encode_query;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Timeouts {
    pub connect: Duration,
    pub read: Duration,
    pub write: Duration,
}

impl Timeouts {
    pub(crate) const PROBE: Self = Self {
        connect: Duration::from_millis(500),
        read: Duration::from_millis(500),
        write: Duration::from_millis(500),
    };
    pub(crate) const REGISTER: Self = Self {
        connect: Duration::from_secs(2),
        read: Duration::from_secs(2),
        write: Duration::from_secs(2),
    };
    /// prepare-upload 会阻塞到接收方用户确认（最长 60 s），读超时需覆盖确认时间。
    pub(crate) const PREPARE: Self = Self {
        connect: Duration::from_secs(5),
        read: Duration::from_secs(75),
        write: Duration::from_secs(30),
    };
    pub(crate) const UPLOAD: Self = Self {
        connect: Duration::from_secs(5),
        read: Duration::from_secs(30),
        write: Duration::from_secs(15),
    };
    pub(crate) const CANCEL: Self = Self {
        connect: Duration::from_secs(2),
        read: Duration::from_secs(3),
        write: Duration::from_secs(3),
    };
}

#[derive(Clone, Debug)]
pub(crate) struct ClientResponse {
    pub status: u16,
    pub body: Vec<u8>,
    /// HTTPS 握手时实际看到的服务端证书指纹；HTTP 为 None。
    pub cert_fingerprint: Option<String>,
}

fn url_for(ip: IpAddr, port: u16, protocol: &str, path_and_query: &str) -> String {
    match ip {
        IpAddr::V4(v4) => format!("{protocol}://{v4}:{port}{path_and_query}"),
        IpAddr::V6(v6) => format!("{protocol}://[{v6}]:{port}{path_and_query}"),
    }
}

fn build_agent(
    expected_fingerprint: Option<&str>,
    timeouts: Timeouts,
) -> Result<(ureq::Agent, Arc<std::sync::Mutex<Option<String>>>)> {
    let tls = cert::client_tls(expected_fingerprint)?;
    let agent = ureq::AgentBuilder::new()
        .tls_config(tls.config)
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout_connect(timeouts.connect)
        .timeout_read(timeouts.read)
        .timeout_write(timeouts.write)
        .build();
    Ok((agent, tls.captured_fingerprint))
}

fn read_limited_response(resp: ureq::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut reader = resp.into_reader().take(MAX_JSON_BODY as u64 + 1);
    reader
        .read_to_end(&mut body)
        .context("读取对端响应体失败")?;
    if body.len() > MAX_JSON_BODY {
        bail!("对端响应体超过 1 MiB 限制");
    }
    Ok(body)
}

fn finish(
    result: Result<ureq::Response, ureq::Error>,
    captured: &Arc<std::sync::Mutex<Option<String>>>,
) -> Result<ClientResponse> {
    let cert_fingerprint = captured.lock().ok().and_then(|slot| slot.clone());
    match result {
        Ok(resp) => {
            let status = resp.status();
            let body = read_limited_response(resp)?;
            Ok(ClientResponse {
                status,
                body,
                cert_fingerprint,
            })
        }
        Err(ureq::Error::Status(status, resp)) => {
            let body = read_limited_response(resp).unwrap_or_default();
            Ok(ClientResponse {
                status,
                body,
                cert_fingerprint,
            })
        }
        Err(ureq::Error::Transport(err)) => Err(anyhow::anyhow!("连接对端失败: {err}")),
    }
}

pub(crate) fn post_json<T: serde::Serialize>(
    ip: IpAddr,
    port: u16,
    protocol: &str,
    expected_fingerprint: Option<&str>,
    path_and_query: &str,
    payload: &T,
    timeouts: Timeouts,
) -> Result<ClientResponse> {
    let body = serde_json::to_vec(payload).context("序列化请求体失败")?;
    let (agent, captured) = build_agent(expected_fingerprint, timeouts)?;
    let url = url_for(ip, port, protocol, path_and_query);
    let result = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .send_bytes(&body);
    finish(result, &captured)
}

fn post_empty(
    ip: IpAddr,
    port: u16,
    protocol: &str,
    expected_fingerprint: Option<&str>,
    path_and_query: &str,
    timeouts: Timeouts,
) -> Result<ClientResponse> {
    let (agent, captured) = build_agent(expected_fingerprint, timeouts)?;
    let url = url_for(ip, port, protocol, path_and_query);
    let result = agent.post(&url).call();
    finish(result, &captured)
}

pub(crate) fn register_with_fingerprint(
    ip: IpAddr,
    port: u16,
    protocol: &str,
    expected_fingerprint: Option<&str>,
    info: &WireInfo,
    timeouts: Timeouts,
) -> Result<(PublicInfoResponse, Option<String>)> {
    let resp = post_json(
        ip,
        port,
        protocol,
        expected_fingerprint,
        "/api/localsend/v2/register",
        info,
        timeouts,
    )?;
    if resp.status != 200 {
        bail!("/register 返回 HTTP {}", resp.status);
    }
    let parsed =
        serde_json::from_slice::<PublicInfoResponse>(&resp.body).context("解析 /register 响应失败")?;
    Ok((parsed, resp.cert_fingerprint))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_upload(
    ip: IpAddr,
    port: u16,
    protocol: &str,
    expected_fingerprint: Option<&str>,
    info: &WireInfo,
    files: BTreeMap<String, FileMetadata>,
    pin: Option<&str>,
    timeouts: Timeouts,
) -> Result<ClientResponse> {
    let mut path = "/api/localsend/v2/prepare-upload".to_string();
    if let Some(pin) = pin.map(str::trim).filter(|p| !p.is_empty()) {
        path.push_str("?pin=");
        path.push_str(&percent_encode_query(pin));
    }
    let payload = PrepareUploadRequest {
        info: info.clone(),
        files,
    };
    post_json(
        ip,
        port,
        protocol,
        expected_fingerprint,
        &path,
        &payload,
        timeouts,
    )
}

pub(crate) fn cancel_upload(
    ip: IpAddr,
    port: u16,
    protocol: &str,
    expected_fingerprint: Option<&str>,
    session_id: &str,
    timeouts: Timeouts,
) -> Result<ClientResponse> {
    let path = format!(
        "/api/localsend/v2/cancel?sessionId={}",
        percent_encode_query(session_id)
    );
    post_empty(ip, port, protocol, expected_fingerprint, &path, timeouts)
}

pub(crate) struct ProgressReader<F> {
    inner: File,
    cancel: Arc<AtomicBool>,
    on_progress: F,
}

impl<F: FnMut(u64)> Read for ProgressReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "transfer cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            (self.on_progress)(n as u64);
        }
        Ok(n)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn upload_file<F: FnMut(u64)>(
    ip: IpAddr,
    port: u16,
    protocol: &str,
    expected_fingerprint: Option<&str>,
    session_id: &str,
    file_id: &str,
    token: &str,
    path: &std::path::Path,
    size: u64,
    timeouts: Timeouts,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<ClientResponse> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("读取文件元数据失败: {}", path.display()))?;
    if !meta.is_file() {
        bail!("只能发送普通文件: {}", path.display());
    }
    if meta.len() != size {
        bail!("文件在发送前发生变化（大小不一致）: {}", path.display());
    }
    let file = File::open(path).with_context(|| format!("打开文件失败: {}", path.display()))?;
    let (agent, captured) = build_agent(expected_fingerprint, timeouts)?;
    let target = format!(
        "/api/localsend/v2/upload?sessionId={}&fileId={}&token={}",
        percent_encode_query(session_id),
        percent_encode_query(file_id),
        percent_encode_query(token)
    );
    if target.len() > 8 * 1024 {
        bail!("上传 URL 过长");
    }
    // percent_encode_query 已保证 target 只含合法 ASCII，无需额外编码。
    let url = url_for(ip, port, protocol, &target);
    let reader = ProgressReader {
        inner: file,
        cancel,
        on_progress,
    };
    let result = agent
        .post(&url)
        .set("Content-Type", "application/octet-stream")
        .set("Content-Length", &size.to_string())
        .send(reader);
    finish(result, &captured)
}
