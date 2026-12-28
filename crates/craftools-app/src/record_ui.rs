//! 区域录屏的屏幕叠加界面：选区状态边框、3 秒倒计时与悬浮控制条。
//!
//! 设计取舍：
//! - 边框条绘制在选区**外侧**（4px），悬浮控制条优先放在选区上方/下方外侧，
//!   这样 GDI 采集选区画面时不会把自己的状态边框和控制条录进视频。
//! - 使用独立线程 + 普通 Win32 分层窗口（GDI 绘制），不依赖主窗口显示/焦点；
//!   主窗口隐藏时依然能看到倒计时与控制条，点击控制条也不会抢走前台应用焦点。
//! - 状态（倒计时/录制中/暂停/麦克风/点击标记）保存在共享状态中，主线程修改后通过
//!   `WM_APP_REFRESH` 让叠加线程重绘；控制条点击通过 `Emitter` 发回事件由主线程操作录制器。

use std::cell::Cell;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use craftools_icons::{self, Icon};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::hotkeys::{AppEvent, Emitter};
use craftools_capture::Rect as CaptureRect;

const CLASS_NAME: &str = "CraftoolsRecordOverlayWnd";
const WM_APP_REFRESH: u32 = WM_APP + 31;
const TIMER_ID: usize = 1;
const COUNTDOWN_SECS: f32 = 3.0;
/// `Win32_UI_Controls` feature 未启用时 Windows crate 不导出该常量；值取自 WinUser.h。
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Countdown,
    Starting,
    Recording,
    Closed,
}

#[derive(Clone, Debug)]
struct UiShared {
    phase: Phase,
    rect: CaptureRect,
    paused: bool,
    mic_on: bool,
    mic_available: bool,
    sys_on: bool,
    sys_available: bool,
    show_clicks: bool,
    cancel_sent: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BarAction {
    Stop,
    Pause,
    Mic,
    System,
    Clicks,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BarKind {
    Stop,
    Pause,
    Toggle,
}

#[derive(Clone, Debug)]
struct BarButton {
    action: BarAction,
    rect: RECT,
    icon: Icon,
    label: &'static str,
    active: bool,
    kind: BarKind,
}

#[derive(Clone, Debug)]
struct ControlLayout {
    width: i32,
    height: i32,
    icon_px: i32,
    buttons: Vec<BarButton>,
    dividers: Vec<RECT>,
}

fn bar_tooltip(action: BarAction, s: &UiShared) -> &'static str {
    match action {
        BarAction::Stop => "停止录制",
        BarAction::Pause if s.paused => "继续录制",
        BarAction::Pause => "暂停录制",
        BarAction::Mic if s.mic_on => "麦克风 开",
        BarAction::Mic => "麦克风 关",
        BarAction::System if s.sys_on => "系统声音 开",
        BarAction::System => "系统声音 关",
        BarAction::Clicks if s.show_clicks => "点击标记 开",
        BarAction::Clicks => "点击标记 关",
    }
}

type BarSpec = (BarAction, Icon, &'static str, bool, BarKind);

/// 录屏控制条分组：第一组为录制控制（停止/暂停），第二组为声音与点击开关；
/// 不可用的能力（如未检测到麦克风）直接不生成按钮，与设置页按能力展示的规则一致。
fn bar_groups(s: &UiShared) -> Vec<Vec<BarSpec>> {
    let controls = vec![
        (BarAction::Stop, Icon::Stop, bar_tooltip(BarAction::Stop, s), false, BarKind::Stop),
        (
            BarAction::Pause,
            if s.paused { Icon::Play } else { Icon::Pause },
            bar_tooltip(BarAction::Pause, s),
            s.paused,
            BarKind::Pause,
        ),
    ];
    let mut toggles = Vec::new();
    if s.mic_available {
        toggles.push((BarAction::Mic, Icon::Mic, bar_tooltip(BarAction::Mic, s), s.mic_on, BarKind::Toggle));
    }
    if s.sys_available {
        toggles.push((BarAction::System, Icon::Volume, bar_tooltip(BarAction::System, s), s.sys_on, BarKind::Toggle));
    }
    toggles.push((BarAction::Clicks, Icon::Mouse, bar_tooltip(BarAction::Clicks, s), s.show_clicks, BarKind::Toggle));
    vec![controls, toggles]
}

/// 与截图工具条一致的紧凑布局：24px 图标按钮、3px 间距、组间 8px 分隔线。
fn compute_control_layout(s: &UiShared, scale: f32) -> ControlLayout {
    let sc = scale.max(0.5);
    let margin = (4.0 * sc).round().max(2.0) as i32;
    let btn_h = (24.0 * sc).round().max(18.0) as i32;
    let gap = (3.0 * sc).round().max(2.0) as i32;
    let divider_w = (8.0 * sc).round().max(4.0) as i32;
    let icon_px = (15.0 * sc).round().clamp(11.0, 40.0) as i32;
    let btn_w = btn_h + (2.0 * sc).round() as i32;
    let height = margin * 2 + btn_h;
    let groups = bar_groups(s);
    let mut buttons = Vec::new();
    let mut dividers = Vec::new();
    let mut x = margin;
    for (gi, group) in groups.iter().enumerate() {
        if gi > 0 {
            let dh = (13.0 * sc).round().max(8.0) as i32;
            dividers.push(RECT {
                left: x + divider_w / 2,
                top: margin + (btn_h - dh) / 2,
                right: x + divider_w / 2 + 1,
                bottom: margin + (btn_h - dh) / 2 + dh,
            });
            x += divider_w;
        }
        for (bi, (action, icon, label, active, kind)) in group.iter().enumerate() {
            if bi > 0 {
                x += gap;
            }
            let rect = RECT { left: x, top: margin, right: x + btn_w, bottom: margin + btn_h };
            buttons.push(BarButton {
                action: *action,
                rect,
                icon: *icon,
                label: *label,
                active: *active,
                kind: *kind,
            });
            x += btn_w;
        }
    }
    ControlLayout {
        width: x + margin,
        height,
        icon_px,
        buttons,
        dividers,
    }
}

fn rect_contains(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

/// 录屏叠加界面句柄；Drop 时自动请求叠加线程关闭窗口。
pub struct RecordingUi {
    shared: Arc<Mutex<UiShared>>,
    hwnd: Arc<Mutex<Option<isize>>>,
}

impl RecordingUi {
    pub fn set_recording(
        &self,
        paused: bool,
        mic_on: bool,
        mic_available: bool,
        sys_on: bool,
        sys_available: bool,
        show_clicks: bool,
    ) {
        {
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            s.phase = Phase::Recording;
            s.paused = paused;
            s.mic_on = mic_on;
            s.mic_available = mic_available;
            s.sys_on = sys_on;
            s.sys_available = sys_available;
            s.show_clicks = show_clicks;
        }
        self.refresh();
    }

    pub fn set_flags(&self, paused: bool, mic_on: bool, sys_on: bool, show_clicks: bool) {
        {
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            s.paused = paused;
            s.mic_on = mic_on;
            s.sys_on = sys_on;
            s.show_clicks = show_clicks;
        }
        self.refresh();
    }

    fn refresh(&self) {
        if let Some(h) = *self.hwnd.lock().unwrap_or_else(|p| p.into_inner()) {
            unsafe {
                let _ = PostMessageW(HWND(h as _), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for RecordingUi {
    fn drop(&mut self) {
        {
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            if s.phase == Phase::Closed {
                return;
            }
            s.phase = Phase::Closed;
        }
        if let Some(h) = *self.hwnd.lock().unwrap_or_else(|p| p.into_inner()) {
            unsafe {
                let _ = PostMessageW(HWND(h as _), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

thread_local! {
    static UI_PTR: Cell<*mut OverlayUi> = const { Cell::new(ptr::null_mut()) };
}

fn colorref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn make_font(px: i32, weight: i32) -> HFONT {
    let face = wide("Microsoft YaHei UI");
    CreateFontW(
        -px.max(8),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
        PCWSTR(face.as_ptr()),
    )
}

struct OverlayUi {
    shared: Arc<Mutex<UiShared>>,
    emitter: Emitter,
    hwnds: Vec<HWND>,
    borders: Vec<HWND>,
    countdown: HWND,
    control: HWND,
    tooltip: HWND,
    hwnd_slot: Arc<Mutex<Option<isize>>>,
    scale: f32,
    font_big: HFONT,
    font_mid: HFONT,
    font_small: HFONT,
    deadline: Instant,
    last_sec: i32,
    done_sent: bool,
    control_visible: bool,
    shutting_down: bool,
    hover: Option<BarAction>,
}

impl OverlayUi {
    fn state(&self) -> UiShared {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// 根据共享状态切换窗口显示与边框颜色。
    fn sync(&mut self) {
        let s = self.state();
        if s.phase == Phase::Closed {
            self.shutdown();
            return;
        }
        unsafe {
            match s.phase {
                Phase::Countdown => {
                    let _ = ShowWindow(self.countdown, SW_SHOWNOACTIVATE);
                    for h in &self.borders {
                        let _ = InvalidateRect(*h, None, false);
                    }
                    let _ = InvalidateRect(self.countdown, None, false);
                }
                Phase::Starting | Phase::Recording => {
                    let _ = ShowWindow(self.countdown, SW_HIDE);
                    for h in &self.borders {
                        let _ = InvalidateRect(*h, None, false);
                    }
                    if s.phase == Phase::Recording && !self.control_visible {
                        self.position_control(&s);
                        let _ = ShowWindow(self.control, SW_SHOWNOACTIVATE);
                        self.control_visible = true;
                    }
                    if self.control_visible {
                        let _ = InvalidateRect(self.control, None, false);
                    }
                }
                Phase::Closed => {}
            }
        }
        if s.phase == Phase::Recording && self.control_visible {
            self.refresh_tooltip(&s);
        } else if s.phase != Phase::Recording {
            self.hide_tooltip();
        }
    }

    fn position_control(&mut self, s: &UiShared) {
        let layout = compute_control_layout(s, self.scale);
        let (bw, bh) = (layout.width, layout.height);
        let (vs_x, vs_y, vs_w, vs_h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let rect = s.rect;
        let gap = (10.0 * self.scale).round() as i32;
        let border = (4.0 * self.scale).round().max(3.0) as i32;
        let mut x = rect.x + (rect.w - bw) / 2;
        let mut y = rect.y - border - bh - gap;
        if y < vs_y + 4 {
            y = rect.y + rect.h + border + gap;
        }
        if y + bh > vs_y + vs_h - 4 {
            // 屏幕上下都放不下时放到选区内部底端偏上，并尽量少挡内容。
            y = (rect.y + rect.h - bh - gap).max(vs_y + 4);
            if rect.h < bh + gap * 2 {
                y = (vs_y + vs_h - bh - 4).max(vs_y + 4);
            }
        }
        x = x.clamp(vs_x + 4, (vs_x + vs_w - bw - 4).max(vs_x + 4));
        y = y.clamp(vs_y + 4, (vs_y + vs_h - bh - 4).max(vs_y + 4));
        unsafe {
            let _ = SetWindowPos(
                self.control,
                None,
                x,
                y,
                bw,
                bh,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let radius = (10.0 * self.scale).round().max(4.0) as i32;
            let radius = radius.min(bh / 2).max(1);
            let rgn = CreateRoundRectRgn(0, 0, bw + 1, bh + 1, radius * 2, radius * 2);
            if !rgn.0.is_null() && SetWindowRgn(self.control, rgn, true) == 0 {
                let _ = DeleteObject(HGDIOBJ(rgn.0));
            }
        }
    }

    fn hide_tooltip(&mut self) {
        if !self.tooltip.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.tooltip, SW_HIDE);
            }
        }
    }

    /// 按当前悬停按钮更新并定位玻璃文字提示；无悬停时隐藏。
    fn refresh_tooltip(&mut self, s: &UiShared) {
        let Some(action) = self.hover else {
            self.hide_tooltip();
            return;
        };
        let layout = compute_control_layout(s, self.scale);
        let Some(btn) = layout.buttons.iter().find(|b| b.action == action) else {
            self.hide_tooltip();
            return;
        };
        if self.tooltip.0.is_null() || self.control.0.is_null() {
            return;
        }
        let label = craftools_core::i18n::translate(btn.label);
        let sc = self.scale.max(0.5);
        let (tw, th) = unsafe {
            let dc = GetDC(self.control);
            if dc.0.is_null() {
                (0, 0)
            } else {
                let old = SelectObject(dc, HGDIOBJ(self.font_mid.0));
                let text: Vec<u16> = label.encode_utf16().collect();
                let mut size = SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &text, &mut size);
                SelectObject(dc, old);
                ReleaseDC(self.control, dc);
                (size.cx, size.cy)
            }
        };
        let pad_x = (10.0 * sc).round().max(6.0) as i32;
        let pad_y = (4.0 * sc).round().max(2.0) as i32;
        let tip_w = (tw + pad_x * 2).max((36.0 * sc).round() as i32);
        let tip_h = (th + pad_y * 2).max((24.0 * sc).round() as i32);
        let (vs_x, vs_y, vs_w, vs_h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let mut crc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.control, &mut crc);
        }
        let gap = (6.0 * sc).round().max(4.0) as i32;
        let mut x = crc.left + (btn.rect.left + btn.rect.right) / 2 - tip_w / 2;
        let mut y = crc.bottom + gap;
        if y + tip_h > vs_y + vs_h - 4 {
            y = crc.top - gap - tip_h;
        }
        x = x.clamp(vs_x + 4, (vs_x + vs_w - tip_w - 4).max(vs_x + 4));
        y = y.clamp(vs_y + 4, (vs_y + vs_h - tip_h - 4).max(vs_y + 4));
        unsafe {
            let _ = SetWindowPos(
                self.tooltip,
                None,
                x,
                y,
                tip_w,
                tip_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let rgn = CreateRoundRectRgn(0, 0, tip_w + 1, tip_h + 1, tip_h, tip_h);
            if !rgn.0.is_null() && SetWindowRgn(self.tooltip, rgn, true) == 0 {
                let _ = DeleteObject(HGDIOBJ(rgn.0));
            }
            let _ = InvalidateRect(self.tooltip, None, false);
            let _ = ShowWindow(self.tooltip, SW_SHOWNOACTIVATE);
        }
    }

    fn on_control_mouse_move(&mut self, hwnd: HWND, x: i32, y: i32) {
        let s = self.state();
        let layout = compute_control_layout(&s, self.scale);
        let hover = layout
            .buttons
            .iter()
            .find(|b| rect_contains(&b.rect, x, y))
            .map(|b| b.action);
        unsafe {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
        }
        if hover != self.hover {
            self.hover = hover;
            unsafe {
                let _ = InvalidateRect(self.control, None, false);
            }
            self.refresh_tooltip(&s);
        }
    }

    fn clear_hover(&mut self) {
        if self.hover.take().is_some() {
            unsafe {
                let _ = InvalidateRect(self.control, None, false);
            }
        }
        self.hide_tooltip();
    }

    unsafe fn paint_border(&self, hwnd: HWND, hdc: HDC) {
        let s = self.state();
        let color = match s.phase {
            Phase::Countdown => colorref(255, 193, 7),
            Phase::Starting | Phase::Recording => {
                if s.paused {
                    colorref(255, 149, 0)
                } else {
                    colorref(255, 59, 48)
                }
            }
            Phase::Closed => colorref(0, 0, 0),
        };
        let brush = CreateSolidBrush(color);
        if !brush.0.is_null() {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = FillRect(hdc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }

    unsafe fn paint_countdown(&self, hdc: HDC) {
        let s = self.state();
        let mut rc = RECT::default();
        let _ = GetClientRect(self.countdown, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        if w > 0 && h > 0 {
            let mut buf = vec![0u8; (w * h * 4) as usize];
            // 与 overlay_thread 中 CreateRoundRectRgn 的 16*scale 椭圆直径对应（半径 8*scale）。
            paint_glass_backdrop(&mut buf, w, h, (8.0 * self.scale).round().max(4.0));
            present_bgra(hdc, &buf, w, h);
        }

        let sec = match s.phase {
            Phase::Countdown => {
                let remaining = self.deadline.saturating_duration_since(Instant::now());
                (remaining.as_secs_f32().ceil() as i32).clamp(1, 3)
            }
            _ => 1,
        };
        let sc = self.scale;
        let big_rc = RECT {
            left: 0,
            right: rc.right,
            top: (4.0 * sc).round() as i32,
            bottom: (54.0 * sc).round() as i32,
        };
        let mut num = wide(&sec.to_string());
        draw_text(hdc, self.font_big, colorref(255, 255, 255), big_rc, &mut num, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        let mid_rc = RECT {
            left: 0,
            right: rc.right,
            top: (54.0 * sc).round() as i32,
            bottom: (78.0 * sc).round() as i32,
        };
        let mut label = wide(&craftools_core::i18n::translate("秒后开始录制"));
        draw_text(hdc, self.font_mid, colorref(236, 240, 247), mid_rc, &mut label, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        let small_rc = RECT {
            left: 0,
            right: rc.right,
            top: (78.0 * sc).round() as i32,
            bottom: rc.bottom - (4.0 * sc).round() as i32,
        };
        let mut hint = wide(&craftools_core::i18n::translate("Esc 取消"));
        draw_text(hdc, self.font_small, colorref(160, 168, 182), small_rc, &mut hint, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    unsafe fn paint_control(&mut self, hdc: HDC) {
        let s = self.state();
        let layout = compute_control_layout(&s, self.scale);
        let (w, h) = (layout.width, layout.height);
        let sc = self.scale.max(0.5);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        paint_glass_backdrop(&mut buf, w, h, (10.0 * sc).min(h as f32 * 0.5));
        for d in &layout.dividers {
            fill_rect_buf(&mut buf, w, h, *d, BufRgba::new(255, 255, 255, 32));
        }
        for b in &layout.buttons {
            let hovered = self.hover == Some(b.action);
            let bh = (b.rect.bottom - b.rect.top) as f32;
            let radius = (7.0 * sc).min(bh * 0.5);
            match b.kind {
                BarKind::Stop => {
                    if hovered {
                        fill_round_rect_buf(
                            &mut buf, w, h, b.rect, radius,
                            BufRgba::new(255, 255, 255, 38), BufRgba::new(255, 255, 255, 38),
                        );
                        stroke_round_rect_buf(&mut buf, w, h, b.rect, radius, 1.0, BufRgba::new(255, 255, 255, 66));
                    }
                }
                BarKind::Pause if b.active => {
                    fill_round_rect_buf(
                        &mut buf, w, h, b.rect, radius,
                        BufRgba::new(245, 158, 11, 238), BufRgba::new(245, 158, 11, 238),
                    );
                    stroke_round_rect_buf(&mut buf, w, h, b.rect, radius, 1.0, BufRgba::new(255, 255, 255, 74));
                }
                BarKind::Toggle if b.active => {
                    fill_round_rect_buf(
                        &mut buf, w, h, b.rect, radius,
                        BufRgba::new(72, 132, 255, 238), BufRgba::new(72, 132, 255, 238),
                    );
                    stroke_round_rect_buf(&mut buf, w, h, b.rect, radius, 1.0, BufRgba::new(255, 255, 255, 74));
                }
                _ if hovered => {
                    fill_round_rect_buf(
                        &mut buf, w, h, b.rect, radius,
                        BufRgba::new(255, 255, 255, 38), BufRgba::new(255, 255, 255, 38),
                    );
                    stroke_round_rect_buf(&mut buf, w, h, b.rect, radius, 1.0, BufRgba::new(255, 255, 255, 66));
                }
                _ => {}
            }
            let fg = if b.kind == BarKind::Stop {
                (255, 96, 104)
            } else if b.active {
                (255, 255, 255)
            } else {
                (238, 243, 252)
            };
            let bw = b.rect.right - b.rect.left;
            let bh_i = b.rect.bottom - b.rect.top;
            let ix = b.rect.left + (bw - layout.icon_px) / 2;
            let iy = b.rect.top + (bh_i - layout.icon_px) / 2;
            draw_icon_buf(&mut buf, w, h, b.icon, layout.icon_px, ix, iy, fg);
        }
        present_bgra(hdc, &buf, w, h);
    }

    unsafe fn paint_tooltip(&self, hdc: HDC) {
        let Some(action) = self.hover else {
            return;
        };
        let s = self.state();
        let label = bar_tooltip(action, &s);
        let label = craftools_core::i18n::translate(label);
        let mut rc = RECT::default();
        let _ = GetClientRect(self.tooltip, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        if w > 0 && h > 0 {
            let mut buf = vec![0u8; (w * h * 4) as usize];
            paint_glass_backdrop(&mut buf, w, h, h as f32 * 0.5);
            present_bgra(hdc, &buf, w, h);
        }
        let mut text = wide(&label);
        draw_text(hdc, self.font_mid, colorref(246, 248, 252), rc, &mut text, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    fn on_timer(&mut self) {
        let s = self.shared.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if s.phase != Phase::Countdown {
            return;
        }
        unsafe {
            let esc = (GetAsyncKeyState(VK_ESCAPE.0 as i32) & (0x8000u16 as i16)) != 0;
            if esc && !s.cancel_sent {
                self.shared.lock().unwrap_or_else(|p| p.into_inner()).cancel_sent = true;
                self.emitter.send(AppEvent::RecordCancel);
                return;
            }
        }
        let now = Instant::now();
        if now >= self.deadline {
            if !self.done_sent {
                self.done_sent = true;
                {
                    let mut sh = self.shared.lock().unwrap_or_else(|p| p.into_inner());
                    sh.phase = Phase::Starting;
                }
                unsafe {
                    let _ = KillTimer(self.countdown, TIMER_ID);
                    let _ = ShowWindow(self.countdown, SW_HIDE);
                    for h in &self.borders {
                        let _ = InvalidateRect(*h, None, false);
                    }
                }
                self.emitter.send(AppEvent::RecordCountdownDone {
                    rect: s.rect,
                    mic_on: s.mic_on,
                    sys_on: s.sys_on,
                    show_clicks: s.show_clicks,
                });
            }
            return;
        }
        let sec = self
            .deadline
            .saturating_duration_since(now)
            .as_secs_f32()
            .ceil()
            .clamp(1.0, COUNTDOWN_SECS) as i32;
        if sec != self.last_sec {
            self.last_sec = sec;
            let sh = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            if sh.phase == Phase::Countdown {
                drop(sh);
                unsafe {
                    let _ = InvalidateRect(self.countdown, None, false);
                }
            }
        }
    }

    fn on_control_click(&mut self, x: i32, y: i32) {
        let s = self.state();
        let layout = compute_control_layout(&s, self.scale);
        for b in &layout.buttons {
            if rect_contains(&b.rect, x, y) {
                let ev = match b.action {
                    BarAction::Stop => AppEvent::RecordStopRequested,
                    BarAction::Pause => AppEvent::RecordTogglePause,
                    BarAction::Mic => AppEvent::RecordToggleMic,
                    BarAction::System => AppEvent::RecordToggleSystem,
                    BarAction::Clicks => AppEvent::RecordToggleClicks,
                };
                self.emitter.send(ev);
                return;
            }
        }
    }

    fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        unsafe {
            let _ = KillTimer(self.countdown, TIMER_ID);
            for h in self.hwnds.clone() {
                let _ = DestroyWindow(h);
            }
            for f in [self.font_big, self.font_mid, self.font_small] {
                if !f.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(f.0));
                }
            }
        }
        *self.hwnd_slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
        UI_PTR.with(|c| c.set(ptr::null_mut()));
        unsafe {
            PostQuitMessage(0);
        }
    }
}

unsafe fn draw_text(hdc: HDC, font: HFONT, color: COLORREF, mut rc: RECT, text: &mut [u16], flags: DRAW_TEXT_FORMAT) {
    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
    let old_mode = SetBkMode(hdc, TRANSPARENT);
    let old_color = SetTextColor(hdc, color);
    // 去掉尾随 NUL 再绘制。
    let len = text.len().saturating_sub(1);
    let _ = DrawTextW(hdc, &mut text[..len], &mut rc, flags);
    let _ = SetTextColor(hdc, old_color);
    let _ = SetBkMode(hdc, BACKGROUND_MODE(old_mode as u32));
    SelectObject(hdc, old_font);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BufRgba {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl BufRgba {
    const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

fn lerp_rgba(a: BufRgba, b: BufRgba, t: f32) -> BufRgba {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    BufRgba::new(l(a.r, b.r), l(a.g, b.g), l(a.b, b.b), l(a.a, b.a))
}

fn blend_buf(buf: &mut [u8], bw: i32, bh: i32, x: i32, y: i32, c: BufRgba, coverage: f32) {
    if x < 0 || y < 0 || x >= bw || y >= bh {
        return;
    }
    let a = (coverage * (c.a as f32 / 255.0)).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let idx = ((y * bw + x) * 4) as usize;
    if idx + 3 >= buf.len() {
        return;
    }
    let inv = 1.0 - a;
    let db = buf[idx] as f32;
    let dg = buf[idx + 1] as f32;
    let dr = buf[idx + 2] as f32;
    buf[idx] = (c.b as f32 * a + db * inv).round() as u8;
    buf[idx + 1] = (c.g as f32 * a + dg * inv).round() as u8;
    buf[idx + 2] = (c.r as f32 * a + dr * inv).round() as u8;
    buf[idx + 3] = 255;
}

fn sd_round_rect(px: f32, py: f32, left: f32, top: f32, right: f32, bottom: f32, radius: f32) -> f32 {
    let hw = (right - left) * 0.5;
    let hh = (bottom - top) * 0.5;
    let r = radius.clamp(0.0, hw.min(hh));
    let cx = left + hw;
    let cy = top + hh;
    let dx = (px - cx).abs() - (hw - r);
    let dy = (py - cy).abs() - (hh - r);
    let ax = dx.max(0.0);
    let ay = dy.max(0.0);
    (ax * ax + ay * ay).sqrt() + dx.max(dy).min(0.0) - r
}

fn fill_round_rect_buf(
    buf: &mut [u8],
    bw: i32,
    bh: i32,
    rect: RECT,
    radius: f32,
    top: BufRgba,
    bottom: BufRgba,
) {
    let rw = rect.right - rect.left;
    let rh = rect.bottom - rect.top;
    if rw <= 0 || rh <= 0 {
        return;
    }
    let x0 = (rect.left - 1).max(0);
    let y0 = (rect.top - 1).max(0);
    let x1 = (rect.right + 1).min(bw);
    let y1 = (rect.bottom + 1).min(bh);
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let t = ((py - rect.top as f32) / rh as f32).clamp(0.0, 1.0);
        let color = lerp_rgba(top, bottom, t);
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let d = sd_round_rect(
                px,
                py,
                rect.left as f32,
                rect.top as f32,
                rect.right as f32,
                rect.bottom as f32,
                radius,
            );
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_buf(buf, bw, bh, x, y, color, cov);
            }
        }
    }
}

fn stroke_round_rect_buf(
    buf: &mut [u8],
    bw: i32,
    bh: i32,
    rect: RECT,
    radius: f32,
    width: f32,
    color: BufRgba,
) {
    let x0 = (rect.left - 1).max(0);
    let y0 = (rect.top - 1).max(0);
    let x1 = (rect.right + 1).min(bw);
    let y1 = (rect.bottom + 1).min(bh);
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let d = sd_round_rect(
                px,
                py,
                rect.left as f32,
                rect.top as f32,
                rect.right as f32,
                rect.bottom as f32,
                radius,
            );
            let cov = (0.5 - d).clamp(0.0, 1.0) * (d + width + 0.5).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_buf(buf, bw, bh, x, y, color, cov);
            }
        }
    }
}

fn fill_rect_buf(buf: &mut [u8], bw: i32, bh: i32, rect: RECT, color: BufRgba) {
    let x0 = rect.left.max(0);
    let y0 = rect.top.max(0);
    let x1 = rect.right.min(bw);
    let y1 = rect.bottom.min(bh);
    for y in y0..y1 {
        for x in x0..x1 {
            blend_buf(buf, bw, bh, x, y, color, 1.0);
        }
    }
}

fn paint_glass_backdrop(buf: &mut [u8], w: i32, h: i32, radius: f32) {
    let top = BufRgba::new(34, 38, 48, 255);
    let bottom = BufRgba::new(24, 28, 36, 255);
    for y in 0..h {
        let t = if h > 1 { y as f32 / (h - 1) as f32 } else { 0.0 };
        let c = lerp_rgba(top, bottom, t);
        for x in 0..w {
            blend_buf(buf, w, h, x, y, c, 1.0);
        }
    }
    let rect = RECT { left: 0, top: 0, right: w, bottom: h };
    stroke_round_rect_buf(buf, w, h, rect, radius, 1.0, BufRgba::new(255, 255, 255, 38));
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_buf(
    buf: &mut [u8],
    bw: i32,
    bh: i32,
    icon: Icon,
    px: i32,
    x: i32,
    y: i32,
    rgb: (u8, u8, u8),
) {
    let Some(bmp) = craftools_icons::rasterize(icon, px.max(8) as u32) else {
        return;
    };
    let (iw, ih) = (bmp.width as i32, bmp.height as i32);
    for j in 0..ih {
        for i in 0..iw {
            let dx = x + i;
            let dy = y + j;
            if dx < 0 || dy < 0 || dx >= bw || dy >= bh {
                continue;
            }
            let src_idx = ((j * iw + i) * 4) as usize;
            let px_src = &bmp.rgba[src_idx..src_idx + 4];
            let a = px_src[3] as u32;
            if a == 0 {
                continue;
            }
            let inv = 255 - a;
            let dst_idx = ((dy * bw + dx) * 4) as usize;
            if dst_idx + 3 >= buf.len() {
                continue;
            }
            let sr = (rgb.0 as u32 * a + 127) / 255;
            let sg = (rgb.1 as u32 * a + 127) / 255;
            let sb = (rgb.2 as u32 * a + 127) / 255;
            buf[dst_idx] = ((sb * 255 + buf[dst_idx] as u32 * inv + 127) / 255) as u8;
            buf[dst_idx + 1] = ((sg * 255 + buf[dst_idx + 1] as u32 * inv + 127) / 255) as u8;
            buf[dst_idx + 2] = ((sr * 255 + buf[dst_idx + 2] as u32 * inv + 127) / 255) as u8;
            buf[dst_idx + 3] = 255;
        }
    }
}

unsafe fn present_bgra(hdc: HDC, buf: &[u8], w: i32, h: i32) {
    if w <= 0 || h <= 0 || buf.len() < (w * h * 4) as usize {
        return;
    }
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; // 负值 = 自上而下
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let _ = StretchDIBits(
        hdc,
        0,
        0,
        w,
        h,
        0,
        0,
        w,
        h,
        Some(buf.as_ptr() as *const core::ffi::c_void),
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

unsafe extern "system" fn overlay_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = UI_PTR.with(|c| c.get());
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ui = &mut *ptr;
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.0.is_null() {
                if hwnd == ui.countdown {
                    ui.paint_countdown(hdc);
                } else if hwnd == ui.control {
                    ui.paint_control(hdc);
                } else if hwnd == ui.tooltip {
                    ui.paint_tooltip(hdc);
                } else {
                    ui.paint_border(hwnd, hdc);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            ui.on_timer();
            LRESULT(0)
        }
        WM_APP_REFRESH => {
            ui.sync();
            LRESULT(0)
        }
        WM_LBUTTONDOWN if hwnd == ui.control => {
            let x = (lparam.0 as i32) & 0xFFFF;
            let y = ((lparam.0 as i32) >> 16) & 0xFFFF;
            let x = (x as i16) as i32;
            let y = (y as i16) as i32;
            ui.on_control_click(x, y);
            LRESULT(0)
        }
        WM_MOUSEMOVE if hwnd == ui.control => {
            let x = (lparam.0 as i32) & 0xFFFF;
            let y = ((lparam.0 as i32) >> 16) & 0xFFFF;
            let x = (x as i16) as i32;
            let y = (y as i16) as i32;
            ui.on_control_mouse_move(hwnd, x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG if hwnd == ui.control => {
            ui.clear_hover();
            LRESULT(0)
        }
        WM_SETCURSOR if hwnd == ui.control => {
            // 控制条窗口没有系统标题栏，必须显式设置箭头光标，
            // 否则分层窗口会把光标留成前一个窗口状态（悬停时出现转圈忙光标）。
            if (lparam.0 as usize & 0xFFFF) as u32 == HTCLIENT {
                if let Ok(c) = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_ARROW) {
                    SetCursor(c);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            ui.shutdown();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 启动倒计时叠加层（3 秒后通过 `AppEvent::RecordCountdownDone` 通知主线程开始录制）。
/// 倒计时期间按 Esc 会发送 `AppEvent::RecordCancel`。
pub fn start_countdown(
    rect: CaptureRect,
    mic_available: bool,
    mic_on: bool,
    sys_available: bool,
    sys_on: bool,
    show_clicks: bool,
    emitter: Emitter,
) -> Option<RecordingUi> {
    let shared = Arc::new(Mutex::new(UiShared {
        phase: Phase::Countdown,
        rect,
        paused: false,
        mic_on,
        mic_available,
        sys_on,
        sys_available,
        show_clicks,
        cancel_sent: false,
    }));
    let hwnd_slot: Arc<Mutex<Option<isize>>> = Arc::new(Mutex::new(None));
    let shared_thread = Arc::clone(&shared);
    let slot_thread = Arc::clone(&hwnd_slot);
    let em_thread = emitter.clone();
    let spawned = std::thread::Builder::new()
        .name("craftools-record-ui".to_string())
        .spawn(move || unsafe {
            overlay_thread(shared_thread, slot_thread, em_thread);
        })
        .is_ok();
    if !spawned {
        return None;
    }
    Some(RecordingUi {
        shared,
        hwnd: hwnd_slot,
    })
}

unsafe fn overlay_thread(
    shared: Arc<Mutex<UiShared>>,
    hwnd_slot: Arc<Mutex<Option<isize>>>,
    emitter: Emitter,
) {
    let hinstance: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
    let class = wide(CLASS_NAME);
    let cursor = LoadCursorW(HINSTANCE(ptr::null_mut()), IDC_ARROW)
        .unwrap_or(HCURSOR(ptr::null_mut()));
    let wc = WNDCLASSW {
        style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0),
        lpfnWndProc: Some(overlay_wndproc),
        hInstance: hinstance,
        hCursor: cursor,
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);

    let scale = {
        let dc = GetDC(None);
        let dpi = if dc.0.is_null() {
            96
        } else {
            let d = GetDeviceCaps(dc, LOGPIXELSX);
            ReleaseDC(None, dc);
            if d <= 0 { 96 } else { d }
        };
        (dpi as f32 / 96.0).clamp(1.0, 3.0)
    };
    let font_big = make_font((34.0 * scale).round() as i32, 700);
    let font_mid = make_font((13.0 * scale).round() as i32, 600);
    let font_small = make_font((11.0 * scale).round() as i32, 400);

    let rect = shared.lock().unwrap_or_else(|p| p.into_inner()).rect;
    let border = (4.0 * scale).round().max(3.0) as i32;

    let mut hwnds = Vec::new();
    let mut borders = Vec::new();
    let strips = [
        CaptureRect { x: rect.x - border, y: rect.y - border, w: rect.w + border * 2, h: border },
        CaptureRect { x: rect.x - border, y: rect.y + rect.h, w: rect.w + border * 2, h: border },
        CaptureRect { x: rect.x - border, y: rect.y, w: border, h: rect.h },
        CaptureRect { x: rect.x + rect.w, y: rect.y, w: border, h: rect.h },
    ];
    for strip in strips {
        if let Ok(h) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP | WS_VISIBLE,
            strip.x,
            strip.y,
            strip.w.max(1),
            strip.h.max(1),
            None,
            None,
            hinstance,
            None,
        ) {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 242, LWA_ALPHA);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            borders.push(h);
            hwnds.push(h);
        }
    }
    let cd_w = (206.0 * scale).round() as i32;
    let cd_h = (112.0 * scale).round() as i32;
    let cd_x = rect.x + (rect.w - cd_w) / 2;
    let cd_y = rect.y + (rect.h - cd_h) / 2;
    let countdown = match CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
        PCWSTR(class.as_ptr()),
        PCWSTR::null(),
        WS_POPUP | WS_VISIBLE,
        cd_x,
        cd_y,
        cd_w,
        cd_h,
        None,
        None,
        hinstance,
        None,
    ) {
        Ok(h) => {
            let rgn = CreateRoundRectRgn(0, 0, cd_w + 1, cd_h + 1, (16.0 * scale) as i32, (16.0 * scale) as i32);
            if !rgn.0.is_null() {
                let _ = SetWindowRgn(h, rgn, true);
            }
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 244, LWA_ALPHA);
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            hwnds.push(h);
            h
        }
        Err(_) => HWND::default(),
    };
    let control = match CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        PCWSTR(class.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        10,
        10,
        None,
        None,
        hinstance,
        None,
    ) {
        Ok(h) => {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 252, LWA_ALPHA);
            hwnds.push(h);
            h
        }
        Err(_) => HWND::default(),
    };

    let tooltip = match CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        PCWSTR(class.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        10,
        10,
        None,
        None,
        hinstance,
        None,
    ) {
        Ok(h) => {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 252, LWA_ALPHA);
            hwnds.push(h);
            h
        }
        Err(_) => HWND::default(),
    };

    if borders.is_empty() || countdown.0.is_null() || control.0.is_null() || tooltip.0.is_null() {
        for h in hwnds {
            let _ = DestroyWindow(h);
        }
        for f in [font_big, font_mid, font_small] {
            let _ = DeleteObject(HGDIOBJ(f.0));
        }
        return;
    }

    let ui = Box::new(OverlayUi {
        shared,
        emitter,
        hwnds,
        borders,
        countdown,
        control,
        tooltip,
        hwnd_slot: Arc::clone(&hwnd_slot),
        scale,
        font_big,
        font_mid,
        font_small,
        deadline: Instant::now() + Duration::from_secs_f32(COUNTDOWN_SECS),
        last_sec: 3,
        done_sent: false,
        control_visible: false,
        shutting_down: false,
        hover: None,
    });
    let raw = Box::into_raw(ui);
    UI_PTR.with(|c| c.set(raw));
    *hwnd_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(countdown.0 as isize);

    let _ = InvalidateRect(countdown, None, false);
    let _ = InvalidateRect(control, None, true);
    let _ = SetTimer(countdown, TIMER_ID, 50, None);

    let mut msg = MSG::default();
    loop {
        let r = GetMessageW(&mut msg, None, 0, 0);
        if r.0 <= 0 {
            break;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    if UI_PTR.with(|c| !c.get().is_null()) {
        let ui = &mut *raw;
        ui.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(mic_available: bool, sys_available: bool) -> UiShared {
        UiShared {
            phase: Phase::Recording,
            rect: CaptureRect { x: 0, y: 0, w: 800, h: 600 },
            paused: false,
            mic_on: true,
            mic_available,
            sys_on: false,
            sys_available,
            show_clicks: true,
            cancel_sent: false,
        }
    }

    #[test]
    fn record_control_hides_unavailable_audio_toggles_and_keeps_controls_first() {
        let layout = compute_control_layout(&shared(false, false), 1.0);
        let actions: Vec<BarAction> = layout.buttons.iter().map(|b| b.action).collect();
        assert_eq!(actions, vec![BarAction::Stop, BarAction::Pause, BarAction::Clicks]);
        assert_eq!(layout.dividers.len(), 1);
        assert_eq!(layout.buttons[0].kind, BarKind::Stop);
        assert_eq!(layout.buttons[1].kind, BarKind::Pause);
        assert_eq!(layout.buttons[2].kind, BarKind::Toggle);
    }

    #[test]
    fn record_control_uses_screenshot_toolbar_button_metrics_and_spacing() {
        let layout = compute_control_layout(&shared(true, true), 1.0);
        assert_eq!(layout.height, 32);
        assert_eq!(layout.icon_px, 15);
        for b in &layout.buttons {
            assert_eq!(b.rect.bottom - b.rect.top, 24);
            assert_eq!(b.rect.right - b.rect.left, 26);
        }
        // 同组相邻按钮间距 3px，与截图工具条一致。
        assert_eq!(layout.buttons[1].rect.left - layout.buttons[0].rect.right, 3);
        assert_eq!(layout.buttons[3].rect.left - layout.buttons[2].rect.right, 3);
        // 两组之间插入 8px 分隔区并绘制 1px 竖线。
        let group_gap = layout.buttons[2].rect.left - layout.buttons[1].rect.right;
        assert_eq!(group_gap, 8);
        assert_eq!(layout.dividers[0].right - layout.dividers[0].left, 1);
    }

    #[test]
    fn paused_record_control_shows_play_icon_and_marks_audio_toggles_active() {
        let mut s = shared(true, true);
        s.paused = true;
        s.mic_on = true;
        s.sys_on = true;
        let layout = compute_control_layout(&s, 1.0);
        let pause = layout.buttons.iter().find(|b| b.action == BarAction::Pause).unwrap();
        assert_eq!(pause.icon, Icon::Play);
        assert!(pause.active);
        assert_eq!(pause.label, "继续录制");
        let mic = layout.buttons.iter().find(|b| b.action == BarAction::Mic).unwrap();
        let sys = layout.buttons.iter().find(|b| b.action == BarAction::System).unwrap();
        let clicks = layout.buttons.iter().find(|b| b.action == BarAction::Clicks).unwrap();
        assert!(mic.active && sys.active && clicks.active);
        assert_eq!(mic.label, "麦克风 开");
        assert_eq!(sys.label, "系统声音 开");
    }
}
