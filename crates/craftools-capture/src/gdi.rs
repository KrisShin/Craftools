//! 轻量 RAII 封装：内存 DC 与 32 位自上而下 DIBSection，避免 GDI 句柄泄漏。

use std::ptr;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};

/// `SelectObject` 失败返回 `HGDI_ERROR` (-1)，而非 NULL。
pub fn is_gdi_error(obj: HGDIOBJ) -> bool {
    obj.0.is_null() || obj.0 == (!0usize as *mut core::ffi::c_void)
}

/// 选择 GDI 对象并返回旧对象；失败时返回 None。
pub fn select_object(dc: HDC, obj: HGDIOBJ) -> Option<HGDIOBJ> {
    unsafe {
        let old = SelectObject(dc, obj);
        if is_gdi_error(old) {
            None
        } else {
            Some(old)
        }
    }
}

/// 恢复先前由 `select_object` 保存的 GDI 对象。
pub unsafe fn restore_object(dc: HDC, old: HGDIOBJ) {
    if !is_gdi_error(old) {
        let _ = SelectObject(dc, old);
    }
}

/// 内存 DC，Drop 时 DeleteDC。
pub struct MemDc(pub HDC);

impl MemDc {
    pub fn new() -> Option<MemDc> {
        unsafe {
            let dc = CreateCompatibleDC(HDC(ptr::null_mut()));
            if dc.0.is_null() {
                None
            } else {
                Some(MemDc(dc))
            }
        }
    }
}

impl Drop for MemDc {
    fn drop(&mut self) {
        unsafe {
            if !self.0 .0.is_null() {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

/// 32 位 BGRA、自上而下的 DIBSection，可直接读写 `bits`。
pub struct Dib {
    pub bmp: HBITMAP,
    pub bits: *mut u8,
    pub width: i32,
    pub height: i32,
}

impl Dib {
    pub fn new(width: i32, height: i32) -> Option<Dib> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = width;
            bmi.bmiHeader.biHeight = -height; // 负值 = 自上而下
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let mut bits: *mut core::ffi::c_void = ptr::null_mut();
            let bmp = CreateDIBSection(
                HDC(ptr::null_mut()),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                HANDLE(ptr::null_mut()),
                0,
            )
            .ok()?;
            if bmp.0.is_null() || bits.is_null() {
                if !bmp.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                }
                return None;
            }
            Some(Dib { bmp, bits: bits as *mut u8, width, height })
        }
    }

    pub fn byte_len(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 4
    }

    /// # Safety
    /// 调用方须保证 DIB 内存有效且不被并发写入。
    pub unsafe fn as_slice(&self) -> &[u8] {
        std::slice::from_raw_parts(self.bits, self.byte_len())
    }

    /// # Safety
    /// 调用方须保证 DIB 内存有效且不被并发访问。
    pub unsafe fn as_mut_slice(&mut self) -> &mut [u8] {
        std::slice::from_raw_parts_mut(self.bits, self.byte_len())
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            if !self.bmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_gdi_error_sentinel() {
        let hgdi_error = HGDIOBJ(!0usize as *mut core::ffi::c_void);
        assert!(is_gdi_error(hgdi_error));
        assert!(is_gdi_error(HGDIOBJ(ptr::null_mut())));
        assert!(!is_gdi_error(HGDIOBJ(std::ptr::NonNull::<u8>::dangling().as_ptr().cast())));
    }
}
