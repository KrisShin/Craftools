//! 首页「常用 / 最近」两行快捷格子的用户拖拽顺序持久化。
//!
//! 独立文件 `%LOCALAPPDATA%\Craftools\quick_order.json`，临时文件 + rename 原子写入；
//! 解析失败只记 WARN 并回退空顺序，不覆盖原文件（与 quick_pins.rs / usage.rs 约定一致）。
//! 独立于 `config.json` 与 `quick_pins.json`：固定项集合与两行各自的显示顺序是不同概念，
//! 分开存储可让旧版本数据文件保持原格式，也能在顺序文件损坏时无损回退到默认排序。
//! 保存的是拖拽时刻该行全部有效条目的完整 key 序列（按用户顺序重排后），
//! 这样之后新产生的使用记录/新固定项能按「新条目」规则插入，而不会把旧条目误当成新条目。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuickOrder {
    /// 「常用」行的用户自定义顺序；空表示按默认规则（固定项在前 + 命中次数）排序。
    #[serde(default)]
    pub frequent: Vec<String>,
    /// 「最近」行的用户自定义顺序；空表示按最近使用时间排序。
    #[serde(default)]
    pub recent: Vec<String>,
}

pub fn quick_order_path() -> PathBuf {
    craftools_core::paths::data_dir().join("quick_order.json")
}

pub fn load_quick_order() -> QuickOrder {
    load_quick_order_from(&quick_order_path())
}

pub fn load_quick_order_from(path: &Path) -> QuickOrder {
    match std::fs::read_to_string(path) {
        Ok(s) => match serde_json::from_str::<QuickOrder>(&s) {
            Ok(order) => order,
            Err(e) => {
                craftools_core::logging::write(
                    "WARN",
                    &format!("quick_order parse failed: {e}; using default quick row order"),
                );
                QuickOrder::default()
            }
        },
        Err(_) => QuickOrder::default(),
    }
}

pub fn save_quick_order(order: &QuickOrder) -> anyhow::Result<()> {
    save_quick_order_to(&quick_order_path(), order)
}

pub fn save_quick_order_to(path: &Path, order: &QuickOrder) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(order)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 在 key 序列中把 `key` 移到最终下标 `to`（先移除再插入，与 `QuickPins::move_item` 同语义）。
/// key 不存在、`to` 超过当前长度或位置无变化返回 false 且不修改。
pub fn move_key_to_index(keys: &mut Vec<String>, key: &str, to: usize) -> bool {
    let Some(from) = keys.iter().position(|k| k == key) else {
        return false;
    };
    if from == to || to >= keys.len() {
        return false;
    }
    let item = keys.remove(from);
    keys.insert(to.min(keys.len()), item);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "craftools-quick-order-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn quick_order_round_trips_both_rows_through_disk() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("quick_order.json");
        let order = QuickOrder {
            frequent: vec!["cmd:Settings".into(), "file:c:\\a.txt".into()],
            recent: vec!["file:c:\\b.txt".into(), "cmd:Settings".into()],
        };
        save_quick_order_to(&path, &order).unwrap();
        assert_eq!(load_quick_order_from(&path), order);
        assert!(!path.with_extension("json.tmp").exists(), "临时文件应已 rename");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_or_empty_json_loads_with_missing_row_as_empty() {
        let dir = temp_dir("legacy");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quick_order.json");
        std::fs::write(&path, r#"{"recent":["cmd:Theme"]}"#).unwrap();
        let order = load_quick_order_from(&path);
        assert!(order.frequent.is_empty());
        assert_eq!(order.recent, vec!["cmd:Theme".to_string()]);
        std::fs::write(&path, r#"{}"#).unwrap();
        assert_eq!(load_quick_order_from(&path), QuickOrder::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_quick_order_file_falls_back_to_empty_without_overwriting() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("quick_order.json");
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(load_quick_order_from(&path), QuickOrder::default());
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json", "解析失败不能覆盖原文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_quick_order_file_loads_empty_and_save_creates_parent_dirs() {
        let dir = temp_dir("missing").join("nested");
        let path = dir.join("quick_order.json");
        assert_eq!(load_quick_order_from(&path), QuickOrder::default());
        let order = QuickOrder {
            frequent: vec!["k".into()],
            recent: Vec::new(),
        };
        save_quick_order_to(&path, &order).unwrap();
        assert_eq!(load_quick_order_from(&path), order);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn move_key_to_index_moves_in_both_directions_and_rejects_noop_or_out_of_range() {
        let mut keys: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        assert!(move_key_to_index(&mut keys, "c", 0));
        assert_eq!(keys, vec!["c", "a", "b", "d"]);
        assert!(move_key_to_index(&mut keys, "c", 3));
        assert_eq!(keys, vec!["a", "b", "d", "c"]);
        assert!(!move_key_to_index(&mut keys, "c", 3), "同位置无变化");
        assert!(!move_key_to_index(&mut keys, "a", 4), "to 越界");
        assert!(!move_key_to_index(&mut keys, "missing", 0), "key 不存在");
        assert_eq!(keys, vec!["a", "b", "d", "c"]);
    }
}
