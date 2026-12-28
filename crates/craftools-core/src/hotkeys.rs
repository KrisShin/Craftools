//! 全局热键配置与字符串解析（与 Win32 MOD_* / VK_* 对应，避免 craftools-core 依赖 UI 框架）。

use serde::{Deserialize, Serialize};

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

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

/// 全部可自定义动作的 id 列表（用于 UI 与托盘线程注册顺序保持一致）。
/// 深色/浅色主题切换与退出 Craftools 已移出可自定义快捷键范围。
pub const HOTKEY_ACTIONS: [&str; 9] = [
    "search",
    "screenshot",
    "pin",
    "record",
    "awake",
    "settings",
    "drop",
    "rebuild",
    "update",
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
            _ => "",
        }
    }

    /// 写入指定动作的热键绑定；未知动作返回 false。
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
            _ => return false,
        }
        true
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

    /// 规范化为可显示/可比较的标准写法，非法返回 `None`。
    pub fn normalize(s: &str) -> Option<String> {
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
            assert!(b.is_empty() || parse(b).is_some(), "invalid binding for {id}: {b}");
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
        assert_eq!(cfg.active_bindings().len(), 4);
    }

    #[test]
    fn removed_theme_and_quit_hotkey_fields_are_ignored_on_load() {
        let json = r#"{"search":"Alt+Space","theme":"Ctrl+T","quit":"Ctrl+Q"}"#;
        let cfg: HotkeyConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.search, "Alt+Space");
        assert!(!HOTKEY_ACTIONS.contains(&"theme"));
        assert!(!HOTKEY_ACTIONS.contains(&"quit"));
        let active = cfg.active_bindings();
        assert_eq!(active.len(), 4);
        assert!(active.iter().all(|(id, _)| *id != "theme" && *id != "quit"));
    }
}
