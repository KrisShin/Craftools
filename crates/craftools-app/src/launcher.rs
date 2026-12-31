//! 启动器数据模型与查询：文件、应用、内置命令、书签与全文内容检索。

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Instant;

use craftools_core::Bookmark;
use crate::notes::{self, Note};
use crate::usage::{UsageEntry, UsageSnapshot, UsageStats};
use craftools_icons::Icon;
use craftools_index::{SearchEngine, SearchResult};
use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellLinkW, SHCreateItemInKnownFolder,
    ShellLink, KF_FLAG_DEFAULT, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, SLGP_RAWPATH,
};

use crate::util;

/// 打包应用（UWP/MSIX）在 `AppEntry::path` 中的前缀，后面紧跟 AUMID（`包族名!AppId`）。
pub const AUMID_PREFIX: &str = "aumid:";

/// 从应用条目路径中取出打包应用 AUMID；普通快捷方式/可执行文件返回 None。
pub fn aumid_from_path(path: &Path) -> Option<&str> {
    path.to_str().and_then(|s| s.strip_prefix(AUMID_PREFIX))
}

/// 是否为打包应用 AUMID（`Family_hash!AppId`），用于过滤 AppsFolder 里的 Win32 条目。
fn is_packaged_aumid(aumid: &str) -> bool {
    let mut parts = aumid.splitn(2, '!');
    let Some(family) = parts.next() else {
        return false;
    };
    let Some(app_id) = parts.next() else {
        return false;
    };
    !family.is_empty()
        && family.contains('_')
        && !app_id.is_empty()
        && !aumid.contains(['\\', '/'])
        && !aumid.starts_with('{')
}

/// 常见系统打包应用的中英文别名，确保中文系统下用英文（如 sticky / terminal）也能搜到。
fn app_keywords_for_aumid(aumid: &str) -> String {
    let family = aumid
        .split('!')
        .next()
        .unwrap_or(aumid)
        .to_ascii_lowercase();
    let keywords = if family.starts_with("microsoft.microsoftstickynotes_") {
        "Sticky Notes sticky notes 便笺 便笺本 便签 便签纸 随手记"
    } else if family.starts_with("microsoft.windowsterminal") {
        "Windows Terminal terminal wt 终端 终端机 命令行 命令提示符"
    } else if family.starts_with("microsoft.windowscalculator_") {
        "Calculator calc 计算器"
    } else if family.starts_with("microsoft.windowsnotepad_") {
        "Notepad 记事本"
    } else if family.starts_with("microsoft.paint_") || family.starts_with("microsoft.windowsmspaint") {
        "Paint mspaint 画图 画图板"
    } else if family.starts_with("microsoft.windows.photos_") {
        "Photos 照片 相册"
    } else if family.starts_with("microsoft.windowstore_") || family.starts_with("microsoft.windowsstore_") {
        "Microsoft Store Store 应用商店 商店"
    } else if family.starts_with("microsoft.windowscamera_") {
        "Camera 相机"
    } else if family.starts_with("microsoft.windowssoundrecorder_") {
        "Sound Recorder 录音机 录音"
    } else if family.starts_with("microsoft.windowsalarms_") || family.starts_with("microsoft.windowsclock_") {
        "Clock alarms 时钟 闹钟"
    } else if family.starts_with("microsoft.screensketch_") {
        "Snipping Tool snip 截图工具 截图"
    } else if family.starts_with("microsoft.zunemusic_") {
        "Media Player 媒体播放器 播放器"
    } else if family.starts_with("microsoft.zunevideo_") {
        "Movies TV 电影和电视 电影"
    } else if family.starts_with("windows.immersivecontrolpanel_")
        || family.starts_with("microsoft.windowsimmersivecontrolpanel_")
    {
        "Settings 设置"
    } else {
        ""
    };
    keywords.to_string()
}

/// 执行别名对应的小写文件名特例（AppsFolder 枚举失败时仍可按英文/中文别名搜索）。
fn app_keywords_for_alias(stem: &str) -> String {
    match stem.to_ascii_lowercase().as_str() {
        "wt" => "Windows Terminal terminal 终端 命令行".to_string(),
        _ => String::new(),
    }
}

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
    pub command: Option<CommandId>,
    pub previewable: bool,
    /// 可用系统 Shell 图标渲染的路径（文件按扩展名取默认应用图标，应用取快捷方式/自身图标）。
    /// 快捷笔记动作（复制已有笔记 / 新建笔记）。
    pub note_action: Option<NoteAction>,
    /// 置顶笔记：在搜索结果中始终排在顶部。
    pub pinned: bool,
    /// Enter 直接复制的文本（计算结果、笔记正文）。
    pub clipboard_text: Option<String>,
}

/// 按路径/目录选择结果行文件类型图标（与旧调色板 file_icon 分类一致，不含着色）。
fn file_icon_for_path(path: &std::path::Path, is_dir: bool) -> Icon {
    if is_dir {
        return Icon::Folder;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "webp" | "tif" | "tiff" | "avif" | "svg" => Icon::Image,
        "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" => Icon::Video,
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "iso" => Icon::Archive,
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "cpp" | "c" | "h" | "hpp" | "cs" | "java"
        | "go" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "sql" | "sh"
        | "ps1" | "bat" => Icon::Code,
        "txt" | "md" | "doc" | "docx" | "pdf" | "xls" | "xlsx" | "ppt" | "pptx" | "csv" | "log"
        | "ini" | "cfg" => Icon::Doc,
        "exe" | "msi" | "lnk" | "app" | "url" => Icon::App,
        _ => Icon::File,
    }
}

impl LauncherItem {
    pub fn from_result(r: &SearchResult) -> Self {
        let icon = file_icon_for_path(&r.path, r.is_dir);
        Self {
            kind: ItemKind::File,
            name: r.name.clone(),
            detail: util::parent_display(&r.path),
            path: r.path.clone(),
            is_dir: r.is_dir,
            size: r.size,
            modified: r.modified,
            icon,
            command: None,
            previewable: !r.is_dir,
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

    /// 常用命中统计键：同一条目跨查询保持稳定；计算器结果与「保存为新笔记」是查询瞬时产物，
    /// 不计入常用命中。路径类条目按小写路径归一（Windows 路径不区分大小写）。
    pub fn usage_key(&self) -> Option<String> {
        match &self.note_action {
            Some(NoteAction::Create(_)) => None,
            Some(NoteAction::Copy(id)) => Some(format!("note:{id}")),
            None => match self.kind {
                ItemKind::File => {
                    Some(format!("file:{}", self.path.to_string_lossy().to_lowercase()))
                }
                ItemKind::App => {
                    Some(format!("app:{}", self.path.to_string_lossy().to_lowercase()))
                }
                ItemKind::Command => self.command.map(|c| format!("cmd:{c:?}")),
                ItemKind::Bookmark => Some(format!("bm:{}", self.path.to_string_lossy())),
                ItemKind::Note => Some(format!("note-name:{}", self.name)),
                ItemKind::Calculator => None,
            },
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

/// 官方卸载通道目标：Win32 应用为注册表 UninstallString，打包应用为包族名（走 PackageManager）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UninstallTarget {
    Shell(String),
    PackageFamily(String),
}

/// 开始菜单应用条目（.lnk / .url / WindowsApps 别名 / AppsFolder 打包应用）。
#[derive(Clone, Debug, Default)]
pub struct AppEntry {
    pub name: String,
    /// 普通应用为快捷方式/别名/可执行文件路径；打包应用为 `aumid:<AUMID>`。
    pub path: PathBuf,
    pub group: String,
    /// 搜索别名（中英文同义词、旧称或执行别名），不直接展示。
    pub keywords: String,
    /// 解析到的官方卸载通道；None 表示未找到官方卸载入口，不展示卸载菜单项。
    pub uninstall: Option<UninstallTarget>,
}

/// 脚本类文件扩展名：这些文件在右键菜单中提供「以管理员身份运行」与「编辑」。
const SCRIPT_EXTENSIONS: &[&str] = &[
    "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "py",
];

fn file_ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

/// 是否为脚本类文件（按扩展名判断，目录不算）。
pub fn is_script_file(path: &Path, is_dir: bool) -> bool {
    !is_dir
        && file_ext_lower(path)
            .is_some_and(|ext| SCRIPT_EXTENSIONS.contains(&ext.as_str()))
}

/// PowerShell 脚本需要显式提权启动 powershell.exe，其余脚本使用系统 runas 动词。
pub fn is_powershell_script(path: &Path) -> bool {
    file_ext_lower(path).is_some_and(|ext| ext == "ps1")
}

/// Win32 应用是否支持「以管理员身份运行」：快捷方式/可执行文件，排除打包应用 AUMID 与
/// WindowsApps 执行别名（MSIX 应用无法提权）。
pub fn app_can_run_as_admin(path: &Path) -> bool {
    if aumid_from_path(path).is_some() {
        return false;
    }
    let Some(ext) = file_ext_lower(path) else {
        return false;
    };
    if ext != "lnk" && ext != "exe" {
        return false;
    }
    let lower = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    !lower.contains(r"\microsoft\windowsapps\") && !lower.contains(r"\program files\windowsapps\")
}

/// 解析快捷方式的目标路径（调用方最好已初始化 COM；未初始化时会自动初始化）。
pub(crate) fn shortcut_target_path(path: &Path) -> Option<PathBuf> {
    let _com = ComInitGuard::new();
    resolve_lnk_target(path)
}

/// 查找应用条目对应的官方卸载通道（仅应用条目且加载应用列表时解析到通道才返回）。
pub fn app_uninstall_target(item: &LauncherItem, apps: &[AppEntry]) -> Option<UninstallTarget> {
    if item.kind != ItemKind::App {
        return None;
    }
    apps.iter()
        .find(|app| app.path == item.path)
        .and_then(|app| app.uninstall.clone())
}

impl AppEntry {
    fn matches(&self, needle: &str) -> bool {
        matches_primary_and_aux(&self.name, &self.keywords, needle)
    }
}

/// 空格分割多关键字 AND 匹配：每个关键字可命中主名称（字面量/拼音/模糊）或
/// 辅助字段（字面量/拼音，不做跨词模糊以免偶发子序列噪声）。
fn matches_primary_and_aux(primary: &str, aux: &str, needle: &str) -> bool {
    for token in needle.split_whitespace() {
        if craftools_index::match_text(primary, token).is_some() {
            continue;
        }
        if !aux.is_empty() && craftools_index::match_text_basic(aux, token).is_some() {
            continue;
        }
        return false;
    }
    true
}

/// 扫描开始菜单快捷方式、Windows Store 执行别名与 AppsFolder 打包应用作为应用搜索源。
///
/// 仅扫描开始菜单会漏掉 Microsoft Store / UWP 打包应用（如便笺、Windows Terminal）：
/// 它们不创建 `.lnk`，部分也没有 exe 执行别名；用 Shell 的 `AppsFolder`（开始菜单
/// 全部应用视图）枚举可得到系统本地化名称与 AUMID，从而支持按「便笺 / 终端」及英文
/// 别名搜索。AppsFolder 中与 WindowsApps 执行别名指向同一包族的条目会合并，避免出现
/// “Wt”和“终端”两个重复结果。
pub fn load_app_entries() -> Vec<AppEntry> {
    // 整轮扫描只初始化一次 COM：逐快捷方式 CoInitializeEx/CoUninitialize 会在冷启动时
    // 反复创建销毁 OLE 套间，数百个 .lnk 累计可拖慢托盘与界面数秒到十几秒。
    let _com = ComInitGuard::new();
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
    let mut aliases = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let alias_dir = PathBuf::from(local).join("Microsoft/WindowsApps");
        collect_app_execution_aliases(&alias_dir, &mut aliases);
    }
    let mut packaged = Vec::new();
    collect_packaged_apps(&mut packaged);
    merge_mirrored_aliases(&mut aliases, &mut packaged);
    out.extend(aliases);
    out.extend(packaged);
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| {
                let pa = aumid_from_path(&a.path).is_some();
                let pb = aumid_from_path(&b.path).is_some();
                pb.cmp(&pa)
            })
    });
    out.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    let uninstall_entries = crate::uninstall::load_uninstall_entries();
    let removable_families = crate::uninstall::removable_packaged_families();
    for app in &mut out {
        if let Some(aumid) = aumid_from_path(&app.path) {
            let family = aumid.split('!').next().unwrap_or("");
            if !family.is_empty() && removable_families.contains(&family.to_ascii_lowercase()) {
                app.uninstall = Some(UninstallTarget::PackageFamily(family.to_string()));
            }
        } else if let Some(command) = crate::uninstall::resolve_win32_uninstall(
            &app.name,
            &app.path,
            &uninstall_entries,
        ) {
            app.uninstall = Some(UninstallTarget::Shell(command));
        }
    }
    out
}

/// 作用域内初始化 COM（STA）；Drop 时按调用是否成功配对 CoUninitialize。
struct ComInitGuard {
    initialized: bool,
}

impl ComInitGuard {
    fn new() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// 如果 WindowsApps 执行别名在某个已收录打包应用的包族镜像目录中存在同名文件，
/// 说明两者是同一应用：把别名显示名/关键词并入打包应用后移除别名条目。
fn merge_mirrored_aliases(aliases: &mut Vec<AppEntry>, packaged: &mut [AppEntry]) {
    if aliases.is_empty() || packaged.is_empty() {
        return;
    }
    aliases.retain(|alias| {
        let Some(file_name) = alias.path.file_name() else {
            return true;
        };
        let Some(parent) = alias.path.parent() else {
            return true;
        };
        let Some(target) = packaged.iter_mut().find(|app| {
            let Some(aumid) = aumid_from_path(&app.path) else {
                return false;
            };
            let Some(family) = aumid.split('!').next() else {
                return false;
            };
            parent.join(family).join(file_name).is_file()
        }) else {
            return true;
        };
        for token in alias
            .keywords
            .split_whitespace()
            .chain(std::iter::once(alias.name.as_str()))
        {
            if token.is_empty() || contains_case_insensitive(&target.keywords, token) {
                continue;
            }
            if !target.keywords.is_empty() {
                target.keywords.push(' ');
            }
            target.keywords.push_str(token);
        }
        false
    });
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
            keywords: app_keywords_for_alias(&stem),
            uninstall: None,
        });
    }
}

/// 枚举 Shell `AppsFolder` 中的打包应用（UWP/MSIX），本地化名称 + AUMID。
/// 失败时只记录 WARN，不影响开始菜单与执行别名扫描结果。
fn collect_packaged_apps(out: &mut Vec<AppEntry>) {
    match collect_apps_folder_items() {
        Ok(items) => out.extend(items),
        Err(e) => {
            craftools_core::logging::write("WARN", &format!("apps folder enumeration failed: {e}"));
        }
    }
}

fn collect_apps_folder_items() -> windows::core::Result<Vec<AppEntry>> {
    unsafe { collect_apps_folder_inner() }
}

unsafe fn collect_apps_folder_inner() -> windows::core::Result<Vec<AppEntry>> {
    let folder: IShellItem =
        SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, PCWSTR::null())?;
    let enumerator: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
    let mut out = Vec::new();
    loop {
        let mut items: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        if enumerator.Next(&mut items, Some(&mut fetched)).is_err() || fetched == 0 {
            break;
        }
        let Some(item) = items[0].take() else {
            continue;
        };
        let name = shell_item_display_name(&item, SIGDN_NORMALDISPLAY).unwrap_or_default();
        let aumid =
            shell_item_display_name(&item, SIGDN_PARENTRELATIVEPARSING).unwrap_or_default();
        if name.trim().is_empty() || !is_packaged_aumid(&aumid) {
            continue;
        }
        out.push(AppEntry {
            name: name.trim().to_string(),
            path: PathBuf::from(format!("{AUMID_PREFIX}{aumid}")),
            group: "Windows 应用".to_string(),
            keywords: app_keywords_for_aumid(&aumid),
            uninstall: None,
        });
    }
    Ok(out)
}

unsafe fn shell_item_display_name(item: &IShellItem, sigdn: SIGDN) -> Option<String> {
    let raw = item.GetDisplayName(sigdn).ok()?;
    if raw.0.is_null() {
        return None;
    }
    let text = raw.to_string().ok();
    CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
    text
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
                    let keywords = shortcut_search_keywords_in_com(&path);
                    out.push(AppEntry {
                        name,
                        path,
                        group: group.unwrap_or("开始菜单").to_string(),
                        keywords,
                        uninstall: None,
                    });
                }
            }
        }
    }
}

/// 解析 .lnk 快捷方式指向的目标路径；只处理扩展名为 lnk 的普通文件。
/// 调用方必须已初始化 COM。
fn resolve_lnk_target(path: &Path) -> Option<PathBuf> {
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
    {
        return None;
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = vec![0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
    }
}

/// 从快捷方式目标路径提取搜索别名：目标文件名与父目录名（如微信 -> Weixin.exe 所在
/// 的 Weixin 目录），让中文显示名的应用也能用英文/拼音目录名搜到。
fn target_search_keywords(target: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for value in [
        target.file_stem(),
        target.parent().and_then(|p| p.file_name()),
    ]
    .into_iter()
    .flatten()
    .filter_map(|s| s.to_str())
    {
        let trimmed = value.trim();
        if trimmed.is_empty() || parts.iter().any(|p| p.eq_ignore_ascii_case(trimmed)) {
            continue;
        }
        parts.push(trimmed.to_string());
    }
    parts.join(" ")
}

#[cfg(test)]
fn shortcut_search_keywords(path: &Path) -> String {
    let _com = ComInitGuard::new();
    shortcut_search_keywords_in_com(path)
}

fn shortcut_search_keywords_in_com(path: &Path) -> String {
    resolve_lnk_target(path)
        .map(|target| target_search_keywords(&target))
        .unwrap_or_default()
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
            let mut item = LauncherItem::from_result(&r);
            item.detail = format!("第 {line_no} 行：{snippet}");
            item.icon = Icon::Text;
            Some(item)
        })
        .collect();
    items.truncate(limit);
    items
}

/// 常用命中次数换算为同类型组内可抵消的匹配等级：1–2 次抵消 1 级，3–5 次抵消 2 级，
/// 6 次及以上抵消 3 级。未达 [`USAGE_PROMOTE_COUNT`] 时只在同类型组内提升，
/// 不越过置顶笔记与计算器，也不会跨过类型分组。
pub fn usage_boost(count: u32) -> u8 {
    match count {
        0 => 0,
        1..=2 => 1,
        3..=5 => 2,
        _ => 3,
    }
}

/// 条目累计打开/执行达到该次数后进入「常用优先」层：命中查询时排在除置顶笔记与计算器外的
/// 所有结果之前，同层按累计次数降序。此前加权只在同类型组内生效，精确匹配的文件夹
/// （文件组 1）因此永远压在反复打开的 exe（文件组 2）之上，次数再多也升不到第一位。
pub const USAGE_PROMOTE_COUNT: u32 = 6;

/// 综合查询入口：支持 `app:` / `cmd:` / `bm:` / `note:` / `content:` 前缀、快捷计算与分类过滤；
/// `usage` 提供常用命中统计时对结果加权排序，为 `None` 时保持纯匹配度排序。
#[allow(clippy::too_many_arguments)]
pub fn query_items(
    query: &str,
    category: Category,
    engine: Option<&SearchEngine>,
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
    limit: usize,
    usage: Option<&UsageStats>,
) -> Vec<LauncherItem> {
    let q = query.trim();
    // 点击「笔记」分类时即使搜索框为空也展示全部笔记（置顶优先）；其他分类空查询不展示。
    if q.is_empty() && category != Category::Notes {
        return Vec::new();
    }
    let lower = q.to_ascii_lowercase();
    let mut items: Vec<LauncherItem> = Vec::new();

    if let Some(rest) = lower.strip_prefix("content:") {
        if let Some(engine) = engine {
            return content_search(engine, rest.trim(), limit);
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
            command: None,
            previewable: false,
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
            if needle.is_empty() || matches_primary_and_aux(spec.title, spec.keywords, needle)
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
                    command: Some(spec.id),
                    previewable: false,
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
            if needle.is_empty() || app.matches(needle) {
                items.push(LauncherItem {
                    kind: ItemKind::App,
                    name: app.name.clone(),
                    detail: format!("应用 · {}", app.group),
                    path: app.path.clone(),
                    is_dir: false,
                    size: 0,
                    modified: 0,
                    icon: Icon::App,
                    command: None,
                    previewable: false,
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
            if needle.is_empty() || matches_primary_and_aux(&bm.name, &bm.url, needle) {
                items.push(LauncherItem {
                    kind: ItemKind::Bookmark,
                    name: bm.name.clone(),
                    detail: bm.url.clone(),
                    path: PathBuf::from(&bm.url),
                    is_dir: false,
                    size: 0,
                    modified: 0,
                    icon: Icon::Bookmark,
                    command: None,
                    previewable: false,
                    note_action: None,
                    pinned: false,
                    clipboard_text: None,
                });
            }
        }
    }

    // 快捷笔记：`note:` 前缀搜索/新建；「笔记」分类空查询列出全部笔记（置顶在前）。
    // 普通搜索与「全部 / 笔记」分类只展示匹配关键词的笔记；置顶笔记仅固定为搜索框下方
    // 标签，不再无条件插入搜索结果首项，避免搜索文件时被无关笔记占用并默认选中。
    if prefix_mode == Some("note:")
        || (prefix_mode.is_none() && matches!(category, Category::All | Category::Notes))
    {
        let listing_all_notes =
            prefix_mode.is_none() && category == Category::Notes && needle.is_empty();
        for note in notes {
            let matched = (prefix_mode == Some("note:") && needle.is_empty())
                || notes::note_matches(note, needle);
            let visible = listing_all_notes
                || (matched && (prefix_mode == Some("note:") || !needle.is_empty()));
            if visible {
                let tag = if note.pinned { "置顶笔记" } else { "快捷笔记" };
                let tag = craftools_core::i18n::translate(tag);
                items.push(LauncherItem {
                    kind: ItemKind::Note,
                    name: notes::note_summary(note, 42),
                    detail: format!("{tag} · {} · Enter 复制", notes::note_detail(note)),
                    path: PathBuf::new(),
                    is_dir: false,
                    size: 0,
                    modified: note.created_at as u32,
                    icon: if note.pinned { Icon::Pin } else { Icon::Doc },
                    command: None,
                    previewable: false,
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
                command: None,
                previewable: false,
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
                items.push(LauncherItem::from_result(&r));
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

    sort_query_items(&mut items, needle, usage);
    items.truncate(limit);
    items
}

/// 对候选结果排序：置顶笔记最前、计算器结果紧随其后；累计使用达到 [`USAGE_PROMOTE_COUNT`]
/// 的常用项进入「常用优先」层跨类型分组前置；其余先按动作类型分组（应用/命令优先），
/// 组内再按精确/前缀/子串/拼音/模糊匹配程度排序，并用常用命中次数抵消部分匹配等级。
fn sort_query_items(items: &mut [LauncherItem], needle: &str, usage: Option<&UsageStats>) {
    items.sort_by_cached_key(|it| {
        let rank = craftools_index::match_text_query(&[&it.name], needle).unwrap_or(7);
        let kind_order = match it.kind {
            ItemKind::App => 0,
            ItemKind::Command => 1,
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
        let count = usage
            .zip(it.usage_key())
            .map_or(0, |(stats, key)| stats.count(&key));
        let effective_rank = i32::from(rank) - i32::from(usage_boost(count));
        // 计算器结果固定最前（-2），其次常用优先层（-1），再按普通类型分组（0..=2）。
        let promoted = it.kind != ItemKind::Calculator && count >= USAGE_PROMOTE_COUNT;
        let priority_group = if it.kind == ItemKind::Calculator {
            -2
        } else if promoted {
            -1
        } else {
            kind_group
        };
        // 非常用优先项该位恒为 0，排序行为与原先一致；优先层内部先按累计次数降序。
        let promoted_count = if promoted { count } else { 0 };
        (
            pin_group,
            priority_group,
            std::cmp::Reverse(promoted_count),
            effective_rank,
            std::cmp::Reverse(count.min(12)),
            rank,
            kind_order,
        )
    });
}

/// 命中时随常用统计保存的条目展示快照。
pub fn usage_snapshot(item: &LauncherItem) -> UsageSnapshot {
    UsageSnapshot {
        name: item.name.clone(),
        detail: item.detail.clone(),
        path: item.path.to_string_lossy().into_owned(),
        is_dir: item.is_dir,
    }
}

/// 「常用 / 最近」快捷行的排序方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickRowOrder {
    /// 按累计命中次数降序，次数相同按最近使用时间降序。
    Frequent,
    /// 按最近使用时间降序，时间相同按累计次数降序。
    Recent,
}

/// 把一条常用命中记录解析回当前仍可用的启动器条目；文件需仍在磁盘上，
/// 应用需仍在开始菜单列表（列表尚未加载时用快照兜底），书签/笔记需仍存在，
/// 内置命令需仍注册，失效条目返回 `None` 由调用方跳过。
pub fn usage_entry_item(
    key: &str,
    entry: &UsageEntry,
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
) -> Option<LauncherItem> {
    if let Some(rest) = key.strip_prefix("file:") {
        let path = if entry.path.is_empty() {
            PathBuf::from(rest)
        } else {
            PathBuf::from(&entry.path)
        };
        let meta = std::fs::metadata(&path).ok()?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        let name = if entry.name.is_empty() {
            path.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        } else {
            entry.name.clone()
        };
        let mut item = LauncherItem::from_result(&SearchResult {
            path,
            name,
            is_dir: meta.is_dir(),
            size: meta.len(),
            modified,
        });
        if !entry.detail.is_empty() {
            item.detail = entry.detail.clone();
        }
        return Some(item);
    }
    if let Some(rest) = key.strip_prefix("app:") {
        if let Some(app) = apps
            .iter()
            .find(|a| a.path.to_string_lossy().to_lowercase() == rest)
        {
            return Some(LauncherItem {
                kind: ItemKind::App,
                name: app.name.clone(),
                detail: format!("应用 · {}", app.group),
                path: app.path.clone(),
                is_dir: false,
                size: 0,
                modified: 0,
                icon: Icon::App,
                command: None,
                previewable: false,
                note_action: None,
                pinned: false,
                clipboard_text: None,
            });
        }
        // 应用列表可能仍在后台枚举：先用快照展示，枚举完成后再按真实列表去留。
        if !apps.is_empty() {
            return None;
        }
        let path = if entry.path.is_empty() {
            PathBuf::from(rest)
        } else {
            PathBuf::from(&entry.path)
        };
        let name = if entry.name.is_empty() {
            path.file_stem().map(|s| s.to_string_lossy().into_owned())?
        } else {
            entry.name.clone()
        };
        return Some(LauncherItem {
            kind: ItemKind::App,
            name,
            detail: if entry.detail.is_empty() {
                "应用".to_string()
            } else {
                entry.detail.clone()
            },
            path,
            is_dir: false,
            size: 0,
            modified: 0,
            icon: Icon::App,
            command: None,
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        });
    }
    if let Some(rest) = key.strip_prefix("cmd:") {
        let spec = COMMANDS.iter().find(|s| format!("{:?}", s.id) == rest)?;
        return Some(LauncherItem {
            kind: ItemKind::Command,
            name: spec.title.to_string(),
            detail: spec.subtitle.to_string(),
            path: PathBuf::new(),
            is_dir: false,
            size: 0,
            modified: 0,
            icon: spec.icon,
            command: Some(spec.id),
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        });
    }
    if let Some(url) = key.strip_prefix("bm:") {
        let bm = bookmarks.iter().find(|b| b.url == url)?;
        return Some(LauncherItem {
            kind: ItemKind::Bookmark,
            name: bm.name.clone(),
            detail: bm.url.clone(),
            path: PathBuf::from(&bm.url),
            is_dir: false,
            size: 0,
            modified: 0,
            icon: Icon::Bookmark,
            command: None,
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        });
    }
    if let Some(id) = key.strip_prefix("note:").and_then(|s| s.parse::<u64>().ok()) {
        let note = notes.iter().find(|n| n.id == id)?;
        let tag = if note.pinned { "置顶笔记" } else { "快捷笔记" };
        let tag = craftools_core::i18n::translate(tag);
        return Some(LauncherItem {
            kind: ItemKind::Note,
            name: notes::note_summary(note, 42),
            detail: format!("{tag} · {} · Enter 复制", notes::note_detail(note)),
            path: PathBuf::new(),
            is_dir: false,
            size: 0,
            modified: note.created_at as u32,
            icon: if note.pinned { Icon::Pin } else { Icon::Doc },
            command: None,
            previewable: false,
            note_action: Some(NoteAction::Copy(note.id)),
            pinned: note.pinned,
            clipboard_text: Some(note.text.clone()),
        });
    }
    None
}

/// 把常用命中记录按累计次数或最近使用时间排序（仅保留 count > 0 的记录）。
fn sorted_usage_entries(
    usage: &UsageStats,
    order: QuickRowOrder,
) -> Vec<(&String, &UsageEntry)> {
    let mut entries: Vec<(&String, &UsageEntry)> = usage
        .entries
        .iter()
        .filter(|(_, e)| e.count > 0)
        .collect();
    match order {
        QuickRowOrder::Frequent => entries.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then(b.1.last_used.cmp(&a.1.last_used))
                .then(a.0.cmp(b.0))
        }),
        QuickRowOrder::Recent => entries.sort_by(|a, b| {
            b.1.last_used
                .cmp(&a.1.last_used)
                .then(b.1.count.cmp(&a.1.count))
                .then(a.0.cmp(b.0))
        }),
    }
    entries
}

/// 快捷行条目：`pinned` 表示该 key 已固定在「常用」行（固定项在常用行排最前，最近行也保留固定标记）。
#[derive(Clone, Debug)]
pub struct QuickRowEntry {
    pub key: String,
    pub item: LauncherItem,
    pub pinned: bool,
}

/// 把启动器条目转成可固定的快照；计算器结果与「保存为新笔记」这类查询瞬时产物不可固定。
pub fn pinned_snapshot(item: &LauncherItem) -> Option<crate::quick_pins::PinnedQuickItem> {
    if matches!(item.note_action, Some(NoteAction::Create(_))) || item.kind == ItemKind::Calculator {
        return None;
    }
    let key = item.usage_key()?;
    Some(crate::quick_pins::PinnedQuickItem {
        key,
        name: item.name.clone(),
        detail: item.detail.clone(),
        path: item.path.to_string_lossy().into_owned(),
        is_dir: item.is_dir,
    })
}

/// 解析固定项对应的当前条目：优先按实时数据解析（文件/应用存在性、书签/笔记内容），
/// 文件或应用已失效时退回固定时的快照，让用户在「常用」行仍能看到并取消固定。
pub fn resolve_pinned_item(
    pin: &crate::quick_pins::PinnedQuickItem,
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
) -> Option<LauncherItem> {
    let entry = UsageEntry {
        count: 1,
        last_used: 0,
        name: pin.name.clone(),
        detail: pin.detail.clone(),
        path: pin.path.clone(),
        is_dir: pin.is_dir,
    };
    if let Some(item) = usage_entry_item(&pin.key, &entry, apps, bookmarks, notes) {
        return Some(item);
    }
    let snapshot_path = |rest: &str| -> PathBuf {
        if pin.path.is_empty() {
            PathBuf::from(rest)
        } else {
            PathBuf::from(&pin.path)
        }
    };
    if let Some(rest) = pin.key.strip_prefix("file:") {
        let path = snapshot_path(rest);
        let name = if pin.name.is_empty() {
            path.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        } else {
            pin.name.clone()
        };
        let mut item = LauncherItem::from_result(&SearchResult {
            path,
            name,
            is_dir: pin.is_dir,
            size: 0,
            modified: 0,
        });
        if !pin.detail.is_empty() {
            item.detail = pin.detail.clone();
        }
        return Some(item);
    }
    if let Some(rest) = pin.key.strip_prefix("app:") {
        let path = snapshot_path(rest);
        let name = if pin.name.is_empty() {
            path.file_stem().map(|s| s.to_string_lossy().into_owned())?
        } else {
            pin.name.clone()
        };
        return Some(LauncherItem {
            kind: ItemKind::App,
            name,
            detail: pin.detail.clone(),
            path,
            is_dir: false,
            size: 0,
            modified: 0,
            icon: Icon::App,
            command: None,
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        });
    }
    None
}

/// 按 key 解析快捷格子指向的当前条目：固定项优先用固定快照，其余走常用命中记录。
pub fn resolve_quick_key(
    key: &str,
    pins: &crate::quick_pins::QuickPins,
    usage: &UsageStats,
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
) -> Option<LauncherItem> {
    if let Some(pin) = pins.get(key) {
        return resolve_pinned_item(pin, apps, bookmarks, notes);
    }
    let entry = usage.entries.get(key)?;
    usage_entry_item(key, entry, apps, bookmarks, notes)
}

/// 生成快捷行条目列表：
/// - 「常用」行：固定项按用户排序排在最前（`pinned = true`），其后用命中次数补齐到 `limit`；
///   固定项即使从未点击过（例如新通过搜索结果右键固定的文件夹）也会出现；
/// - 「最近」行：按最近使用时间排序，与固定状态无关（固定某条最近项后它仍留在最近行，
///   不会因为固定而让最近行消失），`pinned` 仅用于在最近行显示固定的图钉状态。
#[cfg(test)]
pub fn quick_row_entries(
    pins: &crate::quick_pins::QuickPins,
    usage: &UsageStats,
    order: QuickRowOrder,
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
    limit: usize,
) -> Vec<QuickRowEntry> {
    quick_row_entries_ordered(pins, usage, order, &[], apps, bookmarks, notes, limit)
}

/// 同 [`quick_row_entries`]，并叠加用户拖拽保存的自定义顺序 `custom_order`（`quick_order.json`）：
/// - 两行中已有自定义顺序且仍可解析的 key 按用户顺序排列；
/// - 「常用」行：不在自定义顺序里的新固定项插在最后一个已固定项之后，新的未固定命中项追加末尾；
/// - 「最近」行：不在自定义顺序里的新使用记录置顶，已排列项保持用户顺序不被后续打开打乱；
/// - 自定义顺序里已失效的 key 跳过；仍受 `limit` 与每行有效性过滤约束。
#[allow(clippy::too_many_arguments)]
pub fn quick_row_entries_ordered(
    pins: &crate::quick_pins::QuickPins,
    usage: &UsageStats,
    order: QuickRowOrder,
    custom_order: &[String],
    apps: &[AppEntry],
    bookmarks: &[Bookmark],
    notes: &[Note],
    limit: usize,
) -> Vec<QuickRowEntry> {
    if limit == 0 {
        return Vec::new();
    }
    match order {
        QuickRowOrder::Frequent => {
            let custom_set: std::collections::HashSet<&str> =
                custom_order.iter().map(String::as_str).collect();
            let mut seen_default: std::collections::HashSet<String> =
                pins.items.iter().map(|p| p.key.clone()).collect();
            seen_default.extend(custom_order.iter().cloned());

            // 1) 自定义顺序中仍有效的条目保持用户顺序。
            let mut ordered: Vec<QuickRowEntry> = Vec::new();
            let mut ordered_keys: std::collections::HashSet<&str> =
                std::collections::HashSet::new();
            let mut insert_after_pinned: Option<usize> = None;
            for key in custom_order {
                if ordered.len() >= limit {
                    break;
                }
                if !ordered_keys.insert(key.as_str()) {
                    continue;
                }
                let resolved = if let Some(pin) = pins.get(key) {
                    resolve_pinned_item(pin, apps, bookmarks, notes).map(|item| (item, true))
                } else {
                    usage
                        .entries
                        .get(key)
                        .filter(|e| e.count > 0)
                        .and_then(|entry| usage_entry_item(key, entry, apps, bookmarks, notes))
                        .map(|item| (item, false))
                };
                let Some((item, pinned)) = resolved else {
                    continue;
                };
                ordered.push(QuickRowEntry {
                    key: key.clone(),
                    item,
                    pinned,
                });
                if pinned {
                    insert_after_pinned = Some(ordered.len());
                }
            }
            // 2) 新固定项（不在自定义顺序中）：插在最后一个已固定项之后；尚无已固定项时放最前。
            let insert_at = insert_after_pinned.unwrap_or(0);
            let missing_pinned: Vec<QuickRowEntry> = pins
                .items
                .iter()
                .filter(|p| !custom_set.contains(p.key.as_str()))
                .take(limit)
                .filter_map(|p| {
                    resolve_pinned_item(p, apps, bookmarks, notes).map(|item| QuickRowEntry {
                        key: p.key.clone(),
                        item,
                        pinned: true,
                    })
                })
                .collect();
            let mut merged = Vec::with_capacity(ordered.len() + missing_pinned.len());
            merged.extend(ordered.drain(..insert_at.min(ordered.len())));
            merged.extend(missing_pinned);
            merged.extend(ordered);
            merged.truncate(limit);
            // 3) 新未固定命中项按默认「常用」排序补齐末尾。
            if merged.len() < limit {
                for (key, entry) in sorted_usage_entries(usage, QuickRowOrder::Frequent) {
                    if merged.len() >= limit {
                        break;
                    }
                    if seen_default.contains(key) {
                        continue;
                    }
                    if let Some(item) = usage_entry_item(key, entry, apps, bookmarks, notes) {
                        seen_default.insert(key.clone());
                        merged.push(QuickRowEntry {
                            key: key.clone(),
                            item,
                            pinned: false,
                        });
                    }
                }
            }
            merged
        }
        QuickRowOrder::Recent => {
            let custom_set: std::collections::HashSet<&str> =
                custom_order.iter().map(String::as_str).collect();
            // 1) 自定义顺序中仍有效的记录保持用户顺序。
            let mut ordered: Vec<QuickRowEntry> = Vec::new();
            let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for key in custom_order {
                if ordered.len() >= limit {
                    break;
                }
                if !seen.insert(key.as_str()) {
                    continue;
                }
                let Some(entry) = usage.entries.get(key).filter(|e| e.count > 0) else {
                    continue;
                };
                let Some(item) = usage_entry_item(key, entry, apps, bookmarks, notes) else {
                    continue;
                };
                ordered.push(QuickRowEntry {
                    key: key.clone(),
                    item,
                    pinned: pins.is_pinned(key),
                });
            }
            // 2) 不在自定义顺序中的新使用记录置顶（按默认最近排序）。
            let mut new_front: Vec<QuickRowEntry> = Vec::new();
            let mut front_seen: std::collections::HashSet<String> =
                ordered.iter().map(|e| e.key.clone()).collect();
            for (key, entry) in sorted_usage_entries(usage, QuickRowOrder::Recent) {
                if new_front.len() >= limit {
                    break;
                }
                if custom_set.contains(key.as_str()) || !front_seen.insert(key.clone()) {
                    continue;
                }
                if let Some(item) = usage_entry_item(key, entry, apps, bookmarks, notes) {
                    new_front.push(QuickRowEntry {
                        key: key.clone(),
                        item,
                        pinned: pins.is_pinned(key),
                    });
                }
            }
            new_front.extend(ordered);
            new_front.truncate(limit);
            new_front
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_entry_without_uninstall(name: &str, path: &str) -> AppEntry {
        AppEntry {
            name: name.to_string(),
            path: PathBuf::from(path),
            group: "测试".to_string(),
            keywords: String::new(),
            uninstall: None,
        }
    }

    #[test]
    fn script_extensions_are_detected_case_insensitively_and_directories_are_excluded() {
        for path in ["a.bat", "B.CMD", r"C:\x\run.ps1", "x.vbs", "x.js", "x.py"] {
            assert!(is_script_file(Path::new(path), false), "{path}");
            assert!(!is_script_file(Path::new(path), true), "目录不算脚本: {path}");
        }
        for path in ["a.txt", "a.exe", "a.ps1.txt", "a"] {
            assert!(!is_script_file(Path::new(path), false), "{path}");
        }
        assert!(is_powershell_script(Path::new(r"C:\x\Run.PS1")));
        assert!(!is_powershell_script(Path::new(r"C:\x\run.bat")));
    }

    #[test]
    fn run_as_admin_is_limited_to_win32_apps_outside_windowsapps_aliases() {
        assert!(app_can_run_as_admin(Path::new(r"C:\Apps\demo.exe")));
        assert!(app_can_run_as_admin(Path::new(r"C:\Start\Demo.lnk")));
        assert!(!app_can_run_as_admin(Path::new(
            "aumid:Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"
        )));
        assert!(!app_can_run_as_admin(Path::new(
            r"C:\Users\demo\AppData\Local\Microsoft\WindowsApps\wt.exe"
        )));
        assert!(!app_can_run_as_admin(Path::new(r"C:\Docs\readme.txt")));
    }

    #[test]
    fn app_uninstall_target_requires_matching_app_entry_with_resolved_channel() {
        let mut item = LauncherItem {
            kind: ItemKind::App,
            name: "Demo".into(),
            detail: String::new(),
            path: PathBuf::from(r"C:\Apps\demo.exe"),
            is_dir: false,
            size: 0,
            modified: 0,
            icon: Icon::App,
            command: None,
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: None,
        };
        let entries = vec![app_entry_without_uninstall("Demo", r"C:\Apps\demo.exe")];
        assert_eq!(app_uninstall_target(&item, &entries), None);
        let with_channel = vec![AppEntry {
            uninstall: Some(UninstallTarget::Shell(r"C:\Apps\uninstall.exe".into())),
            ..entries[0].clone()
        }];
        assert_eq!(
            app_uninstall_target(&item, &with_channel),
            Some(UninstallTarget::Shell(r"C:\Apps\uninstall.exe".into()))
        );
        item.kind = ItemKind::File;
        assert_eq!(app_uninstall_target(&item, &with_channel), None);
    }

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
            keywords: String::new(),
            uninstall: None,
        }];
        let all = query_items("claude", Category::All, None, &apps, &[], &[], 50, None);
        assert!(all.iter().any(|it| it.name == "Claude Desktop" && it.kind == ItemKind::App));
        let only_apps = query_items("claude", Category::Apps, None, &apps, &[], &[], 50, None);
        assert_eq!(only_apps.len(), 1);
        assert_eq!(only_apps[0].name, "Claude Desktop");
    }

    #[test]
    fn shortcut_target_folder_and_stem_contribute_ascii_keywords() {
        let target = Path::new(r"C:\Program Files\Tencent\Weixin\Weixin.exe");
        let keywords = target_search_keywords(target);
        assert!(keywords.to_ascii_lowercase().contains("weixin"));
        let apps = vec![AppEntry {
            name: "微信".into(),
            path: PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\微信\微信.lnk"),
            group: "微信".into(),
            keywords,
            uninstall: None,
        }];
        let items = query_items("weixin", Category::All, None, &apps, &[], &[], 50, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::App);
        assert_eq!(items[0].name, "微信");
    }

    #[test]
    fn real_start_menu_wechat_shortcut_resolves_weixin_keyword_when_present() {
        let shortcut = PathBuf::from(
            r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\微信\微信.lnk",
        );
        if !shortcut.is_file() {
            return;
        }
        let keywords = shortcut_search_keywords(&shortcut);
        assert!(
            keywords.to_ascii_lowercase().contains("weixin"),
            "微信快捷方式目标应提供 weixin 搜索别名，实际: {keywords:?}"
        );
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
        let items = query_items("1+2*3", Category::All, None, &[], &[], &[], 50, None);
        assert!(!items.is_empty());
        assert_eq!(items[0].kind, ItemKind::Calculator);
        assert_eq!(items[0].name, "7");
        assert_eq!(items[0].clipboard_text.as_deref(), Some("7"));
        assert!(query_items("1+2*3", Category::Files, None, &[], &[], &[], 50, None).is_empty());
        assert!(query_items("claude", Category::All, None, &[], &[], &[], 50, None).is_empty());
    }

    #[test]
    fn quick_notes_are_searchable_and_filtered_by_notes_category() {
        let notes = vec![
            Note { id: 2, text: "下午三点开会".into(), created_at: 200, pinned: false, pin_explicit: true, description: String::new() },
            Note { id: 1, text: "Release checklist".into(), created_at: 100, pinned: false, pin_explicit: true, description: String::new() },
        ];
        let all = query_items("开会", Category::All, None, &[], &[], &notes, 50, None);
        assert!(all.iter().any(|i| i.kind == ItemKind::Note && i.name.contains("下午三点开会")));
        assert!(all[0].clipboard_text.as_deref().is_some_and(|t| t.contains("下午三点开会")));
        let only_notes = query_items("release", Category::Notes, None, &[], &[], &notes, 50, None);
        assert_eq!(only_notes.len(), 1);
        assert_eq!(only_notes[0].kind, ItemKind::Note);
        assert!(query_items("release", Category::Apps, None, &[], &[], &notes, 50, None).is_empty());
    }

    #[test]
    fn note_prefix_lists_notes_and_offers_save_action() {
        let notes = vec![Note {
            id: 1,
            text: "买牛奶".into(),
            created_at: 100,
            pinned: false,
            pin_explicit: true, description: String::new(),
        }];
        let list = query_items("note:", Category::All, None, &[], &[], &notes, 50, None);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].note_action, Some(NoteAction::Copy(1)));
        let create = query_items("note: 明天体检", Category::All, None, &[], &[], &notes, 50, None);
        assert!(create.iter().any(|i| i.note_action == Some(NoteAction::Create("明天体检".into()))));
        let filtered = query_items("note: 牛奶", Category::All, None, &[], &[], &notes, 50, None);
        assert!(filtered.iter().any(|i| i.note_action == Some(NoteAction::Copy(1))));
        assert!(filtered.iter().any(|i| matches!(i.note_action, Some(NoteAction::Create(_)))));
    }

    #[test]
    fn pinned_note_is_not_injected_into_unrelated_search_results_but_matching_note_is_found() {
        let notes = vec![
            Note { id: 2, text: "普通会议记录".into(), created_at: 200, pinned: false, pin_explicit: true, description: String::new() },
            Note { id: 1, text: "置顶口令".into(), created_at: 100, pinned: true, pin_explicit: true, description: String::new() },
        ];
        // 搜索「会议」只应命中匹配的普通笔记，置顶但无关的笔记不得占据结果首项。
        let all = query_items("会议", Category::All, None, &[], &[], &notes, 50, None);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].clipboard_text.as_deref(), Some("普通会议记录"));
        assert!(!all[0].pinned);
        // 「全部」与「笔记」分类搜索无关关键词时，不再强行显示未命中的置顶笔记。
        let all_pdf = query_items("pdf", Category::All, None, &[], &[], &notes, 50, None);
        assert!(all_pdf.is_empty(), "unrelated pinned note must not hijack search: {all_pdf:?}");
        let notes_pdf = query_items("pdf", Category::Notes, None, &[], &[], &notes, 50, None);
        assert!(notes_pdf.is_empty());
        // 命中关键词时置顶笔记仍正常出现并排在前面。
        let matched = query_items("口令", Category::All, None, &[], &[], &notes, 50, None);
        assert_eq!(matched.len(), 1);
        assert!(matched[0].pinned);
        // 空查询的「笔记」分类仍列出全部笔记且置顶在前。
        let listed = query_items("", Category::Notes, None, &[], &[], &notes, 50, None);
        assert_eq!(listed.len(), 2);
        assert!(listed[0].pinned);
        assert!(query_items("pdf", Category::Files, None, &[], &[], &notes, 50, None).is_empty());
    }

    #[test]
    fn localized_packaged_apps_match_english_and_chinese_aliases() {
        let sticky_id = "Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App";
        let terminal_id = "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App";
        let apps = vec![
            AppEntry {
                name: "便笺".into(),
                path: PathBuf::from(format!("{AUMID_PREFIX}{sticky_id}")),
                group: "Windows 应用".into(),
                keywords: app_keywords_for_aumid(sticky_id),
                uninstall: None,
            },
            AppEntry {
                name: "终端".into(),
                path: PathBuf::from(format!("{AUMID_PREFIX}{terminal_id}")),
                group: "Windows 应用".into(),
                keywords: app_keywords_for_aumid(terminal_id),
                uninstall: None,
            },
        ];
        for query in ["sticky", "Sticky Notes", "便笺", "便签"] {
            let items = query_items(query, Category::Apps, None, &apps, &[], &[], 50, None);
            assert!(
                items.iter().any(|i| i.name == "便笺" && i.kind == ItemKind::App),
                "query {query:?} should find 便笺: {items:?}"
            );
        }
        for query in ["terminal", "Windows Terminal", "wt", "终端"] {
            let items = query_items(query, Category::Apps, None, &apps, &[], &[], 50, None);
            assert!(
                items.iter().any(|i| i.name == "终端" && i.kind == ItemKind::App),
                "query {query:?} should find 终端: {items:?}"
            );
        }
        assert!(items_path_is_aumid(&apps[1]));
    }

    fn items_path_is_aumid(app: &AppEntry) -> bool {
        aumid_from_path(&app.path) == Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App")
    }

    #[test]
    fn apps_folder_filter_accepts_packaged_aumids_and_drops_win32_entries() {
        assert!(is_packaged_aumid("Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App"));
        assert!(is_packaged_aumid("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"));
        assert!(!is_packaged_aumid("{6D809377-6AF0-444B-8957-A3773F02200E}\\Microsoft\\Edge\\msedge.exe"));
        assert!(!is_packaged_aumid("Microsoft.AutoGenerated.{1234}"));
        assert!(!is_packaged_aumid("C:\\Windows\\notepad.exe"));
    }

    #[test]
    fn app_prefix_lists_only_apps_without_commands_or_notes() {
        let apps = vec![AppEntry {
            name: "Claude Desktop".into(),
            path: PathBuf::from("C:/fake/Claude.exe"),
            group: "Windows 应用".into(),
            keywords: String::new(),
            uninstall: None,
        }];
        let notes = vec![Note {
            id: 1,
            text: "Claude 笔记".into(),
            created_at: 1,
            pinned: true,
            pin_explicit: true, description: String::new(),
        }];
        let items = query_items("app:", Category::All, None, &apps, &[], &notes, 50, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::App);
    }

    #[test]
    fn apps_commands_and_bookmarks_match_pinyin_and_space_separated_keywords() {
        let terminal_id = "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App";
        let apps = vec![AppEntry {
            name: "终端".into(),
            path: PathBuf::from(format!("{AUMID_PREFIX}{terminal_id}")),
            group: "Windows 应用".into(),
            keywords: app_keywords_for_aumid(terminal_id),
            uninstall: None,
        }];
        for query in ["zd", "zhongduan", "zhong duan", "terminal 终端"] {
            let items = query_items(query, Category::Apps, None, &apps, &[], &[], 50, None);
            assert!(
                items.iter().any(|i| i.name == "终端" && i.kind == ItemKind::App),
                "query {query:?} should find 终端: {items:?}"
            );
        }
        // 多关键字 AND：任一关键字不命中即不返回
        assert!(query_items("zd pdf", Category::Apps, None, &apps, &[], &[], 50, None).is_empty());

        let cmd = query_items("sz", Category::Commands, None, &[], &[], &[], 50, None);
        assert!(
            cmd.iter().any(|i| i.kind == ItemKind::Command && i.name == "打开设置"),
            "pinyin initials should find command: {cmd:?}"
        );
        let cmd_typo = query_items("shezhi daka", Category::Commands, None, &[], &[], &[], 50, None);
        assert!(
            cmd_typo.iter().any(|i| i.kind == ItemKind::Command && i.name == "打开设置"),
            "multi-keyword pinyin should find command: {cmd_typo:?}"
        );

        let bookmarks = vec![Bookmark {
            name: "哔哩哔哩".into(),
            url: "https://www.bilibili.com".into(),
        }];
        let bm = query_items("bilibili 哔哩", Category::Bookmarks, None, &[], &bookmarks, &[], 50, None);
        assert_eq!(bm.len(), 1, "bookmark pinyin + keyword should match: {bm:?}");
        assert_eq!(bm[0].name, "哔哩哔哩");
    }

    #[test]
    fn fuzzy_matches_are_ranked_below_exact_and_literal_results() {
        let apps = vec![
            AppEntry {
                name: "report".into(),
                path: PathBuf::from("C:/fake/report.exe"),
                group: "测试".into(),
                keywords: String::new(),
            uninstall: None,
            },
            AppEntry {
                name: "Windows PowerShell".into(),
                path: PathBuf::from("C:/fake/pwsh.exe"),
                group: "测试".into(),
                keywords: String::new(),
            uninstall: None,
            },
        ];
        let exact = query_items("report", Category::Apps, None, &apps, &[], &[], 50, None);
        assert_eq!(exact[0].name, "report");
        let fuzzy = query_items("pwsh", Category::Apps, None, &apps, &[], &[], 50, None);
        assert_eq!(fuzzy.len(), 1);
        assert_eq!(fuzzy[0].name, "Windows PowerShell");
    }

    #[test]
    fn frequently_used_item_is_promoted_above_better_text_match_within_same_group() {
        let apps = vec![
            AppEntry {
                name: "Code".into(),
                path: PathBuf::from("C:/fake/code.exe"),
                group: "测试".into(),
                keywords: String::new(),
            uninstall: None,
            },
            AppEntry {
                name: "Code Editor".into(),
                path: PathBuf::from("C:/fake/code-editor.exe"),
                group: "测试".into(),
                keywords: String::new(),
            uninstall: None,
            },
        ];
        let plain = query_items("code", Category::Apps, None, &apps, &[], &[], 50, None);
        assert_eq!(plain[0].name, "Code", "未使用时精确匹配在前");
        let mut usage = UsageStats::default();
        for _ in 0..3 {
            usage.record("app:c:/fake/code-editor.exe", 1);
        }
        let boosted = query_items("code", Category::Apps, None, &apps, &[], &[], 50, Some(&usage));
        assert_eq!(boosted[0].name, "Code Editor", "常用命中抵消匹配等级后应排到前面");
        assert_eq!(boosted[1].name, "Code");
    }

    #[test]
    fn usage_boost_tiers_cap_at_three_match_levels() {
        assert_eq!(usage_boost(0), 0);
        assert_eq!(usage_boost(1), 1);
        assert_eq!(usage_boost(2), 1);
        assert_eq!(usage_boost(3), 2);
        assert_eq!(usage_boost(5), 2);
        assert_eq!(usage_boost(6), 3);
        assert_eq!(usage_boost(1000), 3);
    }

    fn ranking_item(
        kind: ItemKind,
        name: &str,
        path: &str,
        is_dir: bool,
        pinned: bool,
    ) -> LauncherItem {
        LauncherItem {
            kind,
            name: name.to_string(),
            detail: String::new(),
            path: PathBuf::from(path),
            is_dir,
            size: 0,
            modified: 0,
            icon: Icon::File,
            command: None,
            previewable: false,
            note_action: None,
            pinned,
            clipboard_text: None,
        }
    }

    #[test]
    fn repeatedly_opened_file_overtakes_exact_folder_only_after_promotion_threshold() {
        let mut items = vec![
            ranking_item(ItemKind::File, "rust", "C:/fake/rust", true, false),
            ranking_item(
                ItemKind::File,
                "rustdesk_xxx.exe",
                "C:/fake/rustdesk_xxx.exe",
                false,
                false,
            ),
        ];
        sort_query_items(&mut items, "rust", None);
        assert_eq!(items[0].name, "rust", "未使用时精确匹配文件夹在前");

        let mut usage = UsageStats::default();
        for _ in 0..(USAGE_PROMOTE_COUNT - 1) {
            usage.record("file:c:/fake/rustdesk_xxx.exe", 1);
        }
        sort_query_items(&mut items, "rust", Some(&usage));
        assert_eq!(items[0].name, "rust", "低于阈值只在组内提升，不越过精确匹配文件夹");

        let mut items = vec![
            ranking_item(ItemKind::App, "Rust", "C:/fake/Rust.exe", false, false),
            ranking_item(ItemKind::File, "rust", "C:/fake/rust", true, false),
            ranking_item(
                ItemKind::File,
                "rustdesk_xxx.exe",
                "C:/fake/rustdesk_xxx.exe",
                false,
                false,
            ),
        ];
        usage.record("file:c:/fake/rustdesk_xxx.exe", 1);
        sort_query_items(&mut items, "rust", Some(&usage));
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["rustdesk_xxx.exe", "Rust", "rust"],
            "达到阈值后进入常用优先层，排在应用与精确匹配文件夹之前"
        );
    }

    #[test]
    fn promoted_usage_items_sort_by_count_and_never_pass_pinned_notes_or_calculator() {
        let mut items = vec![
            ranking_item(ItemKind::File, "rust-a.exe", "C:/fake/rust-a.exe", false, false),
            ranking_item(ItemKind::File, "rust-b.exe", "C:/fake/rust-b.exe", false, false),
            ranking_item(ItemKind::Note, "rust 置顶笔记", "note:1", false, true),
            ranking_item(ItemKind::Calculator, "3", "", false, false),
        ];
        let mut usage = UsageStats::default();
        for _ in 0..USAGE_PROMOTE_COUNT {
            usage.record("file:c:/fake/rust-a.exe", 1);
        }
        for _ in 0..(USAGE_PROMOTE_COUNT + 4) {
            usage.record("file:c:/fake/rust-b.exe", 1);
        }
        sort_query_items(&mut items, "rust", Some(&usage));
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["rust 置顶笔记", "3", "rust-b.exe", "rust-a.exe"],
            "置顶笔记与计算器结果留在最前，常用优先层内按累计次数降序"
        );
    }

    #[test]
    fn usage_key_is_stable_per_item_and_skips_transient_results() {
        let apps = vec![AppEntry {
            name: "Code".into(),
            path: PathBuf::from("C:/Fake/Code.exe"),
            group: "测试".into(),
            keywords: String::new(),
            uninstall: None,
        }];
        let app_item = &query_items("code", Category::Apps, None, &apps, &[], &[], 50, None)[0];
        assert_eq!(app_item.usage_key().as_deref(), Some("app:c:/fake/code.exe"));
        let calc = &query_items("1+2", Category::All, None, &[], &[], &[], 50, None)[0];
        assert_eq!(calc.usage_key(), None, "计算结果随查询变化，不计入常用");
        let create = query_items("note: 明天体检", Category::All, None, &[], &[], &[], 50, None)
            .into_iter()
            .find(|it| matches!(it.note_action, Some(NoteAction::Create(_))))
            .expect("应出现保存新笔记项");
        assert_eq!(create.usage_key(), None);
        let notes = vec![Note {
            id: 7,
            text: "常用笔记".into(),
            created_at: 1,
            pinned: false,
            pin_explicit: true,
            description: String::new(),
        }];
        let note = &query_items("常用", Category::All, None, &[], &[], &notes, 50, None)[0];
        assert_eq!(note.usage_key().as_deref(), Some("note:7"));
    }

    #[test]
    fn quick_rows_order_by_usage_and_resolve_current_entries_only() {
        let dir = std::env::temp_dir().join(format!("craftools-quick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_a = dir.join("alpha.txt");
        let file_b = dir.join("beta.txt");
        std::fs::write(&file_a, b"a").unwrap();
        std::fs::write(&file_b, b"b").unwrap();
        let apps = vec![AppEntry {
            name: "终端".into(),
            path: PathBuf::from("C:/fake/terminal.exe"),
            group: "测试".into(),
            keywords: String::new(),
            uninstall: None,
        }];
        let bookmarks = vec![Bookmark {
            name: "文档".into(),
            url: "https://example.com/docs".into(),
        }];
        let notes = vec![Note {
            id: 3,
            text: "常用笔记".into(),
            created_at: 1,
            pinned: false,
            pin_explicit: true,
            description: String::new(),
        }];
        let mut usage = UsageStats::default();
        let app_key = "app:c:/fake/terminal.exe";
        let bm_key = "bm:https://example.com/docs";
        let note_key = "note:3";
        let cmd_key = "cmd:Settings";
        let file_a_key = format!("file:{}", file_a.to_string_lossy().to_lowercase());
        let file_b_key = format!("file:{}", file_b.to_string_lossy().to_lowercase());
        let missing_key = "file:c:/definitely-missing-craftools-file.txt";

        // alpha 命中 3 次但最近一次较早；terminal 命中 2 次且最新；其余各 1 次。
        let alpha_snap = UsageSnapshot {
            name: "alpha.txt".into(),
            detail: dir.display().to_string(),
            path: file_a.display().to_string(),
            is_dir: false,
        };
        for ts in [10, 20, 30] {
            usage.record_with(&file_a_key, ts, Some(&alpha_snap));
        }
        usage.record_with(
            &file_b_key,
            40,
            Some(&UsageSnapshot {
                name: "beta.txt".into(),
                detail: dir.display().to_string(),
                path: file_b.display().to_string(),
                is_dir: false,
            }),
        );
        usage.record_with(app_key, 50, None);
        usage.record_with(app_key, 60, None);
        usage.record_with(bm_key, 70, None);
        usage.record_with(note_key, 80, None);
        usage.record_with(cmd_key, 90, None);
        usage.record_with(missing_key, 100, None);
        usage.record_with("cmd:NoSuchCommand", 110, None);
        usage.record_with("note:999", 120, None);
        usage.record_with("bm:https://gone.example", 130, None);

        let no_pins = crate::quick_pins::QuickPins::default();
        let quick_items = |order, limit| -> Vec<LauncherItem> {
            quick_row_entries(&no_pins, &usage, order, &apps, &bookmarks, &notes, limit)
                .into_iter()
                .map(|e| e.item)
                .collect()
        };
        let frequent = quick_items(QuickRowOrder::Frequent, 10);
        let names: Vec<&str> = frequent.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["alpha.txt", "终端", "打开设置", "常用笔记", "文档", "beta.txt"],
            "按次数降序、同次数按最近时间降序，并跳过已失效的文件/命令/书签/笔记"
        );
        assert_eq!(frequent[1].kind, ItemKind::App);
        assert_eq!(frequent[1].path, PathBuf::from("C:/fake/terminal.exe"));
        assert_eq!(frequent[2].command, Some(CommandId::Settings));
        assert_eq!(frequent[3].note_action, Some(NoteAction::Copy(3)));
        assert_eq!(frequent[4].kind, ItemKind::Bookmark);
        // 文件条目重新读取元数据供展示/预览。
        assert_eq!(frequent[0].size, 1);

        let recent = quick_items(QuickRowOrder::Recent, 10);
        let recent_names: Vec<&str> = recent.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            recent_names,
            vec!["打开设置", "常用笔记", "文档", "终端", "beta.txt", "alpha.txt"]
        );
        let capped = quick_items(QuickRowOrder::Frequent, 2);
        assert_eq!(capped.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notes_category_with_empty_query_lists_all_notes_with_pinned_first() {
        let notes = vec![
            Note { id: 2, text: "普通笔记".into(), created_at: 200, pinned: false, pin_explicit: true, description: String::new() },
            Note { id: 1, text: "固定笔记".into(), created_at: 100, pinned: true, pin_explicit: true, description: String::new() },
        ];
        let listed = query_items("", Category::Notes, None, &[], &[], &notes, 50, None);
        assert_eq!(listed.len(), 2);
        assert!(listed[0].pinned, "pinned note should be listed first");
        assert_eq!(listed[0].clipboard_text.as_deref(), Some("固定笔记"));
        assert!(!listed[1].pinned);
        assert!(query_items("", Category::All, None, &[], &[], &notes, 50, None).is_empty());
        assert!(query_items("", Category::Files, None, &[], &[], &notes, 50, None).is_empty());
    }

    #[test]
    fn pinned_entries_lead_frequent_row_in_pin_order_and_leave_recent_row() {
        use crate::quick_pins::{PinnedQuickItem, QuickPins};
        let notes = vec![Note {
            id: 3,
            text: "常用笔记".into(),
            created_at: 1,
            pinned: false,
            pin_explicit: true,
            description: String::new(),
        }];
        let mut usage = UsageStats::default();
        usage.record_with("cmd:Settings", 90, None);
        usage.record_with("cmd:Settings", 95, None);
        usage.record_with("cmd:Theme", 80, None);
        usage.record_with("note:3", 70, None);

        let mut pins = QuickPins::default();
        assert!(pins.pin(PinnedQuickItem {
            key: "cmd:Quit".into(),
            name: "退出 Craftools".into(),
            detail: "停止索引与托盘常驻".into(),
            path: String::new(),
            is_dir: false,
        }));
        assert!(pins.pin(PinnedQuickItem {
            key: "note:3".into(),
            name: "常用笔记".into(),
            detail: String::new(),
            path: String::new(),
            is_dir: false,
        }));
        assert!(pins.pin(PinnedQuickItem {
            key: "cmd:Settings".into(),
            name: "打开设置".into(),
            detail: String::new(),
            path: String::new(),
            is_dir: false,
        }));

        let frequent = quick_row_entries(&pins, &usage, QuickRowOrder::Frequent, &[], &[], &notes, 10);
        let keys: Vec<&str> = frequent.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["cmd:Quit", "note:3", "cmd:Settings", "cmd:Theme"],
            "固定项按固定顺序排最前（含从未用过的 cmd:Quit），其后按命中次数补齐且不重复"
        );
        assert_eq!(
            frequent.iter().map(|e| e.pinned).collect::<Vec<_>>(),
            vec![true, true, true, false]
        );

        let recent = quick_row_entries(&pins, &usage, QuickRowOrder::Recent, &[], &[], &notes, 10);
        let recent_keys: Vec<&str> = recent.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            recent_keys,
            vec!["cmd:Settings", "cmd:Theme", "note:3"],
            "最近行独立于固定状态：已固定的最近项仍留在最近行，最近行不会因固定而消失"
        );
        assert_eq!(
            recent.iter().map(|e| e.pinned).collect::<Vec<_>>(),
            vec![true, false, true],
            "最近行仍显示哪些条目已固定"
        );

        let capped = quick_row_entries(&pins, &usage, QuickRowOrder::Frequent, &[], &[], &notes, 2);
        assert_eq!(capped.len(), 2, "常用行仍受总条数上限约束");
        assert_eq!(capped[0].key, "cmd:Quit");
        assert_eq!(capped[1].key, "note:3");
    }

    #[test]
    fn pinned_folder_without_usage_resolves_from_pin_snapshot_and_survives_deletion() {
        use crate::quick_pins::QuickPins;
        let dir = std::env::temp_dir().join(format!("craftools-pinned-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("项目资料");
        std::fs::create_dir_all(&folder).unwrap();
        let item = LauncherItem::from_result(&SearchResult {
            path: folder.clone(),
            name: "项目资料".into(),
            is_dir: true,
            size: 0,
            modified: 0,
        });
        let snapshot = pinned_snapshot(&item).expect("文件夹应可固定");
        let expected_key = format!("file:{}", folder.to_string_lossy().to_lowercase());
        assert_eq!(snapshot.key, expected_key);
        assert!(snapshot.is_dir);
        let mut pins = QuickPins::default();
        assert!(pins.pin(snapshot));
        let usage = UsageStats::default();

        let resolved = resolve_quick_key(&expected_key, &pins, &usage, &[], &[], &[]).expect("未使用过的固定文件夹也应可解析");
        assert_eq!(resolved.kind, ItemKind::File);
        assert!(resolved.is_dir);
        assert_eq!(resolved.icon, Icon::Folder);
        assert_eq!(resolved.path, folder);

        let recent = quick_row_entries(&pins, &usage, QuickRowOrder::Recent, &[], &[], &[], 10);
        assert!(recent.is_empty(), "未使用过的固定文件夹不应出现在最近行");

        std::fs::remove_dir_all(&folder).unwrap();
        let fallback = resolve_quick_key(&expected_key, &pins, &usage, &[], &[], &[]).expect("已删除的固定文件夹仍应保留快照以便取消固定");
        assert_eq!(fallback.name, "项目资料");
        assert!(fallback.is_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_snapshot_skips_calculator_and_create_note_actions() {
        let calc = LauncherItem {
            kind: ItemKind::Calculator,
            name: "7".into(),
            detail: String::new(),
            path: PathBuf::new(),
            is_dir: false,
            size: 0,
            modified: 0,
            icon: Icon::Doc,
            command: None,
            previewable: false,
            note_action: None,
            pinned: false,
            clipboard_text: Some("7".into()),
        };
        assert!(pinned_snapshot(&calc).is_none());
        let mut create = calc.clone();
        create.kind = ItemKind::Note;
        create.note_action = Some(NoteAction::Create("新笔记".into()));
        assert!(pinned_snapshot(&create).is_none());
        let mut copy_note = calc;
        copy_note.kind = ItemKind::Note;
        copy_note.note_action = Some(NoteAction::Copy(42));
        let snap = pinned_snapshot(&copy_note).expect("已有笔记可固定");
        assert_eq!(snap.key, "note:42");
    }

    #[test]
    fn custom_frequent_order_keeps_user_sequence_inserts_new_pins_after_pinned_and_appends_new_usage() {
        use crate::quick_pins::{PinnedQuickItem, QuickPins};
        let notes = vec![Note {
            id: 3,
            text: "常用笔记".into(),
            created_at: 1,
            pinned: false,
            pin_explicit: true,
            description: String::new(),
        }];
        let pin = |key: &str, name: &str| PinnedQuickItem {
            key: key.into(),
            name: name.into(),
            detail: String::new(),
            path: String::new(),
            is_dir: false,
        };
        let mut pins = QuickPins::default();
        assert!(pins.pin(pin("cmd:Quit", "退出")));
        assert!(pins.pin(pin("note:3", "常用笔记")));
        assert!(pins.pin(pin("cmd:Settings", "打开设置")));
        let mut usage = UsageStats::default();
        usage.record_with("cmd:Settings", 90, None);
        usage.record_with("cmd:Settings", 95, None);
        usage.record_with("cmd:Theme", 80, None);
        usage.record_with("note:3", 70, None);
        usage.record_with("cmd:Awake", 60, None);
        // 用户把固定项与补齐项混排；其中夹着一个已失效的旧 key 应跳过。
        let custom: Vec<String> = [
            "cmd:Quit",
            "cmd:Theme",
            "cmd:NoSuchCommand",
            "note:3",
            "cmd:Settings",
            "cmd:Awake",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let listed = quick_row_entries_ordered(
            &pins,
            &usage,
            QuickRowOrder::Frequent,
            &custom,
            &[],
            &[],
            &notes,
            10,
        );
        let keys: Vec<&str> = listed.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["cmd:Quit", "cmd:Theme", "note:3", "cmd:Settings", "cmd:Awake"],
            "自定义顺序原样生效，失效 key 跳过，未固定补齐项不因拖动变成固定"
        );
        assert_eq!(
            listed.iter().map(|e| e.pinned).collect::<Vec<_>>(),
            vec![true, false, true, true, false]
        );

        // 新固定项插在最后一个自定义顺序中的固定项之后；新命中项按默认排序追加末尾。
        assert!(pins.pin(pin("cmd:Update", "检查更新")));
        usage.record_with("cmd:Pin", 200, None);
        let listed = quick_row_entries_ordered(
            &pins,
            &usage,
            QuickRowOrder::Frequent,
            &custom,
            &[],
            &[],
            &notes,
            10,
        );
        let keys: Vec<&str> = listed.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "cmd:Quit",
                "cmd:Theme",
                "note:3",
                "cmd:Settings",
                "cmd:Update",
                "cmd:Awake",
                "cmd:Pin"
            ]
        );
        let capped = quick_row_entries_ordered(
            &pins,
            &usage,
            QuickRowOrder::Frequent,
            &custom,
            &[],
            &[],
            &notes,
            3,
        );
        assert_eq!(
            capped.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["cmd:Quit", "cmd:Theme", "note:3"],
            "自定义顺序同样受每行条数上限约束"
        );
    }

    #[test]
    fn custom_recent_order_keeps_user_sequence_puts_new_usage_on_top_and_ignores_later_timestamps() {
        use crate::quick_pins::{PinnedQuickItem, QuickPins};
        let notes = vec![Note {
            id: 3,
            text: "常用笔记".into(),
            created_at: 1,
            pinned: false,
            pin_explicit: true,
            description: String::new(),
        }];
        let mut pins = QuickPins::default();
        assert!(pins.pin(PinnedQuickItem {
            key: "note:3".into(),
            name: "常用笔记".into(),
            detail: String::new(),
            path: String::new(),
            is_dir: false,
        }));
        let mut usage = UsageStats::default();
        usage.record_with("cmd:Settings", 10, None);
        usage.record_with("cmd:Theme", 20, None);
        usage.record_with("note:3", 30, None);
        usage.record_with("cmd:Awake", 40, None);
        let custom: Vec<String> = ["note:3", "cmd:Settings", "cmd:Awake", "cmd:Theme"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let listed = quick_row_entries_ordered(
            &pins,
            &usage,
            QuickRowOrder::Recent,
            &custom,
            &[],
            &[],
            &notes,
            10,
        );
        assert_eq!(
            listed.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["note:3", "cmd:Settings", "cmd:Awake", "cmd:Theme"],
            "最近行按用户拖拽后的顺序展示，而非最近使用时间"
        );
        assert_eq!(
            listed.iter().map(|e| e.pinned).collect::<Vec<_>>(),
            vec![true, false, false, false],
            "最近行仍保留固定状态标记"
        );

        // 新打开过的条目不在自定义顺序中：置顶，其余保持用户顺序。
        usage.record_with("cmd:Pin", 100, None);
        // 已有条目再次打开只刷新时间戳，不改动用户已排好的位置。
        usage.record_with("cmd:Theme", 200, None);
        let listed = quick_row_entries_ordered(
            &pins,
            &usage,
            QuickRowOrder::Recent,
            &custom,
            &[],
            &[],
            &notes,
            10,
        );
        assert_eq!(
            listed.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["cmd:Pin", "note:3", "cmd:Settings", "cmd:Awake", "cmd:Theme"]
        );
        let capped = quick_row_entries_ordered(
            &pins,
            &usage,
            QuickRowOrder::Recent,
            &custom,
            &[],
            &[],
            &notes,
            3,
        );
        assert_eq!(
            capped.iter().map(|e| e.key.as_str()).collect::<Vec<_>>(),
            vec!["cmd:Pin", "note:3", "cmd:Settings"],
            "新置顶项与自定义顺序共同受上限约束"
        );
    }

}
