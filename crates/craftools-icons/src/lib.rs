//! craftools-icons — 内置单色 SVG 图标集（24×24 viewBox，白色描边/填充、透明背景）。
//!
//! 图标源文件位于 `icons/*.svg`，通过 `include_str!` 编译进二进制；运行时用 `resvg`
//! 光栅化为预乘 RGBA，由调用方按目标颜色着色（egui 用 `.tint()`，GDI 用 `tint_bgra`）。

/// 光栅化后的图标位图（预乘 RGBA，白色字形）。
#[derive(Clone, Debug)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// 预乘 RGBA：白色描边 → `(a, a, a, a)`。
    pub rgba: Vec<u8>,
}

impl Bitmap {
    /// 按指定颜色着色并转换为 BGRA 预乘像素（供 GDI `AlphaBlend` 的 32bpp DIB 使用）。
    pub fn tint_bgra(&self, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.rgba.len());
        for px in self.rgba.chunks_exact(4) {
            let a = px[3] as u32;
            out.push(((px[2] as u32 * b as u32 * a + 127) / 65025) as u8);
            out.push(((px[1] as u32 * g as u32 * a + 127) / 65025) as u8);
            out.push(((px[0] as u32 * r as u32 * a + 127) / 65025) as u8);
            out.push(a as u8);
        }
        out
    }
}

/// 内置图标枚举。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Settings,
    Close,
    ArrowLeft,
    Plus,
    Trash,
    Save,
    Refresh,
    Download,
    ExternalLink,
    Search,
    Folder,
    File,
    Camera,
    Package,
    Database,
    Keyboard,
    Info,
    Check,
    Coffee,
    Rect,
    Arrow,
    Circle,
    Pen,
    Text,
    Scan,
    Undo,
    Redo,
    Copy,
    Pin,
    Image,
    Video,
    Archive,
    Code,
    Doc,
    App,
    Command,
    Bookmark,
    Sun,
    Moon,
    Play,
    Stop,
    Filter,
    Clock,
    ChevronRight,
    Sparkles,
    Pause,
    Mic,
    Volume,
    Mouse,
    LongScreenshot,
    QrCode,
    Send,
    Mosaic,
    Number,
    Eyedropper,
    Shield,
}

impl Icon {
    /// 全部图标（用于测试与资源检查）。
    pub const ALL: &'static [Icon] = &[
        Icon::Settings,
        Icon::Close,
        Icon::ArrowLeft,
        Icon::Plus,
        Icon::Trash,
        Icon::Save,
        Icon::Refresh,
        Icon::Download,
        Icon::ExternalLink,
        Icon::Search,
        Icon::Folder,
        Icon::File,
        Icon::Camera,
        Icon::Package,
        Icon::Database,
        Icon::Keyboard,
        Icon::Info,
        Icon::Check,
        Icon::Coffee,
        Icon::Rect,
        Icon::Arrow,
        Icon::Circle,
        Icon::Pen,
        Icon::Text,
        Icon::Scan,
        Icon::Undo,
        Icon::Redo,
        Icon::Copy,
        Icon::Pin,
        Icon::Image,
        Icon::Video,
        Icon::Archive,
        Icon::Code,
        Icon::Doc,
        Icon::App,
        Icon::Command,
        Icon::Bookmark,
        Icon::Sun,
        Icon::Moon,
        Icon::Play,
        Icon::Stop,
        Icon::Filter,
        Icon::Clock,
        Icon::ChevronRight,
        Icon::Sparkles,
        Icon::Pause,
        Icon::Mic,
        Icon::Volume,
        Icon::Mouse,
        Icon::LongScreenshot,
        Icon::QrCode,
        Icon::Send,
        Icon::Mosaic,
        Icon::Number,
        Icon::Eyedropper,
        Icon::Shield,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Icon::Settings => "settings",
            Icon::Close => "close",
            Icon::ArrowLeft => "arrow-left",
            Icon::Plus => "plus",
            Icon::Trash => "trash",
            Icon::Save => "save",
            Icon::Refresh => "refresh",
            Icon::Download => "download",
            Icon::ExternalLink => "external-link",
            Icon::Search => "search",
            Icon::Folder => "folder",
            Icon::File => "file",
            Icon::Camera => "camera",
            Icon::Package => "package",
            Icon::Database => "database",
            Icon::Keyboard => "keyboard",
            Icon::Info => "info",
            Icon::Check => "check",
            Icon::Coffee => "coffee",
            Icon::Rect => "rect",
            Icon::Arrow => "arrow",
            Icon::Circle => "circle",
            Icon::Pen => "pen",
            Icon::Text => "text",
            Icon::Scan => "scan",
            Icon::Undo => "undo",
            Icon::Redo => "redo",
            Icon::Copy => "copy",
            Icon::Pin => "pin",
            Icon::Image => "image",
            Icon::Video => "video",
            Icon::Archive => "archive",
            Icon::Code => "code",
            Icon::Doc => "doc",
            Icon::App => "app",
            Icon::Command => "command",
            Icon::Bookmark => "bookmark",
            Icon::Sun => "sun",
            Icon::Moon => "moon",
            Icon::Play => "play",
            Icon::Stop => "stop",
            Icon::Filter => "filter",
            Icon::Clock => "clock",
            Icon::ChevronRight => "chevron-right",
            Icon::Sparkles => "sparkles",
            Icon::Pause => "pause",
            Icon::Mic => "mic",
            Icon::Volume => "volume",
            Icon::Mouse => "mouse",
            Icon::LongScreenshot => "long-screenshot",
            Icon::QrCode => "qr-code",
            Icon::Send => "send",
            Icon::Mosaic => "mosaic",
            Icon::Number => "number",
            Icon::Eyedropper => "eyedropper",
            Icon::Shield => "shield",
        }
    }

    /// 原始 SVG 文本。
    pub fn svg(self) -> &'static str {
        match self {
            Icon::Settings => include_str!("../icons/settings.svg"),
            Icon::Close => include_str!("../icons/close.svg"),
            Icon::ArrowLeft => include_str!("../icons/arrow-left.svg"),
            Icon::Plus => include_str!("../icons/plus.svg"),
            Icon::Trash => include_str!("../icons/trash.svg"),
            Icon::Save => include_str!("../icons/save.svg"),
            Icon::Refresh => include_str!("../icons/refresh.svg"),
            Icon::Download => include_str!("../icons/download.svg"),
            Icon::ExternalLink => include_str!("../icons/external-link.svg"),
            Icon::Search => include_str!("../icons/search.svg"),
            Icon::Folder => include_str!("../icons/folder.svg"),
            Icon::File => include_str!("../icons/file.svg"),
            Icon::Camera => include_str!("../icons/camera.svg"),
            Icon::Package => include_str!("../icons/package.svg"),
            Icon::Database => include_str!("../icons/database.svg"),
            Icon::Keyboard => include_str!("../icons/keyboard.svg"),
            Icon::Info => include_str!("../icons/info.svg"),
            Icon::Check => include_str!("../icons/check.svg"),
            Icon::Coffee => include_str!("../icons/coffee.svg"),
            Icon::Rect => include_str!("../icons/rect.svg"),
            Icon::Arrow => include_str!("../icons/arrow.svg"),
            Icon::Circle => include_str!("../icons/circle.svg"),
            Icon::Pen => include_str!("../icons/pen.svg"),
            Icon::Text => include_str!("../icons/text.svg"),
            Icon::Scan => include_str!("../icons/scan.svg"),
            Icon::Undo => include_str!("../icons/undo.svg"),
            Icon::Redo => include_str!("../icons/redo.svg"),
            Icon::Copy => include_str!("../icons/copy.svg"),
            Icon::Pin => include_str!("../icons/pin.svg"),
            Icon::Image => include_str!("../icons/image.svg"),
            Icon::Video => include_str!("../icons/video.svg"),
            Icon::Archive => include_str!("../icons/archive.svg"),
            Icon::Code => include_str!("../icons/code.svg"),
            Icon::Doc => include_str!("../icons/doc.svg"),
            Icon::App => include_str!("../icons/app.svg"),
            Icon::Command => include_str!("../icons/command.svg"),
            Icon::Bookmark => include_str!("../icons/bookmark.svg"),
            Icon::Sun => include_str!("../icons/sun.svg"),
            Icon::Moon => include_str!("../icons/moon.svg"),
            Icon::Play => include_str!("../icons/play.svg"),
            Icon::Stop => include_str!("../icons/stop.svg"),
            Icon::Filter => include_str!("../icons/filter.svg"),
            Icon::Clock => include_str!("../icons/clock.svg"),
            Icon::ChevronRight => include_str!("../icons/chevron-right.svg"),
            Icon::Sparkles => include_str!("../icons/sparkles.svg"),
            Icon::Pause => include_str!("../icons/pause.svg"),
            Icon::Mic => include_str!("../icons/mic.svg"),
            Icon::Volume => include_str!("../icons/volume.svg"),
            Icon::Mouse => include_str!("../icons/mouse.svg"),
            Icon::LongScreenshot => include_str!("../icons/long-screenshot.svg"),
            Icon::QrCode => include_str!("../icons/qr-code.svg"),
            Icon::Send => include_str!("../icons/send.svg"),
            Icon::Mosaic => include_str!("../icons/mosaic.svg"),
            Icon::Number => include_str!("../icons/number.svg"),
            Icon::Eyedropper => include_str!("../icons/eyedropper.svg"),
            Icon::Shield => include_str!("../icons/shield.svg"),
        }
    }
}

/// 把指定图标光栅化为 `size × size` 像素（预乘 RGBA，白色字形）。
pub fn rasterize(icon: Icon, size: u32) -> Option<Bitmap> {
    rasterize_svg(icon.svg(), size)
}

/// 按指定描边宽度（24×24 viewBox 单位，原始为 2）光栅化图标。
/// 小尺寸 GDI 工具条上细线抗锯齿后显得发虚，截图工具条用它加粗描边提高辨识度。
pub fn rasterize_with_stroke_width(icon: Icon, size: u32, stroke_width: f32) -> Option<Bitmap> {
    if !(0.1..=8.0).contains(&stroke_width) || !stroke_width.is_finite() {
        return None;
    }
    let svg = icon
        .svg()
        .replace("stroke-width=\"2\"", &format!("stroke-width=\"{stroke_width:.2}\""));
    rasterize_svg(&svg, size)
}

fn rasterize_svg(svg: &str, size: u32) -> Option<Bitmap> {
    if size == 0 {
        return None;
    }
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    let w = tree.size().width();
    let h = tree.size().height();
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let scale = (size as f32 / w).min(size as f32 / h);
    let dx = (size as f32 - w * scale) * 0.5;
    let dy = (size as f32 - h * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(Bitmap {
        width: size,
        height: size,
        rgba: pixmap.take(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_icons_rasterize() {
        for &icon in Icon::ALL {
            let bmp = rasterize(icon, 32).unwrap_or_else(|| panic!("icon {} failed", icon.name()));
            assert_eq!(bmp.width, 32);
            assert_eq!(bmp.height, 32);
            assert_eq!(bmp.rgba.len(), 32 * 32 * 4);
            let visible = bmp.rgba.chunks_exact(4).filter(|p| p[3] > 0).count();
            assert!(
                visible > 8,
                "icon {} produced too few visible pixels ({visible})",
                icon.name()
            );
            // 白色预乘：rgb 应等于 alpha
            for px in bmp.rgba.chunks_exact(4) {
                assert!(px[0] == px[3] && px[1] == px[3] && px[2] == px[3]);
            }
        }
    }

    #[test]
    fn thicker_stroke_increases_icon_coverage() {
        for &icon in Icon::ALL {
            let normal = rasterize(icon, 24).expect("normal rasterize");
            let bold =
                rasterize_with_stroke_width(icon, 24, 2.8).expect("bold rasterize");
            let coverage = |b: &Bitmap| {
                b.rgba.as_chunks::<4>().0.iter().map(|p| p[3] as u64).sum::<u64>()
            };
            assert!(
                coverage(&bold) > coverage(&normal),
                "icon {} should have more ink when stroke is thicker",
                icon.name()
            );
        }
        assert!(rasterize_with_stroke_width(Icon::Rect, 24, f32::NAN).is_none());
    }

    #[test]
    fn tint_bgra_multiplies_color() {
        let bmp = Bitmap {
            width: 1,
            height: 2,
            rgba: vec![255, 255, 255, 255, 128, 128, 128, 128],
        };
        let out = bmp.tint_bgra(0, 128, 255);
        // 像素 0：不透明 → BGRA = (255, 128, 0, 255)
        assert_eq!(&out[0..4], &[255, 128, 0, 255]);
        // 像素 1：50% 透明且预乘 → B=64, G=32, R=0, A=128
        assert_eq!(out[4], 64);
        assert_eq!(out[5], 32);
        assert_eq!(out[6], 0);
        assert_eq!(out[7], 128);
    }
}
