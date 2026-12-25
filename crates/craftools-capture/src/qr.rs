//! 截图选区二维码识别：纯 Rust 解码（rqrr / quircs 派生），不依赖系统扫码硬件或网络。
//!
//! 选择 rqrr 而不是 WinRT 扫码 API：`Windows.Devices.PointOfService.BarcodeScanner` 依赖
//! 扫码设备，桌面截图无法使用；rqrr 为纯 Rust（MIT/Apache-2.0/ISC，约 38 KB 源码），
//! 直接接收 BGRA 像素灰度化后的亮度，无 C 编译与额外运行时依赖。
//! 识别时先按正常对比度探一次，失败再尝试反色（深底浅色二维码）与小区块 2 倍最近邻放大。

use anyhow::{anyhow, Result};

use crate::bgra::ImageBuf;

/// 在 BGRA 图像中查找并解码二维码；未找到（或内容为空）返回 `Ok(None)`。
pub fn decode(img: &ImageBuf) -> Result<Option<String>> {
    if img.width == 0
        || img.height == 0
        || img.data.len() != (img.width as usize) * (img.height as usize) * 4
    {
        return Err(anyhow!("待识别图像尺寸无效"));
    }
    let w = img.width as usize;
    let h = img.height as usize;
    let luma = |x: usize, y: usize| -> u8 {
        let i = (y * w + x) * 4;
        let b = img.data[i] as u32;
        let g = img.data[i + 1] as u32;
        let r = img.data[i + 2] as u32;
        ((29 * b + 150 * g + 77 * r + 128) >> 8) as u8
    };
    if let Some(text) = decode_luma(w, h, luma) {
        return Ok(Some(text));
    }
    // 深色背景上的浅色二维码：反色后再试。
    if let Some(text) = decode_luma(w, h, |x, y| 255 - luma(x, y)) {
        return Ok(Some(text));
    }
    // 很小的选区在截图中往往只有几十像素，放大一倍提高定位图案的检出率。
    if w.max(h) <= 480 {
        let scale = 2usize;
        let (uw, uh) = (w * scale, h * scale);
        if let Some(text) = decode_luma(uw, uh, |x, y| luma(x / scale, y / scale)) {
            return Ok(Some(text));
        }
    }
    Ok(None)
}

fn decode_luma<F: Fn(usize, usize) -> u8>(w: usize, h: usize, fill: F) -> Option<String> {
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, fill);
    for grid in prepared.detect_grids() {
        if let Ok((_meta, text)) = grid.decode() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试夹具：rqrr 仓库 tests/data/github.gif（内容为 https://github.com/WanzenBug/rqrr）。
    fn qr_fixture() -> ImageBuf {
        let bytes = include_bytes!("../tests/data/qr_github.gif");
        let rgba = image::load_from_memory(bytes).expect("decode fixture gif").to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
        for (src, dst) in rgba.as_raw().as_chunks::<4>().0.iter().zip(data.as_chunks_mut::<4>().0.iter_mut()) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        ImageBuf { width: w, height: h, data }
    }

    #[test]
    fn qr_fixture_is_decoded_to_its_url() {
        let img = qr_fixture();
        assert_eq!(
            decode(&img).unwrap().as_deref(),
            Some("https://github.com/WanzenBug/rqrr")
        );
    }

    #[test]
    fn inverted_qr_fixture_is_still_decoded() {
        let mut img = qr_fixture();
        for px in img.data.as_chunks_mut::<4>().0.iter_mut() {
            let (b, g, r) = (255 - px[0], 255 - px[1], 255 - px[2]);
            px[0] = b;
            px[1] = g;
            px[2] = r;
        }
        assert_eq!(
            decode(&img).unwrap().as_deref(),
            Some("https://github.com/WanzenBug/rqrr")
        );
    }

    #[test]
    fn plain_image_reports_no_qr_code() {
        let img = ImageBuf::new_filled(120, 120, [255, 255, 255, 255]);
        assert_eq!(decode(&img).unwrap(), None);
    }

    #[test]
    fn empty_image_is_rejected() {
        let bad = ImageBuf { width: 0, height: 0, data: Vec::new() };
        assert!(decode(&bad).is_err());
    }
}
