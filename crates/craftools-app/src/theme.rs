//! 应用层主题偏好：跟随系统 / 固定深色 / 固定浅色，解析为实际渲染主题。
//!
//! 绘制调色板与玻璃材质已迁移到 `craftools-ui::palette`，应用层只保留配置偏好解析与
//! 跨线程 `ThemeSync` 写入所需的纯类型，不再依赖 egui。

use craftools_icons::Icon;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    #[allow(dead_code)]
    pub fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    #[allow(dead_code)]
    pub fn icon(self) -> Icon {
        match self {
            Self::Dark => Icon::Moon,
            Self::Light => Icon::Sun,
        }
    }
}

/// 用户主题偏好：跟随系统、固定深色或固定浅色。
///
/// `config.theme` 继续使用字符串保存以兼容旧配置：`dark`/`light` 保持原语义，
/// 新增 `system`（同时接受 `auto`/`follow` 作为手写别名）。真正渲染使用的仍是解析后的
/// [`ThemeMode`]，这样调色板、DWM 亚克力与托盘/热键逻辑不需要关心偏好来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePreference {
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub fn from_config(s: &str) -> Self {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("light") {
            Self::Light
        } else if trimmed.eq_ignore_ascii_case("system")
            || trimmed.eq_ignore_ascii_case("auto")
            || trimmed.eq_ignore_ascii_case("follow")
        {
            Self::System
        } else {
            Self::Dark
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Dark => "深色",
            Self::Light => "浅色",
        }
    }

    #[allow(dead_code)]
    pub fn icon(self) -> Icon {
        match self {
            Self::System => Icon::Sparkles,
            Self::Dark => Icon::Moon,
            Self::Light => Icon::Sun,
        }
    }

    /// 将偏好结合系统当前浅色状态解析成实际渲染主题。
    pub fn resolve(self, system_is_light: bool) -> ThemeMode {
        match self {
            Self::System => {
                if system_is_light {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                }
            }
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }
}

#[cfg(test)]
mod preference_tests {
    use super::*;

    #[test]
    fn theme_preference_parses_legacy_and_system_values() {
        assert_eq!(ThemePreference::from_config("dark"), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_config("DARK"), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_config("light"), ThemePreference::Light);
        assert_eq!(ThemePreference::from_config(" Light "), ThemePreference::Light);
        assert_eq!(ThemePreference::from_config("system"), ThemePreference::System);
        assert_eq!(ThemePreference::from_config("auto"), ThemePreference::System);
        assert_eq!(ThemePreference::from_config("follow"), ThemePreference::System);
        assert_eq!(ThemePreference::from_config(""), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_config("unknown"), ThemePreference::Dark);
    }

    #[test]
    fn system_preference_resolves_to_registry_theme_while_explicit_stays_fixed() {
        assert_eq!(ThemePreference::System.resolve(true), ThemeMode::Light);
        assert_eq!(ThemePreference::System.resolve(false), ThemeMode::Dark);
        assert_eq!(ThemePreference::Dark.resolve(true), ThemeMode::Dark);
        assert_eq!(ThemePreference::Light.resolve(false), ThemeMode::Light);
    }

    #[test]
    fn theme_preference_strings_round_trip() {
        for pref in [
            ThemePreference::System,
            ThemePreference::Dark,
            ThemePreference::Light,
        ] {
            assert_eq!(ThemePreference::from_config(pref.as_str()), pref);
        }
    }
}
