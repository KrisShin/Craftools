//! 启动器数据模型与查询：文件、应用、内置命令、书签与全文内容检索。

use std::path::{Path, PathBuf};
use std::time::Instant;

use eframe::egui;
use craftools_core::Bookmark;
use crate::notes::{self, Note};
use craftools_icons::Icon;
use craftools_index::{SearchEngine, SearchResult};

use crate::theme::{self, Palette};
use crate::util;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    File,
    App,
    Command,
    Bookmark,
    Calculator,
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteAction {
    /// 复制已有笔记内容到剪贴板。
    Copy(u64),
    /// 把查询中 `note:` 后的文本保存为新笔记。
    Create(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandId {
    Screenshot,
    Pin,
    Record,
    Awake,
    Settings,
    Theme,
    Rebuild,
    Update,
    Quit,
}

#[derive(Clone, Debug)]
pub struct LauncherItem {
    pub kind: ItemKind,
    pub name: String,
    pub detail: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u32,
    pub icon: Icon,
    pub tint: egui::Color32,
    pub command: Option<CommandId>,
    pub previewable: bool,
    /// 可用系统 Shell 图标渲染的路径（文件按扩展名取默认应用图标，应用取快捷方式/自身图标）。
    pub shell_icon_path: Option<PathBuf>,
    pub shell_is_dir: bool,
    pub shell_is_app: bool,
    /// 快捷笔记动作（复制已有笔记 / 新建笔记）。
    pub note_action: Option<NoteAction>,
    /// 置顶笔记：在搜索结果中始终排在顶部。
    pub pinned: bool,
    /// Enter 直接复制的文本（计算结果、笔记正文）。
    pub clipboard_text: Option<String>,
}

impl LauncherItem {
    pub fn from_result(r: &SearchResult, p: &Palette) -> Self {
        let (icon, tint) = theme::file_icon(&r.path, r.is_dir, p);
        Self {
            kind: ItemKind::File,
            name: r.name.clone(),
            detail: util::parent_display(&r.path),
            path: r.path.clone(),
            is_dir: r.is_dir,
            size: r.size,
            modified: r.modified,
            icon,
            tint,
            command: None,
            previewable: !r.is_dir,
            shell_icon_path: Some(r.path.clone()),
            shell_is_dir: r.is_dir,
            shell_is_app: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        }
    }

    pub fn size_label(&self) -> String {
        match self.kind {
            ItemKind::File if self.is_dir => "<DIR>".to_string(),
            ItemKind::File => util::format_size(self.size),
            _ => String::new(),
        }
    }

    pub fn time_label(&self) -> String {
        if matches!(self.kind, ItemKind::File | ItemKind::Note) {
            util::format_unix_time(self.modified)
        } else {
            String::new()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    All,
    Files,
    Apps,
    Commands,
    Bookmarks,
    Notes,
}

impl Category {
    pub const ALL: &'static [Category] = &[
        Category::All,
        Category::Files,
        Category::Apps,
        Category::Commands,
        Category::Bookmarks,
        Category::Notes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::All => "全部",
            Category::Files => "文件",
            Category::Apps => "应用",
            Category::Commands => "命令",
            Category::Bookmarks => "书签",
            Category::Notes => "笔记",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Category::All => Icon::Sparkles,
            Category::Files => Icon::File,
            Category::Apps => Icon::App,
            Category::Commands => Icon::Command,
            Category::Bookmarks => Icon::Bookmark,
            Category::Notes => Icon::Doc,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CommandSpec {
    pub id: CommandId,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub keywords: &'static str,
    pub icon: Icon,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        id: CommandId::Screenshot,
        title: "区域截图",
        subtitle: "框选、标注、复制 / 保存 / 贴图",
        keywords: "screenshot capture jietu f1 截图 截屏 标注",
        icon: Icon::Camera,
    },
    CommandSpec {
        id: CommandId::Pin,
        title: "剪贴板贴图",
        subtitle: "将剪贴板图片置顶贴到桌面",
        keywords: "pin clipboard tietu f3 贴图 置顶",
        icon: Icon::Pin,
    },
    CommandSpec {
        id: CommandId::Record,
        title: "开始 / 停止录屏",
        subtitle: "导出 MP4（H.264）",
        keywords: "record video luping f9 录屏 录制 视频",
        icon: Icon::Video,
    },
    CommandSpec {
        id: CommandId::Awake,
        title: "保持唤醒开关",
        subtitle: "临时阻止系统睡眠 / 熄屏",
        keywords: "awake sleep baochi huaxing 保持唤醒 防睡眠 不休眠",
        icon: Icon::Coffee,
    },
    CommandSpec {
        id: CommandId::Settings,
        title: "打开设置",
        subtitle: "索引规则、截图录屏、组件包、主题",
        keywords: "settings config shezhi 设置 配置 主题",
        icon: Icon::Settings,
    },
    CommandSpec {
        id: CommandId::Theme,
        title: "切换深色 / 浅色主题",
        subtitle: "立即生效并保存",
        keywords: "theme dark light zhuti 主题 深色 浅色 暗色",
        icon: Icon::Sun,
    },
    CommandSpec {
        id: CommandId::Rebuild,
        title: "重建搜索索引",
        subtitle: "清空快照缓存并后台全量重建",
        keywords: "rebuild index chongjian suoyin 重建索引 刷新",
        icon: Icon::Refresh,
    },
    CommandSpec {
        id: CommandId::Update,
        title: "检查更新",
        subtitle: "检查 GitHub Release 最新版本",
        keywords: "update jiancha gengxin 更新 升级",
        icon: Icon::Download,
    },
    CommandSpec {
        id: CommandId::Quit,
        title: "退出 Craftools",
        subtitle: "停止索引与托盘常驻",
        keywords: "quit exit tuichu 退出 关闭程序",
        icon: Icon::Close,
    },
];

/// 开始菜单应用条目（.lnk / .url）。
#[derive(Clone, Debug)]
pub struct AppEntry {
    pub name: String,
    pub path: PathBuf,
    pub group: String,
}

/// 扫描开始菜单快捷方式与 Windows Store 应用执行别名作为应用搜索源。
///
/// 仅扫描开始菜单会漏掉 Microsoft Store 打包应用（如 Claude Desktop）：它们不创建
/// `.lnk`，而是在 `%LOCALAPPDATA%\Microsoft\WindowsApps` 下以 exe 执行别名暴露。
/// 这些别名通过 `ShellExecuteW` 可直接启动对应打包应用，因此作为 `App` 条目收录。
pub fn load_app_entries() -> Vec<AppEntry> {
    let mut dirs = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("Microsoft/Windows/Start Menu/Programs"));
    }
    if let Ok(programdata) = std::env::var("PROGRAMDATA") {
        dirs.push(PathBuf::from(programdata).join("Microsoft/Windows/Start Menu/Programs"));
    }
    let mut out = Vec::new();
    for root in dirs {
        collect_apps(&root, None, &mut out, 0);
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let alias_dir = PathBuf::from(local).join("Microsoft/WindowsApps");
        collect_app_execution_aliases(&alias_dir, &mut out);
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    out
}

/// 收集 WindowsApps 目录下的执行别名（`.exe` 符号链接/占位文件），
/// 把 `claude-desktop-msstore.exe` 之类的别名转换为可搜索的显示名。
fn collect_app_execution_aliases(dir: &Path, out: &mut Vec<AppEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false)
        {
            continue;
        }
        // 目录（部分包会建子目录）不是执行别名，跳过以免重复收录。
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = friendly_alias_name(&stem);
        if name.is_empty() {
            continue;
        }
        out.push(AppEntry {
            name,
            path,
            group: "Windows 应用".to_string(),
        });
    }
}

/// `claude-desktop-msstore` → `Claude Desktop`；去掉 `-msstore` 后缀并把分隔符转空格。
pub fn friendly_alias_name(stem: &str) -> String {
    let base = stem.strip_suffix("-msstore").unwrap_or(stem);
    let mut words = Vec::new();
    for part in base.split(['-', '_', '.']) {
        if part.is_empty() {
            continue;
        }
        let mut chars = part.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        let mut word = String::new();
        word.extend(first.to_uppercase());
        word.push_str(chars.as_str());
        words.push(word);
    }
    words.join(" ")
}

fn collect_apps(dir: &Path, group: Option<&str>, out: &mut Vec<AppEntry>, depth: usize) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            collect_apps(&path, Some(&name), out, depth + 1);
        } else if ft.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "lnk" || ext == "url" {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !name.is_empty() {
                    out.push(AppEntry {
                        name,
                        path,
                        group: group.unwrap_or("开始菜单").to_string(),
                    });
                }
            }
        }
    }
}

const TEXT_EXT_QUERY: &str = "ext:txt|md|rs|py|js|ts|tsx|jsx|json|toml|yaml|yml|html|css|cpp|c|h|hpp|cs|java|go|sh|ps1|bat|sql|csv|log|ini|cfg";

fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if needle.is_ascii() {
        let lower = haystack.to_ascii_lowercase();
        lower.contains(&needle.to_ascii_lowercase())
    } else {
        haystack.to_lowercase().contains(&needle.to_lowercase())
    }
}

/// 大小写不敏感查找，返回原串中的字节偏移（保证是 UTF-8 字符边界）。
/// 大小写折叠可能改变字节长度（如 `İ`），因此不能直接把小写串的偏移用于切原串。
fn find_case_insensitive(text: &str, needle: &str) -> Option<usize> {
    let lower_needle = needle.to_lowercase();
    if lower_needle.is_empty() {
        return Some(0);
    }
    let mut lower = String::with_capacity(text.len());
    let mut map: Vec<(usize, usize)> = Vec::new(); // (小写串字节偏移, 原串字符字节偏移)
    for (orig_off, ch) in text.char_indices() {
        map.push((lower.len(), orig_off));
        lower.extend(ch.to_lowercase());
    }
    map.push((lower.len(), text.len()));
    let pos = lower.find(&lower_needle)?;
    let idx = map.partition_point(|&(lo, _)| lo <= pos);
    if idx == 0 {
        return None;
    }
    Some(map[idx - 1].1)
}

/// 全文内容检索：对索引中的文本候选文件做有界并行扫描。
fn content_search(
    engine: &SearchEngine,
    needle: &str,
    p: &Palette,
    limit: usize,
) -> Vec<LauncherItem> {
    use rayon::prelude::*;
    if needle.trim().is_empty() {
        return Vec::new();
    }
    let started = Instant::now();
    let candidates = engine.search(TEXT_EXT_QUERY, 1200);
    let mut items: Vec<LauncherItem> = candidates
        .into_par_iter()
        .filter_map(|r| {
            if started.elapsed().as_millis() > 1800 {
                return None;
            }
            if r.size == 0 || r.size > 2 * 1024 * 1024 {
                return None;
            }
            let Ok(bytes) = std::fs::read(&r.path) else {
                return None;
            };
            let text = String::from_utf8_lossy(&bytes);
            let pos = find_case_insensitive(&text, needle).or_else(|| text.find(needle))?;
            let line_no = text[..pos].bytes().filter(|&b| b == b'\n').count() + 1;
            let line = text[..pos]
                .rfind('\n')
                .map(|i| &text[i + 1..])
                .unwrap_or(&text);
            let line = line.split('\n').next().unwrap_or("").trim();
            let snippet: String = line.chars().take(100).collect();
            let mut item = LauncherItem::from_result(&r, p);
            item.detail = format!("第 {line_no} 行：{snippet}");
            item.icon = Icon::Text;
            item.tint = p.accent;
            Some(item)
        })
        .collect();
    items.truncate(limit);
    items
}

/// 综合查询入口：支持 `app:` / `cmd:` / `bm:` / `note:` / `content:` 前缀、快捷计算与分类过滤。
#[allow(clippy::too_many_arguments)]
pub fn query_items(
    query: &str,
    category: Category,
    engine: Option<&SearchEngine>,
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
    p: &Palette,
    limit: usize,
) -> Vec<LauncherItem> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let lower = q.to_ascii_lowercase();
    let mut items: Vec<LauncherItem> = Vec::new();

    if let Some(rest) = lower.strip_prefix("content:") {
        if let Some(engine) = engine {
            return content_search(engine, rest.trim(), p, limit);
        }
        return Vec::new();
    }
    let prefix_mode = if lower.starts_with("app:") {
        Some("app:")
    } else if lower.starts_with("cmd:") {
        Some("cmd:")
    } else if lower.starts_with("bm:") {
        Some("bm:")
    } else if lower.starts_with("note:") {
        Some("note:")
    } else {
        None
    };
    let needle = prefix_mode.map(|s| q[s.len()..].trim()).unwrap_or(q);
    let needle_lower = needle.to_ascii_lowercase();

    // 快捷计算：表达式命中时在「全部 / 命令」中最先显示结果，Enter 复制。
    if prefix_mode.is_none()
        && matches!(category, Category::All | Category::Commands)
    {
        if let Some(result) = crate::calc::evaluate(q) {
        items.push(LauncherItem {
            kind: ItemKind::Calculator,
            name: result.clone(),
            detail: format!("{q} = {result} · Enter 复制结果"),
            path: PathBuf::new(),
            is_dir: false,
            size: 0,
            modified: 0,
            icon: Icon::Command,
            tint: p.accent,
            command: None,
            previewable: false,
            shell_icon_path: None,
            shell_is_dir: false,
            shell_is_app: false,
            note_action: None,
            pinned: false,
            clipboard_text: Some(result),
        });
        }
    }

    if prefix_mode == Some("cmd:")
        || (prefix_mode.is_none() && matches!(category, Category::All | Category::Commands))
    {
        for spec in COMMANDS {
            if needle.is_empty()
                || contains_case_insensitive(spec.title, needle)
                || contains_case_insensitive(spec.keywords, needle)
            {
                items.push(LauncherItem {
                    kind: ItemKind::Command,
                    name: spec.title.to_string(),
                    detail: spec.subtitle.to_string(),
                    path: PathBuf::new(),
                    is_dir: false,
                    size: 0,
                    modified: 0,
                    icon: spec.icon,
                    tint: p.accent,
                    command: Some(spec.id),
                    previewable: false,
                    shell_icon_path: None,
                    shell_is_dir: false,
                    shell_is_app: false,
                    note_action: None,
                    pinned: false,
                    clipboard_text: None,
                });
                if items.len() >= 8 {
                    break;
                }
            }
        }
    }

    if prefix_mode == Some("app:")
        || (prefix_mode.is_none() && matches!(category, Category::All | Category::Apps))
    {
        for app in apps {
            if needle.is_empty() || contains_case_insensitive(&app.name, needle) {
                items.push(LauncherItem {
                    kind: ItemKind::App,
                    name: app.name.clone(),
                    detail: format!("应用 · {}", app.group),
                    path: app.path.clone(),
                    is_dir: false,
                    size: 0,
                    modified: 0,
                    icon: Icon::App,
                    tint: p.icon_app,
                    command: None,
                    previewable: false,
                    shell_icon_path: Some(app.path.clone()),
                    shell_is_dir: false,
                    shell_is_app: true,
                    note_action: None,
                    pinned: false,
                    clipboard_text: None,
                });
                if items.len() >= limit / 2 {
                    break;
                }
            }
        }
    }

    if prefix_mode == Some("bm:")
        || (prefix_mode.is_none() && matches!(category, Category::All | Category::Bookmarks))
    {
        for bm in bookmarks {
            if needle.is_empty()
                || contains_case_insensitive(&bm.name, needle)
                || contains_case_insensitive(&bm.url, needle)
            {
                items.push(LauncherItem {
                    kind: ItemKind::Bookmark,
                    name: bm.name.clone(),
                    detail: bm.url.clone(),
                    path: PathBuf::from(&bm.url),
                    is_dir: false,
                    size: 0,
                    modified: 0,
                    icon: Icon::Bookmark,
                    tint: p.warning,
                    command: None,
                    previewable: false,
                    shell_icon_path: None,
                    shell_is_dir: false,
                    shell_is_app: false,
                    note_action: None,
                    pinned: false,
                    clipboard_text: None,
                });
            }
        }
    }

    // 快捷笔记：`note:` 前缀搜索/新建；普通搜索与「全部 / 笔记」分类匹配正文，
    // 置顶笔记不要求命中关键词，始终排在最顶部。
    if prefix_mode == Some("note:")
        || (prefix_mode.is_none() && matches!(category, Category::All | Category::Notes))
    {
        for note in notes {
            let matched = prefix_mode == Some("note:") && needle.is_empty()
                || notes::note_matches(note, needle);
            let visible = note.pinned || matched && (prefix_mode == Some("note:") || !needle.is_empty());
            if visible {
                let tag = if note.pinned { "置顶笔记" } else { "快捷笔记" };
                items.push(LauncherItem {
                    kind: ItemKind::Note,
                    name: notes::note_summary(note, 42),
                    detail: format!("{tag} · {} · Enter 复制", note.text.replace('\n', " ")),
                    path: PathBuf::new(),
                    is_dir: false,
                    size: 0,
                    modified: note.created_at as u32,
                    icon: if note.pinned { Icon::Pin } else { Icon::Doc },
                    tint: if note.pinned { p.accent } else { p.warning },
                    command: None,
                    previewable: false,
                    shell_icon_path: None,
                    shell_is_dir: false,
                    shell_is_app: false,
                    note_action: Some(NoteAction::Copy(note.id)),
                    pinned: note.pinned,
                    clipboard_text: Some(note.text.clone()),
                });
            }
        }
        if prefix_mode == Some("note:") && !needle.is_empty() {
            items.push(LauncherItem {
                kind: ItemKind::Note,
                name: format!("保存为新笔记：{needle}"),
                detail: "写入应用数据 notes.json · Enter 保存".to_string(),
                path: PathBuf::new(),
                is_dir: false,
                size: 0,
                modified: 0,
                icon: Icon::Plus,
                tint: p.warning,
                command: None,
                previewable: false,
                shell_icon_path: None,
                shell_is_dir: false,
                shell_is_app: false,
                note_action: Some(NoteAction::Create(needle.to_string())),
                pinned: false,
                clipboard_text: None,
            });
        }
    }

    if prefix_mode.is_none() && (category == Category::All || category == Category::Files) {
        if let Some(engine) = engine {
            let file_limit = limit.saturating_sub(items.len()).max(40);
            for r in engine.search(q, file_limit) {
                items.push(LauncherItem::from_result(&r, p));
            }
        }
    }

    if prefix_mode.is_none() {
        items.retain(|it| match category {
            Category::All => true,
            Category::Files => it.kind == ItemKind::File,
            Category::Apps => it.kind == ItemKind::App,
            Category::Commands => matches!(it.kind, ItemKind::Command | ItemKind::Calculator),
            Category::Bookmarks => it.kind == ItemKind::Bookmark,
            Category::Notes => it.kind == ItemKind::Note,
        });
    }

    // 先按动作类型分组（应用/命令优先），组内再按精确/前缀/包含匹配程度与具体类型排序。
    items.sort_by_key(|it| {
        let name = it.name.to_ascii_lowercase();
        let rank = if name == needle_lower {
            0
        } else if name.starts_with(&needle_lower) {
            1
        } else if contains_case_insensitive(&name, &needle_lower) {
            2
        } else {
            3
        };
        let kind_order = match it.kind {
            ItemKind::Command => 0,
            ItemKind::App => 1,
            ItemKind::Bookmark => 2,
            ItemKind::Note => 3,
            ItemKind::Calculator => 0,
            ItemKind::File => 4,
        };
        // 应用与内置命令作为可直接执行的动作排在最前（保持“全部”分类下也能立即看到应用），
        // 其后是书签与文件；组内再按精确/前缀/包含匹配程度排序。
        // 之前把所有类型混在一起按匹配度排，同名的文件/文件夹会把应用结果挤出首屏，
        // 表现为“应用在全部里搜不到”。
        let kind_group = match it.kind {
            ItemKind::Calculator => -1,
            ItemKind::Command | ItemKind::App => 0,
            ItemKind::Bookmark | ItemKind::Note => 1,
            ItemKind::File => {
                if rank == 0 {
                    1
                } else {
                    2
                }
            }
        };
        let pin_group = if it.pinned { 0 } else { 1 };
        (pin_group, kind_group, rank, kind_order)
    });
    items.truncate(limit);
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_app_alias_names_become_searchable_display_names() {
        assert_eq!(friendly_alias_name("claude-desktop-msstore"), "Claude Desktop");
        assert_eq!(friendly_alias_name("winget"), "Winget");
        assert_eq!(friendly_alias_name("Windows-Terminal"), "Windows Terminal");
        assert_eq!(friendly_alias_name(""), "");
    }

    #[test]
    fn windowsapps_alias_scan_finds_claude_and_ignores_non_exe() {
        let dir = std::env::temp_dir().join(format!(
            "craftools-launcher-alias-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("claude-desktop-msstore.exe"), b"").unwrap();
        std::fs::write(dir.join("readme.txt"), b"").unwrap();
        std::fs::create_dir_all(dir.join("some-pack.exe")).unwrap();
        let mut out = Vec::new();
        collect_app_execution_aliases(&dir, &mut out);
        assert_eq!(out.len(), 1, "out={out:?}");
        assert_eq!(out[0].name, "Claude Desktop");
        assert_eq!(out[0].group, "Windows 应用");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_matches_claude_in_both_all_and_apps_categories() {
        let apps = vec![AppEntry {
            name: "Claude Desktop".into(),
            path: PathBuf::from("C:/fake/Claude.exe"),
            group: "Windows 应用".into(),
        }];
        let p = Palette::dark();
        let all = query_items("claude", Category::All, None, &apps, &[], &[], &p, 50);
        assert!(all.iter().any(|it| it.name == "Claude Desktop" && it.kind == ItemKind::App));
        let only_apps = query_items("claude", Category::Apps, None, &apps, &[], &[], &p, 50);
        assert_eq!(only_apps.len(), 1);
        assert_eq!(only_apps[0].name, "Claude Desktop");
    }

    #[test]
    fn case_insensitive_find_keeps_utf8_boundaries() {
        // 'İ' 小写展开为 2 个字符、3 字节，直接切小写串偏移会 panic。
        let s = "İstanbul ABC\nhello world";
        let pos = find_case_insensitive(s, "abc").unwrap();
        assert_eq!(&s[pos..pos + 3], "ABC");
        assert!(s.is_char_boundary(pos));
        let pos = find_case_insensitive(s, "HELLO").unwrap();
        assert_eq!(&s[pos..pos + 5], "hello");
        assert_eq!(find_case_insensitive(s, "missing"), None);
        assert_eq!(find_case_insensitive(s, ""), Some(0));
    }
    #[test]
    fn calculator_result_is_first_and_enter_copies_formatted_value() {
        let p = Palette::dark();
        let items = query_items("1+2*3", Category::All, None, &[], &[], &[], &p, 50);
        assert!(!items.is_empty());
        assert_eq!(items[0].kind, ItemKind::Calculator);
        assert_eq!(items[0].name, "7");
        assert_eq!(items[0].clipboard_text.as_deref(), Some("7"));
        assert!(query_items("1+2*3", Category::Files, None, &[], &[], &[], &p, 50).is_empty());
        assert!(query_items("claude", Category::All, None, &[], &[], &[], &p, 50).is_empty());
    }

    #[test]
    fn quick_notes_are_searchable_and_filtered_by_notes_category() {
        let p = Palette::dark();
        let notes = vec![
            Note { id: 2, text: "下午三点开会".into(), created_at: 200, pinned: false },
            Note { id: 1, text: "Release checklist".into(), created_at: 100, pinned: false },
        ];
        let all = query_items("开会", Category::All, None, &[], &[], &notes, &p, 50);
        assert!(all.iter().any(|i| i.kind == ItemKind::Note && i.name.contains("下午三点开会")));
        assert!(all[0].clipboard_text.as_deref().is_some_and(|t| t.contains("下午三点开会")));
        let only_notes = query_items("release", Category::Notes, None, &[], &[], &notes, &p, 50);
        assert_eq!(only_notes.len(), 1);
        assert_eq!(only_notes[0].kind, ItemKind::Note);
        assert!(query_items("release", Category::Apps, None, &[], &[], &notes, &p, 50).is_empty());
    }

    #[test]
    fn note_prefix_lists_notes_and_offers_save_action() {
        let p = Palette::dark();
        let notes = vec![Note {
            id: 1,
            text: "买牛奶".into(),
            created_at: 100,
            pinned: false,
        }];
        let list = query_items("note:", Category::All, None, &[], &[], &notes, &p, 50);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].note_action, Some(NoteAction::Copy(1)));
        let create = query_items("note: 明天体检", Category::All, None, &[], &[], &notes, &p, 50);
        assert!(create.iter().any(|i| i.note_action == Some(NoteAction::Create("明天体检".into()))));
        let filtered = query_items("note: 牛奶", Category::All, None, &[], &[], &notes, &p, 50);
        assert!(filtered.iter().any(|i| i.note_action == Some(NoteAction::Copy(1))));
        assert!(filtered.iter().any(|i| matches!(i.note_action, Some(NoteAction::Create(_)))));
    }

    #[test]
    fn pinned_note_stays_at_top_of_results_even_when_keyword_does_not_match() {
        let p = Palette::dark();
        let notes = vec![
            Note { id: 2, text: "普通会议记录".into(), created_at: 200, pinned: false },
            Note { id: 1, text: "置顶口令".into(), created_at: 100, pinned: true },
        ];
        let all = query_items("会议", Category::All, None, &[], &[], &notes, &p, 50);
        assert_eq!(all.first().map(|i| i.kind), Some(ItemKind::Note));
        assert_eq!(all.first().and_then(|i| i.clipboard_text.as_deref()), Some("置顶口令"));
        assert!(all.first().is_some_and(|i| i.pinned));
        let notes_only = query_items("claude", Category::Notes, None, &[], &[], &notes, &p, 50);
        assert_eq!(notes_only.len(), 1);
        assert!(notes_only[0].pinned);
        assert!(query_items("claude", Category::Files, None, &[], &[], &notes, &p, 50).is_empty());
    }

    #[test]
    fn app_prefix_lists_only_apps_without_commands_or_notes() {
        let p = Palette::dark();
        let apps = vec![AppEntry {
            name: "Claude Desktop".into(),
            path: PathBuf::from("C:/fake/Claude.exe"),
            group: "Windows 应用".into(),
        }];
        let notes = vec![Note { id: 1, text: "Claude 笔记".into(), created_at: 1, pinned: true }];
        let items = query_items("app:", Category::All, None, &apps, &[], &notes, &p, 50);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::App);
    }

}
