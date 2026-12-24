//! 快捷笔记：以 JSON 缓存保存在应用数据目录（`%LOCALAPPDATA%\Craftools\notes.json`）。
//!
//! 笔记独立于 config.json，避免每次记一条笔记都重写完整配置；写入使用临时文件
//! + rename，解析失败时仅记录 WARN 并回退为空列表，不覆盖原文件。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Note {
    pub id: u64,
    pub text: String,
    pub created_at: u64,
    /// 置顶笔记在搜索结果中始终排在顶部展示（即使关键词不匹配）。
    #[serde(default)]
    pub pinned: bool,
}

pub fn notes_path() -> PathBuf {
    craftools_core::paths::data_dir().join("notes.json")
}

pub fn load_notes() -> Vec<Note> {
    load_notes_from(&notes_path())
}

pub fn load_notes_from(path: &Path) -> Vec<Note> {
    match std::fs::read_to_string(path) {
        Ok(s) => match serde_json::from_str::<Vec<Note>>(&s) {
            Ok(mut list) => {
                sort_notes(&mut list);
                list
            }
            Err(e) => {
                craftools_core::logging::write("WARN", &format!("notes parse failed: {e}; using empty list"));
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

pub fn save_notes(notes: &[Note]) -> anyhow::Result<()> {
    save_notes_to(&notes_path(), notes)
}

pub fn save_notes_to(path: &Path, notes: &[Note]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(notes)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 置顶笔记在前，其余按最新创建时间倒序，便于 `note:` 列表与设置页展示。
pub fn sort_notes(notes: &mut [Note]) {
    notes.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then(b.created_at.cmp(&a.created_at))
            .then(b.id.cmp(&a.id))
    });
}

/// 新建一条笔记（可置顶）并返回 id；空白内容不创建。
pub fn add_note_with_pin(notes: &mut Vec<Note>, text: &str, pinned: bool) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let now = craftools_core::paths::now_unix();
    let next_id = notes.iter().map(|n| n.id).max().unwrap_or(0).saturating_add(1);
    notes.insert(
        0,
        Note {
            id: next_id,
            text: trimmed.to_string(),
            created_at: now,
            pinned,
        },
    );
    sort_notes(notes);
    Some(next_id)
}

pub fn delete_note(notes: &mut Vec<Note>, id: u64) -> bool {
    let before = notes.len();
    notes.retain(|n| n.id != id);
    notes.len() != before
}

/// 切换笔记置顶状态并返回切换后的状态。
pub fn toggle_note_pin(notes: &mut [Note], id: u64) -> Option<bool> {
    let note = notes.iter_mut().find(|n| n.id == id)?;
    note.pinned = !note.pinned;
    let pinned = note.pinned;
    sort_notes(notes);
    Some(pinned)
}

/// 判断笔记正文是否包含关键字（ASCII 忽略大小写，中文按子串匹配）。
pub fn note_matches(note: &Note, needle: &str) -> bool {
    let n = needle.trim();
    if n.is_empty() {
        return true;
    }
    if n.is_ascii() {
        note.text.to_ascii_lowercase().contains(&n.to_ascii_lowercase())
    } else {
        note.text.to_lowercase().contains(&n.to_lowercase())
    }
}

/// 单行摘要：取首行并限制长度，供结果列表展示。
pub fn note_summary(note: &Note, max_chars: usize) -> String {
    let line = note.text.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(max_chars).collect();
    if line.chars().count() > max_chars || note.text.lines().count() > 1 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_round_trip_in_app_data_cache_file() {
        let dir = std::env::temp_dir().join(format!("craftools-notes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("notes.json");
        let mut notes = Vec::new();
        let id1 = add_note_with_pin(&mut notes, "  买牛奶  ", false).unwrap();
        let id2 = add_note_with_pin(&mut notes, "下午三点开会", false).unwrap();
        assert_ne!(id1, id2);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].text, "下午三点开会");
        save_notes_to(&path, &notes).unwrap();
        let loaded = load_notes_from(&path);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].text, "下午三点开会");
        assert!(loaded.iter().any(|n| n.id == id1 && n.text == "买牛奶"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn blank_notes_are_rejected_and_delete_removes_by_id() {
        let mut notes = Vec::new();
        assert_eq!(add_note_with_pin(&mut notes, "   ", false), None);
        let id = add_note_with_pin(&mut notes, "记住密码", false).unwrap();
        assert!(delete_note(&mut notes, id));
        assert!(notes.is_empty());
        assert!(!delete_note(&mut notes, id));
    }

    #[test]
    fn note_matching_and_summary_are_case_insensitive_and_bounded() {
        let note = Note {
            id: 1,
            text: "会议纪要：Release Checklist\n第二行内容".into(),
            created_at: 0,
            pinned: false,
        };
        assert!(note_matches(&note, "release"));
        assert!(note_matches(&note, "会议"));
        assert!(!note_matches(&note, "不存在"));
        let summary = note_summary(&note, 10);
        assert_eq!(summary.chars().last(), Some('…'));
        assert!(summary.chars().count() <= 11);
    }

    #[test]
    fn pinned_notes_sort_first_and_toggle_persists_through_json() {
        let dir = std::env::temp_dir().join(format!("craftools-notes-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("notes.json");
        let mut notes = Vec::new();
        let a = add_note_with_pin(&mut notes, "普通笔记", false).unwrap();
        let b = add_note_with_pin(&mut notes, "置顶笔记", true).unwrap();
        assert_eq!(notes.first().map(|n| n.id), Some(b));
        assert!(notes.iter().find(|n| n.id == b).unwrap().pinned);
        save_notes_to(&path, &notes).unwrap();
        let mut loaded = load_notes_from(&path);
        assert_eq!(loaded.first().map(|n| n.text.as_str()), Some("置顶笔记"));
        // 旧版 notes.json 缺少 pinned 字段时按未置顶读取。
        let legacy = r#"[{"id":7,"text":"旧笔记","created_at":1}]"#;
        let parsed: Vec<Note> = serde_json::from_str(legacy).unwrap();
        assert!(!parsed[0].pinned);
        assert_eq!(toggle_note_pin(&mut loaded, b), Some(false));
        assert_eq!(toggle_note_pin(&mut loaded, a), Some(true));
        assert_eq!(loaded.first().map(|n| n.text.as_str()), Some("普通笔记"));
        assert!(!loaded.iter().find(|n| n.id == b).unwrap().pinned);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
