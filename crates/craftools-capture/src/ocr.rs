//! 区域 OCR：调用 Windows 内置 `Windows.Media.Ocr`（WinRT）识别选中区域文字。
//!
//! 选择系统 OCR 而不是内置模型推理：无需新增第三方依赖与运行时包，离线可用，
//! 中英文识别质量取决于系统已安装的 OCR 语言包。能力可用性通过
//! [`is_available`] 上报，界面仅在系统 OCR 引擎真实可用时展示 OCR 入口。
//! 小于 OCR 引擎最小尺寸（约 40px）的选区会先做最近邻放大再识别。

use anyhow::{anyhow, Context, Result};
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

use crate::bgra::ImageBuf;

/// 调用线程初始化 MTA WinRT 公寓；已初始化（S_FALSE / RPC_E_CHANGED_MODE）时忽略错误。
fn ensure_winrt() {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
}

/// 系统 OCR 引擎是否可用（存在至少一种用户配置语言对应的 OCR 语言包）。
pub fn is_available() -> bool {
    ensure_winrt();
    OcrEngine::TryCreateFromUserProfileLanguages().is_ok()
}

/// 最近邻缩放 BGRA 图像（用于把过小的选区放大到 OCR 引擎可接受尺寸）。
fn nearest_resize(img: &ImageBuf, factor: u32) -> ImageBuf {
    let w = img.width * factor;
    let h = img.height * factor;
    let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        let sy = (y / factor).min(img.height - 1) as usize;
        for x in 0..w {
            let sx = (x / factor).min(img.width - 1) as usize;
            let src = (sy * img.width as usize + sx) * 4;
            let dst = (y as usize * w as usize + x as usize) * 4;
            data[dst..dst + 4].copy_from_slice(&img.data[src..src + 4]);
        }
    }
    ImageBuf { width: w, height: h, data }
}

fn prepare(img: &ImageBuf) -> ImageBuf {
    let min_dim = img.width.min(img.height).max(1);
    if min_dim < 40 {
        let factor = 40u32.div_ceil(min_dim).clamp(1, 8);
        nearest_resize(img, factor)
    } else if img.width > 4000 || img.height > 4000 {
        // 避免超大截图超出 WinRT OCR 的尺寸上限；按 2 倍降采样。
        let f = img.width.max(img.height).div_ceil(4000).max(1);
        let w = (img.width / f).max(1);
        let h = (img.height / f).max(1);
        let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let sx = (x * f).min(img.width - 1) as usize;
                let sy = (y * f).min(img.height - 1) as usize;
                let src = (sy * img.width as usize + sx) * 4;
                let dst = (y as usize * w as usize + x as usize) * 4;
                data[dst..dst + 4].copy_from_slice(&img.data[src..src + 4]);
            }
        }
        ImageBuf { width: w, height: h, data }
    } else {
        img.clone()
    }
}

/// 识别 BGRA 图像中的文字，返回按行拼接的文本（可能为空字符串）。
pub fn recognize(img: &ImageBuf) -> Result<String> {
    if img.width == 0 || img.height == 0 || img.data.len() != (img.width as usize) * (img.height as usize) * 4 {
        return Err(anyhow!("待识别图像尺寸无效"));
    }
    ensure_winrt();
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| anyhow!("系统 OCR 引擎不可用（未安装 OCR 语言包）: {e}"))?;
    let prepared = prepare(img);
    let writer = DataWriter::new().context("创建 WinRT 数据写入器失败")?;
    writer
        .WriteBytes(&prepared.data)
        .context("写入 OCR 像素数据失败")?;
    let buffer = writer.DetachBuffer().context("提取 OCR 像素缓冲区失败")?;
    let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        prepared.width as i32,
        prepared.height as i32,
        BitmapAlphaMode::Premultiplied,
    )
    .context("创建 OCR 位图失败")?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .context("启动 OCR 识别失败")?
        .get()
        .context("OCR 识别失败")?;
    let text = result.Text().context("读取 OCR 结果失败")?;
    Ok(text.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparing_tiny_images_upscales_them_for_the_ocr_engine() {
        let tiny = ImageBuf::new_filled(7, 5, [10, 20, 30, 255]);
        let prepared = prepare(&tiny);
        assert!(prepared.width >= 40 && prepared.height >= 40);
        assert_eq!(prepared.data.len(), (prepared.width * prepared.height * 4) as usize);
        let normal = ImageBuf::new_filled(120, 60, [10, 20, 30, 255]);
        let same = prepare(&normal);
        assert_eq!((same.width, same.height), (120, 60));
    }

    #[test]
    fn recognizing_an_empty_image_is_rejected_without_calling_winrt() {
        let bad = ImageBuf { width: 0, height: 0, data: Vec::new() };
        assert!(recognize(&bad).is_err());
    }
}
