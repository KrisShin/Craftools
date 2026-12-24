//! craftools-record — Windows 屏幕录制（GDI 采集 + Media Foundation SinkWriter → H.264 MP4）。
//!
//! 公开 API 见 [`Recorder`]、[`RecordOptions`]、[`RecordingInfo`]、[`Rect`]、[`is_supported`]。
//!
//! 实现概要：
//! - 采集：GDI `CreateDCW("DISPLAY")` + 32bpp 自上而下 DIB + `BitBlt(SRCCOPY|CAPTUREBLT)`，
//!   可选叠加鼠标光标（`GetCursorInfo` + `DrawIconEx`）。选择 GDI 作为 MVP 采集路径：
//!   实现稳定、无 D3D/WinRT 依赖；它在锁屏 / UAC 安全桌面 / 独占全屏 DRM 场景下会失败或黑屏。
//! - 编码与封装：Media Foundation `IMFSinkWriter`（`MFCreateSinkWriterFromURL`）输出 H.264 MP4，
//!   输入优先 `MFVideoFormat_RGB32`（由 SinkWriter 自动做 RGB→NV12 转换），失败时回退到
//!   软件 BGRA→NV12 转换后写入。
//! - 视频 + 可选音轨（麦克风 winmm waveIn PCM 与系统播放声音 WASAPI loopback 混合为
//!   44.1 kHz 单声道 PCM → MF AAC）；录制中可暂停/继续、开关麦克风、静音系统声音与点击位置标记。
//! - 导出（[`export_recording`]）：裁剪、重设画质、排除音轨导出 MP4，或按帧率/画质导出 GIF。
//! - 同一进程内同一时刻只允许一个录制；`stop` 触发线程收尾（`Finalize`）并返回 [`RecordingInfo`]。

mod audio;
mod capture;
mod editor;
mod encoder;
mod gif;

pub use editor::{
    default_export_path, export_recording, export_recording_clips, export_recording_segments,
    extract_frame, probe, validate_export_options, ExportFormat, ExportOptions, ExportSegment,
    GIF_MAX_DURATION_SECS,
    GIF_MAX_DIMENSION, MediaInfo,
};

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::GetLocalTime;

use capture::GdiCapture;
use audio::{MicCapture, SystemCapture};
use encoder::{AudioConfig, VideoEncoder, TICKS_PER_SEC};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Debug)]
pub struct RecordOptions {
    pub output_dir: PathBuf,
    pub fps: u32,
    pub quality: u8,
    pub region: Option<Rect>,
    pub capture_cursor: bool,
    /// 是否采集系统播放声音（WASAPI loopback；无播放设备时自动忽略并隐藏开关）。
    pub audio_loopback: bool,
    /// 是否开启麦克风音轨（系统无录音设备时忽略；录制中可动态开关）。
    pub capture_mic: bool,
    /// 是否在画面中标记鼠标点击位置（录制中可动态开关）。
    pub show_clicks: bool,
}

/// 系统是否有可用麦克风设备（供界面决定是否显示麦克风开关）。
pub fn mic_available() -> bool {
    audio::mic_available()
}

/// 系统是否支持 WASAPI loopback 播放声音采集（供界面决定是否显示系统声音/静音开关）。
pub fn system_audio_available() -> bool {
    audio::system_audio_available()
}

#[derive(Clone, Debug)]
pub struct RecordingInfo {
    pub output_path: PathBuf,
    pub duration_secs: f32,
    pub frames: u64,
}

// ---------------------------------------------------------------------------
// Windows 多媒体计时器（winmm）：把系统定时器精度提高到 1ms，保证按 fps 节拍采集。
// ---------------------------------------------------------------------------
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uperiod: u32) -> u32;
    fn timeEndPeriod(uperiod: u32) -> u32;
}

struct TimerResolutionGuard;
impl TimerResolutionGuard {
    fn new() -> Self {
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}
impl Drop for TimerResolutionGuard {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
        }
    }
}

// ---------------------------------------------------------------------------
// 线程级 COM / Media Foundation 生命周期守卫
// ---------------------------------------------------------------------------
struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct MfGuard;
impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// 初始化当前线程的 COM（MTA）与 Media Foundation。失败时返回错误描述。
fn init_thread_mf() -> std::result::Result<(ComGuard, MfGuard), String> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() {
        return Err(format!("CoInitializeEx(MTA) 失败: {hr:?}"));
    }
    let com = ComGuard;
    if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
        drop(com);
        return Err(format!("MFStartup 失败: {e}"));
    }
    Ok((com, MfGuard))
}

// ---------------------------------------------------------------------------
// 全局“正在录制”互斥
// ---------------------------------------------------------------------------
static RECORDING_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 持有期间 `RECORDING_ACTIVE` 为 true；Drop（`Recorder` 被 stop 或 drop）时释放。
struct GlobalRecordingGuard;
impl Drop for GlobalRecordingGuard {
    fn drop(&mut self) {
        RECORDING_ACTIVE.store(false, Ordering::SeqCst);
    }
}

struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    mic_enabled: AtomicBool,
    system_enabled: AtomicBool,
    system_available: AtomicBool,
    show_clicks: AtomicBool,
    has_audio: AtomicBool,
    active: AtomicBool,
    error: Mutex<Option<String>>,
}

/// 录制句柄。`start` 立即返回，后台线程负责采集与编码；`stop` 或 Drop 时结束录制。
pub struct Recorder {
    shared: Arc<Shared>,
    join: Option<JoinHandle<Result<RecordingInfo>>>,
    _global: GlobalRecordingGuard,
    output_path: PathBuf,
}

impl Recorder {
    /// 开始录制。若已有录制在进行中、输出目录不可创建或采集/编码器初始化失败，返回 `Err`。
    pub fn start(opts: RecordOptions) -> Result<Self> {
        // 参数规整
        let fps = if opts.fps == 0 { 30 } else { opts.fps.min(120) };
        let mut opts = opts;
        opts.fps = fps;
        opts.quality = opts.quality.min(100);

        RECORDING_ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| anyhow!("已有录制正在进行中"))?;
        // 从这里开始任何错误路径都由 guard 释放全局标志
        let global = GlobalRecordingGuard;

        if opts.output_dir.as_os_str().is_empty() {
            bail!("输出目录为空");
        }
        std::fs::create_dir_all(&opts.output_dir)
            .with_context(|| format!("创建输出目录失败: {}", opts.output_dir.display()))?;
        let abs_dir = absolute_dir(&opts.output_dir)?;
        let output_path = unique_output_path(&abs_dir);

        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            mic_enabled: AtomicBool::new(opts.capture_mic),
            system_enabled: AtomicBool::new(false),
            system_available: AtomicBool::new(false),
            show_clicks: AtomicBool::new(opts.show_clicks),
            has_audio: AtomicBool::new(false),
            active: AtomicBool::new(false),
            error: Mutex::new(None),
        });

        let (init_tx, init_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);
        let thread_shared = Arc::clone(&shared);
        let thread_path = output_path.clone();
        let join = thread::Builder::new()
            .name("craftools-record".to_string())
            .spawn(move || recording_thread(thread_shared, opts, thread_path, init_tx))
            .context("启动录制线程失败")?;

        // 等待线程完成 COM/MF/采集/编码器的初始化，确保 start 返回成功时录制确实已就绪
        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                join: Some(join),
                _global: global,
                output_path,
            }),
            Ok(Err(msg)) => {
                let _ = join.join();
                bail!("启动录制失败: {msg}");
            }
            Err(_) => {
                let joined = join.join();
                let detail = match joined {
                    Ok(Err(e)) => format!("{e:#}"),
                    _ => "录制线程在初始化阶段意外退出".to_string(),
                };
                bail!("启动录制失败: {detail}");
            }
        }
    }

    /// 是否正在录制（后台线程处于活动状态且尚未请求停止）。
    pub fn is_recording(&self) -> bool {
        self.shared.active.load(Ordering::SeqCst) && !self.shared.stop.load(Ordering::SeqCst)
    }

    /// 本次录制的目标输出文件路径（仅供状态展示）。
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// 暂停/继续录制；暂停期间不采集画面、不累计时长，输出视频中不会包含暂停片段。
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    /// 动态开关麦克风：关闭时输出静音样本保持音轨连续。
    pub fn set_mic_enabled(&self, enabled: bool) {
        self.shared.mic_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn mic_enabled(&self) -> bool {
        self.shared.mic_enabled.load(Ordering::SeqCst)
    }

    /// 动态开关系统播放声音（WASAPI loopback）：关闭时输出静音样本保持音轨连续。
    pub fn set_system_enabled(&self, enabled: bool) {
        self.shared.system_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn system_enabled(&self) -> bool {
        self.shared.system_enabled.load(Ordering::SeqCst)
    }

    /// 本次录制是否实际启用了系统声音采集（无播放设备/loopback 初始化失败时为 false）。
    pub fn system_audio_available(&self) -> bool {
        self.shared.system_available.load(Ordering::SeqCst)
    }

    /// 动态开关点击位置标记。
    pub fn set_show_clicks(&self, show: bool) {
        self.shared.show_clicks.store(show, Ordering::SeqCst);
    }

    pub fn show_clicks(&self) -> bool {
        self.shared.show_clicks.load(Ordering::SeqCst)
    }

    /// 本次录制是否实际包含音轨（无录音设备或 AAC 初始化失败时为 false）。
    pub fn has_audio(&self) -> bool {
        self.shared.has_audio.load(Ordering::SeqCst)
    }

    /// 停止录制，等待后台线程完成封装，返回录制结果。
    pub fn stop(mut self) -> Result<RecordingInfo> {
        self.shared.stop.store(true, Ordering::SeqCst);
        let result = match self.join.take() {
            Some(handle) => finish_join(handle),
            None => Err(anyhow!("录制线程已结束")),
        };
        // self 在此处 Drop：GlobalRecordingGuard 释放全局录制标志
        result
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // 未调用 stop 就被 drop：通知线程停止并等待其收尾，避免线程/文件句柄泄漏
        if let Some(handle) = self.join.take() {
            self.shared.stop.store(true, Ordering::SeqCst);
            let _ = finish_join(handle);
        }
    }
}

fn finish_join(handle: JoinHandle<Result<RecordingInfo>>) -> Result<RecordingInfo> {
    match handle.join() {
        Ok(res) => res,
        Err(_) => Err(anyhow!("录制线程异常退出（panic）")),
    }
}

/// 探测当前环境是否支持录制（Media Foundation 可启动）。
pub fn is_supported() -> bool {
    let probe = thread::Builder::new()
        .name("craftools-record-probe".to_string())
        .spawn(|| {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_owned = hr.is_ok();
            let started = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.is_ok();
            if started {
                // 清理启动计数（MFStartup 的每次调用对应一次 MFShutdown）
                unsafe {
                    let _ = MFShutdown();
                }
            }
            if com_owned {
                unsafe { CoUninitialize() };
            }
            started
        });
    match probe {
        Ok(h) => h.join().unwrap_or(false),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// 录制线程
// ---------------------------------------------------------------------------

/// 线程内活动标志守卫：线程是否正常/异常退出都会把 `active` 置回 false。
struct ActiveGuard(Arc<Shared>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.active.store(false, Ordering::SeqCst);
    }
}

fn recording_thread(
    shared: Arc<Shared>,
    opts: RecordOptions,
    output_path: PathBuf,
    init_tx: mpsc::SyncSender<std::result::Result<(), String>>,
) -> Result<RecordingInfo> {
    let mut init_tx = Some(init_tx);
    macro_rules! fail_init {
        ($msg:expr) => {{
            let msg: String = $msg;
            if let Some(tx) = init_tx.take() {
                let _ = tx.send(Err(msg.clone()));
            }
            return Err(anyhow!(msg));
        }};
    }
    macro_rules! try_init {
        ($expr:expr, $what:expr) => {
            match $expr {
                Ok(v) => v,
                Err(e) => fail_init!(format!("{}: {e:#}", $what)),
            }
        };
    }

    let (_com, _mf) = match init_thread_mf() {
        Ok(g) => g,
        Err(msg) => fail_init!(msg),
    };
    let _timer = TimerResolutionGuard::new();

    let fps = opts.fps;
    // 初始化：GDI 采集 + 编码器（必须在同一录制线程内创建与使用）
    let mut cap = try_init!(
        GdiCapture::new(opts.region, opts.capture_cursor).context("初始化屏幕采集失败"),
        "初始化屏幕采集失败"
    );
    let width = cap.width();
    let height = cap.height();
    // 系统播放声音采集独立于初始开关启动，录制中可随时静音/恢复；设备不可用时为 None。
    let system_capture = if audio::system_audio_available() {
        SystemCapture::start()
    } else {
        None
    };
    let mic_dev_available = audio::mic_available();
    let audio_cfg = if mic_dev_available || system_capture.is_some() {
        Some(AudioConfig {
            sample_rate: audio::SAMPLE_RATE,
            channels: audio::CHANNELS,
        })
    } else {
        None
    };
    let mut enc = try_init!(
        VideoEncoder::new(&output_path, width, height, fps, opts.quality, audio_cfg)
            .context("初始化 H.264 编码器失败"),
        "初始化 H.264 编码器失败"
    );
    shared.has_audio.store(enc.has_audio(), Ordering::SeqCst);
    let mic = if enc.has_audio() && mic_dev_available {
        MicCapture::start()
    } else {
        None
    };
    let system_capture = if enc.has_audio() { system_capture } else { None };
    shared
        .system_available
        .store(system_capture.is_some(), Ordering::SeqCst);
    shared
        .system_enabled
        .store(system_capture.is_some() && opts.audio_loopback, Ordering::SeqCst);

    // 先标记为活动状态，再通知 start()：保证 start() 返回后 is_recording() 立即可见 true
    shared.active.store(true, Ordering::SeqCst);
    let _active_guard = ActiveGuard(Arc::clone(&shared));

    // 通知 start()：初始化成功
    if let Some(tx) = init_tx.take() {
        if tx.send(Ok(())).is_err() {
            // 调用方已放弃等待
            enc.abandon();
            drop(enc);
            let _ = std::fs::remove_file(&output_path);
            return Err(anyhow!("录制启动被取消"));
        }
    }

    let frame_bytes = width as usize * height as usize * 4;
    let mut frame_buf = vec![0u8; frame_bytes];
    let ticks_per_frame = (TICKS_PER_SEC + fps as i64 - 1) / fps as i64;
    let frame_interval = Duration::from_nanos(1_000_000_000u64 / fps as u64);
    let max_consecutive_failures = fps.max(10) * 2; // 持续约 2 秒采集失败则中止

    // 活动时间：暂停期间不推进，视频时间戳与时长均以活动时间为准。
    let mut active = Duration::ZERO;
    let mut last_wall = Instant::now();
    let mut next_frame = Duration::ZERO;
    let mut frames: u64 = 0;
    let mut last_ts: i64 = -ticks_per_frame;
    let mut consecutive_failures: u32 = 0;
    let mut runtime_err: Option<anyhow::Error> = None;
    let audio_rate = audio::SAMPLE_RATE as u64;
    let mut audio_written: u64 = 0;
    let mut audio_pending: VecDeque<i16> = VecDeque::new();
    let mut sys_pending: VecDeque<f32> = VecDeque::new();
    let sys_ratio = system_capture
        .as_ref()
        .map(|s| s.sample_rate() as f64 / audio::SAMPLE_RATE as f64)
        .unwrap_or(1.0);
    let mut sys_pos: f64 = 0.0;
    let mut audio_ok = enc.has_audio();

    loop {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        if shared.paused.load(Ordering::SeqCst) {
            last_wall = Instant::now();
            if let Some(m) = &mic {
                let _ = m.drain();
            }
            if let Some(s) = &system_capture {
                let _ = s.drain();
            }
            audio_pending.clear();
            sys_pending.clear();
            sys_pos = 0.0;
            thread::sleep(Duration::from_millis(8));
            continue;
        }
        let now_wall = Instant::now();
        active += now_wall.saturating_duration_since(last_wall);
        last_wall = now_wall;
        if active < next_frame {
            let rem = next_frame - active;
            thread::sleep(rem.min(Duration::from_millis(3)));
            continue;
        }
        next_frame += frame_interval;
        if next_frame + frame_interval < active {
            next_frame = active + frame_interval;
        }

        cap.set_show_clicks(shared.show_clicks.load(Ordering::SeqCst));
        match cap.grab(&mut frame_buf) {
            Ok(()) => {
                consecutive_failures = 0;
                let mut ts = active.as_nanos() as i64 / 100;
                if ts <= last_ts {
                    ts = last_ts + 1;
                }
                if let Err(e) = enc.write_frame(&frame_buf, ts, ticks_per_frame) {
                    runtime_err = Some(e);
                    break;
                }
                last_ts = ts;
                frames += 1;
            }
            Err(e) => {
                consecutive_failures += 1;
                if consecutive_failures == 1 && frames == 0 {
                    *shared.error.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some(format!("{e:#}"));
                }
                if consecutive_failures > max_consecutive_failures {
                    runtime_err = Some(e.context("屏幕采集连续失败"));
                    break;
                }
            }
        }

        // 音轨跟随活动时间：麦克风与系统声音各自按开关混入，关时补零静音；时间戳单调递增。
        if enc.has_audio() && audio_ok {
            let mic_on = shared.mic_enabled.load(Ordering::SeqCst);
            let sys_on = shared.system_enabled.load(Ordering::SeqCst) && system_capture.is_some();
            if let Some(m) = &mic {
                let fresh = m.drain();
                if mic_on {
                    audio_pending.extend(fresh);
                }
            }
            if !mic_on {
                audio_pending.clear();
            }
            if let Some(s) = &system_capture {
                let fresh = s.drain();
                if sys_on {
                    sys_pending.extend(fresh);
                }
            }
            if !sys_on {
                sys_pending.clear();
                sys_pos = 0.0;
            }
            let target = (active.as_secs_f64() * audio_rate as f64) as u64;
            while audio_written < target {
                let todo = (target - audio_written).min(1024) as usize;
                let mut bytes = vec![0u8; todo * 2];
                for i in 0..todo {
                    let mic_s = if mic_on {
                        audio_pending.pop_front().unwrap_or(0)
                    } else {
                        0
                    };
                    let sys_s = if sys_on {
                        next_system_sample(&mut sys_pending, sys_ratio, &mut sys_pos)
                    } else {
                        0
                    };
                    let mixed = (mic_s as i32 + sys_s as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                    bytes[i * 2..i * 2 + 2].copy_from_slice(&mixed.to_le_bytes());
                }
                let ts = (audio_written as i64 * TICKS_PER_SEC) / audio_rate as i64;
                let dur = ((todo as i64 * TICKS_PER_SEC) / audio_rate as i64).max(1);
                if enc.write_audio(&bytes, ts, dur).is_err() {
                    audio_ok = false;
                    break;
                }
                audio_written += todo as u64;
            }
            if audio_pending.len() > audio_rate as usize * 2 {
                let excess = audio_pending.len() - audio_rate as usize * 2;
                audio_pending.drain(..excess);
            }
            let sys_cap_len = (system_capture.as_ref().map(|s| s.sample_rate()).unwrap_or(0) as usize) * 3;
            if sys_cap_len > 0 && sys_pending.len() > sys_cap_len {
                let excess = sys_pending.len() - sys_cap_len;
                sys_pending.drain(..excess);
                sys_pos = (sys_pos - excess as f64).max(0.0);
            }
        }
    }

    drop(system_capture);
    drop(mic);
    shared.active.store(false, Ordering::SeqCst);
    drop(frame_buf);
    drop(cap);

    // 收尾：即使中途出错也先 Finalize，尽量留下可播放文件
    let frames_written = enc.frames_written();
    if frames_written == 0 {
        // 没有任何样本：SinkWriter::Finalize 会以“接收器未处理任何示例”失败且不会生成可播放文件
        enc.abandon();
        drop(enc);
        let _ = std::fs::remove_file(&output_path);
        let last_err = shared
            .error
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        bail!(
            "未采集到任何帧{}",
            last_err.map(|e| format!("（最后一次采集错误: {e}）")).unwrap_or_default()
        );
    }
    let finalize_res = enc.finalize();
    drop(enc);

    if let Some(e) = runtime_err {
        return Err(e);
    }
    finalize_res?;

    let duration_ticks = last_ts.max(0) + ticks_per_frame;
    let duration_secs = duration_ticks as f32 / TICKS_PER_SEC as f32;
    Ok(RecordingInfo {
        output_path,
        duration_secs,
        frames: frames_written,
    })
}

/// 从原生采样率的系统声音队列中线性插值取出一个 44.1 kHz 单声道 i16 样本。
fn next_system_sample(queue: &mut VecDeque<f32>, ratio: f64, pos: &mut f64) -> i16 {
    if queue.len() < 2 {
        return 0;
    }
    let i = pos.floor() as usize;
    if i + 1 >= queue.len() {
        return 0;
    }
    let frac = (*pos - i as f64) as f32;
    let s = queue[i] * (1.0 - frac) + queue[i + 1] * frac;
    *pos += ratio;
    let advance = pos.floor() as usize;
    if advance > 0 {
        let n = advance.min(queue.len());
        queue.drain(..n);
        *pos -= advance as f64;
        if *pos < 0.0 {
            *pos = 0.0;
        }
    }
    (s * 32767.0).clamp(-32768.0, 32767.0) as i16
}

// ---------------------------------------------------------------------------
// 输出路径与时间命名
// ---------------------------------------------------------------------------

fn absolute_dir(dir: &Path) -> Result<PathBuf> {
    if dir.is_absolute() {
        Ok(dir.to_path_buf())
    } else {
        let cwd = std::env::current_dir().context("获取当前工作目录失败")?;
        Ok(cwd.join(dir))
    }
}

fn local_datetime() -> (u16, u16, u16, u16, u16, u16) {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    (st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond)
}

/// 生成 `Record_YYYYMMDD_HHMMSS.mp4`；若同名文件已存在则追加 `_1`、`_2`… 避免覆盖。
fn unique_output_path(dir: &Path) -> PathBuf {
    let (year, month, day, hour, minute, second) = local_datetime();
    let base = format!("Record_{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}");
    let mut candidate = dir.join(format!("{base}.mp4"));
    let mut n = 1u32;
    while candidate.exists() {
        candidate = dir.join(format!("{base}_{n}.mp4"));
        n += 1;
    }
    candidate
}

// ---------------------------------------------------------------------------
// 合成帧自测辅助（与真实录制共用同一编码器路径）
// ---------------------------------------------------------------------------

/// 把一帧合成测试画面写入 BGRA 缓冲区（自上而下，尺寸 `width`x`height`）。
///
/// 画面包含：彩色渐变背景、顶部红色条带 / 底部蓝色条带（用于校验方向）、
/// 随帧移动的竖直亮条以及左上角的帧计数二进制块（每帧内容不同，便于检验运动）。
pub fn render_synthetic_frame(buf: &mut [u8], width: usize, height: usize, frame: u64) {
    assert_eq!(buf.len(), width * height * 4);
    let w = width.max(1);
    let h = height.max(1);
    let bar_w = (w / 8).max(2);
    let phase = (frame as usize * bar_w) % w;
    let strip = (h / 10).max(1);

    for y in 0..h {
        let row = &mut buf[y * width * 4..(y + 1) * width * 4];
        for x in 0..w {
            let mut b = (x * 200 / w) as u8;
            let mut g = (y * 200 / h) as u8 + 30;
            let mut r = 60u8;
            if y < strip {
                // 顶部：纯红
                r = 255;
                g = 0;
                b = 0;
            } else if y >= h - strip {
                // 底部：纯蓝
                r = 0;
                g = 0;
                b = 255;
            }
            // 移动的竖向亮条（白色）
            let dx = (x + w - phase) % w;
            if dx < bar_w && y >= strip && y < h - strip {
                r = 255;
                g = 255;
                b = 255;
            }
            // 左上角帧计数（16 位二进制，白=1 黑=0），位于顶部红条下方
            let bit_y0 = strip + (strip / 3).max(1);
            let bit_h = (strip / 2).max(1);
            if y >= bit_y0 && y < bit_y0 + bit_h {
                let bit_w = (w / 24).max(2);
                let bit_x0 = (w / 40).max(1);
                for bit in 0..16u32 {
                    let bx0 = bit_x0 + bit as usize * (bit_w + 1);
                    if x >= bx0 && x < bx0 + bit_w {
                        let on = (frame >> bit) & 1 == 1;
                        let v = if on { 255u8 } else { 0u8 };
                        r = v;
                        g = v;
                        b = v;
                    }
                }
            }
            row[x * 4] = b;
            row[x * 4 + 1] = g;
            row[x * 4 + 2] = r;
            row[x * 4 + 3] = 255;
        }
    }
}

/// 自测辅助：用合成帧走与真实录制相同的编码路径写出 MP4。
///
/// `seconds` 秒、`fps` 帧率、`width`x`height`（偶数且 >= 16）、`quality` 0..=100。
/// 不做实时等待（尽快编码），返回录制信息。
pub fn selftest_synthetic(
    output_dir: &Path,
    seconds: f32,
    fps: u32,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<RecordingInfo> {
    let fps = if fps == 0 { 30 } else { fps.min(240) };
    let total_frames = ((seconds.max(0.0) * fps as f32).round() as u64).max(1);
    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("创建输出目录失败: {}", output_dir.display()))?;
    let abs_dir = absolute_dir(output_dir)?;
    let output_path = unique_output_path(&abs_dir);

    let handle = thread::Builder::new()
        .name("craftools-record-selftest".to_string())
        .spawn(move || -> Result<RecordingInfo> {
            let (_com, _mf) = init_thread_mf().map_err(|m| anyhow!(m))?;
            let mut enc = VideoEncoder::new(&output_path, width, height, fps, quality, None)?;
            let mut buf = vec![0u8; width as usize * height as usize * 4];
            let ticks_per_frame = (TICKS_PER_SEC + fps as i64 - 1) / fps as i64;
            for i in 0..total_frames {
                render_synthetic_frame(&mut buf, width as usize, height as usize, i);
                let ts = i as i64 * TICKS_PER_SEC / fps as i64;
                enc.write_frame(&buf, ts, ticks_per_frame)?;
            }
            enc.finalize()?;
            Ok(RecordingInfo {
                output_path: output_path.clone(),
                duration_secs: total_frames as f32 / fps as f32,
                frames: total_frames,
            })
        })
        .context("启动自测编码线程失败")?;
    finish_join(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 串行化依赖全局录制状态/真实桌面的测试（cargo test 默认多线程并行）。
    static REAL_CAPTURE_LOCK: Mutex<()> = Mutex::new(());

    fn selftest_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("craftools-record-tests").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn synthetic_mp4_is_valid_container() {
        let dir = selftest_dir("synthetic");
        let info = selftest_synthetic(&dir, 2.0, 30, 640, 360, 75).expect("synthetic encode");
        assert_eq!(info.frames, 60);
        assert!((info.duration_secs - 2.0).abs() < 0.01);
        assert!(info.output_path.exists(), "output file missing");
        let data = std::fs::read(&info.output_path).expect("read mp4");
        assert!(data.len() > 10 * 1024, "mp4 too small: {} bytes", data.len());
        assert_eq!(&data[4..8], b"ftyp", "missing ftyp box at offset 4");
        let name = info.output_path.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("Record_") && name.ends_with(".mp4"), "unexpected name {name}");
    }

    #[test]
    fn concurrent_start_is_rejected_or_skipped_without_desktop() {
        if !is_supported() {
            eprintln!("Media Foundation unavailable; skipping concurrent-start test");
            return;
        }
        let _serial = REAL_CAPTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = selftest_dir("concurrent");
        let opts = RecordOptions {
            output_dir: dir.clone(),
            fps: 30,
            quality: 60,
            region: Some(Rect { x: 0, y: 0, w: 320, h: 240 }),
            capture_cursor: false,
            audio_loopback: false,
            capture_mic: false,
            show_clicks: false,
        };
        let first = match Recorder::start(opts.clone()) {
            Ok(r) => r,
            Err(e) => {
                // 无交互式桌面（如服务会话）时跳过真实采集验证
                eprintln!("screen capture unavailable, skipping concurrent-start test: {e:#}");
                return;
            }
        };
        assert!(first.is_recording());
        let second = Recorder::start(opts);
        assert!(second.is_err(), "second concurrent Recorder::start must fail");
        let third = Recorder::start(RecordOptions {
            output_dir: dir.clone(),
            fps: 30,
            quality: 60,
            region: None,
            capture_cursor: false,
            audio_loopback: false,
            capture_mic: false,
            show_clicks: false,
        });
        assert!(third.is_err());
        thread::sleep(Duration::from_millis(500));
        let info = first.stop().expect("stop recording");
        assert!(info.frames >= 5, "expected some frames, got {}", info.frames);
        assert!(info.output_path.exists());
        let data = std::fs::read(&info.output_path).expect("read real mp4");
        assert!(data.len() > 1024);
        assert_eq!(&data[4..8], b"ftyp");
        // stop 之后可以重新开始录制
        let again = Recorder::start(RecordOptions {
            output_dir: dir,
            fps: 30,
            quality: 60,
            region: Some(Rect { x: 0, y: 0, w: 160, h: 120 }),
            capture_cursor: true,
            audio_loopback: true,
            capture_mic: false,
            show_clicks: true,
        });
        if let Ok(r) = again {
            thread::sleep(Duration::from_millis(250));
            let info2 = r.stop().expect("stop second recording");
            assert!(info2.frames >= 1);
        }
    }

    #[test]
    fn drop_releases_global_lock() {
        if !is_supported() {
            return;
        }
        let _serial = REAL_CAPTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = selftest_dir("drop");
        let opts = RecordOptions {
            output_dir: dir,
            fps: 30,
            quality: 50,
            region: Some(Rect { x: 0, y: 0, w: 320, h: 240 }),
            capture_cursor: false,
            audio_loopback: false,
            capture_mic: false,
            show_clicks: false,
        };
        if let Ok(r) = Recorder::start(opts.clone()) {
            thread::sleep(Duration::from_millis(200));
            drop(r); // 未调用 stop，Drop 应停止线程并释放全局锁
            let second = Recorder::start(opts).expect("start after drop");
            let _ = second.stop();
        }
    }

    #[test]
    fn synthetic_frame_orientation_markers() {
        let mut buf = vec![0u8; 64 * 48 * 4];
        render_synthetic_frame(&mut buf, 64, 48, 3);
        // 顶部条带为红（B=0,G=0,R=255），底部条带为蓝（B=255,G=0,R=0）
        let top = &buf[32 * 4..32 * 4 + 3];
        assert_eq!(top, &[0, 0, 255]);
        let bottom_row = 47usize;
        let bottom_off = (bottom_row * 64 + 32) * 4;
        let bottom = &buf[bottom_off..bottom_off + 3];
        assert_eq!(bottom, &[255, 0, 0]);
    }
}
