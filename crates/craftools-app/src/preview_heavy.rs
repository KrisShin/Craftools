//! 预览面板的重型加载器：在后台线程完成视频首帧、PDF 首页、Office 文档、
//! 音频标签/封面、压缩包目录与 Shell 缩略图加载。
//!
//! 设计取舍：
//! - Shell 缩略图走 `IShellItemImageFactory`，可复用本机 Office/WPS、图片/视频等已注册的
//!   缩略图处理器，无需自己实现各类专有格式解码；`SIIGBF_THUMBNAILONLY` 保证不会把
//!   普通文件图标误当作预览图。
//! - PDF 使用系统自带的 `Windows.Data.Pdf` 渲染首页：不引入 PDFium/MuPDF 等第三方
//!   依赖，中文排版与加密/权限处理跟随 Windows 自身能力。
//! - OOXML（docx/xlsx/pptx）与 zip 目录使用工作区已有的 `zip` 依赖直接读取条目文本，
//!   作为系统未生成缩略图时的离线兜底；只读取指定条目并限制大小，不落盘解压。

use std::ffi::c_void;
use std::io::{Read, Seek};
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use craftools_ui::BgraImage;
use windows::core::{HSTRING, PCWSTR};
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDIBits, GetObjectW, HGDIOBJ,
};
use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY,
};

use crate::preview::{
    is_video_ext, PreviewPayload, MAX_TEX_DIM, MAX_TEXT_BYTES,
};
use crate::util;

struct ComGuard(bool);

impl ComGuard {
    fn new(kind: COINIT) -> Self {
        let ok = unsafe { CoInitializeEx(None, kind) }.is_ok();
        Self(ok)
    }

    fn sta() -> Self {
        Self::new(COINIT_APARTMENTTHREADED)
    }

    fn mta() -> Self {
        Self::new(COINIT_MULTITHREADED)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// 后台线程入口：根据扩展名选择对应加载器，失败时给出可展示的降级信息。
pub(crate) fn load_heavy(
    path: &Path,
    ext: &str,
    size: u64,
    mtime: &str,
    base_info: &str,
) -> PreviewPayload {
    let result = if is_video_ext(ext) {
        load_video_preview(path, size, mtime)
    } else if ext == "pdf" {
        load_pdf_preview(path, size, mtime)
    } else if is_office_ext(ext) {
        load_office_preview(path, ext, size, mtime)
    } else if is_audio_ext(ext) {
        load_audio_preview(path, ext, size, mtime)
    } else if is_zip_ext(ext) {
        load_zip_preview(path, size, mtime)
    } else {
        load_shell_or_info(path, base_info.to_string())
    };
    result.unwrap_or_else(|e| {
        PreviewPayload::Info {
            info: format!("{base_info}\n预览加载失败: {e:#}"),
        }
    })
}

fn is_office_ext(ext: &str) -> bool {
    matches!(
        ext,
        "docx"
            | "docm"
            | "dotx"
            | "dotm"
            | "xlsx"
            | "xlsm"
            | "xltx"
            | "xltm"
            | "pptx"
            | "pptm"
            | "potx"
            | "potm"
            | "ppsx"
            | "ppsm"
            | "odt"
            | "ods"
            | "odp"
    )
}

fn is_audio_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wma"
    )
}

fn is_zip_ext(ext: &str) -> bool {
    matches!(ext, "zip" | "jar" | "apk")
}

fn compose_info(kind: &str, parts: &[String], size: u64, mtime: &str) -> String {
    let mut out = String::from(kind);
    for part in parts.iter().filter(|p| !p.is_empty()) {
        out.push_str(" · ");
        out.push_str(part);
    }
    out.push_str(" · ");
    out.push_str(&util::format_size(size));
    if !mtime.is_empty() {
        out.push_str("\n修改时间: ");
        out.push_str(mtime);
    }
    out
}

fn format_duration(secs: f32) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return String::new();
    }
    if secs >= 60.0 {
        let total = secs.round() as u32;
        format!("{}:{:02}", total / 60, total % 60)
    } else {
        format!("{secs:.1} 秒")
    }
}

fn fit_dimensions(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w <= max_dim && h <= max_dim {
        return (w.max(1), h.max(1));
    }
    let scale = max_dim as f32 / w.max(h) as f32;
    (
        ((w as f32 * scale).round() as u32).max(1),
        ((h as f32 * scale).round() as u32).max(1),
    )
}

fn next_image_id() -> u64 {
    crate::preview::next_preview_image_id()
}

/// 把自上而下 BGRA 帧缩放到纹理允许的最大边长并包装为共享图像快照。
fn bgra_to_preview_image(w: u32, h: u32, bgra: &[u8]) -> Option<BgraImage> {
    let need = w as usize * h as usize * 4;
    if w == 0 || h == 0 || bgra.len() < need {
        return None;
    }
    let (tw, th) = fit_dimensions(w, h, MAX_TEX_DIM);
    let mut out = Vec::with_capacity(tw as usize * th as usize * 4);
    for y in 0..th {
        let sy = (y as u64 * h as u64 / th as u64) as usize;
        for x in 0..tw {
            let sx = (x as u64 * w as u64 / tw as u64) as usize;
            let i = (sy * w as usize + sx) * 4;
            last_channel_push(&mut out, &bgra[i..i + 4]);
        }
    }
    BgraImage::new(next_image_id(), tw, th, out)
}

fn last_channel_push(out: &mut Vec<u8>, px: &[u8]) {
    out.extend_from_slice(&[px[0], px[1], px[2], 255]);
}

fn image_to_preview_image(img: image::DynamicImage) -> Option<BgraImage> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let rgba = if w > MAX_TEX_DIM || h > MAX_TEX_DIM {
        let (tw, th) = fit_dimensions(w, h, MAX_TEX_DIM);
        img.thumbnail(tw, th).to_rgba8()
    } else {
        img.to_rgba8()
    };
    let (w, h) = rgba.dimensions();
    let mut bgra = Vec::with_capacity(rgba.as_raw().len());
    for px in rgba.as_raw().as_chunks::<4>().0 {
        let a = px[3];
        if a == 255 {
            bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
        } else {
            // 透明像素按不透明黑底混合，避免 IGNORE alpha 位图露出未预乘的脏像素。
            let blend = |c: u8| ((c as u16 * a as u16 + 255 * (255 - a as u16) + 127) / 255) as u8;
            bgra.extend_from_slice(&[blend(px[2]), blend(px[1]), blend(px[0]), 255]);
        }
    }
    BgraImage::new(next_image_id(), w, h, bgra)
}

/// 通过 Shell 缩略图处理器获取文件缩略图（支持 Office/PDF/音视频/图片等已注册格式）。
fn shell_thumbnail(path: &Path, size: i32) -> Option<BgraImage> {
    let _com = ComGuard::sta();
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    // Shell 解析名要求 Windows 反斜杠路径，搜索结果经统一路径格式化后一般已满足，
    // 这里再兜底替换一次，避免正斜杠输入导致 SHCreateItemFromParsingName 返回参数错误。
    let path_str = abs.to_string_lossy().replace('/', "\\");
    let wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let image = hbitmap_to_preview_image(hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        image
    }
}

unsafe fn hbitmap_to_preview_image(hbmp: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<BgraImage> {
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbmp.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut c_void),
    );
    if got == 0 {
        return None;
    }
    let bw = bm.bmWidth;
    let bh = bm.bmHeight.abs();
    if bw <= 0 || bh <= 0 {
        return None;
    }
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bw,
            biHeight: -bh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let dc = CreateCompatibleDC(None);
    if dc.0.is_null() {
        return None;
    }
    let mut buf = vec![0u8; bw as usize * bh as usize * 4];
    let lines = GetDIBits(
        dc,
        hbmp,
        0,
        bh as u32,
        Some(buf.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);
    if lines == 0 {
        return None;
    }
    let has_alpha = (0..buf.len()).step_by(4).any(|i| buf[i + 3] != 0);
    if has_alpha {
        // GDI 32bpp 位图的 alpha 通常不可靠；只有整张图存在非零 alpha 才保留，否则视为不透明。
        for px in buf.as_chunks_mut::<4>().0.iter_mut() {
            if px[3] == 0 {
                px[3] = 255;
            }
        }
    } else {
        for px in buf.as_chunks_mut::<4>().0.iter_mut() {
            px[3] = 255;
        }
    }
    // GDI 位图本身即 BGRA，alpha 已被强制为不透明；直接包装为预览图像快照。
    let (tw, th) = fit_dimensions(bw as u32, bh as u32, MAX_TEX_DIM);
    if tw == bw as u32 && th == bh as u32 {
        Some(BgraImage::new(next_image_id(), tw, th, buf)?)
    } else {
        bgra_to_preview_image(bw as u32, bh as u32, &buf)
    }
}

fn load_shell_or_info(path: &Path, info: String) -> Result<PreviewPayload> {
    Ok(match shell_thumbnail(path, 512) {
        Some(image) => PreviewPayload::Image {
            image: Some(image),
            info,
            error: None,
        },
        None => PreviewPayload::Info { info },
    })
}

fn load_video_preview(path: &Path, size: u64, mtime: &str) -> Result<PreviewPayload> {
    let media = craftools_record::probe(path).ok();
    let mut parts = Vec::new();
    if let Some(m) = &media {
        if m.width > 0 && m.height > 0 {
            parts.push(format!("{}×{}", m.width, m.height));
        }
        let dur = format_duration(m.duration_secs);
        if !dur.is_empty() {
            parts.push(dur);
        }
        if m.fps > 0.0 {
            parts.push(format!("{:.0} FPS", m.fps));
        }
        if m.has_audio {
            parts.push("含音轨".to_string());
        }
    }
    let info = compose_info("视频", &parts, size, mtime);
    let t = media
        .as_ref()
        .map(|m| (m.duration_secs * 0.1).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let frame_error = match craftools_record::extract_frame(path, t) {
        Ok((w, h, bgra)) => {
            if let Some(image) = bgra_to_preview_image(w, h, &bgra) {
                return Ok(PreviewPayload::Image {
                    image: Some(image),
                    info,
                    error: None,
                });
            }
            Some("视频帧为空".to_string())
        }
        Err(e) => Some(format!("{e:#}")),
    };
    if let Some(image) = shell_thumbnail(path, 512) {
        return Ok(PreviewPayload::Image {
            image: Some(image),
            info,
            error: None,
        });
    }
    Ok(PreviewPayload::Info {
        info: match frame_error {
            Some(e) => format!("{info}\n无法生成视频预览: {e}"),
            None => info,
        },
    })
}

fn load_pdf_preview(path: &Path, size: u64, mtime: &str) -> Result<PreviewPayload> {
    match render_pdf_first_page(path) {
        Ok((pages, image)) => Ok(PreviewPayload::Image {
            image: Some(image),
            info: compose_info("PDF 文档", &[format!("{pages} 页")], size, mtime),
            error: None,
        }),
        Err(e) => {
            if let Some(image) = shell_thumbnail(path, 512) {
                return Ok(PreviewPayload::Image {
                    image: Some(image),
                    info: compose_info("PDF 文档", &[], size, mtime),
                    error: None,
                });
            }
            Ok(PreviewPayload::Info {
                info: format!(
                    "{}\n无法生成页面预览: {e:#}",
                    compose_info("PDF 文档", &[], size, mtime)
                ),
            })
        }
    }
}

fn render_pdf_first_page(path: &Path) -> Result<(u32, BgraImage)> {
    let _com = ComGuard::mta();
    let hpath = HSTRING::from(path.to_string_lossy().as_ref());
    let file = StorageFile::GetFileFromPathAsync(&hpath)
        .map_err(|e| anyhow!("打开 PDF 文件失败: {e}"))?
        .get()
        .map_err(|e| anyhow!("等待 PDF 文件打开失败: {e}"))?;
    let doc = PdfDocument::LoadFromFileAsync(&file)
        .map_err(|e| anyhow!("加载 PDF 失败: {e}"))?
        .get()
        .map_err(|e| anyhow!("解析 PDF 失败: {e}"))?;
    let pages = doc.PageCount().context("读取 PDF 页数失败")?;
    if pages == 0 {
        bail!("PDF 没有可渲染页面");
    }
    let page = doc.GetPage(0).context("读取 PDF 第 1 页失败")?;
    let stream = InMemoryRandomAccessStream::new().context("创建 PDF 渲染流失败")?;
    let opts = PdfPageRenderOptions::new().context("创建 PDF 渲染选项失败")?;
    let _ = opts.SetDestinationWidth(1200);
    page.RenderWithOptionsToStreamAsync(&stream, &opts)
        .context("启动 PDF 页面渲染失败")?
        .get()
        .context("渲染 PDF 页面失败")?;
    let len = stream.Size().context("读取 PDF 渲染结果大小失败")?;
    if len == 0 || len > 32 * 1024 * 1024 {
        bail!("PDF 页面渲染结果大小异常: {len} 字节");
    }
    let input = stream.GetInputStreamAt(0).context("读取 PDF 渲染流失败")?;
    let reader = DataReader::CreateDataReader(&input).context("创建 PDF 数据读取器失败")?;
    reader
        .LoadAsync(len as u32)
        .context("加载 PDF 渲染数据失败")?
        .get()
        .context("等待 PDF 渲染数据失败")?;
    let mut bytes = vec![0u8; len as usize];
    reader.ReadBytes(&mut bytes).context("读取 PDF 渲染数据失败")?;
    let img = image::load_from_memory(&bytes).context("解码 PDF 页面 PNG 失败")?;
    let color = image_to_preview_image(img).ok_or_else(|| anyhow!("PDF 页面为空"))?;
    Ok((pages, color))
}

fn load_office_preview(
    path: &Path,
    ext: &str,
    size: u64,
    mtime: &str,
) -> Result<PreviewPayload> {
    let kind = match ext {
        "docx" | "docm" | "dotx" | "dotm" => "Word 文档",
        "xlsx" | "xlsm" | "xltx" | "xltm" => "Excel 表格",
        "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" => "PowerPoint 演示文稿",
        _ => "OpenDocument 文档",
    };
    let info = compose_info(kind, &[], size, mtime);
    // 优先使用系统缩略图（例如 PPTX 自带首页缩略图、Office 保存过预览的文档），
    // 视觉上最接近原软件；未生成缩略图时再提取正文文本兜底。
    if let Some(image) = shell_thumbnail(path, 512) {
        return Ok(PreviewPayload::Image {
            image: Some(image),
            info,
            error: None,
        });
    }
    let extracted = match ext {
        "docx" | "docm" | "dotx" | "dotm" => extract_ooxml_from_path(path, OfficeKind::Word),
        "xlsx" | "xlsm" | "xltx" | "xltm" => extract_ooxml_from_path(path, OfficeKind::Excel),
        "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" => {
            extract_ooxml_from_path(path, OfficeKind::PowerPoint)
        }
        _ => extract_odf_from_path(path),
    };
    match extracted {
        Ok(content) if !content.trim().is_empty() => {
            let (content, truncated, omitted) = truncate_preview_text(content);
            Ok(PreviewPayload::Text {
                content,
                truncated,
                omitted,
                info,
                error: None,
            })
        }
        Ok(_) => Ok(PreviewPayload::Info {
            info: format!("{info}\n未从文档中提取到可显示的文本"),
        }),
        Err(e) => Ok(PreviewPayload::Info {
            info: format!("{info}\n无法解析文档预览: {e:#}"),
        }),
    }
}

fn load_zip_preview(path: &Path, size: u64, mtime: &str) -> Result<PreviewPayload> {
    let file = std::fs::File::open(path).context("打开压缩包失败")?;
    let mut archive = zip::ZipArchive::new(file).context("读取 ZIP 目录失败")?;
    let total = archive.len();
    let mut lines = Vec::new();
    for i in 0..total {
        if lines.len() >= 120 {
            break;
        }
        if let Ok(entry) = archive.by_index(i) {
            let name = entry.name();
            let slash = if entry.is_dir() && !name.ends_with('/') { "/" } else { "" };
            lines.push(format!(
                "{}{}    {}",
                name,
                slash,
                util::format_size(entry.size())
            ));
        }
    }
    if total > lines.len() {
        lines.push(format!("… 其余 {} 个条目未显示", total - lines.len()));
    }
    if lines.is_empty() {
        lines.push("（空压缩包）".to_string());
    }
    let info = compose_info("ZIP 压缩包", &[format!("{total} 个条目")], size, mtime);
    Ok(PreviewPayload::Text {
        content: lines.join("\n"),
        truncated: false,
        omitted: 0,
        info,
        error: None,
    })
}

fn truncate_preview_text(mut content: String) -> (String, bool, u64) {
    let max = MAX_TEXT_BYTES as usize;
    if content.len() <= max {
        return (content, false, 0);
    }
    let mut cut = max;
    while cut > 0 && !content.is_char_boundary(cut) {
        cut -= 1;
    }
    let omitted = (content.len() - cut) as u64;
    content.truncate(cut);
    (content, true, omitted)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OfficeKind {
    Word,
    Excel,
    PowerPoint,
}

fn extract_ooxml_from_path(path: &Path, kind: OfficeKind) -> Result<String> {
    let file = std::fs::File::open(path).context("打开文档失败")?;
    let mut archive = zip::ZipArchive::new(file).context("文档不是有效的 OOXML 压缩包")?;
    extract_ooxml_text(&mut archive, kind)
}

fn extract_ooxml_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    kind: OfficeKind,
) -> Result<String> {
    match kind {
        OfficeKind::Word => extract_docx(archive),
        OfficeKind::Excel => extract_xlsx(archive),
        OfficeKind::PowerPoint => extract_pptx(archive),
    }
}

fn extract_odf_from_path(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).context("打开文档失败")?;
    let mut archive = zip::ZipArchive::new(file).context("文档不是有效的 OpenDocument 压缩包")?;
    let xml = read_zip_entry(&mut archive, "content.xml", 8 * 1024 * 1024)
        .context("文档缺少 content.xml")?;
    Ok(xml_visible_text(&xml))
}

fn read_zip_entry<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Option<String> {
    let entry = archive.by_name(name).ok()?;
    let mut buf = Vec::new();
    entry.take(limit).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn extract_elements_detail<'a>(xml: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let mut out = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let bytes = xml.as_bytes();
    let mut pos = 0usize;
    while pos < xml.len() {
        let Some(rel) = xml[pos..].find(open.as_str()) else {
            break;
        };
        let tag_start = pos + rel;
        let after = tag_start + open.len();
        if after >= bytes.len() {
            break;
        }
        let boundary = bytes[after];
        if !(boundary == b'>' || boundary == b'/' || boundary.is_ascii_whitespace()) {
            pos = after;
            continue;
        }
        let Some(gt_rel) = xml[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        if bytes[gt - 1] == b'/' {
            pos = gt + 1;
            continue;
        }
        let attrs = &xml[after..gt];
        let inner_start = gt + 1;
        let Some(end_rel) = xml[inner_start..].find(close.as_str()) else {
            break;
        };
        let end = inner_start + end_rel;
        out.push((attrs, &xml[inner_start..end]));
        pos = end + close.len();
    }
    out
}

fn extract_elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    extract_elements_detail(xml, tag)
        .into_iter()
        .map(|(_, inner)| inner)
        .collect()
}

fn extract_open_tags<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let open = format!("<{tag}");
    let bytes = xml.as_bytes();
    let mut pos = 0usize;
    while pos < xml.len() {
        let Some(rel) = xml[pos..].find(open.as_str()) else {
            break;
        };
        let after = pos + rel + open.len();
        if after >= bytes.len() {
            break;
        }
        let boundary = bytes[after];
        if !(boundary == b'>' || boundary == b'/' || boundary.is_ascii_whitespace()) {
            pos = after;
            continue;
        }
        let Some(gt_rel) = xml[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        out.push(&xml[after..gt]);
        pos = gt + 1;
    }
    out
}

fn extract_tag_texts(xml: &str, tag: &str) -> Vec<String> {
    extract_elements(xml, tag)
        .into_iter()
        .map(xml_unescape)
        .collect()
}

fn attr_value<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let pat = format!("{name}=\"");
    let idx = attrs.find(&pat)? + pat.len();
    let rest = &attrs[idx..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn xml_unescape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded: Option<char> = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(c) = decoded {
                out.push(c);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn xml_visible_text(xml: &str) -> String {
    let mut out = String::new();
    let bytes = xml.as_bytes();
    let mut pos = 0usize;
    while pos < xml.len() {
        if bytes[pos] == b'<' {
            let Some(end_rel) = xml[pos..].find('>') else {
                break;
            };
            let tag_end = pos + end_rel;
            let tag = &xml[pos + 1..tag_end];
            let is_close = tag.starts_with('/');
            let name = tag
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            if is_close && matches!(name, "text:p" | "text:h" | "text:list-item") {
                out.push('\n');
            } else if name == "text:tab" {
                out.push('\t');
            } else if name == "text:s" {
                out.push(' ');
            } else if name == "text:line-break" {
                out.push('\n');
            }
            pos = tag_end + 1;
        } else {
            let Some(next_rel) = xml[pos..].find('<') else {
                out.push_str(&xml_unescape(&xml[pos..]));
                break;
            };
            out.push_str(&xml_unescape(&xml[pos..pos + next_rel]));
            pos += next_rel;
        }
    }
    let mut cleaned = String::with_capacity(out.len());
    for line in out.lines() {
        let line = line.trim();
        if !line.is_empty() {
            cleaned.push_str(line);
            cleaned.push('\n');
        }
    }
    cleaned.trim_end().to_string()
}

fn word_paragraph_text(para: &str) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while let Some(rel) = para[pos..].find('<') {
        let start = pos + rel;
        let Some(gt_rel) = para[start..].find('>') else {
            break;
        };
        let gt = start + gt_rel;
        let tag = &para[start + 1..gt];
        let self_closing = tag.ends_with('/');
        let name = tag
            .trim_start_matches('/')
            .trim_end_matches('/')
            .split(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("");
        if name == "w:t" && !tag.starts_with('/') && !self_closing {
            let inner_start = gt + 1;
            if let Some(end_rel) = para[inner_start..].find("</w:t>") {
                out.push_str(&xml_unescape(&para[inner_start..inner_start + end_rel]));
                pos = inner_start + end_rel + "</w:t>".len();
                continue;
            }
        } else if self_closing && name == "w:tab" {
            out.push('\t');
        } else if self_closing && (name == "w:br" || name == "w:cr") {
            out.push('\n');
        }
        pos = gt + 1;
    }
    out
}

fn extract_docx<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Result<String> {
    let xml = read_zip_entry(archive, "word/document.xml", 8 * 1024 * 1024)
        .context("缺少 word/document.xml")?;
    let mut out = String::new();
    for para in extract_elements(&xml, "w:p") {
        let text = word_paragraph_text(para);
        let text = text.trim_end();
        if !text.is_empty() {
            out.push_str(text);
            out.push('\n');
        }
        if out.len() > 256 * 1024 {
            break;
        }
    }
    Ok(out.trim_end().to_string())
}

fn slide_number(name: &str) -> Option<u32> {
    name.strip_prefix("ppt/slides/slide")?
        .strip_suffix(".xml")?
        .parse()
        .ok()
}

fn file_tail_number(name: &str) -> u32 {
    let stem = name.rsplit('/').next().unwrap_or(name);
    let digits: String = stem
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse().unwrap_or(u32::MAX)
}

fn extract_pptx<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Result<String> {
    let mut slides: Vec<(u32, String)> = archive
        .file_names()
        .filter_map(|name| slide_number(name).map(|n| (n, name.to_string())))
        .collect();
    slides.sort_by_key(|(n, _)| *n);
    let mut out = String::new();
    for (num, name) in slides {
        let Some(xml) = read_zip_entry(archive, &name, 8 * 1024 * 1024) else {
            continue;
        };
        let lines: Vec<String> = extract_tag_texts(&xml, "a:t")
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        out.push_str(&format!("【幻灯片 {num}】\n"));
        if lines.is_empty() {
            out.push_str("（本页无文本）\n\n");
        } else {
            for line in lines {
                out.push_str(&line);
                out.push('\n');
            }
            out.push('\n');
        }
        if out.len() > 256 * 1024 {
            break;
        }
    }
    Ok(out.trim_end().to_string())
}

fn extract_xlsx<R: Read + Seek>(archive: &mut zip::ZipArchive<R>) -> Result<String> {
    let shared: Vec<String> = match read_zip_entry(archive, "xl/sharedStrings.xml", 16 * 1024 * 1024) {
        Some(xml) => extract_elements(&xml, "si")
            .into_iter()
            .map(|si| extract_tag_texts(si, "t").concat())
            .collect(),
        None => Vec::new(),
    };
    let sheet_names: Vec<String> = read_zip_entry(archive, "xl/workbook.xml", 2 * 1024 * 1024)
        .map(|xml| {
            extract_open_tags(&xml, "sheet")
                .into_iter()
                .filter_map(|attrs| attr_value(attrs, "name").map(xml_unescape))
                .collect()
        })
        .unwrap_or_default();
    let mut sheet_files: Vec<String> = archive
        .file_names()
        .filter(|name| name.starts_with("xl/worksheets/") && name.ends_with(".xml"))
        .map(String::from)
        .collect();
    sheet_files.sort_by_key(|name| file_tail_number(name));
    let mut out = String::new();
    for (index, name) in sheet_files.iter().enumerate() {
        if index >= 20 {
            break;
        }
        let Some(xml) = read_zip_entry(archive, name, 16 * 1024 * 1024) else {
            continue;
        };
        let title = sheet_names
            .get(index)
            .cloned()
            .unwrap_or_else(|| format!("工作表 {}", index + 1));
        out.push_str(&format!("【{title}】\n"));
        let mut rows_shown = 0usize;
        for (_, row_inner) in extract_elements_detail(&xml, "row").into_iter().take(120) {
            let mut values = Vec::new();
            for (attrs, cell_inner) in extract_elements_detail(row_inner, "c") {
                let cell_type = attr_value(attrs, "t").unwrap_or("");
                let value = match cell_type {
                    "s" => extract_tag_texts(cell_inner, "v")
                        .concat()
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|idx| shared.get(idx).cloned())
                        .unwrap_or_default(),
                    "inlineStr" => extract_tag_texts(cell_inner, "t").concat(),
                    "b" => {
                        let raw = extract_tag_texts(cell_inner, "v").concat();
                        match raw.trim() {
                            "1" => "TRUE".to_string(),
                            "0" => "FALSE".to_string(),
                            _ => raw,
                        }
                    }
                    _ => extract_tag_texts(cell_inner, "v").concat(),
                };
                values.push(value);
            }
            while values.last().is_some_and(|v| v.is_empty()) {
                values.pop();
            }
            if values.iter().any(|v| !v.is_empty()) {
                out.push_str(&values.join("\t"));
                out.push('\n');
                rows_shown += 1;
            }
            if rows_shown >= 80 || out.len() > 256 * 1024 {
                break;
            }
        }
        out.push('\n');
        if out.len() > 256 * 1024 {
            break;
        }
    }
    Ok(out.trim_end().to_string())
}

#[derive(Default)]
struct AudioTags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    cover: Option<BgraImage>,
}

fn syncsafe(bytes: &[u8]) -> usize {
    let mut value = 0usize;
    for &b in bytes.iter().take(4) {
        value = (value << 7) | (b as usize & 0x7f);
    }
    value
}

fn decode_utf16_bytes(bytes: &[u8], default_be: bool) -> String {
    let mut be = default_be;
    let mut start = 0usize;
    if bytes.len() >= 2 {
        if bytes[0] == 0xFF && bytes[1] == 0xFE {
            be = false;
            start = 2;
        } else if bytes[0] == 0xFE && bytes[1] == 0xFF {
            be = true;
            start = 2;
        }
    }
    let mut units = Vec::new();
    let mut i = start;
    while i + 1 < bytes.len() {
        let u = if be {
            u16::from_be_bytes([bytes[i], bytes[i + 1]])
        } else {
            u16::from_le_bytes([bytes[i], bytes[i + 1]])
        };
        if u == 0 {
            break;
        }
        units.push(u);
        i += 2;
    }
    String::from_utf16_lossy(&units).trim().to_string()
}

fn decode_id3_text(data: &[u8]) -> Option<String> {
    let (&encoding, rest) = data.split_first()?;
    let text = match encoding {
        0 => rest
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as char)
            .collect::<String>(),
        1 => decode_utf16_bytes(rest, false),
        2 => decode_utf16_bytes(rest, true),
        3 => {
            let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            String::from_utf8_lossy(&rest[..end]).into_owned()
        }
        _ => return None,
    };
    let text = text.trim_matches('\0').trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn parse_apic(frame: &[u8]) -> Option<BgraImage> {
    let (&encoding, rest) = frame.split_first()?;
    let mime_end = rest.iter().position(|&b| b == 0)?;
    let after_mime = &rest[mime_end + 1..];
    if after_mime.len() < 2 {
        return None;
    }
    // 跳过 1 字节图片类型，再按编码跳过描述字符串。
    let desc = &after_mime[1..];
    let offset = if encoding == 1 || encoding == 2 {
        let mut i = 0usize;
        while i + 1 < desc.len() {
            if desc[i] == 0 && desc[i + 1] == 0 {
                i += 2;
                break;
            }
            i += 2;
        }
        i
    } else {
        desc.iter().position(|&b| b == 0)? + 1
    };
    if offset >= desc.len() {
        return None;
    }
    let img = image::load_from_memory(&desc[offset..]).ok()?;
    image_to_preview_image(img)
}

fn parse_id3v2(path: &Path) -> Option<AudioTags> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 10];
    file.read_exact(&mut header).ok()?;
    if &header[..3] != b"ID3" {
        return None;
    }
    let major = header[3];
    if !(3..=4).contains(&major) {
        return None;
    }
    let tag_size = syncsafe(&header[6..10]);
    if tag_size == 0 {
        return None;
    }
    let read_len = tag_size.min(8 * 1024 * 1024);
    let mut body = vec![0u8; read_len];
    file.read_exact(&mut body).ok()?;
    let mut tags = AudioTags::default();
    let mut pos = 0usize;
    while pos + 10 <= body.len() {
        let id = &body[pos..pos + 4];
        if id[0] == 0 {
            break;
        }
        let size = if major == 4 {
            syncsafe(&body[pos + 4..pos + 8])
        } else {
            u32::from_be_bytes([body[pos + 4], body[pos + 5], body[pos + 6], body[pos + 7]])
                as usize
        };
        if size == 0 || pos + 10 + size > body.len() {
            break;
        }
        let frame = &body[pos + 10..pos + 10 + size];
        match id {
            b"TIT2" => tags.title = decode_id3_text(frame),
            b"TPE1" => tags.artist = decode_id3_text(frame),
            b"TALB" => tags.album = decode_id3_text(frame),
            b"APIC" if tags.cover.is_none() => tags.cover = parse_apic(frame),
            _ => {}
        }
        pos += 10 + size;
    }
    Some(tags)
}

fn load_audio_preview(
    path: &Path,
    ext: &str,
    size: u64,
    mtime: &str,
) -> Result<PreviewPayload> {
    let tags = if matches!(ext, "mp3" | "wav") {
        parse_id3v2(path)
    } else {
        None
    };
    let mut info = compose_info("音频", &[ext.to_ascii_uppercase()], size, mtime);
    if let Some(t) = &tags {
        if let Some(title) = &t.title {
            info.push_str(&format!("\n标题: {title}"));
        }
        if let Some(artist) = &t.artist {
            info.push_str(&format!("\n艺术家: {artist}"));
        }
        if let Some(album) = &t.album {
            info.push_str(&format!("\n专辑: {album}"));
        }
    }
    let image = tags
        .as_ref()
        .and_then(|t| t.cover.clone())
        .or_else(|| shell_thumbnail(path, 512));
    Ok(match image {
        Some(image) => PreviewPayload::Image {
            image: Some(image),
            info,
            error: None,
        },
        None => PreviewPayload::Info { info },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn zip_archive(files: &[(&str, &str)]) -> zip::ZipArchive<Cursor<Vec<u8>>> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, content) in files {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(content.as_bytes()).unwrap();
            }
            let _ = writer.finish().unwrap();
        }
        zip::ZipArchive::new(cursor).unwrap()
    }

    #[test]
    fn oversized_preview_textures_are_capped_at_1024_pixels() {
        assert_eq!(MAX_TEX_DIM, 1024);
        assert_eq!(fit_dimensions(4096, 2048, MAX_TEX_DIM), (1024, 512));
        assert_eq!(fit_dimensions(800, 600, MAX_TEX_DIM), (800, 600));
    }

    #[test]
    fn docx_paragraphs_and_xml_entities_are_extracted_as_readable_text() {
        let mut archive = zip_archive(&[(
            "word/document.xml",
            r#"<w:document><w:body>
                <w:p><w:r><w:t>第一段</w:t></w:r><w:r><w:t xml:space="preserve"> A &amp; B</w:t></w:r></w:p>
                <w:p><w:r><w:tab/></w:r><w:r><w:t>缩进 &lt;内容&gt;</w:t></w:r></w:p>
                <w:p><w:pPr><w:tabs/></w:pPr><w:r><w:t>忽略属性标签</w:t></w:r></w:p>
            </w:body></w:document>"#,
        )]);
        let text = extract_ooxml_text(&mut archive, OfficeKind::Word).expect("docx");
        assert_eq!(
            text,
            "第一段 A & B\n\t缩进 <内容>\n忽略属性标签",
            "unexpected docx text: {text:?}"
        );
    }

    #[test]
    fn xlsx_sheet_name_shared_strings_and_boolean_cells_are_rendered_as_rows() {
        let mut archive = zip_archive(&[
            (
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="成绩 &amp; 统计" sheetId="1"/></sheets></workbook>"#,
            ),
            (
                "xl/sharedStrings.xml",
                r#"<sst><si><t>姓名</t></si><si><t>A &amp; B</t></si></sst>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet><sheetData>
                    <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="inlineStr"><is><t>备注</t></is></c></row>
                    <row r="2"><c r="A2"><v>42</v></c><c r="B2" t="b"><v>1</v></c></row>
                </sheetData></worksheet>"#,
            ),
        ]);
        let text = extract_ooxml_text(&mut archive, OfficeKind::Excel).expect("xlsx");
        assert!(text.contains("【成绩 & 统计】"), "missing sheet name: {text:?}");
        assert!(text.contains("姓名\tA & B\t备注"), "missing row 1: {text:?}");
        assert!(text.contains("42\tTRUE"), "missing row 2: {text:?}");
    }

    #[test]
    fn pptx_slides_are_extracted_in_numeric_order() {
        let mut archive = zip_archive(&[
            (
                "ppt/slides/slide2.xml",
                r#"<p:sld><a:t>第二页</a:t></p:sld>"#,
            ),
            (
                "ppt/slides/slide10.xml",
                r#"<p:sld><a:t>第十页</a:t></p:sld>"#,
            ),
            (
                "ppt/slides/slide1.xml",
                r#"<p:sld><a:t>第一页</a:t></p:sld>"#,
            ),
        ]);
        let text = extract_ooxml_text(&mut archive, OfficeKind::PowerPoint).expect("pptx");
        let p1 = text.find("【幻灯片 1】").expect("slide 1");
        let p2 = text.find("【幻灯片 2】").expect("slide 2");
        let p10 = text.find("【幻灯片 10】").expect("slide 10");
        assert!(p1 < p2 && p2 < p10, "slides out of order: {text:?}");
        assert!(text.contains("第一页") && text.contains("第二页") && text.contains("第十页"));
    }

    #[test]
    fn odt_visible_text_preserves_paragraphs_and_tabs() {
        let xml = r#"<office:document-content><office:text>
            <text:p>第一段</text:p><text:h>标题</text:h>
            <text:p>A<text:tab/>B<text:s/>C</text:p>
        </office:text></office:document-content>"#;
        assert_eq!(xml_visible_text(xml), "第一段\n标题\nA\tB C");
    }

    #[test]
    fn truncated_preview_text_keeps_utf8_boundaries_and_reports_omitted_bytes() {
        let content = "中".repeat(MAX_TEXT_BYTES as usize / 3 + 8);
        let (kept, truncated, omitted) = truncate_preview_text(content);
        assert!(truncated);
        assert!(kept.len() <= MAX_TEXT_BYTES as usize);
        assert!(kept.len() % 3 == 0, "must not split a UTF-8 character");
        assert_eq!(kept.len() as u64 + omitted, ("中".len() * (MAX_TEXT_BYTES as usize / 3 + 8)) as u64);
    }
}
