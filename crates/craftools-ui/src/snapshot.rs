//! 屏幕/窗口抓取（GDI `BitBlt`），供真机探针与截图对比使用；默认测试不依赖桌面会话。
//!
//! 输出为顶行优先 RGBA，透明窗口抓取到的是 DWM 合成后的最终画面（含亚克力/背景），
//! 与离屏 WIC 出图不同：离屏图用于视觉回归，屏幕抓取用于确认真实桌面合成效果。

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

/// 抓取结果（直通 RGBA，顶行优先）。
#[derive(Clone, Debug)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl CapturedImage {
    pub fn save_png(&self, path: &std::path::Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| format!("创建目录失败: {}", parent.display()))?;
            }
        }
        let file = std::fs::File::create(path).with_context(|| format!("创建 PNG 失败: {}", path.display()))?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().context("写 PNG 头失败")?;
        writer.write_image_data(&self.rgba).context("写 PNG 数据失败")?;
        Ok(())
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0; 4];
        }
        let i = ((y * self.width + x) * 4) as usize;
        [self.rgba[i], self.rgba[i + 1], self.rgba[i + 2], self.rgba[i + 3]]
    }
}

/// 抓取屏幕矩形 `(x, y, w, h)`（物理像素）。
pub fn capture_screen(x: i32, y: i32, w: i32, h: i32) -> Option<CapturedImage> {
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.0.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut out = None;
        if let Ok(dib) = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() {
                let old = SelectObject(mem, dib);
                let _ = BitBlt(mem, 0, 0, w, h, screen, x, y, SRCCOPY);
                SelectObject(mem, old);
                let bgra = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
                let mut rgba = Vec::with_capacity(bgra.len());
                for px in bgra.chunks_exact(4) {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
                out = Some(CapturedImage { width: w as u32, height: h as u32, rgba });
            }
            let _ = DeleteObject(dib);
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        out
    }
}

/// 抓取窗口外框范围（含阴影之外的可视边界）。
pub fn capture_window(hwnd: HWND) -> Option<CapturedImage> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    capture_screen(rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top)
}
