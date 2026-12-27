//! BGRA 图像帧与位图缓存：供原生视频编辑页绘制预览帧与胶片条缩略图。
//!
//! 设计取舍：
//! - 应用层在多线程后台用 Media Foundation 抽帧，产出 BGRA 字节；这里用 `Arc<Vec<u8>>`
//!   包装成可廉价克隆的只读快照，经设置桥下发时不会每帧复制整幅画面。
//! - 每张图携带进程内唯一自增 id，原生窗口按 id 缓存 D2D 位图；预览帧每帧换新 id，
//!   缩略图在多次模型同步间复用同一 id，因此静态时不会重复上传纹理。
//! - 视频帧不透明，位图以 `D2D1_ALPHA_MODE_IGNORE` 创建，避免抽帧器未填满 alpha 通道时
//!   画面意外透明；缓存同时按条目数（96）与总像素字节（24 MiB）双重上限按 LRU 淘汰。
//!   预览窗口切换文件、隐藏窗口或离开视频编辑页时会主动清空缓存，避免历史大图长期占用内存。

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
/// D2D 位图缓存总字节预算；单张 1024×1024 BGRA 约 4 MiB，24 MiB 可保留当前预览与常用缩略图。
const DEFAULT_BYTE_BUDGET: usize = 24 * 1024 * 1024;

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
    entries: HashMap<u64, (ID2D1Bitmap, usize)>,
    order: VecDeque<u64>,
    bytes: usize,
    byte_budget: usize,
}

impl ImageCache {
    pub fn new() -> Self {
        Self {
            byte_budget: DEFAULT_BYTE_BUDGET,
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 当前缓存位图的像素字节总数（按宽×高×4 估算）。
    pub fn byte_len(&self) -> usize {
        self.bytes
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes = 0;
    }

    fn bitmap_for(&mut self, rt: &ID2D1RenderTarget, image: &BgraImage) -> Option<ID2D1Bitmap> {
        if let Some((b, _)) = self.entries.get(&image.id) {
            if let Some(pos) = self.order.iter().position(|id| *id == image.id) {
                self.order.remove(pos);
            }
            self.order.push_back(image.id);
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
        let bytes = image.width as usize * image.height as usize * 4;
        let budget = if self.byte_budget == 0 {
            DEFAULT_BYTE_BUDGET
        } else {
            self.byte_budget
        };
        if bytes <= budget {
            while !self.order.is_empty()
                && (self.order.len() >= CACHE_CAP || self.bytes.saturating_add(bytes) > budget)
            {
                if let Some(old) = self.order.pop_front() {
                    if let Some((_, old_bytes)) = self.entries.remove(&old) {
                        self.bytes = self.bytes.saturating_sub(old_bytes);
                    }
                }
            }
            self.order.push_back(image.id);
            self.bytes = self.bytes.saturating_add(bytes);
            self.entries.insert(image.id, (bmp.clone(), bytes));
        }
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
    use crate::color::Color;

    #[test]
    fn bgra_image_rejects_zero_size_or_short_buffers() {
        assert!(BgraImage::new(1, 0, 2, vec![0; 8]).is_none());
        assert!(BgraImage::new(1, 2, 2, vec![0; 15]).is_none());
        let img = BgraImage::new(7, 2, 2, vec![0; 16]).expect("缓冲区充足时应创建成功");
        assert_eq!((img.id, img.width, img.height, img.byte_len()), (7, 2, 2, 16));
    }

    #[test]
    fn image_cache_evicts_old_bitmaps_when_byte_budget_is_exceeded() {
        let gfx = crate::gfx::GfxDevice::new().expect("创建离屏图形设备");
        let mut cache = ImageCache::new();
        cache.byte_budget = 256 * 1024;
        let mut inserted = Vec::new();
        for id in 1..=8u64 {
            let data = vec![255u8; 32 * 32 * 4];
            inserted.push(BgraImage::new(id, 32, 32, data).expect("创建图像"));
        }
        gfx.render_offscreen(16.0, 16.0, 1.0, Color::TRANSPARENT, |canvas| {
            for img in &inserted {
                assert!(cache.bitmap_for(canvas.rt, img).is_some());
            }
        })
        .expect("离屏渲染");
        // 每张约 4 KiB，预算 256 KiB 可容纳全部 8 张；再加压缩小额预算验证淘汰。
        assert_eq!(cache.len(), 8);
        cache.byte_budget = 12 * 1024;
        let extra = BgraImage::new(9, 32, 32, vec![255u8; 32 * 32 * 4]).expect("创建图像");
        gfx.render_offscreen(16.0, 16.0, 1.0, Color::TRANSPARENT, |canvas| {
            assert!(cache.bitmap_for(canvas.rt, &extra).is_some());
        })
        .expect("离屏渲染");
        assert!(cache.byte_len() <= 12 * 1024);
        assert!(cache.len() <= 3);
        assert!(!cache.entries.contains_key(&1));
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.byte_len(), 0);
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
