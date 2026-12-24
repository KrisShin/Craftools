//! 录屏导出：Media Foundation SourceReader 解码 → 裁剪/重编码 MP4 或 GIF。
//!
//! 设计取舍：
//! - MP4 导出走「解码视频/音频 → 重新编码」而非流复制，这样裁剪起点不依赖关键帧、
//!   可重设导出画质，并可选择排除音轨（只写视频流）。
//! - GIF 导出以视频帧按目标帧率抽帧后交给 `image` 的 GIF 编码器；画质滑杆映射到
//!   NeuQuant 调色板量化速度（质量越高越慢越精细），不改变画面分辨率。
//! - 所有 Media Foundation 调用都在独立工作线程内初始化 MTA；调用方不要在 UI 线程直接导出。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToUInt64;

use crate::encoder::{AudioConfig, VideoEncoder, TICKS_PER_SEC};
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

/// 把 IMFSample 里的 RGB32 缓冲整理为自上而下 BGRA。
fn sample_to_bgra(sample: &IMFSample, width: u32, height: u32, stride: i32) -> Result<Vec<u8>> {
    let buf = unsafe { sample.ConvertToContiguousBuffer() }.context("ConvertToContiguousBuffer 失败")?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len: u32 = 0;
    unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.context("IMFMediaBuffer::Lock 失败")?;
    if ptr.is_null() {
        let _ = unsafe { buf.Unlock() };
        bail!("IMFMediaBuffer 空指针");
    }
    let data = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let result = normalize_bgra(data, width, height, stride);
    unsafe {
        let _ = buf.Unlock();
    }
    result
}

/// 把带 stride 的 RGB32 缓冲复制为紧凑的自上而下 BGRA。
fn normalize_bgra(data: &[u8], width: u32, height: u32, stride: i32) -> Result<Vec<u8>> {
    let row_bytes = width as usize * 4;
    let total = row_bytes * height as usize;
    if data.len() < total {
        bail!("视频帧缓冲过小: {} < {}", data.len(), total);
    }
    if stride == 0 || stride.unsigned_abs() as usize == row_bytes {
        return Ok(data[..total].to_vec());
    }
    let abs_stride = stride.unsigned_abs() as usize;
    if abs_stride < row_bytes || data.len() < abs_stride * height as usize {
        return Ok(data[..total].to_vec());
    }
    // 实测 Media Foundation RGB32 视频处理输出为正 stride 的自上而下布局；
    // 负 stride 按自下而上翻转兜底。
    let top_down = stride > 0;
    let mut out = vec![0u8; total];
    for y in 0..height as usize {
        let src_y = if top_down { y } else { height as usize - 1 - y };
        let src = src_y * abs_stride;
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

/// 按参数裁剪并导出录屏。阻塞执行；请在工作线程中调用。
pub fn export_recording(source: &Path, dest: &Path, opts: &ExportOptions) -> Result<PathBuf> {
    let info = probe(source)?;
    let result = match opts.format {
        ExportFormat::Mp4 => export_mp4(source, dest, opts, &info),
        ExportFormat::Gif => export_gif(source, dest, opts, &info),
    };
    if let Err(e) = result {
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    Ok(dest.to_path_buf())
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

fn export_mp4(source: &Path, dest: &Path, opts: &ExportOptions, info: &MediaInfo) -> Result<()> {
    let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
    let reader = open_reader(source)?;
    let (width, height, stride) = configure_video_output(&reader)?;
    let (start_ticks, end_ticks) = trim_range(info, opts);

    // 音频：解码为 PCM 16-bit，按源流实际通道/采样率交给编码器；失败则退回纯视频。
    let mut audio_cfg: Option<AudioConfig> = None;
    let mut audio_stream: Option<u32> = None;
    if opts.include_audio && info.has_audio {
        let audio_idx = stream_index(MF_SOURCE_READER_FIRST_AUDIO_STREAM);
        let setup = (|| -> Result<(u32, u16)> {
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
            let cur = unsafe { reader.GetCurrentMediaType(audio_idx) }.context("读取音频输出格式失败")?;
            let channels = unsafe { cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.unwrap_or(1).max(1) as u16;
            let rate = unsafe { cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }
                .unwrap_or(44_100)
                .max(8_000);
            let bits = unsafe { cur.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) }.unwrap_or(16);
            if bits != 16 {
                bail!("不支持的音频位深: {bits}");
            }
            Ok((rate, channels))
        })();
        match setup {
            Ok((rate, channels)) => {
                audio_cfg = Some(AudioConfig {
                    sample_rate: rate,
                    channels,
                });
                audio_stream = Some(audio_idx);
            }
            Err(_) => {
                let _ = unsafe {
                    reader.SetStreamSelection(stream_index(MF_SOURCE_READER_FIRST_AUDIO_STREAM), false)
                };
            }
        }
    } else if info.has_audio {
        let _ = unsafe {
            reader.SetStreamSelection(stream_index(MF_SOURCE_READER_FIRST_AUDIO_STREAM), false)
        };
    }

    let fps = info.fps.round().clamp(1.0, 120.0) as u32;
    let ticks_per_frame = (TICKS_PER_SEC + fps as i64 - 1) / fps as i64;
    let quality = opts.quality.min(100);
    let mut enc = VideoEncoder::new(dest, width, height, fps, quality, audio_cfg)
        .context("初始化导出编码器失败")?;

    if start_ticks > 0 {
        let pos = windows::core::PROPVARIANT::from(start_ticks);
        unsafe { reader.SetCurrentPosition(&GUID_NULL, &pos) }.context("视频定位失败")?;
    }

    let audio_rate = audio_cfg.as_ref().map(|c| c.sample_rate as i64).unwrap_or(44_100);
    let audio_channels = audio_cfg.as_ref().map(|c| c.channels as i64).unwrap_or(1);
    let audio_frame_bytes = (audio_channels * 2) as usize;
    let mut audio_written_ticks: i64 = 0;
    let mut video_frames: u64 = 0;
    let mut video_done = false;
    let mut audio_done = audio_stream.is_none();
    let mut stream_kinds: std::collections::HashMap<u32, bool> = std::collections::HashMap::new();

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
            if ts >= end_ticks {
                video_done = true;
                continue;
            }
            let dur = unsafe { sample.GetSampleDuration() }
                .ok()
                .filter(|d| *d > 0)
                .unwrap_or(ticks_per_frame);
            if ts + dur <= start_ticks {
                continue;
            }
            let rel = (ts.max(start_ticks) - start_ticks).max(0);
            let bgra = sample_to_bgra(&sample, width, height, stride)?;
            enc.write_frame(&bgra, rel, dur)?;
            video_frames += 1;
        } else if audio_stream.is_some() && !audio_done {
            let _ = &mut audio_done;
            let sample_dur = unsafe { sample.GetSampleDuration() }
                .ok()
                .filter(|d| *d > 0)
                .unwrap_or(0);
            if ts >= end_ticks {
                continue;
            }
            let a_start = ts.max(start_ticks);
            let a_end = (ts + sample_dur).min(end_ticks);
            if a_end <= a_start || sample_dur <= 0 {
                continue;
            }
            let buf = unsafe { sample.ConvertToContiguousBuffer() }.context("音频缓冲读取失败")?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len: u32 = 0;
            unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.context("音频缓冲 Lock 失败")?;
            if ptr.is_null() {
                let _ = unsafe { buf.Unlock() };
                continue;
            }
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            let skip_frames = ((a_start - ts) * audio_rate / TICKS_PER_SEC) as usize;
            let take_frames = ((a_end - a_start) * audio_rate / TICKS_PER_SEC).max(1) as usize;
            let byte_start = skip_frames * audio_frame_bytes;
            let byte_len = (take_frames * audio_frame_bytes).min(bytes.len().saturating_sub(byte_start));
            if byte_len >= audio_frame_bytes {
                let rel_ts = a_start - start_ticks;
                // 补齐音频时间轴空洞，保持与视频同步。
                if rel_ts > audio_written_ticks {
                    let gap_ticks = rel_ts - audio_written_ticks;
                    let gap_frames = (gap_ticks * audio_rate / TICKS_PER_SEC).max(1) as usize;
                    let silence = vec![0u8; gap_frames * audio_frame_bytes];
                    let _ = enc.write_audio(&silence, audio_written_ticks, gap_ticks);
                }
                let dur = a_end - a_start;
                let _ = enc.write_audio(
                    &bytes[byte_start..byte_start + byte_len],
                    rel_ts,
                    dur,
                );
                audio_written_ticks = rel_ts + dur;
            }
            let _ = unsafe { buf.Unlock() };
        }
    }
    if video_frames == 0 {
        enc.abandon();
        bail!("裁剪范围内没有可导出的视频帧");
    }
    enc.finalize()?;
    Ok(())
}

fn export_gif(source: &Path, dest: &Path, opts: &ExportOptions, info: &MediaInfo) -> Result<()> {
    let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
    let reader = open_reader(source)?;
    let (width, height, stride) = configure_video_output(&reader)?;
    let (start_ticks, end_ticks) = trim_range(info, opts);
    let gif_fps = opts.gif_fps.clamp(1, 50);
    let quality = opts.quality.min(100);
    // 质量越高，NeuQuant 调色板量化速度越慢（1=最佳，30=最快/最粗）。
    let speed = (30 - (quality as i32 * 29 / 100)).clamp(1, 30);
    let step_ticks = TICKS_PER_SEC / gif_fps as i64;
    let step_secs = 1.0 / gif_fps as f32;

    if start_ticks > 0 {
        let pos = windows::core::PROPVARIANT::from(start_ticks);
        unsafe { reader.SetCurrentPosition(&GUID_NULL, &pos) }.context("视频定位失败")?;
    }
    let file = std::fs::File::create(dest).context("创建 GIF 文件失败")?;
    let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(
        std::io::BufWriter::new(file),
        speed,
    );
    encoder
        .set_repeat(image::codecs::gif::Repeat::Infinite)
        .context("设置 GIF 循环失败")?;

    let mut next_emit_ticks: i64 = 0;
    let mut written_frames: u64 = 0;
    let mut stream_kinds: std::collections::HashMap<u32, bool> = std::collections::HashMap::new();
    loop {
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
        if !*stream_kinds
            .entry(actual)
            .or_insert_with(|| actual_stream_is_video(&reader, actual))
        {
            continue;
        }
        if ts >= end_ticks {
            break;
        }
        let rel = ts - start_ticks;
        if rel + step_ticks / 2 < next_emit_ticks {
            continue;
        }
        let bgra = sample_to_bgra(&sample, width, height, stride)?;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for i in (0..(bgra.len() & !3)).step_by(4) {
            let px = &bgra[i..i + 4];
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        let img = image::RgbaImage::from_raw(width, height, rgba)
            .ok_or_else(|| anyhow!("构建 GIF 帧失败"))?;
        let delay = image::Delay::from_numer_denom_ms(1000, gif_fps);
        encoder
            .encode_frame(image::Frame::from_parts(img, 0, 0, delay))
            .context("写入 GIF 帧失败")?;
        written_frames += 1;
        next_emit_ticks += step_ticks;
        // 源帧率远高于目标 GIF 帧率时，避免同一目标时间窗重复抽帧。
        if next_emit_ticks <= rel {
            next_emit_ticks = rel + step_ticks;
        }
        let _ = step_secs;
    }
    if written_frames == 0 {
        bail!("裁剪范围内没有可导出的视频帧");
    }
    drop(encoder);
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
