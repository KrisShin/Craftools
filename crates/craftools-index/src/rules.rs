//! 默认排除规则与规则匹配（PRD §5）。

use crate::util::str_key;
use crate::{ExclusionRule, RuleKind};
use std::path::{Path, PathBuf};

const DEFAULT_DIR_NAMES: &[&str] = &[
    // VCS
    ".git",
    ".svn",
    ".hg",
    // 依赖目录
    "node_modules",
    "bower_components",
    "jspm_packages",
    // 浏览器 / 工具缓存
    ".cache",
    "Cache",
    "Caches",
    "Code Cache",
    "GPUCache",
    "ShaderCache",
    "DawnCache",
    "Crashpad",
    "INetCache",
    "WebCache",
    "node-compile-cache",
    // 包管理器 / 工具链缓存
    ".npm",
    ".yarn",
    "yarn-cache",
    ".pnpm-store",
    ".gradle",
    ".m2",
    ".nuget",
    ".cargo",
    ".rustup",
    // Python 缓存与虚拟环境
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    // 构建输出 / 临时 / 系统组件库
    "target",
    "Temp",
    "tmp",
    "WinSxS",
];

const DEFAULT_PATH_PREFIXES: &[&str] = &[r"C:\ProgramData\Microsoft\Windows\Containers"];

/// 完整的默认排除规则清单（PRD §5）。
/// `DirName` 规则的 id 形如 `dir:.git`，`PathPrefix` 规则的 id 形如 `path:C:\...`。
pub fn default_rules() -> Vec<ExclusionRule> {
    let mut rules = Vec::with_capacity(DEFAULT_DIR_NAMES.len() + DEFAULT_PATH_PREFIXES.len());
    for name in DEFAULT_DIR_NAMES {
        rules.push(ExclusionRule {
            id: format!("dir:{}", name),
            pattern: (*name).to_string(),
            kind: RuleKind::DirName,
            enabled: true,
            builtin: true,
        });
    }
    for p in DEFAULT_PATH_PREFIXES {
        rules.push(ExclusionRule {
            id: format!("path:{}", p),
            pattern: (*p).to_string(),
            kind: RuleKind::PathPrefix,
            enabled: true,
            builtin: true,
        });
    }
    rules
}

/// 编译后的规则集合（大小写不敏感匹配，避免扫描热路径上的分配）。
#[derive(Clone, Debug, Default)]
pub struct CompiledRules {
    /// 小写目录名模式。
    pub dir_names: Vec<String>,
    /// 归一化小写路径前缀（`\` 分隔、无末尾分隔符，盘符根保留末尾 `\`）。
    pub path_prefixes: Vec<String>,
    /// 归一化小写白名单前缀。
    pub whitelist: Vec<String>,
}

impl CompiledRules {
    pub fn new(rules: &[ExclusionRule], whitelist: &[PathBuf]) -> Self {
        let mut dir_names = Vec::new();
        let mut path_prefixes = Vec::new();
        for r in rules {
            if !r.enabled {
                continue;
            }
            let pat = r.pattern.trim();
            if pat.is_empty() {
                continue;
            }
            match r.kind {
                RuleKind::DirName => dir_names.push(pat.to_ascii_lowercase()),
                RuleKind::PathPrefix => {
                    let k = str_key(pat);
                    if !k.is_empty() {
                        path_prefixes.push(k);
                    }
                }
            }
        }
        let whitelist = whitelist
            .iter()
            .map(|w| str_key(&w.to_string_lossy()))
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            dir_names,
            path_prefixes,
            whitelist,
        }
    }

    /// 大小写不敏感路径前缀匹配（按路径段边界）。`path` 为 `\` 分隔字符串。
    pub fn path_has_prefix_ci(path: &str, prefix: &str) -> bool {
        let pb = path.as_bytes();
        let fb = prefix.as_bytes();
        if fb.is_empty() {
            return false;
        }
        if pb.len() < fb.len() {
            return false;
        }
        if !pb[..fb.len()].eq_ignore_ascii_case(fb) {
            return false;
        }
        if pb.len() == fb.len() || fb.last() == Some(&b'\\') {
            return true;
        }
        pb[fb.len()] == b'\\'
    }

    pub fn is_whitelisted(&self, path_str: &str) -> bool {
        let p = trim_sep(path_str);
        self.whitelist
            .iter()
            .any(|w| Self::path_has_prefix_ci(p, w))
    }

    /// 目录是否应被排除（不进入、不展开）。白名单路径前缀优先于排除规则。
    pub fn is_excluded(&self, path: &Path, name: &str) -> bool {
        if self.dir_names.is_empty() && self.path_prefixes.is_empty() {
            return false;
        }
        let ps = path.to_string_lossy();
        let ps = trim_sep(&ps);
        if !self.whitelist.is_empty() && self.is_whitelisted(ps) {
            return false;
        }
        if !self.dir_names.is_empty() && name_matches(&self.dir_names, name) {
            return true;
        }
        if !self.path_prefixes.is_empty()
            && self
                .path_prefixes
                .iter()
                .any(|p| Self::path_has_prefix_ci(ps, p))
        {
            return true;
        }
        false
    }
}

/// 去掉末尾分隔符用于前缀比较（盘符根 `c:\` 保留）。
fn trim_sep(s: &str) -> &str {
    let mut t = s;
    while t.len() > 3 && (t.ends_with('\\') || t.ends_with('/')) {
        t = &t[..t.len() - 1];
    }
    t
}

/// 目录名整段匹配（不区分大小写）。
fn name_matches(lowered_patterns: &[String], name: &str) -> bool {
    if name.is_ascii() {
        lowered_patterns
            .iter()
            .any(|p| p.len() == name.len() && p.as_bytes().eq_ignore_ascii_case(name.as_bytes()))
    } else {
        // 非 ASCII 名称仅可能匹配含非 ASCII 字符的模式（默认清单全为 ASCII）。
        let lower = name.to_lowercase();
        lowered_patterns.contains(&lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_rules_ids_and_flags() {
        let rules = default_rules();
        for name in [
            ".git",
            "node_modules",
            "Code Cache",
            "target",
            "Temp",
            "tmp",
            "WinSxS",
            ".rustup",
            "__pycache__",
        ] {
            let id = format!("dir:{}", name);
            let r = rules.iter().find(|r| r.id == id).unwrap_or_else(|| panic!("missing {}", id));
            assert_eq!(r.kind, RuleKind::DirName);
            assert_eq!(r.pattern, name);
            assert!(r.enabled && r.builtin);
        }
        let p = rules
            .iter()
            .find(|r| r.kind == RuleKind::PathPrefix)
            .expect("path prefix rule");
        assert_eq!(p.id, r"path:C:\ProgramData\Microsoft\Windows\Containers");
        assert_eq!(p.pattern, r"C:\ProgramData\Microsoft\Windows\Containers");
        assert!(p.enabled && p.builtin);
        for name in ["build", "dist", "out", "obj", "bin", "vendor"] {
            assert!(!rules.iter().any(|r| r.pattern.eq_ignore_ascii_case(name)));
        }
        assert!(rules.iter().all(|r| r.enabled && r.builtin));
    }

    #[test]
    fn exclusion_and_whitelist() {
        let rules = CompiledRules::new(
            &default_rules(),
            &[PathBuf::from(r"D:\proj\node_modules")],
        );
        assert!(rules.is_excluded(Path::new(r"D:\proj\.git"), ".git"));
        assert!(rules.is_excluded(Path::new(r"D:\proj\TARGET"), "TARGET"));
        assert!(rules.is_excluded(Path::new(r"D:\proj\Code Cache"), "Code Cache"));
        assert!(!rules.is_excluded(Path::new(r"D:\proj\build"), "build"));
        assert!(!rules.is_excluded(
            Path::new(r"D:\proj\node_modules"),
            "node_modules"
        ));
        assert!(rules.is_excluded(
            Path::new(r"D:\proj\sub\node_modules"),
            "node_modules"
        ));
        // 白名单前缀覆盖其子目录
        assert!(!rules.is_excluded(
            Path::new(r"D:\proj\node_modules\pkg\target"),
            "target"
        ));
        // 路径前缀规则
        assert!(rules.is_excluded(
            Path::new(r"C:\ProgramData\Microsoft\Windows\Containers\ABCD"),
            "ABCD"
        ));
        assert!(rules.is_excluded(
            Path::new(r"c:\programdata\microsoft\windows\containers"),
            "Containers"
        ));
        assert!(!rules.is_excluded(
            Path::new(r"C:\ProgramData\Microsoft\Windows\ContainersX"),
            "ContainersX"
        ));
    }
}
