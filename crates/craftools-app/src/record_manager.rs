//! 视频编辑（原录屏管理）：集成在设置页左侧「视频编辑」菜单中。
//!
//! 录屏完成后自动进入本页，也支持主动选择本地视频载入；提供预览、裁剪、画质/帧率、
//! 排除音轨与 MP4/GIF 导出。导出在后台线程执行（解码/重编码耗时且会初始化 Media
//! Foundation），完成后经 `AppEvent::RecordExportFinished` 回到 UI 线程更新结果，
//! 避免阻塞界面。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use eframe::egui;
use craftools_icons::Icon;
use craftools_record::{
    ExportFormat, ExportOptions, ExportSegment, MediaInfo, GIF_MAX_DIMENSION,
    GIF_MAX_DURATION_SECS,
};

use crate::app::CraftoolsApp;
use crate::glass::{self, tokens, Material};
use crate::hotkeys::AppEvent;
use crate::theme::{self, ButtonKind, Palette};

/// 预览下方快捷剪辑缩略图条采样帧数（每个源视频按整段时长采样）。
const FILMSTRIP_SAMPLES: usize = 10;
const FILMSTRIP_HEIGHT: f32 = 58.0;
/// 缩略图条顶部用于整段拖拽换序的手柄带高度。
const REORDER_BAND_HEIGHT: f32 = 16.0;
/// 片段最短有效时长：裁剪与剪断都不能产生更短的片段。
const MIN_SEGMENT_SECS: f32 = 0.05;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 90;
/// 胶片条缩略图缓存最多保留的源视频数：每源 10 张 160×90 RGBA 纹理约 0.56 MB，
/// 长时间连续追加大量源视频时按最近最少使用淘汰，避免显存/内存无上限增长。
const FILMSTRIP_CACHE_MAX_SOURCES: usize = 32;
static FILMSTRIP_GENERATION: AtomicU64 = AtomicU64::new(1);
static NEXT_CLIP_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FilmDragKind {
    /// 拖动片段左端手柄：独立裁剪该片段的源起点。
    Start,
    /// 拖动片段右端手柄：独立裁剪该片段的源终点。
    End,
    /// 在缩略图空白区域拖动：定位播放指针并预览。
    Scrub,
    /// 拖动顶部手柄：整段换序（与时间线定位互不干扰）。
    Reorder,
}

#[derive(Clone, Debug)]
struct FilmDrag {
    kind: FilmDragKind,
    clip_id: u64,
    origin_x: f32,
    origin_in: f32,
    origin_out: f32,
    /// 拖动开始时的像素/秒比例，裁剪时按指针位移换算源时间，避免布局随裁剪变化产生抖动。
    px_per_sec: f32,
}

type FrameResult = Result<(u32, u32, Vec<u8>), String>;
type FrameReceiver = Receiver<FrameResult>;
type FilmstripResult = Vec<(PathBuf, Vec<egui::ColorImage>)>;

/// 时间轴上的一个视频片段；可来自同一源文件的不同裁剪/剪断区间，按顺序首尾拼接导出。
#[derive(Clone)]
pub(crate) struct VideoClip {
    pub id: u64,
    pub path: PathBuf,
    pub info: MediaInfo,
    /// 片段在源视频中的起点（秒）。
    pub source_in: f32,
    /// 片段在源视频中的终点（秒）。
    pub source_out: f32,
}

impl VideoClip {
    pub fn new(path: PathBuf, info: MediaInfo) -> Self {
        let dur = info.duration_secs.max(0.0);
        Self {
            id: NEXT_CLIP_ID.fetch_add(1, Ordering::Relaxed),
            path,
            info,
            source_in: 0.0,
            source_out: dur,
        }
    }

    pub fn effective_duration(&self) -> f32 {
        (self.source_out - self.source_in).max(0.0)
    }
}

/// 按各片段时长把全局时间轴时间解析为（片段索引, 片段内本地时间）。
/// 边界时刻优先归入下一片段，末尾越界夹到最后一个片段末尾。
fn locate_timeline_time(durations: &[f32], t: f32) -> Option<(usize, f32)> {
    if durations.is_empty() {
        return None;
    }
    let total: f32 = durations.iter().map(|d| d.max(0.0)).sum();
    let t = t.clamp(0.0, total.max(0.0));
    let mut cursor = 0.0f32;
    for (i, &raw_d) in durations.iter().enumerate() {
        let d = raw_d.max(0.0);
        if t < cursor + d || i + 1 == durations.len() {
            return Some((i, (t - cursor).clamp(0.0, d)));
        }
        cursor += d;
    }
    let last = durations.len() - 1;
    Some((last, durations[last].max(0.0)))
}

pub(crate) struct RecordManagerState {
    pub clips: Vec<VideoClip>,
    pub format: ExportFormat,
    pub quality: u8,
    pub gif_fps: u32,
    pub include_audio: bool,
    pub exporting: bool,
    pub last_output: Option<PathBuf>,
    pub error: Option<String>,
    pub preview_tex: Option<egui::TextureHandle>,
    pub preview_time: f32,
    preview_seq: u64,
    preview_req: Option<(f32, FrameReceiver)>,
    preview_wanted: Option<f32>,
    filmstrips: HashMap<PathBuf, Vec<egui::TextureHandle>>,
    filmstrip_order: VecDeque<PathBuf>,
    filmstrip_rx: Option<Receiver<FilmstripResult>>,
    filmstrip_pending: Vec<PathBuf>,
    filmstrip_generation: u64,
    pub playing: bool,
    pub play_time: f32,
    film_dragging: Option<FilmDrag>,
}

fn bgra_to_color_image(w: u32, h: u32, bgra: &[u8]) -> Option<egui::ColorImage> {
    let need = w as usize * h as usize * 4;
    if w == 0 || h == 0 || bgra.len() < need {
        return None;
    }
    let mut rgba = Vec::with_capacity(need);
    for i in (0..need).step_by(4) {
        let px = &bgra[i..i + 4];
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba))
}

fn frame_to_thumbnail(w: u32, h: u32, bgra: &[u8]) -> Option<egui::ColorImage> {
    let need = w as usize * h as usize * 4;
    if w == 0 || h == 0 || bgra.len() < need {
        return None;
    }
    let scale = (THUMB_MAX_W as f32 / w as f32)
        .min(THUMB_MAX_H as f32 / h as f32)
        .min(1.0);
    let tw = ((w as f32 * scale).round() as u32).max(1);
    let th = ((h as f32 * scale).round() as u32).max(1);
    let mut rgba = Vec::with_capacity((tw * th * 4) as usize);
    for y in 0..th {
        let sy = (((y as f32 + 0.5) * h as f32 / th as f32) as u32).min(h - 1);
        for x in 0..tw {
            let sx = (((x as f32 + 0.5) * w as f32 / tw as f32) as u32).min(w - 1);
            let i = ((sy * w + sx) * 4) as usize;
            let px = &bgra[i..i + 4];
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &rgba))
}

fn placeholder_thumbnail() -> egui::ColorImage {
    egui::ColorImage::from_rgba_unmultiplied([1, 1], &[42, 46, 58, 255])
}

/// 记录一次胶片条源视频加载并返回超出上限时最久未用的源路径。
fn filmstrip_lru_touch(
    order: &mut VecDeque<PathBuf>,
    path: PathBuf,
    cap: usize,
) -> Option<PathBuf> {
    if let Some(pos) = order.iter().position(|p| *p == path) {
        order.remove(pos);
    }
    order.push_back(path);
    if order.len() > cap {
        order.pop_front()
    } else {
        None
    }
}

/// 时间轴位置比例（0..=1）：裁剪手柄与当前时间指针共用同一映射，越界时间夹到端点。
fn timeline_ratio(t: f32, dur: f32) -> f32 {
    (t.clamp(0.0, dur.max(0.1)) / dur.max(0.1)).clamp(0.0, 1.0)
}

/// 按目标单元宽高比计算纹理 UV，使缩略图居中裁切铺满（cover）。
fn cover_uv(tex_size: egui::Vec2, target: egui::Vec2) -> egui::Rect {
    if tex_size.x <= 0.0 || tex_size.y <= 0.0 || target.x <= 0.0 || target.y <= 0.0 {
        return egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    }
    let ta = tex_size.x / tex_size.y;
    let ra = target.x / target.y;
    if ta > ra {
        let w = ra / ta;
        let m = (1.0 - w) * 0.5;
        egui::Rect::from_min_max(egui::pos2(m, 0.0), egui::pos2(1.0 - m, 1.0))
    } else {
        let h = ta / ra;
        let m = (1.0 - h) * 0.5;
        egui::Rect::from_min_max(egui::pos2(0.0, m), egui::pos2(1.0, 1.0 - m))
    }
}

/// 按各片段有效时长比例计算其在时间轴条内的水平范围（左、右坐标）；总宽固定，
/// 最后一个片段贴齐右边界以消除浮点累积误差。
fn segment_x_spans(left: f32, width: f32, durations: &[f32]) -> Vec<(f32, f32)> {
    if durations.is_empty() || width <= 0.0 {
        return Vec::new();
    }
    let weights: Vec<f32> = durations.iter().map(|d| d.max(0.001)).collect();
    let total: f32 = weights.iter().sum::<f32>().max(0.001);
    let mut x = left;
    let mut spans = Vec::with_capacity(durations.len());
    for (i, w) in weights.iter().enumerate() {
        let right = if i + 1 == weights.len() {
            left + width
        } else {
            x + width * (w / total)
        };
        spans.push((x, right));
        x = right;
    }
    spans
}

/// 时间轴上的片段起始（全局时间，秒）。
fn clip_timeline_start(clips: &[VideoClip], idx: usize) -> f32 {
    clips
        .iter()
        .take(idx)
        .map(|c| c.effective_duration())
        .sum()
}

/// 预览图下方的快捷剪辑条：按片段时长分块绘制缩略图。
/// 顶部手柄带拖动整段换序；每个片段两端独立裁剪头尾；其余区域拖动定位播放指针。
fn ui_quick_trim_strip(ui: &mut egui::Ui, p: &Palette, mgr: &mut RecordManagerState) {
    if mgr.clips.is_empty() {
        return;
    }
    let total = mgr.total_duration().max(0.1);
    let strip_h = FILMSTRIP_HEIGHT + REORDER_BAND_HEIGHT;
    let (outer, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().max(160.0), strip_h),
        egui::Sense::click_and_drag(),
    );
    let painter = ui.painter_at(outer);
    painter.rect_filled(outer, 10.0, p.surface_alt);
    let inner = outer.shrink(2.0);
    let band_rect = egui::Rect::from_min_max(
        inner.min,
        egui::pos2(inner.max.x, inner.top() + REORDER_BAND_HEIGHT),
    );
    let body_rect = egui::Rect::from_min_max(
        egui::pos2(inner.left(), band_rect.bottom()),
        inner.max,
    );
    let durations: Vec<f32> = mgr.clips.iter().map(|c| c.effective_duration()).collect();
    let spans = segment_x_spans(inner.left(), inner.width(), &durations);
    let dragged_id = mgr
        .film_dragging
        .as_ref()
        .filter(|d| d.kind == FilmDragKind::Reorder)
        .map(|d| d.clip_id);

    // 交替黄/绿色边框区分相邻片段（同时用于顶部手柄与裁剪条同色提示）。
    let tag_colors = [
        egui::Color32::from_rgb(250, 204, 72),
        egui::Color32::from_rgb(74, 222, 128),
    ];
    let any_textures = mgr
        .clips
        .iter()
        .any(|c| mgr.filmstrips.contains_key(&c.path));
    for (i, clip) in mgr.clips.iter().enumerate() {
        let Some(&(x0, x1)) = spans.get(i) else {
            continue;
        };
        let color = tag_colors[i % tag_colors.len()];
        let seg_rect = egui::Rect::from_min_max(
            egui::pos2(x0, inner.top()),
            egui::pos2(x1, inner.bottom()),
        );
        let seg_body = egui::Rect::from_min_max(
            egui::pos2(x0, body_rect.top()),
            egui::pos2(x1, body_rect.bottom()),
        );
        let textures = mgr.filmstrips.get(&clip.path);
        match textures {
            Some(texs) if !texs.is_empty() => {
                let dur = clip.info.duration_secs.max(0.1);
                let in_t = clip.source_in.clamp(0.0, dur);
                let out_t = clip.source_out.clamp(in_t, dur);
                let seg_dur = (out_t - in_t).max(0.001);
                let n = texs.len();
                let mut cursor = x0;
                for (j, tex) in texs.iter().enumerate() {
                    let t0 = dur * j as f32 / n as f32;
                    let t1 = dur * (j + 1) as f32 / n as f32;
                    let a = t0.max(in_t);
                    let b = t1.min(out_t);
                    if b <= a + 1e-4 {
                        continue;
                    }
                    let w = (x1 - x0) * ((b - a) / seg_dur);
                    let cell = egui::Rect::from_min_max(
                        egui::pos2(cursor, seg_body.top()),
                        egui::pos2(cursor + w, seg_body.bottom()),
                    );
                    if cell.width() > 0.5 {
                        let uv = cover_uv(tex.size_vec2(), cell.size());
                        painter.image(tex.id(), cell, uv, egui::Color32::WHITE);
                    }
                    cursor += w;
                }
            }
            _ => {
                let shade = if i % 2 == 0 {
                    egui::Color32::from_white_alpha(8)
                } else {
                    egui::Color32::from_white_alpha(4)
                };
                painter.rect_filled(seg_body, 0.0, shade);
            }
        }
        let stroke_w: f32 = if dragged_id == Some(clip.id) { 2.5 } else { 2.0 };
        painter.rect_stroke(
            seg_rect,
            3.0,
            egui::Stroke::new(stroke_w, color),
            egui::StrokeKind::Inside,
        );

        // 顶部拖拽带：半透明同色底 + 居中点阵手柄，表示可整段拖动换序。
        let band = egui::Rect::from_min_max(
            egui::pos2(x0, band_rect.top()),
            egui::pos2(x1, band_rect.bottom()),
        );
        painter.rect_filled(
            band,
            2.0,
            egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 40),
        );
        if band.width() > 18.0 {
            let cx = band.center().x;
            let cy = band.center().y;
            for dx in [-5.0_f32, 0.0, 5.0] {
                for dy in [-2.5_f32, 2.5] {
                    painter.circle_filled(egui::pos2(cx + dx, cy + dy), 1.1, color);
                }
            }
        }

        // 片段头尾独立裁剪手柄：贴在该片段左右边界内侧，同色描边便于分辨属于哪一段。
        let handle_w = 10.0_f32.min(((x1 - x0) * 0.5 - 1.0).max(3.0));
        let draw_trim_handle = |x: f32, left_side: bool| {
            let hx = if left_side {
                x + 1.0
            } else {
                (x - handle_w - 1.0).max(x0 + 1.0)
            };
            let hr = egui::Rect::from_min_size(
                egui::pos2(hx, seg_body.top() + 1.0),
                egui::vec2(handle_w, (seg_body.height() - 2.0).max(4.0)),
            );
            painter.rect_filled(hr, 3.0, egui::Color32::from_rgb(245, 248, 255));
            painter.rect_stroke(
                hr,
                3.0,
                egui::Stroke::new(1.0_f32, color),
                egui::StrokeKind::Inside,
            );
            let gx = hr.center().x;
            painter.line_segment(
                [
                    egui::pos2(gx, hr.center().y - 6.0),
                    egui::pos2(gx, hr.center().y + 6.0),
                ],
                egui::Stroke::new(2.0_f32, color),
            );
        };
        draw_trim_handle(x0, true);
        draw_trim_handle(x1, false);
    }
    if !any_textures {
        painter.text(
            body_rect.center(),
            egui::Align2::CENTER_CENTER,
            "正在生成缩略图…",
            egui::FontId::proportional(10.5),
            p.text_muted,
        );
    }

    // 当前时间指针：绘制在缩略图、边框与裁剪手柄之上，随播放/拖动预览同步移动。
    let play_x = (inner.left() + timeline_ratio(mgr.play_time, total) * inner.width())
        .clamp(inner.left(), inner.right());
    let play_top = egui::pos2(play_x, inner.top());
    let play_bottom = egui::pos2(play_x, inner.bottom());
    painter.line_segment(
        [play_top, play_bottom],
        egui::Stroke::new(4.0_f32, egui::Color32::from_black_alpha(130)),
    );
    let play_color = egui::Color32::from_rgb(255, 214, 102);
    painter.line_segment([play_top, play_bottom], egui::Stroke::new(2.0_f32, play_color));
    let knob_x = play_x.clamp(inner.left() + 6.0, (inner.right() - 6.0).max(inner.left() + 6.0));
    let knob = egui::Rect::from_center_size(
        egui::pos2(knob_x, inner.top() + 4.0),
        egui::vec2(12.0, 8.0),
    );
    painter.rect_filled(knob, 3.0, play_color);
    painter.rect_stroke(
        knob,
        3.0,
        egui::Stroke::new(1.0_f32, egui::Color32::from_black_alpha(140)),
        egui::StrokeKind::Inside,
    );

    let pointer = ui.input(|i| i.pointer.interact_pos());
    let any_pressed = ui.input(|i| i.pointer.any_pressed());
    let primary_down = ui.input(|i| i.pointer.primary_down());
    if mgr.film_dragging.is_none() && resp.hovered() && any_pressed {
        if let Some(pos) = pointer {
            if band_rect.contains(pos) {
                if let Some(idx) = spans.iter().enumerate().position(|(i, &(a, b))| {
                    pos.x >= a && (pos.x < b || (i + 1 == spans.len() && pos.x <= b + 0.5))
                }) {
                    let clip = &mgr.clips[idx];
                    mgr.film_dragging = Some(FilmDrag {
                        kind: FilmDragKind::Reorder,
                        clip_id: clip.id,
                        origin_x: pos.x,
                        origin_in: clip.source_in,
                        origin_out: clip.source_out,
                        px_per_sec: 1.0,
                    });
                    mgr.playing = false;
                }
            } else if body_rect.contains(pos) {
                if let Some(idx) = spans
                    .iter()
                    .position(|&(a, b)| pos.x >= a && pos.x <= b)
                {
                    let (x0, x1) = spans[idx];
                    let clip = &mgr.clips[idx];
                    let near_left = pos.x - x0 <= 12.0;
                    let near_right = x1 - pos.x <= 12.0;
                    let kind = if near_left && (!near_right || pos.x - x0 <= x1 - pos.x) {
                        FilmDragKind::Start
                    } else if near_right {
                        FilmDragKind::End
                    } else {
                        FilmDragKind::Scrub
                    };
                    let seg_dur = clip.effective_duration().max(0.05);
                    let px_per_sec = ((x1 - x0).max(1.0) / seg_dur).max(0.01);
                    mgr.film_dragging = Some(FilmDrag {
                        kind,
                        clip_id: clip.id,
                        origin_x: pos.x,
                        origin_in: clip.source_in,
                        origin_out: clip.source_out,
                        px_per_sec,
                    });
                    mgr.playing = false;
                }
            }
        }
    }

    if let Some(drag) = mgr.film_dragging.clone() {
        if primary_down {
            if let Some(pos) = pointer {
                match drag.kind {
                    FilmDragKind::Scrub => {
                        let x = pos.x.clamp(inner.left(), inner.right());
                        let t = ((x - inner.left()) / inner.width().max(1.0)).clamp(0.0, 1.0)
                            * mgr.total_duration().max(0.0);
                        mgr.play_time = t;
                        mgr.request_preview_at(t);
                    }
                    FilmDragKind::Start | FilmDragKind::End => {
                        let delta = (pos.x - drag.origin_x) / drag.px_per_sec;
                        if let Some(idx) = mgr.clips.iter().position(|c| c.id == drag.clip_id) {
                            let max_dur = mgr.clips[idx].info.duration_secs.max(0.0);
                            let min_len = MIN_SEGMENT_SECS.min((drag.origin_out).max(0.0) * 0.5);
                            let offset_before = clip_timeline_start(&mgr.clips, idx);
                            let new_range = match drag.kind {
                                FilmDragKind::Start => {
                                    let new_in = (drag.origin_in + delta)
                                        .clamp(0.0, (drag.origin_out - min_len).max(0.0));
                                    (new_in, drag.origin_out)
                                }
                                FilmDragKind::End => {
                                    let max_out = max_dur.max(drag.origin_out);
                                    let new_out = (drag.origin_out + delta).clamp(
                                        (drag.origin_in + min_len).min(max_out),
                                        max_out,
                                    );
                                    (drag.origin_in, new_out)
                                }
                                _ => (drag.origin_in, drag.origin_out),
                            };
                            let changed = {
                                let c = &mut mgr.clips[idx];
                                let ch = (c.source_in - new_range.0).abs() > 0.0005
                                    || (c.source_out - new_range.1).abs() > 0.0005;
                                c.source_in = new_range.0;
                                c.source_out = new_range.1;
                                ch
                            };
                            if changed {
                                let dur = mgr.clips[idx].effective_duration();
                                let play = match drag.kind {
                                    FilmDragKind::Start => offset_before,
                                    _ => offset_before + (dur - 0.04).max(0.0),
                                };
                                mgr.play_time = play.clamp(0.0, mgr.total_duration().max(0.0));
                                mgr.request_preview_at(mgr.play_time);
                            }
                        }
                    }
                    FilmDragKind::Reorder => {
                        // 指针越过相邻片段中点即交换顺序（直接操作片段列表，实时重排）。
                        let cur_durs: Vec<f32> = mgr
                            .clips
                            .iter()
                            .map(|c| c.effective_duration())
                            .collect();
                        let cur_spans = segment_x_spans(inner.left(), inner.width(), &cur_durs);
                        if let Some(idx) = mgr.clips.iter().position(|c| c.id == drag.clip_id) {
                            if idx + 1 < cur_spans.len()
                                && pos.x > (cur_spans[idx + 1].0 + cur_spans[idx + 1].1) * 0.5
                            {
                                mgr.clips.swap(idx, idx + 1);
                            } else if idx > 0
                                && pos.x < (cur_spans[idx - 1].0 + cur_spans[idx - 1].1) * 0.5
                            {
                                mgr.clips.swap(idx - 1, idx);
                            }
                        }
                    }
                }
            }
            let cursor = match drag.kind {
                FilmDragKind::Reorder => egui::CursorIcon::Grabbing,
                FilmDragKind::Start | FilmDragKind::End => egui::CursorIcon::ResizeHorizontal,
                FilmDragKind::Scrub => egui::CursorIcon::Default,
            };
            ui.ctx().set_cursor_icon(cursor);
        } else {
            mgr.film_dragging = None;
            match drag.kind {
                FilmDragKind::Reorder => {
                    let dur = mgr.total_duration().max(0.1);
                    mgr.play_time = mgr.play_time.clamp(0.0, dur);
                    mgr.preview_req = None;
                    mgr.preview_wanted = None;
                    mgr.load_preview(ui.ctx(), mgr.play_time);
                }
                FilmDragKind::Start | FilmDragKind::End => {
                    let dur = mgr.total_duration().max(0.0);
                    mgr.play_time = mgr.play_time.clamp(0.0, dur);
                    mgr.request_preview_at(mgr.play_time);
                }
                FilmDragKind::Scrub => {}
            }
        }
    } else if resp.hovered() {
        if let Some(pos) = pointer {
            if band_rect.contains(pos) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            } else if body_rect.contains(pos) {
                let near_handle = spans.iter().any(|&(a, b)| {
                    pos.x >= a && pos.x <= b && (pos.x - a <= 12.0 || b - pos.x <= 12.0)
                });
                if near_handle {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
            }
        }
    }
}

impl RecordManagerState {
    pub fn new(clips: Vec<VideoClip>) -> Self {
        Self {
            clips,
            format: ExportFormat::Mp4,
            quality: 75,
            gif_fps: 12,
            include_audio: true,
            exporting: false,
            last_output: None,
            error: None,
            preview_tex: None,
            preview_time: -1.0,
            preview_seq: 0,
            preview_req: None,
            preview_wanted: None,
            filmstrips: HashMap::new(),
            filmstrip_order: VecDeque::new(),
            filmstrip_rx: None,
            filmstrip_pending: Vec::new(),
            filmstrip_generation: 0,
            playing: false,
            play_time: 0.0,
            film_dragging: None,
        }
    }

    /// 时间轴总时长：各片段自身裁剪后的有效时长之和。
    fn total_duration(&self) -> f32 {
        self.clips.iter().map(|c| c.effective_duration()).sum()
    }

    /// 合并后的媒体信息：画幅/帧率取首个片段，时长求和（按各段裁剪后时长），音轨取是否存在。
    fn combined_info(&self) -> MediaInfo {
        let first = self.clips.first().map(|c| &c.info);
        MediaInfo {
            width: first.map(|i| i.width).unwrap_or(0),
            height: first.map(|i| i.height).unwrap_or(0),
            duration_secs: self.total_duration(),
            fps: first.map(|i| i.fps).unwrap_or(30.0),
            has_audio: self.clips.iter().any(|c| c.info.has_audio),
        }
    }

    /// 把全局时间轴时间解析为（源文件路径, 源视频时间），已叠加片段独立裁剪起点。
    fn resolve_time(&self, time: f32) -> Option<(PathBuf, f32)> {
        let durations: Vec<f32> = self.clips.iter().map(|c| c.effective_duration()).collect();
        let (idx, offset) = locate_timeline_time(&durations, time)?;
        let clip = self.clips.get(idx)?;
        let local = (clip.source_in + offset).clamp(clip.source_in, clip.source_out.max(clip.source_in));
        Some((clip.path.clone(), local))
    }

    /// 播放指针是否可剪断：需落在某片段内部且切开后两侧都不短于最短片段时长。
    fn can_split_at_playhead(&self) -> bool {
        let durations: Vec<f32> = self.clips.iter().map(|c| c.effective_duration()).collect();
        let Some((idx, offset)) = locate_timeline_time(&durations, self.play_time) else {
            return false;
        };
        let Some(clip) = self.clips.get(idx) else {
            return false;
        };
        let local = clip.source_in + offset;
        local - clip.source_in >= MIN_SEGMENT_SECS && clip.source_out - local >= MIN_SEGMENT_SECS
    }

    /// 在播放指针处将当前片段拆成两段（同一源文件、各自独立裁剪），返回是否成功。
    fn split_at_playhead(&mut self) -> bool {
        let durations: Vec<f32> = self.clips.iter().map(|c| c.effective_duration()).collect();
        let Some((idx, offset)) = locate_timeline_time(&durations, self.play_time) else {
            return false;
        };
        let Some(clip) = self.clips.get(idx).cloned() else {
            return false;
        };
        let local = clip.source_in + offset;
        if local - clip.source_in < MIN_SEGMENT_SECS
            || clip.source_out - local < MIN_SEGMENT_SECS
        {
            return false;
        }
        let mut first = clip.clone();
        first.source_out = local;
        let second = VideoClip {
            id: NEXT_CLIP_ID.fetch_add(1, Ordering::Relaxed),
            source_in: local,
            ..clip
        };
        self.clips[idx] = first;
        self.clips.insert(idx + 1, second);
        self.playing = false;
        true
    }

    /// 片段顺序/数量变化后：夹紧播放位置、重新抽当前预览帧并补齐缺失缩略图。
    fn refresh_after_playlist_change(&mut self, ctx: &egui::Context) {
        let dur = self.total_duration().max(0.1);
        self.play_time = self.play_time.clamp(0.0, dur);
        self.preview_req = None;
        self.preview_wanted = None;
        self.preview_tex = None;
        self.preview_time = -1.0;
        self.load_preview(ctx, self.play_time);
        self.start_filmstrip();
    }

    fn load_preview(&mut self, ctx: &egui::Context, time: f32) {
        let Some((path, local)) = self.resolve_time(time) else {
            self.preview_tex = None;
            self.preview_time = -1.0;
            return;
        };
        match craftools_record::extract_frame(&path, local) {
            Ok((w, h, bgra)) => {
                if let Some(img) = bgra_to_color_image(w, h, &bgra) {
                    self.set_preview_texture(ctx, img);
                    self.preview_time = time;
                }
            }
            Err(_) => {
                self.preview_tex = None;
                self.preview_time = -1.0;
            }
        }
    }

    fn set_preview_texture(&mut self, ctx: &egui::Context, img: egui::ColorImage) {
        self.preview_seq = self.preview_seq.wrapping_add(1);
        self.preview_tex = Some(ctx.load_texture(
            format!("craftools_record_preview_{}", self.preview_seq),
            img,
            egui::TextureOptions::LINEAR,
        ));
    }

    fn request_preview_at(&mut self, time: f32) {
        let dur = self.total_duration().max(0.1);
        self.preview_wanted = Some(time.clamp(0.0, dur));
    }

    fn poll_preview(&mut self, ctx: &egui::Context) {
        if let Some((time, rx)) = self.preview_req.take() {
            match rx.try_recv() {
                Ok(Ok((w, h, bgra))) => {
                    if let Some(img) = bgra_to_color_image(w, h, &bgra) {
                        self.set_preview_texture(ctx, img);
                        self.preview_time = time;
                    }
                }
                Ok(Err(e)) => craftools_core::log_warn!("预览帧提取失败: {e}"),
                Err(TryRecvError::Empty) => {
                    self.preview_req = Some((time, rx));
                    return;
                }
                Err(TryRecvError::Disconnected) => {}
            }
        }
        if self.preview_req.is_none() {
            if let Some(t) = self.preview_wanted.take() {
                let Some((path, local)) = self.resolve_time(t) else {
                    return;
                };
                let (tx, rx) = mpsc::channel();
                let _ = std::thread::Builder::new()
                    .name("craftools-preview".into())
                    .spawn(move || {
                        let res = craftools_record::extract_frame(&path, local)
                            .map_err(|e| format!("{e:#}"));
                        let _ = tx.send(res);
                    });
                self.preview_req = Some((t, rx));
            }
        }
    }

    /// 为尚未生成缩略图的源视频排队（同一源文件只采样一次，供其所有裁剪/剪断片段复用）。
    fn start_filmstrip(&mut self) {
        // 丢弃已不在时间轴上的源视频纹理，避免替换/追加大量视频后缓存持续增长。
        let active: HashSet<PathBuf> = self.clips.iter().map(|c| c.path.clone()).collect();
        self.filmstrips.retain(|path, _| active.contains(path));
        self.filmstrip_order.retain(|path| active.contains(path));
        for clip in &self.clips {
            if self.filmstrips.contains_key(&clip.path)
                || self.filmstrip_pending.contains(&clip.path)
            {
                continue;
            }
            self.filmstrip_pending.push(clip.path.clone());
        }
        self.spawn_filmstrip_if_idle();
    }

    fn spawn_filmstrip_if_idle(&mut self) {
        if self.filmstrip_rx.is_some() || self.filmstrip_pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.filmstrip_pending);
        let mut jobs: Vec<(PathBuf, f32)> = Vec::new();
        for path in pending {
            if self.filmstrips.contains_key(&path) {
                continue;
            }
            if let Some(clip) = self.clips.iter().find(|c| c.path == path) {
                if !jobs.iter().any(|(p, _)| *p == path) {
                    jobs.push((path, clip.info.duration_secs.max(0.0)));
                }
            }
        }
        if jobs.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.filmstrip_rx = Some(rx);
        let gen = FILMSTRIP_GENERATION.fetch_add(1, Ordering::SeqCst);
        let _ = std::thread::Builder::new()
            .name("craftools-filmstrip".into())
            .spawn(move || {
                let mut results = Vec::with_capacity(jobs.len());
                for (path, dur) in jobs {
                    let dur = dur.max(0.1);
                    let mut imgs = Vec::with_capacity(FILMSTRIP_SAMPLES);
                    for i in 0..FILMSTRIP_SAMPLES {
                        let t = dur * (i as f32 + 0.5) / FILMSTRIP_SAMPLES as f32;
                        let img = match craftools_record::extract_frame(&path, t) {
                            Ok((w, h, bgra)) => {
                                frame_to_thumbnail(w, h, &bgra).unwrap_or_else(placeholder_thumbnail)
                            }
                            Err(_) => placeholder_thumbnail(),
                        };
                        imgs.push(img);
                    }
                    results.push((path, imgs));
                }
                let _ = tx.send(results);
            });
        // 记录代数到线程名用于纹理标识，避免不同批次纹理 ID 冲突。
        self.filmstrip_generation = gen;
    }

    fn poll_filmstrip(&mut self, ctx: &egui::Context) {
        if let Some(rx) = self.filmstrip_rx.take() {
            match rx.try_recv() {
                Ok(results) => {
                    let gen = self.filmstrip_generation;
                    for (path, imgs) in results {
                        let textures = imgs
                            .into_iter()
                            .enumerate()
                            .map(|(i, img)| {
                                ctx.load_texture(
                                    format!(
                                        "craftools_filmstrip_{gen}_{}_{i}",
                                        path.file_name()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_default()
                                    ),
                                    img,
                                    egui::TextureOptions::LINEAR,
                                )
                            })
                            .collect();
                        self.filmstrips.insert(path.clone(), textures);
                        if let Some(evicted) = filmstrip_lru_touch(
                            &mut self.filmstrip_order,
                            path,
                            FILMSTRIP_CACHE_MAX_SOURCES,
                        ) {
                            self.filmstrips.remove(&evicted);
                        }
                    }
                    self.spawn_filmstrip_if_idle();
                }
                Err(TryRecvError::Empty) => {
                    self.filmstrip_rx = Some(rx);
                }
                Err(TryRecvError::Disconnected) => {
                    self.spawn_filmstrip_if_idle();
                }
            }
        }
    }

    /// 各片段独立裁剪已决定导出范围；全局裁剪参数传 0 表示完整拼接时长。
    fn export_options(&self) -> ExportOptions {
        ExportOptions {
            format: self.format,
            start_secs: 0.0,
            end_secs: 0.0,
            quality: self.quality,
            gif_fps: self.gif_fps,
            include_audio: self.include_audio && self.format != ExportFormat::Gif,
        }
    }

    fn export_segments(&self) -> Vec<ExportSegment> {
        self.clips
            .iter()
            .map(|c| ExportSegment {
                path: c.path.clone(),
                start_secs: c.source_in,
                end_secs: c.source_out,
            })
            .collect()
    }
}

/// 打开系统文件选择对话框挑选一个或多个视频文件（IFileOpenDialog，支持多选拼接）。
/// 返回空列表表示用户取消或对话框不可用。
fn pick_video_files(start_dir: &Path) -> Vec<PathBuf> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, IShellItem, IShellItemArray,
        SHCreateItemFromParsingName, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe {
        // 主线程可能已由窗口框架初始化过 COM；只有本次初始化成功时才配对反初始化。
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| -> Option<Vec<PathBuf>> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let options = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(
                    options
                        | FOS_FORCEFILESYSTEM
                        | FOS_FILEMUSTEXIST
                        | FOS_PATHMUSTEXIST
                        | FOS_ALLOWMULTISELECT,
                )
                .ok()?;
            // 过滤器字符串需在对话框存续期间保持有效。
            let video_name: Vec<u16> = "视频文件".encode_utf16().chain(Some(0)).collect();
            let video_spec: Vec<u16> = "*.mp4;*.m4v;*.mov;*.avi;*.wmv;*.mkv;*.webm;*.3gp"
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let all_name: Vec<u16> = "所有文件".encode_utf16().chain(Some(0)).collect();
            let all_spec: Vec<u16> = "*.*".encode_utf16().chain(Some(0)).collect();
            let filters = [
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(video_name.as_ptr()),
                    pszSpec: PCWSTR(video_spec.as_ptr()),
                },
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(all_name.as_ptr()),
                    pszSpec: PCWSTR(all_spec.as_ptr()),
                },
            ];
            let _ = dialog.SetFileTypes(&filters);
            let title = HSTRING::from("选择要编辑的视频（可多选拼接）");
            let _ = dialog.SetTitle(&title);
            let start_wide: Vec<u16> =
                start_dir.to_string_lossy().encode_utf16().chain(Some(0)).collect();
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start_wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
            dialog.Show(GetForegroundWindow()).ok()?;
            let items: IShellItemArray = dialog.GetResults().ok()?;
            let count = items.GetCount().ok()?;
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let Ok(item) = items.GetItemAt(i) else {
                    continue;
                };
                let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                    continue;
                };
                if let Ok(path) = windows::core::PWSTR(name.0).to_string() {
                    paths.push(PathBuf::from(path));
                }
                CoTaskMemFree(Some(name.0 as *const _));
            }
            Some(paths)
        })();
        if initialized {
            CoUninitialize();
        }
        picked.unwrap_or_default()
    }
}

impl CraftoolsApp {
    /// 录屏封装完成后进入设置「视频编辑」：探测媒体信息并加载首帧预览。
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
        let mut state = RecordManagerState::new(vec![VideoClip::new(path.clone(), info)]);
        state.load_preview(ctx, 0.0);
        state.start_filmstrip();
        self.record_manager = Some(state);
        self.video_editor_error = None;
        self.settings_tab = crate::settings::SettingsTab::VideoEditor;
        self.view = crate::app::View::Settings;
        self.sync_settings_buffers();
        self.show_window(ctx);
        self.set_status(
            format!("录屏已保存（{frames} 帧），可在设置 → 视频编辑中裁剪与导出"),
            true,
        );
        // 系统通知点击后直接定位到刚保存的录屏文件。
        self.notify_tray_reveal(
            "Craftools 录屏",
            &format!("录屏已保存到 {}", path.display()),
            Some(&path),
        );
    }

    /// 主动选择一个或多个视频载入编辑器：`append` 为 true 时追加到现有时间轴末尾，
    /// 否则替换当前内容。全部文件都无法解码时保留当前状态并返回错误。
    pub(crate) fn load_videos_for_editing(
        &mut self,
        ctx: &egui::Context,
        paths: Vec<PathBuf>,
        append: bool,
    ) -> Result<usize, String> {
        let mut loaded = Vec::new();
        let mut errors = Vec::new();
        for path in paths {
            match craftools_record::probe(&path) {
                Ok(info) if info.width > 0 && info.height > 0 => {
                    craftools_core::log_info!("视频编辑载入: {}", path.display());
                    loaded.push(VideoClip::new(path, info));
                }
                Ok(_) => errors.push(format!(
                    "{}: 不含可解码的视频画面",
                    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                )),
                Err(e) => errors.push(format!(
                    "{}: {e:#}",
                    path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                )),
            }
        }
        if loaded.is_empty() {
            let msg = if errors.is_empty() {
                "没有选择视频".to_string()
            } else {
                errors.join("；")
            };
            self.video_editor_error = Some(msg.clone());
            self.set_status(format!("载入视频失败：{msg}"), false);
            return Err(msg);
        }
        let count = loaded.len();
        let skipped = errors.len();
        if append {
            if let Some(m) = self.record_manager.as_mut() {
                m.clips.extend(loaded);
                m.refresh_after_playlist_change(ctx);
                self.video_editor_error = None;
            } else {
                let mut state = RecordManagerState::new(loaded);
                state.load_preview(ctx, 0.0);
                state.start_filmstrip();
                self.record_manager = Some(state);
                self.video_editor_error = None;
            }
        } else {
            let mut state = RecordManagerState::new(loaded);
            state.load_preview(ctx, 0.0);
            state.start_filmstrip();
            self.record_manager = Some(state);
            self.video_editor_error = None;
        }
        if skipped > 0 {
            let msg = format!("已载入 {count} 个视频，跳过 {skipped} 个无法解码的文件");
            craftools_core::log_warn!("{msg}: {}", errors.join("；"));
            self.set_status(msg, true);
        } else {
            self.set_status(format!("已载入 {count} 个视频"), true);
        }
        Ok(count)
    }

    fn pick_and_load_videos(&mut self, ctx: &egui::Context, append: bool) {
        let start = self
            .record_manager
            .as_ref()
            .and_then(|m| m.clips.first())
            .and_then(|c| c.path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.config.recording_dir());
        let start_dir = if start.is_dir() {
            start
        } else {
            craftools_core::paths::default_recording_dir()
        };
        let paths = pick_video_files(&start_dir);
        if paths.is_empty() {
            return;
        }
        let _ = self.load_videos_for_editing(ctx, paths, append);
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

    pub(crate) fn ui_video_editor(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        p: &Palette,
    ) {
        let mut pick_replace = false;
        let mut pick_append = false;
        let has_video = self.record_manager.is_some();

        // 标题行：标题 + 当前片段摘要 + 选择/添加视频入口（系统对话框支持多选）。
        theme::centered_row(ui, 32.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(egui::RichText::new("视频编辑").strong().size(15.0).color(p.text));
            if let Some(m) = &self.record_manager {
                let summary = if m.clips.len() == 1 {
                    m.clips[0]
                        .path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    format!("{} 个片段 · 共 {:.1} 秒", m.clips.len(), m.total_duration())
                };
                ui.label(egui::RichText::new(summary).size(11.0).color(p.text_muted));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if has_video {
                    if theme::accent_button(ui, &mut self.icons, Icon::Plus, "添加视频", p, false)
                        .clicked()
                    {
                        pick_append = true;
                    }
                    if theme::text_button(ui, "更换视频", p, ButtonKind::Ghost).clicked() {
                        pick_replace = true;
                    }
                } else if theme::accent_button(ui, &mut self.icons, Icon::Folder, "选择视频", p, true)
                    .clicked()
                {
                    pick_replace = true;
                }
            });
        });
        ui.add_space(8.0);

        let Some(mut mgr) = self.record_manager.take() else {
            let err = self.video_editor_error.clone();
            theme::glass_card(
                ui,
                p,
                Material::Panel,
                tokens::RADIUS_PANEL as f32,
                egui::Margin::symmetric(16, 14),
                |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.add_space(18.0);
                        let ictx = ui.ctx().clone();
                        let (icon_rect, _) =
                            ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::empty());
                        let spec = p.glass.control_active.clone();
                        glass::paint_glass(ui.painter(), icon_rect, 10.0, &spec);
                        let r = egui::Rect::from_center_size(
                            icon_rect.center(),
                            egui::vec2(18.0, 18.0),
                        );
                        self.icons
                            .image_tinted(&ictx, Icon::Video, 18.0, p.accent)
                            .paint_at(ui, r);
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("选择本地视频开始编辑")
                                .strong()
                                .size(14.0)
                                .color(p.text),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(
                                "支持 MP4 / MOV / AVI / WMV / MKV 等常见格式，可一次多选视频按顺序拼接，并裁剪导出 MP4 或 GIF。",
                            )
                            .size(11.5)
                            .color(p.text_secondary),
                        );
                        ui.add_space(10.0);
                        if theme::accent_button(
                            ui,
                            &mut self.icons,
                            Icon::Folder,
                            "选择视频文件",
                            p,
                            true,
                        )
                        .clicked()
                        {
                            pick_replace = true;
                        }
                        if let Some(err) = &err {
                            ui.add_space(8.0);
                            ui.colored_label(p.danger, format!("载入失败：{err}"));
                        }
                        ui.add_space(16.0);
                    });
                },
            );
            if pick_replace || pick_append {
                self.pick_and_load_videos(ctx, false);
            }
            return;
        };

        let info = mgr.combined_info();
        let dur = mgr.total_duration().max(0.1);
        let clip_count = mgr.clips.len();
        let primary_path = mgr
            .clips
            .first()
            .map(|c| c.path.clone())
            .unwrap_or_default();
        // 播放预览：按帧间隔推进整条时间轴并循环，后台异步抽取当前帧。
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        if mgr.playing {
            mgr.play_time += dt;
            if mgr.play_time >= dur {
                mgr.play_time = 0.0;
            }
            if mgr.preview_req.is_none()
                && mgr.preview_wanted.is_none()
                && (mgr.play_time - mgr.preview_time).abs() >= 0.05
            {
                mgr.request_preview_at(mgr.play_time);
            }
        }
        mgr.poll_preview(ctx);
        mgr.poll_filmstrip(ctx);

        let mut start_export = false;
        let mut open_path: Option<PathBuf> = None;
        let mut reveal_path: Option<PathBuf> = None;
        let export_secs = mgr.total_duration().max(0.0);
        let gif_too_long = export_secs > GIF_MAX_DURATION_SECS + 0.005;

        let mut split_now = false;
        // 预览与文件信息卡片（单列布局，适配设置页右侧内容宽度并可整体滚动）。
        theme::glass_card(
            ui,
            p,
            Material::Panel,
            tokens::RADIUS_PANEL as f32,
            egui::Margin::symmetric(16, 14),
            |ui| {
                ui.set_width(ui.available_width());
                ui.vertical(|ui| {
                    let preview_h = 180.0_f32.min((ui.available_width() * 0.5).max(120.0));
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
                                    .layout(egui::Layout::centered_and_justified(
                                        egui::Direction::TopDown,
                                    )),
                                |ui| {
                                    ui.add(
                                        egui::Image::new(egui::load::SizedTexture::new(
                                            tex.id(),
                                            size,
                                        ))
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
                    // 预览图下方直接放快捷剪辑时间轴（顶部手柄换序 + 片段独立裁剪 + 拖动定位）。
                    ui_quick_trim_strip(ui, p, &mut mgr);
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let playing = mgr.playing;
                        let play_resp = theme::glass_pill(
                            ui,
                            Some(&mut self.icons),
                            Some(if playing { Icon::Stop } else { Icon::Play }),
                            if playing { "暂停预览" } else { "播放预览" },
                            playing,
                            p,
                            28.0,
                        );
                        if play_resp.clicked() {
                            mgr.playing = !mgr.playing;
                            if mgr.playing {
                                if mgr.play_time >= dur - 0.02 {
                                    mgr.play_time = 0.0;
                                }
                                mgr.request_preview_at(mgr.play_time);
                            }
                        }
                        let can_split = mgr.can_split_at_playhead();
                        let split_resp = ui
                            .add_enabled_ui(can_split, |ui| {
                                theme::text_button(ui, "剪断", p, ButtonKind::Secondary)
                            })
                            .inner
                            .on_hover_text(if can_split {
                                "在播放指针处将当前片段剪断为两段"
                            } else {
                                "先把播放指针移到片段内部（距两端至少 0.05 秒）"
                            });
                        if split_resp.clicked() {
                            split_now = true;
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "{:.1}s / {:.1}s",
                                mgr.play_time.clamp(0.0, dur),
                                dur
                            ))
                            .size(10.5)
                            .color(p.text_secondary),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "导出时长 {:.1} 秒",
                                mgr.total_duration().max(0.0)
                            ))
                            .size(10.5)
                            .color(p.text_muted),
                        );
                    });
                    ui.add_space(8.0);
                    if info.width > 0 && info.height > 0 {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                            if clip_count > 1 {
                                theme::badge(
                                    ui,
                                    &format!("{clip_count} 个片段"),
                                    p.accent,
                                    p.accent_soft,
                                );
                            }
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
                        egui::RichText::new(if clip_count > 1 {
                            "拖动片段顶部点阵手柄可整段左右换序（黄/绿边框区分相邻片段）；拖动每个片段两端手柄独立裁剪头尾；将播放指针停在片段内点「剪断」可拆分为两段；拖动缩略图空白处定位预览；GIF 导出最长 30 秒且不包含音轨。"
                        } else {
                            "拖动缩略图两端手柄裁剪头尾；将播放指针停在片段内点「剪断」可拆分为两段；拖动缩略图空白处定位预览；GIF 导出最长 30 秒且不包含音轨。"
                        })
                        .size(10.5)
                        .color(p.text_muted),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        let open_label = if clip_count > 1 { "打开首个片段" } else { "打开原文件" };
                        if theme::text_button(ui, open_label, p, ButtonKind::Ghost).clicked() {
                            open_path = Some(primary_path.clone());
                        }
                        if theme::text_button(ui, "所在文件夹", p, ButtonKind::Ghost).clicked() {
                            reveal_path = Some(primary_path.clone());
                        }
                    });
                });
            },
        );
        ui.add_space(12.0);

        // 导出设置卡片。
        theme::glass_card(
            ui,
            p,
            Material::Panel,
            tokens::RADIUS_PANEL as f32,
            egui::Margin::symmetric(16, 14),
            |ui| {
                ui.set_width(ui.available_width());
                ui.vertical(|ui| {
                    theme::section_header(ui, &mut self.icons, Icon::Download, "导出设置", "", p);
                    ui.add_space(4.0);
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
                            let resp = if fmt == ExportFormat::Gif && gif_too_long {
                                resp.on_hover_text(format!(
                                    "GIF 最长支持 {:.0} 秒，当前导出时长 {:.1} 秒，请先缩短片段范围",
                                    GIF_MAX_DURATION_SECS, export_secs
                                ))
                            } else {
                                resp
                            };
                            if resp.clicked() {
                                mgr.format = fmt;
                            }
                        }
                    });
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
                        ui.add(egui::Slider::new(&mut mgr.gif_fps, 5..=30).show_value(false));
                        ui.label(
                            egui::RichText::new(format!(
                                "画质分档控制调色板颜色数；最长 {:.0} 秒、长边上限 {}px，仅编码变化区域并合并静止帧以减小体积。",
                                GIF_MAX_DURATION_SECS, GIF_MAX_DIMENSION
                            ))
                            .size(10.0)
                            .color(p.text_muted),
                        );
                        if gif_too_long {
                            ui.add_space(2.0);
                            ui.colored_label(
                                p.danger,
                                format!(
                                    "当前导出时长 {:.1} 秒，超过 GIF 最长 {:.0} 秒限制；请拖动片段两端手柄缩短范围或改用 MP4。",
                                    export_secs, GIF_MAX_DURATION_SECS
                                ),
                            );
                        }
                    } else {
                        ui.label(
                            egui::RichText::new(
                                "MP4 保持首段帧率与画幅；画质滑杆调节 H.264 码率，导出码率上限自动跟随原视频，避免裁剪或拼接后体积反而变大。",
                            )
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
                            egui::Checkbox::new(&mut exclude_audio, "原视频无音轨"),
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
                        let label = match (mgr.format, clip_count > 1) {
                            (ExportFormat::Mp4, true) => "合并导出 MP4",
                            (ExportFormat::Mp4, false) => "导出 MP4",
                            (ExportFormat::Gif, true) => "合并导出 GIF",
                            (ExportFormat::Gif, false) => "导出 GIF",
                        };
                        let can_export = !(mgr.format == ExportFormat::Gif && gif_too_long);
                        let resp = theme::accent_button_enabled(
                            ui,
                            &mut self.icons,
                            Icon::Download,
                            label,
                            p,
                            true,
                            can_export,
                        );
                        let resp = if !can_export {
                            resp.on_hover_text(format!(
                                "GIF 最长支持 {:.0} 秒，当前导出时长 {:.1} 秒",
                                GIF_MAX_DURATION_SECS, export_secs
                            ))
                        } else {
                            resp
                        };
                        if resp.clicked() && can_export {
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

        if split_now && mgr.split_at_playhead() {
            let count = mgr.clips.len();
            self.set_status(format!("已在播放指针处剪断为 {count} 个片段"), true);
            mgr.request_preview_at(mgr.play_time);
        }
        let needs_repaint = mgr.playing
            || mgr.preview_req.is_some()
            || mgr.preview_wanted.is_some()
            || mgr.filmstrip_rx.is_some();
        self.record_manager = Some(mgr);
        if needs_repaint {
            ctx.request_repaint_after(Duration::from_millis(33));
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
        if pick_replace {
            self.pick_and_load_videos(ctx, false);
        } else if pick_append {
            self.pick_and_load_videos(ctx, true);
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
        let combined = m.combined_info();
        if let Err(e) = craftools_record::validate_export_options(&combined, &opts) {
            m.error = Some(format!("{e:#}"));
            return;
        }
        let Some(first_path) = m.clips.first().map(|c| c.path.clone()) else {
            m.error = Some("没有可导出的视频".to_string());
            return;
        };
        let dest = craftools_record::default_export_path(&first_path, opts.format);
        let segments = m.export_segments();
        let seg_summary: String = segments
            .iter()
            .map(|s| format!("{:.2}-{:.2}s", s.start_secs, s.end_secs))
            .collect::<Vec<_>>()
            .join(", ");
        m.exporting = true;
        m.error = None;
        m.last_output = None;
        let em = self.emitter.clone();
        craftools_core::log_info!(
            "开始导出视频（{} 段）: {} -> {} ({:?}, segments=[{}], quality={}, fps={}, audio={})",
            segments.len(),
            first_path.display(),
            dest.display(),
            opts.format,
            seg_summary,
            opts.quality,
            opts.gif_fps,
            opts.include_audio
        );
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                craftools_record::export_recording_segments(&segments, &dest, &opts)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filmstrip_cache_evicts_least_recently_used_source_beyond_cap() {
        let mut order = VecDeque::new();
        let a = PathBuf::from("a.mp4");
        let b = PathBuf::from("b.mp4");
        let c = PathBuf::from("c.mp4");
        assert_eq!(filmstrip_lru_touch(&mut order, a.clone(), 2), None);
        assert_eq!(filmstrip_lru_touch(&mut order, b.clone(), 2), None);
        // 重新加载 a 后 b 成为最久未用，再加载 c 应淘汰 b。
        assert_eq!(filmstrip_lru_touch(&mut order, a.clone(), 2), None);
        assert_eq!(filmstrip_lru_touch(&mut order, c, 2), Some(b));
        assert_eq!(order.len(), 2);
    }

    #[test]
    fn playhead_and_trim_handles_share_clamped_timeline_mapping() {
        assert_eq!(timeline_ratio(0.0, 5.0), 0.0);
        assert!((timeline_ratio(2.5, 5.0) - 0.5).abs() < 1e-6);
        assert_eq!(timeline_ratio(5.0, 5.0), 1.0);
        assert_eq!(timeline_ratio(9.0, 5.0), 1.0, "超出时长夹到右端");
        assert_eq!(timeline_ratio(-1.0, 5.0), 0.0, "负时间夹到左端");
        assert_eq!(timeline_ratio(1.0, 0.0), 1.0, "极短时长仍安全");
    }

    #[test]
    fn global_timeline_time_resolves_to_the_right_clip_across_boundaries() {
        let durations = [1.0f32, 2.0, 0.5];
        assert_eq!(locate_timeline_time(&durations, 0.0), Some((0, 0.0)));
        assert_eq!(locate_timeline_time(&durations, 0.5), Some((0, 0.5)));
        // 恰好落在片段交界处时归入下一个片段。
        assert_eq!(locate_timeline_time(&durations, 1.0), Some((1, 0.0)));
        assert_eq!(locate_timeline_time(&durations, 2.5), Some((1, 1.5)));
        assert_eq!(locate_timeline_time(&durations, 3.0), Some((2, 0.0)));
        assert_eq!(locate_timeline_time(&durations, 3.25), Some((2, 0.25)));
        // 超出总时长夹到最后一个片段末尾，负数夹到开头。
        assert_eq!(locate_timeline_time(&durations, 99.0), Some((2, 0.5)));
        assert_eq!(locate_timeline_time(&durations, -1.0), Some((0, 0.0)));
        // 零时长片段不占用时间轴。
        assert_eq!(locate_timeline_time(&[0.0, 1.0], 0.0), Some((1, 0.0)));
        assert_eq!(locate_timeline_time(&[], 0.0), None);
    }

    fn dummy_clip(name: &str, dur: f32) -> VideoClip {
        VideoClip::new(
            PathBuf::from(name),
            MediaInfo {
                width: 320,
                height: 180,
                duration_secs: dur,
                fps: 30.0,
                has_audio: false,
            },
        )
    }

    #[test]
    fn segment_spans_split_width_by_effective_duration_and_fill_the_track() {
        let spans = segment_x_spans(10.0, 100.0, &[1.0, 3.0]);
        assert_eq!(spans.len(), 2);
        assert!((spans[0].0 - 10.0).abs() < 1e-4);
        assert!((spans[0].1 - 35.0).abs() < 1e-4);
        assert!((spans[1].0 - 35.0).abs() < 1e-4);
        assert!((spans[1].1 - 110.0).abs() < 1e-4, "last segment reaches right edge");
        assert!(segment_x_spans(0.0, 0.0, &[1.0]).is_empty());
        assert!(segment_x_spans(0.0, 100.0, &[]).is_empty());
    }

    #[test]
    fn splitting_at_playhead_creates_two_independently_trimmed_segments_on_same_source() {
        let mut mgr = RecordManagerState::new(vec![dummy_clip("a.mp4", 4.0)]);
        mgr.play_time = 1.5;
        assert!(mgr.can_split_at_playhead());
        assert!(mgr.split_at_playhead());
        assert_eq!(mgr.clips.len(), 2);
        assert_eq!(mgr.clips[0].path, PathBuf::from("a.mp4"));
        assert_eq!(mgr.clips[1].path, PathBuf::from("a.mp4"));
        assert_ne!(mgr.clips[0].id, mgr.clips[1].id);
        assert!((mgr.clips[0].source_in - 0.0).abs() < 1e-4);
        assert!((mgr.clips[0].source_out - 1.5).abs() < 1e-4);
        assert!((mgr.clips[1].source_in - 1.5).abs() < 1e-4);
        assert!((mgr.clips[1].source_out - 4.0).abs() < 1e-4);
        assert!((mgr.total_duration() - 4.0).abs() < 1e-4);
        // 剪断点仍解析到同一源时间，不因拆段跳帧。
        assert_eq!(mgr.resolve_time(1.5), Some((PathBuf::from("a.mp4"), 1.5)));

        // 距片段边缘太近时拒绝剪断。
        let mut edge = RecordManagerState::new(vec![dummy_clip("b.mp4", 2.0)]);
        edge.play_time = 0.01;
        assert!(!edge.can_split_at_playhead());
        assert!(!edge.split_at_playhead());
        assert_eq!(edge.clips.len(), 1);
    }

    #[test]
    fn independent_trim_ranges_map_to_source_times_without_crossing_segment_boundaries() {
        let mut a = dummy_clip("a.mp4", 5.0);
        a.source_in = 1.0;
        a.source_out = 2.5; // 有效 1.5s
        let mut b = dummy_clip("b.mp4", 4.0);
        b.source_in = 0.5;
        b.source_out = 2.0; // 有效 1.5s
        let mgr = RecordManagerState::new(vec![a, b]);
        assert!((mgr.total_duration() - 3.0).abs() < 1e-4);
        assert_eq!(mgr.resolve_time(0.0), Some((PathBuf::from("a.mp4"), 1.0)));
        assert_eq!(mgr.resolve_time(1.0), Some((PathBuf::from("a.mp4"), 2.0)));
        assert_eq!(mgr.resolve_time(1.5), Some((PathBuf::from("b.mp4"), 0.5)));
        let (path, t) = mgr.resolve_time(2.5).unwrap();
        assert_eq!(path, PathBuf::from("b.mp4"));
        assert!((t - 1.5).abs() < 1e-4);
        // 导出规格保留每段独立范围，顺序与时间轴一致。
        let segs = mgr.export_segments();
        assert_eq!(segs.len(), 2);
        assert_eq!((segs[0].start_secs, segs[0].end_secs), (1.0, 2.5));
        assert_eq!((segs[1].start_secs, segs[1].end_secs), (0.5, 2.0));
    }

    #[test]
    fn splitting_a_trimmed_segment_preserves_each_half_range() {
        let mut clip = dummy_clip("a.mp4", 10.0);
        clip.source_in = 2.0;
        clip.source_out = 6.0;
        let mut mgr = RecordManagerState::new(vec![clip]);
        mgr.play_time = 1.5; // 全局 1.5s → 源 3.5s
        assert!(mgr.split_at_playhead());
        assert_eq!(mgr.clips.len(), 2);
        assert_eq!((mgr.clips[0].source_in, mgr.clips[0].source_out), (2.0, 3.5));
        assert_eq!((mgr.clips[1].source_in, mgr.clips[1].source_out), (3.5, 6.0));
        assert!((mgr.total_duration() - 4.0).abs() < 1e-4);
    }
}
