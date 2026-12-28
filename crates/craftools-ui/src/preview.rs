//! 原生独立预览窗口（Craftools · 预览）：图片、文本、Markdown 与重文件预览。
//!
//! 设计取舍：
//! - 预览是置顶、不抢焦点、无边框的独立 D2D/DComp 窗口（标题带可拖动），启动器保持满宽；
//!   应用主线程通过 `PreviewBridge` 下发内容快照与物理像素布局并消费关闭/打开命令。
//! - 图片与重文件缩略图以 `BgraImage` + `ImageCache` 复用 D2D 位图；文本与 Markdown 用
//!   DirectWrite 排版并缓存（内容、宽度或主题变化才重建），滚动只重绘不重新解析。
//! - Markdown 渲染器在 `crate::markdown` 中：解析与排版分离，链接按命中区域点击后回传 URL。
//! - 窗口以 `WS_EX_NOACTIVATE` 显示（`show_no_activate`），点击或拖动不会把键盘焦点从启动器
//!   抢走；失焦关闭由应用侧统一处理，与启动器/设置窗口保持一致。
//! - 首次显示才创建 D3D/D2D 设备（`WindowHost::new_auto`），隐藏时不占用图形内存。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::time::Duration;

use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextLayout, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL,
};

use crate::color::Color;
use crate::draw;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{icon_def, IconCache, IconSlot};
use crate::image::{BgraImage, ImageCache, ImageUv};
use crate::input::{FrameInput, InputEvent};
use crate::markdown::{self, Block, MarkdownAction, MarkdownPlan};
use crate::palette::Palette;
use crate::theme_sync::ThemeSync;
use crate::tokens;
use crate::ui::{Rect, TextAlign, Ui, UiState, WidgetId};
use crate::widgets::ButtonStyle;
use crate::window::{WindowHandler, WindowHost, WindowOptions};

pub const PREVIEW_WINDOW_TITLE: &str = "Craftools · 预览";

const HEADER_H: f32 = 36.0;
const PAD_X: f32 = 16.0;
const PAD_TOP: f32 = 10.0;
const PAD_BOTTOM: f32 = 12.0;
const CLOSE_SIZE: f32 = 28.0;
const OPEN_BUTTON_H: f32 = 30.0;
const SEMI: DWRITE_FONT_WEIGHT = DWRITE_FONT_WEIGHT(600);
const VK_ESCAPE: u32 = 0x1B;
const VK_TAB: u32 = 0x09;
const VK_SPACE: u32 = 0x20;

/// 预览窗口内容类型（由应用侧缓存预览结果后下发）。
#[derive(Clone, Debug, Default)]
pub enum PreviewContent {
    #[default]
    Empty,
    Loading {
        info: String,
    },
    Image {
        image: Option<BgraImage>,
        info: String,
        error: Option<String>,
        openable: bool,
    },
    Text {
        content: String,
        truncated: bool,
        omitted: u64,
        info: String,
        error: Option<String>,
        openable: bool,
    },
    Markdown {
        content: String,
        truncated: bool,
        omitted: u64,
        info: String,
        error: Option<String>,
        openable: bool,
    },
    Info {
        info: String,
    },
}

/// 预览窗口只读快照。
#[derive(Clone, Debug)]
pub struct PreviewModel {
    pub item_name: String,
    pub path: Option<PathBuf>,
    pub icon: IconSlot,
    pub content: PreviewContent,
}

impl Default for PreviewModel {
    fn default() -> Self {
        Self {
            item_name: String::new(),
            path: None,
            icon: IconSlot::PreviewDoc,
            content: PreviewContent::Empty,
        }
    }
}

/// 窗口物理像素矩形（x, y, width, height）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewLayout {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 预览窗口回传给应用主线程的动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewCommand {
    Close,
    OpenPath(PathBuf),
    OpenUrl(String),
}

struct BridgeInner {
    model: Arc<PreviewModel>,
    layout: Option<PreviewLayout>,
    commands: Vec<PreviewCommand>,
}

/// 应用主线程与原生预览窗口线程之间的共享桥。
pub struct PreviewBridge {
    inner: Mutex<BridgeInner>,
    model_gen: AtomicU64,
    layout_gen: AtomicU64,
    visible: AtomicBool,
    shutdown: AtomicBool,
    waiter: Mutex<Option<Thread>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl PreviewBridge {
    pub fn new(model: PreviewModel, wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(BridgeInner {
                model: Arc::new(model),
                layout: None,
                commands: Vec::new(),
            }),
            model_gen: AtomicU64::new(1),
            layout_gen: AtomicU64::new(0),
            visible: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            waiter: Mutex::new(None),
            wake: Box::new(wake),
        })
    }

    fn set_waiter(&self, thread: Thread) {
        *self.waiter.lock().unwrap_or_else(|p| p.into_inner()) = Some(thread);
    }

    fn unpark_waiter(&self) {
        if let Some(t) = self.waiter.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            t.unpark();
        }
    }

    pub fn set_model(&self, model: PreviewModel) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).model = Arc::new(model);
        self.model_gen.fetch_add(1, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn model_generation(&self) -> u64 {
        self.model_gen.load(Ordering::SeqCst)
    }

    pub fn model(&self) -> Arc<PreviewModel> {
        Arc::clone(&self.inner.lock().unwrap_or_else(|p| p.into_inner()).model)
    }

    pub fn set_layout(&self, layout: PreviewLayout) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner.layout.as_ref() == Some(&layout) {
            return;
        }
        inner.layout = Some(layout);
        drop(inner);
        self.layout_gen.fetch_add(1, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn layout(&self) -> Option<PreviewLayout> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).layout
    }

    pub fn layout_generation(&self) -> u64 {
        self.layout_gen.load(Ordering::SeqCst)
    }

    pub fn request_show(&self) {
        self.visible.store(true, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn request_hide(&self) {
        self.visible.store(false, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn visible_requested(&self) -> bool {
        self.visible.load(Ordering::SeqCst)
    }

    pub fn take_commands(&self) -> Vec<PreviewCommand> {
        std::mem::take(&mut self.inner.lock().unwrap_or_else(|p| p.into_inner()).commands)
    }

    pub fn push_command(&self, cmd: PreviewCommand) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .commands
            .push(cmd);
        (self.wake)();
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.visible.store(false, Ordering::SeqCst);
        self.unpark_waiter();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

struct MarkdownCache {
    key: usize,
    width: f32,
    dark: bool,
    plan: MarkdownPlan,
}

struct TextCache {
    key: usize,
    width: f32,
    layout: IDWriteTextLayout,
    height: f32,
}

/// 预览窗口线程内持有的跨帧状态。
pub struct PreviewState {
    pub close_requested: bool,
    images: ImageCache,
    /// 当前图片位图 id；预览换文件时立即清空旧缓存，避免历史大图长期占用内存。
    last_image: Option<u64>,
    markdown: Option<MarkdownCache>,
    text: Option<TextCache>,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewState {
    pub fn new() -> Self {
        Self {
            close_requested: false,
            images: ImageCache::new(),
            last_image: None,
            markdown: None,
            text: None,
        }
    }

    /// 清空所有绑定到图形设备的缓存（窗口隐藏或离开预览时调用）。
    pub(crate) fn release_graphics(&mut self) {
        self.images.clear();
        self.last_image = None;
        self.markdown = None;
        self.text = None;
    }

    /// 当前图片位图缓存条目数（测试诊断用）。
    pub fn image_cache_len(&self) -> usize {
        self.images.len()
    }
}

struct PreviewHandler {
    bridge: Arc<PreviewBridge>,
    theme_sync: Arc<ThemeSync>,
    theme: crate::theme_sync::ThemeSnapshot,
    state: PreviewState,
    icons: IconCache,
    ui_state: UiState,
}

impl PreviewHandler {
    fn new(bridge: Arc<PreviewBridge>, theme_sync: Arc<ThemeSync>) -> Self {
        let theme = theme_sync.snapshot();
        Self {
            bridge,
            theme_sync,
            theme,
            state: PreviewState::new(),
            icons: IconCache::new(),
            ui_state: UiState::new(),
        }
    }
}

impl WindowHandler for PreviewHandler {
    fn paint(&mut self, canvas: &mut Canvas<'_>, input: &FrameInput) {
        self.state.close_requested = false;
        if input.events.iter().any(|ev| {
            matches!(
                ev,
                InputEvent::KeyDown { vk, modifiers }
                    if (*vk == VK_ESCAPE || *vk == VK_TAB || *vk == VK_SPACE) && !modifiers.alt
            )
        }) {
            self.state.close_requested = true;
        }
        self.theme = self.theme_sync.snapshot();
        let palette = self.theme.palette();
        let model = self.bridge.model();
        let action = draw_preview_window(
            canvas,
            &palette,
            &mut self.icons,
            input,
            &mut self.ui_state,
            &mut self.state,
            &model,
            false,
        );
        if let Some(cmd) = action {
            self.bridge.push_command(cmd);
        }
        if self.state.close_requested {
            self.bridge.push_command(PreviewCommand::Close);
        }
    }

    fn should_close(&self) -> bool {
        self.bridge.is_shutdown()
    }

    fn wants_repaint(&self) -> bool {
        self.icons.has_pending_shell_icons()
    }

    fn on_hidden(&mut self) {
        self.icons.clear();
        self.ui_state.clear_graphics_cache();
        self.state.release_graphics();
    }
}

/// 运行原生预览窗口线程循环，直到桥被关闭。
pub fn run_preview_window(
    bridge: Arc<PreviewBridge>,
    theme_sync: Arc<ThemeSync>,
) -> anyhow::Result<()> {
    run_preview_window_with(bridge, theme_sync, |_| {})
}

/// 同 [`run_preview_window`]，窗口首次显示后回调一次宿主，供探针/示例读取 DWM 与窗口状态。
pub fn run_preview_window_with<F>(
    bridge: Arc<PreviewBridge>,
    theme_sync: Arc<ThemeSync>,
    on_ready: F,
) -> anyhow::Result<()>
where
    F: FnOnce(&WindowHost),
{
    bridge.set_waiter(std::thread::current());
    let snap = theme_sync.snapshot();
    let options = WindowOptions {
        title: PREVIEW_WINDOW_TITLE.to_string(),
        width: 640.0,
        height: 560.0,
        visible: false,
        always_on_top: true,
        no_activate: true,
        tool_window: true,
        dark: snap.is_dark(),
        backdrop: snap.backdrop,
        backdrop_opacity: snap.glass_opacity,
        backdrop_blur: snap.glass_blur,
        resizable: false,
        drag_band: PAD_TOP + HEADER_H,
        drag_exclude_right: PAD_X + CLOSE_SIZE + 8.0,
        ..Default::default()
    };
    let handler = Box::new(PreviewHandler::new(Arc::clone(&bridge), Arc::clone(&theme_sync)));
    let host = WindowHost::new_auto(options, handler)?;
    let mut shown = false;
    let mut last_theme = snap;
    let mut last_gen = bridge.model_generation();
    let mut last_layout = bridge.layout_generation();
    let mut on_ready = Some(on_ready);
    while host.pump_messages() && !bridge.is_shutdown() {
        let want = bridge.visible_requested();
        if want != shown {
            shown = want;
            if want {
                if let Some(l) = bridge.layout() {
                    host.set_bounds_px(l.x, l.y, l.w, l.h);
                }
                last_layout = bridge.layout_generation();
                last_gen = bridge.model_generation();
                host.show_no_activate();
                if let Some(cb) = on_ready.take() {
                    cb(&host);
                }
            } else {
                host.hide();
            }
        } else if shown {
            let lgen = bridge.layout_generation();
            if lgen != last_layout {
                last_layout = lgen;
                if let Some(l) = bridge.layout() {
                    host.set_bounds_px(l.x, l.y, l.w, l.h);
                }
            }
        }
        let now_theme = theme_sync.snapshot();
        if now_theme != last_theme {
            last_theme = now_theme;
            host.set_dwm(now_theme.is_dark(), now_theme.backdrop, now_theme.glass_opacity, now_theme.glass_blur);
        }
        let gen = bridge.model_generation();
        if gen != last_gen {
            last_gen = gen;
            host.request_repaint();
        }
        if shown && host.wants_repaint() {
            host.request_repaint();
        }
        if !bridge.is_shutdown() {
            std::thread::park_timeout(Duration::from_millis(if shown { 20 } else { 80 }));
        }
        std::thread::park_timeout(Duration::from_millis(0));
    }
    Ok(())
}

/// 不翻译、按原文省略（用于预览文件名与路径等用户内容）。
fn elide_raw(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, max_w: f32) -> String {
    if max_w <= 12.0 || text.is_empty() {
        return String::new();
    }
    if ui.measure_raw(text, size, weight) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut probe: String = chars[..mid].iter().collect();
        probe.push('…');
        if ui.measure_raw(&probe, size, weight) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

fn wrapped_height(ui: &Ui<'_, '_>, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT, width: f32) -> f32 {
    let text = craftools_core::i18n::translate(text);
    if text.is_empty() {
        return 0.0;
    }
    let Some(fmt) = ui.text_format(size, weight, TextAlign::Leading, true) else {
        return size * 1.6;
    };
    match draw::create_layout(&ui.canvas.device.dwrite, &text, &fmt, width.max(8.0), 100_000.0) {
        Ok(layout) => {
            let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            if unsafe { layout.GetMetrics(&mut m) }.is_ok() && m.height > 0.0 {
                m.height
            } else {
                size * 1.6
            }
        }
        Err(_) => size * 1.6,
    }
}

#[allow(clippy::too_many_arguments)]
fn flow_text(
    ui: &Ui<'_, '_>,
    text: &str,
    x: f32,
    y: f32,
    width: f32,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    color: Color,
) -> f32 {
    let h = wrapped_height(ui, text, size, weight, width);
    if h > 0.0 {
        ui.text_wrapped(text, Rect::new(x, y, width, h + 4.0), size, weight, color, TextAlign::Leading);
    }
    h
}

fn mono_text_layout(
    dwrite: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    content: &str,
    width: f32,
) -> Option<IDWriteTextLayout> {
    use windows::core::w;
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_WRAP,
    };
    let fmt = unsafe {
        dwrite.CreateTextFormat(
            w!("Consolas"),
            None::<&windows::Win32::Graphics::DirectWrite::IDWriteFontCollection>,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            11.5,
            w!("zh-cn"),
        )
    }
    .ok()?;
    let _ = unsafe { fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING) };
    let _ = unsafe { fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR) };
    let _ = unsafe { fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP) };
    let units: Vec<u16> = content.encode_utf16().collect();
    let units = if units.is_empty() { vec![b' ' as u16] } else { units };
    unsafe { dwrite.CreateTextLayout(&units, &fmt, width.max(16.0), 1_000_000.0) }.ok()
}

fn text_layout_height(layout: &IDWriteTextLayout) -> f32 {
    let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut m) }.is_ok() {
        m.height
    } else {
        0.0
    }
}

fn draw_open_button(
    ui: &mut Ui<'_, '_>,
    x: f32,
    y: f32,
) -> bool {
    let label = "用系统程序打开";
    let tw = ui.measure(label, 12.5, SEMI);
    let ic = icon_def(IconSlot::ButtonOpen).draw_size();
    let w = (tw + ic + 6.0 + 28.0).max(96.0);
    ui.button(
        "preview_open_external",
        Rect::new(x, y, w, OPEN_BUTTON_H),
        label,
        ButtonStyle::Primary,
        Some(IconSlot::ButtonOpen),
        true,
    )
    .clicked
}

/// 绘制并处理预览窗口一帧；返回需要回传给应用的动作（打开/关闭）。
#[allow(clippy::too_many_arguments)]
pub fn draw_preview_window(
    canvas: &mut Canvas<'_>,
    palette: &Palette,
    icons: &mut IconCache,
    input: &FrameInput,
    ui_state: &mut UiState,
    state: &mut PreviewState,
    model: &PreviewModel,
    draw_wallpaper: bool,
) -> Option<PreviewCommand> {
    let width = canvas.width;
    let height = canvas.height;
    let dpi = canvas.dpi;
    unsafe {
        if draw_wallpaper {
            crate::gallery::draw_wallpaper_bitmap(canvas);
        }
        let win_radius = (tokens::RADIUS_WINDOW / dpi.max(0.1))
            .min(width * 0.5)
            .min(height * 0.5)
            .max(0.0);
        glass::draw_glass_rect(canvas.rt, 0.0, 0.0, width, height, win_radius, &palette.glass.window);
    }
    let p = palette;
    let current_image = match &model.content {
        PreviewContent::Image { image: Some(img), .. } => Some(img.id),
        _ => None,
    };
    if current_image != state.last_image {
        state.images.clear();
        state.last_image = current_image;
    }
    if !matches!(&model.content, PreviewContent::Text { .. }) {
        state.text = None;
    }
    if !matches!(&model.content, PreviewContent::Markdown { .. }) {
        state.markdown = None;
    }
    let mut ui = Ui::new(canvas, p, icons, input, ui_state);
    let mut command: Option<PreviewCommand> = None;

    // 标题栏：拖动点阵、图标底板、名称/路径与关闭按钮。
    let chip = Rect::new(PAD_X + 15.0, PAD_TOP + 4.0, 28.0, 28.0);
    for col in 0..2 {
        for row in 0..3 {
            let cx = PAD_X + 1.2 + col as f32 * 3.4;
            let cy = chip.y + 14.0 - 4.2 + row as f32 * 4.2;
            ui.ellipse_fill(cx, cy, 1.05, 1.05, {
                let (r, g, b) = p.text_muted.straight_rgb();
                crate::color::Color::from_rgba_unmultiplied(r, g, b, 191)
            });
        }
    }
    ui.glass(chip, 8.0, &p.glass.control_active);
    ui.icon_slot(model.icon, chip.x + chip.w * 0.5, chip.y + chip.h * 0.5);
    let close_rect = Rect::new(width - PAD_X - CLOSE_SIZE, PAD_TOP + 4.0, CLOSE_SIZE, CLOSE_SIZE);
    if ui
        .icon_button("preview_close", close_rect, IconSlot::PreviewClose, true)
        .clicked
    {
        return Some(PreviewCommand::Close);
    }
    let title_x = chip.right() + 9.0;
    let title_w = (close_rect.x - 8.0 - title_x).max(40.0);
    let name = elide_raw(&ui, &model.item_name, 13.5, SEMI, title_w);
    ui.text_row_raw(&name, title_x, PAD_TOP + 2.0, title_w, 18.0, 13.5, SEMI, p.text, TextAlign::Leading);
    if let Some(path) = &model.path {
        let ps = path.display().to_string();
        let shown = elide_raw(&ui, &ps, 10.0, DWRITE_FONT_WEIGHT_NORMAL, title_w);
        ui.text_row_raw(
            &shown,
            title_x,
            PAD_TOP + 19.0,
            title_w,
            14.0,
            10.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            p.text_muted,
            TextAlign::Leading,
        );
    }
    let sep_y = PAD_TOP + HEADER_H + 6.0;
    ui.separator(PAD_X, width - PAD_X, sep_y, p.text_muted);

    let inner_x = PAD_X;
    let inner_w = (width - PAD_X * 2.0).max(40.0);
    let bottom = height - PAD_BOTTOM;
    let y = sep_y + 5.0;

    match &model.content {
        PreviewContent::Empty => {
            ui.text_wrapped(
                "选中文件后按 Tab / Space 查看预览",
                Rect::new(inner_x, y + 24.0, inner_w, 24.0),
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                p.text_muted,
                TextAlign::Center,
            );
        }
        PreviewContent::Loading { info } => {
            let h = flow_text(&ui, info, inner_x, y, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.text_muted);
            ui.text_wrapped(
                "正在生成预览…",
                Rect::new(inner_x, y + h + 24.0, inner_w, 24.0),
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                p.text_muted,
                TextAlign::Center,
            );
        }
        PreviewContent::Image { image, info, error, openable } => {
            let mut ty = y;
            ty += flow_text(&ui, info, inner_x, ty, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.text_muted);
            if let Some(err) = error {
                ty += flow_text(&ui, err, inner_x, ty, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.danger);
            }
            let reserve = if *openable && model.path.is_some() { 44.0 } else { 0.0 };
            let max_h = (bottom - ty - reserve).max(32.0);
            let mut image_bottom = ty;
            if let Some(img) = image {
                let iw = img.width as f32;
                let ih = img.height as f32;
                if iw > 0.0 && ih > 0.0 && inner_w > 16.0 && max_h > 16.0 {
                    let scale = (inner_w / iw).min(max_h / ih).clamp(0.01, 1.0);
                    let dw = iw * scale;
                    let dh = ih * scale;
                    let dest = Rect::new(inner_x + (inner_w - dw) * 0.5, ty + 6.0, dw, dh);
                    state.images.draw(ui.canvas.rt, img, dest, ImageUv::FULL, 1.0);
                    image_bottom = dest.bottom();
                }
            }
            if *openable {
                if let Some(path) = &model.path {
                    let by = (image_bottom + 8.0).min(bottom - OPEN_BUTTON_H).max(ty + 4.0);
                    if draw_open_button(&mut ui, inner_x, by) {
                        command = Some(PreviewCommand::OpenPath(path.clone()));
                    }
                }
            }
        }
        PreviewContent::Text { content, truncated, omitted, info, error, openable } => {
            let mut ty = y;
            ty += flow_text(&ui, info, inner_x, ty, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.text_muted);
            if *truncated {
                let warn = format!(
                    "仅显示前 {}（其余 {} 未显示）",
                    "256 KB",
                    format_size(*omitted)
                );
                ty += flow_text(&ui, &warn, inner_x, ty, inner_w, 11.0, DWRITE_FONT_WEIGHT_NORMAL, p.warning);
            }
            if let Some(err) = error {
                ty += flow_text(&ui, err, inner_x, ty, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.danger);
            }
            ty += 6.0;
            let reserve = if *openable && model.path.is_some() { 44.0 } else { 0.0 };
            let view_h = (bottom - ty - reserve).max(80.0);
            let viewport = Rect::new(inner_x, ty, inner_w, view_h);
            let key = content.as_ptr() as usize;
            let wrap = (inner_w - 8.0).max(32.0);
            let stale = state
                .text
                .as_ref()
                .map(|c| c.key != key || (c.width - wrap).abs() > 0.5)
                .unwrap_or(true);
            if stale {
                let layout = mono_text_layout(&ui.canvas.device.dwrite, content, wrap);
                state.text = layout.map(|layout| {
                    let h = text_layout_height(&layout);
                    TextCache { key, width: wrap, layout, height: h }
                });
            }
            if let Some(cache) = &state.text {
                let layout = cache.layout.clone();
                let content_h = cache.height + 4.0;
                ui.scroll_area(WidgetId::new("preview_text_scroll"), viewport, content_h, |ui, rect| {
                    unsafe { draw::draw_layout(ui.canvas.rt, &layout, rect.x, rect.y, p.text) };
                });
            }
            if *openable {
                if let Some(path) = &model.path {
                    if draw_open_button(&mut ui, inner_x, ty + view_h + 8.0) {
                        command = Some(PreviewCommand::OpenPath(path.clone()));
                    }
                }
            }
        }
        PreviewContent::Markdown { content, truncated, omitted, info, error, openable } => {
            let mut ty = y;
            ty += flow_text(&ui, info, inner_x, ty, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.text_muted);
            if *truncated {
                let warn = format!(
                    "仅显示前 {}（其余 {} 未显示）",
                    "256 KB",
                    format_size(*omitted)
                );
                ty += flow_text(&ui, &warn, inner_x, ty, inner_w, 11.0, DWRITE_FONT_WEIGHT_NORMAL, p.warning);
            }
            if let Some(err) = error {
                ty += flow_text(&ui, err, inner_x, ty, inner_w, 11.5, DWRITE_FONT_WEIGHT_NORMAL, p.danger);
            }
            ty += 6.0;
            let reserve = if *openable && model.path.is_some() { 44.0 } else { 0.0 };
            let view_h = (bottom - ty - reserve).max(80.0);
            let viewport = Rect::new(inner_x, ty, inner_w, view_h);
            let wrap = (inner_w - 8.0).max(64.0);
            let key = content.as_ptr() as usize;
            let dark = p.is_dark();
            let stale = state
                .markdown
                .as_ref()
                .map(|c| c.key != key || (c.width - wrap).abs() > 0.5 || c.dark != dark)
                .unwrap_or(true);
            if stale {
                let blocks: Vec<Block> = markdown::parse(content);
                let plan = markdown::layout_markdown(&ui, &blocks, p, wrap);
                state.markdown = Some(MarkdownCache { key, width: wrap, dark, plan });
            }
            if let Some(cache) = &state.markdown {
                let plan = &cache.plan;
                let clicked = ui.scroll_area(WidgetId::new("preview_md_scroll"), viewport, plan.height + 4.0, |ui, rect| {
                    markdown::draw_markdown(ui, plan, rect.x, rect.y, p)
                });
                if let Some(MarkdownAction::OpenUrl(url)) = clicked {
                    command = Some(PreviewCommand::OpenUrl(url));
                }
            }
            if *openable {
                if let Some(path) = &model.path {
                    if draw_open_button(&mut ui, inner_x, ty + view_h + 8.0) {
                        command = Some(PreviewCommand::OpenPath(path.clone()));
                    }
                }
            }
        }
        PreviewContent::Info { info } => {
            let h = flow_text(&ui, info, inner_x, y, inner_w, 12.0, DWRITE_FONT_WEIGHT_NORMAL, p.text_secondary);
            if let Some(path) = &model.path {
                if draw_open_button(&mut ui, inner_x, y + h + 10.0) {
                    command = Some(PreviewCommand::OpenPath(path.clone()));
                }
            }
        }
    }
    ui.end_frame();
    command
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;
    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}
