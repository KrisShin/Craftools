//! craftools-capture — 区域截图/标注/复制保存/贴图窗口。
//!
//! 公开 API：
//! - [`start_region_capture`]：冻结屏幕并在独立线程显示全屏浮层（框选、矩形/圆形/箭头/自由画笔/文字/马赛克/序号
//!   标注，标注完成后可选中修改；复制/保存/贴图/区域录屏/OCR）；
//! - [`start_region_select_for_record`]：录屏选区浮层，拖拽选区完成后经 `on_action(Record(rect))` 回传；
//! - [`pin_image_from_clipboard`]：读取剪贴板图片并在独立线程创建置顶贴图窗口；
//! - [`pin_image_bytes`]：直接用 BGRA 像素创建贴图窗口（供合成结果/外部调用）；
//! - [`find_mouse`]：在光标所在显示器上显示压暗 + 聚光灯动画以定位鼠标；
//! - [`ocr_available`]：OCR 能力是否可用（已安装 PP-OCRv6 组件包或系统 OCR 语言包）。

mod annot;
mod bgra;
mod capture;
mod clipboard;
mod draw;
mod find_mouse;
mod gdi;
mod ocr;
mod ort;
mod paint;
mod pin;
mod ppocr;
mod qr;
mod save;
mod scrollshot;
#[cfg(test)]
mod smoke;
mod winpick;
mod wutil;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context, Result};

pub use bgra::ImageBuf;
pub use find_mouse::find_mouse;
pub use pin::{pin_image_bytes, pin_image_from_clipboard};

/// OCR 能力是否可用（已安装 PP-OCRv6 组件包，或系统 Windows OCR 语言包可用）；
/// 不可用时界面不展示 OCR 能力入口。
pub fn ocr_available() -> bool {
    ocr::is_available()
}

/// 屏幕矩形（物理像素，虚拟屏幕坐标系）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 截图浮层工具条触发的跨模块动作（由调用方决定如何处理）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureAction {
    /// 使用截图选区直接开始区域录屏（虚拟屏幕物理像素坐标）。
    Record(Rect),
    /// 文字识别完成：返回已清理中文分隔空格的文本与实际使用的识别引擎名称，
    /// 由调用方展示可编辑结果窗口（不再直接覆盖剪贴板并关闭）。
    TextRecognized { text: String, engine: String },
    /// 二维码解码完成：返回二维码内容，由调用方展示可编辑结果窗口。
    QrDecoded { text: String },
    /// 操作结果提示（例如 OCR 识别完成/失败、保存完成），用于驱动状态栏 Toast 或系统通知；
    /// `reveal` 为已保存文件的路径，系统通知点击后可在资源管理器中定位该文件。
    Notice { ok: bool, text: String, reveal: Option<PathBuf> },
}

pub type CaptureActionHandler = Arc<dyn Fn(CaptureAction) + Send + Sync>;

/// 区域截图选项。
#[derive(Clone)]
pub struct CaptureOptions {
    /// PNG 保存目录（不存在时自动创建）。
    pub save_dir: PathBuf,
    /// 选区完成时是否自动把结果复制到剪贴板（工具条仍可继续操作）。
    pub auto_copy: bool,
    /// 工具条是否显示“贴图”按钮。
    pub allow_pin: bool,
    /// 工具条动作回调（区域录屏/OCR 结果提示）；`None` 时仅执行内置剪贴板/保存逻辑。
    pub on_action: Option<CaptureActionHandler>,
}

/// 开始区域截图。校验/创建保存目录并抓取屏幕后立即返回；浮层窗口与消息循环在独立线程运行。
///
/// 调用方可以是任意线程；若屏幕抓取或线程创建失败则返回 `Err`。
pub fn start_region_capture(opts: CaptureOptions) -> Result<()> {
    wutil::ensure_dpi_aware();
    if opts.save_dir.as_os_str().is_empty() {
        bail!("保存目录为空");
    }
    std::fs::create_dir_all(&opts.save_dir)
        .with_context(|| format!("无法创建保存目录: {}", opts.save_dir.display()))?;
    let screen = capture::capture_screen()?;
    std::thread::Builder::new()
        .name("craftools-capture-overlay".to_string())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| capture::run_overlay(screen, opts, false)));
            if r.is_err() {
                eprintln!("[craftools-capture] 截图浮层线程异常退出");
            }
        })
        .context("无法创建截图浮层线程")?;
    Ok(())
}

/// 开始录屏选区：冻结屏幕并显示全屏选区浮层，拖拽完成（或选区过小/取消）后关闭，
/// 选中的虚拟屏幕矩形通过 `CaptureOptions.on_action(CaptureAction::Record(rect))` 回传。
pub fn start_region_select_for_record(opts: CaptureOptions) -> Result<()> {
    wutil::ensure_dpi_aware();
    let screen = capture::capture_screen()?;
    std::thread::Builder::new()
        .name("craftools-record-select".to_string())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                capture::run_overlay(screen, opts, true)
            }));
            if r.is_err() {
                eprintln!("[craftools-capture] 录屏选区浮层线程异常退出");
            }
        })
        .context("无法创建录屏选区线程")?;
    Ok(())
}
