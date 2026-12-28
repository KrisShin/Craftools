//! 输入事件模型：窗口消息在线程内先转成 DIP 坐标的 `InputEvent` 队列，每帧取出为
//! `FrameInput` 交给界面绘制函数，控件与文本编辑器只依赖这些事件，不直接处理 Win32 消息。
//!
//! 取舍：
//! - 立即模式界面需要「本帧按下/抬起/滚轮/按键/IME」的完整顺序，因此保留事件 Vec 而不是只留
//!   聚合状态；同时附带指针位置、左键是否按住、修饰键与焦点状态，供悬停与拖动判断。
//! - 所有坐标在入队时除以当前 DPI 缩放，换算为窗口逻辑 DIP，控件命中测试不再关心 DPI。
//! - IME 组合串/提交串直接传 UTF-16 解码后的字符串，文本编辑器内部再用 UTF-16 偏移对齐
//!   DirectWrite 与 IMM32。

/// 键盘修饰键快照（来自 `GetKeyState`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Modifiers {
    pub const NONE: Self = Self { ctrl: false, shift: false, alt: false };

    /// 与 egui `Modifiers::command` 对齐：Windows 上即 Ctrl。
    pub fn command(self) -> bool {
        self.ctrl
    }
}

/// 指针按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

/// 一帧内按发生顺序排列的输入事件。
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    PointerMove { x: f32, y: f32 },
    PointerDown { button: PointerButton, x: f32, y: f32, modifiers: Modifiers },
    PointerUp { button: PointerButton, x: f32, y: f32, modifiers: Modifiers },
    /// 滚轮滚动：`delta` 为 DIP（正数向上/向内容前滚动）。
    Wheel { delta: f32, x: f32, y: f32, modifiers: Modifiers },
    KeyDown { vk: u32, modifiers: Modifiers },
    Char { ch: u16 },
    ImeStart,
    ImeCompose { text: String, cursor: usize },
    ImeCommit { text: String },
    ImeEnd,
    /// 窗口键盘焦点变化。
    Focus(bool),
}

/// 单帧输入快照。
#[derive(Clone, Debug, Default)]
pub struct FrameInput {
    pub events: Vec<InputEvent>,
    /// 最新指针位置（窗口 DIP）；指针从未进入客户区时为 None。
    pub pointer: Option<(f32, f32)>,
    /// 左键是否按住。
    pub pointer_down: bool,
    pub modifiers: Modifiers,
    pub focused: bool,
}

impl FrameInput {
    pub fn pointer_pos(&self) -> Option<(f32, f32)> {
        self.pointer
    }

    pub fn left_pressed(&self) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e, InputEvent::PointerDown { button: PointerButton::Left, .. }))
    }

    pub fn left_released(&self) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e, InputEvent::PointerUp { button: PointerButton::Left, .. }))
    }

    pub fn wheel_delta(&self) -> f32 {
        self.events
            .iter()
            .filter_map(|e| match e {
                InputEvent::Wheel { delta, .. } => Some(*delta),
                _ => None,
            })
            .sum()
    }
}

/// 界面请求的鼠标指针样式；窗口宿主在下一帧绘制后应用。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorKind {
    #[default]
    Arrow,
    IBeam,
    Hand,
    /// 视频时间轴裁剪手柄。
    ResizeHorizontal,
    /// 视频时间轴换序/拖动。
    SizeAll,
}

/// 窗口内部使用的输入队列：由 `wnd_proc` 写入，`render_frame` 每帧取出。
#[derive(Debug)]
pub(crate) struct InputQueue {
    events: Vec<InputEvent>,
    pointer: Option<(f32, f32)>,
    pointer_down: bool,
    modifiers: Modifiers,
    focused: bool,
}

impl Default for InputQueue {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            pointer: None,
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: false,
        }
    }
}

impl InputQueue {
    pub(crate) fn push(&mut self, event: InputEvent) {
        match &event {
            InputEvent::PointerMove { x, y } => self.pointer = Some((*x, *y)),
            InputEvent::PointerDown { button, x, y, modifiers } => {
                self.pointer = Some((*x, *y));
                self.modifiers = *modifiers;
                if *button == PointerButton::Left {
                    self.pointer_down = true;
                }
            }
            InputEvent::PointerUp { button, x, y, modifiers } => {
                self.pointer = Some((*x, *y));
                self.modifiers = *modifiers;
                if *button == PointerButton::Left {
                    self.pointer_down = false;
                }
            }
            InputEvent::Wheel { modifiers, x, y, .. } => {
                self.pointer = Some((*x, *y));
                self.modifiers = *modifiers;
            }
            InputEvent::KeyDown { modifiers, .. } => self.modifiers = *modifiers,
            InputEvent::Focus(f) => {
                self.focused = *f;
                if !*f {
                    self.pointer_down = false;
                }
            }
            _ => {}
        }
        self.events.push(event);
    }

    pub(crate) fn take_frame(&mut self) -> FrameInput {
        FrameInput {
            events: std::mem::take(&mut self.events),
            pointer: self.pointer,
            pointer_down: self.pointer_down,
            modifiers: self.modifiers,
            focused: self.focused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_tracks_pointer_and_modifiers_across_events() {
        let mut q = InputQueue::default();
        q.push(InputEvent::PointerMove { x: 10.0, y: 20.0 });
        q.push(InputEvent::PointerDown {
            button: PointerButton::Left,
            x: 12.0,
            y: 22.0,
            modifiers: Modifiers { ctrl: true, shift: false, alt: false },
        });
        let f = q.take_frame();
        assert_eq!(f.pointer, Some((12.0, 22.0)));
        assert!(f.pointer_down);
        assert!(f.modifiers.ctrl);
        assert!(f.left_pressed());
        assert!(!f.left_released());
        assert_eq!(f.events.len(), 2);
        // 取出后事件清空但指针状态保留
        let f2 = q.take_frame();
        assert!(f2.events.is_empty());
        assert_eq!(f2.pointer, Some((12.0, 22.0)));
        assert!(f2.pointer_down);
    }

    #[test]
    fn losing_focus_releases_pointer_button_state() {
        let mut q = InputQueue::default();
        q.push(InputEvent::PointerDown {
            button: PointerButton::Left,
            x: 1.0,
            y: 1.0,
            modifiers: Modifiers::NONE,
        });
        q.push(InputEvent::Focus(false));
        let f = q.take_frame();
        assert!(!f.pointer_down);
        assert!(!f.focused);
    }

    #[test]
    fn wheel_delta_sums_multiple_scroll_events_in_frame() {
        let mut q = InputQueue::default();
        q.push(InputEvent::Wheel { delta: 48.0, x: 0.0, y: 0.0, modifiers: Modifiers::NONE });
        q.push(InputEvent::Wheel { delta: -24.0, x: 0.0, y: 0.0, modifiers: Modifiers::NONE });
        let f = q.take_frame();
        assert_eq!(f.wheel_delta(), 24.0);
    }
}
