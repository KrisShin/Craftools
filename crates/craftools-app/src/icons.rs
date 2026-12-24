//! egui 侧 SVG 图标缓存与按钮构造辅助。

use eframe::egui;
use std::collections::HashMap;
use std::path::Path;
use craftools_icons::Icon;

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
fn pick_brand_frame_px(target_px: f32) -> u32 {
    let target = target_px.max(1.0);
    BRAND_FRAMES
        .iter()
        .min_by_key(|(px, _)| ((*px as f32 - target).abs() * 1000.0) as u32)
        .map(|(px, _)| *px)
        .unwrap_or(64)
}

/// 图标纹理缓存：首次使用时把内置 SVG 光栅化为 64px 预乘白色纹理并复用。
pub struct IconCache {
    textures: HashMap<Icon, egui::TextureHandle>,
    shell: HashMap<String, Option<egui::TextureHandle>>,
    brand: HashMap<u32, egui::TextureHandle>,
}

impl IconCache {
    pub fn new() -> Self {
        Self {
            textures: HashMap::new(),
            shell: HashMap::new(),
            brand: HashMap::new(),
        }
    }

    /// 品牌应用图标（含 TopUtils 角标）：按目标物理像素挑选最接近的低/中分辨率帧并缓存，
    /// 小尺寸（顶栏 17px）不会因高分辨率缩放而发糊。
    pub fn brand_logo(&mut self, ctx: &egui::Context, size: f32) -> Option<egui::Image<'static>> {
        let target_px = size * ctx.pixels_per_point();
        let frame_px = pick_brand_frame_px(target_px);
        let id = match self.brand.entry(frame_px) {
            std::collections::hash_map::Entry::Occupied(e) => e.get().id(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let bytes = BRAND_FRAMES
                    .iter()
                    .find(|(px, _)| *px == frame_px)
                    .map(|(_, bytes)| *bytes)?;
                let img = image::load_from_memory(bytes).ok()?.to_rgba8();
                let (w, h) = img.dimensions();
                let color = egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    img.as_raw(),
                );
                let handle = ctx.load_texture(
                    format!("craftools-brand-logo-{frame_px}"),
                    color,
                    egui::TextureOptions::LINEAR,
                );
                e.insert(handle).id()
            }
        };
        Some(
            egui::Image::new(egui::load::SizedTexture::new(id, egui::vec2(size, size)))
                .fit_to_exact_size(egui::vec2(size, size)),
        )
    }

    fn texture_id(&mut self, ctx: &egui::Context, icon: Icon) -> egui::TextureId {
        if let Some(t) = self.textures.get(&icon) {
            return t.id();
        }
        let bmp = craftools_icons::rasterize(icon, 64).unwrap_or(craftools_icons::Bitmap {
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 0],
        });
        let image = egui::ColorImage::from_rgba_premultiplied(
            [bmp.width as usize, bmp.height as usize],
            &bmp.rgba,
        );
        let handle = ctx.load_texture(
            format!("craftools-icon:{}", icon.name()),
            image,
            egui::TextureOptions::LINEAR,
        );
        let id = handle.id();
        self.textures.insert(icon, handle);
        id
    }

    /// 白色图标（未着色；可用于跟随按钮文字颜色的 `Button`）。
    pub fn image(&mut self, ctx: &egui::Context, icon: Icon, size: f32) -> egui::Image<'static> {
        let id = self.texture_id(ctx, icon);
        egui::Image::new(egui::load::SizedTexture::new(
            id,
            egui::vec2(size, size),
        ))
        .fit_to_exact_size(egui::vec2(size, size))
    }

    /// 指定颜色的图标。
    pub fn image_tinted(
        &mut self,
        ctx: &egui::Context,
        icon: Icon,
        size: f32,
        color: egui::Color32,
    ) -> egui::Image<'static> {
        self.image(ctx, icon, size).tint(color)
    }

    /// 系统 Shell 图标（文件默认应用图标 / 应用快捷方式图标）；首次加载后按扩展名或
    /// 应用路径缓存，失败时返回 None 由调用方回退到内置 SVG 图标。
    pub fn shell_texture(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        is_dir: bool,
        is_app: bool,
    ) -> Option<egui::TextureId> {
        let key = crate::shell_icons::icon_key(path, is_dir, is_app);
        if let Some(existing) = self.shell.get(&key) {
            return existing.as_ref().map(|t| t.id());
        }
        let loaded = crate::shell_icons::load_shell_icon(path, is_dir, is_app).map(|img| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [img.size as usize, img.size as usize],
                &img.rgba,
            );
            ctx.load_texture(
                format!("craftools-shell:{key}"),
                image,
                egui::TextureOptions::LINEAR,
            )
        });
        let id = loaded.as_ref().map(|t| t.id());
        self.shell.insert(key, loaded);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_logo_picks_frame_matching_rendered_pixel_size() {
        assert_eq!(pick_brand_frame_px(17.0), 16);
        assert_eq!(pick_brand_frame_px(21.0), 20);
        assert_eq!(pick_brand_frame_px(26.0), 24);
        assert_eq!(pick_brand_frame_px(40.0), 40);
        assert_eq!(pick_brand_frame_px(60.0), 64);
    }
}
