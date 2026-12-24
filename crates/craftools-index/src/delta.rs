//! 运行期内存增量层（delta）：新增/更新条目、删除集合（按 chunk 引用或路径前缀）。

use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct DeltaEntry {
    /// 完整路径（原始大小写）
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u32,
    pub hidden: bool,
    pub system: bool,
    pub readonly: bool,
    /// 所在目录的键（小写）
    pub parent_key: String,
    /// 自身路径键（小写）
    pub path_key: String,
}

#[derive(Clone, Debug, Default)]
pub struct Delta {
    /// 新增/更新条目：path_key → 条目
    pub entries: HashMap<String, DeltaEntry>,
    /// 快照中已被 delta 条目覆盖的 (chunk uid, 下标)
    pub override_refs: HashSet<(u64, u32)>,
    /// 快照中被删除的 (chunk uid, 下标)
    pub deleted_refs: HashSet<(u64, u32)>,
    /// 被整目录删除的快照子树前缀（小写路径键，以 `\` 结尾，或盘符根 `c:\`）
    pub deleted_prefixes: Vec<String>,
    /// deleted_prefixes 达到上限后仍有新前缀：需要强制全量重扫，不能静默丢弃删除。
    pub prefixes_overflow: bool,
    /// 受影响的 chunk id（优雅退出/阈值刷新时重扫这些 chunk）
    pub affected: HashSet<String>,
    /// 估算的修改计数（用于触发持久化阈值）
    pub modified_count: u64,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
            && self.override_refs.is_empty()
            && self.deleted_refs.is_empty()
            && self.deleted_prefixes.is_empty()
            && !self.prefixes_overflow
    }

    pub fn has_changes(&self) -> bool {
        !self.is_empty()
    }

    /// 扫描时是否需要做 delta 过滤。
    #[inline]
    pub fn has_filter(&self) -> bool {
        !self.entries.is_empty()
            || !self.override_refs.is_empty()
            || !self.deleted_refs.is_empty()
            || !self.deleted_prefixes.is_empty()
            || self.prefixes_overflow
    }

    /// 记录整目录删除前缀；达到上限时置 overflow 标志以触发全量重扫，绝不静默丢弃。
    pub fn add_deleted_prefix(&mut self, prefix: String) {
        if self.deleted_prefixes.contains(&prefix) {
            return;
        }
        if self.deleted_prefixes.len() < 8192 {
            self.deleted_prefixes.push(prefix);
        } else {
            self.prefixes_overflow = true;
        }
    }

    /// 快照条目是否被 delta 隐藏（删除或覆盖）。
    #[inline]
    pub fn is_ref_hidden(&self, uid: u64, idx: u32) -> bool {
        let k = (uid, idx);
        self.deleted_refs.contains(&k) || self.override_refs.contains(&k)
    }

    #[inline]
    pub fn is_under_deleted_prefix(&self, path_key: &str) -> bool {
        self.deleted_prefixes
            .iter()
            .any(|p| path_key.starts_with(p.as_str()))
    }

    pub fn record_affected(&mut self, chunk_id: &str) {
        if !chunk_id.is_empty() {
            self.affected.insert(chunk_id.to_string());
        }
    }

    /// 删除某路径下的所有 delta 条目（整目录删除时使用）。
    pub fn remove_entries_under_prefix(&mut self, prefix: &str) {
        if prefix.is_empty() {
            return;
        }
        self.entries.retain(|k, _| !k.starts_with(prefix));
    }
}

/// 目录键 → 子树前缀（以 `\` 结尾；盘符根 `c:\` 保持原样）。
pub fn make_dir_prefix(dir_key: &str) -> String {
    if dir_key.ends_with('\\') {
        dir_key.to_string()
    } else {
        format!("{}\\", dir_key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_prefix_overflow_is_flagged_instead_of_dropped() {
        let mut d = Delta::default();
        for i in 0..8193 {
            d.add_deleted_prefix(format!("c:\\dir{i}\\"));
        }
        assert_eq!(d.deleted_prefixes.len(), 8192);
        assert!(d.prefixes_overflow);
        assert!(d.has_changes());
        assert!(d.has_filter());
        // 重复前缀不重复计数、也不触发 overflow
        let mut d2 = Delta::default();
        d2.add_deleted_prefix("c:\\a\\".into());
        d2.add_deleted_prefix("c:\\a\\".into());
        assert_eq!(d2.deleted_prefixes.len(), 1);
        assert!(!d2.prefixes_overflow);
    }
}
