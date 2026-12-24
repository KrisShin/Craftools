//! 麦克风采集：winmm waveIn（PCM 16-bit 单声道 44.1 kHz）轮询缓冲，样本放入共享队列。
//!
//! 选择 waveIn 而不是 WASAPI：实现简短、兼容所有 Windows 输入设备且无需 COM 专属线程；
//! 录制线程按活动时间从队列取样本，麦克风关闭或暂停期间用零样本补静音以保持音轨时间轴连续。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::*;

pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;

/// 当前系统是否有可用的录音设备（用于界面决定是否展示/启用麦克风开关）。
pub fn mic_available() -> bool {
    unsafe { waveInGetNumDevs() > 0 }
}

struct SharedQueue {
    samples: Mutex<VecDeque<i16>>,
    stop: AtomicBool,
}

/// 正在运行的麦克风采集线程；Drop 时停止并释放 waveIn 句柄。
pub struct MicCapture {
    shared: Arc<SharedQueue>,
    join: Option<JoinHandle<()>>,
}

impl MicCapture {
    pub fn start() -> Option<Self> {
        if !mic_available() {
            return None;
        }
        let shared = Arc::new(SharedQueue {
            samples: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("craftools-mic".to_string())
            .spawn(move || mic_thread(thread_shared))
            .ok()?;
        Some(Self {
            shared,
            join: Some(join),
        })
    }

    /// 取出当前已采集的全部 PCM 样本（交错 i16）。
    pub fn drain(&self) -> Vec<i16> {
        let mut q = self.shared.samples.lock().unwrap_or_else(|p| p.into_inner());
        q.drain(..).collect()
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn mic_thread(shared: Arc<SharedQueue>) {
    const BUF_BYTES: usize = 4096; // ~46ms 单声道 16-bit
    const BUF_COUNT: usize = 4;
    let mut hwi = HWAVEIN::default();
    let fmt = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * CHANNELS as u32 * (BITS_PER_SAMPLE as u32 / 8),
        nBlockAlign: CHANNELS * (BITS_PER_SAMPLE / 8),
        wBitsPerSample: BITS_PER_SAMPLE,
        cbSize: 0,
    };
    let res = unsafe { waveInOpen(Some(&mut hwi), WAVE_MAPPER, &fmt, 0, 0, CALLBACK_NULL) };
    if res != 0 {
        return;
    }
    let mut buffers: Vec<Vec<u8>> = (0..BUF_COUNT).map(|_| vec![0u8; BUF_BYTES]).collect();
    let mut headers: Vec<WAVEHDR> = buffers
        .iter_mut()
        .map(|b| WAVEHDR {
            lpData: windows::core::PSTR(b.as_mut_ptr()),
            dwBufferLength: BUF_BYTES as u32,
            ..Default::default()
        })
        .collect();
    for h in headers.iter_mut() {
        let _ = unsafe { waveInPrepareHeader(hwi, h, std::mem::size_of::<WAVEHDR>() as u32) };
        let _ = unsafe { waveInAddBuffer(hwi, h, std::mem::size_of::<WAVEHDR>() as u32) };
    }
    unsafe {
        let _ = waveInStart(hwi);
    }
    while !shared.stop.load(Ordering::SeqCst) {
        let mut rearm: Vec<usize> = Vec::new();
        for (i, h) in headers.iter().enumerate() {
            if (h.dwFlags & WHDR_DONE) != 0 {
                let bytes = h.dwBytesRecorded as usize;
                if bytes >= 2 && bytes <= buffers[i].len() {
                    let samples: Vec<i16> = buffers[i][..bytes]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| i16::from_le_bytes(*c))
                        .collect();
                    let mut q = shared.samples.lock().unwrap_or_else(|p| p.into_inner());
                    q.extend(samples);
                    // 上限约 2 秒，防止消费端长时间暂停时内存增长。
                    let cap = SAMPLE_RATE as usize * 2;
                    while q.len() > cap {
                        q.pop_front();
                    }
                }
                rearm.push(i);
            }
        }
        for i in rearm {
            let h = &mut headers[i];
            let _ = unsafe { waveInUnprepareHeader(hwi, h, std::mem::size_of::<WAVEHDR>() as u32) };
            h.dwBytesRecorded = 0;
            h.dwFlags = 0;
            let _ = unsafe { waveInPrepareHeader(hwi, h, std::mem::size_of::<WAVEHDR>() as u32) };
            let _ = unsafe { waveInAddBuffer(hwi, h, std::mem::size_of::<WAVEHDR>() as u32) };
        }
        thread::sleep(Duration::from_millis(5));
    }
    unsafe {
        let _ = waveInStop(hwi);
        let _ = waveInReset(hwi);
        for h in headers.iter_mut() {
            let _ = waveInUnprepareHeader(hwi, h, std::mem::size_of::<WAVEHDR>() as u32);
        }
        let _ = waveInClose(hwi);
    }
}


// ---------------------------------------------------------------------------
// 系统播放声音采集（WASAPI loopback）：默认播放设备输出混音 → 单声道 f32 队列
// ---------------------------------------------------------------------------

use windows::core::GUID;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_LOCAL: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

struct SysSharedQueue {
    samples: Mutex<VecDeque<f32>>,
    stop: AtomicBool,
}

/// 系统播放声音采集线程；`sample_rate` 为原生混音采样率，消费端据此重采样到 44.1 kHz。
pub struct SystemCapture {
    shared: Arc<SysSharedQueue>,
    join: Option<JoinHandle<()>>,
    sample_rate: u32,
}

impl SystemCapture {
    /// 启动 loopback 采集；无播放设备、COM 或 WASAPI 初始化失败时返回 None。
    pub fn start() -> Option<Self> {
        let shared = Arc::new(SysSharedQueue {
            samples: Mutex::new(VecDeque::new()),
            stop: AtomicBool::new(false),
        });
        let (tx, rx) = std::sync::mpsc::sync_channel::<Option<u32>>(1);
        let thread_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("craftools-sysaudio".to_string())
            .spawn(move || system_audio_thread(thread_shared, tx))
            .ok()?;
        match rx.recv_timeout(Duration::from_millis(2000)) {
            Ok(Some(sample_rate)) => Some(Self {
                shared,
                join: Some(join),
                sample_rate,
            }),
            _ => {
                shared.stop.store(true, Ordering::SeqCst);
                let _ = join.join();
                None
            }
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 取出当前已采集的单声道 f32 样本（范围约 -1..1）。
    pub fn drain(&self) -> Vec<f32> {
        let mut q = self.shared.samples.lock().unwrap_or_else(|p| p.into_inner());
        q.drain(..).collect()
    }
}

impl Drop for SystemCapture {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct SysComGuard;
impl Drop for SysComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// 探测当前系统是否具备 WASAPI loopback 采集能力（用于界面决定是否显示系统声音开关）。
pub fn system_audio_available() -> bool {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        // UI 线程已以 STA 初始化 COM 时返回 RPC_E_CHANGED_MODE：COM 仍可用，且不应由我们反初始化。
        let _com = hr.is_ok().then_some(SysComGuard);
        (|| -> windows::core::Result<()> {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            if mix.is_null() {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
            let res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                0,
                0,
                mix,
                None,
            );
            CoTaskMemFree(Some(mix as *const core::ffi::c_void));
            res
        })()
        .is_ok()
    }
}

fn system_audio_thread(shared: Arc<SysSharedQueue>, init_tx: std::sync::mpsc::SyncSender<Option<u32>>) {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _com = hr.is_ok().then_some(SysComGuard);
        let setup = (|| -> windows::core::Result<(u32, u16, u16, bool, IAudioClient, IAudioCaptureClient)> {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            if mix.is_null() {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
            let fmt = *mix;
            let tag = fmt.wFormatTag;
            let mut is_float = tag == WAVE_FORMAT_IEEE_FLOAT_TAG;
            if tag == WAVE_FORMAT_EXTENSIBLE as u16 && fmt.cbSize >= 22 {
                let ext = mix as *const WAVEFORMATEXTENSIBLE;
                let sub = std::ptr::read_unaligned(std::ptr::addr_of!((*ext).SubFormat));
                is_float = sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_LOCAL;
            }
            let rate = fmt.nSamplesPerSec.max(8_000);
            let channels = fmt.nChannels.max(1);
            let bits = fmt.wBitsPerSample.max(8);
            let init_res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                0,
                0,
                mix,
                None,
            );
            CoTaskMemFree(Some(mix as *const core::ffi::c_void));
            init_res?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok((rate, channels, bits, is_float, client, capture))
        })();
        let (rate, channels, bits, is_float, client, capture) = match setup {
            Ok(v) => v,
            Err(_) => {
                let _ = init_tx.send(None);
                return;
            }
        };
        let _ = init_tx.send(Some(rate));

        let cap_len = rate as usize * 5;
        while !shared.stop.load(Ordering::SeqCst) {
            loop {
                let packet = match capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(_) => break,
                };
                if packet == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                if capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }
                if frames > 0 {
                    let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null();
                    let stereo: Vec<f32> = if silent {
                        vec![0.0; frames as usize]
                    } else {
                        downmix_frames(data, frames as usize, channels as usize, bits, is_float)
                    };
                    let mut q = shared.samples.lock().unwrap_or_else(|p| p.into_inner());
                    q.extend(stereo);
                    while q.len() > cap_len {
                        q.pop_front();
                    }
                }
                let _ = capture.ReleaseBuffer(frames);
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = client.Stop();
    }
}

/// 把 WASAPI 交错帧下混为单声道 f32（仅调用方持有有效数据指针时调用）。
unsafe fn downmix_frames(data: *mut u8, frames: usize, channels: usize, bits: u16, is_float: bool) -> Vec<f32> {
    let bytes_per_sample = (bits as usize / 8).max(1);
    let stride = bytes_per_sample * channels;
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let base = data.add(f * stride);
        let mut sum = 0.0f32;
        for c in 0..channels {
            let p = base.add(c * bytes_per_sample);
            let v = if is_float {
                if bits == 32 {
                    std::ptr::read_unaligned(p as *const f32)
                } else if bits == 64 {
                    std::ptr::read_unaligned(p as *const f64) as f32
                } else {
                    0.0
                }
            } else if bits == 16 {
                std::ptr::read_unaligned(p as *const i16) as f32 / 32768.0
            } else if bits == 24 {
                let b0 = *p as i32;
                let b1 = *p.add(1) as i32;
                let b2 = *p.add(2) as i8 as i32;
                ((b0 | (b1 << 8) | (b2 << 16)) as f32) / 8_388_608.0
            } else if bits == 32 {
                std::ptr::read_unaligned(p as *const i32) as f32 / 2_147_483_648.0
            } else {
                0.0
            };
            sum += v;
        }
        out.push((sum / channels as f32).clamp(-1.0, 1.0));
    }
    out
}
