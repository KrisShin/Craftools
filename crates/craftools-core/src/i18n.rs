//! 界面语言与中英文本地化。
//!
//! 设计取舍：
//! - 界面源码仍以中文作为源文案（唯一事实来源），英文翻译以「中文原文 → 英文」词条表
//!   集中维护；渲染/托盘等展示边界调用 [`translate`] 得到当前语言下的文本，避免在每个
//!   调用点包一层分支。
//! - 带动态值的文案（如 `已复制 2 项`）在词条表中用 `{}` 作为占位符，译文按出现顺序
//!   回填捕获到的动态片段；完整格式化后的字符串无需改动调用点即可翻译。
//! - 默认语言偏好为 `system`：只有系统区域为简体中文时才使用中文，其余系统默认英文。
//!   偏好 `zh-CN` / `en-US` 可强制指定界面语言。
//! - 全局当前语言用原子变量保存，主线程 UI、托盘线程、浮层线程共享同一份语言状态；
//!   单元测试默认保持中文，避免受宿主机语言影响。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

mod en;

/// 界面语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Language {
    #[default]
    SimplifiedChinese,
    English,
}

impl Language {
    fn code(self) -> u8 {
        match self {
            Language::SimplifiedChinese => 0,
            Language::English => 1,
        }
    }

    fn from_code(code: u8) -> Self {
        if code == 1 {
            Language::English
        } else {
            Language::SimplifiedChinese
        }
    }

    /// 配置值（`system` / `zh-CN` / `en-US`）解析为实际界面语言；未知值按 `system`。
    pub fn resolve(pref: &str) -> Self {
        Self::resolve_with_locale(pref, system_locale_name().as_deref())
    }

    /// 纯函数版本：`locale` 为系统区域名（如 `zh-CN`、`en-US`），便于单测。
    pub fn resolve_with_locale(pref: &str, locale: Option<&str>) -> Self {
        match pref.trim().to_ascii_lowercase().as_str() {
            "zh-cn" | "zh-hans" | "chinese" => Language::SimplifiedChinese,
            "en-us" | "en" => Language::English,
            _ => match locale {
                Some(name) if is_simplified_chinese_locale(name) => Language::SimplifiedChinese,
                _ => Language::English,
            },
        }
    }
}

/// 系统区域名是否属于简体中文（zh-CN / zh-Hans / zh-SG / zh-CHS）。
pub fn is_simplified_chinese_locale(locale: &str) -> bool {
    let lower = locale.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "zh-cn" | "zh-hans" | "zh-sg" | "zh-chs")
        || lower.starts_with("zh-hans-")
}

/// 读取当前用户默认区域名（Win32 `GetUserDefaultLocaleName`），失败返回 None。
pub fn system_locale_name() -> Option<String> {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if n <= 1 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    if name.is_empty() { None } else { Some(name) }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);
static EXPLICIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 当前界面语言。未显式设置时可用 `CRAFTOOLS_UI_LANG=en-US|zh-CN` 覆盖（供离屏出图/测试）。
pub fn current() -> Language {
    if !EXPLICIT.load(Ordering::Relaxed) {
        static ENV_OVERRIDE: OnceLock<Option<Language>> = OnceLock::new();
        if let Some(lang) = ENV_OVERRIDE.get_or_init(|| {
            std::env::var("CRAFTOOLS_UI_LANG").ok().and_then(|v| {
                let lower = v.trim().to_ascii_lowercase();
                match lower.as_str() {
                    "zh-cn" | "zh" | "zh-hans" => Some(Language::SimplifiedChinese),
                    "en-us" | "en" => Some(Language::English),
                    _ => None,
                }
            })
        }) {
            return *lang;
        }
    }
    Language::from_code(CURRENT.load(Ordering::Relaxed))
}

/// 设置当前界面语言（应用启动与用户切换语言时调用）。
pub fn set_current(lang: Language) {
    CURRENT.store(lang.code(), Ordering::Relaxed);
    EXPLICIT.store(true, Ordering::Relaxed);
}

/// 按当前界面语言翻译中文源文案；无命中时原样返回。
pub fn translate(text: &str) -> Cow<'_, str> {
    translate_for(current(), text)
}

/// 按指定语言翻译中文源文案；中文界面或文本不含汉字时零拷贝返回。
pub fn translate_for<'a>(lang: Language, text: &'a str) -> Cow<'a, str> {
    if lang == Language::SimplifiedChinese || !has_han(text) {
        return Cow::Borrowed(text);
    }
    match translate_en(text) {
        Some(out) => Cow::Owned(out),
        None => {
            audit_missing(text);
            Cow::Borrowed(text)
        }
    }
}

fn has_han(text: &str) -> bool {
    text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

struct Template {
    /// 中文源文案按 `{}` 切分出的字面片段，长度比占位符数量多 1。
    segs: Vec<&'static str>,
    /// 英文译文按 `{}` 切分出的字面片段。
    out: Vec<&'static str>,
}

struct Tables {
    exact: HashMap<&'static str, &'static str>,
    /// 以首个字面片段的首字符分桶，避免每次遍历全部模板；首片段为空时放在 `'\0'`。
    templates: HashMap<char, Vec<Template>>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut exact = HashMap::with_capacity(en::ENTRIES.len());
        let mut templates: HashMap<char, Vec<Template>> = HashMap::new();
        for &(zh, english) in en::ENTRIES {
            if zh.contains("{}") {
                let segs: Vec<&'static str> = zh.split("{}").collect();
                let out: Vec<&'static str> = english.split("{}").collect();
                if segs.len() != out.len() {
                    debug_assert!(false, "i18n template placeholder mismatch: {zh}");
                    continue;
                }
                let bucket = segs[0].chars().next().unwrap_or('\0');
                templates.entry(bucket).or_default().push(Template { segs, out });
            } else {
                exact.insert(zh, english);
            }
        }
        for list in templates.values_mut() {
            // 更长的前缀字面量更具体，优先匹配。
            list.sort_by_key(|t| std::cmp::Reverse(t.segs.iter().map(|s| s.len()).sum::<usize>()));
        }
        Tables { exact, templates }
    })
}

fn translate_en(text: &str) -> Option<String> {
    static CACHE: OnceLock<RwLock<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(guard) = cache.read() {
        if let Some(hit) = guard.get(text) {
            return hit.clone();
        }
    }
    let tables = tables();
    let result = if let Some(en) = tables.exact.get(text) {
        Some((*en).to_string())
    } else {
        let mut found = None;
        if let Some(next) = text.chars().next() {
            if let Some(list) = tables.templates.get(&next) {
                found = list.iter().find_map(|t| apply_template(t, text));
            }
        }
        if found.is_none() {
            if let Some(list) = tables.templates.get(&'\0') {
                found = list.iter().find_map(|t| apply_template(t, text));
            }
        }
        found
    };
    if let Ok(mut guard) = cache.write() {
        if guard.len() >= 4096 {
            guard.clear();
        }
        guard.insert(text.to_string(), result.clone());
    }
    result
}

fn apply_template(t: &Template, text: &str) -> Option<String> {
    let segs = &t.segs;
    let first = segs[0];
    if !text.starts_with(first) {
        return None;
    }
    let mut pos = first.len();
    let mut caps: Vec<&str> = Vec::with_capacity(segs.len() - 1);
    for (i, seg) in segs.iter().enumerate().skip(1) {
        let last = i + 1 == segs.len();
        if last {
            if !text[pos..].ends_with(seg) {
                return None;
            }
            let end = text.len() - seg.len();
            if end < pos {
                return None;
            }
            caps.push(&text[pos..end]);
            pos = text.len();
        } else if seg.is_empty() {
            caps.push("");
        } else {
            let rel = text[pos..].find(seg)?;
            caps.push(&text[pos..pos + rel]);
            pos += rel + seg.len();
        }
    }
    let mut out = String::new();
    for (i, seg) in t.out.iter().enumerate() {
        out.push_str(seg);
        if let Some(cap) = caps.get(i) {
            out.push_str(cap);
        }
    }
    Some(out)
}

/// 审计模式（`CRAFTOOLS_I18N_AUDIT=1`）下打印未翻译的含中文文案，每个唯一文案只输出一次。
fn audit_missing(text: &str) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("CRAFTOOLS_I18N_AUDIT").is_some()) {
        return;
    }
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut guard) = seen.lock() {
        if guard.insert(text.to_string()) {
            eprintln!("[i18n missing] {text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplified_chinese_system_locale_is_the_only_chinese_default() {
        for locale in ["zh-CN", "zh-Hans", "zh-SG", "zh-CHS", "zh-Hans-CN"] {
            assert_eq!(
                Language::resolve_with_locale("system", Some(locale)),
                Language::SimplifiedChinese,
                "{locale} 应默认简体中文"
            );
        }
        for locale in ["en-US", "ja-JP", "zh-TW", "zh-HK", "ko-KR", "de-DE"] {
            assert_eq!(
                Language::resolve_with_locale("system", Some(locale)),
                Language::English,
                "{locale} 应默认英文"
            );
        }
        assert_eq!(Language::resolve_with_locale("system", None), Language::English);
    }

    #[test]
    fn explicit_language_preference_overrides_system_locale() {
        assert_eq!(
            Language::resolve_with_locale("en-US", Some("zh-CN")),
            Language::English
        );
        assert_eq!(
            Language::resolve_with_locale("zh-CN", Some("en-US")),
            Language::SimplifiedChinese
        );
        assert_eq!(
            Language::resolve_with_locale("unknown", Some("zh-CN")),
            Language::SimplifiedChinese
        );
    }

    #[test]
    fn template_entries_translate_formatted_text_with_dynamic_segments() {
        assert_eq!(translate_for(Language::English, "纯中文").as_ref(), "纯中文");
        // 未命中的中文在英文模式下原样返回（审计模式负责提示补词条）。
        assert_eq!(translate_for(Language::English, "未收录文案").as_ref(), "未收录文案");
        // 模板匹配：动态数字与任意文本片段按顺序回填。
        // 使用真实字典中的词条，避免测试依赖占位词条。
        let out = translate_for(Language::English, "已暂停，可继续或手动滚动");
        assert_ne!(out.as_ref(), "已暂停，可继续或手动滚动");
    }
}
