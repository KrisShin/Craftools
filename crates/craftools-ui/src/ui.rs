//! 立即模式界面上下文：持久 `UiState`（焦点、指针捕获、滚动偏移、文本格式缓存）+ 每帧
//! `Ui` 绘制/命中/控件辅助。
//!
//! 设计取舍：
//! - 沿用 egui 的「id + 矩形 + 每帧交互」模型，但不做自动布局：控件接收显式 `Rect`，
//!   布局由调用方或 `flow_layout` 决定；阶段 3 的 OCR 结果窗口与后续页面可逐步复用。
//! - 交互按下/抬起必须落在同一控件矩形内才算点击，指针按下期间 `active` 捕获该控件，
//!   用于按钮按下态与滑块/文本选区的拖动；点击其他控件或空白区域会清除文本焦点。
//! - 滚动区域通过 D2D 渲染目标的裁剪栈 + 平移变换实现，离屏目标与真机窗口共用同一
//!   `ID2D1RenderTarget` 绘制接口，因此离屏测试能覆盖裁剪与命中坐标换算。
//! - 文本格式按 (字号, 字重, 对齐, 是否换行) 缓存，避免每帧重复创建 DirectWrite 格式。

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, DWRITE_FONT_WEIGHT};

use crate::color::Color;
use crate::draw;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{icon_def, IconCache, IconSlot, ShellIconRef};
use crate::input::{CursorKind, FrameInput, InputEvent, PointerButton};
use crate::material::{Material, MaterialSpec};
use crate::palette::Palette;

/// 逻辑 DIP 矩形（左上角 + 宽高）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn from_ltrb(l: f32, t: f32, r: f32, b: f32) -> Self {
        Self { x: l, y: t, w: r - l, h: b - t }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self { x: self.x + dx, y: self.y + dy, w: (self.w - dx * 2.0).max(0.0), h: (self.h - dy * 2.0).max(0.0) }
    }

    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self { x: self.x + dx, y: self.y + dy, ..self }
    }

    pub fn intersect(self, other: Self) -> Self {
        let l = self.x.max(other.x);
        let t = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        Self { x: l, y: t, w: (r - l).max(0.0), h: (b - t).max(0.0) }
    }

    pub fn d2d(self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.right(), bottom: self.bottom() }
    }
}

/// 控件/编辑器持久标识（名称经 FNV-1a 哈希）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WidgetId(pub u64);

impl WidgetId {
    pub const fn from_u64(v: u64) -> Self {
        Self(v)
    }

    pub fn new(name: &str) -> Self {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in name.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        Self(h)
    }
}

impl From<&str> for WidgetId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

/// 文本对齐（映射 DirectWrite）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Leading,
    Center,
    Trailing,
}

/// 控件交互结果。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Response {
    pub rect: Rect,
    pub hovered: bool,
    /// 指针在本控件上按下（含按下保持）。
    pub pressed: bool,
    /// 在控件内按下并在控件内抬起。
    pub clicked: bool,
    /// 双击（同一控件 400ms 内两次点击）。
    pub double_clicked: bool,
    /// 控件值/文本发生变化。
    pub changed: bool,
    pub focused: bool,
    pub enabled: bool,
}

impl Response {
    pub fn with_changed(mut self, changed: bool) -> Self {
        self.changed = changed;
        self
    }
}

pub(crate) struct Interaction {
    pub hovered: bool,
    pub active: bool,
    pub pressed_this_frame: bool,
    pub clicked: bool,
    pub double_clicked: bool,
    pub pointer: Option<(f32, f32)>,
}

type FormatKey = (i32, i32, u8, bool);

/// 跨帧持久界面状态（单线程 UI 使用，不实现 Send/Sync）。
#[derive(Default)]
pub struct UiState {
    pub focus: Option<WidgetId>,
    pub hovered: Option<WidgetId>,
    pub cursor: CursorKind,
    /// 聚焦文本编辑器最近一次绘制的光标位置（窗口 DIP），供 IME 候选窗定位。
    pub ime_caret: Option<(f32, f32)>,
    active: Option<WidgetId>,
    scroll: HashMap<WidgetId, f32>,
    last_click: Option<(WidgetId, Instant)>,
    formats: RefCell<HashMap<FormatKey, IDWriteTextFormat>>,
    press_occurred: bool,
    press_handled: bool,
}

impl UiState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn scroll_offset(&self, id: WidgetId) -> f32 {
        self.scroll.get(&id).copied().unwrap_or(0.0)
    }

    pub fn set_scroll_offset(&mut self, id: WidgetId, offset: f32) {
        self.scroll.insert(id, offset.max(0.0));
    }

    pub fn is_focused(&self, id: WidgetId) -> bool {
        self.focus == Some(id)
    }

    /// 释放绑定到当前图形设备的 DWrite 文本格式缓存（窗口隐藏时调用）。
    pub(crate) fn clear_graphics_cache(&mut self) {
        self.formats.borrow_mut().clear();
    }

    pub(crate) fn active_matches(&self, id: WidgetId) -> bool {
        self.active == Some(id)
    }

    pub(crate) fn set_scroll(&mut self, id: WidgetId, offset: f32) {
        self.scroll.insert(id, offset.max(0.0));
    }
}

/// 每帧界面上下文：借用画布、调色板、图标缓存、输入快照与持久状态。
pub struct Ui<'a, 'b> {
    pub canvas: &'a mut Canvas<'b>,
    pub palette: &'a Palette,
    pub icons: &'a mut IconCache,
    pub input: &'a FrameInput,
    pub state: &'a mut UiState,
    scroll_offset: [f32; 2],
    clip_screen: Option<Rect>,
    /// 本帧尚未被滚动区域认领的滚轮增量；嵌套滚动时由内层先认领，避免内外层同时滚动。
    wheel_left: f32,
}

impl<'a, 'b> Ui<'a, 'b> {
    pub fn new(
        canvas: &'a mut Canvas<'b>,
        palette: &'a Palette,
        icons: &'a mut IconCache,
        input: &'a FrameInput,
        state: &'a mut UiState,
    ) -> Self {
        state.cursor = CursorKind::Arrow;
        state.hovered = None;
        state.ime_caret = None;
        state.press_occurred = input.left_pressed();
        state.press_handled = false;
        icons.poll_shell_icons(canvas.rt);
        Self {
            canvas,
            palette,
            icons,
            input,
            state,
            scroll_offset: [0.0, 0.0],
            clip_screen: None,
            wheel_left: input.wheel_delta(),
        }
    }

    /// 每帧结束时调用：本帧点击了空白区域则清除文本焦点；恢复默认箭头光标。
    pub fn end_frame(&mut self) {
        if self.state.press_occurred && !self.state.press_handled {
            self.state.focus = None;
        }
    }

    /// 当前内容坐标下的指针位置（滚动区域内会加上滚动偏移）。
    pub fn pointer_content(&self) -> Option<(f32, f32)> {
        self.input.pointer.map(|(x, y)| self.content_point(x, y))
    }

    /// 屏幕 DIP 坐标 → 当前滚动内容坐标。
    pub(crate) fn content_point(&self, x: f32, y: f32) -> (f32, f32) {
        (x + self.scroll_offset[0], y + self.scroll_offset[1])
    }

    fn clip_contains_screen(&self, x: f32, y: f32) -> bool {
        self.clip_screen.is_none_or(|c| c.contains(x, y))
    }

    /// 控件交互计算：悬停、按下捕获、点击（按下与抬起都在矩形内）、双击。
    pub(crate) fn interact(&mut self, id: WidgetId, rect: Rect, enabled: bool) -> Interaction {
        let pointer_screen = self.input.pointer;
        let pointer_content = self.pointer_content();
        let hovered = enabled
            && pointer_screen
                .zip(pointer_content)
                .is_some_and(|((sx, sy), (cx, cy))| self.clip_contains_screen(sx, sy) && rect.contains(cx, cy));
        if hovered {
            self.state.hovered = Some(id);
        }
        let mut pressed_this_frame = false;
        if enabled {
            for ev in &self.input.events {
                if let InputEvent::PointerDown { button: PointerButton::Left, x, y, .. } = ev {
                    let cx = *x + self.scroll_offset[0];
                    let cy = *y + self.scroll_offset[1];
                    if self.clip_contains_screen(*x, *y) && rect.contains(cx, cy) {
                        pressed_this_frame = true;
                        self.state.active = Some(id);
                        self.state.press_handled = true;
                    }
                }
            }
        }
        let active_before = self.state.active == Some(id);
        let mut clicked = false;
        let mut double_clicked = false;
        if self.input.left_released() && active_before {
            self.state.active = None;
            let release_pos = self.input.events.iter().rev().find_map(|e| match e {
                InputEvent::PointerUp { button: PointerButton::Left, x, y, .. } => Some((*x, *y)),
                _ => None,
            });
            if let Some((rx, ry)) = release_pos {
                let cx = rx + self.scroll_offset[0];
                let cy = ry + self.scroll_offset[1];
                if enabled && self.clip_contains_screen(rx, ry) && rect.contains(cx, cy) {
                    clicked = true;
                    let now = Instant::now();
                    match self.state.last_click {
                        Some((last_id, t)) if last_id == id && now.duration_since(t) <= Duration::from_millis(400) => {
                            double_clicked = true;
                            self.state.last_click = None;
                        }
                        _ => self.state.last_click = Some((id, now)),
                    }
                }
            }
        }
        // 窗口失焦或系统吞掉抬起消息时释放捕获，避免控件卡在按下态。
        if self.state.active == Some(id) && !self.input.pointer_down && !self.input.left_released() {
            self.state.active = None;
        }
        let active = (self.state.active == Some(id) && self.input.pointer_down) || pressed_this_frame;
        Interaction { hovered, active, pressed_this_frame, clicked, double_clicked, pointer: pointer_content }
    }

    // ---------- 绘制基础 ----------

    pub fn fill_rounded(&self, rect: Rect, radius: f32, color: Color) {
        unsafe {
            let rr = draw::rounded_rect(rect.x, rect.y, rect.right(), rect.bottom(), radius);
            draw::fill_rounded(self.canvas.rt, &rr, color);
        }
    }

    pub fn fill_rect(&self, rect: Rect, color: Color) {
        unsafe {
            draw::fill_rect(self.canvas.rt, rect.d2d(), color);
        }
    }

    pub fn stroke_rounded(&self, rect: Rect, radius: f32, color: Color, width: f32) {
        unsafe {
            let rr = draw::rounded_rect(rect.x, rect.y, rect.right(), rect.bottom(), radius);
            draw::stroke_rounded(self.canvas.rt, &rr, color, width, None);
        }
    }

    pub fn glass(&self, rect: Rect, radius: f32, spec: &MaterialSpec) {
        unsafe {
            glass::draw_glass_rect(self.canvas.rt, rect.x, rect.y, rect.right(), rect.bottom(), radius, spec);
        }
    }

    pub fn glass_material(&self, rect: Rect, radius: f32, material: Material) {
        self.glass(rect, radius, self.palette.material(material));
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, color: Color, width: f32) {
        unsafe {
            draw::draw_line(self.canvas.rt, x0, y0, x1, y1, color, width);
        }
    }

    /// 细分隔线：中段实、两端渐隐（与样式画廊一致）。
    pub fn separator(&self, x0: f32, x1: f32, y: f32, color: Color) {
        let mid = (x0 + x1) * 0.5;
        let line = Color::premul(color.r, color.g, color.b, 48);
        unsafe {
            let half = draw::rounded_rect(x0, y, mid, y + 1.0, 0.5);
            draw::fill_rr_gradient_h(self.canvas.rt, &half, Color::TRANSPARENT, line);
            let half2 = draw::rounded_rect(mid, y, x1, y + 1.0, 0.5);
            draw::fill_rr_gradient_h(self.canvas.rt, &half2, line, Color::TRANSPARENT);
        }
    }

    pub fn ellipse_fill(&self, cx: f32, cy: f32, rx: f32, ry: f32, color: Color) {
        if let Ok(brush) = unsafe { draw::solid_brush(self.canvas.rt, color) } {
            let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: cx, y: cy },
                radiusX: rx,
                radiusY: ry,
            };
            unsafe {
                self.canvas.rt.FillEllipse(&ellipse, &brush);
            }
        }
    }

    pub fn gradient_rounded_h(&self, rect: Rect, radius: f32, left: Color, right: Color) {
        unsafe {
            let rr = draw::rounded_rect(rect.x, rect.y, rect.right(), rect.bottom(), radius);
            draw::fill_rr_gradient_h(self.canvas.rt, &rr, left, right);
        }
    }

    pub fn gradient_rounded_v(&self, rect: Rect, radius: f32, top: Color, bottom: Color) {
        unsafe {
            let rr = draw::rounded_rect(rect.x, rect.y, rect.right(), rect.bottom(), radius);
            draw::fill_rr_gradient_v(self.canvas.rt, &rr, top, bottom);
        }
    }

    // ---------- 文本 ----------

    /// 取（并缓存）指定样式的 DirectWrite 文本格式。
    pub fn text_format(&self, size: f32, weight: DWRITE_FONT_WEIGHT, align: TextAlign, wrap: bool) -> Option<IDWriteTextFormat> {
        let key = ((size * 10.0).round() as i32, weight.0, align as u8, wrap);
        if let Some(f) = self.state.formats.borrow().get(&key) {
            return Some(f.clone());
        }
        let al = match align {
            TextAlign::Leading => windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_LEADING,
            TextAlign::Center => windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_CENTER,
            TextAlign::Trailing => windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        let fmt = draw::make_text_format(&self.canvas.device.dwrite, size, weight, al).ok()?;
        if wrap {
            let _ = unsafe {
                fmt.SetWordWrapping(windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_WRAP)
            };
        }
        self.state.formats.borrow_mut().insert(key, fmt.clone());
        Some(fmt)
    }

    pub fn measure(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT) -> f32 {
        let text = craftools_core::i18n::translate(text);
        self.measure_raw(&text, size, weight)
    }

    /// 不翻译、按原文测量宽度（用于文件名、笔记、识别结果等用户内容）。
    pub fn measure_raw(&self, text: &str, size: f32, weight: DWRITE_FONT_WEIGHT) -> f32 {
        let Some(fmt) = self.text_format(size, weight, TextAlign::Leading, false) else {
            return 0.0;
        };
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.canvas.device.dwrite.CreateTextLayout(&units, &fmt, 2000.0, 200.0) else {
                return 0.0;
            };
            let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_ok() {
                m.widthIncludingTrailingWhitespace
            } else {
                0.0
            }
        }
    }

    /// 估算行内垂直居中时的文本顶边（与样式画廊同口径）。
    pub fn vtop(y: f32, h: f32, size: f32) -> f32 {
        y + ((h - size * 1.32) * 0.5).max(0.0)
    }

    pub fn draw_text(&self, text: &str, rect: Rect, fmt: &IDWriteTextFormat, color: Color) {
        unsafe {
            draw::draw_text(self.canvas.rt, text, fmt, rect.d2d(), color);
        }
    }

    pub fn draw_layout(&self, layout: &windows::Win32::Graphics::DirectWrite::IDWriteTextLayout, x: f32, y: f32, color: Color) {
        unsafe {
            draw::draw_layout(self.canvas.rt, layout, x, y, color);
        }
    }

    pub fn text(&self, text: &str, rect: Rect, size: f32, weight: DWRITE_FONT_WEIGHT, color: Color, align: TextAlign) {
        let text = craftools_core::i18n::translate(text);
        self.text_raw(&text, rect, size, weight, color, align);
    }

    /// 不翻译、按原文绘制单行文本（用于用户内容）。
    pub fn text_raw(&self, text: &str, rect: Rect, size: f32, weight: DWRITE_FONT_WEIGHT, color: Color, align: TextAlign) {
        if let Some(fmt) = self.text_format(size, weight, align, false) {
            self.draw_text(text, rect, &fmt, color);
        }
    }

    pub fn text_wrapped(&self, text: &str, rect: Rect, size: f32, weight: DWRITE_FONT_WEIGHT, color: Color, align: TextAlign) {
        let text = craftools_core::i18n::translate(text);
        self.text_wrapped_raw(&text, rect, size, weight, color, align);
    }

    /// 不翻译、按原文绘制换行文本（用于用户内容）。
    pub fn text_wrapped_raw(&self, text: &str, rect: Rect, size: f32, weight: DWRITE_FONT_WEIGHT, color: Color, align: TextAlign) {
        if let Some(fmt) = self.text_format(size, weight, align, true) {
            self.draw_text(text, rect, &fmt, color);
        }
    }

    /// 在行内垂直居中绘制单行文本。
    #[allow(clippy::too_many_arguments)]
    pub fn text_row(&self, text: &str, x: f32, y: f32, w: f32, h: f32, size: f32, weight: DWRITE_FONT_WEIGHT, color: Color, align: TextAlign) {
        let ty = Self::vtop(y, h, size);
        self.text(text, Rect::new(x, ty, w, size * 1.6 + 4.0), size, weight, color, align);
    }

    /// 不翻译、按原文绘制行内垂直居中单行文本（用于用户内容）。
    #[allow(clippy::too_many_arguments)]
    pub fn text_row_raw(&self, text: &str, x: f32, y: f32, w: f32, h: f32, size: f32, weight: DWRITE_FONT_WEIGHT, color: Color, align: TextAlign) {
        let ty = Self::vtop(y, h, size);
        self.text_raw(text, Rect::new(x, ty, w, size * 1.6 + 4.0), size, weight, color, align);
    }

    // ---------- 图标 ----------

    pub fn icon(&mut self, icon: craftools_icons::Icon, cx: f32, cy: f32, size: f32, color: Color) {
        let rt = self.canvas.rt;
        let dpi = self.canvas.dpi;
        self.icons.draw_centered(rt, icon, cx, cy, size, color, dpi);
    }

    /// 按统一登记表绘制命名图标（尺寸、缩放、语义着色全部取自 `icon.rs`）。
    pub fn icon_slot(&mut self, slot: IconSlot, cx: f32, cy: f32) {
        let d = icon_def(slot);
        let color = d.color(self.palette);
        self.icon(d.icon, cx, cy, d.draw_size(), color);
    }

    /// 绘制真实品牌 Logo（多分辨率 PNG 帧），按物理像素选最近帧避免缩放发糊。
    pub fn brand_logo(&mut self, rect: Rect) {
        let rt = self.canvas.rt;
        let dpi = self.canvas.dpi;
        let size = rect.w.min(rect.h);
        self.icons.draw_brand_logo(rt, rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, size, dpi);
    }

    /// 绘制系统 Shell 图标（真实应用/文件关联图标）；提取失败返回 false，由调用方回退 SVG 字形。
    pub fn shell_icon(&mut self, icon: &ShellIconRef, cx: f32, cy: f32, size: f32) -> bool {
        let rt = self.canvas.rt;
        let dpi = self.canvas.dpi;
        self.icons.draw_shell_icon(rt, icon, cx, cy, size, dpi)
    }

    // ---------- 滚动区域 ----------

    /// 纵向滚动区域：处理滚轮（指针在区域内）、绘制裁剪内容与右侧滚动条。
    /// 闭包收到内容矩形（坐标与传入控件一致，纵向可超过 `viewport` 高度），内容通过
    /// `self.scroll_offset` 平移绘制，控件命中测试自动换算。
    ///
    /// 支持嵌套：裁剪矩形按外层当前变换压栈，平移变换在此基础上叠加内层偏移；
    /// 滚轮增量由内层滚动区域优先认领，只有内层不可滚动时才交给外层。
    pub fn scroll_area<R, F>(&mut self, id: WidgetId, viewport: Rect, content_height: f32, draw: F) -> R
    where
        F: FnOnce(&mut Ui<'a, 'b>, Rect) -> R,
    {
        let max_scroll = (content_height - viewport.h).max(0.0);
        let mut offset = self.state.scroll_offset(id).clamp(0.0, max_scroll);
        // viewport 位于当前滚动内容坐标系，指针需先换算到内容坐标再判断悬停。
        let hovered = self.input.pointer.is_some_and(|(x, y)| {
            let (px, py) = self.content_point(x, y);
            viewport.contains(px, py) && self.clip_contains_screen(x, y)
        });
        let delta = if hovered && max_scroll > 0.0 { self.wheel_left } else { 0.0 };
        let prev_offset = self.scroll_offset;
        let prev_clip = self.clip_screen;
        self.scroll_offset = [prev_offset[0], prev_offset[1] + offset];
        // 进入本层时 D2D 变换只含外层偏移，viewport 换算到屏幕坐标即减去外层累计偏移。
        let viewport_screen = viewport.translate(-prev_offset[0], -prev_offset[1]);
        self.clip_screen = Some(match prev_clip {
            Some(c) => c.intersect(viewport_screen),
            None => viewport_screen,
        });
        let rt = self.canvas.rt;
        let mut prev_transform = Matrix3x2::default();
        unsafe {
            rt.GetTransform(&mut prev_transform);
            // 裁剪矩形必须在滚动位移变换之前压栈：D2D 按压栈时的当前变换换算裁剪区域；
            // 当前变换已含外层滚动偏移，因此嵌套层裁剪区自然跟随外层内容。
            let clip = viewport.d2d();
            rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // 在调用方既有变换上叠加本层偏移，不能直接覆盖成 -offset，
            // 否则嵌套滚动内容会脱离外层滚动位置（表现为固定在屏幕上并被裁剪遮挡）。
            let t = Matrix3x2 { M32: prev_transform.M32 - offset, ..prev_transform };
            rt.SetTransform(&t);
        }
        let content_rect = Rect::new(viewport.x, viewport.y, viewport.w, content_height.max(viewport.h));
        let result = draw(self, content_rect);
        unsafe {
            rt.PopAxisAlignedClip();
            rt.SetTransform(&prev_transform);
        }
        // 滚轮在闭包绘制结束后才生效：闭包内的嵌套滚动区域先于外层认领增量，
        // 内容滚动在本帧闭包内的子区域已读过增量，外层若仍未认领即说明指针不在可滚动的内层上。
        // 偏移到下一帧绘制时生效（一帧延迟不可感知），滚动条则立即反映目标位置。
        if delta != 0.0 && self.wheel_left != 0.0 {
            self.wheel_left = 0.0;
            offset = (offset - delta).clamp(0.0, max_scroll);
            self.state.set_scroll(id, offset);
        }
        self.scroll_offset = prev_offset;
        self.clip_screen = prev_clip;

        if max_scroll > 0.0 {
            let track = Rect::new(viewport.right() - 4.0, viewport.y + 2.0, 3.0, (viewport.h - 4.0).max(0.0));
            let track_color = Color::from_rgba_unmultiplied(self.palette.text_muted.r, self.palette.text_muted.g, self.palette.text_muted.b, 44);
            self.fill_rounded(track, 1.5, track_color);
            let thumb_h = (viewport.h * viewport.h / content_height).max(24.0).min(viewport.h);
            let thumb_y = viewport.y + (viewport.h - thumb_h) * (offset / max_scroll);
            let thumb = Rect::new(track.x, thumb_y, 3.0, thumb_h);
            let thumb_color = Color::from_rgba_unmultiplied(self.palette.text_secondary.r, self.palette.text_secondary.g, self.palette.text_secondary.b, 140);
            self.fill_rounded(thumb, 1.5, thumb_color);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_uses_half_open_bounds_and_intersection_clamps() {
        let r = Rect::new(10.0, 20.0, 100.0, 40.0);
        assert!(r.contains(10.0, 20.0));
        assert!(r.contains(109.9, 59.9));
        assert!(!r.contains(110.0, 30.0));
        assert!(!r.contains(10.0, 60.0));
        let c = r.intersect(Rect::new(60.0, 0.0, 100.0, 30.0));
        assert_eq!(c, Rect::new(60.0, 20.0, 50.0, 10.0));
        let empty = r.intersect(Rect::new(200.0, 200.0, 10.0, 10.0));
        assert_eq!(empty.w, 0.0);
        assert_eq!(empty.h, 0.0);
    }

    #[test]
    fn widget_ids_are_stable_and_distinct_for_names() {
        assert_eq!(WidgetId::new("editor_a"), WidgetId::new("editor_a"));
        assert_ne!(WidgetId::new("editor_a"), WidgetId::new("editor_b"));
        assert_eq!(WidgetId::from("copy_all"), WidgetId::new("copy_all"));
    }
}
