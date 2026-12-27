//! 跨模块复用的小工具：系统安全随机数、十六进制、SHA-256、查询串编解码、磁盘余量。
//!
//! 随机数直接走 Windows `BCryptGenRandom(BCRYPT_USE_SYSTEM_PREFERRED_RNG)`，不额外引入 `rand`
//! 依赖；会话 ID、文件 token、临时文件名都依赖该函数，不能退化成时间戳/原子计数器。

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::HSTRING;
use windows::Win32::Foundation::STATUS_SUCCESS;
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

pub(crate) fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    if !buf.is_empty() {
        let status = unsafe {
            BCryptGenRandom(
                None::<&BCRYPT_ALG_HANDLE>,
                &mut buf,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != STATUS_SUCCESS {
            bail!("系统随机数生成失败（NTSTATUS={:#x}）", status.0);
        }
    }
    Ok(buf)
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn random_hex(byte_len: usize) -> Result<String> {
    Ok(hex_encode(&random_bytes(byte_len)?))
}

pub(crate) fn decode_hex_32(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = value.as_bytes();
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex_encode(&Sha256::digest(data))
}

pub(crate) fn unix_now_secs() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

/// 比较 PIN/token 时不因提前返回泄漏长度前缀匹配信息；长度差异本身可接受（PIN 长度仅 4–8）。
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max = a.len().max(b.len());
    for i in 0..max {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        diff |= (av ^ bv) as usize;
    }
    diff == 0
}

pub(crate) fn percent_encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

/// 只解码 `%XX`，不把 `+` 当空格：LocalSend 的 sessionId/token 可能由对端自由生成，
/// 把 `+` 改写成空格会破坏上传 token 校验。
pub(crate) fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = hex_nibble(bytes[i + 1])?;
                let lo = hex_nibble(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn mime_from_filename(name: &str) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" => "text/plain",
        "json" => "application/json",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "gz" | "tar" => "application/gzip",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "exe" => "application/vnd.microsoft.portable-executable",
        _ => return "application/octet-stream".to_string(),
    };
    mime.to_string()
}

/// 返回接收目录所在卷对当前用户可用的剩余字节；API 失败时返回 None（由调用方决定是否跳过检查）。
pub(crate) fn free_disk_space(path: &Path) -> Option<u64> {
    let wide = HSTRING::from(path.as_os_str().to_string_lossy().as_ref());
    let mut available = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(&wide, Some(&mut available), None, None).is_ok()
    };
    ok.then_some(available)
}

pub(crate) fn ensure_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("创建目录失败: {}", path.display()))
}

/// 工作线程即使 panic 也不让后续请求因为锁中毒而永久失败；业务状态均由字段显式维护。
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_hex_produces_requested_length_and_varies() {
        let a = random_hex(16).unwrap();
        let b = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn decode_hex_32_rejects_wrong_length_and_non_hex() {
        assert!(decode_hex_32(&"ab".repeat(32)).is_some());
        assert!(decode_hex_32("abcd").is_none());
        assert!(decode_hex_32(&"zz".repeat(32)).is_none());
    }

    #[test]
    fn query_percent_encoding_round_trips_reserved_characters() {
        let raw = "a+b/c?d=e&f 中";
        let enc = percent_encode_query(raw);
        assert!(!enc.contains('&'));
        assert_eq!(percent_decode(&enc).unwrap(), raw);
        assert_eq!(percent_decode("a+b").unwrap(), "a+b");
        assert!(percent_decode("%zz").is_none());
    }

    #[test]
    fn mime_mapping_handles_common_extensions_case_insensitively() {
        assert_eq!(mime_from_filename("A.PNG"), "image/png");
        assert_eq!(mime_from_filename("noext"), "application/octet-stream");
    }

    #[test]
    fn constant_time_eq_matches_normal_equality() {
        assert!(constant_time_eq(b"1234", b"1234"));
        assert!(!constant_time_eq(b"1234", b"1235"));
        assert!(!constant_time_eq(b"1234", b"12345"));
    }
}
