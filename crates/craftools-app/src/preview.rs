//! 独立预览窗口的数据源与内容加载：按文件类型选择离线预览方式，结果经原生预览窗口绘制。
//!
//! 设计取舍：
//! - 图片与纯文本读取快，保持在主循环同步加载；其余类型（视频首帧、PDF 首页、
//!   Office 文档、音频标签/封面、压缩包目录以及依赖系统 Shell 缩略图处理器的格式）
//!   交给后台线程，通过 channel 回传结果，避免第三方缩略图处理器或大文件解析卡住主循环。
//! - 后台线程结果只对应发起请求时的 (路径, 修改时间)；切换选中项后旧结果直接丢弃。
//! - 预览内容与启动器分属不同原生窗口：启动器保持满宽，预览窗口按屏幕剩余空间摆放；
//!   图片/重文件缩略图直接产出共享像素的 `BgraImage`，由原生窗口的 `ImageCache` 转 D2D 位图。
//! - 文件类型能力全部依赖本机已安装的 Windows 组件（Media Foundation、Windows.Data.Pdf、
//!   Shell 缩略图处理器）；不引入 WebView2，也不联网拉取外部转换服务。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use craftools_ui::BgraImage;
pub(crate) use craftools_ui::PreviewContent as PreviewKind;

/// 文本 / Markdown 预览最多读取的字节数：256 KB 足以完整容纳仓库 README 等说明文档，
/// 同时仍能避免超大日志占满内存或阻塞 UI 线程。
pub const MAX_TEXT_BYTES: u64 = 256 * 1024;
/// 送入预览窗口的位图最大边长：独立预览窗口通常不超过约 820 逻辑像素，1024 在 1.0×/1.25×
/// 缩放下接近点对点、1.5× 下仅轻微放大，同时把大图/视频帧/PDF 预览峰值限制在约 4 MB。
pub(crate) const MAX_TEX_DIM: u32 = 1024;

static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

/// 进程内唯一的预览图像 id（原生窗口按 id 缓存 D2D 位图）。
pub(crate) fn next_preview_image_id() -> u64 {
    NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed).max(1)
}

pub fn extension_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "webp" | "tif" | "tiff" | "avif"
    )
}

pub fn is_text_ext(ext: &str) -> bool {
    matches!(
        ext,
        "txt" | "md"
            | "markdown"
            | "rs"
            | "cpp"
            | "cc"
            | "cxx"
            | "h"
            | "hpp"
            | "c"
            | "cs"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "jsx"
            | "tsx"
            | "vue"
            | "svelte"
            | "json"
            | "jsonc"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "svg"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "less"
            | "py"
            | "java"
            | "kt"
            | "kts"
            | "go"
            | "rb"
            | "php"
            | "lua"
            | "dart"
            | "swift"
            | "gradle"
            | "properties"
            | "sh"
            | "bat"
            | "cmd"
            | "ps1"
            | "log"
            | "ini"
            | "cfg"
            | "conf"
            | "csv"
            | "tsv"
            | "sql"
            | "tex"
    )
}

pub fn is_video_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "3gp"
    )
}

pub(crate) fn file_type_label(ext: &str) -> String {
    match ext {
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "3gp" => {
            "视频".to_string()
        }
        "pdf" => "PDF 文档".to_string(),
        "docx" | "docm" | "dotx" | "dotm" => "Word 文档".to_string(),
        "xlsx" | "xlsm" | "xltx" | "xltm" => "Excel 表格".to_string(),
        "pptx" | "pptm" | "potx" | "potm" | "ppsx" | "ppsm" => {
            "PowerPoint 演示文稿".to_string()
        }
        "odt" | "ods" | "odp" => "OpenDocument 文档".to_string(),
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wma" => {
            "音频".to_string()
        }
        "zip" | "jar" | "apk" => "ZIP 压缩包".to_string(),
        "" => "文件".to_string(),
        _ => format!("{} 文件", ext.to_ascii_uppercase()),
    }
}

pub(crate) fn base_file_info(ext: &str, size: u64, mtime: &str) -> String {
    format!(
        "{} · {}\n修改时间: {mtime}",
        file_type_label(ext),
        crate::util::format_size(size)
    )
}

/// 后台线程返回的原始预览数据。
pub(crate) enum PreviewPayload {
    Image {
        image: Option<BgraImage>,
        info: String,
        error: Option<String>,
    },
    Text {
        content: String,
        truncated: bool,
        omitted: u64,
        info: String,
        error: Option<String>,
    },
    Info {
        info: String,
    },
}

/// 预览区请求外部动作：打开本地文件（系统默认程序）或打开文档内链接。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewOpenAction {
    Path(PathBuf),
    Url(String),
}

impl PreviewOpenAction {
    pub fn describe(&self) -> String {
        match self {
            PreviewOpenAction::Path(p) => p.display().to_string(),
            PreviewOpenAction::Url(u) => u.clone(),
        }
    }
}

pub struct PreviewState {
    /// (路径, 修改时间)：缓存键。
    key: Option<(PathBuf, u32)>,
    pub kind: PreviewKind,
    pending: Option<Receiver<PreviewPayload>>,
    revision: u64,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewState {
    pub fn new() -> Self {
        Self {
            key: None,
            kind: PreviewKind::Empty,
            pending: None,
            revision: 0,
        }
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.kind = PreviewKind::Empty;
        self.pending = None;
        self.revision = self.revision.wrapping_add(1);
    }

    /// 当前预览内容版本：每次内容变化递增，供主循环判断是否需要下发新模型。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 后台预览是否仍在加载（供主循环安排下一次轮询）。
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// 若选中项（路径或修改时间）变化则重新加载预览内容。
    pub fn sync(&mut self, path: &Path, is_dir: bool, size: u64, modified: u32) -> bool {
        let key = (path.to_path_buf(), modified);
        if self.key.as_ref() == Some(&key) {
            return self.poll();
        }
        self.key = Some(key);
        self.pending = None;
        let mtime = crate::util::format_unix_time(modified);
        self.revision = self.revision.wrapping_add(1);
        if is_dir {
            self.kind = PreviewKind::Info {
                info: format!(
                    "目录\n类型: 文件夹\n修改时间: {mtime}\n路径: {}",
                    path.display()
                ),
            };
            return true;
        }
        let ext = extension_lower(path);
        if is_image_ext(&ext) {
            self.kind = load_image(path, size, &mtime);
            return true;
        }
        if ext == "md" || ext == "markdown" {
            self.kind = load_markdown(path, size, &mtime);
            return true;
        }
        if is_text_ext(&ext) {
            self.kind = load_text(path, size, &mtime);
            return true;
        }
        let base_info = base_file_info(&ext, size, &mtime);
        self.kind = PreviewKind::Loading {
            info: base_info.clone(),
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let worker_info = base_info.clone();
        let path_owned = path.to_path_buf();
        let ext_owned = ext.clone();
        let mtime_owned = mtime.clone();
        let spawned = std::thread::Builder::new()
            .name("craftools-preview-load".to_string())
            .spawn(move || {
                let payload = crate::preview_heavy::load_heavy(
                    &path_owned,
                    &ext_owned,
                    size,
                    &mtime_owned,
                    &worker_info,
                );
                let _ = tx.send(payload);
            });
        if spawned.is_err() {
            self.pending = None;
            self.kind = PreviewKind::Info { info: base_info };
        }
        true
    }

    /// 轮询后台加载结果；返回内容是否发生变化。
    pub fn poll(&mut self) -> bool {
        let Some(rx) = self.pending.take() else {
            return false;
        };
        match rx.try_recv() {
            Ok(payload) => {
                self.kind = payload_to_kind(payload);
                self.revision = self.revision.wrapping_add(1);
                true
            }
            Err(TryRecvError::Empty) => {
                self.pending = Some(rx);
                false
            }
            Err(TryRecvError::Disconnected) => {
                if let PreviewKind::Loading { info } = &self.kind {
                    self.kind = PreviewKind::Info {
                        info: format!("{info}\n预览加载失败"),
                    };
                }
                self.revision = self.revision.wrapping_add(1);
                true
            }
        }
    }
}

fn payload_to_kind(payload: PreviewPayload) -> PreviewKind {
    match payload {
        PreviewPayload::Image { image, info, error } => PreviewKind::Image {
            image,
            info,
            error,
            openable: true,
        },
        PreviewPayload::Text { content, truncated, omitted, info, error } => PreviewKind::Text {
            content,
            truncated,
            omitted,
            info,
            error,
            openable: true,
        },
        PreviewPayload::Info { info } => PreviewKind::Info { info },
    }
}

fn image_to_bgra(img: image::DynamicImage) -> Option<BgraImage> {
    let (orig_w, orig_h) = (img.width(), img.height());
    let rgba = if orig_w > MAX_TEX_DIM || orig_h > MAX_TEX_DIM {
        let scale = MAX_TEX_DIM as f32 / orig_w.max(orig_h) as f32;
        let tw = ((orig_w as f32 * scale).round() as u32).max(1);
        let th = ((orig_h as f32 * scale).round() as u32).max(1);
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
    BgraImage::new(next_preview_image_id(), w, h, bgra)
}

fn load_image(path: &Path, size: u64, mtime: &str) -> PreviewKind {
    match image::open(path) {
        Ok(img) => {
            let (orig_w, orig_h) = (img.width(), img.height());
            let image = image_to_bgra(img);
            PreviewKind::Image {
                image,
                info: format!(
                    "图片 · {} × {} 像素 · {}\n修改时间: {mtime}",
                    orig_w,
                    orig_h,
                    crate::util::format_size(size)
                ),
                error: None,
                openable: false,
            }
        }
        Err(e) => PreviewKind::Image {
            image: None,
            info: format!("图片 · {}\n修改时间: {mtime}", crate::util::format_size(size)),
            error: Some(format!("无法解码图片: {e}")),
            openable: false,
        },
    }
}

struct TextRead {
    content: String,
    truncated: bool,
    omitted: u64,
    error: Option<String>,
}

fn read_text_preview(path: &Path, size: u64) -> TextRead {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return TextRead {
                content: String::new(),
                truncated: false,
                omitted: 0,
                error: Some(format!("无法打开文件: {e}")),
            };
        }
    };
    let mut buf = Vec::new();
    if let Err(e) = file.take(MAX_TEXT_BYTES + 1).read_to_end(&mut buf) {
        return TextRead {
            content: String::new(),
            truncated: false,
            omitted: 0,
            error: Some(format!("读取失败: {e}")),
        };
    }
    let truncated = buf.len() as u64 > MAX_TEXT_BYTES;
    let omitted = if truncated {
        buf.truncate(MAX_TEXT_BYTES as usize);
        // 避免把多字节 UTF-8 字符从中间截断。
        while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
            buf.pop();
        }
        size.saturating_sub(buf.len() as u64)
    } else {
        0
    };
    TextRead {
        content: String::from_utf8_lossy(&buf).into_owned(),
        truncated,
        omitted,
        error: None,
    }
}

fn load_text(path: &Path, size: u64, mtime: &str) -> PreviewKind {
    let info = format!(
        "文本预览 · {}\n修改时间: {mtime}",
        crate::util::format_size(size)
    );
    let read = read_text_preview(path, size);
    PreviewKind::Text {
        content: read.content,
        truncated: read.truncated,
        omitted: read.omitted,
        info,
        error: read.error,
        openable: false,
    }
}

fn load_markdown(path: &Path, size: u64, mtime: &str) -> PreviewKind {
    let info = format!(
        "Markdown 预览 · {}\n修改时间: {mtime}",
        crate::util::format_size(size)
    );
    let read = read_text_preview(path, size);
    PreviewKind::Markdown {
        content: read.content,
        truncated: read.truncated,
        omitted: read.omitted,
        info,
        error: read.error,
        openable: false,
    }
}

/// 解析预览窗口回传的链接：http/https/mailto/file 交给系统默认程序，相对路径按文档所在目录解析，
/// 文档内锚点（`#...`）与不存在的相对路径不触发外部打开。
pub(crate) fn resolve_preview_url(path: Option<&Path>, url: &str) -> Option<PreviewOpenAction> {
    if url.starts_with('#') {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file:")
    {
        return Some(PreviewOpenAction::Url(url.to_string()));
    }
    let base = path?.parent()?;
    let clean = url.split('#').next().unwrap_or("").split('?').next().unwrap_or("");
    if clean.is_empty() {
        return None;
    }
    let target = base.join(clean.replace("%20", " "));
    if target.exists() {
        Some(PreviewOpenAction::Path(target))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_extensions_route_to_rendered_markdown_preview() {
        for ext in ["md", "markdown"] {
            let path = std::env::temp_dir().join(format!(
                "craftools-preview-md-test-{}-{}.{}",
                std::process::id(),
                ext,
                ext
            ));
            std::fs::write(&path, "# 标题\n\n**粗体**").expect("write temp markdown");
            let mut state = PreviewState::new();
            state.sync(&path, false, 20, 1);
            let _ = std::fs::remove_file(&path);
            assert!(
                matches!(state.kind, PreviewKind::Markdown { ref content, .. } if content.contains("**粗体**")),
                "expected Markdown preview for .{ext}"
            );
        }
    }

    #[test]
    fn markdown_keyword_is_recognized_as_previewable_text_extension() {
        assert!(is_text_ext("markdown"));
        assert!(is_text_ext("md"));
    }

    #[test]
    fn readme_sized_text_under_256kb_is_not_truncated() {
        let path = std::env::temp_dir().join(format!(
            "craftools-preview-big-{}.md",
            std::process::id()
        ));
        let mut content = String::from("# README\n\n");
        while content.len() < 70_000 {
            content.push_str(
                "- 一条足够长的 README 说明文本，用来验证 256 KB 上限不会再截断约 67 KB 的仓库说明文档。\n",
            );
        }
        std::fs::write(&path, &content).expect("write temp markdown");
        let size = content.len() as u64;
        let mut state = PreviewState::new();
        state.sync(&path, false, size, 1);
        let _ = std::fs::remove_file(&path);
        match &state.kind {
            PreviewKind::Markdown {
                truncated,
                content: loaded,
                ..
            } => {
                assert!(!*truncated);
                assert_eq!(loaded.len() as u64, size);
            }
            _ => panic!("expected Markdown preview"),
        }
    }

    #[test]
    fn text_over_256kb_is_truncated_with_exact_omitted_size() {
        let path = std::env::temp_dir().join(format!(
            "craftools-preview-over-{}.txt",
            std::process::id()
        ));
        let content = "a".repeat(MAX_TEXT_BYTES as usize + 1234);
        std::fs::write(&path, &content).expect("write temp text");
        let mut state = PreviewState::new();
        state.sync(&path, false, content.len() as u64, 1);
        let _ = std::fs::remove_file(&path);
        match &state.kind {
            PreviewKind::Text {
                truncated, omitted, ..
            } => {
                assert!(*truncated);
                assert_eq!(*omitted, 1234);
            }
            _ => panic!("expected Text preview"),
        }
    }

    #[test]
    fn relative_markdown_links_resolve_against_document_directory() {
        let dir = std::env::temp_dir().join(format!(
            "craftools-preview-links-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("docs")).expect("mkdir temp docs");
        let doc = dir.join("README.md");
        let target = dir.join("docs").join("guide.md");
        std::fs::write(&doc, "# doc").expect("write doc");
        std::fs::write(&target, "# guide").expect("write target");
        let local = resolve_preview_url(Some(&doc), "docs/guide.md#start");
        assert!(matches!(local, Some(PreviewOpenAction::Path(ref p)) if p == &target));
        assert!(resolve_preview_url(Some(&doc), "#top").is_none());
        assert!(resolve_preview_url(Some(&doc), "docs/missing.md").is_none());
        let remote = resolve_preview_url(Some(&doc), "https://toputils.top");
        assert!(matches!(remote, Some(PreviewOpenAction::Url(ref u)) if u == "https://toputils.top"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
