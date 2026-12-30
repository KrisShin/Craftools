//! 常用命中统计：记录用户实际打开/执行过的搜索项次数，用于启动器结果排序加权。
//!
//! 独立于 `config.json`，保存在 `%LOCALAPPDATA%\Craftools\usage.json`（与笔记一致使用
//! 临时文件 + rename 原子写入，避免拖慢配置写盘）。它是可丢弃的排序缓存：解析失败只记录
//! WARN 并回退空统计，不覆盖原文件；删除该文件仅丢失常用加权，不影响任何其他功能。
//! 条目上限 [`MAX_USAGE_ENTRIES`]，超出时优先淘汰最久未使用的项，防止长期积累无限增长。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 常用命中最多保留的条目数；超出后按 `last_used` 淘汰最旧记录。
pub const MAX_USAGE_ENTRIES: usize = 500;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsageEntry {
    /// 累计打开/执行次数。
    #[serde(default)]
    pub count: u32,
    /// 最近一次使用时间（Unix 秒）：用于「最近」排序与超出上限时淘汰。
    #[serde(default)]
    pub last_used: u64,
    /// 命中时的条目快照，供「常用/最近」快捷行在应用列表或索引尚未就绪时展示。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// 原始大小写路径（文件/应用）或 URL；旧版 usage.json 缺少时回退解析 key 后缀。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(default)]
    pub is_dir: bool,
}

/// 记录命中时随条目一起保存的展示快照。
#[derive(Clone, Debug, Default)]
pub struct UsageSnapshot {
    pub name: String,
    pub detail: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsageStats {
    #[serde(default)]
    pub entries: HashMap<String, UsageEntry>,
}

pub fn usage_path() -> PathBuf {
    craftools_core::paths::data_dir().join("usage.json")
}

pub fn load_usage() -> UsageStats {
    load_usage_from(&usage_path())
}

pub fn load_usage_from(path: &Path) -> UsageStats {
    match std::fs::read_to_string(path) {
        Ok(s) => match serde_json::from_str::<UsageStats>(&s) {
            Ok(stats) => stats,
            Err(e) => {
                craftools_core::logging::write(
                    "WARN",
                    &format!("usage parse failed: {e}; using empty usage stats"),
                );
                UsageStats::default()
            }
        },
        Err(_) => UsageStats::default(),
    }
}

pub fn save_usage(stats: &UsageStats) -> anyhow::Result<()> {
    save_usage_to(&usage_path(), stats)
}

pub fn save_usage_to(path: &Path, stats: &UsageStats) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(stats)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl UsageStats {
    /// 记录一次命中并返回累计次数（仅测试用快捷入口，不刷新展示快照）。
    #[cfg(test)]
    pub fn record(&mut self, key: &str, now: u64) -> u32 {
        self.record_with(key, now, None)
    }

    /// 记录一次命中并同时刷新条目展示快照。
    pub fn record_with(&mut self, key: &str, now: u64, snapshot: Option<&UsageSnapshot>) -> u32 {
        let entry = self.entries.entry(key.to_string()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.last_used = now;
        if let Some(s) = snapshot {
            entry.name = s.name.clone();
            entry.detail = s.detail.clone();
            entry.path = s.path.clone();
            entry.is_dir = s.is_dir;
        }
        let count = entry.count;
        self.prune();
        count
    }

    pub fn count(&self, key: &str) -> u32 {
        self.entries.get(key).map_or(0, |e| e.count)
    }

    /// 超出条目上限时淘汰最久未使用的记录（次数少且时间旧的优先）。
    fn prune(&mut self) {
        if self.entries.len() <= MAX_USAGE_ENTRIES {
            return;
        }
        let mut order: Vec<(u64, String)> = self
            .entries
            .iter()
            .map(|(k, e)| (e.last_used, k.clone()))
            .collect();
        order.sort();
        let remove = self.entries.len() - MAX_USAGE_ENTRIES;
        for (_, key) in order.into_iter().take(remove) {
            self.entries.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_accumulates_counts_and_round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("craftools-usage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("usage.json");
        let mut stats = UsageStats::default();
        assert_eq!(stats.record("file:c:\\a.txt", 100), 1);
        assert_eq!(stats.record("file:c:\\a.txt", 200), 2);
        stats.record("app:c:\\b.exe", 300);
        save_usage_to(&path, &stats).unwrap();
        let loaded = load_usage_from(&path);
        assert_eq!(loaded.count("file:c:\\a.txt"), 2);
        assert_eq!(loaded.count("app:c:\\b.exe"), 1);
        assert_eq!(loaded.entries["file:c:\\a.txt"].last_used, 200);
        assert_eq!(loaded.count("missing"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_fields_round_trip_and_legacy_entries_still_load() {
        let dir = std::env::temp_dir().join(format!("craftools-usage-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("usage.json");
        // 旧版只有 count/last_used 的条目必须兼容加载。
        std::fs::write(&path, r#"{"entries":{"cmd:Settings":{"count":2,"last_used":10}}}"#).unwrap();
        let legacy = load_usage_from(&path);
        assert_eq!(legacy.count("cmd:Settings"), 2);
        assert!(legacy.entries["cmd:Settings"].name.is_empty());
        let mut stats = legacy;
        let snap = UsageSnapshot {
            name: "report.pdf".into(),
            detail: r"D:\Docs".into(),
            path: r"D:\Docs\report.pdf".into(),
            is_dir: false,
        };
        stats.record_with("file:d:\\docs\\report.pdf", 20, Some(&snap));
        save_usage_to(&path, &stats).unwrap();
        let loaded = load_usage_from(&path);
        let e = &loaded.entries["file:d:\\docs\\report.pdf"];
        assert_eq!(e.name, "report.pdf");
        assert_eq!(e.path, r"D:\Docs\report.pdf");
        assert_eq!(e.count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_usage_file_falls_back_to_empty_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("craftools-usage-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("usage.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let stats = load_usage_from(&path);
        assert!(stats.entries.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json", "解析失败不能覆盖原文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entries_beyond_limit_drop_least_recently_used_first() {
        let mut stats = UsageStats::default();
        for i in 0..MAX_USAGE_ENTRIES {
            stats.record(&format!("k{i}"), i as u64);
        }
        stats.record("fresh", 10_000);
        assert_eq!(stats.entries.len(), MAX_USAGE_ENTRIES);
        assert_eq!(stats.count("k0"), 0, "最久未使用的记录应被淘汰");
        assert_eq!(stats.count("fresh"), 1);
        assert_eq!(stats.count(&format!("k{}", MAX_USAGE_ENTRIES - 1)), 1);
    }
}
