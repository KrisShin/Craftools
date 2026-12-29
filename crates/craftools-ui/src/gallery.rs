//! 阶段 1 样式画廊：用 `craftools-ui` 基础绘制原语复刻 egui 金样画廊的版式与材质，
//! 同时补充 9 种玻璃材质样本条，作为 D2D 前端与现有 egui 画廊的视觉对照页。
//!
//! 取舍：
//! - 布局按 egui 画廊的测量值手工摆放（顶部栏、分类胶囊、搜索框与按钮、结果列表、悬浮预览、
//!   交互控件、底部状态栏、Toast），不引入布局引擎；阶段 2 控件层会替换掉这些硬编码坐标。
//! - 离屏快照先画与 egui 金样相同的模拟壁纸再叠玻璃，保证透光度/文字可读性可逐像素对照；
//!   真机窗口模式下不画壁纸，让 DWM 亚克力或桌面直接透出玻璃后面。
//! - 文本统一使用 Microsoft YaHei UI（与 egui 字体配置一致），字重 400/600/700 对应常规、
//!   强调与标题；“Craftools”等极短文本直接沿用 egui 的排版坐标而非依赖控件测量。

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, DWRITE_FONT_WEIGHT, DWRITE_TEXT_METRICS,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::color::Color;
use crate::draw;
use crate::gfx::Canvas;
use crate::glass;
use crate::icon::{icon_def, IconCache, IconSlot};
use crate::material::Material;
use crate::palette::Palette;
use crate::tokens;

/// 与 egui `render.rs::wallpaper` 同公式的模拟壁纸（预乘 BGRA，不透明）。
pub fn wallpaper_bgra(width_px: u32, height_px: u32) -> Vec<u8> {
    let w = width_px.max(1) as usize;
    let h = height_px.max(1) as usize;
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let u = x as f32 / w as f32;
            let v = y as f32 / h as f32;
            let mut r = 26.0 + 70.0 * u + 40.0 * (1.0 - v);
            let mut g = 44.0 + 80.0 * (1.0 - u) + 30.0 * v;
            let mut b = 90.0 + 100.0 * v + 30.0 * u;
            let d1 = ((u - 0.78).powi(2) + (v - 0.24).powi(2)).sqrt();
            if d1 < 0.28 {
                let k = (1.0 - d1 / 0.28).powi(2);
                r += 190.0 * k;
                g += 120.0 * k;
                b -= 30.0 * k;
            }
            let d2 = ((u - 0.18).powi(2) + (v - 0.82).powi(2)).sqrt();
            if d2 < 0.3 {
                let k = (1.0 - d2 / 0.3).powi(2);
                g += 150.0 * k;
                b += 170.0 * k;
            }
            out.extend_from_slice(&[
                b.clamp(0.0, 255.0) as u8,
                g.clamp(0.0, 255.0) as u8,
                r.clamp(0.0, 255.0) as u8,
                255,
            ]);
        }
    }
    out
}

fn short_material_name(m: Material) -> &'static str {
    match m {
        Material::Window => "Window",
        Material::Panel => "Panel",
        Material::Floating => "Floating",
        Material::Accent => "Accent",
        Material::Control => "Control",
        Material::ControlHover => "Hover",
        Material::ControlActive => "Active",
        Material::Recessed => "Recessed",
        Material::Danger => "Danger",
    }
}

struct TextKit {
    f10_5: IDWriteTextFormat,
    f11: IDWriteTextFormat,
    f11_5: IDWriteTextFormat,
    f12_5: IDWriteTextFormat,
    f13b: IDWriteTextFormat,
    f15b: IDWriteTextFormat,
    f16: IDWriteTextFormat,
    r11: IDWriteTextFormat,
    r11_5: IDWriteTextFormat,
    c9_5: IDWriteTextFormat,
    f12_5s: IDWriteTextFormat,
}

impl TextKit {
    fn new(dw: &IDWriteFactory) -> Option<Self> {
        let semi = DWRITE_FONT_WEIGHT(600);
        let leading = |s: f32, w: DWRITE_FONT_WEIGHT| draw::format_leading(dw, s, w).ok();
        let trailing = |s: f32, w: DWRITE_FONT_WEIGHT| draw::format_trailing(dw, s, w).ok();
        let center = |s: f32, w: DWRITE_FONT_WEIGHT| draw::format_center(dw, s, w).ok();
        Some(Self {
            f10_5: leading(10.5, DWRITE_FONT_WEIGHT(400))?,
            f11: leading(11.0, DWRITE_FONT_WEIGHT(400))?,
            f11_5: leading(11.5, DWRITE_FONT_WEIGHT(400))?,
            f12_5: leading(12.5, DWRITE_FONT_WEIGHT(400))?,
            f13b: leading(13.0, semi)?,
            f15b: leading(15.0, semi)?,
            f16: leading(16.0, DWRITE_FONT_WEIGHT(400))?,
            r11: trailing(11.0, DWRITE_FONT_WEIGHT(400))?,
            r11_5: trailing(11.5, DWRITE_FONT_WEIGHT(400))?,
            c9_5: center(9.5, DWRITE_FONT_WEIGHT(500))?,
            f12_5s: leading(12.5, semi)?,
        })
    }
}

struct G<'a> {
    rt: &'a ID2D1RenderTarget,
    dw: &'a IDWriteFactory,
    dpi: f32,
    tk: TextKit,
}

impl G<'_> {
    fn measure(&self, fmt: &IDWriteTextFormat, text: &str) -> f32 {
        let units: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dw.CreateTextLayout(&units, fmt, 2000.0, 200.0) else {
                return 0.0;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_ok() {
                m.widthIncludingTrailingWhitespace
            } else {
                0.0
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn text(&self, text: &str, fmt: &IDWriteTextFormat, x: f32, y: f32, w: f32, h: f32, color: Color) {
        draw::draw_text(self.rt, text, fmt, draw::rect(x, y, x + w, y + h), color);
    }

    /// 在 [y, y+h] 行内按字号估算垂直居中后的文本顶边。
    fn vtop(y: f32, h: f32, size: f32) -> f32 {
        y + ((h - size * 1.32) * 0.5).max(0.0)
    }

    unsafe fn rounded(&self, l: f32, t: f32, r: f32, b: f32, radius: f32, color: Color) {
        let rr = draw::rounded_rect(l, t, r, b, radius);
        draw::fill_rounded(self.rt, &rr, color);
    }

    unsafe fn glass_rect(&self, l: f32, t: f32, r: f32, b: f32, radius: f32, spec: &crate::MaterialSpec) {
        glass::draw_glass_rect(self.rt, l, t, r, b, radius, spec);
    }

    unsafe fn icon(&self, icons: &mut IconCache, slot: IconSlot, cx: f32, cy: f32, p: &Palette) {
        icons.draw_slot(self.rt, slot, cx, cy, p, self.dpi);
    }

    unsafe fn brand_logo(&self, icons: &mut IconCache, cx: f32, cy: f32, size: f32) {
        icons.draw_brand_logo(self.rt, cx, cy, size, self.dpi);
    }

    /// 胶囊徽章，返回占用宽度（高 22）。
    #[allow(clippy::too_many_arguments)]
    unsafe fn badge(&self, text: &str, x: f32, y: f32, fg: Color, bg: Color) -> f32 {
        let tw = self.measure(&self.tk.f11, text);
        let w = tw + 18.0;
        self.rounded(x, y, x + w, y + 22.0, 7.0, bg);
        let ty = Self::vtop(y, 22.0, 11.0);
        self.text(text, &self.tk.f11, x + 9.0, ty, tw + 4.0, 16.0, fg);
        w
    }

    unsafe fn icon_button(&self, icons: &mut IconCache, cx: f32, cy: f32, slot: IconSlot, p: &Palette) {
        let l = cx - 14.0;
        let t = cy - 14.0;
        self.glass_rect(l, t, l + 28.0, t + 28.0, 9.0, &p.glass.control);
        self.icon(icons, slot, cx, cy, p);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn pill(
        &self,
        icons: &mut IconCache,
        x: f32,
        y: f32,
        h: f32,
        icon: Option<IconSlot>,
        label: &str,
        active: bool,
        p: &Palette,
    ) -> f32 {
        let tw = self.measure(&self.tk.f12_5, label);
        let ic_size = icon.map(|s| icon_def(s).draw_size()).unwrap_or(0.0);
        let iw = if icon.is_some() { ic_size + 5.0 } else { 0.0 };
        let w = tw + iw + 24.0;
        let spec = if active { &p.glass.control_active } else { &p.glass.control };
        self.glass_rect(x, y, x + w, y + h, h * 0.5, spec);
        let fg = if active { p.selection_text } else { p.text_secondary };
        let mut tx = x + 12.0;
        if let Some(slot) = icon {
            self.icon(icons, slot, tx + ic_size * 0.5, y + h * 0.5, p);
            tx += ic_size + 5.0;
        }
        let ty = Self::vtop(y, h, 12.5);
        self.text(label, &self.tk.f12_5, tx, ty, tw + 6.0, 18.0, fg);
        w
    }

    /// 带可选图标与材质的按钮，返回占用宽度。
    #[allow(clippy::too_many_arguments)]
    unsafe fn button(
        &self,
        icons: &mut IconCache,
        x: f32,
        y: f32,
        h: f32,
        icon: Option<IconSlot>,
        label: &str,
        spec: Option<&crate::MaterialSpec>,
        fg: Color,
        p: &Palette,
    ) -> f32 {
        let tw = self.measure(&self.tk.f12_5s, label);
        let ic_size = icon.map(|s| icon_def(s).draw_size()).unwrap_or(0.0);
        let iw = if icon.is_some() { ic_size + 6.0 } else { 0.0 };
        let w = (tw + iw + 26.0).max(if icon.is_some() { 78.0 } else { 52.0 });
        if let Some(s) = spec {
            self.glass_rect(x, y, x + w, y + h, 10.0, s);
        }
        let mut tx = x + (w - (tw + iw)) * 0.5;
        if let Some(slot) = icon {
            self.icon(icons, slot, tx + ic_size * 0.5, y + h * 0.5, p);
            tx += ic_size + 6.0;
        }
        let ty = Self::vtop(y, h, 12.5);
        self.text(label, &self.tk.f12_5s, tx, ty, tw + 8.0, 18.0, fg);
        w
    }

    unsafe fn progress_bar(&self, x: f32, cy: f32, w: f32, frac: f32, p: &Palette) {
        let h = 6.0;
        let rr = draw::rounded_rect(x, cy - h * 0.5, x + w, cy + h * 0.5, h * 0.5);
        let track = Color::from_rgba_unmultiplied(p.text_muted.r, p.text_muted.g, p.text_muted.b, 64);
        draw::fill_rounded(self.rt, &rr, track);
        let fw = (w * frac.clamp(0.0, 1.0)).max(h);
        let fill = draw::rounded_rect(x, cy - h * 0.5, x + fw, cy + h * 0.5, h * 0.5);
        draw::fill_rr_gradient_h(self.rt, &fill, p.accent, p.accent2);
    }

    unsafe fn toggle(&self, x: f32, cy: f32, on: bool, p: &Palette) {
        let (l, t) = (x, cy - 10.0);
        let spec = if on { &p.glass.control_active } else { &p.glass.control };
        self.glass_rect(l, t, l + 36.0, t + 20.0, 10.0, spec);
        let kx = if on { l + 36.0 - 10.0 } else { l + 10.0 };
        if let Ok(brush) = draw::solid_brush(self.rt, p.accent_text) {
            let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: kx, y: cy },
                radiusX: 6.5,
                radiusY: 6.5,
            };
            self.rt.FillEllipse(&ellipse, &brush);
        }
    }

    unsafe fn checkbox(&self, icons: &mut IconCache, x: f32, cy: f32, checked: bool, label: &str, p: &Palette) -> f32 {
        let t = cy - 8.0;
        self.glass_rect(x, t, x + 16.0, t + 16.0, 5.0, &p.glass.control_active);
        if checked {
            self.icon(icons, IconSlot::CheckboxCheck, x + 8.0, cy, p);
        }
        let tw = self.measure(&self.tk.f12_5, label);
        let ty = Self::vtop(cy - 9.0, 18.0, 12.5);
        self.text(label, &self.tk.f12_5, x + 22.0, ty, tw + 6.0, 18.0, p.text);
        22.0 + tw
    }

    unsafe fn slider(&self, x: f32, cy: f32, w: f32, frac: f32, value_label: &str, p: &Palette) -> f32 {
        let h = 4.0;
        let rr = draw::rounded_rect(x, cy - h * 0.5, x + w, cy + h * 0.5, h * 0.5);
        let track = Color::from_rgba_unmultiplied(p.text_muted.r, p.text_muted.g, p.text_muted.b, 70);
        draw::fill_rounded(self.rt, &rr, track);
        let kx = x + w * frac.clamp(0.0, 1.0);
        let fill = draw::rounded_rect(x, cy - h * 0.5, kx, cy + h * 0.5, h * 0.5);
        draw::fill_rounded(self.rt, &fill, p.accent);
        if let Ok(brush) = draw::solid_brush(self.rt, p.accent_text) {
            let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: windows::Win32::Graphics::Direct2D::Common::D2D_POINT_2F { x: kx, y: cy },
                radiusX: 7.0,
                radiusY: 7.0,
            };
            self.rt.FillEllipse(&ellipse, &brush);
        }
        let tw = self.measure(&self.tk.f11_5, value_label);
        let ty = Self::vtop(cy - 9.0, 18.0, 11.5);
        self.text(value_label, &self.tk.f11_5, x + w + 6.0, ty, tw + 6.0, 18.0, p.text_secondary);
        w + 6.0 + tw
    }
}

/// 绘制完整样式画廊。`draw_wallpaper` 为 true 时先铺模拟壁纸（离屏对照），
/// 为 false 时保留透明背景（DComp 窗口真机模式，透出 DWM 亚克力/桌面）。
pub fn draw_style_gallery(canvas: &mut Canvas<'_>, p: &Palette, icons: &mut IconCache, draw_wallpaper: bool) {
    let rt = canvas.rt;
    let width = canvas.width;
    let height = canvas.height;
    let dpi = canvas.dpi;
    let dwrite = &canvas.device.dwrite;
    unsafe {
        if draw_wallpaper {
            draw_wallpaper_bitmap(canvas);
        }
        let Some(tk) = TextKit::new(dwrite) else {
            return;
        };
        let g = G { rt, dw: dwrite, dpi, tk };

        // 整窗玻璃底板
        let win_radius = (tokens::RADIUS_WINDOW / dpi.max(0.1))
            .min(width * 0.5)
            .min(height * 0.5)
            .max(0.0);
        glass::draw_glass_rect(rt, 0.0, 0.0, width, height, win_radius, &p.glass.window);

        // 顶部栏
        let top_x = 10.0;
        let top_y = 8.0;
        let top_w = (width - 20.0).max(0.0);
        let top_h = 42.0;
        g.glass_rect(top_x, top_y, top_x + top_w, top_y + top_h, tokens::RADIUS_PANEL, &p.glass.panel);

        // Logo
        let logo_x = top_x + 12.0;
        let logo_y = top_y + 6.0;
        g.brand_logo(icons, logo_x + 15.0, logo_y + 15.0, 30.0);
        let title_x = logo_x + 30.0 + 8.0;
        let title_ty = G::vtop(top_y, top_h, 15.0);
        g.text("Craftools", &g.tk.f15b, title_x, title_ty, 90.0, 20.0, p.text);
        let title_w = g.measure(&g.tk.f15b, "Craftools");
        let ver_ty = G::vtop(top_y, top_h, 10.0) + 2.0;
        g.text("v0.1.0", &g.tk.f10_5, title_x + title_w + 6.0, ver_ty, 50.0, 16.0, p.text_muted);

        // 右侧图标按钮（左 → 右：截图、主题、设置、隐藏到托盘、液态玻璃）
        let theme_slot = if p.is_dark() { IconSlot::TopThemeDark } else { IconSlot::TopThemeLight };
        let right_icons = [IconSlot::TopCapture, theme_slot, IconSlot::TopSettings, IconSlot::TopClose, IconSlot::TopLiquid];
        let ib_spacing = 32.0;
        let ib_total = 28.0 + (right_icons.len() as f32 - 1.0) * ib_spacing;
        let ib_start = top_x + top_w - 12.0 - ib_total;
        for (i, slot) in right_icons.iter().enumerate() {
            g.icon_button(icons, ib_start + 14.0 + i as f32 * ib_spacing, top_y + top_h * 0.5, *slot, p);
        }

        // 分类胶囊行
        let row_y = top_y + top_h + 4.0;
        let row_h = 28.0;
        let mut px0 = 10.0;
        for (i, (slot, label)) in [
            (IconSlot::PillAllActive, "全部"),
            (IconSlot::PillFile, "文件"),
            (IconSlot::PillApp, "应用"),
            (IconSlot::PillCommand, "命令"),
            (IconSlot::PillBookmark, "书签"),
        ]
        .into_iter()
        .enumerate()
        {
            px0 += g.pill(icons, px0, row_y, row_h, Some(slot), label, i == 0, p) + 6.0;
        }
        let res_label = "12 条结果";
        let res_w = g.measure(&g.tk.f11_5, res_label);
        let res_ty = G::vtop(row_y, row_h, 11.5);
        g.text(res_label, &g.tk.r11_5, width - 10.0 - res_w - 2.0, res_ty, res_w + 6.0, 18.0, p.text_muted);
        let ms_tw = g.measure(&g.tk.f11, "4.20 ms");
        let ms_x = width - 10.0 - res_w - 10.0 - (ms_tw + 18.0);
        g.badge("4.20 ms", ms_x, row_y + 3.0, p.accent, p.accent_soft);

        // 搜索框（聚焦态：强调色描边 + 加强内缘）
        let sy = row_y + row_h + 8.0;
        let sh = 42.0;
        let search_w = (width - 20.0 - 320.0).max(120.0);
        let mut search_spec = p.glass.recessed.clone();
        let accent_rim = Color::premul(p.accent.r, p.accent.g, p.accent.b, 200);
        let accent_soft = Color::premul(p.accent.r, p.accent.g, p.accent.b, 92);
        let accent_glow = Color::premul(p.accent.r, p.accent.g, p.accent.b, 42);
        search_spec.rim_a = Color::lerp(search_spec.rim_a, accent_rim, 1.0);
        search_spec.rim_b = Color::lerp(search_spec.rim_b, accent_soft, 0.85);
        search_spec.inner_glow = Color::lerp(search_spec.inner_glow, accent_glow, 0.75);
        search_spec.bevel += 0.45;
        g.glass_rect(10.0, sy, 10.0 + search_w, sy + sh, 12.0, &search_spec);
        let chip_x = 22.0;
        let chip_y = sy + (sh - 28.0) * 0.5;
        g.glass_rect(chip_x, chip_y, chip_x + 28.0, chip_y + 28.0, 8.0, &p.glass.control_active);
        g.icon(icons, IconSlot::SearchChip, chip_x + 14.0, chip_y + 14.0, p);
        let query_x = chip_x + 28.0 + 10.0;
        let query_ty = G::vtop(sy, sh, 16.0) - 1.0;
        g.text("ext:pdf report", &g.tk.f16, query_x, query_ty, (search_w - 100.0).max(40.0), 24.0, p.text);
        g.icon_button(icons, 10.0 + search_w - 20.0, sy + sh * 0.5, IconSlot::SearchClear, p);

        // 搜索框右侧按钮
        let mut bx = 10.0 + search_w + 8.0;
        let btn_y = sy + (sh - 32.0) * 0.5;
        bx += g.button(icons, bx, btn_y, 32.0, Some(IconSlot::ButtonSettings), "设置页", Some(&p.glass.accent), p.accent_text, p) + 8.0;
        bx += g.button(icons, bx, btn_y, 32.0, None, "次要", Some(&p.glass.control), p.text, p) + 8.0;
        let _ = g.button(icons, bx, btn_y, 32.0, None, "幽灵", None, p.text_secondary, p);

        // 内容区尺寸
        let content_top = sy + sh + 10.0;
        let bottom_y = height - 8.0 - 34.0;
        let content_h = (bottom_y - 8.0 - content_top).max(0.0);
        let compact = content_h < 300.0;
        let full_w = (width - 20.0).max(0.0);

        // 结果面板
        let reserved = if compact { 0.0 } else { 144.0 };
        let avail_h = (content_h - reserved).max(150.0);
        let left_w = if compact { full_w } else { (full_w * 0.56).floor().max(260.0) };
        let left_x = 10.0;
        let panel_h = if compact { content_h.max(60.0) } else { avail_h };
        g.glass_rect(left_x, content_top, left_x + left_w, content_top + panel_h, tokens::RADIUS_PANEL, &p.glass.panel);
        draw_results_panel(&g, icons, p, left_x, content_top, left_w, panel_h);

        // 悬浮预览卡片
        if !compact {
            let fx = left_x + left_w + 8.0;
            let fw = (full_w - left_w - 8.0).max(120.0);
            g.glass_rect(fx, content_top, fx + fw, content_top + panel_h, tokens::RADIUS_PANEL, &p.glass.floating);
            draw_preview_panel(&g, icons, p, fx, content_top, fw, panel_h);
        }

        // 交互控件面板
        if !compact {
            let cy0 = content_top + panel_h + 8.0;
            let ch = 56.0;
            g.glass_rect(10.0, cy0, 10.0 + full_w, cy0 + ch, tokens::RADIUS_CARD, &p.glass.panel);
            draw_controls_panel(&g, icons, p, 10.0, cy0, full_w, ch);

            // 材质样本条（覆盖全部 9 种材质）
            let strip_y = cy0 + ch + 8.0;
            let strip_h = 56.0;
            if strip_y + strip_h <= bottom_y - 4.0 {
                draw_material_strip(&g, p, 10.0, strip_y, full_w, strip_h);
            }
        }

        // 底部状态栏
        g.glass_rect(10.0, bottom_y, 10.0 + full_w, bottom_y + 34.0, tokens::RADIUS_CARD, &p.glass.panel);
        draw_bottom_bar(&g, p, 10.0, bottom_y, full_w, 34.0);

        // Toast
        draw_toast(&g, icons, p, width, height);
    }
}

pub(crate) unsafe fn draw_wallpaper_bitmap(canvas: &Canvas<'_>) {
    let w_px = canvas.width_px();
    let h_px = canvas.height_px();
    let bgra = wallpaper_bgra(w_px, h_px);
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    if let Ok(bmp) = canvas.rt.CreateBitmap(
        D2D_SIZE_U { width: w_px, height: h_px },
        Some(bgra.as_ptr() as *const core::ffi::c_void),
        w_px * 4,
        &props,
    ) {
        let dst: D2D_RECT_F = draw::rect(0.0, 0.0, canvas.width, canvas.height);
        canvas
            .rt
            .DrawBitmap(&bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
    }
}

unsafe fn draw_results_panel(g: &G<'_>, icons: &mut IconCache, p: &Palette, x: f32, y: f32, w: f32, h: f32) {
    let ix = x + 10.0;
    let iy = y + 8.0;
    let rx = x + w - 10.0;
    let head_h = 26.0;
    let head_ty = G::vtop(iy, head_h, 11.0);
    g.text("名称 / 位置", &g.tk.f11, ix + 44.0, head_ty, 120.0, 18.0, p.text_muted);
    g.text("大小", &g.tk.r11, rx - 202.0 - 80.0, head_ty, 80.0, 18.0, p.text_muted);
    g.text("修改时间", &g.tk.r11, rx - 98.0 - 80.0, head_ty, 80.0, 18.0, p.text_muted);
    // 细分隔线：中段实、两端渐隐（等价 egui 两段渐变线）
    let line_y = iy + head_h;
    let mid = (ix + rx) * 0.5;
    let line = Color::premul(p.text_muted.r, p.text_muted.g, p.text_muted.b, 48);
    let half = draw::rounded_rect(ix + 4.0, line_y, mid, line_y + 1.0, 0.5);
    draw::fill_rr_gradient_h(g.rt, &half, Color::TRANSPARENT, line);
    let half2 = draw::rounded_rect(mid, line_y, rx - 4.0, line_y + 1.0, 0.5);
    draw::fill_rr_gradient_h(g.rt, &half2, line, Color::TRANSPARENT);

    let rows = [
        ("年度报告-2026.pdf", "D:\\Documents\\Work\\Reports", IconSlot::RowDoc, "1.2 MB", "12-23 18:20", 2u8),
        ("Liquid Glass 设计稿.png", "D:\\WorkSpace\\Design\\Assets", IconSlot::RowImage, "820 KB", "12-22 09:15", 1u8),
        ("项目计划.md", "D:\\WorkSpace\\Craftools\\docs", IconSlot::RowDoc, "1.3 KB", "12-23 18:20", 0u8),
        ("recording_2026.mp4", "C:\\Users\\Kris\\Videos\\Craftools", IconSlot::RowVideo, "17.7 MB", "12-20 21:04", 0u8),
    ];
    let row_h = 38.0;
    let mut ry = iy + head_h + 2.0;
    for (name, detail, ic, size, time, state) in rows {
        if ry + row_h > y + h - 6.0 {
            break;
        }
        let row_l = ix + 1.0;
        let row_r = rx - 1.0;
        match state {
            2 => g.glass_rect(row_l, ry, row_r, ry + row_h, 10.0, &p.glass.control_active),
            1 => g.glass_rect(row_l, ry, row_r, ry + row_h, 10.0, &p.glass.control_hover),
            _ => {}
        }
        let chip_x = row_l + 6.0;
        let chip_y = ry + 5.0;
        let chip_spec = if state == 2 { &p.glass.control_hover } else { &p.glass.control };
        g.glass_rect(chip_x, chip_y, chip_x + 28.0, chip_y + 28.0, 8.0, chip_spec);
        g.icon(icons, ic, chip_x + 14.0, chip_y + 14.0, p);
        let fg = if state == 2 { p.selection_text } else { p.text };
        let detail_fg = if state == 2 { p.selection_text } else { p.text_muted };
        g.text(name, &g.tk.f12_5, row_l + 44.0, ry + 4.0, (row_r - row_l - 240.0).max(60.0), 17.0, fg);
        g.text(detail, &g.tk.f10_5, row_l + 44.0, ry + 20.5, (row_r - row_l - 240.0).max(60.0), 15.0, detail_fg);
        let size_ty = G::vtop(ry, row_h, 11.5);
        g.text(size, &g.tk.r11_5, rx - 202.0 - 80.0, size_ty, 80.0, 16.0, if state == 2 { p.selection_text } else { p.text_secondary });
        g.text(time, &g.tk.r11_5, rx - 98.0 - 88.0, size_ty, 88.0, 16.0, detail_fg);
        ry += row_h;
    }
}

unsafe fn draw_preview_panel(g: &G<'_>, icons: &mut IconCache, p: &Palette, x: f32, y: f32, w: f32, h: f32) {
    let ix = x + 12.0;
    let iy = y + 10.0;
    let iw = w - 24.0;
    // 头部：文档图标 + 名称 + 关闭
    let chip = 24.0;
    g.glass_rect(ix, iy, ix + chip, iy + chip, 7.0, &p.glass.control_active);
    g.icon(icons, IconSlot::PreviewDoc, ix + chip * 0.5, iy + chip * 0.5, p);
    let title_ty = G::vtop(iy, chip, 13.0);
    g.text("项目计划.md", &g.tk.f13b, ix + chip + 8.0, title_ty, iw - chip - 44.0, 18.0, p.text);
    g.icon_button(icons, x + w - 12.0 - 14.0, iy + chip * 0.5, IconSlot::PreviewClose, p);
    // 分隔线
    let line_y = iy + chip + 6.0;
    let line = Color::premul(p.text_muted.r, p.text_muted.g, p.text_muted.b, 48);
    let half = draw::rounded_rect(ix, line_y, ix + iw * 0.5, line_y + 1.0, 0.5);
    draw::fill_rr_gradient_h(g.rt, &half, Color::TRANSPARENT, line);
    let half2 = draw::rounded_rect(ix + iw * 0.5, line_y, ix + iw, line_y + 1.0, 0.5);
    draw::fill_rr_gradient_h(g.rt, &half2, line, Color::TRANSPARENT);
    // 元信息
    let meta_y = line_y + 5.0;
    g.text("文本预览 · 1.2 KB", &g.tk.f11_5, ix, meta_y, iw, 16.0, p.text_muted);
    g.text("修改时间: 2026-12-23 18:20", &g.tk.f11_5, ix, meta_y + 16.0, iw, 16.0, p.text_muted);
    // 嵌入材质代码/文本块
    let btn_h = 32.0;
    let card_y = meta_y + 36.0;
    let card_h = (y + h - 10.0 - btn_h - 8.0 - card_y).max(40.0);
    g.glass_rect(ix, card_y, ix + iw, card_y + card_h, tokens::RADIUS_CARD, &p.glass.recessed);
    let lines = [
        "# 项目计划",
        "",
        "- 统一 Liquid Glass 材质系统",
        "- 完成启动器、设置页、预览与截图工具条重构",
        "- 真机验证深色与浅色主题",
        "",
        "// 嵌入玻璃底板 + 等宽排版",
    ];
    let mut ly = card_y + 8.0;
    for line in lines {
        if ly + 16.0 > card_y + card_h - 4.0 {
            break;
        }
        g.text(line, &g.tk.f11_5, ix + 10.0, ly, iw - 20.0, 16.0, p.text);
        ly += 17.0;
    }
    // 强调按钮
    let _ = g.button(
        icons,
        ix,
        y + h - 10.0 - btn_h,
        btn_h,
        Some(IconSlot::ButtonOpen),
        "用系统程序打开",
        Some(&p.glass.accent),
        p.accent_text,
        p,
    );
}

unsafe fn draw_controls_panel(g: &G<'_>, icons: &mut IconCache, p: &Palette, x: f32, y: f32, w: f32, h: f32) {
    let cy = y + h * 0.5;
    let mut cx = x + 14.0;
    // 分组标题
    g.icon(icons, IconSlot::ControlsSection, cx + 8.0, cy, p);
    g.text("交互控件", &g.tk.f13b, cx + 20.0, G::vtop(cy - 9.0, 18.0, 13.0), 64.0, 18.0, p.text);
    cx += 20.0 + g.measure(&g.tk.f13b, "交互控件") + 12.0;
    // 开关
    g.toggle(cx, cy, true, p);
    cx += 36.0 + 12.0;
    // 复选
    cx += g.checkbox(icons, cx, cy, true, "排除 build 目录", p) + 12.0;
    // 滑块
    cx += g.slider(cx, cy, 116.0, 0.72, "45 fps", p) + 12.0;
    // 进度条
    g.progress_bar(cx, cy, 72.0, 0.78, p);
    cx += 72.0 + 12.0;
    // 徽章
    cx += g.badge("运行中", cx, cy - 11.0, p.success, p.success_soft) + 6.0;
    cx += g.badge("已排除 12 条", cx, cy - 11.0, p.warning, p.warning_soft) + 6.0;
    cx += g.badge("失败", cx, cy - 11.0, p.danger, p.danger_soft) + 8.0;
    // 危险按钮（覆盖 Danger 材质）
    let _ = g.button(
        icons,
        cx,
        cy - 15.0,
        30.0,
        Some(IconSlot::ButtonDelete),
        "删除",
        Some(&p.glass.danger),
        p.accent_text,
        p,
    );
    let _ = w;
    let _ = x + w;
}

unsafe fn draw_material_strip(g: &G<'_>, p: &Palette, x: f32, y: f32, w: f32, h: f32) {
    let gap = 6.0;
    let tile_w = ((w - gap * 8.0) / 9.0).max(1.0);
    for (i, m) in Material::ALL.into_iter().enumerate() {
        let tx = x + i as f32 * (tile_w + gap);
        let spec = p.material(m);
        g.glass_rect(tx, y, tx + tile_w, y + h, 12.0, spec);
        let label = short_material_name(m);
        let fg = p.text_secondary;
        // 标签贴底居中，避免遮住高光与边缘折射
        let ty = y + h - 17.0;
        g.text(label, &g.tk.c9_5, tx - 20.0, ty, tile_w + 40.0, 14.0, fg);
    }
}

unsafe fn draw_bottom_bar(g: &G<'_>, p: &Palette, x: f32, y: f32, w: f32, h: f32) {
    let cy = y + h * 0.5;
    let mut cx = x + 14.0;
    let by = cy - 11.0;
    cx += g.badge("820,000 条目", cx, by, p.text_secondary, p.surface_alt) + 6.0;
    cx += g.badge("缓存 34.4 MB", cx, by, p.text_muted, p.surface_alt) + 6.0;
    cx += g.badge("索引就绪", cx, by, p.success, p.success_soft) + 6.0;
    cx += g.badge("保持唤醒", cx, by, p.success, p.success_soft) + 8.0;
    g.progress_bar(cx, cy, 104.0, 0.62, p);
    let hint = "Enter 打开 · Ctrl+Enter 定位 · Tab 预览";
    let remaining = x + w - 14.0 - cx;
    let hint_w = g.measure(&g.tk.f11, hint);
    if remaining >= hint_w + 24.0 {
        let ty = G::vtop(y, h, 11.0);
        g.text(hint, &g.tk.r11, x + w - 14.0 - hint_w, ty, hint_w + 6.0, 16.0, p.text_muted);
    }
}

unsafe fn draw_toast(g: &G<'_>, icons: &mut IconCache, p: &Palette, width: f32, height: f32) {
    let text = "已复制路径: D:\\WorkSpace\\Craftools\\docs\\项目计划.md";
    let tw = g.measure(&g.tk.f12_5, text);
    let chip = 24.0;
    let pad_x = 14.0;
    let toast_w = pad_x * 2.0 + chip + 9.0 + tw + 2.0;
    let toast_h = 44.0;
    let right = width - 22.0;
    let bottom = height - 66.0;
    let tx = right - toast_w;
    let ty = bottom - toast_h;
    let mut spec = p.glass.floating.clone();
    spec.top = Color::lerp(spec.top, p.glass.control_hover.top, 0.35);
    spec.bottom = Color::lerp(spec.bottom, p.glass.control_hover.bottom, 0.35);
    spec.rim_a = Color::lerp(spec.rim_a, p.success.scale_alpha(0.55), 0.25);
    g.glass_rect(tx, ty, tx + toast_w, ty + toast_h, tokens::RADIUS_CARD, &spec);
    let chip_x = tx + pad_x;
    let chip_y = ty + (toast_h - chip) * 0.5;
    g.rounded(chip_x, chip_y, chip_x + chip, chip_y + chip, 7.0, p.success.scale_alpha(0.22));
    g.icon(icons, IconSlot::ToastCheck, chip_x + chip * 0.5, chip_y + chip * 0.5, p);
    let text_ty = G::vtop(ty, toast_h, 12.5);
    g.text(text, &g.tk.f12_5, chip_x + chip + 9.0, text_ty, tw + 6.0, 18.0, p.text);
}
