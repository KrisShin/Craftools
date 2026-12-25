//! 独立预览窗口的数据源与内容渲染：按文件类型选择离线预览方式。
//!
//! 设计取舍：
//! - 图片与纯文本读取快，保持在 UI 线程同步加载；其余类型（视频首帧、PDF 首页、
//!   Office 文档、音频标签/封面、压缩包目录以及依赖系统 Shell 缩略图处理器的格式）
//!   交给后台线程，通过 channel 回传结果，避免第三方缩略图处理器或大文件解析卡住界面。
//! - 背景线程结果只对应发起请求时的 (路径, 修改时间)；切换选中项后旧结果直接丢弃，
//!   纹理名称带递增序号，避免异步回包复用到过期或已释放的纹理。
//! - 预览内容与启动器分属不同原生窗口（独立视口）：启动器仍占满结果列表宽度，预览窗口
//!   可按屏幕剩余空间放大；共享快照 `PreviewWindowState` 由主窗口逐帧更新，子视口只读快照
//!   绘制并把关闭/打开请求写回标志，避免跨视口直接借用应用状态。
//! - 文件类型能力全部依赖本机已安装的 Windows 组件（Media Foundation、Windows.Data.Pdf、
//!   Shell 缩略图处理器）；不引入 WebView2，也不联网拉取外部转换服务。

use crate::icons::IconCache;
use crate::theme::Palette;
use crate::util;
use eframe::egui;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;
use craftools_icons::Icon;

/// 文本 / Markdown 预览最多读取的字节数：256 KB 足以完整容纳仓库 README 等说明文档，
/// 同时仍能避免超大日志占满内存或阻塞 UI 线程。
pub const MAX_TEXT_BYTES: u64 = 256 * 1024;
/// 送入 GPU 的纹理最大边长：独立预览窗口通常不超过约 820 逻辑像素，1024 在 1.0×/1.25×
/// 缩放下接近点对点、1.5× 下仅轻微放大，同时把大图/视频帧/PDF 预览的 ColorImage 与纹理峰值
/// 限制在约 4 MB（RGBA）级别。
pub(crate) const MAX_TEX_DIM: u32 = 1024;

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
        util::format_size(size)
    )
}

#[derive(Clone)]
pub enum PreviewKind {
    Empty,
    Loading {
        info: String,
    },
    Image {
        texture: Option<egui::TextureHandle>,
        info: String,
        error: Option<String>,
        openable: bool,
    },
    Text {
        content: String,
        truncated: bool,
        omitted: u64,
        info: String,
        error: Option<String>,
        openable: bool,
    },
    Markdown {
        content: String,
        truncated: bool,
        omitted: u64,
        info: String,
        error: Option<String>,
        openable: bool,
    },
    Info {
        info: String,
    },
}

/// 后台线程返回的原始预览数据（纹理需回到 UI 线程再创建）。
pub(crate) enum PreviewPayload {
    Image {
        image: Option<egui::ColorImage>,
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
#[derive(Clone, Debug)]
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

/// 独立预览窗口的共享状态：主窗口写快照，子视口读取并回传操作标志。
pub(crate) struct PreviewWindowState {
    pub kind: PreviewKind,
    pub item_name: String,
    pub item_icon: Icon,
    pub item_tint: egui::Color32,
    pub path: Option<PathBuf>,
    pub palette: Option<Palette>,
    pub alpha: f32,
    /// 子视口专用图标缓存：纹理由同一 egui Context 管理，与主窗口共享 GPU 上下文。
    pub icons: IconCache,
    pub action_close: bool,
    pub action_open: Option<PreviewOpenAction>,
}

impl PreviewWindowState {
    pub fn new() -> Self {
        Self {
            kind: PreviewKind::Empty,
            item_name: String::new(),
            item_icon: Icon::File,
            item_tint: egui::Color32::WHITE,
            path: None,
            palette: None,
            alpha: 1.0,
            icons: IconCache::new(),
            action_close: false,
            action_open: None,
        }
    }
}

pub struct PreviewState {
    /// (路径, 修改时间)：缓存键。
    key: Option<(PathBuf, u32)>,
    pub kind: PreviewKind,
    pending: Option<Receiver<PreviewPayload>>,
    tex_seq: u64,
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
            tex_seq: 0,
        }
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.kind = PreviewKind::Empty;
        self.pending = None;
    }

    /// 若选中项（路径或修改时间）变化则重新加载预览内容；后台任务未完成时注册重绘。
    pub fn sync(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        is_dir: bool,
        size: u64,
        modified: u32,
    ) {
        let key = (path.to_path_buf(), modified);
        if self.key.as_ref() == Some(&key) {
            self.poll(ctx);
            return;
        }
        self.key = Some(key);
        self.pending = None;
        let mtime = util::format_unix_time(modified);
        if is_dir {
            self.kind = PreviewKind::Info {
                info: format!(
                    "目录\n类型: 文件夹\n修改时间: {mtime}\n路径: {}",
                    path.display()
                ),
            };
            return;
        }
        let ext = extension_lower(path);
        if is_image_ext(&ext) {
            self.kind = load_image(ctx, path, size, &mtime);
            return;
        }
        if ext == "md" || ext == "markdown" {
            self.kind = load_markdown(path, size, &mtime);
            return;
        }
        if is_text_ext(&ext) {
            self.kind = load_text(path, size, &mtime);
            return;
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
        } else {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.pending.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(payload) => {
                self.kind = self.payload_to_kind(ctx, payload);
            }
            Err(TryRecvError::Empty) => {
                self.pending = Some(rx);
                ctx.request_repaint_after(Duration::from_millis(33));
            }
            Err(TryRecvError::Disconnected) => {
                if let PreviewKind::Loading { info } = &self.kind {
                    self.kind = PreviewKind::Info {
                        info: format!("{info}\n预览加载失败"),
                    };
                }
            }
        }
    }

    fn payload_to_kind(
        &mut self,
        ctx: &egui::Context,
        payload: PreviewPayload,
    ) -> PreviewKind {
        match payload {
            PreviewPayload::Image {
                image,
                info,
                error,
            } => {
                let texture = image.map(|image| {
                    self.tex_seq = self.tex_seq.wrapping_add(1);
                    ctx.load_texture(
                        format!("craftools-preview-tex:{}", self.tex_seq),
                        image,
                        egui::TextureOptions::LINEAR,
                    )
                });
                PreviewKind::Image {
                    texture,
                    info,
                    error,
                    openable: true,
                }
            }
            PreviewPayload::Text {
                content,
                truncated,
                omitted,
                info,
                error,
            } => PreviewKind::Text {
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
}

fn load_image(ctx: &egui::Context, path: &Path, size: u64, mtime: &str) -> PreviewKind {
    match image::open(path) {
        Ok(img) => {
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
            let color_image =
                egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
            let tex = ctx.load_texture(
                format!("craftools-preview:{}:{}", path.display(), mtime),
                color_image,
                egui::TextureOptions::LINEAR,
            );
            PreviewKind::Image {
                texture: Some(tex),
                info: format!(
                    "图片 · {} × {} 像素 · {}\n修改时间: {mtime}",
                    orig_w,
                    orig_h,
                    util::format_size(size)
                ),
                error: None,
                openable: false,
            }
        }
        Err(e) => PreviewKind::Image {
            texture: None,
            info: format!("图片 · {}\n修改时间: {mtime}", util::format_size(size)),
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
    openable: bool,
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
                openable: false,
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
            openable: false,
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
        openable: false,
    }
}

fn load_text(path: &Path, size: u64, mtime: &str) -> PreviewKind {
    let info = format!(
        "文本预览 · {}\n修改时间: {mtime}",
        util::format_size(size)
    );
    let read = read_text_preview(path, size);
    PreviewKind::Text {
        content: read.content,
        truncated: read.truncated,
        omitted: read.omitted,
        info,
        error: read.error,
        openable: read.openable,
    }
}

fn load_markdown(path: &Path, size: u64, mtime: &str) -> PreviewKind {
    let info = format!(
        "Markdown 预览 · {}\n修改时间: {mtime}",
        util::format_size(size)
    );
    let read = read_text_preview(path, size);
    PreviewKind::Markdown {
        content: read.content,
        truncated: read.truncated,
        omitted: read.omitted,
        info,
        error: read.error,
        openable: read.openable,
    }
}

fn text_limit_label() -> String {
    format!("{} KB", MAX_TEXT_BYTES / 1024)
}

/// 解析 Markdown 链接点击：http/https/mailto 交给系统默认程序，相对路径按文档所在目录解析，
/// 文档内锚点（`#...`）与不存在的相对路径不触发外部打开。
fn resolve_markdown_action(
    path: Option<&Path>,
    action: crate::markdown::MarkdownAction,
) -> Option<PreviewOpenAction> {
    let crate::markdown::MarkdownAction::OpenUrl(url) = action;
    if url.starts_with('#') {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file:")
    {
        return Some(PreviewOpenAction::Url(url));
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

fn open_row(
    ui: &mut egui::Ui,
    icons: &mut IconCache,
    path: Option<&Path>,
    p: &crate::theme::Palette,
    open_request: &mut Option<PreviewOpenAction>,
) {
    if let Some(path) = path {
        if crate::theme::accent_button(
            ui,
            icons,
            Icon::ExternalLink,
            "用系统程序打开",
            p,
            true,
        )
        .clicked()
        {
            *open_request = Some(PreviewOpenAction::Path(path.to_path_buf()));
        }
    }
}

/// 绘制预览内容；返回用户请求打开的文件或文档链接。
pub fn show(
    ui: &mut egui::Ui,
    kind: &PreviewKind,
    path: Option<&Path>,
    icons: &mut IconCache,
    p: &crate::theme::Palette,
) -> Option<PreviewOpenAction> {
    let mut open_request: Option<PreviewOpenAction> = None;
    ui.add_space(2.0);
    match kind {
        PreviewKind::Empty => {
            ui.add_space(24.0);
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new("选中文件后按 Tab / Space 查看预览")
                        .size(12.0)
                        .color(p.text_muted),
                );
            });
        }
        PreviewKind::Loading { info } => {
            ui.add(
                egui::Label::new(egui::RichText::new(info).size(11.5).color(p.text_muted)),
            );
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("正在生成预览…")
                        .size(12.0)
                        .color(p.text_muted),
                );
            });
        }
        PreviewKind::Image {
            texture,
            info,
            error,
            openable,
        } => {
            ui.add(
                egui::Label::new(egui::RichText::new(info).size(11.5).color(p.text_muted)),
            );
            if let Some(err) = error {
                ui.colored_label(p.danger, err);
            }
            let reserve = if *openable && path.is_some() {
                38.0
            } else {
                0.0
            };
            if let Some(tex) = texture {
                let avail = ui.available_size();
                let max_h = (avail.y - reserve).max(32.0);
                let tex_size = tex.size_vec2();
                if tex_size.x > 0.0 && tex_size.y > 0.0 && avail.x > 16.0 && max_h > 16.0 {
                    let scale = (avail.x / tex_size.x)
                        .min(max_h / tex_size.y)
                        .clamp(0.01, 1.0);
                    let size = tex_size * scale;
                    ui.add_space(6.0);
                    ui.vertical_centered(|ui| {
                        ui.add(
                            egui::Image::new(egui::load::SizedTexture::new(tex.id(), size))
                                .fit_to_exact_size(size)
                                .corner_radius(6.0),
                        );
                    });
                }
            }
            if *openable {
                ui.add_space(8.0);
                open_row(ui, icons, path, p, &mut open_request);
            }
        }
        PreviewKind::Text {
            content,
            truncated,
            omitted,
            info,
            error,
            openable,
        } => {
            ui.add(
                egui::Label::new(egui::RichText::new(info).size(11.5).color(p.text_muted)),
            );
            if *truncated {
                ui.label(
                    egui::RichText::new(format!(
                        "仅显示前 {}（其余 {} 未显示）",
                        text_limit_label(),
                        util::format_size(*omitted)
                    ))
                    .size(11.0)
                    .color(p.warning),
                );
            }
            if let Some(err) = error {
                ui.colored_label(p.danger, err);
            }
            ui.add_space(6.0);
            let reserve = if *openable && path.is_some() {
                76.0
            } else {
                0.0
            };
            let scroll_h = (ui.available_height() - reserve).max(80.0);
            egui::ScrollArea::both()
                .id_salt("craftools_preview_text_scroll")
                .auto_shrink([false, false])
                .scroll_source(egui::scroll_area::ScrollSource {
                    drag: false,
                    ..Default::default()
                })
                .max_height(scroll_h)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(content.as_str())
                                .monospace()
                                .size(11.5)
                                .color(p.text),
                        )
                        .extend(),
                    );
                });
            if *openable {
                ui.add_space(8.0);
                open_row(ui, icons, path, p, &mut open_request);
            }
        }
        PreviewKind::Markdown {
            content,
            truncated,
            omitted,
            info,
            error,
            openable,
        } => {
            ui.add(
                egui::Label::new(egui::RichText::new(info).size(11.5).color(p.text_muted)),
            );
            if *truncated {
                ui.label(
                    egui::RichText::new(format!(
                        "仅显示前 {}（其余 {} 未显示）",
                        text_limit_label(),
                        util::format_size(*omitted)
                    ))
                    .size(11.0)
                    .color(p.warning),
                );
            }
            if let Some(err) = error {
                ui.colored_label(p.danger, err);
            }
            ui.add_space(6.0);
            let reserve = if *openable && path.is_some() {
                76.0
            } else {
                0.0
            };
            let scroll_h = (ui.available_height() - reserve).max(80.0);
            if let Some(action) = crate::markdown::show(ui, content, p, scroll_h) {
                open_request = resolve_markdown_action(path, action);
            }
            if *openable {
                ui.add_space(8.0);
                open_row(ui, icons, path, p, &mut open_request);
            }
        }
        PreviewKind::Info { info } => {
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(info.as_str())
                        .size(12.0)
                        .color(p.text_secondary),
                ),
            );
            ui.add_space(10.0);
            open_row(ui, icons, path, p, &mut open_request);
        }
    }
    open_request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_extensions_route_to_rendered_markdown_preview() {
        let ctx = egui::Context::default();
        for ext in ["md", "markdown"] {
            let path = std::env::temp_dir().join(format!(
                "craftools-preview-md-test-{}-{}.{}",
                std::process::id(),
                ext,
                ext
            ));
            std::fs::write(&path, "# 标题\n\n**粗体**").expect("write temp markdown");
            let mut state = PreviewState::new();
            state.sync(&ctx, &path, false, 20, 1);
            let _ = std::fs::remove_file(&path);
            assert!(
                matches!(state.kind, PreviewKind::Markdown { ref content, .. } if content.contains("**粗体**")),
                "expected Markdown preview for .{ext}, got {:?}",
                match &state.kind {
                    PreviewKind::Markdown { .. } => "Markdown",
                    PreviewKind::Text { .. } => "Text",
                    PreviewKind::Info { .. } => "Info",
                    PreviewKind::Loading { .. } => "Loading",
                    PreviewKind::Image { .. } => "Image",
                    PreviewKind::Empty => "Empty",
                }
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
        let ctx = egui::Context::default();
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
        state.sync(&ctx, &path, false, size, 1);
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
        let ctx = egui::Context::default();
        let path = std::env::temp_dir().join(format!(
            "craftools-preview-over-{}.txt",
            std::process::id()
        ));
        let content = "a".repeat(MAX_TEXT_BYTES as usize + 1234);
        std::fs::write(&path, &content).expect("write temp text");
        let mut state = PreviewState::new();
        state.sync(&ctx, &path, false, content.len() as u64, 1);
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
        let local = resolve_markdown_action(
            Some(&doc),
            crate::markdown::MarkdownAction::OpenUrl("docs/guide.md#start".to_string()),
        );
        assert!(matches!(local, Some(PreviewOpenAction::Path(ref p)) if p == &target));
        let anchor = resolve_markdown_action(
            Some(&doc),
            crate::markdown::MarkdownAction::OpenUrl("#top".to_string()),
        );
        assert!(anchor.is_none());
        let missing = resolve_markdown_action(
            Some(&doc),
            crate::markdown::MarkdownAction::OpenUrl("docs/missing.md".to_string()),
        );
        assert!(missing.is_none());
        let remote = resolve_markdown_action(
            Some(&doc),
            crate::markdown::MarkdownAction::OpenUrl("https://toputils.top".to_string()),
        );
        assert!(matches!(remote, Some(PreviewOpenAction::Url(ref u)) if u == "https://toputils.top"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
