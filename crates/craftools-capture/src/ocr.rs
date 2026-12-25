//! 区域 OCR：优先使用组件包内的 PP-OCRv6（ONNX Runtime）识别选中区域文字，
//! 组件包未安装或加载/推理失败时回退 Windows 内置 `Windows.Media.Ocr`（WinRT）。
//!
//! 为什么优先组件包：系统 OCR 质量取决于用户安装的 OCR 语言包，中文容易按字插空格、
//! 小字号与低对比度下漏字明显；PP-OCRv6 模型与 ONNX Runtime 由用户在设置页按需下载，
//! 组件包缺失时自动回退系统引擎，保证零安装环境仍可用。能力可用性通过
//! [`is_available`] 上报（组件包完整或系统 OCR 可用即视为可用）。
//! 系统 OCR 路径会把小于引擎最小尺寸（约 40px）的选区先做最近邻放大再识别，
//! 并按 `OcrLine` 逐行取出文本调用 [`tidy_ocr_text`] 去掉中文之间的分隔空格
//! （保留英文单词间空格与原有换行）；PP-OCRv6 结果同样经过 [`tidy_ocr_text`] 清理。

use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

use crate::bgra::ImageBuf;
use crate::ppocr;

/// 调用线程初始化 MTA WinRT 公寓；已初始化（S_FALSE / RPC_E_CHANGED_MODE）时忽略错误。
fn ensure_winrt() {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
}

/// OCR 能力是否可用：组件包 PP-OCRv6 完整安装，或系统 OCR 存在可用语言包。
pub fn is_available() -> bool {
    ppocr::packs_installed() || system_is_available()
}

/// 系统 OCR 引擎是否可用（存在至少一种用户配置语言对应的 OCR 语言包）。
pub(crate) fn system_is_available() -> bool {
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

/// WinRT OCR 默认最大边长（引擎实际值可通过 `OcrEngine::MaxImageDimension` 获取）。
const DEFAULT_MAX_OCR_DIM: u32 = 2600;

#[cfg(test)]
fn prepare(img: &ImageBuf) -> ImageBuf {
    prepare_with_limit(img, DEFAULT_MAX_OCR_DIM)
}

fn prepare_with_limit(img: &ImageBuf, max_dim: u32) -> ImageBuf {
    let min_dim = img.width.min(img.height).max(1);
    if min_dim < 40 {
        let factor = 40u32.div_ceil(min_dim).clamp(1, 8);
        nearest_resize(img, factor)
    } else if img.width > max_dim || img.height > max_dim {
        // 避免超大截图超出 WinRT OCR 的尺寸上限；按比例降采样到引擎可接受范围。
        let f = img.width.max(img.height).div_ceil(max_dim).max(1);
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

/// 系统 OCR 返回的 CJK 字符或全角标点：与这些字符相邻的空格属于 OCR 分词产生的分隔，应去掉。
fn is_cjk_like(c: char) -> bool {
    matches!(
        c as u32,
        0x2E80..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

/// 清理 OCR 文本中的分隔空格：去掉与中文/全角标点相邻的空格，保留英文单词之间的单个空格，
/// 并保留原有换行。该函数不依赖 WinRT，便于单元测试。
pub fn tidy_ocr_text(raw: &str) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    for line in raw.split(['\n', '\r']) {
        let mut out = String::new();
        let mut pending_space = false;
        for ch in line.chars() {
            if ch.is_whitespace() {
                if !out.is_empty() {
                    pending_space = true;
                }
                continue;
            }
            if pending_space {
                let prev = out.chars().last().unwrap_or(' ');
                // 至少一侧是中文或全角标点时，OCR 插入的空格只是字间分隔；两侧都不是则保留
                // （英文单词、数字、英文标点后的正常空格）。
                if !is_cjk_like(prev) && !is_cjk_like(ch) {
                    out.push(' ');
                }
            }
            pending_space = false;
            out.push(ch);
        }
        let trimmed = out.trim();
        if !trimmed.is_empty() {
            out_lines.push(trimmed.to_string());
        }
    }
    out_lines.join("\n")
}

/// 识别 BGRA 图像中的文字，同时返回本次实际使用的引擎名称（供结果窗口展示与验证）。
/// 优先走组件包 PP-OCRv6；不可用或失败时自动回退系统 OCR。
pub fn recognize_with_engine(img: &ImageBuf) -> Result<(String, &'static str)> {
    if img.width == 0
        || img.height == 0
        || img.data.len() != (img.width as usize) * (img.height as usize) * 4
    {
        return Err(anyhow!("待识别图像尺寸无效"));
    }
    let started = Instant::now();
    if let Some(engine) = ppocr::engine() {
        match engine.recognize(img) {
            Ok(text) => {
                craftools_core::log_info!(
                    "OCR 使用 {} 识别完成：{} 字符，耗时 {} ms",
                    ppocr::ENGINE_NAME,
                    text.chars().count(),
                    started.elapsed().as_millis()
                );
                return Ok((text, ppocr::ENGINE_NAME));
            }
            Err(e) => {
                craftools_core::log_warn!(
                    "{} 识别失败，回退系统 OCR: {e:#}",
                    ppocr::ENGINE_NAME
                );
            }
        }
    }
    let text = system_recognize(img)?;
    Ok((text, "系统 OCR"))
}

/// 使用 Windows 内置 `Windows.Media.Ocr` 识别 BGRA 图像中的文字。
pub(crate) fn system_recognize(img: &ImageBuf) -> Result<String> {
    if img.width == 0 || img.height == 0 || img.data.len() != (img.width as usize) * (img.height as usize) * 4 {
        return Err(anyhow!("待识别图像尺寸无效"));
    }
    ensure_winrt();
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| anyhow!("系统 OCR 引擎不可用（未安装 OCR 语言包）: {e}"))?;
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(DEFAULT_MAX_OCR_DIM).max(1000);
    let prepared = prepare_with_limit(img, max_dim);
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
    // 按 OcrLine 逐行读取，保留真实换行；每行再清理中文之间的空格。
    if let Ok(lines) = result.Lines() {
        let count = lines.Size().unwrap_or(0);
        let mut out = String::new();
        for i in 0..count {
            let Ok(line) = lines.GetAt(i) else { continue };
            let Ok(text) = line.Text() else { continue };
            let tidied = tidy_ocr_text(&text.to_string_lossy());
            if !tidied.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&tidied);
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    // 退化路径：部分系统实现拿不到 Lines 时仍使用整体文本并清理空格。
    let text = result.Text().context("读取 OCR 结果失败")?;
    Ok(tidy_ocr_text(&text.to_string_lossy()))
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
    fn tidy_ocr_text_removes_spaces_between_chinese_characters_but_keeps_english_words() {
        assert_eq!(tidy_ocr_text("今 天 天 气 真 好"), "今天天气真好");
        assert_eq!(tidy_ocr_text("Hello World 2026"), "Hello World 2026");
        assert_eq!(tidy_ocr_text("Hello 世 界 , Rust"), "Hello世界, Rust");
        assert_eq!(tidy_ocr_text(" 你 好 ， 世 界 ！  "), "你好，世界！");
        assert_eq!(tidy_ocr_text("你 好\n\n 世 界\r\nHello  World"), "你好\n世界\nHello World");
        assert_eq!(tidy_ocr_text("   \n  "), "");
    }

    #[test]
    fn recognizing_an_empty_image_is_rejected_without_calling_winrt() {
        let bad = ImageBuf { width: 0, height: 0, data: Vec::new() };
        assert!(recognize_with_engine(&bad).is_err());
    }

    #[test]
    fn empty_image_is_rejected_before_selecting_any_engine() {
        let bad = ImageBuf { width: 2, height: 2, data: vec![0; 3] };
        assert!(recognize_with_engine(&bad).is_err());
    }

    #[test]
    #[ignore = "需要本机已安装组件包 onnxruntime-cpu 与 ppocr-mobile，验证 OCR 优先选择 PP-OCRv6"]
    fn installed_packs_take_priority_over_system_ocr_for_screenshots() {
        let bytes = include_bytes!("../tests/data/ocr_sample.png");
        let rgba = image::load_from_memory(bytes).expect("读取样张").to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in rgba.pixels() {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        let img = ImageBuf { width: w, height: h, data: bgra };
        let (text, engine) = recognize_with_engine(&img).expect("OCR 识别失败");
        assert_eq!(engine, ppocr::ENGINE_NAME);
        assert!(text.contains("文字识别测试"), "识别结果: {text}");
        assert!(text.contains("Hello World 2026"), "识别结果: {text}");
    }

    #[test]
    #[ignore = "需要 Windows OCR 语言包，验证 PP-OCRv6 不可用时系统 OCR 回退路径仍可用"]
    fn system_ocr_fallback_still_recognizes_screenshot_text() {
        let bytes = include_bytes!("../tests/data/ocr_sample.png");
        let rgba = image::load_from_memory(bytes).expect("读取样张").to_rgba8();
        let (w, h) = rgba.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in rgba.pixels() {
            bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
        let img = ImageBuf { width: w, height: h, data: bgra };
        let text = system_recognize(&img).expect("系统 OCR 回退失败");
        assert!(
            text.contains("Hello") || text.contains("2026"),
            "系统 OCR 未识别到样张英文: {text}"
        );
    }
}
