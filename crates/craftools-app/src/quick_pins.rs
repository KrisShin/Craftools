//! 搜索主界面「常用」固定项持久化：用户固定的文件/文件夹/应用/命令/书签/笔记及拖拽后的顺序。
//!
//! 独立文件 `%LOCALAPPDATA%\Craftools\quick_pins.json`，临时文件 + rename 原子写入；
//! 解析失败只记 WARN 并回退空列表，不覆盖原文件（与 usage.rs / notes 约定一致）。
//! 固定项是用户显式操作的结果，因此不做自动淘汰，只以 [`MAX_PINNED_ITEMS`] 限制条目数。
//! 空 key 不视为有效固定项；历史脏数据里的重复 key 在 `pin` 时按保留首个去重。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 固定的条目上限；达到上限后 pin 返回 false。
pub const MAX_PINNED_ITEMS: usize = 64;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PinnedQuickItem {
    /// usage key：`file:<小写路径>` / `app:<小写路径>` / `cmd:<CommandId>` / `bm:<url>` / `note:<id>` / `note-name:<名称>` 等，原样保存。
    pub key: String,
    /// 展示快照（索引/应用列表尚未就绪时也能显示）。
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_dir: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuickPins {
    /// 顺序即用户拖拽后的固定显示顺序。
    #[serde(default)]
    pub items: Vec<PinnedQuickItem>,
}

pub fn quick_pins_path() -> PathBuf {
    craftools_core::paths::data_dir().join("quick_pins.json")
}

pub fn load_quick_pins() -> QuickPins {
    load_quick_pins_from(&quick_pins_path())
}

pub fn load_quick_pins_from(path: &Path) -> QuickPins {
    match std::fs::read_to_string(path) {
        Ok(s) => match serde_json::from_str::<QuickPins>(&s) {
            Ok(pins) => pins,
            Err(e) => {
                craftools_core::logging::write(
                    "WARN",
                    &format!("quick_pins parse failed: {e}; using empty quick pins"),
                );
                QuickPins::default()
            }
        },
        Err(_) => QuickPins::default(),
    }
}

pub fn save_quick_pins(pins: &QuickPins) -> anyhow::Result<()> {
    save_quick_pins_to(&quick_pins_path(), pins)
}

pub fn save_quick_pins_to(path: &Path, pins: &QuickPins) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(pins)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

impl QuickPins {
    /// 是否已固定该 key。
    pub fn is_pinned(&self, key: &str) -> bool {
        !key.is_empty() && self.items.iter().any(|it| it.key == key)
    }

    /// 固定条目：已存在同 key 返回 false 不改动；达到 MAX_PINNED_ITEMS 返回 false；成功追加到末尾返回 true。若 items 中存在重复 key 历史脏数据，去重保留首个。
    pub fn pin(&mut self, item: PinnedQuickItem) -> bool {
        if item.key.trim().is_empty() {
            return false;
        }
        self.dedup_keeping_first();
        if self.is_pinned(&item.key) {
            return false;
        }
        if self.items.len() >= MAX_PINNED_ITEMS {
            return false;
        }
        self.items.push(item);
        true
    }

    /// 取消固定：存在则移除并返回 true，不存在返回 false。
    pub fn unpin(&mut self, key: &str) -> bool {
        if key.is_empty() {
            return false;
        }
        let before = self.items.len();
        self.items.retain(|it| it.key != key);
        self.items.len() != before
    }

    /// 拖拽重排：把 `from` 处条目移动到插入位置 `to`（语义：先 remove(from)，再 insert(to.min(len))；`from >= len` 或 `to > len` 返回 false 不改动；`from == to` 返回 false（无变化）；返回值表示是否发生变化）。
    #[allow(dead_code)]
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.items.len();
        if from >= len || to > len || from == to {
            return false;
        }
        let item = self.items.remove(from);
        let insert_at = to.min(self.items.len());
        self.items.insert(insert_at, item);
        true
    }

    /// 按 key 定位并移动到目标下标（语义同 move_item，target 越界返回 false）。key 不存在返回 false。
    #[allow(dead_code)]
    pub fn move_key_to_index(&mut self, key: &str, target: usize) -> bool {
        let len = self.items.len();
        let Some(idx) = self.items.iter().position(|it| it.key == key) else {
            return false;
        };
        if target >= len {
            return false;
        }
        self.move_item(idx, target)
    }

    /// 按 key 查条目。
    pub fn get(&self, key: &str) -> Option<&PinnedQuickItem> {
        self.items.iter().find(|it| it.key == key)
    }

    /// 按给定的完整 key 顺序同步固定项的相对顺序（常用行整体拖拽后调用，保持固定项顺序与
    /// 常用行中固定项的相对顺序一致）；未出现在 `ordered_keys` 中的固定项保持原相对顺序排在末尾。
    /// 返回固定项顺序是否发生变化。
    pub fn sync_order_by_keys(&mut self, ordered_keys: &[String]) -> bool {
        let before: Vec<String> = self.items.iter().map(|it| it.key.clone()).collect();
        let positions: std::collections::HashMap<&str, usize> = ordered_keys
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_str(), i))
            .collect();
        // sort_by_key 稳定：未列出的固定项排在末尾并保持原相对顺序。
        self.items
            .sort_by_key(|it| positions.get(it.key.as_str()).copied().unwrap_or(usize::MAX));
        let after: Vec<String> = self.items.iter().map(|it| it.key.clone()).collect();
        before != after
    }

    /// 历史脏数据可能存在重复 key：保留首次出现，保证后续按 key 查询与移动语义确定。
    fn dedup_keeping_first(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.items.retain(|it| seen.insert(it.key.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, name: &str) -> PinnedQuickItem {
        PinnedQuickItem {
            key: key.to_string(),
            name: name.to_string(),
            detail: String::new(),
            path: String::new(),
            is_dir: false,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "craftools-quick-pins-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn pinned_item_round_trips_and_keeps_user_order_after_drag_reorder() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("quick_pins.json");
        let mut pins = QuickPins::default();
        assert!(pins.pin(item("file:c:\\a.txt", "a.txt")));
        assert!(pins.pin(item("app:c:\\tools\\b.exe", "b.exe")));
        assert!(pins.pin(item("note:1", "笔记一")));
        assert!(pins.move_item(2, 0));
        assert_eq!(
            pins.items.iter().map(|it| it.key.as_str()).collect::<Vec<_>>(),
            vec!["note:1", "file:c:\\a.txt", "app:c:\\tools\\b.exe"]
        );
        save_quick_pins_to(&path, &pins).unwrap();
        let loaded = load_quick_pins_from(&path);
        assert_eq!(loaded, pins);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_json_with_missing_fields_loads_with_defaults() {
        let dir = temp_dir("legacy");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quick_pins.json");
        std::fs::write(&path, r#"{"items":[{"key":"cmd:Settings"}]}"#).unwrap();
        let pins = load_quick_pins_from(&path);
        assert_eq!(pins.items.len(), 1);
        let it = pins.get("cmd:Settings").unwrap();
        assert_eq!(it.name, "");
        assert_eq!(it.detail, "");
        assert_eq!(it.path, "");
        assert!(!it.is_dir);

        std::fs::write(&path, r#"{}"#).unwrap();
        assert!(load_quick_pins_from(&path).items.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_quick_pins_file_falls_back_to_empty_without_overwriting() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quick_pins.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let pins = load_quick_pins_from(&path);
        assert!(pins.items.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json", "解析失败不能覆盖原文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_quick_pins_file_loads_as_empty_and_save_creates_parent_dirs() {
        let dir = temp_dir("missing").join("nested");
        let path = dir.join("quick_pins.json");
        assert!(load_quick_pins_from(&path).items.is_empty());
        let pins = QuickPins {
            items: vec![item("bm:https://example.com", "example")],
        };
        save_quick_pins_to(&path, &pins).unwrap();
        assert_eq!(load_quick_pins_from(&path), pins);
        assert!(!path.with_extension("json.tmp").exists(), "临时文件应已 rename 为正式文件");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn pin_rejects_empty_and_duplicate_keys_and_stops_at_limit() {
        let mut pins = QuickPins::default();
        assert!(!pins.pin(item("", "empty")), "空 key 不是有效固定项");
        assert!(!pins.pin(item("   ", "blank")), "纯空白 key 不是有效固定项");
        assert!(pins.pin(item("file:c:\\a.txt", "a")));
        assert!(!pins.pin(item("file:c:\\a.txt", "a-again")));
        assert_eq!(pins.items.len(), 1);
        assert_eq!(pins.get("file:c:\\a.txt").unwrap().name, "a");

        for i in 1..MAX_PINNED_ITEMS {
            assert!(pins.pin(item(&format!("k{i}"), "x")));
        }
        assert_eq!(pins.items.len(), MAX_PINNED_ITEMS);
        assert!(!pins.pin(item("overflow", "x")), "达到上限后 pin 应返回 false");
        assert_eq!(pins.items.len(), MAX_PINNED_ITEMS);
    }

    #[test]
    fn pin_dedups_historical_duplicate_keys_keeping_first_occurrence() {
        let mut pins = QuickPins {
            items: vec![
                item("file:c:\\a.txt", "first"),
                item("file:c:\\b.txt", "b"),
                item("file:c:\\a.txt", "second"),
            ],
        };
        assert!(pins.is_pinned("file:c:\\a.txt"));
        assert!(!pins.pin(item("file:c:\\a.txt", "third")));
        assert_eq!(pins.items.len(), 2);
        assert_eq!(pins.items[0].name, "first");
        assert_eq!(pins.items[1].key, "file:c:\\b.txt");
        assert_eq!(pins.get("file:c:\\a.txt").unwrap().name, "first");
    }

    #[test]
    fn unpin_removes_existing_key_and_reports_missing_key() {
        let mut pins = QuickPins {
            items: vec![item("a", "A"), item("b", "B")],
        };
        assert!(!pins.unpin("missing"));
        assert!(pins.unpin("a"));
        assert!(!pins.is_pinned("a"));
        assert_eq!(pins.items.len(), 1);
        assert!(!pins.unpin("a"));
        assert_eq!(pins.items[0].key, "b");
    }

    #[test]
    fn move_item_moves_backward_forward_and_rejects_noop_or_out_of_range() {
        let mut pins = QuickPins {
            items: vec![item("a", "A"), item("b", "B"), item("c", "C"), item("d", "D")],
        };
        let keys = |p: &QuickPins| p.items.iter().map(|it| it.key.clone()).collect::<Vec<_>>();

        assert!(pins.move_item(0, 2), "向后移动：remove 后 insert(2)");
        assert_eq!(keys(&pins), vec!["b", "c", "a", "d"]);
        assert!(pins.move_item(3, 1), "向前移动");
        assert_eq!(keys(&pins), vec!["b", "d", "c", "a"]);
        assert!(!pins.move_item(1, 1), "同位置无变化");
        assert_eq!(keys(&pins), vec!["b", "d", "c", "a"]);
        assert!(!pins.move_item(4, 0), "from 越界");
        assert!(!pins.move_item(0, 5), "to 超过 len");
        assert_eq!(keys(&pins), vec!["b", "d", "c", "a"]);
        assert!(pins.move_item(0, 4), "to == len 表示移到末尾");
        assert_eq!(keys(&pins), vec!["d", "c", "a", "b"]);
        assert!(!pins.move_item(0, 0));
    }

    #[test]
    fn move_key_to_index_finds_key_and_rejects_missing_or_out_of_range_target() {
        let mut pins = QuickPins {
            items: vec![item("a", "A"), item("b", "B"), item("c", "C")],
        };
        let keys = |p: &QuickPins| p.items.iter().map(|it| it.key.clone()).collect::<Vec<_>>();

        assert!(pins.move_key_to_index("c", 0));
        assert_eq!(keys(&pins), vec!["c", "a", "b"]);
        assert!(pins.move_key_to_index("c", 2));
        assert_eq!(keys(&pins), vec!["a", "b", "c"]);
        assert!(!pins.move_key_to_index("missing", 0));
        assert!(!pins.move_key_to_index("a", 3), "target 越界应返回 false");
        assert!(!pins.move_key_to_index("a", 0), "已在目标位置无变化");
        assert_eq!(keys(&pins), vec!["a", "b", "c"]);
    }

    #[test]
    fn sync_order_by_keys_follows_full_row_order_and_keeps_unlisted_pins_at_tail() {
        let mut pins = QuickPins {
            items: vec![
                item("p1", "P1"),
                item("p2", "P2"),
                item("p3", "P3"),
                item("p4", "P4"),
            ],
        };
        let full: Vec<String> = ["u1", "p3", "u2", "p1", "p4"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(pins.sync_order_by_keys(&full));
        let keys: Vec<&str> = pins.items.iter().map(|it| it.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["p3", "p1", "p4", "p2"],
            "列出的固定项按常用行顺序排列，未列出的固定项保持相对顺序留在末尾"
        );
        assert!(!pins.sync_order_by_keys(&full), "顺序未变时返回 false");
    }
}
