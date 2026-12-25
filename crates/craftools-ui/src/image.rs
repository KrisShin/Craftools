//! BGRA 图像帧与位图缓存：供原生视频编辑页绘制预览帧与胶片条缩略图。
//!
//! 设计取舍：
//! - 应用层在多线程后台用 Media Foundation 抽帧，产出 BGRA 字节；这里用 `Arc<Vec<u8>>`
//!   包装成可廉价克隆的只读快照，经设置桥下发时不会每帧复制整幅画面。
//! - 每张图携带进程内唯一自增 id，原生窗口按 id 缓存 D2D 位图；预览帧每帧换新 id，
//!   缩略图在多次模型同步间复用同一 id，因此静态时不会重复上传纹理。
//! - 视频帧不透明，位图以 `D2D1_ALPHA_MODE_IGNORE` 创建，避免抽帧器未填满 alpha 通道时
//!   画面意外透明；缓存上限 96 项，超出按插入顺序淘汰最旧位图，防止连续播放累积显存。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::ui::Rect;

const CACHE_CAP: usize = 96;

/// 不可变的 BGRA 视频帧/缩略图快照。
#[derive(Clone, Debug)]
pub struct BgraImage {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    data: Arc<Vec<u8>>,
}

impl BgraImage {
    /// 校验尺寸与缓冲区长度后创建快照；长度不足或尺寸为 0 返回 None。
    pub fn new(id: u64, width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
        let need = width as usize * height as usize * 4;
        if id == 0 || width == 0 || height == 0 || data.len() < need {
            return None;
        }
        Some(Self { id, width, height, data: Arc::new(data) })
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn byte_len(&self) -> usize {
        self.data.len()
    }
}

/// 源图归一化取景框：用于把缩略图按 cover 方式裁切铺满目标单元格。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageUv {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl ImageUv {
    pub const FULL: Self = Self { u0: 0.0, v0: 0.0, u1: 1.0, v1: 1.0 };

    /// 按源宽高比与目标宽高比计算居中裁切的 cover 取景框（与旧 egui `cover_uv` 同口径）。
    pub fn cover(src_w: f32, src_h: f32, dst_w: f32, dst_h: f32) -> Self {
        if src_w <= 0.0 || src_h <= 0.0 || dst_w <= 0.0 || dst_h <= 0.0 {
            return Self::FULL;
        }
        let ta = src_w / src_h;
        let ra = dst_w / dst_h;
        if ta > ra {
            let w = ra / ta;
            let m = (1.0 - w) * 0.5;
            Self { u0: m, v0: 0.0, u1: 1.0 - m, v1: 1.0 }
        } else {
            let h = ta / ra;
            let m = (1.0 - h) * 0.5;
            Self { u0: 0.0, v0: m, u1: 1.0, v1: 1.0 - m }
        }
    }
}

/// 单线程 D2D 位图缓存（每个窗口线程/离屏绘制各自持有）。
#[derive(Default)]
pub struct ImageCache {
    entries: HashMap<u64, ID2D1Bitmap>,
    order: VecDeque<u64>,
}

impl ImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn bitmap_for(&mut self, rt: &ID2D1RenderTarget, image: &BgraImage) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.entries.get(&image.id) {
            return Some(b.clone());
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bmp = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U { width: image.width, height: image.height },
                Some(image.data().as_ptr() as *const core::ffi::c_void),
                image.width * 4,
                &props,
            )
        }
        .ok()?;
        if self.order.len() >= CACHE_CAP {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        self.order.push_back(image.id);
        self.entries.insert(image.id, bmp.clone());
        Some(bmp)
    }

    /// 将图像按 `uv` 子区域绘制到 `dest`（DIP）；`opacity` 为 0..=1 整体不透明度。
    pub fn draw(
        &mut self,
        rt: &ID2D1RenderTarget,
        image: &BgraImage,
        dest: Rect,
        uv: ImageUv,
        opacity: f32,
    ) {
        if dest.w <= 0.0 || dest.h <= 0.0 {
            return;
        }
        let Some(bmp) = self.bitmap_for(rt, image) else {
            return;
        };
        let src = D2D_RECT_F {
            left: uv.u0 * image.width as f32,
            top: uv.v0 * image.height as f32,
            right: uv.u1 * image.width as f32,
            bottom: uv.v1 * image.height as f32,
        };
        let dst = dest.d2d();
        unsafe {
            rt.DrawBitmap(
                &bmp,
                Some(&dst),
                opacity.clamp(0.0, 1.0),
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&src),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_image_rejects_zero_size_or_short_buffers() {
        assert!(BgraImage::new(1, 0, 2, vec![0; 8]).is_none());
        assert!(BgraImage::new(1, 2, 2, vec![0; 15]).is_none());
        let img = BgraImage::new(7, 2, 2, vec![0; 16]).expect("缓冲区充足时应创建成功");
        assert_eq!((img.id, img.width, img.height, img.byte_len()), (7, 2, 2, 16));
    }

    #[test]
    fn cover_uv_crops_wide_and_tall_sources_around_center() {
        let wide = ImageUv::cover(200.0, 100.0, 100.0, 100.0);
        assert!((wide.u0 - 0.25).abs() < 1e-6 && (wide.u1 - 0.75).abs() < 1e-6);
        assert_eq!((wide.v0, wide.v1), (0.0, 1.0));
        let tall = ImageUv::cover(100.0, 200.0, 100.0, 100.0);
        assert!((tall.v0 - 0.25).abs() < 1e-6 && (tall.v1 - 0.75).abs() < 1e-6);
        assert_eq!((tall.u0, tall.u1), (0.0, 1.0));
        assert_eq!(ImageUv::cover(0.0, 10.0, 10.0, 10.0), ImageUv::FULL);
    }
}
