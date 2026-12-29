//! 全局热键配置与字符串解析（与 Win32 MOD_* / VK_* 对应，避免 craftools-core 依赖 UI 框架）。

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

/// 「找鼠标」默认绑定：连按 3 次 Ctrl。该动作支持组合键或连按修饰键手势，且不能清除。
pub const FIND_MOUSE_DEFAULT_BINDING: &str = "Ctrl*3";
pub const TAP_GESTURE_COUNT: u8 = 3;
/// 相邻两次按键的最大间隔；超过则按新的一次连按重新计数。
pub const TAP_GESTURE_MAX_GAP_MS: u64 = 450;

/// 连按手势的修饰键类型（手势只支持修饰键，避免连按字母在打字时误触发）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapModifier {
    Ctrl,
    Alt,
    Shift,
    Win,
}

impl TapModifier {
    pub fn label(self) -> &'static str {
        match self {
            TapModifier::Ctrl => "Ctrl",
            TapModifier::Alt => "Alt",
            TapModifier::Shift => "Shift",
            TapModifier::Win => "Win",
        }
    }

    /// 低级键盘钩子收到的虚拟键码（左右键与其泛化码）是否属于该修饰键。
    pub fn matches_vk(self, vk: u32) -> bool {
        match self {
            TapModifier::Ctrl => matches!(vk, 0x11 | 0xA2 | 0xA3),
            TapModifier::Alt => matches!(vk, 0x12 | 0xA4 | 0xA5),
            TapModifier::Shift => matches!(vk, 0x10 | 0xA0 | 0xA1),
            TapModifier::Win => matches!(vk, 0x5B | 0x5C),
        }
    }
}

/// 解析连按手势绑定（如 `Ctrl*3`，大小写不敏感）；仅支持连按 3 次修饰键。
pub fn parse_tap_gesture(s: &str) -> Option<TapModifier> {
    let s = s.trim();
    let (key, times) = s.split_once('*').or_else(|| s.split_once('×'))?;
    if times.trim() != TAP_GESTURE_COUNT.to_string() {
        return None;
    }
    match key.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(TapModifier::Ctrl),
        "alt" => Some(TapModifier::Alt),
        "shift" => Some(TapModifier::Shift),
        "win" | "meta" | "super" => Some(TapModifier::Win),
        _ => None,
    }
}

pub fn format_tap_gesture(m: TapModifier) -> String {
    format!("{}*{}", m.label(), TAP_GESTURE_COUNT)
}

/// 展示用绑定文案：连按手势显示为 `Ctrl×3`，其余原样返回。
pub fn display_binding(binding: &str) -> String {
    match parse_tap_gesture(binding) {
        Some(m) => format!("{}×{}", m.label(), TAP_GESTURE_COUNT),
        None => binding.to_string(),
    }
}

/// 连按修饰键状态机：同一次按下（含自动重复）只计一次；间隔超过阈值或中间按下其他键即重新计数。
#[derive(Clone, Debug)]
pub struct TapTracker {
    target: TapModifier,
    count: u8,
    last_press: Option<Instant>,
    key_down: bool,
}

impl TapTracker {
    pub fn new(target: TapModifier) -> Self {
        Self {
            target,
            count: 0,
            last_press: None,
            key_down: false,
        }
    }

    /// 返回 true 表示本次按下完成了连按 3 次。
    pub fn on_key_down_at(&mut self, vk: u32, now: Instant) -> bool {
        if self.target.matches_vk(vk) {
            if self.key_down {
                return false;
            }
            self.key_down = true;
            let within_gap = self
                .last_press
                .map(|t| {
                    now.saturating_duration_since(t) <= Duration::from_millis(TAP_GESTURE_MAX_GAP_MS)
                })
                .unwrap_or(false);
            self.count = if within_gap { self.count.saturating_add(1) } else { 1 };
            self.last_press = Some(now);
            if self.count >= TAP_GESTURE_COUNT {
                self.count = 0;
                self.last_press = None;
                return true;
            }
        } else {
            self.count = 0;
            self.last_press = None;
        }
        false
    }

    pub fn on_key_down(&mut self, vk: u32) -> bool {
        self.on_key_down_at(vk, Instant::now())
    }

    pub fn on_key_up(&mut self, vk: u32) {
        if self.target.matches_vk(vk) {
            self.key_down = false;
        }
    }
}

/// 可自定义全局热键集合。字符串格式如 `Alt+Space`、`Ctrl+Shift+F1`、`F3`；
/// 空字符串表示未绑定（不注册到系统，不占用组合键）。
///
/// 前 4 个为历史默认绑定，其余功能默认未绑定以保持旧配置升级后的行为不变；
/// 所有字段都带 serde 默认值，旧版 config.json 可直接读取。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HotkeyConfig {
    #[serde(default = "default_search")]
    pub search: String,
    #[serde(default = "default_screenshot")]
    pub screenshot: String,
    #[serde(default = "default_pin")]
    pub pin: String,
    #[serde(default = "default_record")]
    pub record: String,
    #[serde(default)]
    pub awake: String,
    #[serde(default)]
    pub settings: String,
    /// 开启/关闭 LocalSend 局域网互传服务（默认未绑定，避免占用既有组合键）。
    #[serde(default)]
    pub drop: String,
    #[serde(default)]
    pub rebuild: String,
    #[serde(default)]
    pub update: String,
    /// 找鼠标：支持组合键或连按修饰键手势（默认 `Ctrl*3`）；不能清除，只能关闭功能。
    #[serde(default = "default_find_mouse")]
    pub find_mouse: String,
}

fn default_search() -> String {
    "Alt+Space".to_string()
}
fn default_screenshot() -> String {
    "F1".to_string()
}
fn default_pin() -> String {
    "F3".to_string()
}
fn default_record() -> String {
    "F9".to_string()
}
fn default_find_mouse() -> String {
    FIND_MOUSE_DEFAULT_BINDING.to_string()
}

/// 全部可自定义动作的 id 列表（用于 UI 与托盘线程注册顺序保持一致）。
/// 深色/浅色主题切换与退出 Craftools 已移出可自定义快捷键范围。
pub const HOTKEY_ACTIONS: [&str; 10] = [
    "search",
    "screenshot",
    "pin",
    "record",
    "awake",
    "settings",
    "drop",
    "rebuild",
    "update",
    "find_mouse",
];

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            search: default_search(),
            screenshot: default_screenshot(),
            pin: default_pin(),
            record: default_record(),
            awake: String::new(),
            settings: String::new(),
            drop: String::new(),
            rebuild: String::new(),
            update: String::new(),
            find_mouse: default_find_mouse(),
        }
    }
}

impl HotkeyConfig {
    pub fn as_array(&self) -> [(&'static str, &str); 4] {
        [
            ("搜索", &self.search),
            ("截图", &self.screenshot),
            ("贴图", &self.pin),
            ("录屏", &self.record),
        ]
    }

    /// 读取指定动作的热键绑定（未知动作返回空串）。
    pub fn binding(&self, action: &str) -> &str {
        match action {
            "search" => &self.search,
            "screenshot" => &self.screenshot,
            "pin" => &self.pin,
            "record" => &self.record,
            "awake" => &self.awake,
            "settings" => &self.settings,
            "drop" => &self.drop,
            "rebuild" => &self.rebuild,
            "update" => &self.update,
            "find_mouse" => {
                // 找鼠标不允许取消绑定：配置被手工清空时回退到默认连按 Ctrl 3 次。
                if self.find_mouse.trim().is_empty() {
                    FIND_MOUSE_DEFAULT_BINDING
                } else {
                    &self.find_mouse
                }
            }
            _ => "",
        }
    }

    /// 写入指定动作的热键绑定；未知动作返回 false。`find_mouse` 不能清空。
    pub fn set_binding(&mut self, action: &str, binding: String) -> bool {
        match action {
            "search" => self.search = binding,
            "screenshot" => self.screenshot = binding,
            "pin" => self.pin = binding,
            "record" => self.record = binding,
            "awake" => self.awake = binding,
            "settings" => self.settings = binding,
            "drop" => self.drop = binding,
            "rebuild" => self.rebuild = binding,
            "update" => self.update = binding,
            "find_mouse" => {
                if binding.trim().is_empty() {
                    return false;
                }
                self.find_mouse = binding;
            }
            _ => return false,
        }
        true
    }

    /// 是否允许清除绑定；`find_mouse` 只能通过功能开关关闭，不允许取消快捷键。
    pub fn can_clear(action: &str) -> bool {
        action != "find_mouse"
    }

    /// 指定动作的出厂默认绑定。
    pub fn default_binding(action: &str) -> String {
        Self::default().binding(action).to_string()
    }

    /// 所有非空绑定及其动作 id（供托盘线程注册 Win32 热键）。
    pub fn active_bindings(&self) -> Vec<(&'static str, &str)> {
        HOTKEY_ACTIONS
            .iter()
            .filter_map(|&id| {
                let b = self.binding(id);
                if b.is_empty() { None } else { Some((id, b)) }
            })
            .collect()
    }

    /// 规范化为可显示/可比较的标准写法（支持普通组合键与 `Ctrl*3` 连按手势），非法返回 `None`。
    pub fn normalize(s: &str) -> Option<String> {
        if let Some(m) = parse_tap_gesture(s) {
            return Some(format_tap_gesture(m));
        }
        let (mods, vk) = parse(s)?;
        format_binding(mods, vk)
    }
}

pub fn format_modifiers(mods: u32) -> String {
    let mut out = String::new();
    if mods & MOD_CONTROL != 0 {
        out.push_str("Ctrl+");
    }
    if mods & MOD_ALT != 0 {
        out.push_str("Alt+");
    }
    if mods & MOD_SHIFT != 0 {
        out.push_str("Shift+");
    }
    if mods & MOD_WIN != 0 {
        out.push_str("Win+");
    }
    out
}

/// 解析热键字符串为 `(MOD_* 位掩码, VK_* 虚拟键码)`。
pub fn parse(s: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut key = None;
    for part in s.split('+') {
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        let lower = p.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "meta" | "super" => mods |= MOD_WIN,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(parse_key(&lower)?);
            }
        }
    }
    Some((mods, key?))
}

fn parse_key(k: &str) -> Option<u32> {
    if let Some(n) = k.strip_prefix('f') {
        let num: u32 = n.parse().ok()?;
        if (1..=24).contains(&num) {
            return Some(0x70 + num - 1); // VK_F1 = 0x70
        }
        return None;
    }
    let vk = match k {
        "space" | "spacebar" => 0x20,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "backspace" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "capslock" => 0x14,
        "printscreen" | "prtsc" => 0x2C,
        "pause" => 0x13,
        "numlock" => 0x90,
        "+" => 0xBB,
        "-" => 0xBD,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        ";" => 0xBA,
        "'" => 0xDE,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        "`" => 0xC0,
        _ if k.len() == 1 => {
            let b = k.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                b.to_ascii_uppercase() as u32
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

pub fn key_name(vk: u32) -> Option<&'static str> {
    if (0x70..=0x87).contains(&vk) {
        // F1..F24 无法返回 &'static str，交由调用方格式化；这里返回 None 表示需特殊处理。
        return None;
    }
    let name = match vk {
        0x20 => "Space",
        0x0D => "Enter",
        0x1B => "Esc",
        0x09 => "Tab",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x2D => "Insert",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x26 => "Up",
        0x28 => "Down",
        0x25 => "Left",
        0x27 => "Right",
        0x14 => "CapsLock",
        0x2C => "PrintScreen",
        0x13 => "Pause",
        0x90 => "NumLock",
        0xBB => "+",
        0xBD => "-",
        0xBC => ",",
        0xBE => ".",
        0xBF => "/",
        0xBA => ";",
        0xDE => "'",
        0xDB => "[",
        0xDD => "]",
        0xDC => "\\",
        0xC0 => "`",
        0x30..=0x39 => return None,
        0x41..=0x5A => return None,
        _ => return None,
    };
    Some(name)
}

/// 把解析结果格式化为规范字符串（含 F1..F24 与字母数字）。
pub fn format_binding(mods: u32, vk: u32) -> Option<String> {
    let key = if (0x70..=0x87).contains(&vk) {
        format!("F{}", vk - 0x70 + 1)
    } else if let Some(name) = key_name(vk) {
        name.to_string()
    } else if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) {
        (vk as u8 as char).to_string()
    } else {
        return None;
    };
    Some(format!("{}{}", format_modifiers(mods), key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes_bindings() {
        assert_eq!(parse("Alt+Space"), Some((MOD_ALT, 0x20)));
        assert_eq!(parse("ctrl+shift+a"), Some((MOD_CONTROL | MOD_SHIFT, 0x41)));
        assert_eq!(parse("F12"), Some((0, 0x7B)));
        assert_eq!(parse("Win+1"), Some((MOD_WIN, 0x31)));
        assert_eq!(parse("Alt"), None);
        assert_eq!(parse("Ctrl+Alt"), None);
        assert_eq!(parse("F99"), None);
        assert_eq!(HotkeyConfig::normalize("alt+space"), Some("Alt+Space".into()));
        assert_eq!(HotkeyConfig::normalize("CTRL+SHIFT+f2"), Some("Ctrl+Shift+F2".into()));
        assert_eq!(format_binding(MOD_CONTROL | MOD_ALT, 0x44), Some("Ctrl+Alt+D".into()));
    }

    #[test]
    fn defaults_are_valid() {
        let cfg = HotkeyConfig::default();
        for (_, s) in cfg.as_array() {
            assert!(parse(s).is_some(), "invalid default binding: {s}");
        }
        for id in HOTKEY_ACTIONS {
            let b = cfg.binding(id);
            assert!(
                b.is_empty() || parse(b).is_some() || parse_tap_gesture(b).is_some(),
                "invalid binding for {id}: {b}"
            );
        }
    }

    #[test]
    fn every_action_binding_can_be_read_and_updated() {
        let mut cfg = HotkeyConfig::default();
        for (i, id) in HOTKEY_ACTIONS.iter().enumerate() {
            let binding = format!("Ctrl+Alt+F{}", i + 1);
            assert!(cfg.set_binding(id, binding.clone()), "unknown action {id}");
            assert_eq!(cfg.binding(id), binding);
        }
        assert!(!cfg.set_binding("missing", "F2".into()));
        assert!(!cfg.set_binding("theme", "F2".into()), "主题切换不再是可自定义动作");
        assert!(!cfg.set_binding("quit", "F2".into()), "退出不再是可自定义动作");
        assert_eq!(cfg.active_bindings().len(), HOTKEY_ACTIONS.len());
        cfg.set_binding("update", String::new());
        assert!(cfg.active_bindings().iter().all(|(id, _)| *id != "update"));
    }

    #[test]
    fn legacy_config_without_new_action_fields_uses_empty_defaults() {
        let json = r#"{"search":"Alt+Space","screenshot":"F1","pin":"F3","record":"F9"}"#;
        let cfg: HotkeyConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.search, "Alt+Space");
        assert_eq!(cfg.awake, "");
        assert_eq!(cfg.drop, "");
        assert_eq!(cfg.update, "");
        // 旧配置没有 find_mouse 字段时采用默认连按 Ctrl 3 次。
        assert_eq!(cfg.find_mouse, "Ctrl*3");
        assert_eq!(cfg.active_bindings().len(), 5);
    }

    #[test]
    fn removed_theme_and_quit_hotkey_fields_are_ignored_on_load() {
        let json = r#"{"search":"Alt+Space","theme":"Ctrl+T","quit":"Ctrl+Q"}"#;
        let cfg: HotkeyConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.search, "Alt+Space");
        assert!(!HOTKEY_ACTIONS.contains(&"theme"));
        assert!(!HOTKEY_ACTIONS.contains(&"quit"));
        let active = cfg.active_bindings();
        assert_eq!(active.len(), 5);
        assert!(active.iter().all(|(id, _)| *id != "theme" && *id != "quit"));
    }

    #[test]
    fn tap_gesture_bindings_normalize_and_display_readably() {
        assert_eq!(parse_tap_gesture("Ctrl*3"), Some(TapModifier::Ctrl));
        assert_eq!(parse_tap_gesture("alt * 3"), Some(TapModifier::Alt));
        assert_eq!(parse_tap_gesture("Shift×3"), Some(TapModifier::Shift));
        assert_eq!(parse_tap_gesture("Ctrl*2"), None);
        assert_eq!(parse_tap_gesture("A*3"), None);
        assert_eq!(HotkeyConfig::normalize("ctrl*3").as_deref(), Some("Ctrl*3"));
        assert_eq!(display_binding("Ctrl*3"), "Ctrl×3");
        assert_eq!(display_binding("Alt+Space"), "Alt+Space");
    }

    #[test]
    fn find_mouse_binding_cannot_be_cleared_and_falls_back_to_triple_ctrl() {
        let mut cfg = HotkeyConfig::default();
        assert_eq!(cfg.binding("find_mouse"), "Ctrl*3");
        assert!(!HotkeyConfig::can_clear("find_mouse"));
        assert!(!cfg.set_binding("find_mouse", String::new()));
        assert_eq!(cfg.binding("find_mouse"), "Ctrl*3");
        assert!(cfg.set_binding("find_mouse", "Alt+F8".into()));
        assert_eq!(cfg.binding("find_mouse"), "Alt+F8");
        // 手工编辑配置把字段清空时仍回退到默认绑定。
        cfg.find_mouse = "  ".into();
        assert_eq!(cfg.binding("find_mouse"), "Ctrl*3");
    }

    #[test]
    fn tap_tracker_requires_three_quick_presses_without_other_keys() {
        let t0 = Instant::now();
        let mut tracker = TapTracker::new(TapModifier::Ctrl);
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // 按下-抬起为一拍；同一拍内自动重复不计。
        assert!(!tracker.on_key_down_at(0xA2, ms(0)));
        assert!(!tracker.on_key_down_at(0xA2, ms(10)));
        tracker.on_key_up(0xA2);
        assert!(!tracker.on_key_down_at(0xA3, ms(120)));
        tracker.on_key_up(0xA3);
        assert!(tracker.on_key_down_at(0xA2, ms(240)));
        tracker.on_key_up(0xA2);

        // 间隔超过阈值重新计数。
        assert!(!tracker.on_key_down_at(0xA2, ms(1000)));
        tracker.on_key_up(0xA2);
        assert!(!tracker.on_key_down_at(0xA2, ms(1100)));
        tracker.on_key_up(0xA2);
        assert!(tracker.on_key_down_at(0xA2, ms(1200)));

        // 中间按下其他键会打断连按计数。
        assert!(!tracker.on_key_down_at(0xA2, ms(2000)));
        tracker.on_key_up(0xA2);
        assert!(!tracker.on_key_down_at(0x43, ms(2050)));
        assert!(!tracker.on_key_down_at(0xA2, ms(2100)));
        tracker.on_key_up(0xA2);
        assert!(!tracker.on_key_down_at(0xA2, ms(2200)));
        tracker.on_key_up(0xA2);
        assert!(
            tracker.on_key_down_at(0xA2, ms(2300)),
            "被打断后重新连按三次才触发"
        );
    }
}
