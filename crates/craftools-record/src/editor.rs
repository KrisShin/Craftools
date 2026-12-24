//! 录屏导出：Media Foundation SourceReader 解码 → 裁剪/重编码 MP4 或 GIF。
//!
//! 设计取舍：
//! - MP4 导出走「解码视频/音频 → 重新编码」而非流复制，这样裁剪起点不依赖关键帧、
//!   可重设导出画质，并可选择排除音轨（只写视频流）。
//! - GIF 导出以视频帧按目标帧率抽帧，交给 [`crate::gif::GifWriter`] 写成差分帧 GIF：
//!   画质滑杆映射到调色板颜色数分档（16/32/64/128/256）和变化判定容差，长边超过
//!   1280px 时等比缩小；最长只支持 30 秒，超出直接拒绝，避免导出体积失控。
//! - 所有 Media Foundation 调用都在独立工作线程内初始化 MTA；调用方不要在 UI 线程直接导出。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{GUID, Interface, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToUInt64;

use crate::encoder::{bitrate_bps, AudioConfig, VideoEncoder, TICKS_PER_SEC};
use crate::init_thread_mf;

/// 导出格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Mp4,
    Gif,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Mp4 => "mp4",
            ExportFormat::Gif => "gif",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Mp4 => "MP4 视频",
            ExportFormat::Gif => "GIF 动图",
        }
    }
}

/// GIF 导出允许的最长裁剪时长（秒）。
pub const GIF_MAX_DURATION_SECS: f32 = 30.0;

/// GIF 导出长边上限（像素）；超出时等比缩小，控制超大录屏的动图体积。
pub const GIF_MAX_DIMENSION: u32 = 1280;

/// 导出目标视频码率相对源视频实际码率的上限比例。
///
/// 源文件已经过 H.264 压缩，重编码时把目标码率抬到源码率之上只会让文件更大而不会
/// 带来真实画质提升；留 15% 余量抵消 SinkWriter 码率控制的上浮和容器/音轨开销，
/// 保证裁剪后的导出文件不会反而大于原视频。
const MP4_SOURCE_BITRATE_CAP_RATIO: f64 = 0.85;

/// 估算源视频的实际视频码率（bpp）：按文件大小/时长扣除音轨占用。
/// 读不到文件大小或时长无效时返回 None，回退到按 quality 直接映射码率。
fn estimate_source_video_bitrate_bps(source: &Path, info: &MediaInfo) -> Option<u32> {
    let len = std::fs::metadata(source).ok()?.len();
    if len == 0 || info.duration_secs <= 0.05 {
        return None;
    }
    let total_bps = len as f64 * 8.0 / info.duration_secs as f64;
    let audio_bps = if info.has_audio { 96_000.0 } else { 0.0 };
    let video_bps = total_bps - audio_bps;
    if video_bps < 100_000.0 {
        None
    } else {
        Some(video_bps.round() as u32)
    }
}

/// 在不超过 `cap_bps` 的前提下取尽量高的画质档位（1..=quality）。
fn cap_quality_to_bitrate(
    width: u32,
    height: u32,
    fps: u32,
    quality: u8,
    cap_bps: u32,
) -> u8 {
    let quality = quality.clamp(1, 100);
    if bitrate_bps(width, height, fps, quality) <= cap_bps {
        return quality;
    }
    (1..quality)
        .rev()
        .find(|&q| bitrate_bps(width, height, fps, q) <= cap_bps)
        .unwrap_or(1)
}

/// 录屏文件元信息（用于管理页面展示与导出范围约束）。
#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    pub duration_secs: f32,
    pub fps: f32,
    pub has_audio: bool,
}

/// 导出参数：裁剪范围（秒）、导出画质（0..=100）、GIF 帧率、是否保留音轨。
#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub start_secs: f32,
    pub end_secs: f32,
    pub quality: u8,
    pub gif_fps: u32,
    pub include_audio: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Mp4,
            start_secs: 0.0,
            end_secs: 0.0,
            quality: 75,
            gif_fps: 12,
            include_audio: true,
        }
    }
}

const GUID_NULL: GUID = GUID::from_u128(0);

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// 打开带视频处理能力的 SourceReader。
fn open_reader(path: &Path) -> Result<IMFSourceReader> {
    let mut attrs = None;
    unsafe { MFCreateAttributes(&mut attrs, 1) }.context("MFCreateAttributes 失败")?;
    let attrs = attrs.context("MFCreateAttributes 未返回属性表")?;
    unsafe {
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .context("启用 MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING 失败")?;
    }
    let wide = wide_path(path);
    unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs) }
        .with_context(|| format!("打开录屏文件失败: {}", path.display()))
}

fn stream_index(c: MF_SOURCE_READER_CONSTANTS) -> u32 {
    c.0 as u32
}

/// 把视频流输出类型设为 RGB32，返回 (宽, 高, 默认 stride)。
fn configure_video_output(reader: &IMFSourceReader) -> Result<(u32, u32, i32)> {
    let out = unsafe { MFCreateMediaType() }.context("MFCreateMediaType 失败")?;
    unsafe {
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .context("设置视频主类型失败")?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
            .context("设置 RGB32 子类型失败")?;
        reader
            .SetCurrentMediaType(stream_index(MF_SOURCE_READER_FIRST_VIDEO_STREAM), None, &out)
            .context("设置视频流输出格式(RGB32)失败")?;
    }
    let cur = unsafe {
        reader.GetCurrentMediaType(stream_index(MF_SOURCE_READER_FIRST_VIDEO_STREAM))
    }
    .context("读取当前视频格式失败")?;
    let size = unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE) }.context("读取视频尺寸失败")?;
    let width = (size >> 32) as u32;
    let height = (size & 0xFFFF_FFFF) as u32;
    if width < 2 || height < 2 {
        bail!("视频尺寸无效: {width}x{height}");
    }
    let stride = unsafe { cur.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or((width * 4) as i32);
    Ok((width, height, stride))
}

/// 探测录屏文件尺寸、时长、帧率与是否含音轨。
pub fn probe(path: &Path) -> Result<MediaInfo> {
    let path = path.to_path_buf();
    let join = std::thread::Builder::new()
        .name("craftools-probe".to_string())
        .spawn(move || probe_inner(&path))
        .context("启动探测线程失败")?;
    join.join().map_err(|_| anyhow!("探测线程异常退出"))?
}

fn probe_inner(path: &Path) -> Result<MediaInfo> {
    let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
    let reader = open_reader(path)?;
    let native = unsafe {
        reader.GetNativeMediaType(stream_index(MF_SOURCE_READER_FIRST_VIDEO_STREAM), 0)
    }
    .context("读取视频流媒体类型失败（不是有效的视频文件？）")?;
    let size = unsafe { native.GetUINT64(&MF_MT_FRAME_SIZE) }.context("读取视频尺寸失败")?;
    let width = (size >> 32) as u32;
    let height = (size & 0xFFFF_FFFF) as u32;
    let fps = unsafe { native.GetUINT64(&MF_MT_FRAME_RATE) }
        .ok()
        .map(|v| {
            let num = (v >> 32) as f32;
            let den = (v & 0xFFFF_FFFF) as f32;
            if den > 0.0 && num > 0.0 { num / den } else { 30.0 }
        })
        .unwrap_or(30.0);
    let duration_secs = unsafe {
        reader.GetPresentationAttribute(
            stream_index(MF_SOURCE_READER_MEDIASOURCE),
            &MF_PD_DURATION,
        )
        .ok()
        .and_then(|pv| PropVariantToUInt64(&pv).ok())
        .map(|ticks| ticks as f32 / TICKS_PER_SEC as f32)
        .unwrap_or(0.0)
    };
    let has_audio = unsafe {
        reader
            .GetNativeMediaType(stream_index(MF_SOURCE_READER_FIRST_AUDIO_STREAM), 0)
            .is_ok()
    };
    Ok(MediaInfo {
        width,
        height,
        duration_secs,
        fps,
        has_audio,
    })
}

/// 查询 IMFMediaBuffer 的真实 2D 跨距（含对齐填充与方向）。
/// Video Processor 输出 RGB32 时，`MF_MT_DEFAULT_STRIDE` 仍报告可见宽度 * 4，而缓冲
/// 实际按 16 像素对齐的宽高分配（例如 770×442 实际为 784×448、跨距 3136），
/// 仅靠缓冲长度推算在带对齐填充行时会失效。优先用 IMF2DBuffer::Lock2D 读取真实 pitch。
fn query_2d_pitch(buf: &IMFMediaBuffer) -> Option<i32> {
    let buf2d: IMF2DBuffer = buf.cast().ok()?;
    let mut scanline0: *mut u8 = std::ptr::null_mut();
    let mut pitch = 0i32;
    unsafe { buf2d.Lock2D(&mut scanline0, &mut pitch) }.ok()?;
    let _ = unsafe { buf2d.Unlock2D() };
    if pitch == 0 || scanline0.is_null() {
        None
    } else {
        Some(pitch)
    }
}

/// 把 IMFSample 里的 RGB32 缓冲整理为自上而下 BGRA。
fn sample_to_bgra(sample: &IMFSample, width: u32, height: u32, stride: i32) -> Result<Vec<u8>> {
    let buf = unsafe { sample.ConvertToContiguousBuffer() }.context("ConvertToContiguousBuffer 失败")?;
    // 先查询真实 2D pitch，再以 Lock 取连续内存；避免缓冲带对齐填充行时按紧凑跨距错位。
    let actual_stride = query_2d_pitch(&buf).unwrap_or(stride);
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len: u32 = 0;
    unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.context("IMFMediaBuffer::Lock 失败")?;
    if ptr.is_null() {
        let _ = unsafe { buf.Unlock() };
        bail!("IMFMediaBuffer 空指针");
    }
    let data = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let result = normalize_bgra(data, width, height, actual_stride);
    unsafe {
        let _ = buf.Unlock();
    }
    result
}

/// 把带 stride 的 RGB32 缓冲复制为紧凑的自上而下 BGRA。
fn normalize_bgra(data: &[u8], width: u32, height: u32, stride: i32) -> Result<Vec<u8>> {
    let row_bytes = width as usize * 4;
    let h = height as usize;
    let total = row_bytes * h;
    if data.len() < total {
        bail!("视频帧缓冲过小: {} < {}", data.len(), total);
    }
    if h == 0 {
        return Ok(Vec::new());
    }
    let reported_abs = stride.unsigned_abs() as usize;
    let reported_ok = reported_abs >= row_bytes
        && reported_abs.is_multiple_of(4)
        && reported_abs.saturating_mul(h) <= data.len();
    let inferred = if data.len().is_multiple_of(h) { data.len() / h } else { 0 };
    // 宽度或高度不是 16 倍数时，Video Processor 常按 16 对齐分配缓冲（如 770×442
    // 实存 784×448），且宽高都补齐，缓冲长度可能不是 h 的整数倍而是对齐高度的整数倍。
    // 因此在长度不能直接除以 h 时，再搜索能整除缓冲长度、且只多出少量对齐行的行跨距；
    // 优先于媒体类型上的紧凑报告值，避免每行错位造成斜纹花屏。
    let max_stride = (data.len() / h).min(row_bytes.saturating_add(4096));
    let aligned_rows_stride = (row_bytes..=max_stride)
        .find(|&s| {
            s % 4 == 0
                && s * h <= data.len()
                && data.len().is_multiple_of(s)
                && {
                    let rows = data.len() / s;
                    rows >= h && rows - h <= 64
                }
        })
        .unwrap_or(0);
    let min_inferred = if reported_ok { reported_abs } else { row_bytes };
    let inferred_ok = (inferred >= min_inferred
        && inferred % 4 == 0
        && inferred <= row_bytes.saturating_add(4096))
        || (aligned_rows_stride >= min_inferred && aligned_rows_stride >= row_bytes);
    let abs_stride = if inferred_ok {
        if aligned_rows_stride >= min_inferred && aligned_rows_stride >= row_bytes {
            aligned_rows_stride
        } else {
            inferred
        }
    } else if reported_ok {
        reported_abs
    } else {
        row_bytes
    };
    // 负 stride 表示自下而上（bottom-up），即使没有行填充也必须逐行翻转；
    // stride=0 按自上而下处理（仅当缓冲长度表明存在行填充时才会走逐行复制）。
    let top_down = stride >= 0;
    if top_down && abs_stride == row_bytes {
        return Ok(data[..total].to_vec());
    }
    let mut out = vec![0u8; total];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src = src_y * abs_stride;
        if src + row_bytes > data.len() {
            return Ok(data[..total].to_vec());
        }
        let dst = y * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&data[src..src + row_bytes]);
    }
    Ok(out)
}

/// 抽取指定时间点的一帧（自上而下 BGRA），用于管理页面预览图。
pub fn extract_frame(path: &Path, time_secs: f32) -> Result<(u32, u32, Vec<u8>)> {
    let path = path.to_path_buf();
    let join = std::thread::Builder::new()
        .name("craftools-frame".to_string())
        .spawn(move || extract_frame_inner(&path, time_secs))
        .context("启动抽帧线程失败")?;
    join.join().map_err(|_| anyhow!("抽帧线程异常退出"))?
}

fn extract_frame_inner(path: &Path, time_secs: f32) -> Result<(u32, u32, Vec<u8>)> {
    let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
    let reader = open_reader(path)?;
    let (width, height, stride) = configure_video_output(&reader)?;
    let target_ticks = (time_secs.max(0.0) as f64 * TICKS_PER_SEC as f64) as u64;
    if target_ticks > 0 {
        let pos = windows::core::PROPVARIANT::from(target_ticks as i64);
        unsafe { reader.SetCurrentPosition(&GUID_NULL, &pos) }.context("视频定位失败")?;
    }
    let mut fallback: Option<Vec<u8>> = None;
    loop {
        let mut actual = 0u32;
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        unsafe {
            reader.ReadSample(
                stream_index(MF_SOURCE_READER_FIRST_VIDEO_STREAM),
                0,
                Some(&mut actual),
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )
        }
        .context("读取视频帧失败")?;
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            break;
        }
        let Some(sample) = sample else {
            continue;
        };
        let bgra = sample_to_bgra(&sample, width, height, stride)?;
        if ts + TICKS_PER_SEC / 30 >= target_ticks as i64 {
            return Ok((width, height, bgra));
        }
        fallback = Some(bgra);
    }
    fallback
        .map(|bgra| (width, height, bgra))
        .ok_or_else(|| anyhow!("无法从文件中解码出视频帧"))
}

/// 导出输出路径：与源文件同目录，附加 `_clip` 后缀并避免覆盖已有文件。
pub fn default_export_path(source: &Path, format: ExportFormat) -> PathBuf {
    let dir = source.parent().unwrap_or_else(|| Path::new("."));
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Record".to_string());
    let ext = format.extension();
    let mut candidate = dir.join(format!("{stem}_clip.{ext}"));
    let mut n = 1u32;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}_clip_{n}.{ext}"));
        n += 1;
    }
    candidate
}

/// 校验导出参数是否满足格式约束（目前只限制 GIF 最长 30 秒）。
pub fn validate_export_options(info: &MediaInfo, opts: &ExportOptions) -> Result<()> {
    if opts.format != ExportFormat::Gif {
        return Ok(());
    }
    let (start_ticks, end_ticks) = trim_range(info, opts);
    let secs = (end_ticks - start_ticks).max(0) as f64 / TICKS_PER_SEC as f64;
    if secs > GIF_MAX_DURATION_SECS as f64 + 0.005 {
        bail!(
            "GIF 导出最长支持 {:.0} 秒，当前裁剪范围 {:.1} 秒，请缩短裁剪范围或改用 MP4 导出",
            GIF_MAX_DURATION_SECS,
            secs
        );
    }
    Ok(())
}

/// 单个待导出片段及其独立的源时间范围（秒）。`end_secs <= 0` 或超过源时长时取到源结尾；
/// 多个片段按传入顺序首尾拼接，每段只保留自身范围。
#[derive(Clone, Debug)]
pub struct ExportSegment {
    pub path: PathBuf,
    pub start_secs: f32,
    pub end_secs: f32,
}

/// 拼接导出的单个视频源（路径 + 探测到的媒体信息 + 独立源裁剪范围）。
#[derive(Clone, Debug)]
struct ExportClip {
    path: PathBuf,
    info: MediaInfo,
    /// 源时间轴上的起点（秒），0 表示从头。
    source_start_secs: f32,
    /// 源时间轴上的终点（秒），<= 0 表示到源结尾。
    source_end_secs: f32,
}

/// 计算片段在源时间轴上的有效裁剪区间（100ns 时间单位），夹紧到源时长。
fn clip_source_range(clip: &ExportClip) -> (i64, i64) {
    let dur = clip.info.duration_secs.max(0.0) as f64;
    let start = (clip.source_start_secs as f64).clamp(0.0, dur);
    let end = if clip.source_end_secs <= 0.0 {
        dur
    } else {
        (clip.source_end_secs as f64).clamp(0.0, dur)
    };
    let start_t = (start * TICKS_PER_SEC as f64) as i64;
    let mut end_t = (end * TICKS_PER_SEC as f64) as i64;
    if end_t < start_t {
        end_t = start_t;
    }
    (start_t, end_t)
}

/// 拼接时间轴上某个片段与裁剪区间的交集及输出偏移（100ns 时间单位）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipPlan {
    index: usize,
    local_start: i64,
    local_end: i64,
    timeline_offset: i64,
}

fn combined_media_info(clips: &[ExportClip]) -> MediaInfo {
    let first = clips.first().map(|c| &c.info);
    let duration_secs: f64 = clips
        .iter()
        .map(|c| {
            let (start, end) = clip_source_range(c);
            (end - start).max(0) as f64 / TICKS_PER_SEC as f64
        })
        .sum();
    let duration_secs = duration_secs as f32;
    MediaInfo {
        width: first.map(|i| i.width).unwrap_or(0),
        height: first.map(|i| i.height).unwrap_or(0),
        duration_secs,
        fps: first.map(|i| i.fps).unwrap_or(30.0),
        has_audio: clips.iter().any(|c| c.info.has_audio),
    }
}

/// 按导出裁剪范围把多个片段映射为顺序输出的计划：每个片段先应用自身独立源范围，
/// 再与全局裁剪范围求交集；片段映射到输出时间轴上的连续偏移，保证声音/画面跨片段同步。
fn plan_clips(clips: &[ExportClip], opts: &ExportOptions) -> Vec<ClipPlan> {
    let combined = combined_media_info(clips);
    let (start, end) = trim_range(&combined, opts);
    let mut cursor = 0i64;
    let mut offset = 0i64;
    let mut plans = Vec::new();
    for (index, clip) in clips.iter().enumerate() {
        let (source_start, source_end) = clip_source_range(clip);
        let dur_ticks = (source_end - source_start).max(0);
        let clip_start = cursor;
        let clip_end = cursor + dur_ticks;
        let overlap_start = start.max(clip_start);
        let overlap_end = end.min(clip_end);
        if overlap_end > overlap_start {
            let local_start = source_start + (overlap_start - clip_start);
            let local_end = source_start + (overlap_end - clip_start);
            plans.push(ClipPlan {
                index,
                local_start,
                local_end,
                timeline_offset: offset,
            });
            offset += local_end - local_start;
        }
        cursor = clip_end;
    }
    plans
}

/// 估算参与导出片段的源视频码率上限（按各片段输出时长加权，逐段扣音轨），
/// 同一源被剪断成多段时不会重复统计整文件体积。
fn estimate_clips_source_video_bitrate_bps(
    clips: &[ExportClip],
    plans: &[ClipPlan],
) -> Option<u32> {
    let mut weighted = 0f64;
    let mut total_dur = 0f64;
    for plan in plans {
        let clip = &clips[plan.index];
        let bps = estimate_source_video_bitrate_bps(&clip.path, &clip.info)? as f64;
        let dur = (plan.local_end - plan.local_start).max(0) as f64 / TICKS_PER_SEC as f64;
        if dur <= 0.0 {
            continue;
        }
        weighted += bps * dur;
        total_dur += dur;
    }
    if total_dur <= 0.05 || weighted <= 0.0 {
        return None;
    }
    Some((weighted / total_dur).round() as u32)
}

/// 把 reader 的音频流设为 PCM 16-bit 输出并返回源格式；失败时禁用音频流返回 None。
fn setup_audio_pcm(reader: &IMFSourceReader) -> Result<Option<AudioConfig>> {
    let audio_idx = stream_index(MF_SOURCE_READER_FIRST_AUDIO_STREAM);
    let setup = (|| -> Result<AudioConfig> {
        let mt = unsafe { MFCreateMediaType() }.context("MFCreateMediaType(audio) 失败")?;
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .context("设置音频主类型失败")?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .context("设置 PCM 子类型失败")?;
            reader
                .SetCurrentMediaType(audio_idx, None, &mt)
                .context("设置音频输出格式(PCM)失败")?;
        }
        let cur = unsafe { reader.GetCurrentMediaType(audio_idx) }
            .context("读取音频输出格式失败")?;
        let channels = unsafe { cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }
            .unwrap_or(1)
            .max(1) as u16;
        let rate = unsafe { cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }
            .unwrap_or(44_100)
            .max(8_000);
        let bits = unsafe { cur.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) }.unwrap_or(16);
        if bits != 16 {
            bail!("不支持的音频位深: {bits}");
        }
        Ok(AudioConfig {
            sample_rate: rate,
            channels,
        })
    })();
    match setup {
        Ok(cfg) => Ok(Some(cfg)),
        Err(_) => {
            let _ = unsafe { reader.SetStreamSelection(audio_idx, false) };
            Ok(None)
        }
    }
}

/// 为拼接导出确定统一的音频输出格式：取第一个能解出 PCM 的片段。
fn find_audio_config(clips: &[ExportClip], plans: &[ClipPlan]) -> Option<AudioConfig> {
    for plan in plans {
        let clip = &clips[plan.index];
        if !clip.info.has_audio {
            continue;
        }
        let Ok(reader) = open_reader(&clip.path) else {
            continue;
        };
        if let Ok(Some(cfg)) = setup_audio_pcm(&reader) {
            return Some(cfg);
        }
    }
    None
}

/// 把 PCM 16-bit 小端音频从源采样率/声道转换到目标采样率/声道（线性插值重采样）。
fn convert_pcm16(pcm: &[u8], src: AudioConfig, dst: AudioConfig) -> Vec<u8> {
    let src_ch = src.channels.max(1) as usize;
    let dst_ch = dst.channels.max(1) as usize;
    let src_frame_bytes = src_ch * 2;
    let frames_in = pcm.len() / src_frame_bytes;
    if frames_in == 0 {
        return Vec::new();
    }
    if src.channels == dst.channels && src.sample_rate == dst.sample_rate {
        return pcm[..frames_in * src_frame_bytes].to_vec();
    }
    let ratio = dst.sample_rate as f64 / src.sample_rate.max(1) as f64;
    let frames_out = ((frames_in as f64) * ratio).round().max(1.0) as usize;
    let sample_at = |frame: usize, ch: usize| -> f32 {
        let off = (frame * src_ch + ch) * 2;
        i16::from_le_bytes([pcm[off], pcm[off + 1]]) as f32
    };
    let read_channel = |frame: usize, dst_channel: usize| -> f32 {
        if src_ch == dst_ch {
            sample_at(frame, dst_channel)
        } else if dst_ch == 1 {
            let sum: f32 = (0..src_ch).map(|c| sample_at(frame, c)).sum();
            sum / src_ch as f32
        } else if src_ch == 1 {
            sample_at(frame, 0)
        } else {
            sample_at(frame, dst_channel % src_ch)
        }
    };
    let mut out = Vec::with_capacity(frames_out * dst_ch * 2);
    for i in 0..frames_out {
        let pos = i as f64 / ratio;
        let i0 = (pos.floor() as usize).min(frames_in - 1);
        let frac = (pos - i0 as f64).clamp(0.0, 1.0) as f32;
        let i1 = (i0 + 1).min(frames_in - 1);
        for ch in 0..dst_ch {
            let a = read_channel(i0, ch);
            let b = read_channel(i1, ch);
            let value = (a + (b - a) * frac).round().clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

/// 计算源画面按比例完整放入目标画布后的绘制矩形 (x, y, w, h)（黑边居中）。
fn fit_rect(sw: u32, sh: u32, dw: u32, dh: u32) -> (u32, u32, u32, u32) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return (0, 0, dw.max(1), dh.max(1));
    }
    let scale = (dw as f64 / sw as f64).min(dh as f64 / sh as f64);
    let w = ((sw as f64 * scale).round() as u32).clamp(1, dw);
    let h = ((sh as f64 * scale).round() as u32).clamp(1, dh);
    ((dw - w) / 2, (dh - h) / 2, w, h)
}

/// 把 BGRA 帧按比例缩放并居中放入目标尺寸画布（不同分辨率/宽高比拼接时统一画幅）。
fn scale_frame_to_canvas(
    src: &[u8],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
) -> Vec<u8> {
    if sw == dw && sh == dh && src.len() >= sw as usize * sh as usize * 4 {
        return src[..sw as usize * sh as usize * 4].to_vec();
    }
    let mut canvas = vec![0u8; dw as usize * dh as usize * 4];
    for px in canvas.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let (ox, oy, rw, rh) = fit_rect(sw, sh, dw, dh);
    if sw == 0 || sh == 0 || rw == 0 || rh == 0 {
        return canvas;
    }
    for y in 0..rh {
        let sy = ((y as f32 + 0.5) * sh as f32 / rh as f32 - 0.5)
            .clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for x in 0..rw {
            let sx = ((x as f32 + 0.5) * sw as f32 / rw as f32 - 0.5)
                .clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;
            let p00 = ((y0 * sw + x0) * 4) as usize;
            let p01 = ((y0 * sw + x1) * 4) as usize;
            let p10 = ((y1 * sw + x0) * 4) as usize;
            let p11 = ((y1 * sw + x1) * 4) as usize;
            let dst = (((oy + y) * dw + (ox + x)) * 4) as usize;
            for c in 0..3 {
                let top = src[p00 + c] as f32 * (1.0 - fx) + src[p01 + c] as f32 * fx;
                let bot = src[p10 + c] as f32 * (1.0 - fx) + src[p11 + c] as f32 * fx;
                let v = top * (1.0 - fy) + bot * fy;
                canvas[dst + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    canvas
}

/// 按参数裁剪并拼接导出多个视频。单片段即普通裁剪；多片段按传入顺序首尾相接，
/// 输出画幅与帧率以第一个有效片段为准，其余片段等比缩放并补黑边。
/// 阻塞执行；请在工作线程中调用。
pub fn export_recording_clips(
    sources: &[PathBuf],
    dest: &Path,
    opts: &ExportOptions,
) -> Result<PathBuf> {
    if sources.is_empty() {
        bail!("没有可导出的视频");
    }
    let mut clips = Vec::with_capacity(sources.len());
    for source in sources {
        let info = probe(source)
            .with_context(|| format!("探测视频失败: {}", source.display()))?;
        if info.width < 2 || info.height < 2 {
            bail!("视频不含可解码的画面: {}", source.display());
        }
        clips.push(ExportClip {
            path: source.clone(),
            info,
            source_start_secs: 0.0,
            source_end_secs: 0.0,
        });
    }
    export_clips(&clips, dest, opts)
}

/// 按各片段独立裁剪范围顺序拼接导出多个视频：每段只保留 `[start_secs, end_secs]`，
/// 输出画幅与帧率以第一个有效片段为准，其余片段等比缩放并补黑边。
/// `opts.start_secs/end_secs` 仍按拼接后的总时间轴再裁剪一次（0 表示全部）。
/// 阻塞执行；请在工作线程中调用。
pub fn export_recording_segments(
    segments: &[ExportSegment],
    dest: &Path,
    opts: &ExportOptions,
) -> Result<PathBuf> {
    if segments.is_empty() {
        bail!("没有可导出的视频");
    }
    let mut clips = Vec::with_capacity(segments.len());
    for segment in segments {
        let info = probe(&segment.path)
            .with_context(|| format!("探测视频失败: {}", segment.path.display()))?;
        if info.width < 2 || info.height < 2 {
            bail!("视频不含可解码的画面: {}", segment.path.display());
        }
        let dur = info.duration_secs.max(0.0);
        let start = segment.start_secs.clamp(0.0, dur);
        let end = if segment.end_secs <= 0.0 {
            dur
        } else {
            segment.end_secs.clamp(0.0, dur)
        };
        if end <= start + 0.005 {
            continue;
        }
        clips.push(ExportClip {
            path: segment.path.clone(),
            info,
            source_start_secs: start,
            source_end_secs: end,
        });
    }
    if clips.is_empty() {
        bail!("裁剪范围内没有可导出的视频帧");
    }
    export_clips(&clips, dest, opts)
}

fn export_clips(clips: &[ExportClip], dest: &Path, opts: &ExportOptions) -> Result<PathBuf> {
    let combined = combined_media_info(clips);
    validate_export_options(&combined, opts)?;
    let plans = plan_clips(clips, opts);
    if plans.is_empty() {
        bail!("裁剪范围内没有可导出的视频帧");
    }
    let result = match opts.format {
        ExportFormat::Mp4 => export_mp4_clips(clips, &plans, dest, opts),
        ExportFormat::Gif => export_gif_clips(clips, &plans, dest, opts),
    };
    if let Err(e) = result {
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    Ok(dest.to_path_buf())
}

/// 按参数裁剪并导出单个视频。阻塞执行；请在工作线程中调用。
pub fn export_recording(source: &Path, dest: &Path, opts: &ExportOptions) -> Result<PathBuf> {
    let info = probe(source)?;
    if info.width < 2 || info.height < 2 {
        bail!("视频不含可解码的画面: {}", source.display());
    }
    let clips = [ExportClip {
        path: source.to_path_buf(),
        info,
        source_start_secs: 0.0,
        source_end_secs: 0.0,
    }];
    export_clips(&clips, dest, opts)
}

/// `ANY_STREAM` 模式返回的 actual stream index 在不同 MP4 封装下音视频顺序可能不同
/// （例如音频为 0、视频为 1），按流媒体类型判断而不是假定 0 是视频。
fn actual_stream_is_video(reader: &IMFSourceReader, actual: u32) -> bool {
    let Ok(mt) = (unsafe { reader.GetCurrentMediaType(actual) }) else {
        return false;
    };
    (unsafe { mt.GetGUID(&MF_MT_MAJOR_TYPE) })
        .map(|g| g == MFMediaType_Video)
        .unwrap_or(false)
}

fn trim_range(info: &MediaInfo, opts: &ExportOptions) -> (i64, i64) {
    let dur = if info.duration_secs > 0.0 {
        info.duration_secs as f64
    } else {
        opts.end_secs.max(opts.start_secs) as f64
    };
    let start = (opts.start_secs as f64).clamp(0.0, dur);
    let mut end = if opts.end_secs <= 0.0 {
        dur
    } else {
        (opts.end_secs as f64).clamp(0.0, dur)
    };
    if end <= start + 0.02 {
        end = (start + 0.02).min(dur);
    }
    (
        (start * TICKS_PER_SEC as f64) as i64,
        (end * TICKS_PER_SEC as f64) as i64,
    )
}

fn export_mp4_clips(
    clips: &[ExportClip],
    plans: &[ClipPlan],
    dest: &Path,
    opts: &ExportOptions,
) -> Result<()> {
    let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
    let first = &clips[plans[0].index];
    let canvas_w = (first.info.width & !1).max(16);
    let canvas_h = (first.info.height & !1).max(16);
    let fps = first.info.fps.round().clamp(1.0, 120.0) as u32;
    let ticks_per_frame = (TICKS_PER_SEC + fps as i64 - 1) / fps as i64;
    let audio_target = if opts.include_audio {
        find_audio_config(clips, plans)
    } else {
        None
    };
    let requested_quality = opts.quality.clamp(1, 100);
    let quality = estimate_clips_source_video_bitrate_bps(clips, plans)
        .map(|source_bps| {
            let cap = (source_bps as f64 * MP4_SOURCE_BITRATE_CAP_RATIO).round() as u32;
            cap_quality_to_bitrate(canvas_w, canvas_h, fps, requested_quality, cap)
        })
        .unwrap_or(requested_quality);
    let mut enc = VideoEncoder::new(dest, canvas_w, canvas_h, fps, quality, audio_target)
        .context("初始化导出编码器失败")?;

    let audio_rate = audio_target.map(|c| c.sample_rate as i64).unwrap_or(44_100);
    let audio_channels = audio_target.map(|c| c.channels as i64).unwrap_or(1);
    let audio_frame_bytes = (audio_channels * 2) as usize;
    let mut audio_written_ticks: i64 = 0;
    let mut video_frames: u64 = 0;
    let mut next_video_min_ts: i64 = 0;

    for plan in plans {
        let clip = &clips[plan.index];
        let reader = open_reader(&clip.path)?;
        let (width, height, stride) = configure_video_output(&reader)?;
        let src_audio_cfg = if audio_target.is_some() && clip.info.has_audio {
            setup_audio_pcm(&reader).unwrap_or(None)
        } else {
            if clip.info.has_audio {
                let _ = unsafe {
                    reader.SetStreamSelection(
                        stream_index(MF_SOURCE_READER_FIRST_AUDIO_STREAM),
                        false,
                    )
                };
            }
            None
        };
        if plan.local_start > 0 {
            let pos = windows::core::PROPVARIANT::from(plan.local_start);
            unsafe { reader.SetCurrentPosition(&GUID_NULL, &pos) }.context("视频定位失败")?;
        }
        let mut video_done = false;
        let mut stream_kinds: std::collections::HashMap<u32, bool> =
            std::collections::HashMap::new();
        while !video_done {
            let mut actual = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            unsafe {
                reader.ReadSample(
                    stream_index(MF_SOURCE_READER_ANY_STREAM),
                    0,
                    Some(&mut actual),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
            }
            .context("读取视频样本失败")?;
            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            let Some(sample) = sample else {
                continue;
            };
            let is_video = *stream_kinds
                .entry(actual)
                .or_insert_with(|| actual_stream_is_video(&reader, actual));
            if is_video {
                if ts >= plan.local_end {
                    video_done = true;
                    continue;
                }
                let dur = unsafe { sample.GetSampleDuration() }
                    .ok()
                    .filter(|d| *d > 0)
                    .unwrap_or(ticks_per_frame);
                if ts + dur <= plan.local_start {
                    continue;
                }
                let rel = (ts.max(plan.local_start) - plan.local_start).max(0);
                let bgra = sample_to_bgra(&sample, width, height, stride)?;
                let frame = scale_frame_to_canvas(&bgra, width, height, canvas_w, canvas_h);
                let mut out_ts = plan.timeline_offset + rel;
                if out_ts < next_video_min_ts {
                    out_ts = next_video_min_ts;
                }
                enc.write_frame(&frame, out_ts, dur)?;
                next_video_min_ts = out_ts + dur;
                video_frames += 1;
            } else if let (Some(src_cfg), Some(dst_cfg)) = (src_audio_cfg, audio_target) {
                let sample_dur = unsafe { sample.GetSampleDuration() }
                    .ok()
                    .filter(|d| *d > 0)
                    .unwrap_or(0);
                if ts >= plan.local_end {
                    continue;
                }
                let a_start = ts.max(plan.local_start);
                let a_end = (ts + sample_dur).min(plan.local_end);
                if a_end <= a_start || sample_dur <= 0 {
                    continue;
                }
                let buf = unsafe { sample.ConvertToContiguousBuffer() }
                    .context("音频缓冲读取失败")?;
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut len: u32 = 0;
                unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }
                    .context("音频缓冲 Lock 失败")?;
                if ptr.is_null() {
                    let _ = unsafe { buf.Unlock() };
                    continue;
                }
                let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
                let src_frame_bytes = (src_cfg.channels as usize * 2).max(2);
                let skip_frames =
                    ((a_start - ts) * src_cfg.sample_rate as i64 / TICKS_PER_SEC) as usize;
                let take_frames = ((a_end - a_start) * src_cfg.sample_rate as i64
                    / TICKS_PER_SEC)
                    .max(1) as usize;
                let byte_start = skip_frames * src_frame_bytes;
                let byte_len = (take_frames * src_frame_bytes)
                    .min(bytes.len().saturating_sub(byte_start));
                if byte_len >= src_frame_bytes {
                    let converted =
                        convert_pcm16(&bytes[byte_start..byte_start + byte_len], src_cfg, dst_cfg);
                    let mut rel_ts = plan.timeline_offset + (a_start - plan.local_start);
                    if rel_ts < audio_written_ticks {
                        rel_ts = audio_written_ticks;
                    }
                    // 补齐音频时间轴空洞（含无音轨片段对应的静音），保持与视频同步。
                    if rel_ts > audio_written_ticks {
                        let gap_ticks = rel_ts - audio_written_ticks;
                        let gap_frames = (gap_ticks * audio_rate / TICKS_PER_SEC).max(1) as usize;
                        let silence = vec![0u8; gap_frames * audio_frame_bytes];
                        let _ = enc.write_audio(&silence, audio_written_ticks, gap_ticks);
                    }
                    let dur = a_end - a_start;
                    if !converted.is_empty() {
                        let _ = enc.write_audio(&converted, rel_ts, dur);
                        audio_written_ticks = rel_ts + dur;
                    }
                }
                let _ = unsafe { buf.Unlock() };
            }
        }
    }
    if video_frames == 0 {
        enc.abandon();
        bail!("裁剪范围内没有可导出的视频帧");
    }
    enc.finalize()?;
    Ok(())
}

fn gif_output_dimensions(width: u32, height: u32) -> (u32, u32) {
    let max_side = width.max(height);
    if max_side <= GIF_MAX_DIMENSION {
        return (width.max(1), height.max(1));
    }
    let scale = GIF_MAX_DIMENSION as f64 / max_side as f64;
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

fn bgra_to_gif_rgb(bgra: &[u8], width: u32, height: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    if out_w == width && out_h == height {
        let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
        for px in bgra.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        return rgb;
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for px in bgra.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .unwrap_or_else(|| image::RgbaImage::new(width.max(1), height.max(1)));
    let resized =
        image::imageops::resize(&img, out_w, out_h, image::imageops::FilterType::Triangle);
    let mut rgb = Vec::with_capacity(out_w as usize * out_h as usize * 3);
    for p in resized.pixels() {
        rgb.extend_from_slice(&[p[0], p[1], p[2]]);
    }
    rgb
}

fn export_gif_clips(
    clips: &[ExportClip],
    plans: &[ClipPlan],
    dest: &Path,
    opts: &ExportOptions,
) -> Result<()> {
    let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
    let first = &clips[plans[0].index];
    let gif_fps = opts.gif_fps.clamp(1, 50);
    let quality = opts.quality.clamp(1, 100);
    let (out_w, out_h) = gif_output_dimensions(first.info.width, first.info.height);
    let step_ticks = (TICKS_PER_SEC / gif_fps as i64).max(1);
    let delay_cs = ((100.0 / gif_fps as f32).round() as u16).max(2);

    let file = std::fs::File::create(dest).context("创建 GIF 文件失败")?;
    let mut writer = crate::gif::GifWriter::new(
        std::io::BufWriter::new(file),
        out_w,
        out_h,
        quality,
    )
    .context("初始化 GIF 编码器失败")?;

    let mut next_emit_ticks: i64 = 0;
    let mut written_frames: u64 = 0;
    for plan in plans {
        let clip = &clips[plan.index];
        let reader = open_reader(&clip.path)?;
        let (width, height, stride) = configure_video_output(&reader)?;
        if plan.local_start > 0 {
            let pos = windows::core::PROPVARIANT::from(plan.local_start);
            unsafe { reader.SetCurrentPosition(&GUID_NULL, &pos) }.context("视频定位失败")?;
        }
        loop {
            let mut actual = 0u32;
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            unsafe {
                reader.ReadSample(
                    stream_index(MF_SOURCE_READER_FIRST_VIDEO_STREAM),
                    0,
                    Some(&mut actual),
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
            }
            .context("读取视频样本失败")?;
            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                break;
            }
            let Some(sample) = sample else {
                continue;
            };
            if ts < plan.local_start {
                continue;
            }
            if ts >= plan.local_end {
                break;
            }
            let rel = plan.timeline_offset + (ts - plan.local_start);
            if rel + step_ticks / 2 < next_emit_ticks {
                continue;
            }
            let bgra = sample_to_bgra(&sample, width, height, stride)?;
            let fitted = scale_frame_to_canvas(&bgra, width, height, out_w, out_h);
            let rgb = bgra_to_gif_rgb(&fitted, out_w, out_h, out_w, out_h);
            writer
                .push_frame(&rgb, delay_cs)
                .context("写入 GIF 帧失败")?;
            written_frames += 1;
            next_emit_ticks += step_ticks;
            // 源帧率远高于目标 GIF 帧率时，避免同一目标时间窗重复抽帧。
            if next_emit_ticks <= rel {
                next_emit_ticks = rel + step_ticks;
            }
        }
    }
    if written_frames == 0 {
        bail!("裁剪范围内没有可导出的视频帧");
    }
    writer.finish().context("完成 GIF 文件失败")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selftest_synthetic;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("craftools-record-editor-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn export_quality_is_capped_so_target_bitrate_never_exceeds_source() {
        // 1080p30 quality=100 约 17 Mbps；源视频实际仅约 2 Mbps 时，应自动压到对应档位。
        let source_cap = 2_000_000u32;
        let capped = cap_quality_to_bitrate(1920, 1080, 30, 100, source_cap);
        assert!(capped < 100, "quality should be reduced, got {capped}");
        assert!(
            bitrate_bps(1920, 1080, 30, capped) <= source_cap,
            "capped bitrate {} exceeds cap {source_cap}",
            bitrate_bps(1920, 1080, 30, capped)
        );
        // 原本就低于上限的请求保持不变。
        let low = 1u8;
        assert_eq!(cap_quality_to_bitrate(1920, 1080, 30, low, 60_000_000), low);
        assert_eq!(cap_quality_to_bitrate(1920, 1080, 30, 100, 60_000_000), 100);
    }

    #[test]
    fn source_video_bitrate_estimate_discounts_audio_track() {
        let dir = test_dir("bitrate-estimate");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        // 2 秒、1,000,000 字节 → 总码率 4 Mbps，含音轨时扣除 96 kbps。
        std::fs::write(&file, vec![0u8; 1_000_000]).unwrap();
        let with_audio = MediaInfo {
            width: 1280,
            height: 720,
            duration_secs: 2.0,
            fps: 30.0,
            has_audio: true,
        };
        let bps = estimate_source_video_bitrate_bps(&file, &with_audio).expect("estimate");
        assert!((bps as i64 - 3_904_000).abs() < 5_000, "bps={bps}");
        let no_audio = MediaInfo {
            has_audio: false,
            ..with_audio.clone()
        };
        let bps2 = estimate_source_video_bitrate_bps(&file, &no_audio).expect("estimate");
        assert!((bps2 as i64 - 4_000_000).abs() < 5_000, "bps={bps2}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concatenation_trim_plan_splits_seamlessly_across_clip_boundaries() {
        let clips = vec![
            ExportClip {
                path: PathBuf::from("a.mp4"),
                info: MediaInfo {
                    width: 320,
                    height: 180,
                    duration_secs: 2.0,
                    fps: 30.0,
                    has_audio: false,
                },
                source_start_secs: 0.0,
                source_end_secs: 0.0,
            },
            ExportClip {
                path: PathBuf::from("b.mp4"),
                info: MediaInfo {
                    width: 320,
                    height: 180,
                    duration_secs: 3.0,
                    fps: 30.0,
                    has_audio: true,
                },
                source_start_secs: 0.0,
                source_end_secs: 0.0,
            },
        ];
        let opts = ExportOptions {
            format: ExportFormat::Mp4,
            start_secs: 1.0,
            end_secs: 4.0,
            ..Default::default()
        };
        let plans = plan_clips(&clips, &opts);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].index, 0);
        assert_eq!(plans[0].local_start, TICKS_PER_SEC);
        assert_eq!(plans[0].local_end, 2 * TICKS_PER_SEC);
        assert_eq!(plans[0].timeline_offset, 0);
        assert_eq!(plans[1].index, 1);
        assert_eq!(plans[1].local_start, 0);
        assert_eq!(plans[1].local_end, 2 * TICKS_PER_SEC);
        assert_eq!(plans[1].timeline_offset, TICKS_PER_SEC);

        // 裁掉首片段全部时，只保留第二片段且输出从 0 开始。
        let opts = ExportOptions {
            start_secs: 2.2,
            end_secs: 3.0,
            ..opts
        };
        let plans = plan_clips(&clips, &opts);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].index, 1);
        assert_eq!(plans[0].timeline_offset, 0);
        assert!((plans[0].local_start as f64 / TICKS_PER_SEC as f64 - 0.2).abs() < 1e-6);
    }

    #[test]
    fn per_segment_ranges_trim_each_clip_independently_before_concatenation() {
        let clips = vec![
            ExportClip {
                path: PathBuf::from("a.mp4"),
                info: MediaInfo {
                    width: 320,
                    height: 180,
                    duration_secs: 2.0,
                    fps: 30.0,
                    has_audio: false,
                },
                source_start_secs: 0.5,
                source_end_secs: 1.2,
            },
            ExportClip {
                path: PathBuf::from("b.mp4"),
                info: MediaInfo {
                    width: 320,
                    height: 180,
                    duration_secs: 3.0,
                    fps: 30.0,
                    has_audio: false,
                },
                source_start_secs: 1.0,
                source_end_secs: 2.5,
            },
        ];
        let combined = combined_media_info(&clips);
        assert!(
            (combined.duration_secs - 2.2).abs() < 0.01,
            "trimmed total {}",
            combined.duration_secs
        );
        let opts = ExportOptions::default();
        let plans = plan_clips(&clips, &opts);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].index, 0);
        assert_eq!(plans[0].local_start, (0.5 * TICKS_PER_SEC as f64) as i64);
        assert_eq!(plans[0].local_end, (1.2 * TICKS_PER_SEC as f64) as i64);
        assert_eq!(plans[0].timeline_offset, 0);
        assert_eq!(plans[1].index, 1);
        assert_eq!(plans[1].local_start, TICKS_PER_SEC);
        assert_eq!(plans[1].local_end, 2 * TICKS_PER_SEC + TICKS_PER_SEC / 2);
        assert_eq!(
            plans[1].timeline_offset,
            (1.2 * TICKS_PER_SEC as f64) as i64
                - (0.5 * TICKS_PER_SEC as f64) as i64
        );
    }

    #[test]
    fn pcm_conversion_duplicates_channels_and_resamples_duration() {
        let mono_8k = AudioConfig {
            sample_rate: 8_000,
            channels: 1,
        };
        let stereo_16k = AudioConfig {
            sample_rate: 16_000,
            channels: 2,
        };
        // 4 个采样（0, 1000, 2000, 3000），重采样到 16k 得 8 帧；每帧两个声道相同。
        let mut pcm = Vec::new();
        for v in [0i16, 1000, 2000, 3000] {
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        let out = convert_pcm16(&pcm, mono_8k, stereo_16k);
        assert_eq!(out.len(), 8 * 2 * 2);
        let read = |frame: usize, ch: usize| -> i16 {
            let off = (frame * 2 + ch) * 2;
            i16::from_le_bytes([out[off], out[off + 1]])
        };
        assert_eq!(read(0, 0), 0);
        assert_eq!(read(0, 1), 0);
        assert_eq!(read(1, 0), 500);
        assert_eq!(read(1, 1), 500);
        assert_eq!(read(7, 0), 3000);
        // 同格式直通保留原始字节。
        assert_eq!(convert_pcm16(&pcm, mono_8k, mono_8k), pcm);
    }

    #[test]
    fn frame_fit_preserves_aspect_ratio_and_letterboxes_different_sizes() {
        assert_eq!(fit_rect(320, 180, 320, 180), (0, 0, 320, 180));
        // 4:3 放进 16:9 画布：高度铺满，左右补黑边。
        let (ox, oy, w, h) = fit_rect(160, 120, 320, 180);
        assert_eq!(h, 180);
        assert_eq!(w, 240);
        assert_eq!(oy, 0);
        assert!((ox as i32 - 40).abs() <= 1);
        // 2×2 纯红放入 4×2 黑画布：左右各 1 列黑边，中间两列为红。
        let red = [0u8, 0, 255, 255].repeat(4);
        let canvas = scale_frame_to_canvas(&red, 2, 2, 4, 2);
        assert_eq!(canvas.len(), 4 * 2 * 4);
        assert_eq!(&canvas[0..4], &[0, 0, 0, 255], "left border is black");
        assert_eq!(&canvas[4..8], &[0, 0, 255, 255], "scaled pixel is red");
        assert_eq!(&canvas[12..16], &[0, 0, 0, 255], "right border is black");
    }

    #[test]
    fn multiple_clips_export_as_one_concatenated_mp4_and_gif() {
        if !crate::is_supported() {
            return;
        }
        let dir = test_dir("concat");
        let first = selftest_synthetic(&dir.join("a"), 1.0, 30, 320, 180, 70)
            .expect("encode first clip");
        let second = selftest_synthetic(&dir.join("b"), 1.0, 20, 160, 90, 70)
            .expect("encode second clip");
        let sources = vec![first.output_path.clone(), second.output_path.clone()];
        let mp4 = dir.join("joined.mp4");
        let opts = ExportOptions {
            format: ExportFormat::Mp4,
            start_secs: 0.5,
            end_secs: 1.5,
            quality: 60,
            gif_fps: 10,
            include_audio: false,
        };
        export_recording_clips(&sources, &mp4, &opts).expect("concat mp4");
        let out = probe(&mp4).expect("probe concat mp4");
        assert_eq!((out.width, out.height), (320, 180));
        assert!(
            (out.duration_secs - 1.0).abs() < 0.3,
            "concat trimmed duration {}",
            out.duration_secs
        );
        // 两段首帧均应为正常画面而非空帧（第一段末尾 + 第二段开头各占约一半）。
        let mid = extract_frame(&mp4, 0.75).expect("extract concat mid frame");
        assert_eq!((mid.0, mid.1), (320, 180));

        let gif = dir.join("joined.gif");
        let gif_opts = ExportOptions {
            format: ExportFormat::Gif,
            start_secs: 0.4,
            end_secs: 1.2,
            quality: 50,
            gif_fps: 10,
            include_audio: false,
        };
        export_recording_clips(&sources, &gif, &gif_opts).expect("concat gif");
        let bytes = std::fs::read(&gif).expect("read gif");
        assert!(bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a"));
        let decoded = image::load_from_memory(&bytes).expect("decode gif").to_rgba8();
        assert_eq!(decoded.dimensions(), (320, 180));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_segment_ranges_export_with_summed_trimmed_duration() {
        if !crate::is_supported() {
            return;
        }
        let dir = test_dir("segments");
        let first = selftest_synthetic(&dir.join("a"), 1.0, 30, 320, 180, 70)
            .expect("encode first clip");
        let second = selftest_synthetic(&dir.join("b"), 1.0, 30, 320, 180, 70)
            .expect("encode second clip");
        let segments = vec![
            ExportSegment {
                path: first.output_path.clone(),
                start_secs: 0.2,
                end_secs: 0.7,
            },
            ExportSegment {
                path: second.output_path.clone(),
                start_secs: 0.3,
                end_secs: 0.9,
            },
        ];
        let out_path = dir.join("segments.mp4");
        let opts = ExportOptions {
            format: ExportFormat::Mp4,
            quality: 60,
            include_audio: false,
            ..Default::default()
        };
        export_recording_segments(&segments, &out_path, &opts).expect("export segments");
        let out = probe(&out_path).expect("probe segment export");
        assert_eq!((out.width, out.height), (320, 180));
        assert!(
            (out.duration_secs - 1.1).abs() < 0.3,
            "trimmed concat duration {}",
            out.duration_secs
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gif_export_rejects_ranges_longer_than_thirty_seconds_but_allows_the_boundary() {
        let info = MediaInfo {
            width: 320,
            height: 180,
            duration_secs: 45.0,
            fps: 30.0,
            has_audio: false,
        };
        let base = ExportOptions {
            format: ExportFormat::Gif,
            ..Default::default()
        };
        let full = ExportOptions {
            end_secs: 0.0,
            ..base.clone()
        };
        let err = validate_export_options(&info, &full).expect_err("45s full clip must be rejected");
        assert!(format!("{err:#}").contains("30"), "error should mention limit: {err:#}");

        let over = ExportOptions {
            start_secs: 5.0,
            end_secs: 35.5,
            ..base.clone()
        };
        assert!(validate_export_options(&info, &over).is_err());

        let exact = ExportOptions {
            start_secs: 5.0,
            end_secs: 35.0,
            ..base.clone()
        };
        assert!(validate_export_options(&info, &exact).is_ok());

        let mp4 = ExportOptions {
            format: ExportFormat::Mp4,
            ..full
        };
        assert!(validate_export_options(&info, &mp4).is_ok(), "MP4 is not duration-limited");
    }

    #[test]
    fn gif_dimensions_cap_long_side_without_distorting_aspect_ratio() {
        assert_eq!(gif_output_dimensions(604, 576), (604, 576));
        assert_eq!(gif_output_dimensions(2560, 1440), (1280, 720));
        assert_eq!(gif_output_dimensions(1080, 1920), (720, 1280));
    }

    #[test]
    fn negative_stride_bottom_up_frame_is_flipped_even_without_row_padding() {
        // 2x2 自上而下：第 0 行红、第 1 行蓝（BGRA）。
        // 负 stride 且无行填充时输入内存顺序是自下而上，输出应恢复为自上而下。
        let stride = -(2 * 4);
        let mut data = Vec::new();
        // bottom row (blue)
        for _ in 0..2 {
            data.extend_from_slice(&[255, 0, 0, 255]);
        }
        // top row (red)
        for _ in 0..2 {
            data.extend_from_slice(&[0, 0, 255, 255]);
        }
        let out = normalize_bgra(&data, 2, 2, stride).expect("normalize");
        assert_eq!(&out[0..4], &[0, 0, 255, 255], "top row should be red");
        assert_eq!(&out[8..12], &[255, 0, 0, 255], "bottom row should be blue");
    }

    #[test]
    fn padded_buffer_with_compact_reported_stride_is_unpacked_by_buffer_length() {
        // 3x2 画面，每行有效 12 字节，实际缓冲按 16 字节跨距存储并带 4 字节行填充，
        // 而媒体类型报告的默认 stride 仍是 12。应依据缓冲总长度推得实际跨距 16。
        let mut data = Vec::new();
        let pad = [0xAA, 0xBB, 0xCC, 0xDD];
        for _ in 0..3 {
            data.extend_from_slice(&[0, 0, 255, 255]); // 顶行红色
        }
        data.extend_from_slice(&pad);
        for _ in 0..3 {
            data.extend_from_slice(&[255, 0, 0, 255]); // 底行蓝色
        }
        data.extend_from_slice(&pad);
        let out = normalize_bgra(&data, 3, 2, 12).expect("normalize");
        assert_eq!(
            &out[0..12],
            &[0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255],
            "top row should stay red"
        );
        assert_eq!(
            &out[12..24],
            &[255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255],
            "bottom row should stay blue"
        );
    }

    #[test]
    fn padded_frame_with_aligned_extra_rows_is_unpacked_using_padded_stride() {
        // 3×2 可见画面，实际缓冲按 4 像素宽（16 字节跨距）和 4 行对齐分配：
        // 缓冲长度 64 能整除跨距 16 而非可见行数 2，媒体类型仍报告 12。
        let mut data = Vec::new();
        let pad = [0xAA, 0xBB, 0xCC, 0xDD];
        for _ in 0..3 {
            data.extend_from_slice(&[0, 0, 255, 255]); // 顶行红色
        }
        data.extend_from_slice(&pad);
        for _ in 0..3 {
            data.extend_from_slice(&[255, 0, 0, 255]); // 底行蓝色
        }
        data.extend_from_slice(&pad);
        // 两条对齐填充行（可见画面之外）。
        data.extend_from_slice(&[0xCC; 32]);
        assert_eq!(data.len(), 64);
        let out = normalize_bgra(&data, 3, 2, 12).expect("normalize");
        assert_eq!(
            &out[0..12],
            &[0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255],
            "top row should stay red"
        );
        assert_eq!(
            &out[12..24],
            &[255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255],
            "bottom row should stay blue"
        );
    }

    #[test]
    fn synthetic_recording_probes_dimensions_duration_and_decoded_frame_orientation() {
        if !crate::is_supported() {
            return;
        }
        let dir = test_dir("probe");
        let info = selftest_synthetic(&dir, 1.0, 20, 320, 180, 70).expect("encode synthetic");
        let media = probe(&info.output_path).expect("probe mp4");
        assert_eq!((media.width, media.height), (320, 180));
        assert!((media.duration_secs - 1.0).abs() < 0.15, "duration {}", media.duration_secs);
        assert!((media.fps - 20.0).abs() < 0.5, "fps {}", media.fps);
        assert!(!media.has_audio);
        let (w, h, bgra) = extract_frame(&info.output_path, 0.0).expect("extract frame");
        assert_eq!((w, h), (320, 180));
        // 合成画面上方为红条、下方为蓝条，用于确认解码帧方向正确。
        let top = &bgra[10 * w as usize * 4 + 10 * 4..10 * w as usize * 4 + 10 * 4 + 3];
        let bottom_y = h as usize - 10;
        let bottom = &bgra[bottom_y * w as usize * 4 + 10 * 4..bottom_y * w as usize * 4 + 10 * 4 + 3];
        assert!(top[2] > 180 && top[0] < 80, "top row should be red, got BGRA={top:?}");
        assert!(bottom[0] > 180 && bottom[2] < 80, "bottom row should be blue, got BGRA={bottom:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_trimmed_mp4_and_gif_respects_range_quality_and_fps() {
        if !crate::is_supported() {
            return;
        }
        let dir = test_dir("export");
        let info = selftest_synthetic(&dir, 2.0, 30, 320, 180, 70).expect("encode synthetic");
        let mp4 = dir.join("trimmed.mp4");
        let opts = ExportOptions {
            format: ExportFormat::Mp4,
            start_secs: 0.5,
            end_secs: 1.5,
            quality: 60,
            gif_fps: 12,
            include_audio: false,
        };
        export_recording(&info.output_path, &mp4, &opts).expect("export mp4");
        let out = probe(&mp4).expect("probe exported mp4");
        assert_eq!((out.width, out.height), (320, 180));
        assert!((out.duration_secs - 1.0).abs() < 0.25, "trimmed duration {}", out.duration_secs);
        assert!(!out.has_audio);

        let gif = dir.join("clip.gif");
        let gif_opts = ExportOptions {
            format: ExportFormat::Gif,
            start_secs: 0.0,
            end_secs: 0.6,
            quality: 50,
            gif_fps: 10,
            include_audio: false,
        };
        export_recording(&info.output_path, &gif, &gif_opts).expect("export gif");
        let bytes = std::fs::read(&gif).expect("read gif");
        assert!(bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a"));
        let decoded = image::load_from_memory(&bytes).expect("decode gif").to_rgba8();
        assert_eq!(decoded.dimensions(), (320, 180));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_mp4_keeps_or_excludes_audio_track_and_trim_stays_in_sync() {
        if !crate::is_supported() {
            return;
        }
        let dir = test_dir("audio");
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("with_audio.mp4");
        let src_thread = src.clone();
        let built = std::thread::spawn(move || -> Result<()> {
            let (_com, _mf) = crate::init_thread_mf().map_err(|m| anyhow!("{m}"))?;
            let mut enc = VideoEncoder::new(
                &src_thread,
                160,
                90,
                20,
                70,
                Some(AudioConfig {
                    sample_rate: 44_100,
                    channels: 1,
                }),
            )?;
            let mut buf = vec![0u8; 160 * 90 * 4];
            let tick = TICKS_PER_SEC / 20;
            let samples_per_frame = 44_100 / 20;
            let pcm = vec![0u8; samples_per_frame * 2];
            for i in 0..40i64 {
                crate::render_synthetic_frame(&mut buf, 160, 90, i as u64);
                enc.write_frame(&buf, i * tick, tick)?;
                if enc.has_audio() {
                    enc.write_audio(&pcm, i * tick, tick)?;
                }
            }
            enc.finalize()?;
            Ok(())
        })
        .join()
        .unwrap();
        if let Err(e) = built {
            eprintln!("skip audio export test, encoding failed: {e:#}");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let media = probe(&src).expect("probe audio mp4");
        if !media.has_audio {
            // 当前环境缺少 AAC 编码器时跳过音轨断言。
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let keep = dir.join("keep.mp4");
        let opts = ExportOptions {
            format: ExportFormat::Mp4,
            start_secs: 0.2,
            end_secs: 0.8,
            quality: 60,
            gif_fps: 12,
            include_audio: true,
        };
        export_recording(&src, &keep, &opts).expect("export with audio");
        let out = probe(&keep).expect("probe exported audio");
        assert!(out.has_audio, "include_audio should keep AAC track");
        assert!((out.duration_secs - 0.6).abs() < 0.2, "duration {}", out.duration_secs);

        let strip = dir.join("strip.mp4");
        let opts2 = ExportOptions {
            include_audio: false,
            ..opts
        };
        export_recording(&src, &strip, &opts2).expect("export without audio");
        let out2 = probe(&strip).expect("probe stripped audio");
        assert!(!out2.has_audio, "exclude audio should drop audio track");
        assert!((out2.duration_secs - 0.6).abs() < 0.2, "duration {}", out2.duration_secs);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
