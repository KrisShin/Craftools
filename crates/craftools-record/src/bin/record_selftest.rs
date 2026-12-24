//! craftools-record 自测程序：
//! 1) 用合成帧（彩色渐变 + 移动色条 + 帧计数块）走真实编码路径写出 2 秒 30fps 的 H.264 MP4；
//! 2) 校验文件存在、大小 > 10 KB、文件头含 `ftyp`；
//! 3) 若当前会话可采集桌面，再顺带用 GDI 真实录制主屏 1.5 秒做冒烟验证（失败不影响退出码）。
//!
//! 运行：`CARGO_TARGET_DIR=D:/WorkSpace/Craftools/target cargo run --bin record_selftest`
//! 输出目录可用环境变量 `CRAFTOOLS_RECORD_SELFTEST_DIR` 覆盖。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use craftools_record::{is_supported, selftest_synthetic, RecordOptions, Recorder, Rect};

fn default_output_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CRAFTOOLS_RECORD_SELFTEST_DIR") {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/agent-record/selftest")
}

fn check_mp4(path: &std::path::Path, min_bytes: u64) -> Result<u64> {
    if !path.exists() {
        bail!("文件不存在: {}", path.display());
    }
    let meta = std::fs::metadata(path).with_context(|| format!("读取元数据失败: {}", path.display()))?;
    let size = meta.len();
    let head = std::fs::read(path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    let ftyp_ok = head.len() >= 12 && &head[4..8] == b"ftyp";
    let head12: String = head
        .iter()
        .take(12)
        .map(|b| if b.is_ascii_graphic() { *b as char } else { '.' })
        .collect();
    println!("  路径: {}", path.display());
    println!("  大小: {size} 字节 ({:.1} KiB)", size as f64 / 1024.0);
    println!("  前 12 字节: [{head12}]  ftyp@4..8: {ftyp_ok}");
    if size < min_bytes {
        bail!("文件过小: {size} < {min_bytes} 字节");
    }
    if !ftyp_ok {
        bail!("文件头缺少 ftyp box");
    }
    Ok(size)
}

fn main() -> Result<()> {
    let out_dir = default_output_dir();
    println!("== craftools-record selftest ==");
    println!("输出目录: {}", out_dir.display());
    println!("is_supported() = {}", is_supported());

    // 1) 合成帧编码（640x360, 30fps, 2s, quality 75）
    println!("\n[1] 合成帧编码: 640x360 @ 30fps, 2.0s, quality=75");
    let t0 = Instant::now();
    let info = selftest_synthetic(&out_dir, 2.0, 30, 640, 360, 75).context("合成帧编码失败")?;
    let encode_time = t0.elapsed();
    println!(
        "  完成: frames={}, duration={:.3}s, 用时 {:.0} ms",
        info.frames,
        info.duration_secs,
        encode_time.as_secs_f64() * 1000.0
    );
    if info.frames != 60 {
        bail!("期望 60 帧，实际 {}", info.frames);
    }
    let size = check_mp4(&info.output_path, 10 * 1024)?;
    println!("  成功: {} 字节, > 10 KB 且含 ftyp", size);

    // 2) 真实 GDI 录制冒烟测试（失败不影响合成帧自测结论）
    println!("\n[2] GDI 真实屏幕录制冒烟测试");
    if !is_supported() {
        println!("  跳过: Media Foundation 不可用");
    } else {
        let scenarios: [(&str, Option<Rect>, u64); 3] = [
            ("区域 640x360, 约 1.5 秒", Some(Rect { x: 0, y: 0, w: 640, h: 360 }), 1500),
            ("奇数区域 321x241（应向下取偶为 320x240）, 约 0.6 秒", Some(Rect { x: 0, y: 0, w: 321, h: 241 }), 600),
            ("主显示器全屏 (region=None), 约 1.0 秒", None, 1000),
        ];
        for (label, region, ms) in scenarios {
            let opts = RecordOptions {
                output_dir: out_dir.clone(),
                fps: 30,
                quality: 70,
                region,
                capture_cursor: true,
                audio_loopback: false, // MVP 忽略音频
                capture_mic: false,
                show_clicks: false,
            };
            match Recorder::start(opts) {
                Ok(rec) => {
                    let recording = rec.is_recording();
                    let t_start = Instant::now();
                    std::thread::sleep(Duration::from_millis(ms));
                    let stop_res = rec.stop();
                    let real_secs = t_start.elapsed().as_secs_f64();
                    match stop_res {
                        Ok(info) => {
                            let sz = std::fs::metadata(&info.output_path).map(|m| m.len()).unwrap_or(0);
                            let ftyp = std::fs::read(&info.output_path)
                                .map(|d| d.len() >= 12 && &d[4..8] == b"ftyp")
                                .unwrap_or(false);
                            println!(
                                "  - {label}: is_recording={recording}, 实际 {real_secs:.3}s, frames={}, duration={:.3}s, 平均 {:.1} fps, {sz} 字节, ftyp={ftyp}",
                                info.frames,
                                info.duration_secs,
                                info.frames as f64 / real_secs.max(0.001),
                            );
                            if !ftyp || sz < 1024 {
                                println!("    ! 输出文件校验异常: {}", info.output_path.display());
                            }
                        }
                        Err(e) => println!("  - {label}: 停止失败（不影响合成帧自测结论）: {e:#}"),
                    }
                }
                Err(e) => {
                    println!("  - {label}: 跳过，当前会话无法采集屏幕（无交互式桌面/锁屏？）: {e:#}");
                    break;
                }
            }
        }
    }

    println!("\n== selftest PASSED ==");
    Ok(())
}
