//! Win32 剪贴板读写：CF_DIB（24 位自底向上）+ 注册的 "PNG" 格式 + CF_UNICODETEXT 文本。

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

use crate::bgra::{decode_png, parse_dib, ImageBuf};
use crate::wutil::wide;

const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;
const CF_UNICODETEXT: u32 = 13;

/// 打开剪贴板后的自动关闭守卫。
struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// 打开剪贴板，失败时短暂重试（其他程序可能正占用）。
fn open_clipboard(owner: HWND) -> Result<ClipboardGuard> {
    for attempt in 0..12 {
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return Ok(ClipboardGuard);
        }
        if attempt < 11 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    bail!("无法打开剪贴板（可能被其它程序占用）");
}

/// 把字节写入 HGLOBAL 并交给剪贴板（成功后内存归系统所有，不再释放）。
unsafe fn set_bytes(format: u32, bytes: &[u8]) -> Result<()> {
    let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).context("GlobalAlloc 失败")?;
    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        let _ = GlobalFree(hglobal);
        bail!("GlobalLock 失败");
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
    let _ = GlobalUnlock(hglobal);
    if let Err(e) = SetClipboardData(format, HANDLE(hglobal.0)) {
        let _ = GlobalFree(hglobal);
        return Err(e).context("SetClipboardData 失败");
    }
    Ok(())
}

/// 把文本编码为 `CF_UNICODETEXT` 要求的 UTF-16LE 字节（含结尾 NUL）。
pub(crate) fn utf16_clipboard_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// 把纯文本写入剪贴板（CF_UNICODETEXT）。取色复制 `#RRGGBB` / `rgb(r, g, b)` 使用。
pub fn copy_text_to_clipboard(owner: HWND, text: &str) -> Result<()> {
    let bytes = utf16_clipboard_bytes(text);
    let _guard = open_clipboard(owner)?;
    unsafe {
        EmptyClipboard().context("EmptyClipboard 失败")?;
        set_bytes(CF_UNICODETEXT, &bytes)?;
    }
    Ok(())
}

/// 返回已注册的 "PNG" 剪贴板格式 id（失败返回 0）。
pub fn png_clipboard_format() -> u32 {
    let name = wide("PNG");
    unsafe { RegisterClipboardFormatW(PCWSTR(name.as_ptr())) }
}

/// 把图像写入剪贴板：CF_DIB（24 位、自底向上）+ 注册的 "PNG" 格式。
///
/// `owner` 可为空窗口句柄。调用失败时返回 Err，调用方决定是否提示。
pub fn copy_image_to_clipboard(owner: HWND, img: &ImageBuf) -> Result<()> {
    if img.width == 0 || img.height == 0 {
        bail!("图片为空");
    }
    let dib = img.to_dib24();
    let png = img.encode_png().ok();
    let _guard = open_clipboard(owner)?;
    unsafe {
        EmptyClipboard().context("EmptyClipboard 失败")?;
        set_bytes(CF_DIB, &dib)?;
        if let Some(png) = png {
            let fmt = png_clipboard_format();
            if fmt != 0 {
                // PNG 属于附加格式，失败不影响 CF_DIB 可用。
                let _ = set_bytes(fmt, &png);
            }
        }
    }
    Ok(())
}

unsafe fn get_global_bytes(format: u32) -> Option<Vec<u8>> {
    let handle = GetClipboardData(format).ok()?;
    let hglobal = HGLOBAL(handle.0);
    let size = GlobalSize(hglobal);
    if size == 0 {
        return None;
    }
    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        return None;
    }
    let out = std::slice::from_raw_parts(ptr as *const u8, size).to_vec();
    let _ = GlobalUnlock(hglobal);
    Some(out)
}

/// 读取剪贴板图片：依次尝试 CF_DIBV5、CF_DIB、注册的 "PNG" 格式。
pub fn read_image_from_clipboard() -> Result<ImageBuf> {
    let png_fmt = png_clipboard_format();
    let mut dibv5: Option<Vec<u8>> = None;
    let mut dib: Option<Vec<u8>> = None;
    let mut png: Option<Vec<u8>> = None;
    {
        let _guard = open_clipboard(HWND::default())?;
        unsafe {
            if IsClipboardFormatAvailable(CF_DIBV5).is_ok() {
                dibv5 = get_global_bytes(CF_DIBV5);
            }
            if IsClipboardFormatAvailable(CF_DIB).is_ok() {
                dib = get_global_bytes(CF_DIB);
            }
            if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
                png = get_global_bytes(png_fmt);
            }
        }
    }
    let mut errors: Vec<String> = Vec::new();
    for (name, data) in [("CF_DIBV5", dibv5), ("CF_DIB", dib)] {
        if let Some(bytes) = data {
            match parse_dib(&bytes) {
                Ok(img) => return Ok(img),
                Err(e) => errors.push(format!("{name}: {e}")),
            }
        }
    }
    if let Some(bytes) = png {
        match decode_png(&bytes) {
            Ok(img) => return Ok(img),
            Err(e) => errors.push(format!("PNG: {e}")),
        }
    }
    if errors.is_empty() {
        bail!("剪贴板中没有图片（需要 CF_DIB / CF_DIBV5 或 PNG 格式）");
    }
    Err(anyhow!("剪贴板图片解析失败: {}", errors.join("; ")))
}
