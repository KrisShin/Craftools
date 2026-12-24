//! 右侧预览面板：按文件类型选择离线预览方式。
//!
//! 设计取舍：
//! - 图片与纯文本读取快，保持在 UI 线程同步加载；其余类型（视频首帧、PDF 首页、
//!   Office 文档、音频标签/封面、压缩包目录以及依赖系统 Shell 缩略图处理器的格式）
//!   交给后台线程，通过 channel 回传结果，避免第三方缩略图处理器或大文件解析卡住界面。
//! - 背景线程结果只对应发起请求时的 (路径, 修改时间)；切换选中项后旧结果直接丢弃，
//!   纹理名称带递增序号，避免异步回包复用到过期或已释放的纹理。
//! - 文件类型能力全部依赖本机已安装的 Windows 组件（Media Foundation、Windows.Data.Pdf、
//!   Shell 缩略图处理器）；不引入 WebView2，也不联网拉取外部转换服务。

use crate::glass;
use crate::icons::IconCache;
use crate::util;
use eframe::egui;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;
use craftools_icons::Icon;

/// 文本预览最多读取的字节数。
pub const MAX_TEXT_BYTES: u64 = 64 * 1024;
/// 送入 GPU 的纹理最大边长：预览面板通常不超过约 500 逻辑像素，1024 在 2× 缩放下仍足够清晰，
/// 同时把大图/视频帧/PDF 预览的 ColorImage 与纹理峰值限制在约 4 MB（RGBA）级别。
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

fn load_text(path: &Path, size: u64, mtime: &str) -> PreviewKind {
    let info = format!(
        "文本预览 · {}\n修改时间: {mtime}",
        util::format_size(size)
    );
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return PreviewKind::Text {
                content: String::new(),
                truncated: false,
                omitted: 0,
                info,
                error: Some(format!("无法打开文件: {e}")),
                openable: false,
            };
        }
    };
    let mut buf = Vec::new();
    if let Err(e) = file.take(MAX_TEXT_BYTES + 1).read_to_end(&mut buf) {
        return PreviewKind::Text {
            content: String::new(),
            truncated: false,
            omitted: 0,
            info,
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
    let content = String::from_utf8_lossy(&buf).into_owned();
    PreviewKind::Text {
        content,
        truncated,
        omitted,
        info,
        error: None,
        openable: false,
    }
}

fn open_row(
    ui: &mut egui::Ui,
    icons: &mut IconCache,
    path: Option<&Path>,
    p: &crate::theme::Palette,
    open_request: &mut Option<PathBuf>,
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
            *open_request = Some(path.to_path_buf());
        }
    }
}

/// 绘制预览面板；返回需要打开的路径（用户点击“用系统程序打开”按钮时）。
pub fn show(
    ui: &mut egui::Ui,
    state: &PreviewState,
    path: Option<&Path>,
    icons: &mut IconCache,
    p: &crate::theme::Palette,
) -> Option<PathBuf> {
    let mut open_request: Option<PathBuf> = None;
    ui.add_space(2.0);
    match &state.kind {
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
                        "仅显示前 64 KB（其余 {} 未显示）",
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
            egui::Frame::default()
                .fill(glass::premul(0, 0, 0, 26))
                .stroke(egui::Stroke::new(1.0_f32, glass::scale_alpha(p.text_muted, 0.35)))
                .corner_radius(egui::CornerRadius::same(glass::tokens::RADIUS_CARD))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    egui::Frame::default()
                        .fill(p.surface_alt)
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            egui::ScrollArea::both()
                                .id_salt("craftools_preview_text_scroll")
                                .auto_shrink([false, false])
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
                        });
                });
            if *openable {
                ui.add_space(8.0);
                open_row(ui, icons, path, p, &mut open_request);
            }
        }
        PreviewKind::Info { info } => {
            ui.add_space(8.0);
            crate::theme::glass_card(
                ui,
                p,
                glass::Material::Recessed,
                glass::tokens::RADIUS_CARD as f32,
                egui::Margin::symmetric(12, 10),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(info.as_str())
                                .size(12.0)
                                .color(p.text_secondary),
                        ),
                    );
                },
            );
            ui.add_space(12.0);
            open_row(ui, icons, path, p, &mut open_request);
        }
    }
    open_request
}
