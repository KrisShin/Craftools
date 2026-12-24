//! 录屏管理页面：录屏完成后自动进入，支持简单裁剪、画质/帧率、排除音轨与 GIF 导出。
//!
//! 导出在后台线程执行（解码/重编码耗时且会初始化 Media Foundation），完成后经
//! `AppEvent::RecordExportFinished` 回到 UI 线程更新结果，避免阻塞启动器界面。

use std::path::PathBuf;

use eframe::egui;
use craftools_icons::Icon;
use craftools_record::{ExportFormat, ExportOptions, MediaInfo};

use crate::app::CraftoolsApp;
use crate::glass::{self, tokens, Material};
use crate::hotkeys::AppEvent;
use crate::theme::{self, ButtonKind, Palette};

pub(crate) struct RecordManagerState {
    pub source_path: PathBuf,
    pub info: MediaInfo,
    pub trim_start: f32,
    pub trim_end: f32,
    pub format: ExportFormat,
    pub quality: u8,
    pub gif_fps: u32,
    pub include_audio: bool,
    pub exporting: bool,
    pub last_output: Option<PathBuf>,
    pub error: Option<String>,
    pub preview_tex: Option<egui::TextureHandle>,
    pub preview_time: f32,
}

impl RecordManagerState {
    pub fn new(source_path: PathBuf, info: MediaInfo) -> Self {
        let duration = info.duration_secs.max(0.1);
        Self {
            source_path,
            info,
            trim_start: 0.0,
            trim_end: duration,
            format: ExportFormat::Mp4,
            quality: 75,
            gif_fps: 12,
            include_audio: true,
            exporting: false,
            last_output: None,
            error: None,
            preview_tex: None,
            preview_time: -1.0,
        }
    }

    fn load_preview(&mut self, ctx: &egui::Context, time: f32) {
        match craftools_record::extract_frame(&self.source_path, time) {
            Ok((w, h, bgra)) => {
                let mut rgba = Vec::with_capacity(bgra.len());
                for i in (0..(bgra.len() & !3)).step_by(4) {
                    let px = &bgra[i..i + 4];
                    rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                }
                let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                self.preview_tex = Some(ctx.load_texture(
                    "craftools_record_manager_preview",
                    img,
                    egui::TextureOptions::LINEAR,
                ));
                self.preview_time = time;
            }
            Err(_) => {
                self.preview_tex = None;
                self.preview_time = -1.0;
            }
        }
    }

    fn export_options(&self) -> ExportOptions {
        ExportOptions {
            format: self.format,
            start_secs: self.trim_start,
            end_secs: self.trim_end,
            quality: self.quality,
            gif_fps: self.gif_fps,
            include_audio: self.include_audio && self.format != ExportFormat::Gif,
        }
    }
}

impl CraftoolsApp {
    /// 录屏封装完成后进入管理页面：探测媒体信息并加载首帧预览。
    pub(crate) fn open_record_manager(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        duration_secs: f32,
        frames: u64,
    ) {
        let info = craftools_record::probe(&path).unwrap_or_else(|e| {
            craftools_core::log_warn!("录屏探测失败，使用回退信息: {e:#}");
            MediaInfo {
                width: 0,
                height: 0,
                duration_secs: duration_secs.max(0.1),
                fps: self.config.record_fps as f32,
                has_audio: true,
            }
        });
        let mut state = RecordManagerState::new(path, info);
        state.load_preview(ctx, 0.0);
        self.record_manager = Some(state);
        self.view = crate::app::View::RecordManager;
        self.show_window(ctx);
        self.set_status(format!("录屏已保存（{frames} 帧），可在录屏管理页面裁剪与导出"), true);
    }

    /// 导出线程完成回调：更新管理页面状态与提示。
    pub(crate) fn finish_record_export(&mut self, result: Result<PathBuf, String>) {
        if let Some(m) = &mut self.record_manager {
            m.exporting = false;
            match result {
                Ok(path) => {
                    m.error = None;
                    m.last_output = Some(path.clone());
                    self.set_status(format!("导出完成: {}", path.display()), true);
                }
                Err(e) => {
                    m.error = Some(e.clone());
                    self.set_status(format!("导出失败: {e}"), false);
                }
            }
        } else if let Err(e) = result {
            self.set_status(format!("导出失败: {e}"), false);
        }
    }

    pub(crate) fn ui_record_manager(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        p: &Palette,
    ) {
        let Some(mut mgr) = self.record_manager.take() else {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.label(egui::RichText::new("暂无录屏文件").size(14.0).color(p.text_secondary));
                ui.add_space(10.0);
                if theme::accent_button(ui, &mut self.icons, Icon::ArrowLeft, "返回启动器", p, false)
                    .clicked()
                {
                    self.go_launcher();
                }
            });
            return;
        };

        let info = mgr.info.clone();
        let dur = info.duration_secs.max(0.1);
        mgr.trim_start = mgr.trim_start.clamp(0.0, (dur - 0.05).max(0.0));
        mgr.trim_end = mgr.trim_end.clamp((mgr.trim_start + 0.05).min(dur), dur);

        let mut start_export = false;
        let mut preview_reload: Option<f32> = None;
        let mut open_path: Option<PathBuf> = None;
        let mut reveal_path: Option<PathBuf> = None;
        let mut back = false;

        // 标题行
        theme::centered_row(ui, 28.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(egui::RichText::new("录屏管理").strong().size(15.0).color(p.text));
            let name = mgr
                .source_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            ui.label(egui::RichText::new(name).size(11.0).color(p.text_muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::text_button(ui, "返回", p, ButtonKind::Ghost).clicked() {
                    back = true;
                }
            });
        });
        ui.add_space(4.0);

        let avail = ui.available_size();
        let left_w = (avail.x * 0.44).clamp(240.0, 420.0);
        ui.horizontal_top(|ui| {
            // 左侧：预览与文件信息
            theme::glass_card(
                ui,
                p,
                Material::Panel,
                tokens::RADIUS_PANEL as f32,
                egui::Margin::symmetric(10, 10),
                |ui| {
                    ui.vertical(|ui| {
                    ui.set_width(left_w - 20.0);
                    ui.set_min_height((avail.y - 20.0).max(0.0));
                    let preview_h = 190.0_f32.min((avail.y * 0.42).max(110.0));
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), preview_h),
                        egui::Sense::empty(),
                    );
                    if let Some(tex) = &mgr.preview_tex {
                        let ts = tex.size_vec2();
                        if ts.x > 0.0 && ts.y > 0.0 {
                            let scale = (rect.width() / ts.x)
                                .min(rect.height() / ts.y)
                                .clamp(0.01, 4.0);
                            let size = ts * scale;
                            let img_rect = egui::Rect::from_center_size(rect.center(), size);
                            ui.painter().rect_filled(rect, 8.0, p.surface_alt);
                            ui.scope_builder(
                                egui::UiBuilder::new()
                                    .max_rect(img_rect)
                                    .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
                                |ui| {
                                    ui.add(
                                        egui::Image::new(egui::load::SizedTexture::new(tex.id(), size))
                                            .fit_to_exact_size(size)
                                            .corner_radius(8.0),
                                    );
                                },
                            );
                        }
                    } else {
                        glass::paint_glass(ui.painter(), rect, 8.0, &p.glass.recessed);
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "无预览",
                            egui::FontId::proportional(12.0),
                            p.text_muted,
                        );
                    }
                    ui.add_space(8.0);
                    if info.width > 0 && info.height > 0 {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                            theme::badge(
                                ui,
                                &format!("{}×{}", info.width, info.height),
                                p.text_secondary,
                                p.surface_alt,
                            );
                            theme::badge(
                                ui,
                                &format!("{:.1} 秒", dur),
                                p.text_secondary,
                                p.surface_alt,
                            );
                            theme::badge(
                                ui,
                                &format!("{:.0} fps", info.fps.max(1.0)),
                                p.text_muted,
                                p.surface_alt,
                            );
                            theme::badge(
                                ui,
                                if info.has_audio { "含音轨" } else { "无音轨" },
                                if info.has_audio { p.success } else { p.text_muted },
                                if info.has_audio { p.success_soft } else { p.surface_alt },
                            );
                        });
                    }
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("拖动「起点」可预览裁剪画面；GIF 导出不包含音轨。")
                            .size(10.5)
                            .color(p.text_muted),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        if theme::text_button(ui, "打开原文件", p, ButtonKind::Ghost).clicked() {
                            open_path = Some(mgr.source_path.clone());
                        }
                        if theme::text_button(ui, "所在文件夹", p, ButtonKind::Ghost).clicked() {
                            reveal_path = Some(mgr.source_path.clone());
                        }
                    });
                    });
                },
            );
            ui.add_space(10.0);
            // 右侧：导出选项
            let right_w = (ui.available_width() - 4.0).max(200.0);
            egui::ScrollArea::vertical()
                .id_salt("craftools_record_manager_opts")
                .auto_shrink([false, false])
                .max_width(right_w)
                .max_height((avail.y - 4.0).max(120.0))
                .show(ui, |ui| {
                    ui.set_width(right_w);
                    theme::glass_card(
                        ui,
                        p,
                        Material::Panel,
                        tokens::RADIUS_PANEL as f32,
                        egui::Margin::symmetric(12, 10),
                        |ui| {
                            ui.vertical(|ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                egui::RichText::new("导出设置")
                                    .strong()
                                    .size(13.0)
                                    .color(p.text),
                            );
                            ui.add_space(6.0);
                            ui.label(egui::RichText::new("导出格式").size(11.0).color(p.text_muted));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for fmt in [ExportFormat::Mp4, ExportFormat::Gif] {
                                    let active = mgr.format == fmt;
                                    let label = fmt.label();
                                    let resp = theme::glass_pill(
                                        ui,
                                        Some(&mut self.icons),
                                        Some(if fmt == ExportFormat::Gif {
                                            Icon::Image
                                        } else {
                                            Icon::Video
                                        }),
                                        label,
                                        active,
                                        p,
                                        28.0,
                                    );
                                    if resp.clicked() {
                                        mgr.format = fmt;
                                    }
                                }
                            });
                            ui.add_space(8.0);
                            ui.label(egui::RichText::new("裁剪范围").size(11.0).color(p.text_muted));
                            let r_start = ui.add(
                                egui::Slider::new(&mut mgr.trim_start, 0.0..=dur)
                                    .text("起点")
                                    .suffix(" s")
                                    .fixed_decimals(1),
                            );
                            if r_start.changed() && mgr.trim_start > mgr.trim_end - 0.05 {
                                mgr.trim_start = (mgr.trim_end - 0.05).max(0.0);
                            }
                            let r_end = ui.add(
                                egui::Slider::new(&mut mgr.trim_end, 0.0..=dur)
                                    .text("终点")
                                    .suffix(" s")
                                    .fixed_decimals(1),
                            );
                            if r_end.changed() && mgr.trim_end < mgr.trim_start + 0.05 {
                                mgr.trim_end = (mgr.trim_start + 0.05).min(dur);
                            }
                            if r_start.drag_stopped()
                                || (r_start.changed() && !r_start.dragged())
                                || r_end.drag_stopped()
                            {
                                preview_reload = Some(mgr.trim_start);
                            }
                            ui.label(
                                egui::RichText::new(format!(
                                    "导出时长 {:.1} 秒",
                                    (mgr.trim_end - mgr.trim_start).max(0.0)
                                ))
                                .size(10.5)
                                .color(p.text_muted),
                            );
                            ui.add_space(8.0);

                            ui.label(
                                egui::RichText::new(format!("导出画质 {}%", mgr.quality))
                                    .size(11.0)
                                    .color(p.text_muted),
                            );
                            ui.add(egui::Slider::new(&mut mgr.quality, 1..=100).show_value(false));
                            ui.add_space(4.0);

                            if mgr.format == ExportFormat::Gif {
                                ui.label(
                                    egui::RichText::new(format!("GIF 帧率 {} fps", mgr.gif_fps))
                                        .size(11.0)
                                        .color(p.text_muted),
                                );
                                ui.add(
                                    egui::Slider::new(&mut mgr.gif_fps, 5..=30)
                                        .show_value(false),
                                );
                                ui.label(
                                    egui::RichText::new("画质越高调色板越精细（生成更慢）；帧率越高越流畅、文件越大。")
                                        .size(10.0)
                                        .color(p.text_muted),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new("MP4 保持原录制帧率，画质滑杆决定 H.264 码率。")
                                        .size(10.0)
                                        .color(p.text_muted),
                                );
                            }
                            ui.add_space(6.0);

                            if mgr.format == ExportFormat::Gif {
                                let mut exclude_audio = true;
                                ui.add_enabled(
                                    false,
                                    egui::Checkbox::new(&mut exclude_audio, "排除音轨（GIF 无音轨）"),
                                );
                            } else if info.has_audio {
                                let mut exclude_audio = !mgr.include_audio;
                                if ui
                                    .checkbox(&mut exclude_audio, "排除音轨（仅导出画面）")
                                    .changed()
                                {
                                    mgr.include_audio = !exclude_audio;
                                }
                            } else {
                                let mut exclude_audio = true;
                                ui.add_enabled(
                                    false,
                                    egui::Checkbox::new(&mut exclude_audio, "原录制无音轨"),
                                );
                            }
                            ui.add_space(8.0);

                            if mgr.exporting {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        egui::RichText::new("正在后台导出，请稍候…")
                                            .size(11.5)
                                            .color(p.text_secondary),
                                    );
                                });
                            } else {
                                let label = match mgr.format {
                                    ExportFormat::Mp4 => "导出 MP4",
                                    ExportFormat::Gif => "导出 GIF",
                                };
                                if theme::accent_button(
                                    ui,
                                    &mut self.icons,
                                    Icon::Download,
                                    label,
                                    p,
                                    true,
                                )
                                .clicked()
                                {
                                    start_export = true;
                                }
                            }
                            if let Some(err) = &mgr.error {
                                ui.add_space(4.0);
                                ui.colored_label(p.danger, err);
                            }
                            if let Some(out) = &mgr.last_output {
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(format!("已导出：{}", out.display()))
                                        .size(10.5)
                                        .color(p.success),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                                    if theme::text_button(ui, "打开导出文件", p, ButtonKind::Secondary)
                                        .clicked()
                                    {
                                        open_path = Some(out.clone());
                                    }
                                    if theme::text_button(ui, "所在文件夹", p, ButtonKind::Ghost)
                                        .clicked()
                                    {
                                        reveal_path = Some(out.clone());
                                    }
                                });
                            }
                            });
                        },
                    );
                });
        });

        self.record_manager = Some(mgr);

        if let Some(t) = preview_reload {
            if let Some(m) = &mut self.record_manager {
                m.load_preview(ctx, t);
            }
        }
        if back {
            self.go_launcher();
        }
        if start_export {
            self.start_record_export();
        }
        if let Some(path) = open_path {
            match crate::winutil::shell_open(&path) {
                Ok(()) => self.set_status(format!("已打开: {}", path.display()), true),
                Err(e) => self.set_status(format!("打开失败: {e:#}"), false),
            }
        }
        if let Some(path) = reveal_path {
            match crate::winutil::reveal_in_explorer(&path) {
                Ok(()) => self.set_status(format!("已定位: {}", path.display()), true),
                Err(e) => self.set_status(format!("定位失败: {e:#}"), false),
            }
        }
    }

    fn start_record_export(&mut self) {
        let Some(m) = self.record_manager.as_mut() else {
            return;
        };
        if m.exporting {
            return;
        }
        let opts = m.export_options();
        let dest = craftools_record::default_export_path(&m.source_path, opts.format);
        let source = m.source_path.clone();
        m.exporting = true;
        m.error = None;
        m.last_output = None;
        let em = self.emitter.clone();
        craftools_core::log_info!(
            "开始导出录屏: {} -> {} ({:?}, {:.1}-{:.1}s, quality={}, fps={}, audio={})",
            source.display(),
            dest.display(),
            opts.format,
            opts.start_secs,
            opts.end_secs,
            opts.quality,
            opts.gif_fps,
            opts.include_audio
        );
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                craftools_record::export_recording(&source, &dest, &opts)
            }));
            let mapped = match res {
                Ok(Ok(path)) => Ok(path),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(_) => Err("导出线程异常终止".to_string()),
            };
            em.send(AppEvent::RecordExportFinished(mapped));
        });
    }
}

