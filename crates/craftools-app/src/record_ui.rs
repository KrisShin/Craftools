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

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::hotkeys::{AppEvent, Emitter};
use craftools_capture::Rect as CaptureRect;

const CLASS_NAME: &str = "CraftoolsRecordOverlayWnd";
const WM_APP_REFRESH: u32 = WM_APP + 31;
const TIMER_ID: usize = 1;
const COUNTDOWN_SECS: f32 = 3.0;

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

#[derive(Clone, Copy, Debug)]
struct BarButton {
    action: BarAction,
    rect: RECT,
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
    hwnd_slot: Arc<Mutex<Option<isize>>>,
    scale: f32,
    font_big: HFONT,
    font_mid: HFONT,
    font_small: HFONT,
    deadline: Instant,
    last_sec: i32,
    done_sent: bool,
    buttons: Vec<BarButton>,
    control_visible: bool,
    shutting_down: bool,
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
    }

    fn position_control(&mut self, s: &UiShared) {
        let (bw, bh) = self.measure_control(s);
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
        }
    }

    fn button_specs(&self, s: &UiShared) -> Vec<(BarAction, &'static str, i32)> {
        let mut specs = vec![
            (BarAction::Stop, "停止", 56),
            (
                BarAction::Pause,
                if s.paused { "继续" } else { "暂停" },
                56,
            ),
        ];
        if s.mic_available {
            specs.push((
                BarAction::Mic,
                if s.mic_on { "麦克风 开" } else { "麦克风 关" },
                86,
            ));
        }
        if s.sys_available {
            specs.push((
                BarAction::System,
                if s.sys_on { "系统声音 开" } else { "系统声音 关" },
                100,
            ));
        }
        specs.push((
            BarAction::Clicks,
            if s.show_clicks { "点击标记 开" } else { "点击标记 关" },
            96,
        ));
        specs
    }

    fn measure_control(&self, s: &UiShared) -> (i32, i32) {
        let sc = self.scale;
        let pad = (8.0 * sc).round() as i32;
        let gap = (6.0 * sc).round() as i32;
        let h = (38.0 * sc).round() as i32;
        let total: i32 = self
            .button_specs(s)
            .iter()
            .map(|(_, _, w)| (*w as f32 * sc).round() as i32)
            .sum::<i32>()
            + gap * (self.button_specs(s).len() as i32 - 1).max(0);
        (total + pad * 2, h)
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
        let bg = CreateSolidBrush(colorref(22, 25, 33));
        let _ = FillRect(hdc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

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
        let mut label = wide("秒后开始录制");
        draw_text(hdc, self.font_mid, colorref(236, 240, 247), mid_rc, &mut label, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        let small_rc = RECT {
            left: 0,
            right: rc.right,
            top: (78.0 * sc).round() as i32,
            bottom: rc.bottom - (4.0 * sc).round() as i32,
        };
        let mut hint = wide("Esc 取消");
        draw_text(hdc, self.font_small, colorref(160, 168, 182), small_rc, &mut hint, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    unsafe fn paint_control(&mut self, hdc: HDC) {
        let s = self.state();
        let mut rc = RECT::default();
        let _ = GetClientRect(self.control, &mut rc);
        let bg = CreateSolidBrush(colorref(28, 31, 40));
        let _ = FillRect(hdc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

        let sc = self.scale;
        let pad = (8.0 * sc).round() as i32;
        let gap = (6.0 * sc).round() as i32;
        let bh = (30.0 * sc).round() as i32;
        let top = (rc.bottom - bh) / 2;
        let specs = self.button_specs(&s);
        let mut x = pad;
        self.buttons.clear();
        for (action, label, w) in specs {
            let bw = (w as f32 * sc).round() as i32;
            let rect = RECT {
                left: x,
                top,
                right: x + bw,
                bottom: top + bh,
            };
            self.buttons.push(BarButton { action, rect });
            let (fill, border) = match action {
                BarAction::Stop => (colorref(220, 68, 78), colorref(255, 120, 128)),
                BarAction::Pause if s.paused => (colorref(245, 158, 11), colorref(255, 196, 96)),
                BarAction::Pause => (colorref(59, 65, 80), colorref(92, 100, 120)),
                BarAction::Mic if s.mic_on => (colorref(59, 130, 246), colorref(130, 176, 255)),
                BarAction::Mic => (colorref(59, 65, 80), colorref(92, 100, 120)),
                BarAction::System if s.sys_on => (colorref(59, 130, 246), colorref(130, 176, 255)),
                BarAction::System => (colorref(59, 65, 80), colorref(92, 100, 120)),
                BarAction::Clicks if s.show_clicks => (colorref(59, 130, 246), colorref(130, 176, 255)),
                BarAction::Clicks => (colorref(59, 65, 80), colorref(92, 100, 120)),
            };
            fill_round_rect(hdc, rect, (7.0 * sc).round() as i32, fill, border);
            let mut text = wide(label);
            draw_text(hdc, self.font_mid, colorref(246, 248, 252), rect, &mut text, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            x += bw + gap;
        }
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
        for b in &self.buttons {
            if x >= b.rect.left && x <= b.rect.right && y >= b.rect.top && y <= b.rect.bottom {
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

unsafe fn fill_round_rect(hdc: HDC, rc: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius * 2, radius * 2);
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    let _ = DeleteObject(HGDIOBJ(pen.0));
    let _ = DeleteObject(HGDIOBJ(brush.0));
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

    if borders.is_empty() || countdown.0.is_null() || control.0.is_null() {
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
        hwnd_slot: Arc::clone(&hwnd_slot),
        scale,
        font_big,
        font_mid,
        font_small,
        deadline: Instant::now() + Duration::from_secs_f32(COUNTDOWN_SECS),
        last_sec: 3,
        done_sent: false,
        buttons: Vec::new(),
        control_visible: false,
        shutting_down: false,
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
