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
    /// 置顶笔记固定在搜索框下方标签区，并在同样匹配时优先排在普通笔记之前；
    /// 不会在关键词不匹配的搜索中强行占用结果首项。
    #[serde(default)]
    pub pinned: bool,
    /// 是否显式记录过置顶状态。旧版 notes.json 缺少该字段时，首次加载会把已有笔记
    /// 默认迁移为置顶并写回；之后用户点击解除置顶会以 `false` 持久化，不会再次被自动置顶。
    #[serde(default)]
    pub pin_explicit: bool,
    /// 可选详细描述：补充正文之外的说明，参与搜索匹配并展示在结果/标签提示中。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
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
                if migrate_default_pins(&mut list) {
                    if let Err(e) = save_notes_to(path, &list) {
                        craftools_core::logging::write(
                            "WARN",
                            &format!("notes pin migration save failed: {e}; applied in memory only"),
                        );
                    }
                }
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

/// 旧版笔记统一默认置顶（作为搜索框下方的固定标签），并标记为已显式记录状态。
/// 返回是否有改动，以便调用方写回缓存文件。
pub fn migrate_default_pins(notes: &mut [Note]) -> bool {
    let mut changed = false;
    for note in notes {
        if !note.pin_explicit {
            note.pinned = true;
            note.pin_explicit = true;
            changed = true;
        }
    }
    changed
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
            pin_explicit: true,
            description: String::new(),
        },
    );
    sort_notes(notes);
    Some(next_id)
}

/// 新建笔记：默认置顶（固定为搜索框下方标签），返回新笔记 id。
pub fn add_note(notes: &mut Vec<Note>, text: &str) -> Option<u64> {
    add_note_with_pin(notes, text, true)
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
    note.pin_explicit = true;
    let pinned = note.pinned;
    sort_notes(notes);
    Some(pinned)
}

/// 更新笔记正文与详细描述并返回旧值；正文两端空白会被裁剪且不允许为空，
/// 描述可为空，找不到笔记或正文为空返回 None。
pub fn update_note_content(
    notes: &mut [Note],
    id: u64,
    text: &str,
    description: &str,
) -> Option<(String, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let note = notes.iter_mut().find(|n| n.id == id)?;
    let old = (
        std::mem::replace(&mut note.text, trimmed.to_string()),
        std::mem::replace(&mut note.description, description.trim().to_string()),
    );
    Some(old)
}

/// 判断笔记正文或详细描述是否匹配查询：空格分割多关键字 AND，支持字面量、
/// 拼音（全拼/首字母）与模糊匹配，与启动器文件/应用搜索保持同一语义。
pub fn note_matches(note: &Note, needle: &str) -> bool {
    let n = needle.trim();
    if n.is_empty() {
        return true;
    }
    craftools_index::match_text_query(&[&note.text, &note.description], n).is_some()
}

/// 笔记展示用的补充文案：有详细描述时用描述，否则退回正文单行化。
pub fn note_detail(note: &Note) -> String {
    let desc = note.description.trim();
    if desc.is_empty() {
        note.text.replace('\n', " ")
    } else {
        desc.replace('\n', " ")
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
            pin_explicit: true,
            description: "包含发布步骤说明".into(),
        };
        assert!(note_matches(&note, "release"));
        assert!(note_matches(&note, "会议"));
        assert!(note_matches(&note, "发布步骤"));
        assert!(!note_matches(&note, "不存在"));
        let summary = note_summary(&note, 10);
        assert_eq!(summary.chars().last(), Some('…'));
        assert!(summary.chars().count() <= 11);
        assert_eq!(note_detail(&note), "包含发布步骤说明");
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
        assert_eq!(toggle_note_pin(&mut loaded, b), Some(false));
        assert_eq!(toggle_note_pin(&mut loaded, a), Some(true));
        assert_eq!(loaded.first().map(|n| n.text.as_str()), Some("普通笔记"));
        assert!(!loaded.iter().find(|n| n.id == b).unwrap().pinned);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_notes_default_to_pinned_once_and_unpin_persists_across_reloads() {
        let dir =
            std::env::temp_dir().join(format!("craftools-notes-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.json");
        // 旧版缓存：没有 pinned / pin_explicit 字段，以及曾经显式取消置顶的 pinned:false。
        std::fs::write(
            &path,
            r#"[{"id":1,"text":"旧笔记一","created_at":100},{"id":2,"text":"旧笔记二","created_at":50,"pinned":false}]"#,
        )
        .unwrap();
        let mut loaded = load_notes_from(&path);
        assert_eq!(loaded.len(), 2);
        assert!(
            loaded.iter().all(|n| n.pinned && n.pin_explicit),
            "existing notes should migrate to pinned:true by default: {loaded:?}"
        );
        let persisted = std::fs::read_to_string(&path).unwrap();
        assert!(persisted.contains("\"pin_explicit\": true"), "{persisted}");

        // 点击解除固定后写回，下一次加载仍保持未置顶，不会再次被自动置顶。
        let first_id = loaded[0].id;
        assert_eq!(toggle_note_pin(&mut loaded, first_id), Some(false));
        save_notes_to(&path, &loaded).unwrap();
        let reloaded = load_notes_from(&path);
        let unpinned = reloaded.iter().find(|n| n.id == first_id).unwrap();
        assert!(!unpinned.pinned);
        assert!(reloaded.iter().any(|n| n.pinned), "other note stays pinned");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn descriptions_are_optional_persisted_and_searchable() {
        let dir =
            std::env::temp_dir().join(format!("craftools-notes-desc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.json");
        // 旧缓存不含 description 字段，反序列化后应为空字符串且仍可正常置顶/搜索。
        std::fs::write(
            &path,
            r#"[{"id":7,"text":"部署命令","created_at":100,"pinned":true,"pin_explicit":true}]"#,
        )
        .unwrap();
        let mut loaded = load_notes_from(&path);
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].description.is_empty());
        assert!(!note_matches(&loaded[0], "生产环境"));
        assert_eq!(
            update_note_content(&mut loaded, 7, "部署命令", "  生产环境发布前先备份数据库  "),
            Some(("部署命令".to_string(), String::new()))
        );
        assert_eq!(loaded[0].description, "生产环境发布前先备份数据库");
        assert!(note_matches(&loaded[0], "生产环境"));
        save_notes_to(&path, &loaded).unwrap();
        let persisted = std::fs::read_to_string(&path).unwrap();
        assert!(persisted.contains("生产环境发布前先备份数据库"), "{persisted}");
        let reloaded = load_notes_from(&path);
        assert_eq!(reloaded[0].description, "生产环境发布前先备份数据库");
        assert_eq!(
            update_note_content(&mut reloaded.clone(), 999, "x", "y"),
            None
        );
        assert_eq!(
            update_note_content(&mut reloaded.clone(), 7, "   ", "y"),
            None,
            "正文不允许清空"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn note_content_and_description_can_both_be_edited() {
        let mut notes = Vec::new();
        let id = add_note(&mut notes, "原始内容").unwrap();
        assert!(notes[0].pinned, "new notes are pinned by default");
        let old = update_note_content(&mut notes, id, "  新内容  ", "  详细说明第一行\n第二行  ");
        assert_eq!(old, Some(("原始内容".to_string(), String::new())));
        assert_eq!(notes[0].text, "新内容");
        assert_eq!(notes[0].description, "详细说明第一行\n第二行");
        assert!(note_matches(&notes[0], "新内容"));
        assert!(note_matches(&notes[0], "第二行"));
        assert!(!note_matches(&notes[0], "原始内容"));
    }

    #[test]
    fn note_matching_accepts_pinyin_multi_keyword_and_single_character_typos() {
        let note = Note {
            id: 1,
            text: "年度报告：发布清单".into(),
            created_at: 0,
            pinned: false,
            pin_explicit: true,
            description: "Release report checklist".into(),
        };
        assert!(note_matches(&note, "ndbg"));
        assert!(note_matches(&note, "niandubaogao"));
        assert!(note_matches(&note, "报告 release"));
        assert!(note_matches(&note, "release 报告"));
        assert!(!note_matches(&note, "报告 missing"));
        assert!(note_matches(&note, "reprot"), "single-character typo");
    }
}
