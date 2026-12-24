//! GDI 屏幕采集：`CreateDCW("DISPLAY")` + 32bpp 自上而下 DIB + `BitBlt(SRCCOPY|CAPTUREBLT)`。
//!
//! 说明：GDI 采集读取的是桌面合成后的屏幕像素（含被其它窗口遮挡的内容，
//! 因为 DWM 的桌面 DC 包含合成结果）；但锁屏、UAC 安全桌面、DRM 保护内容
//! 以及某些独占全屏场景下 `BitBlt` 会失败或得到黑屏。

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{w, PCWSTR};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, POINT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetCursorPos, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON,
    SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::Rect;

/// GDI 采集会话。所有 GDI 句柄都在创建它的线程内使用与释放；不实现 `Send`。
pub struct GdiCapture {
    screen_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    capture_cursor: bool,
    cursor_info: CURSORINFO,
    /// 是否在画面中标记鼠标点击位置（按下时出现扩散红圈）。
    show_clicks: bool,
    left_down: bool,
    right_down: bool,
    last_click: Option<(i32, i32, Instant)>,
}

impl GdiCapture {
    /// 创建采集会话。`region` 为 None 时采集主显示器；区域会被裁剪到虚拟屏幕范围内，
    /// 宽高向下取偶（H.264 编码要求偶数尺寸），并保证不小于 16x16。
    pub fn new(region: Option<Rect>, capture_cursor: bool) -> Result<Self> {
        let (vs_x, vs_y, vs_w, vs_h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if vs_w <= 0 || vs_h <= 0 {
            bail!("无法获取屏幕尺寸（无交互式桌面会话？）");
        }
        let (req_x, req_y, req_w, req_h) = match region {
            Some(r) => (r.x, r.y, r.w, r.h),
            None => unsafe { (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) },
        };
        if req_w <= 0 || req_h <= 0 {
            bail!("无效的录制区域: {}x{}", req_w, req_h);
        }
        // 裁剪到虚拟屏幕范围
        let x0 = req_x.max(vs_x);
        let y0 = req_y.max(vs_y);
        let x1 = (req_x as i64 + req_w as i64).min((vs_x + vs_w) as i64);
        let y1 = (req_y as i64 + req_h as i64).min((vs_y + vs_h) as i64);
        if x1 <= x0 as i64 || y1 <= y0 as i64 {
            bail!("录制区域不在屏幕范围内");
        }
        let w = (((x1 - x0 as i64) as i32) & !1) as u32;
        let h = (((y1 - y0 as i64) as i32) & !1) as u32;
        if w < 16 || h < 16 {
            bail!("录制区域过小（至少 16x16，当前 {}x{}）", w, h);
        }

        let screen_dc = unsafe { CreateDCW(w!("DISPLAY"), PCWSTR::null(), PCWSTR::null(), None) };
        if screen_dc.0.is_null() {
            bail!("CreateDCW(\"DISPLAY\") 失败（无桌面会话？）");
        }
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.0.is_null() {
            unsafe {
                let _ = DeleteDC(screen_dc);
            }
            bail!("CreateCompatibleDC 失败");
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                // 负高度 = 自上而下 DIB，内存中第一行即图像顶行
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap = match unsafe {
            CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None::<&HANDLE>, 0)
        } {
            Ok(b) => b,
            Err(e) => {
                unsafe {
                    let _ = DeleteDC(mem_dc);
                    let _ = DeleteDC(screen_dc);
                }
                return Err(anyhow!("CreateDIBSection 失败: {e}"));
            }
        };
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem_dc);
                let _ = DeleteDC(screen_dc);
            }
            bail!("CreateDIBSection 未返回像素指针");
        }
        let old_obj = unsafe { SelectObject(mem_dc, bitmap) };
        // SelectObject 失败返回 HGDI_ERROR(-1)，而不是 NULL。
        if old_obj.0.is_null() || old_obj.0 == (!0usize as *mut core::ffi::c_void) {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem_dc);
                let _ = DeleteDC(screen_dc);
            }
            bail!("SelectObject 失败");
        }

        Ok(Self {
            screen_dc,
            mem_dc,
            bitmap,
            old_obj,
            bits: bits as *mut u8,
            width: w,
            height: h,
            origin_x: x0,
            origin_y: y0,
            capture_cursor,
            cursor_info: CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            },
            show_clicks: false,
            left_down: false,
            right_down: false,
            last_click: None,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn set_show_clicks(&mut self, show: bool) {
        self.show_clicks = show;
        if !show {
            self.last_click = None;
        }
    }

    /// 采集一帧到 `out`（长度必须为 width*height*4，自上而下 BGRA）。
    pub fn grab(&mut self, out: &mut [u8]) -> Result<()> {
        let w = self.width as i32;
        let h = self.height as i32;
        let frame_bytes = self.width as usize * self.height as usize * 4;
        if out.len() != frame_bytes {
            bail!("帧缓冲长度错误: 期望 {frame_bytes}，实际 {}", out.len());
        }
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                w,
                h,
                self.screen_dc,
                self.origin_x,
                self.origin_y,
                SRCCOPY | CAPTUREBLT,
            )
            .context("BitBlt 采集屏幕失败（桌面可能已锁定或处于安全桌面）")?;

            if self.capture_cursor {
                self.cursor_info.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
                if GetCursorInfo(&mut self.cursor_info).is_ok()
                    && (self.cursor_info.flags.0 & CURSOR_SHOWING.0) != 0
                    && !self.cursor_info.hCursor.0.is_null()
                {
                    // 坐标换算到 DIB 内；光标部分在区域外时由 DrawIconEx 裁剪
                    let cx = self.cursor_info.ptScreenPos.x - self.origin_x;
                    let cy = self.cursor_info.ptScreenPos.y - self.origin_y;
                    let _ = DrawIconEx(
                        self.mem_dc,
                        cx,
                        cy,
                        HICON(self.cursor_info.hCursor.0),
                        0,
                        0,
                        0,
                        None::<&HBRUSH>,
                        DI_NORMAL,
                    );
                }
            }

            // 点击位置标记：检测左右键按下瞬间，记录屏幕坐标并在 700ms 内绘制扩散圆环。
            let left = (GetAsyncKeyState(VK_LBUTTON.0 as i32) & (0x8000u16 as i16)) != 0;
            let right = (GetAsyncKeyState(VK_RBUTTON.0 as i32) & (0x8000u16 as i16)) != 0;
            if (left && !self.left_down) || (right && !self.right_down) {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    self.last_click = Some((pt.x, pt.y, Instant::now()));
                }
            }
            self.left_down = left;
            self.right_down = right;
            std::ptr::copy_nonoverlapping(self.bits, out.as_mut_ptr(), frame_bytes);
            if self.show_clicks {
                if let Some((sx, sy, at)) = self.last_click {
                    let elapsed = at.elapsed();
                    if elapsed < Duration::from_millis(700) {
                        let progress = elapsed.as_secs_f32() / 0.7;
                        draw_click_ring(
                            out,
                            self.width,
                            self.height,
                            sx - self.origin_x,
                            sy - self.origin_y,
                            progress,
                        );
                    } else {
                        self.last_click = None;
                    }
                }
            }
        }
        Ok(())
    }
}

/// 在 BGRA 帧缓冲上绘制点击扩散圆环（颜色红橙，随进度变淡扩大）。
pub fn draw_click_ring(out: &mut [u8], w: u32, h: u32, cx: i32, cy: i32, progress: f32) {
    let progress = progress.clamp(0.0, 1.0);
    let radius = 6.0 + 16.0 * progress;
    let thickness = 3.0;
    let alpha = (1.0 - progress).clamp(0.0, 1.0) * 0.9;
    if alpha <= 0.01 {
        return;
    }
    let reach = radius.ceil() as i32 + 3;
    let x0 = (cx - reach).max(0);
    let y0 = (cy - reach).max(0);
    let x1 = (cx + reach).min(w as i32 - 1);
    let y1 = (cy + reach).min(h as i32 - 1);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = (x - cx) as f32;
            let dy = (y - cy) as f32;
            let d = (dx * dx + dy * dy).sqrt();
            let on_ring = (d - radius).abs() <= thickness * 0.5;
            let on_dot = d <= 2.5;
            if !on_ring && !on_dot {
                continue;
            }
            let idx = ((y as u32 * w + x as u32) * 4) as usize;
            if idx + 3 >= out.len() {
                continue;
            }
            let a = if on_dot { 0.95 } else { alpha };
            // BGRA 红橙色 (RGB 255, 72, 52)
            out[idx] = (out[idx] as f32 * (1.0 - a) + 52.0 * a).round() as u8;
            out[idx + 1] = (out[idx + 1] as f32 * (1.0 - a) + 72.0 * a).round() as u8;
            out[idx + 2] = (out[idx + 2] as f32 * (1.0 - a) + 255.0 * a).round() as u8;
            out[idx + 3] = 255;
        }
    }
}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem_dc);
            let _ = DeleteDC(self.screen_dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_ring_marks_pixels_around_the_click_point() {
        let (w, h) = (64u32, 64u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        draw_click_ring(&mut buf, w, h, 32, 32, 0.0);
        let pixel = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        };
        let ring = pixel(38, 32);
        assert!(ring[2] > 180 && ring[3] == 255, "ring pixel={ring:?}");
        let dot = pixel(32, 32);
        assert!(dot[2] > 180, "dot pixel={dot:?}");
        assert_eq!(pixel(5, 5), [0, 0, 0, 0]);
    }

    #[test]
    fn rejects_invalid_regions_before_touching_gdi() {
        assert!(GdiCapture::new(Some(Rect { x: 0, y: 0, w: 0, h: 100 }), false).is_err());
        assert!(GdiCapture::new(Some(Rect { x: 0, y: 0, w: 100, h: -5 }), false).is_err());
        assert!(GdiCapture::new(Some(Rect { x: 0, y: 0, w: 8, h: 8 }), false).is_err());
    }
}
