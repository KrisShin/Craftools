//! Windows Shell 图标提取：文件类型（默认打开应用）图标与应用快捷方式/可执行文件图标。
//!
//! 通过 `SHGetFileInfoW` 获取系统关联图标索引，再用系统图标列表 `SHIL_EXTRALARGE`（48px）
//! 取出 `HICON`，经 `GetIconInfo` + `GetDIBits` 转成 RGBA 供原生位图缓存上传；失败时回退
//! 到 `SHGFI_ICON | SHGFI_LARGEICON`。文件按扩展名使用 `SHGFI_USEFILEATTRIBUTES` 查询关联
//! 图标，不访问真实文件/网络；应用按真实路径查询以解析 `.lnk` 与 `.exe` 图标，对 WindowsApps
//! 执行别名先解引用指向真实 exe，或直接读取打包应用清单中的徽标 PNG 资产。
//! 提取失败时调用方回退到内置单色 SVG 图标。
//!
//! 为什么提取放在全局后台线程而不是 UI 绘制线程：`SHGetFileInfoW` 会进入 Shell/COM，
//! 遇到慢速图标处理器、网络路径或正在更新的目标程序时可能阻塞数百毫秒甚至更久；把它放在
//! `paint` 里会冻结整个原生窗口（搜索 `weixin` 命中微信快捷方式时即触发该路径）。同时
//! `SHGetImageList` 返回的是进程共享的系统图像列表，多线程并发提取并不安全，因此统一由
//! 单个 STA 工作线程串行执行，UI 线程只投递请求并轮询已完成结果，首帧先显示 SVG 字形。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::Storage::Packaging::Appx::{
    FindPackagesByPackageFamily, GetPackagePathByFullName, PACKAGE_FILTER_HEAD,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHGetImageList, SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHIL_EXTRALARGE,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

/// Shell 图标位图（RGBA 未预乘）：HICON 提取为 48×48，打包应用徽标保留资产原始尺寸。
#[derive(Clone, Debug)]
pub struct ShellIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 图标缓存键：文件共享同一扩展名的默认应用图标，但 exe/lnk/ico 等图标随文件本身变化，
/// 按完整路径区分；应用与目录各自独立。
pub fn icon_key(path: &Path, is_dir: bool, is_app: bool) -> String {
    if is_app {
        format!("app:{}", path.to_string_lossy().to_ascii_lowercase())
    } else if is_dir {
        "dir".to_string()
    } else {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(
            ext.as_str(),
            "exe" | "lnk" | "url" | "ico" | "cur" | "msi" | "cpl" | "scr" | "bat" | "cmd"
        ) {
            format!("file:path:{}", path.to_string_lossy().to_ascii_lowercase())
        } else {
            format!("file:.{ext}")
        }
    }
}

/// 解析应用实际图标所在文件：WindowsApps 执行别名是指向真实 exe 的符号链接，
/// 直接查询别名只能得到通用 exe 图标，需要跟随到目标路径。
fn resolve_app_target(path: &Path) -> PathBuf {
    match std::fs::read_link(path) {
        Ok(target) if target.is_file() => target,
        _ => path.to_path_buf(),
    }
}

/// 解码 PNG 为 RGBA（8 位直通 alpha）；供打包应用徽标与品牌 Logo 共用。
pub(crate) fn decode_png_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width, info.height);
    let pixels = (w as usize).checked_mul(h as usize)?;
    let raw = &buf[..info.buffer_size()];
    let mut rgba = Vec::with_capacity(pixels * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        _ => return None,
    }
    if rgba.len() < pixels * 4 {
        return None;
    }
    rgba.truncate(pixels * 4);
    Some((w, h, rgba))
}

/// 打包应用（MSIX/Store）的 exe 通常没有图标资源，徽标在包清单的
/// `Square44x44Logo` 资产中；从 exe 向上或直接给定包目录找到 `AppxManifest.xml` 并读取资产。
fn load_packaged_app_icon(target: &Path) -> Option<ShellIcon> {
    let manifest_dir = if target.is_dir() {
        target
    } else {
        target
            .parent()?
            .ancestors()
            .take(5)
            .find(|dir| dir.join("AppxManifest.xml").is_file())?
    };
    let manifest = std::fs::read_to_string(manifest_dir.join("AppxManifest.xml")).ok()?;
    let logo_rel = manifest_logo_path(&manifest)?;
    let asset_root = manifest_dir.join(logo_rel.replace('\\', "/"));
    let file = pick_packaged_logo_variant(&asset_root)?;
    let bytes = std::fs::read(&file).ok()?;
    let (width, height, rgba) = decode_png_rgba(&bytes)?;
    Some(ShellIcon { width, height, rgba })
}

/// WindowsApps 下的执行别名是 `AppExecLink` 重解析点（不是普通符号链接，`read_link`
/// 无法解析）；`WindowsApps\<包族名>\` 子目录包含同一别名的镜像，据此取包族名，
/// 再在 `Program Files\WindowsApps` 下按 `包名_...__发布者ID` 定位已安装包目录。
fn find_package_dir_for_alias(alias: &Path) -> Option<PathBuf> {
    let file_name = alias.file_name()?;
    let parent = alias.parent()?;
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || !dir.join(file_name).exists() {
            continue;
        }
        let family = entry.file_name().to_string_lossy().into_owned();
        if let Some(pkg) = package_path_for_family(&family) {
            return Some(pkg);
        }
    }
    None
}

/// 通过 Appx API 由包族名取已安装包安装目录（`Program Files\WindowsApps` 普通用户不可枚举）。
fn package_path_for_family(family: &str) -> Option<PathBuf> {
    let fam: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let mut count = 0u32;
    let mut buf_len = 0u32;
    let mut props = 0u32;
    let r = unsafe {
        FindPackagesByPackageFamily(
            PCWSTR(fam.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &mut count,
            None,
            &mut buf_len,
            PWSTR::null(),
            Some(&mut props),
        )
    };
    if (r != ERROR_INSUFFICIENT_BUFFER && r != ERROR_SUCCESS) || count == 0 || buf_len == 0 {
        return None;
    }
    let mut str_buf = vec![0u16; buf_len as usize];
    let mut names = vec![PWSTR::null(); count as usize];
    let r = unsafe {
        FindPackagesByPackageFamily(
            PCWSTR(fam.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &mut count,
            Some(names.as_mut_ptr()),
            &mut buf_len,
            PWSTR(str_buf.as_mut_ptr()),
            Some(&mut props),
        )
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    for name in names.iter().take(count as usize) {
        let mut len = 0u32;
        let r = unsafe { GetPackagePathByFullName(PCWSTR(name.0), &mut len, PWSTR::null()) };
        if r != ERROR_INSUFFICIENT_BUFFER || len == 0 {
            continue;
        }
        let mut buf = vec![0u16; len as usize];
        let r = unsafe { GetPackagePathByFullName(PCWSTR(name.0), &mut len, PWSTR(buf.as_mut_ptr())) };
        if r == ERROR_SUCCESS {
            let s = String::from_utf16_lossy(&buf[..len as usize]);
            let s = s.trim_end_matches('\0').trim();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

/// 从 AppxManifest 读取方形徽标逻辑路径（优先 44x44，其次 150x150）。
fn manifest_logo_path(manifest: &str) -> Option<String> {
    for attr in ["Square44x44Logo", "Square150x150Logo", "Logo"] {
        let needle = format!("{attr}=\"");
        if let Some(start) = manifest.find(&needle) {
            let rest = &manifest[start + needle.len()..];
            if let Some(end) = rest.find('"') {
                let value = &rest[..end];
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// 选择徽标资产中适合图标显示显示的变体：优先无底板（透明背景）且尺寸接近 48px 的
/// targetsize 变体，其次普通 targetsize、scale 变体与裸文件。
fn pick_packaged_logo_variant(asset: &Path) -> Option<PathBuf> {
    let dir = asset.parent()?;
    let stem = asset.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let mut best_unplated: Option<(u32, PathBuf)> = None;
    let mut best_target: Option<(u32, PathBuf)> = None;
    let mut best_scale: Option<(u32, PathBuf)> = None;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.starts_with(&format!("{stem}.")) || name.contains("contrast-") {
                continue;
            }
            if let Some(rest) = name.strip_prefix(&format!("{stem}.targetsize-")) {
                let Some(size_str) = rest.split(['.', '_']).next() else {
                    continue;
                };
                let Ok(px) = size_str.parse::<u32>() else {
                    continue;
                };
                let score = px.abs_diff(48);
                if rest.contains("altform-unplated") || rest.contains("altform-lightunplated") {
                    if best_unplated.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
                        best_unplated = Some((score, entry.path()));
                    }
                } else if best_target.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
                    best_target = Some((score, entry.path()));
                }
            } else if let Some(rest) = name.strip_prefix(&format!("{stem}.scale-")) {
                let Some(scale_str) = rest.split(['.', '_']).next() else {
                    continue;
                };
                let Ok(scale) = scale_str.parse::<u32>() else {
                    continue;
                };
                let score = scale.abs_diff(100);
                if best_scale.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
                    best_scale = Some((score, entry.path()));
                }
            }
        }
    }
    if let Some((_, path)) = best_unplated {
        return Some(path);
    }
    if let Some((_, path)) = best_target {
        return Some(path);
    }
    if let Some((_, path)) = best_scale {
        return Some(path);
    }
    asset.is_file().then(|| asset.to_path_buf())
}

fn aumid_from_path(path: &Path) -> Option<&str> {
    path.to_str().and_then(|s| s.strip_prefix("aumid:"))
}

/// 异步图标请求：由 UI 线程投递，单线程工作线程按顺序提取。
struct ShellIconRequest {
    key: String,
    path: PathBuf,
    is_dir: bool,
    is_app: bool,
}

#[derive(Default)]
struct ShellIconServiceState {
    queued: HashSet<String>,
    completed: HashMap<String, Option<ShellIcon>>,
    order: VecDeque<String>,
}

/// 全局已完成结果上限：每个 48×48 图标约 9 KB，限制条目数避免浏览大量文件后常驻增长。
const COMPLETED_SHELL_ICON_MAX: usize = 256;

struct ShellIconService {
    tx: Sender<ShellIconRequest>,
    state: Arc<Mutex<ShellIconServiceState>>,
}

fn shell_icon_service() -> &'static ShellIconService {
    static SERVICE: OnceLock<ShellIconService> = OnceLock::new();
    SERVICE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<ShellIconRequest>();
        let state = Arc::new(Mutex::new(ShellIconServiceState::default()));
        let worker_state = Arc::clone(&state);
        let _ = std::thread::Builder::new()
            .name("craftools-shell-icons".to_string())
            .spawn(move || {
                // 工作线程只初始化一次 STA；系统图像列表由本线程独占访问。
                let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                let need_uninit = init.is_ok();
                while let Ok(req) = rx.recv() {
                    let icon = load_shell_icon(&req.path, req.is_dir, req.is_app);
                    let mut guard = worker_state.lock().unwrap_or_else(|p| p.into_inner());
                    guard.queued.remove(&req.key);
                    guard.completed.insert(req.key.clone(), icon);
                    guard.order.push_back(req.key);
                    while guard.order.len() > COMPLETED_SHELL_ICON_MAX {
                        if let Some(old) = guard.order.pop_front() {
                            guard.completed.remove(&old);
                        }
                    }
                }
                if need_uninit {
                    unsafe { CoUninitialize() };
                }
            });
        ShellIconService { tx, state }
    })
}

/// 向全局工作线程投递一次 Shell 图标提取请求；相同键在排队/已完成时直接复用。
pub(crate) fn request_shell_icon(key: &str, path: &Path, is_dir: bool, is_app: bool) {
    let service = shell_icon_service();
    let mut guard = service.state.lock().unwrap_or_else(|p| p.into_inner());
    if guard.completed.contains_key(key) || guard.queued.contains(key) {
        return;
    }
    guard.queued.insert(key.to_string());
    let _ = service.tx.send(ShellIconRequest {
        key: key.to_string(),
        path: path.to_path_buf(),
        is_dir,
        is_app,
    });
}

/// 读取已完成的提取结果：外层 `None` 表示仍在排队/提取中，`Some(None)` 表示失败且不重试。
pub(crate) fn completed_shell_icon(key: &str) -> Option<Option<ShellIcon>> {
    let service = shell_icon_service();
    let guard = service.state.lock().unwrap_or_else(|p| p.into_inner());
    guard.completed.get(key).cloned()
}

/// 获取路径的默认 Shell 图标（RGBA 未预乘）。必须在拥有桌面会话的线程调用。
pub fn load_shell_icon(path: &Path, is_dir: bool, is_app: bool) -> Option<ShellIcon> {
    if is_app {
        if let Some(aumid) = aumid_from_path(path) {
            let family = aumid.split('!').next().unwrap_or(aumid);
            if let Some(dir) = package_path_for_family(family) {
                if let Some(icon) = load_packaged_app_icon(&dir) {
                    return Some(icon);
                }
            }
            let shell_path = PathBuf::from(format!("shell:AppsFolder\\{aumid}"));
            if let Some(icon) = load_shell_icon_from_shell(&shell_path, false, true, true) {
                return Some(icon);
            }
            return None;
        }
        let target = resolve_app_target(path);
        let package_dir = if target.is_dir() || target != path {
            Some(target.clone())
        } else {
            find_package_dir_for_alias(path)
        };
        if let Some(dir) = package_dir {
            if let Some(icon) = load_packaged_app_icon(&dir) {
                return Some(icon);
            }
        }
        return load_shell_icon_from_shell(&target, false, true, false);
    }
    // 真实路径查询能拿到系统关联的默认应用图标（含 Store 应用、.txt/.lnk/.exe 自身图标）；
    // 路径不可访问时再回退到按扩展名的 USEFILEATTRIBUTES 查询。
    if path.exists() {
        if let Some(icon) = load_shell_icon_from_shell(path, is_dir, false, true) {
            return Some(icon);
        }
    }
    load_shell_icon_from_shell(path, is_dir, false, false)
}

fn load_shell_icon_from_shell(
    path: &Path,
    is_dir: bool,
    is_app: bool,
    use_real_path: bool,
) -> Option<ShellIcon> {
    let (query, attrs, use_attrs) = if use_real_path || is_app {
        (path.to_string_lossy().into_owned(), FILE_ATTRIBUTE_NORMAL, false)
    } else if is_dir {
        ("craftools-folder".to_string(), FILE_ATTRIBUTE_DIRECTORY, true)
    } else {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("file");
        (format!("craftools-file.{ext}"), FILE_ATTRIBUTE_NORMAL, true)
    };
    // Shell 的 .lnk 图标解析不接受混合的 `/` 分隔符（如由 Path::join("Microsoft/Windows/...") 拼接而来），
    // 统一规范为反斜杠后再调用 SHGetFileInfoW。
    let query = query.replace('/', "\\");
    let wide: Vec<u16> = query.encode_utf16().chain(std::iter::once(0)).collect();
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_uninit = init.is_ok();
    let result = load_shell_icon_inner(&wide, attrs, use_attrs);
    if need_uninit {
        unsafe { CoUninitialize() };
    }
    result
}

fn load_shell_icon_inner(wide: &[u16], attrs: FILE_FLAGS_AND_ATTRIBUTES, use_attrs: bool) -> Option<ShellIcon> {
    let mut flags = SHGFI_SYSICONINDEX;
    if use_attrs {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_FLAGS(flags.0),
        )
    };
    if ok != 0 {
        let hicon = unsafe {
            SHGetImageList::<IImageList>(SHIL_EXTRALARGE as i32)
                .ok()
                .and_then(|list| list.GetIcon(info.iIcon, ILD_TRANSPARENT.0).ok())
        };
        if let Some(hicon) = hicon {
            let icon = unsafe { hicon_to_shell_icon(hicon) };
            unsafe {
                let _ = DestroyIcon(hicon);
            }
            if icon.is_some() {
                return icon;
            }
        }
    }
    // 回退：部分路径在 extra-large 图标列表中取不到时，使用传统 large icon（32px）。
    let mut flags = SHGFI_ICON | SHGFI_LARGEICON;
    if use_attrs {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_FLAGS(flags.0),
        )
    };
    if ok == 0 || info.hIcon.0.is_null() {
        return None;
    }
    let icon = unsafe { hicon_to_shell_icon(info.hIcon) };
    unsafe {
        let _ = DestroyIcon(info.hIcon);
    }
    icon
}

/// 将 HICON 渲染为 RGBA 像素；尺寸取颜色位图实际宽高（通常为 48×48，回退 32×32）。
unsafe fn hicon_to_shell_icon(hicon: HICON) -> Option<ShellIcon> {
    let mut ii = ICONINFO::default();
    GetIconInfo(hicon, &mut ii).ok()?;
    let cleanup = |ii: &ICONINFO| {
        if !ii.hbmColor.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
    };
    if ii.hbmColor.0.is_null() {
        cleanup(&ii);
        return None;
    }
    let mut bmp = BITMAP::default();
    let object_ok = GetObjectW(
        HGDIOBJ(ii.hbmColor.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some((&mut bmp as *mut BITMAP).cast()),
    );
    let (w, h) = if object_ok > 0 && bmp.bmWidth > 0 && bmp.bmHeight > 0 {
        (bmp.bmWidth as u32, bmp.bmHeight as u32)
    } else {
        (32, 32)
    };
    if w > 256 || h > 256 {
        cleanup(&ii);
        return None;
    }
    let mut bmi_color = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut color = vec![0u32; (w * h) as usize];
    let screen_dc = GetDC(None);
    if screen_dc.0.is_null() {
        cleanup(&ii);
        return None;
    }
    let mem_dc = CreateCompatibleDC(screen_dc);
    let got = GetDIBits(
        mem_dc,
        ii.hbmColor,
        0,
        h,
        Some(color.as_mut_ptr() as *mut core::ffi::c_void),
        &mut bmi_color,
        DIB_RGB_COLORS,
    );
    if got == 0 {
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        cleanup(&ii);
        return None;
    }
    let has_alpha = color.iter().any(|p| (p >> 24) != 0);
    let mut mask = Vec::new();
    if !has_alpha && !ii.hbmMask.0.is_null() {
        // 旧式 24 位图标没有 alpha 通道，用单色掩码生成透明度（掩码白色=透明像素）。
        let mut bmi_mask = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        mask = vec![0u32; (w * h) as usize];
        let _ = GetDIBits(
            mem_dc,
            ii.hbmMask,
            0,
            h,
            Some(mask.as_mut_ptr() as *mut core::ffi::c_void),
            &mut bmi_mask,
            DIB_RGB_COLORS,
        );
    }
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
    cleanup(&ii);

    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for i in 0..(w * h) as usize {
        let px = color[i];
        let (b, g, r) = ((px & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, ((px >> 16) & 0xFF) as u8);
        let a = if has_alpha {
            ((px >> 24) & 0xFF) as u8
        } else if !mask.is_empty() {
            if mask[i] & 0x00FF_FFFF != 0 {
                0
            } else {
                255
            }
        } else {
            255
        };
        rgba[i * 4] = r;
        rgba[i * 4 + 1] = g;
        rgba[i * 4 + 2] = b;
        rgba[i * 4 + 3] = a;
    }
    Some(ShellIcon { width: w, height: h, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// `SHGetFileInfoW` 返回的共享系统图像列表图标在多线程并发提取/销毁时会互相干扰，
    /// 真壳层测试串行执行；生产代码只在 UI 线程按需调用，不受影响。
    static SHELL_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn system_console_and_shortcut_icons_are_extracted() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        let candidates = [
            PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
            PathBuf::from(&appdata).join(r"Microsoft\Windows\Start Menu\Programs\Anaconda (miniconda3)\Anaconda Prompt.lnk"),
        ];
        for path in candidates {
            if !path.exists() {
                continue;
            }
            let icon = load_shell_icon(&path, false, true)
                .unwrap_or_else(|| panic!("icon missing for {}", path.display()));
            assert!(icon.width > 0 && icon.height > 0);
            assert!(
                icon.rgba.chunks_exact(4).any(|px| px[3] > 0),
                "icon for {} is fully transparent",
                path.display()
            );
        }
    }

    #[test]
    fn shell_icon_cache_keys_group_files_by_extension() {
        assert_eq!(icon_key(Path::new("C:/a/b.PDF"), false, false), "file:.pdf");
        assert_eq!(icon_key(Path::new("C:/a/doc.pdf"), false, false), "file:.pdf");
        assert_eq!(icon_key(Path::new("C:/a/noext"), false, false), "file:.");
        assert_eq!(icon_key(Path::new("C:/a/dir"), true, false), "dir");
        assert_ne!(
            icon_key(Path::new("C:/x/App1.lnk"), false, true),
            icon_key(Path::new("C:/x/App2.lnk"), false, true)
        );
        assert_ne!(
            icon_key(Path::new("C:/x/a.exe"), false, false),
            icon_key(Path::new("C:/x/b.exe"), false, false)
        );
    }

    #[test]
    fn regular_app_path_is_not_rewritten_by_alias_resolution() {
        let path = Path::new(r"C:\Windows\explorer.exe");
        assert_eq!(resolve_app_target(path), path);
    }

    #[test]
    fn manifest_logo_path_prefers_44px_square_logo() {
        let manifest = r#"<Package><Applications><Application><uap:VisualElements
            Square150x150Logo="Assets\Large.png"
            Square44x44Logo="Assets\Square44x44Logo.png" /></Application></Applications></Package>"#;
        assert_eq!(
            manifest_logo_path(manifest).as_deref(),
            Some(r"Assets\Square44x44Logo.png")
        );
        assert_eq!(manifest_logo_path("<Package/>"), None);
    }

    #[test]
    fn shell_extracts_icon_for_registered_file_association_and_shortcut() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 真实已注册扩展名文件应拿到默认应用图标，而不是只有通用白页。
        let dir = std::env::temp_dir().join(format!("craftools-icon-assoc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let txt = dir.join("probe.html");
        std::fs::write(&txt, b"<html></html>").unwrap();
        let icon = load_shell_icon(&txt, false, false).expect("html should have associated icon");
        assert!(icon.rgba.chunks_exact(4).any(|p| p[3] > 0));
        let _ = std::fs::remove_dir_all(&dir);

        // 开始菜单快捷方式应按目标程序图标渲染。
        let mut shortcut = None;
        for base in [
            std::env::var("APPDATA").map(|s| PathBuf::from(s).join("Microsoft/Windows/Start Menu/Programs")),
            std::env::var("PROGRAMDATA").map(|s| PathBuf::from(s).join("Microsoft/Windows/Start Menu/Programs")),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(found) = find_first_lnk(&base, 0) {
                shortcut = Some(found);
                break;
            }
        }
        if let Some(lnk) = shortcut {
            let icon = load_shell_icon(&lnk, false, true).expect("shortcut should expose an icon");
            assert!(icon.rgba.chunks_exact(4).any(|p| p[3] > 0));
        }
    }

    #[test]
    fn packaged_windowsapps_alias_exposes_a_visible_icon() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(local) = std::env::var("LOCALAPPDATA") else {
            return;
        };
        let alias = PathBuf::from(local).join("Microsoft/WindowsApps/claude-desktop-msstore.exe");
        if !alias.exists() {
            return;
        }
        let icon = load_shell_icon(&alias, false, true).expect("packaged app should expose icon");
        assert!(icon.rgba.chunks_exact(4).any(|p| p[3] > 0));
    }

    fn find_first_lnk(dir: &Path, depth: usize) -> Option<PathBuf> {
        if depth > 4 {
            return None;
        }
        let rd = std::fs::read_dir(dir).ok()?;
        let mut dirs = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                return Some(p);
            }
        }
        dirs.into_iter().find_map(|d| find_first_lnk(&d, depth + 1))
    }
}
