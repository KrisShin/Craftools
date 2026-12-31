//! Craftools 原生前端层：Direct2D / DirectComposition / DirectWrite 设备与窗口、
//! Liquid Glass 主题材质、统一的图标登记表与位图缓存、即时模式控件与文本编辑器、
//! 以及从 egui 迁移出来的识别结果（大爆炸分词）窗口。
//!
//! 设计取舍：
//! - 只依赖 `windows` 0.58（启用 Direct2D/DirectWrite/D3D11/DXGI/DComp/WIC/HiDpi/Shell 特性）、
//!   `craftools-icons` 与工作区已有的 `png`，不引入第三方 UI 框架或渲染库。
//! - 颜色统一使用预乘字节 `Color`（与现有 egui 主题参数同口径），向 D2D 笔刷转换时才还原为
//!   直通 alpha；这样 `glass.rs`/`theme.rs` 的材质数值可以逐值移植，便于与 egui 金样对比。
//! - 设备在每个 UI 线程共享（窗口线程与离屏测试各自创建），每个窗口独立持有交换链与 DComp visual；
//!   离屏出图走 WIC + D2D 软件目标，不创建窗口、不依赖桌面会话，供快照测试与官网截图替代方案使用。
//! - 窗口层负责生命周期、DPI、DWM 亚克力与输入事件队列；控件、文本编辑与具体页面按阶段迁移。
//!
//! 公共绘制函数直接封装 D2D/DirectWrite 的 `unsafe` 调用，安全性注释统一写在模块级：调用方
//! 只需保证传入的 `ID2D1RenderTarget` 处于 `BeginDraw`/`EndDraw` 之间且与线程亲和（窗口与离屏
//! 目标均由本 crate 在同一线程创建和提交）。

// 公共 unsafe 绘制封装的安全说明写在模块文档，不逐函数重复 `# Safety`。
#![allow(clippy::missing_safety_doc)]
// MSRV 1.85 尚无稳定 `slice::as_chunks`，继续使用 `chunks_exact(4)`。
#![allow(clippy::chunks_exact_to_as_chunks)]

pub mod color;
pub mod controls;
pub mod diag;
pub mod draw;
pub mod editor;
pub mod gallery;
pub mod gfx;
pub mod glass;
pub mod icon;
pub mod image;
pub mod input;
pub mod launcher;
pub mod material;
pub mod markdown;
pub mod palette;
pub mod preview;
pub mod recognize;
pub mod settings;
pub mod shell_icon;
pub mod snapshot;
pub mod theme_sync;
pub mod tokens;
pub mod ui;
pub mod widgets;
pub mod window;

pub use color::Color;
pub use editor::{EditorOptions, TextEditor};
pub use gfx::{Canvas, GfxDevice, Offscreen};
pub use icon::{IconCache, IconSlot, ShellIconRef};
pub use image::{BgraImage, ImageCache, ImageUv};
pub use input::{CursorKind, FrameInput, InputEvent, Modifiers, PointerButton};
pub use launcher::{
    draw_launcher_window, run_launcher_window, LauncherBridge, LauncherCategory, LauncherCommand,
    LauncherGlyph, LauncherModel, LauncherRow, LauncherState, QuickRow, RowAction, RowKind, QuickAction,
    StatusBadge, StatusLine, TopAction,
};
pub use material::{GlassSystem, Material, MaterialSpec, ShadowSpec};
pub use palette::{Palette, ThemeMode};
pub use theme_sync::{ThemeSnapshot, ThemeSync};
pub use settings::{
    draw_settings_window, run_settings_window, AwakeModeOption, AwakeOptionView, AwakeView, BookmarkView,
    DirTarget, DropDeviceView, DropFileView, DropIncomingView, DropPinPromptView, DropProgressView,
    DropResultView, DropStatusTone, DropTransferView, DropView, DurationChoice, FilmstripView, HotkeyRowView, IndexView,
    NoteEditView, PackStatusView, PackView,
    RuleView, SettingsBridge, SettingsCommand, SettingsModel, SettingsNoteView, SettingsState, SettingsStatus,
    SettingsTab, ThemeOption, TrayChoiceView, TrayMenuOptionView, UpdateView, VideoClipView, VideoEditorView,
    VideoPathTarget,
};
pub use preview::{
    draw_preview_window, run_preview_window, run_preview_window_with, PreviewBridge, PreviewCommand,
    PreviewContent, PreviewLayout, PreviewModel, PreviewState, PREVIEW_WINDOW_TITLE,
};
pub use recognize::{
    draw_recognize_window, run_window, ExplodeToken, RecognizeConfig, RecognizeKind, RecognizeState,
};
pub use ui::{Rect, Response, TextAlign, Ui, UiState, WidgetId};
pub use widgets::{flow_layout, BadgeTone, ButtonStyle};
pub use window::{WindowHandler, WindowHost, WindowOptions};
