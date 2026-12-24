//! Media Foundation SinkWriter 封装：H.264 视频流 → MP4 容器。
//!
//! 调用方必须在同一线程中先完成 `CoInitializeEx` 与 `MFStartup`，
//! 并在释放本结构体之后再调用 `MFShutdown` / `CoUninitialize`。

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use anyhow::{bail, Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Media::MediaFoundation::*;

/// 100ns 时间单位（Media Foundation 样本时间戳的单位）。
pub const TICKS_PER_SEC: i64 = 10_000_000;

/// SinkWriter 实际接受的输入像素格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFormat {
    /// `MFVideoFormat_RGB32`：每像素 4 字节 B,G,R,X，由 SinkWriter 内部色彩转换器转为 NV12。
    Rgb32,
    /// `MFVideoFormat_NV12`：软件把 BGRA 转成 NV12 后写入（RGB32 输入不被接受时的兜底）。
    Nv12,
}

/// 按分辨率、帧率与质量（0..=100）估算目标平均码率（bps）。
///
/// 以 1920x1080@30 为基准：quality=50 约 4 Mbps，quality=80 约 12 Mbps，quality=100 约 17 Mbps。
pub fn bitrate_bps(width: u32, height: u32, fps: u32, quality: u8) -> u32 {
    let q = quality.min(100) as f64 / 100.0;
    let bpp = if q <= 0.5 {
        0.0643 * (q / 0.5)
    } else if q <= 0.8 {
        0.0643 + (0.1929 - 0.0643) * ((q - 0.5) / 0.3)
    } else {
        0.1929 + 0.30 * (q - 0.8)
    };
    let bps = (width as f64) * (height as f64) * (fps as f64) * bpp;
    bps.round().clamp(500_000.0, 60_000_000.0) as u32
}

/// `MF_MT_FRAME_SIZE` 的打包格式：高 32 位为宽，低 32 位为高。
fn pack_size(width: u32, height: u32) -> u64 {
    ((width as u64) << 32) | height as u64
}

/// `MF_MT_FRAME_RATE` / `MF_MT_PIXEL_ASPECT_RATIO` 的打包格式：高 32 位为分子，低 32 位为分母。
fn pack_ratio(num: u32, den: u32) -> u64 {
    ((num as u64) << 32) | den as u64
}

fn make_video_type(subtype: &windows::core::GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    let ty = unsafe { MFCreateMediaType() }.context("MFCreateMediaType 失败")?;
    unsafe {
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .context("设置 MF_MT_MAJOR_TYPE 失败")?;
        ty.SetGUID(&MF_MT_SUBTYPE, subtype)
            .context("设置 MF_MT_SUBTYPE 失败")?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .context("设置 MF_MT_INTERLACE_MODE 失败")?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, pack_size(width, height))
            .context("设置 MF_MT_FRAME_SIZE 失败")?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, pack_ratio(fps, 1))
            .context("设置 MF_MT_FRAME_RATE 失败")?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_ratio(1, 1))
            .context("设置 MF_MT_PIXEL_ASPECT_RATIO 失败")?;
    }
    Ok(ty)
}

/// 麦克风音轨配置（PCM 输入 → AAC 输出）。
#[derive(Clone, Copy, Debug)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u16,
}

/// 基于 `IMFSinkWriter` 的 H.264/(可选 AAC)/MP4 编码器。
pub struct VideoEncoder {
    writer: IMFSinkWriter,
    stream_index: u32,
    audio_stream_index: Option<u32>,
    width: u32,
    height: u32,
    format: InputFormat,
    nv12_scratch: Vec<u8>,
    frames_written: u64,
    finalized: bool,
}

impl VideoEncoder {
    /// 创建输出 MP4 并配置 H.264 视频流（audio 为 Some 时附 AAC 音轨；
    /// 音轨初始化失败会自动回退为纯视频，避免因缺少 AAC 编码器导致整个录制失败）。
    pub fn new(
        output_path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        quality: u8,
        audio: Option<AudioConfig>,
    ) -> Result<Self> {
        match Self::new_inner(output_path, width, height, fps, quality, audio) {
            Ok(enc) => Ok(enc),
            Err(e) if audio.is_some() => {
                let _ = std::fs::remove_file(output_path);
                Self::new_inner(output_path, width, height, fps, quality, None)
                    .map_err(|e2| anyhow::anyhow!("视频初始化成功但音轨配置失败（{e}），回退纯视频也失败: {e2}"))
            }
            Err(e) => Err(e),
        }
    }

    fn new_inner(
        output_path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        quality: u8,
        audio: Option<AudioConfig>,
    ) -> Result<Self> {
        if width < 16 || height < 16 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            bail!("无效的编码尺寸 {width}x{height}（要求为不小于 16 的偶数）");
        }
        if fps == 0 || fps > 240 {
            bail!("无效的帧率 {fps}");
        }
        let bitrate = bitrate_bps(width, height, fps, quality);

        let wide: Vec<u16> = output_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let writer = unsafe {
            MFCreateSinkWriterFromURL(PCWSTR(wide.as_ptr()), None::<&IMFByteStream>, None::<&IMFAttributes>)
        }
        .with_context(|| format!("MFCreateSinkWriterFromURL 失败: {}", output_path.display()))?;

        // 输出媒体类型：H.264
        let out_type = unsafe { MFCreateMediaType() }.context("MFCreateMediaType 失败")?;
        unsafe {
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .context("设置输出 MF_MT_MAJOR_TYPE 失败")?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .context("设置输出 MF_MT_SUBTYPE=H264 失败")?;
            out_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
                .context("设置 MF_MT_AVG_BITRATE 失败")?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .context("设置输出 MF_MT_INTERLACE_MODE 失败")?;
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_size(width, height))
                .context("设置输出 MF_MT_FRAME_SIZE 失败")?;
            out_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_ratio(fps, 1))
                .context("设置输出 MF_MT_FRAME_RATE 失败")?;
            out_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_ratio(1, 1))
                .context("设置输出 MF_MT_PIXEL_ASPECT_RATIO 失败")?;
        }
        let stream_index = unsafe { writer.AddStream(&out_type) }.context("IMFSinkWriter::AddStream(H.264) 失败")?;

        // 输入媒体类型：优先 RGB32（由 SinkWriter 自动插入色彩转换器），失败则用软件转换的 NV12。
        // 调试开关：设置环境变量 CRAFTOOLS_RECORD_FORCE_NV12 可强制走 NV12 软件转换路径。
        let force_nv12 = std::env::var_os("CRAFTOOLS_RECORD_FORCE_NV12").is_some();
        let mut format = InputFormat::Rgb32;
        let rgb_err = if force_nv12 {
            Some(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
        } else {
            let rgb_type = make_video_type(&MFVideoFormat_RGB32, width, height, fps)?;
            unsafe { writer.SetInputMediaType(stream_index, &rgb_type, None::<&IMFAttributes>) }.err()
        };
        if let Some(rgb_err) = rgb_err {
            let nv12_type = make_video_type(&MFVideoFormat_NV12, width, height, fps)?;
            match unsafe { writer.SetInputMediaType(stream_index, &nv12_type, None::<&IMFAttributes>) } {
                Ok(()) => format = InputFormat::Nv12,
                Err(nv12_err) => bail!(
                    "SetInputMediaType 失败（RGB32: {rgb_err}；NV12: {nv12_err}）"
                ),
            }
        }

        // 可选音轨：AAC 输出 + PCM 16-bit 输入。
        let mut audio_stream_index: Option<u32> = None;
        if let Some(cfg) = audio {
            let setup = (|| -> Result<u32> {
                let out_type = unsafe { MFCreateMediaType() }.context("MFCreateMediaType(audio) 失败")?;
                unsafe {
                    out_type
                        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                        .context("设置音频输出 MF_MT_MAJOR_TYPE 失败")?;
                    out_type
                        .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
                        .context("设置音频输出 MF_MT_SUBTYPE=AAC 失败")?;
                    out_type
                        .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, cfg.channels as u32)
                        .context("设置音频通道数失败")?;
                    out_type
                        .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, cfg.sample_rate)
                        .context("设置音频采样率失败")?;
                    out_type
                        .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                        .context("设置音频位深失败")?;
                    out_type
                        .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 12_000)
                        .context("设置音频码率失败")?;
                }
                let idx = unsafe { writer.AddStream(&out_type) }.context("AddStream(audio) 失败")?;
                let in_type = unsafe { MFCreateMediaType() }.context("MFCreateMediaType(audio pcm) 失败")?;
                unsafe {
                    in_type
                        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                        .context("设置音频输入 MF_MT_MAJOR_TYPE 失败")?;
                    in_type
                        .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                        .context("设置音频输入 MF_MT_SUBTYPE=PCM 失败")?;
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, cfg.channels as u32)
                        .context("设置音频输入通道数失败")?;
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, cfg.sample_rate)
                        .context("设置音频输入采样率失败")?;
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                        .context("设置音频输入位深失败")?;
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, cfg.channels as u32 * 2)
                        .context("设置音频输入块对齐失败")?;
                    in_type
                        .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, cfg.sample_rate * cfg.channels as u32 * 2)
                        .context("设置音频输入平均字节率失败")?;
                }
                unsafe { writer.SetInputMediaType(idx, &in_type, None::<&IMFAttributes>) }
                    .context("SetInputMediaType(audio) 失败")?;
                Ok(idx)
            })();
            let idx = setup?;
            audio_stream_index = Some(idx);
        }

        unsafe { writer.BeginWriting() }.context("IMFSinkWriter::BeginWriting 失败")?;

        Ok(Self {
            writer,
            stream_index,
            audio_stream_index,
            width,
            height,
            format,
            nv12_scratch: Vec::new(),
            frames_written: 0,
            finalized: false,
        })
    }

    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }

    pub fn has_audio(&self) -> bool {
        self.audio_stream_index.is_some()
    }

    /// 写入一段 PCM 16-bit 小端音频样本（时间戳/时长单位 100ns）。
    pub fn write_audio(&mut self, pcm: &[u8], timestamp: i64, duration: i64) -> Result<()> {
        let Some(idx) = self.audio_stream_index else {
            return Ok(());
        };
        if pcm.is_empty() {
            return Ok(());
        }
        let buffer = create_buffer_from(pcm)?;
        self.submit(idx, &buffer, timestamp, duration)
    }

    /// 写入一帧。`bgra` 为自上而下的 BGRA 像素（长度 = width*height*4），
    /// 时间戳/时长单位为 100ns。`timestamp` 必须单调递增。
    pub fn write_frame(&mut self, bgra: &[u8], timestamp: i64, duration: i64) -> Result<()> {
        let expected = self.width as usize * self.height as usize * 4;
        if bgra.len() != expected {
            bail!("帧缓冲长度错误: 期望 {expected}，实际 {}", bgra.len());
        }
        match self.format {
            InputFormat::Rgb32 => {
                // Media Foundation 的 RGB32 像素缓冲默认是自下而上的（与 GDI 正向 DIB 一致），
                // 而本 crate 内部统一使用自上而下 BGRA，因此写入样本缓冲时逐行翻转。
                let buffer = create_bottom_up_buffer_from(bgra, self.width as usize, self.height as usize)?;
                self.submit(self.stream_index, &buffer, timestamp, duration)?;
            }
            InputFormat::Nv12 => {
                bgra_to_nv12(bgra, self.width as usize, self.height as usize, &mut self.nv12_scratch);
                let buffer = create_buffer_from(&self.nv12_scratch)?;
                self.submit(self.stream_index, &buffer, timestamp, duration)?;
            }
        }
        self.frames_written += 1;
        Ok(())
    }

    fn submit(&self, stream_index: u32, buffer: &IMFMediaBuffer, timestamp: i64, duration: i64) -> Result<()> {
        let sample = unsafe { MFCreateSample() }.context("MFCreateSample 失败")?;
        unsafe {
            sample.AddBuffer(buffer).context("IMFSample::AddBuffer 失败")?;
            sample.SetSampleTime(timestamp).context("IMFSample::SetSampleTime 失败")?;
            sample.SetSampleDuration(duration).context("IMFSample::SetSampleDuration 失败")?;
        }
        unsafe { self.writer.WriteSample(stream_index, &sample) }
            .with_context(|| format!("IMFSinkWriter::WriteSample 失败（第 {} 帧）", self.frames_written + 1))
    }

    /// 完成封装并写出 MP4 文件（可重复调用，仅第一次生效）。
    pub fn finalize(&mut self) -> Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        unsafe { self.writer.Finalize() }.context("IMFSinkWriter::Finalize 失败")
    }

    /// 放弃输出：不再调用 `Finalize`（Drop 也不会），由调用方清理未完成的文件。
    pub fn abandon(&mut self) {
        self.finalized = true;
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        if !self.finalized {
            self.finalized = true;
            // 出错路径上尽力完成封装，避免留下无法播放的半成品。
            let _ = unsafe { self.writer.Finalize() };
        }
    }
}

/// 分配 MF 内存缓冲区并拷入数据。
fn create_buffer_from(data: &[u8]) -> Result<IMFMediaBuffer> {
    let len = u32::try_from(data.len()).context("帧数据过大")?;
    let buffer = unsafe { MFCreateMemoryBuffer(len) }.context("MFCreateMemoryBuffer 失败")?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    unsafe {
        buffer.Lock(&mut ptr, None, None).context("IMFMediaBuffer::Lock 失败")?;
        if ptr.is_null() {
            let _ = buffer.Unlock();
            bail!("IMFMediaBuffer::Lock 返回空指针");
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock().context("IMFMediaBuffer::Unlock 失败")?;
        buffer.SetCurrentLength(len).context("IMFMediaBuffer::SetCurrentLength 失败")?;
    }
    Ok(buffer)
}

/// 把自上而下的 BGRA 帧按行逆序拷入 MF 缓冲（得到 RGB32 默认的自下而上布局）。
fn create_bottom_up_buffer_from(top_down_bgra: &[u8], width: usize, height: usize) -> Result<IMFMediaBuffer> {
    let stride = width * 4;
    let total = stride * height;
    let len = u32::try_from(total).context("帧数据过大")?;
    let buffer = unsafe { MFCreateMemoryBuffer(len) }.context("MFCreateMemoryBuffer 失败")?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    unsafe {
        buffer.Lock(&mut ptr, None, None).context("IMFMediaBuffer::Lock 失败")?;
        if ptr.is_null() {
            let _ = buffer.Unlock();
            bail!("IMFMediaBuffer::Lock 返回空指针");
        }
        for row in 0..height {
            let src_row = row;
            let dst_row = height - 1 - row;
            std::ptr::copy_nonoverlapping(
                top_down_bgra.as_ptr().add(src_row * stride),
                ptr.add(dst_row * stride),
                stride,
            );
        }
        buffer.Unlock().context("IMFMediaBuffer::Unlock 失败")?;
        buffer.SetCurrentLength(len).context("IMFMediaBuffer::SetCurrentLength 失败")?;
    }
    Ok(buffer)
}

/// 自上而下的 BGRA → NV12（BT.601 有限范围，4:2:0，2x2 平均色度）。
pub fn bgra_to_nv12(src: &[u8], width: usize, height: usize, dst: &mut Vec<u8>) {
    debug_assert!(width.is_multiple_of(2) && height.is_multiple_of(2));
    let y_size = width * height;
    dst.clear();
    dst.resize(y_size + y_size / 2, 0);

    // Y 平面
    for y in 0..height {
        let srow = &src[y * width * 4..y * width * 4 + width * 4];
        let drow = &mut dst[y * width..y * width + width];
        for x in 0..width {
            let b = srow[x * 4] as i32;
            let g = srow[x * 4 + 1] as i32;
            let r = srow[x * 4 + 2] as i32;
            let yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            drow[x] = yy.clamp(0, 255) as u8;
        }
    }

    // UV 平面（交错 U,V，每 2x2 像素一个采样）
    let uv_base = y_size;
    let uv_stride = width; // 每行 width/2 个 UV 对 = width 字节
    for y in (0..height).step_by(2) {
        let r0 = &src[y * width * 4..y * width * 4 + width * 4];
        let r1 = &src[(y + 1) * width * 4..(y + 1) * width * 4 + width * 4];
        let uv_row = &mut dst[uv_base + (y / 2) * uv_stride..uv_base + (y / 2) * uv_stride + uv_stride];
        for x in (0..width).step_by(2) {
            let mut r_sum = 0i32;
            let mut g_sum = 0i32;
            let mut b_sum = 0i32;
            for row in [r0, r1] {
                for xx in [x, x + 1] {
                    b_sum += row[xx * 4] as i32;
                    g_sum += row[xx * 4 + 1] as i32;
                    r_sum += row[xx * 4 + 2] as i32;
                }
            }
            let r = r_sum >> 2;
            let g = g_sum >> 2;
            let b = b_sum >> 2;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            uv_row[x] = u.clamp(0, 255) as u8;
            uv_row[x + 1] = v.clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_mapping_is_reasonable() {
        let low = bitrate_bps(1920, 1080, 30, 50);
        let mid = bitrate_bps(1920, 1080, 30, 75);
        let high = bitrate_bps(1920, 1080, 30, 80);
        // 1080p30: quality 50 ≈ 4 Mbps, 80 ≈ 12 Mbps
        assert!((low as f64 / 4_000_000.0 - 1.0).abs() < 0.15, "low={low}");
        assert!((high as f64 / 12_000_000.0 - 1.0).abs() < 0.15, "high={high}");
        assert!(low < mid && mid < high);
        assert!(bitrate_bps(640, 360, 30, 0) >= 500_000);
        assert!(bitrate_bps(3840, 2160, 60, 100) <= 60_000_000);
    }

    #[test]
    fn nv12_conversion_pure_colors() {
        // 2x2 纯红像素（BGRA 顺序）
        let red = [0u8, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255];
        let mut dst = Vec::new();
        bgra_to_nv12(&red, 2, 2, &mut dst);
        assert_eq!(dst.len(), 2 * 2 * 3 / 2);
        // 红色在有限范围 BT.601 下 Y≈81, U≈90, V≈240
        assert!((dst[0] as i32 - 81).abs() <= 2, "Y={}", dst[0]);
        assert!((dst[4] as i32 - 90).abs() <= 2, "U={}", dst[4]);
        assert!((dst[5] as i32 - 240).abs() <= 3, "V={}", dst[5]);
    }
}
