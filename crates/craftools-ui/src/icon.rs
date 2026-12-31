//! 图标统一登记与位图缓存：所有图标的字形、语义样式（着色）、逻辑尺寸与缩放比例都集中在
//! 本文件的 `IconSlot` / `icon_def` 表中定义，调用方只按 `IconSlot` 名字引用，不再各自写死
//! 尺寸与颜色，避免不同界面出现同一图标大小/色调漂移。
//!
//! 取舍：
//! - 光栅化沿用 `craftools-icons::rasterize_with_stroke_width(icon, px, 2.8)`（与现有 egui
//!   图标贴图同线宽）；位图按 (图标, 物理像素尺寸, 目标颜色) 缓存，缩放改变时只重算像素尺寸。
//! - 位图以 96 DPI 创建，绘制时按 `size * scale` DIP 目标矩形缩放，由 D2D 线性插值呈现。
//! - 样式语义（`IconTone`）只描述用调色板里的哪一种前景色，具体色值仍由主题调色板决定，
//!   深色/浅色与液态/毛玻璃主题切换时无需改动调用点。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use craftools_icons::Icon;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::color::Color;
use crate::palette::Palette;
use crate::shell_icon;

/// 与 egui 图标一致的 SVG 描边宽度（24×24 viewBox）。
pub const ICON_STROKE_WIDTH: f32 = 2.8;

/// 内嵌的品牌图标多分辨率帧（含 TopUtils 角标，来自 assets/icons/craftools-*.png）。
const BRAND_FRAMES: &[(u32, &[u8])] = &[
    (16, include_bytes!("../../../assets/icons/craftools-16.png")),
    (20, include_bytes!("../../../assets/icons/craftools-20.png")),
    (24, include_bytes!("../../../assets/icons/craftools-24.png")),
    (32, include_bytes!("../../../assets/icons/craftools-32.png")),
    (40, include_bytes!("../../../assets/icons/craftools-40.png")),
    (48, include_bytes!("../../../assets/icons/craftools-48.png")),
    (64, include_bytes!("../../../assets/icons/craftools-64.png")),
    (128, include_bytes!("../../../assets/icons/craftools-128.png")),
    (256, include_bytes!("../../../assets/icons/craftools-256.png")),
];

/// 选择与目标物理像素最接近的图标帧，避免把小尺寸 logo 从 64/512 高分辨率硬缩放而发糊。
pub fn pick_brand_frame_px(target_px: f32) -> u32 {
    let target = target_px.max(1.0);
    BRAND_FRAMES
        .iter()
        .min_by_key(|(px, _)| ((*px as f32 - target).abs() * 1000.0) as u32)
        .map(|(px, _)| *px)
        .unwrap_or(64)
}

/// Shell 图标缓存上限：每个 48×48 位图约 9 KB，限制条目数避免长时间搜索大量
/// exe/lnk 文件后纹理与系统图标句柄无限增长。
const SHELL_ICON_CACHE_MAX: usize = 256;
/// 内置 SVG 图标位图缓存上限；控件悬停/选中颜色带 alpha 过渡时避免 Key 数量无限增长。
const ICON_BITMAP_CACHE_MAX: usize = 512;

/// 结果行/应用格子使用的系统 Shell 图标引用（文件取默认打开应用图标，应用取真实图标）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellIconRef {
    pub path: String,
    pub is_dir: bool,
    pub is_app: bool,
}

/// 标记一次最近使用并返回因超出上限被淘汰的最久未用键。
fn lru_touch<K: Eq + Clone>(order: &mut VecDeque<K>, key: K, cap: usize) -> Option<K> {
    if let Some(pos) = order.iter().position(|k| *k == key) {
        order.remove(pos);
    }
    order.push_back(key);
    if order.len() > cap {
        order.pop_front()
    } else {
        None
    }
}

/// 图标语义着色：引用调色板字段，不直接写死颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconTone {
    /// 强调色底上的前景（白字/白图标）。
    Brand,
    /// 次级文字色：工具栏、关闭按钮等常规图标。
    Secondary,
    /// 主文字色：次级按钮内图标。
    Text,
    /// 强调色图标（搜索、分组标题等）。
    Accent,
    /// 成功状态（Toast 勾选等）。
    Success,
    /// 文件类型与启动器条目着色。
    Doc,
    Image,
    Video,
    Folder,
    Code,
    Archive,
    File,
    App,
    Command,
    Bookmark,
    Note,
    Calculator,
    /// 错误/危险状态。
    Danger,
}

impl IconTone {
    pub fn color(self, p: &Palette) -> Color {
        match self {
            IconTone::Brand => p.accent_text,
            IconTone::Secondary => p.text_secondary,
            IconTone::Text => p.text,
            IconTone::Accent => p.accent,
            IconTone::Success => p.success,
            IconTone::Doc => p.icon_doc,
            IconTone::Image => p.icon_image,
            IconTone::Video => p.icon_video,
            IconTone::Folder => p.icon_folder,
            IconTone::Code => p.icon_code,
            IconTone::Archive => p.icon_archive,
            IconTone::File => p.icon_file,
            IconTone::App => p.icon_app,
            IconTone::Command => p.text_secondary,
            IconTone::Bookmark => p.warning,
            IconTone::Note => p.warning,
            IconTone::Calculator => p.accent,
            IconTone::Danger => p.danger,
        }
    }
}

/// 命名图标位置（调用方只按名字引用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconSlot {
    /// 顶栏品牌 Logo 内的星芒。
    BrandLogo,
    /// 顶栏右侧动作按钮。
    TopCapture,
    TopThemeDark,
    TopThemeLight,
    TopSettings,
    TopClose,
    TopLiquid,
    TopPin,
    TopRecord,
    TopStop,
    TopAwake,
    /// 搜索框内左侧搜索图标。
    SearchChip,
    /// 搜索框内清空按钮。
    SearchClear,
    /// 分类胶囊：选中态与普通态。
    PillAllActive,
    PillAll,
    PillFile,
    PillApp,
    PillCommand,
    PillBookmark,
    PillNotes,
    PillNotesActive,
    /// 按钮内图标。
    ButtonSettings,
    ButtonOpen,
    /// 次级按钮上的链接图标（主文字色，避免白图标落在浅色玻璃上）。
    ButtonOpenText,
    ButtonDelete,
    ButtonCopy,
    /// 次级按钮上的复制图标（主文字色）。
    ButtonCopyText,
    ButtonUndo,
    ButtonRedo,
    ButtonSave,
    ButtonRefresh,
    ButtonScreenshotBrand,
    ButtonPinBrand,
    ButtonPinText,
    ButtonRecordBrand,
    ButtonRecordText,
    ButtonAwakeBrand,
    ButtonAwakeText,
    ButtonSettingsText,
    /// 启动器结果行操作按钮。
    RowActionOpen,
    RowActionReveal,
    RowActionCopy,
    RowActionEdit,
    RowActionPin,
    RowActionDelete,
    /// 右键菜单：终端、管理员运行、卸载。
    RowActionTerminal,
    RowActionAdmin,
    RowActionUninstall,
    /// 识别结果窗口标题图标（强调玻璃底上的前景色）。
    RecognizeText,
    RecognizeQr,
    /// 结果列表文件类型图标。
    RowDoc,
    RowImage,
    RowVideo,
    RowFolder,
    RowFile,
    RowCode,
    RowArchive,
    RowApp,
    RowCommand,
    RowBookmark,
    RowNote,
    RowCalculator,
    /// 预览面板标题与关闭按钮。
    PreviewDoc,
    PreviewClose,
    /// 交互控件分组标题。
    ControlsSection,
    /// 复选框勾选。
    CheckboxCheck,
    /// Toast 成功勾选 / 错误信息图标。
    ToastCheck,
    ToastError,
    /// 设置窗口：返回启动器与顶部主题切换。
    SettingsBack,
    SettingsThemeSystem,
    SettingsThemeDark,
    SettingsThemeLight,
    /// 设置窗口左侧导航页签。
    SettingsNavAppearance,
    SettingsNavLauncher,
    SettingsNavIndex,
    SettingsNavCapture,
    SettingsNavVideo,
    SettingsNavAwake,
    SettingsNavPacks,
    SettingsNavShortcuts,
    SettingsNavDrop,
    SettingsNavAbout,
    /// 设置/视频编辑动作按钮（Brand 用于强调按钮，Text 用于次级/幽灵按钮）。
    ButtonFolderBrand,
    ButtonFolderText,
    ButtonSendText,
    ButtonPlusBrand,
    ButtonPlusText,
    ButtonSaveBrand,
    ButtonSaveText,
    ButtonRefreshBrand,
    ButtonRefreshText,
    ButtonDownloadBrand,
    ButtonDownloadText,
    ButtonTrashBrand,
    ButtonTrashText,
    ButtonPlayBrand,
    ButtonPlayText,
    ButtonStopBrand,
    ButtonStopText,
    ButtonCloseBrand,
    ButtonCloseText,
    ButtonVideoBrand,
    ButtonVideoText,
}

/// 单个图标位置的全部样式定义：字形、着色语义、逻辑尺寸（DIP）与缩放倍数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconDef {
    pub icon: Icon,
    pub tone: IconTone,
    /// 基准逻辑尺寸（DIP）。
    pub size: f32,
    /// 相对基准的缩放倍数（默认 1.0）；最终绘制尺寸为 `size * scale`。
    pub scale: f32,
}

impl IconDef {
    /// 最终绘制尺寸（DIP）。
    pub fn draw_size(&self) -> f32 {
        self.size * self.scale
    }

    /// 该位置在给定主题下的最终着色。
    pub fn color(&self, p: &Palette) -> Color {
        self.tone.color(p)
    }
}

const fn def(icon: Icon, tone: IconTone, size: f32) -> IconDef {
    IconDef { icon, tone, size, scale: 1.0 }
}

/// 统一图标定义表：新增或调整图标只改这里。
pub fn icon_def(slot: IconSlot) -> IconDef {
    match slot {
        IconSlot::BrandLogo => def(Icon::Sparkles, IconTone::Brand, 17.0),
        IconSlot::TopCapture => def(Icon::Camera, IconTone::Secondary, 15.0),
        IconSlot::TopThemeDark => def(Icon::Moon, IconTone::Secondary, 15.0),
        IconSlot::TopThemeLight => def(Icon::Sun, IconTone::Secondary, 15.0),
        IconSlot::TopSettings => def(Icon::Settings, IconTone::Secondary, 15.0),
        IconSlot::TopClose => def(Icon::Close, IconTone::Secondary, 15.0),
        IconSlot::TopLiquid => def(Icon::Sparkles, IconTone::Secondary, 15.0),
        IconSlot::TopPin => def(Icon::Pin, IconTone::Secondary, 15.0),
        IconSlot::TopRecord => def(Icon::Video, IconTone::Secondary, 15.0),
        IconSlot::TopStop => def(Icon::Stop, IconTone::Danger, 15.0),
        IconSlot::TopAwake => def(Icon::Coffee, IconTone::Secondary, 15.0),
        IconSlot::SearchChip => def(Icon::Search, IconTone::Accent, 16.0),
        IconSlot::SearchClear => def(Icon::Close, IconTone::Secondary, 12.0),
        IconSlot::PillAllActive => def(Icon::Sparkles, IconTone::Brand, 14.0),
        IconSlot::PillAll => def(Icon::Sparkles, IconTone::Secondary, 14.0),
        IconSlot::PillFile => def(Icon::File, IconTone::Secondary, 14.0),
        IconSlot::PillApp => def(Icon::App, IconTone::Secondary, 14.0),
        IconSlot::PillCommand => def(Icon::Command, IconTone::Secondary, 14.0),
        IconSlot::PillBookmark => def(Icon::Bookmark, IconTone::Secondary, 14.0),
        IconSlot::PillNotes => def(Icon::Doc, IconTone::Secondary, 14.0),
        IconSlot::PillNotesActive => def(Icon::Doc, IconTone::Brand, 14.0),
        IconSlot::ButtonSettings => def(Icon::Settings, IconTone::Brand, 15.0),
        IconSlot::ButtonOpen => def(Icon::ExternalLink, IconTone::Brand, 15.0),
        IconSlot::ButtonOpenText => def(Icon::ExternalLink, IconTone::Text, 15.0),
        IconSlot::ButtonDelete => def(Icon::Trash, IconTone::Brand, 15.0),
        IconSlot::ButtonCopy => def(Icon::Copy, IconTone::Brand, 15.0),
        IconSlot::ButtonCopyText => def(Icon::Copy, IconTone::Text, 15.0),
        IconSlot::ButtonUndo => def(Icon::Undo, IconTone::Text, 15.0),
        IconSlot::ButtonRedo => def(Icon::Redo, IconTone::Text, 15.0),
        IconSlot::ButtonSave => def(Icon::Save, IconTone::Brand, 15.0),
        IconSlot::ButtonRefresh => def(Icon::Refresh, IconTone::Text, 15.0),
        IconSlot::ButtonScreenshotBrand => def(Icon::Camera, IconTone::Brand, 15.0),
        IconSlot::ButtonPinBrand => def(Icon::Pin, IconTone::Brand, 15.0),
        IconSlot::ButtonPinText => def(Icon::Pin, IconTone::Text, 15.0),
        IconSlot::ButtonRecordBrand => def(Icon::Video, IconTone::Brand, 15.0),
        IconSlot::ButtonRecordText => def(Icon::Video, IconTone::Text, 15.0),
        IconSlot::ButtonAwakeBrand => def(Icon::Coffee, IconTone::Brand, 15.0),
        IconSlot::ButtonAwakeText => def(Icon::Coffee, IconTone::Text, 15.0),
        IconSlot::ButtonSettingsText => def(Icon::Settings, IconTone::Text, 15.0),
        IconSlot::RowActionOpen => def(Icon::ExternalLink, IconTone::Secondary, 13.5),
        IconSlot::RowActionReveal => def(Icon::Folder, IconTone::Secondary, 13.5),
        IconSlot::RowActionCopy => def(Icon::Copy, IconTone::Secondary, 13.5),
        IconSlot::RowActionEdit => def(Icon::Text, IconTone::Secondary, 13.5),
        IconSlot::RowActionPin => def(Icon::Pin, IconTone::Accent, 13.5),
        IconSlot::RowActionDelete => def(Icon::Trash, IconTone::Danger, 13.5),
        IconSlot::RowActionTerminal => def(Icon::Command, IconTone::Secondary, 13.5),
        IconSlot::RowActionAdmin => def(Icon::Shield, IconTone::Secondary, 13.5),
        IconSlot::RowActionUninstall => def(Icon::Trash, IconTone::Danger, 13.5),
        IconSlot::RecognizeText => def(Icon::Scan, IconTone::Brand, 18.0),
        IconSlot::RecognizeQr => def(Icon::QrCode, IconTone::Brand, 18.0),
        IconSlot::RowDoc => def(Icon::Doc, IconTone::Doc, 16.0),
        IconSlot::RowImage => def(Icon::Image, IconTone::Image, 16.0),
        IconSlot::RowVideo => def(Icon::Video, IconTone::Video, 16.0),
        IconSlot::RowFolder => def(Icon::Folder, IconTone::Folder, 16.0),
        IconSlot::RowFile => def(Icon::File, IconTone::File, 16.0),
        IconSlot::RowCode => def(Icon::Code, IconTone::Code, 16.0),
        IconSlot::RowArchive => def(Icon::Archive, IconTone::Archive, 16.0),
        IconSlot::RowApp => def(Icon::App, IconTone::App, 16.0),
        IconSlot::RowCommand => def(Icon::Command, IconTone::Command, 16.0),
        IconSlot::RowBookmark => def(Icon::Bookmark, IconTone::Bookmark, 16.0),
        IconSlot::RowNote => def(Icon::Doc, IconTone::Note, 16.0),
        IconSlot::RowCalculator => def(Icon::Sparkles, IconTone::Calculator, 16.0),
        IconSlot::PreviewDoc => def(Icon::Doc, IconTone::Doc, 14.0),
        IconSlot::PreviewClose => def(Icon::Close, IconTone::Secondary, 12.0),
        IconSlot::ControlsSection => def(Icon::Sparkles, IconTone::Accent, 15.0),
        IconSlot::CheckboxCheck => def(Icon::Check, IconTone::Brand, 11.0),
        IconSlot::ToastCheck => def(Icon::Check, IconTone::Success, 14.0),
        IconSlot::ToastError => def(Icon::Info, IconTone::Danger, 14.0),
        IconSlot::SettingsBack => def(Icon::ArrowLeft, IconTone::Secondary, 15.0),
        IconSlot::SettingsThemeSystem => def(Icon::Sparkles, IconTone::Accent, 14.0),
        IconSlot::SettingsThemeDark => def(Icon::Moon, IconTone::Accent, 14.0),
        IconSlot::SettingsThemeLight => def(Icon::Sun, IconTone::Accent, 14.0),
        IconSlot::SettingsNavAppearance => def(Icon::Sun, IconTone::Accent, 15.0),
        IconSlot::SettingsNavLauncher => def(Icon::Sparkles, IconTone::Accent, 15.0),
        IconSlot::SettingsNavIndex => def(Icon::Database, IconTone::Accent, 15.0),
        IconSlot::SettingsNavCapture => def(Icon::Camera, IconTone::Accent, 15.0),
        IconSlot::SettingsNavVideo => def(Icon::Video, IconTone::Accent, 15.0),
        IconSlot::SettingsNavAwake => def(Icon::Coffee, IconTone::Accent, 15.0),
        IconSlot::SettingsNavPacks => def(Icon::Package, IconTone::Accent, 15.0),
        IconSlot::SettingsNavShortcuts => def(Icon::Keyboard, IconTone::Accent, 15.0),
        IconSlot::SettingsNavDrop => def(Icon::Send, IconTone::Accent, 15.0),
        IconSlot::SettingsNavAbout => def(Icon::Info, IconTone::Accent, 15.0),
        IconSlot::ButtonFolderBrand => def(Icon::Folder, IconTone::Brand, 15.0),
        IconSlot::ButtonFolderText => def(Icon::Folder, IconTone::Text, 15.0),
        IconSlot::ButtonSendText => def(Icon::Send, IconTone::Text, 15.0),
        IconSlot::ButtonPlusBrand => def(Icon::Plus, IconTone::Brand, 15.0),
        IconSlot::ButtonPlusText => def(Icon::Plus, IconTone::Text, 15.0),
        IconSlot::ButtonSaveBrand => def(Icon::Save, IconTone::Brand, 15.0),
        IconSlot::ButtonSaveText => def(Icon::Save, IconTone::Text, 15.0),
        IconSlot::ButtonRefreshBrand => def(Icon::Refresh, IconTone::Brand, 15.0),
        IconSlot::ButtonRefreshText => def(Icon::Refresh, IconTone::Text, 15.0),
        IconSlot::ButtonDownloadBrand => def(Icon::Download, IconTone::Brand, 15.0),
        IconSlot::ButtonDownloadText => def(Icon::Download, IconTone::Text, 15.0),
        IconSlot::ButtonTrashBrand => def(Icon::Trash, IconTone::Brand, 15.0),
        IconSlot::ButtonTrashText => def(Icon::Trash, IconTone::Text, 15.0),
        IconSlot::ButtonPlayBrand => def(Icon::Play, IconTone::Brand, 15.0),
        IconSlot::ButtonPlayText => def(Icon::Play, IconTone::Text, 15.0),
        IconSlot::ButtonStopBrand => def(Icon::Stop, IconTone::Brand, 15.0),
        IconSlot::ButtonStopText => def(Icon::Stop, IconTone::Text, 15.0),
        IconSlot::ButtonCloseBrand => def(Icon::Close, IconTone::Brand, 15.0),
        IconSlot::ButtonCloseText => def(Icon::Close, IconTone::Text, 15.0),
        IconSlot::ButtonVideoBrand => def(Icon::Video, IconTone::Brand, 15.0),
        IconSlot::ButtonVideoText => def(Icon::Video, IconTone::Text, 15.0),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    icon: Icon,
    px: u32,
    color: Color,
}

/// 图标位图缓存（单线程 UI 使用；一个窗口一个缓存即可）。
#[derive(Default)]
pub struct IconCache {
    bitmaps: HashMap<Key, ID2D1Bitmap>,
    bitmap_order: VecDeque<Key>,
    brand: HashMap<u32, ID2D1Bitmap>,
    shell: HashMap<String, Option<ID2D1Bitmap>>,
    shell_order: VecDeque<String>,
    /// 已投递后台线程但尚未上传为 D2D 位图的 Shell 图标键。
    shell_pending: HashSet<String>,
}

impl IconCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.bitmaps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bitmaps.is_empty()
    }

    pub fn clear(&mut self) {
        self.bitmaps.clear();
        self.bitmap_order.clear();
        self.brand.clear();
        self.shell.clear();
        self.shell_order.clear();
        self.shell_pending.clear();
    }

    /// 是否仍有 Shell 图标在后台提取，窗口循环据此在等待期间请求重绘。
    pub fn has_pending_shell_icons(&self) -> bool {
        !self.shell_pending.is_empty()
    }

    /// 收集后台线程已完成的 Shell 图标并上传为 D2D 位图；每帧开始时调用，
    /// 避免上一轮查询遗留的异步结果在模型切换后再也没有绘制调用去消费。
    pub fn poll_shell_icons(&mut self, rt: &ID2D1RenderTarget) {
        if self.shell_pending.is_empty() {
            return;
        }
        let pending: Vec<String> = self.shell_pending.iter().cloned().collect();
        for key in pending {
            let Some(result) = shell_icon::completed_shell_icon(&key) else {
                continue;
            };
            self.insert_shell_bitmap(rt, key.clone(), result);
            self.shell_pending.remove(&key);
        }
    }

    fn insert_shell_bitmap(
        &mut self,
        rt: &ID2D1RenderTarget,
        key: String,
        img: Option<shell_icon::ShellIcon>,
    ) {
        let bitmap = img.and_then(|img| {
            let bgra = rgba_to_premul_bgra(&img.rgba);
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            unsafe {
                rt.CreateBitmap(
                    D2D_SIZE_U { width: img.width, height: img.height },
                    Some(bgra.as_ptr() as *const core::ffi::c_void),
                    img.width * 4,
                    &props,
                )
            }
            .ok()
        });
        if let Some(evicted) = lru_touch(&mut self.shell_order, key.clone(), SHELL_ICON_CACHE_MAX) {
            self.shell.remove(&evicted);
        }
        self.shell.insert(key, bitmap);
    }

    /// 按物理像素尺寸光栅化并缓存图标位图；`color` 为预乘颜色，图标自身 alpha 再乘以颜色 alpha。
    pub fn bitmap_for(
        &mut self,
        rt: &ID2D1RenderTarget,
        icon: Icon,
        px: u32,
        color: Color,
    ) -> Option<ID2D1Bitmap> {
        let px = px.clamp(8, 512);
        let key = Key { icon, px, color };
        if let Some(b) = self.bitmaps.get(&key) {
            return Some(b.clone());
        }
        let src = craftools_icons::rasterize_with_stroke_width(icon, px, ICON_STROKE_WIDTH)?;
        if src.width != px || src.height != px {
            return None;
        }
        // 源位图为预乘白色 RGBA：rgb = a。着色到预乘 BGRA：
        // 目标直通 RGB = color 直通 RGB，alpha = src.a * color.a。
        let cr = (color.r as u32 * 255 / color.a.max(1) as u32).min(255);
        let cg = (color.g as u32 * 255 / color.a.max(1) as u32).min(255);
        let cb = (color.b as u32 * 255 / color.a.max(1) as u32).min(255);
        let mut bgra = Vec::with_capacity(src.rgba.len());
        for p in src.rgba.chunks_exact(4) {
            let a = p[3] as u32;
            let out_a = (a * color.a as u32 + 127) / 255;
            let out_b = (a * cb * color.a as u32 / 255 + 127) / 255;
            let out_g = (a * cg * color.a as u32 / 255 + 127) / 255;
            let out_r = (a * cr * color.a as u32 / 255 + 127) / 255;
            bgra.extend_from_slice(&[out_b as u8, out_g as u8, out_r as u8, out_a as u8]);
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U { width: px, height: px },
                Some(bgra.as_ptr() as *const core::ffi::c_void),
                px * 4,
                &props,
            )
        }
        .ok()?;
        if let Some(evicted) = lru_touch(&mut self.bitmap_order, key, ICON_BITMAP_CACHE_MAX) {
            self.bitmaps.remove(&evicted);
        }
        self.bitmaps.insert(key, bitmap.clone());
        Some(bitmap)
    }

    /// 在 (x, y) 处绘制 `size` DIP 见方的图标，`dpi` 为当前缩放系数。
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        rt: &ID2D1RenderTarget,
        icon: Icon,
        x: f32,
        y: f32,
        size: f32,
        color: Color,
        dpi: f32,
    ) {
        if size <= 0.0 || color.a == 0 {
            return;
        }
        let px = (size * dpi).round().max(8.0) as u32;
        let Some(bitmap) = self.bitmap_for(rt, icon, px, color) else {
            return;
        };
        let dst = D2D_RECT_F { left: x, top: y, right: x + size, bottom: y + size };
        unsafe {
            rt.DrawBitmap(&bitmap, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        }
    }

    /// 以矩形中心为锚绘制图标。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_centered(
        &mut self,
        rt: &ID2D1RenderTarget,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        color: Color,
        dpi: f32,
    ) {
        self.draw(rt, icon, cx - size * 0.5, cy - size * 0.5, size, color, dpi);
    }

    fn brand_bitmap_for(&mut self, rt: &ID2D1RenderTarget, frame_px: u32) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.brand.get(&frame_px) {
            return Some(b.clone());
        }
        let bytes = BRAND_FRAMES.iter().find(|(px, _)| *px == frame_px)?.1;
        let (w, h, rgba) = shell_icon::decode_png_rgba(bytes)?;
        let bgra = rgba_to_premul_bgra(&rgba);
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(bgra.as_ptr() as *const core::ffi::c_void),
                w * 4,
                &props,
            )
        }
        .ok()?;
        self.brand.insert(frame_px, bitmap.clone());
        Some(bitmap)
    }

    /// 绘制真实品牌 Logo（assets/icons/craftools-*.png，含 TopUtils 角标），按物理像素选帧。
    pub fn draw_brand_logo(
        &mut self,
        rt: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        size: f32,
        dpi: f32,
    ) -> bool {
        if size <= 0.0 {
            return false;
        }
        let target_px = (size * dpi).round().max(1.0) as u32;
        let frame_px = pick_brand_frame_px(target_px as f32);
        let Some(bitmap) = self.brand_bitmap_for(rt, frame_px) else {
            return false;
        };
        let half = size * 0.5;
        let dst = D2D_RECT_F { left: cx - half, top: cy - half, right: cx + half, bottom: cy + half };
        unsafe {
            rt.DrawBitmap(&bitmap, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        }
        true
    }

    fn shell_bitmap_for(
        &mut self,
        rt: &ID2D1RenderTarget,
        icon: &ShellIconRef,
    ) -> Option<ID2D1Bitmap> {
        let key = shell_icon::icon_key(Path::new(&icon.path), icon.is_dir, icon.is_app);
        if self.shell.contains_key(&key) {
            let _ = lru_touch(&mut self.shell_order, key.clone(), SHELL_ICON_CACHE_MAX);
            return self.shell.get(&key).and_then(|b| b.clone());
        }
        // 不在 UI 线程同步调用 Shell：先投递到后台工作线程并回退 SVG，等结果就绪后下一帧再上传。
        if self.shell_pending.insert(key.clone()) {
            shell_icon::request_shell_icon(&key, Path::new(&icon.path), icon.is_dir, icon.is_app);
        }
        self.poll_shell_icons(rt);
        if self.shell.contains_key(&key) {
            let _ = lru_touch(&mut self.shell_order, key.clone(), SHELL_ICON_CACHE_MAX);
        }
        self.shell.get(&key).and_then(|b| b.clone())
    }

    /// 绘制系统 Shell 图标；提取失败返回 false，调用方据此回退到内置 SVG 图标。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_shell_icon(
        &mut self,
        rt: &ID2D1RenderTarget,
        icon: &ShellIconRef,
        cx: f32,
        cy: f32,
        size: f32,
        _dpi: f32,
    ) -> bool {
        if size <= 0.0 {
            return false;
        }
        let Some(bitmap) = self.shell_bitmap_for(rt, icon) else {
            return false;
        };
        let half = size * 0.5;
        let dst = D2D_RECT_F { left: cx - half, top: cy - half, right: cx + half, bottom: cy + half };
        unsafe {
            rt.DrawBitmap(&bitmap, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        }
        true
    }

    /// 按统一图标定义绘制：尺寸、缩放与颜色全部取自 `icon_def(slot)`，调用处只给锚点。
    pub fn draw_slot(
        &mut self,
        rt: &ID2D1RenderTarget,
        slot: IconSlot,
        cx: f32,
        cy: f32,
        p: &Palette,
        dpi: f32,
    ) {
        let d = icon_def(slot);
        let size = d.draw_size();
        let color = d.color(p);
        self.draw_centered(rt, d.icon, cx, cy, size, color, dpi);
    }
}

/// 直通 RGBA 转 D2D 预乘 BGRA（透明像素 RGB 清零，避免边缘发黑/发白）。
fn rgba_to_premul_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        let a = p[3] as u32;
        let b = (p[2] as u32 * a + 127) / 255;
        let g = (p[1] as u32 * a + 127) / 255;
        let r = (p[0] as u32 * a + 127) / 255;
        out.extend_from_slice(&[b as u8, g as u8, r as u8, p[3]]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registered_icon_slot_has_positive_size_and_scale() {
        // 覆盖全部变体，防止新增位置忘记登记尺寸/缩放。
        let slots = [
            IconSlot::BrandLogo,
            IconSlot::TopCapture,
            IconSlot::TopThemeDark,
            IconSlot::TopThemeLight,
            IconSlot::TopSettings,
            IconSlot::TopClose,
            IconSlot::TopLiquid,
            IconSlot::SearchChip,
            IconSlot::SearchClear,
            IconSlot::PillAllActive,
            IconSlot::PillAll,
            IconSlot::PillFile,
            IconSlot::PillApp,
            IconSlot::PillCommand,
            IconSlot::PillBookmark,
            IconSlot::ButtonSettings,
            IconSlot::ButtonOpen,
            IconSlot::ButtonOpenText,
            IconSlot::ButtonDelete,
            IconSlot::ButtonCopy,
            IconSlot::ButtonCopyText,
            IconSlot::ButtonUndo,
            IconSlot::ButtonRedo,
            IconSlot::ButtonSave,
            IconSlot::ButtonRefresh,
            IconSlot::RecognizeText,
            IconSlot::RecognizeQr,
            IconSlot::RowDoc,
            IconSlot::RowImage,
            IconSlot::RowVideo,
            IconSlot::PreviewDoc,
            IconSlot::PreviewClose,
            IconSlot::ControlsSection,
            IconSlot::CheckboxCheck,
            IconSlot::ToastCheck,
        ];
        for slot in slots {
            let d = icon_def(slot);
            assert!(d.size > 0.0 && d.scale > 0.0, "{slot:?} 尺寸/缩放必须为正: {d:?}");
            assert_eq!(d.draw_size(), d.size * d.scale);
            assert!(!d.icon.svg().is_empty(), "{slot:?} 缺少 SVG");
        }
    }

    #[test]
    fn icon_tone_resolves_to_theme_palette_colors() {
        let dark = Palette::dark();
        let light = Palette::light();
        assert_eq!(icon_def(IconSlot::BrandLogo).color(&dark), dark.accent_text);
        assert_eq!(icon_def(IconSlot::SearchChip).color(&light), light.accent);
        assert_eq!(icon_def(IconSlot::RowDoc).color(&dark), dark.icon_doc);
        assert_eq!(icon_def(IconSlot::RowImage).color(&light), light.icon_image);
        assert_eq!(icon_def(IconSlot::RowVideo).color(&dark), dark.icon_video);
        assert_eq!(icon_def(IconSlot::ToastCheck).color(&light), light.success);
    }

    #[test]
    fn brand_logo_frames_decode_and_match_their_declared_sizes() {
        for &(px, bytes) in BRAND_FRAMES {
            let (w, h, rgba) = shell_icon::decode_png_rgba(bytes)
                .unwrap_or_else(|| panic!("brand frame {px} should decode"));
            assert_eq!((w, h), (px, px));
            assert_eq!(rgba.len(), (px * px * 4) as usize);
            assert!(rgba.chunks_exact(4).any(|p| p[3] > 0), "brand frame {px} is blank");
        }
        assert_eq!(pick_brand_frame_px(17.0), 16);
        assert_eq!(pick_brand_frame_px(21.0), 20);
        assert_eq!(pick_brand_frame_px(26.0), 24);
        assert_eq!(pick_brand_frame_px(40.0), 40);
        assert_eq!(pick_brand_frame_px(60.0), 64);
    }

    #[test]
    fn shell_icon_cache_evicts_least_recently_used_entries_beyond_cap() {
        let mut order = VecDeque::new();
        assert_eq!(lru_touch(&mut order, "a".to_string(), 2), None);
        assert_eq!(lru_touch(&mut order, "b".to_string(), 2), None);
        assert_eq!(lru_touch(&mut order, "a".to_string(), 2), None);
        assert_eq!(lru_touch(&mut order, "c".to_string(), 2), Some("b".to_string()));
        assert_eq!(order.len(), 2);
    }

    #[test]
    fn rgba_to_premul_bgra_premultiplies_channels_and_swaps_order() {
        let out = rgba_to_premul_bgra(&[200, 100, 50, 128, 10, 20, 30, 0]);
        assert_eq!(&out[0..4], &[25, 50, 100, 128]);
        assert_eq!(&out[4..8], &[0, 0, 0, 0]);
    }

    #[test]
    fn scaling_changes_draw_size_proportionally() {
        let mut d = icon_def(IconSlot::SearchChip);
        d.scale = 1.5;
        assert_eq!(d.draw_size(), 24.0);
        d.scale = 0.5;
        assert_eq!(d.draw_size(), 8.0);
    }
}
