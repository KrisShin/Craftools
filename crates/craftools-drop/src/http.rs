//! 最小 HTTP/1.1 服务端连接层：请求头解析、限制、响应序列化与 TLS 包装。
//!
//! 不引入 hyper/tiny_http 等依赖：LocalSend v2 只需要 5 个固定路由 + 原始二进制上传，
//! 单连接单请求（响应带 `Connection: close`）让内存与状态机保持可控。所有长度限制集中在这里：
//! 请求行 ≤ 8 KiB、头部总计 ≤ 64 KiB；支持 `Transfer-Encoding: chunked`（部分 LocalSend
//! 手机端上传文件时不带 Content-Length），其余传输编码与 chunked+Content-Length 混用一律拒绝，
//! 避免请求走私与缓慢/超大请求占用工作线程与内存。

use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use crate::model::{MAX_HEADER_BYTES, MAX_QUERY_BYTES, MAX_REQUEST_LINE};
use crate::util::percent_decode;

const MAX_HEADERS: usize = 100;
const MAX_METHOD_LEN: usize = 16;
const MAX_PATH_LEN: usize = 1024;

#[derive(Debug)]
pub(crate) struct HeadError {
    /// 0 表示对端直接断开，无需写响应。
    pub status: u16,
    pub message: String,
}

impl HeadError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RequestHead {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub content_length: Option<u64>,
    pub chunked: bool,
}

impl RequestHead {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub(crate) fn query_param(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(String::as_str)
    }
}

pub(crate) enum Connection {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Connection {
    pub(crate) fn new(tcp: TcpStream, tls: Option<&Arc<ServerConfig>>) -> io::Result<Self> {
        let _ = tcp.set_nodelay(true);
        // 单次读写阻塞上限；上传每 64 KiB 触发一次读，正常慢速传输不会连续 15 s 无数据。
        tcp.set_read_timeout(Some(Duration::from_secs(15)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(15)))?;
        match tls {
            Some(config) => {
                let conn = ServerConnection::new(config.clone())
                    .map_err(|e| io::Error::other(format!("创建 TLS 连接失败: {e}")))?;
                Ok(Self::Tls(Box::new(StreamOwned::new(conn, tcp))))
            }
            None => Ok(Self::Plain(tcp)),
        }
    }
}

impl Read for Connection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Connection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

fn read_line_limited<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if out.is_empty() { None } else { Some(out) });
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map(|p| p + 1).unwrap_or(available.len());
        if out.len() + take > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "line exceeds limit",
            ));
        }
        out.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(out));
        }
    }
}

fn trim_line_end(mut line: Vec<u8>) -> Vec<u8> {
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    line
}

fn parse_query(raw: &str) -> Result<HashMap<String, String>, HeadError> {
    if raw.len() > MAX_QUERY_BYTES {
        return Err(HeadError::new(400, "query string too long"));
    }
    let mut out = HashMap::new();
    if raw.is_empty() {
        return Ok(out);
    }
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        if out.len() >= 32 {
            return Err(HeadError::new(400, "too many query parameters"));
        }
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = percent_decode(key).ok_or_else(|| HeadError::new(400, "invalid query escape"))?;
        let value =
            percent_decode(value).ok_or_else(|| HeadError::new(400, "invalid query escape"))?;
        if key.is_empty() || key.len() > 128 || value.len() > 512 {
            return Err(HeadError::new(400, "invalid query parameter"));
        }
        out.insert(key, value);
    }
    Ok(out)
}

/// 读取并校验请求行与头部；只解析单个请求，不处理 pipelining/keep-alive。
pub(crate) fn read_request_head<R: BufRead>(reader: &mut R) -> Result<RequestHead, HeadError> {
    let first = match read_line_limited(reader, MAX_REQUEST_LINE) {
        Ok(Some(line)) => trim_line_end(line),
        Ok(None) => return Err(HeadError::new(0, "connection closed")),
        Err(_) => return Err(HeadError::new(400, "request line too long")),
    };
    let first = std::str::from_utf8(&first)
        .map_err(|_| HeadError::new(400, "request line is not UTF-8"))?;
    let mut parts = first.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(HeadError::new(400, "malformed request line"));
    };
    if parts.next().is_some() {
        return Err(HeadError::new(400, "malformed request line"));
    }
    if method.is_empty()
        || method.len() > MAX_METHOD_LEN
        || !method.bytes().all(|b| b.is_ascii_uppercase())
    {
        return Err(HeadError::new(400, "invalid method"));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HeadError::new(400, "unsupported HTTP version"));
    }
    if !target.starts_with('/') || target.len() > MAX_PATH_LEN {
        return Err(HeadError::new(400, "invalid request target"));
    }
    if target
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || b == b'#')
    {
        return Err(HeadError::new(400, "invalid request target"));
    }
    let (path, query_raw) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return Err(HeadError::new(400, "invalid path"));
    }
    let query = parse_query(query_raw)?;

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut total_header_bytes = 0usize;
    let mut header_count = 0usize;
    let mut chunked = false;
    loop {
        let line = match read_line_limited(reader, MAX_REQUEST_LINE) {
            Ok(Some(line)) => trim_line_end(line),
            Ok(None) => return Err(HeadError::new(400, "unexpected EOF in headers")),
            Err(_) => return Err(HeadError::new(400, "header line too long")),
        };
        total_header_bytes += line.len() + 2;
        if total_header_bytes > MAX_HEADER_BYTES {
            return Err(HeadError::new(400, "headers too large"));
        }
        if line.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(HeadError::new(400, "too many headers"));
        }
        // 拒绝 obs-fold 折叠行，避免代理/服务端解析差异。
        if matches!(line.first(), Some(b' ' | b'\t')) {
            return Err(HeadError::new(400, "folded headers are not supported"));
        }
        let line = std::str::from_utf8(&line)
            .map_err(|_| HeadError::new(400, "header is not UTF-8"))?;
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| HeadError::new(400, "malformed header"))?;
        let name = name.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(HeadError::new(400, "invalid header name"));
        }
        let value = value.trim();
        if value.chars().any(|c| c.is_control()) {
            return Err(HeadError::new(400, "invalid header value"));
        }
        let lower = name.to_ascii_lowercase();
        if lower == "transfer-encoding" {
            if headers.contains_key(&lower) {
                return Err(HeadError::new(400, "duplicate Transfer-Encoding"));
            }
            if value.trim().eq_ignore_ascii_case("chunked") {
                chunked = true;
            } else {
                return Err(HeadError::new(
                    400,
                    "Transfer-Encoding is not supported; use Content-Length",
                ));
            }
        }
        if lower == "content-length" {
            if headers.contains_key(&lower) {
                return Err(HeadError::new(400, "duplicate Content-Length"));
            }
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HeadError::new(400, "invalid Content-Length"));
            }
            value
                .parse::<u64>()
                .map_err(|_| HeadError::new(400, "invalid Content-Length"))?;
        }
        headers.insert(lower, value.to_string());
    }
    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<u64>().ok());
    if content_length.is_some_and(|n| n > i64::MAX as u64) {
        return Err(HeadError::new(400, "Content-Length too large"));
    }
    if chunked && content_length.is_some() {
        return Err(HeadError::new(
            400,
            "Transfer-Encoding cannot be combined with Content-Length",
        ));
    }

    Ok(RequestHead {
        method: method.to_string(),
        path: path.to_string(),
        query,
        headers,
        content_length,
        chunked,
    })
}

/// `Transfer-Encoding: chunked` 请求体解码器：边读边解码，不按 chunk-size 预分配内存。
pub(crate) struct ChunkedBody<R: BufRead> {
    reader: R,
    remaining: u64,
    finished: bool,
}

impl<R: BufRead> ChunkedBody<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self {
            reader,
            remaining: 0,
            finished: false,
        }
    }

    fn read_line_limited(&mut self, max: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let available = self.reader.fill_buf()?;
            if available.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in chunked body",
                ));
            }
            let newline = available.iter().position(|&b| b == b'\n');
            let take = newline.map_or(available.len(), |pos| pos + 1);
            if out.len() + take > max {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunked line too long",
                ));
            }
            out.extend_from_slice(&available[..take]);
            self.reader.consume(take);
            if newline.is_some() {
                return Ok(out);
            }
        }
    }

    fn next_chunk(&mut self) -> io::Result<()> {
        let mut line = self.read_line_limited(1024)?;
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        let size_part = line
            .split(|&b| b == b';')
            .next()
            .unwrap_or(&[])
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        if size_part.is_empty() || !size_part.iter().all(u8::is_ascii_hexdigit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid chunk size",
            ));
        }
        let size_text = std::str::from_utf8(&size_part)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        let size = u64::from_str_radix(size_text, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        if size == 0 {
            loop {
                let trailer = self.read_line_limited(8192)?;
                if trailer == b"\r\n" || trailer == b"\n" {
                    break;
                }
            }
            self.finished = true;
            self.remaining = 0;
        } else {
            self.remaining = size;
        }
        Ok(())
    }
}

impl<R: BufRead> Read for ChunkedBody<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.next_chunk()?;
            if self.finished {
                return Ok(0);
            }
        }
        let want = buf.len().min(self.remaining.min(usize::MAX as u64) as usize);
        let n = self.reader.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated chunk",
            ));
        }
        self.remaining -= n as u64;
        if self.remaining == 0 {
            let mut crlf = [0u8; 2];
            self.reader.read_exact(&mut crlf)?;
            if &crlf != b"\r\n" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "missing CRLF after chunk",
                ));
            }
        }
        Ok(n)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub(crate) fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub(crate) fn text(status: u16, message: &str) -> Self {
        Self {
            status,
            headers: vec![(
                "Content-Type".to_string(),
                "text/plain; charset=utf-8".to_string(),
            )],
            body: message.as_bytes().to_vec(),
        }
    }

    pub(crate) fn json<T: Serialize>(status: u16, value: &T) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body,
        }
    }

    pub(crate) fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

pub(crate) fn status_reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

pub(crate) fn write_response<W: Write>(writer: &mut W, response: &Response) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        status_reason(response.status)
    );
    head.push_str("Connection: close\r\n");
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str("X-Content-Type-Options: nosniff\r\n");
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", response.body.len()));
    writer.write_all(head.as_bytes())?;
    if !response.body.is_empty() {
        writer.write_all(&response.body)?;
    }
    writer.flush()
}

pub(crate) fn write_continue<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse(raw: &str) -> Result<RequestHead, HeadError> {
        let mut cursor = Cursor::new(raw.as_bytes().to_vec());
        read_request_head(&mut cursor)
    }

    #[test]
    fn request_line_path_query_and_headers_are_parsed() {
        let head = parse(
            "POST /api/localsend/v2/upload?sessionId=s1&token=a%2Bb HTTP/1.1\r\n\
             Content-Length: 12\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .unwrap();
        assert_eq!(head.method, "POST");
        assert_eq!(head.path, "/api/localsend/v2/upload");
        assert_eq!(head.query_param("sessionId"), Some("s1"));
        assert_eq!(head.query_param("token"), Some("a+b"));
        assert_eq!(head.content_length, Some(12));
        assert_eq!(head.header("host"), Some("127.0.0.1"));
    }

    #[test]
    fn chunked_transfer_encoding_is_parsed_and_unsupported_codings_are_rejected() {
        let head = parse("POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
        assert!(head.chunked);
        assert_eq!(head.content_length, None);

        for raw in [
            "POST /x HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n",
            "POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\n\r\n",
            "POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            assert_eq!(parse(raw).unwrap_err().status, 400, "{raw:?}");
        }
    }

    #[test]
    fn chunked_body_decodes_multiple_chunks_extensions_and_trailers() {
        let raw = b"5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: y\r\n\r\n";
        let mut body = ChunkedBody::new(Cursor::new(raw.to_vec()));
        let mut out = Vec::new();
        body.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn malformed_chunked_body_is_rejected() {
        let mut bad = ChunkedBody::new(Cursor::new(b"zz\r\n".to_vec()));
        let mut out = Vec::new();
        assert!(bad.read_to_end(&mut out).is_err());
        let mut short = ChunkedBody::new(Cursor::new(b"5\r\nhel".to_vec()));
        assert!(short.read_to_end(&mut out).is_err());
        let mut no_crlf = ChunkedBody::new(Cursor::new(b"3\r\nabcXX0\r\n\r\n".to_vec()));
        assert!(no_crlf.read_to_end(&mut out).is_err());
    }

    #[test]
    fn oversized_request_line_and_header_block_are_rejected() {
        let long_line = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_REQUEST_LINE));
        assert_eq!(parse(&long_line).unwrap_err().status, 400);

        let mut big = String::from("GET /x HTTP/1.1\r\n");
        for i in 0..200 {
            big.push_str(&format!("X-Pad-{i}: {}\r\n", "b".repeat(400)));
        }
        big.push_str("\r\n");
        assert_eq!(parse(&big).unwrap_err().status, 400);
    }

    #[test]
    fn duplicate_or_non_numeric_content_length_is_rejected() {
        assert_eq!(
            parse("POST /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n")
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(
            parse("POST /x HTTP/1.1\r\nContent-Length: -1\r\n\r\n")
                .unwrap_err()
                .status,
            400
        );
    }

    #[test]
    fn malformed_query_escape_is_rejected() {
        assert_eq!(parse("GET /x?a=%zz HTTP/1.1\r\n\r\n").unwrap_err().status, 400);
    }
}
