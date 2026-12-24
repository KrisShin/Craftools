//! egui 侧 SVG 图标缓存与按钮构造辅助。

use eframe::egui;
use std::collections::HashMap;
use std::path::Path;
use craftools_icons::Icon;

/// 图标纹理缓存：首次使用时把内置 SVG 光栅化为 64px 预乘白色纹理并复用。
pub struct IconCache {
    textures: HashMap<Icon, egui::TextureHandle>,
    shell: HashMap<String, Option<egui::TextureHandle>>,
    brand: Option<egui::TextureHandle>,
}

impl IconCache {
    pub fn new() -> Self {
        Self {
            textures: HashMap::new(),
            shell: HashMap::new(),
            brand: None,
        }
    }

    /// 品牌应用图标（含 TopUtils 角标的 64px PNG，嵌入在可执行文件内）。
    pub fn brand_logo(&mut self, ctx: &egui::Context, size: f32) -> Option<egui::Image<'static>> {
        if self.brand.is_none() {
            let bytes = include_bytes!("../../../assets/icons/craftools-64.png");
            let img = image::load_from_memory(bytes).ok()?.to_rgba8();
            let (w, h) = img.dimensions();
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [w as usize, h as usize],
                img.as_raw(),
            );
            self.brand = Some(ctx.load_texture(
                "craftools-brand-logo",
                color,
                egui::TextureOptions::LINEAR,
            ));
        }
        let id = self.brand.as_ref()?.id();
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


