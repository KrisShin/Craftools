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
use craftools_record::{ExportFormat, ExportOptions, ExportSegment, MediaInfo};
use craftools_ui::BgraImage;

use crate::app::CraftoolsApp;
use crate::hotkeys::AppEvent;

/// 胶片条每个源视频按整段时长采样帧数。
const FILMSTRIP_SAMPLES: usize = 10;
/// 片段最短有效时长：裁剪与剪断都不能产生更短的片段。
const MIN_SEGMENT_SECS: f32 = 0.05;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 90;
/// 胶片条缩略图缓存最多保留的源视频数：每源 10 张 160×90 BGRA 缩略图约 0.56 MB，
/// 长时间连续追加大量源视频时按最近最少使用淘汰，避免内存无上限增长。
const FILMSTRIP_CACHE_MAX_SOURCES: usize = 32;
static NEXT_CLIP_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

type FrameResult = Result<(u32, u32, Vec<u8>), String>;
type FrameReceiver = Receiver<FrameResult>;
type FilmstripResult = Vec<(PathBuf, Vec<BgraImage>)>;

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
    pub preview: Option<BgraImage>,
    pub preview_time: f32,
    preview_req: Option<(f32, FrameReceiver)>,
    preview_wanted: Option<f32>,
    pub(crate) filmstrips: HashMap<PathBuf, Vec<BgraImage>>,
    filmstrip_order: VecDeque<PathBuf>,
    filmstrip_rx: Option<Receiver<FilmstripResult>>,
    filmstrip_pending: Vec<PathBuf>,
    pub playing: bool,
    pub play_time: f32,
}

fn next_image_id() -> u64 {
    NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed)
}

/// 将抽帧器输出的 BGRA 字节包装为带唯一 id 的只读快照；尺寸/长度非法时返回 None。
fn bgra_image(w: u32, h: u32, bgra: &[u8]) -> Option<BgraImage> {
    let need = w as usize * h as usize * 4;
    if w == 0 || h == 0 || bgra.len() < need {
        None
    } else {
        BgraImage::new(next_image_id(), w, h, bgra[..need].to_vec())
    }
}

/// 下采样为 160×90 内的缩略图 BGRA 快照（供原生胶片条绘制）。
fn frame_to_thumbnail(w: u32, h: u32, bgra: &[u8]) -> Option<BgraImage> {
    let need = w as usize * h as usize * 4;
    if w == 0 || h == 0 || bgra.len() < need {
        return None;
    }
    let scale = (THUMB_MAX_W as f32 / w as f32)
        .min(THUMB_MAX_H as f32 / h as f32)
        .min(1.0);
    let tw = ((w as f32 * scale).round() as u32).max(1);
    let th = ((h as f32 * scale).round() as u32).max(1);
    let mut out = Vec::with_capacity((tw * th * 4) as usize);
    for y in 0..th {
        let sy = (((y as f32 + 0.5) * h as f32 / th as f32) as u32).min(h - 1);
        for x in 0..tw {
            let sx = (((x as f32 + 0.5) * w as f32 / tw as f32) as u32).min(w - 1);
            let i = ((sy * w + sx) * 4) as usize;
            out.extend_from_slice(&bgra[i..i + 4]);
        }
    }
    BgraImage::new(next_image_id(), tw, th, out)
}

fn placeholder_thumbnail() -> BgraImage {
    // 深色 42,46,58 → BGRA。
    BgraImage::new(next_image_id(), 1, 1, vec![58, 46, 42, 255]).expect("1x1 占位图恒合法")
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
#[cfg(test)]
fn timeline_ratio(t: f32, dur: f32) -> f32 {
    (t.clamp(0.0, dur.max(0.1)) / dur.max(0.1)).clamp(0.0, 1.0)
}

/// 按各片段有效时长比例计算其在时间轴条内的水平范围（左、右坐标）；总宽固定，
/// 最后一个片段贴齐右边界以消除浮点累积误差。
#[cfg(test)]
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
            preview: None,
            preview_time: -1.0,
            preview_req: None,
            preview_wanted: None,
            filmstrips: HashMap::new(),
            filmstrip_order: VecDeque::new(),
            filmstrip_rx: None,
            filmstrip_pending: Vec::new(),
            playing: false,
            play_time: 0.0,
        }
    }

    /// 时间轴总时长：各片段自身裁剪后的有效时长之和。
    pub(crate) fn total_duration(&self) -> f32 {
        self.clips.iter().map(|c| c.effective_duration()).sum()
    }

    /// 合并后的媒体信息：画幅/帧率取首个片段，时长求和（按各段裁剪后时长），音轨取是否存在。
    pub(crate) fn combined_info(&self) -> MediaInfo {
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
    pub(crate) fn can_split_at_playhead(&self) -> bool {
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
    pub(crate) fn split_at_playhead(&mut self) -> bool {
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

    /// 更新单个片段的独立裁剪范围（由原生时间轴拖拽上报），返回是否有变化。
    pub(crate) fn apply_trim(&mut self, clip_id: u64, source_in: f32, source_out: f32) -> bool {
        let Some(clip) = self.clips.iter_mut().find(|c| c.id == clip_id) else {
            return false;
        };
        let max_dur = clip.info.duration_secs.max(0.0);
        let new_in = source_in.clamp(0.0, max_dur);
        let new_out = source_out.clamp(new_in, max_dur.max(new_in));
        if (clip.source_in - new_in).abs() <= 0.0005 && (clip.source_out - new_out).abs() <= 0.0005 {
            return false;
        }
        clip.source_in = new_in;
        clip.source_out = new_out;
        let dur = self.total_duration().max(0.0);
        self.play_time = self.play_time.clamp(0.0, dur);
        self.request_preview_at(self.play_time);
        true
    }

    /// 将指定片段移动到新的时间轴索引（由时间轴顶部拖拽换序上报），返回是否发生变化。
    pub(crate) fn move_clip(&mut self, clip_id: u64, index: usize) -> bool {
        let Some(from) = self.clips.iter().position(|c| c.id == clip_id) else {
            return false;
        };
        if self.clips.is_empty() {
            return false;
        }
        let to = index.min(self.clips.len() - 1);
        if from == to {
            return false;
        }
        let clip = self.clips.remove(from);
        self.clips.insert(to, clip);
        self.refresh_after_playlist_change();
        true
    }

    /// 片段顺序/数量变化后：夹紧播放位置、重新抽当前预览帧并补齐缺失缩略图。
    pub(crate) fn refresh_after_playlist_change(&mut self) {
        let dur = self.total_duration().max(0.1);
        self.play_time = self.play_time.clamp(0.0, dur);
        self.preview_req = None;
        self.preview_wanted = None;
        self.preview = None;
        self.preview_time = -1.0;
        self.load_preview(self.play_time);
        self.start_filmstrip();
    }

    fn load_preview(&mut self, time: f32) {
        let Some((path, local)) = self.resolve_time(time) else {
            self.preview = None;
            self.preview_time = -1.0;
            return;
        };
        match craftools_record::extract_frame(&path, local) {
            Ok((w, h, bgra)) => {
                if let Some(img) = bgra_image(w, h, &bgra) {
                    self.preview = Some(img);
                    self.preview_time = time;
                }
            }
            Err(_) => {
                self.preview = None;
                self.preview_time = -1.0;
            }
        }
    }

    pub(crate) fn request_preview_at(&mut self, time: f32) {
        let dur = self.total_duration().max(0.1);
        self.preview_wanted = Some(time.clamp(0.0, dur));
    }

    fn poll_preview(&mut self) {
        if let Some((time, rx)) = self.preview_req.take() {
            match rx.try_recv() {
                Ok(Ok((w, h, bgra))) => {
                    if let Some(img) = bgra_image(w, h, &bgra) {
                        self.preview = Some(img);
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
        // 丢弃已不在时间轴上的源视频缩略图，避免替换/追加大量视频后缓存持续增长。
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
    }

    fn poll_filmstrip(&mut self) {
        if let Some(rx) = self.filmstrip_rx.take() {
            match rx.try_recv() {
                Ok(results) => {
                    for (path, imgs) in results {
                        self.filmstrips.insert(path.clone(), imgs);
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

    /// 推进播放时钟并收取异步抽帧/缩略图结果；由应用主循环在设置窗口可见时每帧调用。
    pub(crate) fn tick(&mut self, dt: f32) -> bool {
        let before_preview = self.preview.as_ref().map(|i| i.id);
        let before_preview_time = self.preview_time;
        let before_play = self.play_time;
        let before_film: usize = self.filmstrips.values().map(|v| v.len()).sum();
        let dur = self.total_duration().max(0.1);
        if self.playing {
            self.play_time += dt.clamp(0.0, 0.1);
            if self.play_time >= dur {
                self.play_time = 0.0;
            }
            if self.preview_req.is_none()
                && self.preview_wanted.is_none()
                && (self.play_time - self.preview_time).abs() >= 0.05
            {
                self.request_preview_at(self.play_time);
            }
        }
        self.poll_preview();
        self.poll_filmstrip();
        let after_film: usize = self.filmstrips.values().map(|v| v.len()).sum();
        before_preview != self.preview.as_ref().map(|i| i.id)
            || (before_preview_time - self.preview_time).abs() > 1e-6
            || (before_play - self.play_time).abs() > 1e-6
            || before_film != after_film
    }

    /// 是否仍有播放/抽帧/缩略图任务在进行（决定是否需要继续以 33ms 节奏唤醒主循环）。
    pub(crate) fn busy(&self) -> bool {
        self.playing
            || self.preview_req.is_some()
            || self.preview_wanted.is_some()
            || self.filmstrip_rx.is_some()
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
            let video_name: Vec<u16> = craftools_core::i18n::translate("视频文件")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let video_spec: Vec<u16> = "*.mp4;*.m4v;*.mov;*.avi;*.wmv;*.mkv;*.webm;*.3gp"
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let all_name: Vec<u16> = craftools_core::i18n::translate("所有文件")
                .encode_utf16()
                .chain(Some(0))
                .collect();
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
            let title = HSTRING::from(
                craftools_core::i18n::translate("选择要编辑的视频（可多选拼接）").as_ref(),
            );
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
        state.load_preview(0.0);
        state.start_filmstrip();
        self.record_manager = Some(state);
        self.video_editor_error = None;
        self.settings_tab = crate::settings::SettingsTab::VideoEditor;
        self.settings_tab_nonce = self.settings_tab_nonce.wrapping_add(1);
        self.open_settings();
        self.show_window();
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
                m.refresh_after_playlist_change();
                self.video_editor_error = None;
            } else {
                let mut state = RecordManagerState::new(loaded);
                state.load_preview(0.0);
                state.start_filmstrip();
                self.record_manager = Some(state);
                self.video_editor_error = None;
            }
        } else {
            let mut state = RecordManagerState::new(loaded);
            state.load_preview(0.0);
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

    pub(crate) fn pick_and_load_videos(&mut self, append: bool) {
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
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(true);
        }
        let paths = pick_video_files(&start_dir);
        if let Some(handle) = &self.settings_window {
            handle.bridge.set_modal(false);
        }
        if paths.is_empty() {
            return;
        }
        let _ = self.load_videos_for_editing(paths, append);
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

    pub(crate) fn start_record_export(&mut self) {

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
