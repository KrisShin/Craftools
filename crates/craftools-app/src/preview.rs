//! 右侧预览面板：图片缩略图、文本前 64 KB、视频/其他文件信息。
//! 解码结果按 (路径, 修改时间) 缓存，选中项变化时按需重新加载。

use crate::glass;
use crate::icons::IconCache;
use crate::util;
use eframe::egui;
use std::io::Read;
use std::path::{Path, PathBuf};
use craftools_icons::Icon;

/// 文本预览最多读取的字节数。
pub const MAX_TEXT_BYTES: u64 = 64 * 1024;
/// 送入 GPU 的纹理最大边长。
const MAX_TEX_DIM: u32 = 2048;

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
            | "h"
            | "hpp"
            | "c"
            | "cs"
            | "js"
            | "ts"
            | "jsx"
            | "tsx"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "py"
            | "java"
            | "go"
            | "sh"
            | "bat"
            | "ps1"
            | "log"
            | "ini"
            | "cfg"
            | "csv"
            | "sql"
    )
}

pub fn is_video_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v"
    )
}

pub enum PreviewKind {
    Empty,
    Image {
        texture: Option<egui::TextureHandle>,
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
    Video {
        info: String,
    },
    Other {
        info: String,
    },
}

pub struct PreviewState {
    /// (路径, 修改时间)：缓存键。
    key: Option<(PathBuf, u32)>,
    pub kind: PreviewKind,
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
        }
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.kind = PreviewKind::Empty;
    }

    /// 若选中项（路径或修改时间）变化则重新加载预览内容。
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
            return;
        }
        self.key = Some(key);
        self.kind = load(ctx, path, is_dir, size, modified);
    }
}

fn load(
    ctx: &egui::Context,
    path: &Path,
    is_dir: bool,
    size: u64,
    modified: u32,
) -> PreviewKind {
    let mtime = util::format_unix_time(modified);
    if is_dir {
        return PreviewKind::Other {
            info: format!(
                "目录\n类型: 文件夹\n修改时间: {mtime}\n路径: {}",
                path.display()
            ),
        };
    }
    let ext = extension_lower(path);
    if is_image_ext(&ext) {
        load_image(ctx, path, size, &mtime)
    } else if is_text_ext(&ext) {
        load_text(path, size, &mtime)
    } else if is_video_ext(&ext) {
        PreviewKind::Video {
            info: format!(
                "视频文件\n格式: {}\n大小: {}\n修改时间: {mtime}\n路径: {}",
                ext.to_ascii_uppercase(),
                util::format_size(size),
                path.display()
            ),
        }
    } else {
        let kind = if ext.is_empty() {
            "文件".to_string()
        } else {
            format!("{} 文件", ext.to_ascii_uppercase())
        };
        PreviewKind::Other {
            info: format!(
                "类型: {kind}\n大小: {}\n修改时间: {mtime}\n路径: {}",
                util::format_size(size),
                path.display()
            ),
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
            }
        }
        Err(e) => PreviewKind::Image {
            texture: None,
            info: format!("图片 · {}\n修改时间: {mtime}", util::format_size(size)),
            error: Some(format!("无法解码图片: {e}")),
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
    }
}

/// 绘制预览面板；返回需要打开的路径（用户点击“用系统播放器打开/打开”按钮时）。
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
        PreviewKind::Image {
            texture,
            info,
            error,
        } => {
            ui.add(
                egui::Label::new(egui::RichText::new(info).size(11.5).color(p.text_muted)),
            );
            if let Some(err) = error {
                ui.colored_label(p.danger, err);
            }
            if let Some(tex) = texture {
                let avail = ui.available_size();
                let tex_size = tex.size_vec2();
                if tex_size.x > 0.0 && tex_size.y > 0.0 && avail.x > 16.0 && avail.y > 16.0 {
                    let scale = (avail.x / tex_size.x)
                        .min(avail.y / tex_size.y)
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
        }
        PreviewKind::Text {
            content,
            truncated,
            omitted,
            info,
            error,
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
        }
        PreviewKind::Video { info } | PreviewKind::Other { info } => {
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
                    open_request = Some(path.to_path_buf());
                }
            }
        }
    }
    open_request
}
