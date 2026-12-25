//! 离屏出图与视觉回归：用 egui 的真实布局与网格输出（`Context::run` + `tessellate`）做软件光栅化。
//!
//! 两个入口共用这一份绘制代码：`render` feature 下的 `--render` 命令行（供 `tools/make_site_images`
//! 生成官网截图），以及无 `render` feature 的单元测试（设置 `CRAFTOOLS_UI_SNAPSHOT_DIR` 时把 PNG
//! 快照写入该目录，否则只做像素级不变量断言）。出图不创建窗口、不读写配置、不依赖桌面会话。

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui::{self, pos2, vec2, Color32, ColorImage, Pos2, Rect, TextureId};
#[cfg(test)]
use eframe::egui::{CornerRadius, Frame, Margin, RichText};
#[cfg(test)]
use craftools_icons::Icon;

#[cfg(test)]
use crate::glass::{self, tokens, Material};
use crate::icons::IconCache;
use crate::theme::{self, Palette, ThemeMode, ThemePreference};
#[cfg(test)]
use crate::theme::ButtonKind;

struct Tex {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

fn apply_textures(
    textures: &mut HashMap<TextureId, Tex>,
    delta: &egui::TexturesDelta,
) {
    for (id, d) in &delta.set {
        let egui::epaint::ImageData::Color(image) = &d.image;
        let dw = image.size[0];
        let dh = image.size[1];
        if let Some(pos) = d.pos {
            if let Some(t) = textures.get_mut(id) {
                for y in 0..dh {
                    for x in 0..dw {
                        let tx = pos[0] + x;
                        let ty = pos[1] + y;
                        if tx < t.w && ty < t.h {
                            t.px[ty * t.w + tx] = image.pixels[y * dw + x];
                        }
                    }
                }
            }
        } else {
            textures.insert(
                *id,
                Tex {
                    w: dw,
                    h: dh,
                    px: image.pixels.clone(),
                },
            );
        }
    }
    for id in &delta.free {
        textures.remove(id);
    }
}

fn sample_tex(t: &Tex, uv: Pos2) -> Color32 {
    if t.w == 0 || t.h == 0 {
        return Color32::WHITE;
    }
    let x = ((uv.x * t.w as f32).floor() as isize).clamp(0, t.w as isize - 1) as usize;
    let y = ((uv.y * t.h as f32).floor() as isize).clamp(0, t.h as isize - 1) as usize;
    t.px[y * t.w + x]
}

/// 合成到一张桌面背景图上，再进行三角形光栅化（顶点色 × 纹理，预乘 alpha 混合）。
fn rasterize(
    prims: &[egui::ClippedPrimitive],
    textures: &HashMap<TextureId, Tex>,
    out_w: usize,
    out_h: usize,
    ppp: f32,
    background: &[u8],
) -> Vec<u8> {
    // 输出以预乘 RGBA 存储，便于逐像素 alpha 混合。
    let mut fb: Vec<[f32; 4]> = Vec::with_capacity(out_w * out_h);
    for i in 0..(out_w * out_h) {
        let r = background[i * 4] as f32 / 255.0;
        let g = background[i * 4 + 1] as f32 / 255.0;
        let b = background[i * 4 + 2] as f32 / 255.0;
        fb.push([r, g, b, 1.0]);
    }
    for cp in prims {
        let egui::epaint::Primitive::Mesh(mesh) = &cp.primitive else {
            continue;
        };
        let clip = cp.clip_rect;
        let cx0 = (clip.min.x * ppp).floor().max(0.0) as i32;
        let cy0 = (clip.min.y * ppp).floor().max(0.0) as i32;
        let cx1 = (clip.max.x * ppp).ceil().min(out_w as f32) as i32;
        let cy1 = (clip.max.y * ppp).ceil().min(out_h as f32) as i32;
        if cx1 <= cx0 || cy1 <= cy0 {
            continue;
        }
        let tex = textures.get(&mesh.texture_id);
        for tri in mesh.indices.as_chunks::<3>().0 {
            let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            let v0 = &mesh.vertices[i0];
            let v1 = &mesh.vertices[i1];
            let v2 = &mesh.vertices[i2];
            let p0 = pos2(v0.pos.x * ppp, v0.pos.y * ppp);
            let p1 = pos2(v1.pos.x * ppp, v1.pos.y * ppp);
            let p2 = pos2(v2.pos.x * ppp, v2.pos.y * ppp);
            let area = (p1.x - p0.x) * (p2.y - p0.y) - (p2.x - p0.x) * (p1.y - p0.y);
            if area.abs() < 1e-6 {
                continue;
            }
            let min_x = p0.x.min(p1.x).min(p2.x).floor().max(cx0 as f32) as i32;
            let max_x = p0.x.max(p1.x).max(p2.x).ceil().min(cx1 as f32) as i32;
            let min_y = p0.y.min(p1.y).min(p2.y).floor().max(cy0 as f32) as i32;
            let max_y = p0.y.max(p1.y).max(p2.y).ceil().min(cy1 as f32) as i32;
            let inv = 1.0 / area;
            for y in min_y..max_y {
                let py = y as f32 + 0.5;
                for x in min_x..max_x {
                    let px = x as f32 + 0.5;
                    let w0 = ((p1.x - px) * (p2.y - py) - (p2.x - px) * (p1.y - py)) * inv;
                    let w1 = ((p2.x - px) * (p0.y - py) - (p0.x - px) * (p2.y - py)) * inv;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                        continue;
                    }
                    let (w0, w1, w2) = (w0.clamp(0.0, 1.0), w1.clamp(0.0, 1.0), w2.clamp(0.0, 1.0));
                    let mix = |a: u8, b: u8, c: u8| {
                        a as f32 * w0 + b as f32 * w1 + c as f32 * w2
                    };
                    let vr = mix(v0.color.r(), v1.color.r(), v2.color.r());
                    let vg = mix(v0.color.g(), v1.color.g(), v2.color.g());
                    let vb = mix(v0.color.b(), v1.color.b(), v2.color.b());
                    let va = mix(v0.color.a(), v1.color.a(), v2.color.a());
                    let (tr, tg, tb, ta) = if let Some(t) = tex {
                        let u = pos2(
                            v0.uv.x * w0 + v1.uv.x * w1 + v2.uv.x * w2,
                            v0.uv.y * w0 + v1.uv.y * w1 + v2.uv.y * w2,
                        );
                        let c = sample_tex(t, u);
                        (c.r() as f32, c.g() as f32, c.b() as f32, c.a() as f32)
                    } else {
                        (255.0, 255.0, 255.0, 255.0)
                    };
                    // 顶点色与纹理均为预乘格式，相乘得到预乘结果。
                    let sr = (vr * tr / 255.0) / 255.0;
                    let sg = (vg * tg / 255.0) / 255.0;
                    let sb = (vb * tb / 255.0) / 255.0;
                    let sa = (va * ta / 255.0) / 255.0;
                    if sa <= 0.0 {
                        continue;
                    }
                    let dst = &mut fb[y as usize * out_w + x as usize];
                    let inv_a = 1.0 - sa;
                    dst[0] = sr + dst[0] * inv_a;
                    dst[1] = sg + dst[1] * inv_a;
                    dst[2] = sb + dst[2] * inv_a;
                    dst[3] = sa + dst[3] * inv_a;
                }
            }
        }
    }
    let mut out = vec![0u8; out_w * out_h * 4];
    for (i, p) in fb.iter().enumerate() {
        out[i * 4] = (p[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4 + 1] = (p[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4 + 2] = (p[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4 + 3] = 255;
    }
    out
}

/// 模拟桌面壁纸：冷暖渐变 + 高亮色块，用于检验玻璃通透度与文字可读性。
pub(crate) fn wallpaper(w: usize, h: usize) -> Vec<u8> {
    let mut px = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let u = x as f32 / w.max(1) as f32;
            let v = y as f32 / h.max(1) as f32;
            let mut r = 26.0 + 70.0 * u + 40.0 * (1.0 - v);
            let mut g = 44.0 + 80.0 * (1.0 - u) + 30.0 * v;
            let mut b = 90.0 + 100.0 * v + 30.0 * u;
            // 暖色光斑
            let d1 = ((u - 0.78).powi(2) + (v - 0.24).powi(2)).sqrt();
            if d1 < 0.28 {
                let k = (1.0 - d1 / 0.28).powi(2);
                r += 190.0 * k;
                g += 120.0 * k;
                b -= 30.0 * k;
            }
            // 冷色光斑
            let d2 = ((u - 0.18).powi(2) + (v - 0.82).powi(2)).sqrt();
            if d2 < 0.3 {
                let k = (1.0 - d2 / 0.3).powi(2);
                g += 150.0 * k;
                b += 170.0 * k;
            }
            let i = (y * w + x) * 4;
            px[i] = r.clamp(0.0, 255.0) as u8;
            px[i + 1] = g.clamp(0.0, 255.0) as u8;
            px[i + 2] = b.clamp(0.0, 255.0) as u8;
            px[i + 3] = 255;
        }
    }
    px
}


#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn demo_row(
    ui: &mut egui::Ui,
    icons: &mut IconCache,
    name: &str,
    detail: &str,
    icon: Icon,
    tint: Color32,
    state: u8,
    p: &Palette,
) {
    let ctx = ui.ctx().clone();
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 38.0), egui::Sense::hover());
    let row = rect.shrink2(vec2(1.0, 0.0));
    match state {
        2 => glass::paint_glass(ui.painter(), row, 10.0, &p.glass.control_active),
        1 => glass::paint_glass(ui.painter(), row, 10.0, &p.glass.control_hover),
        _ => {}
    }
    if state == 2 {
        let bar = Rect::from_min_size(pos2(row.min.x + 4.0, row.center().y - 9.0), vec2(3.0, 18.0));
        ui.painter().rect_filled(bar, CornerRadius::same(2), p.accent);
    }
    let tile = Rect::from_min_size(pos2(rect.min.x + 12.0, rect.center().y - 13.0), vec2(26.0, 26.0));
    let tile_spec = if state == 2 {
        p.glass.control_active.clone()
    } else {
        p.glass.control.clone()
    };
    glass::paint_glass(ui.painter(), tile, 8.0, &tile_spec);
    let icon_rect = Rect::from_center_size(tile.center(), vec2(14.0, 14.0));
    icons.image_tinted(&ctx, icon, 15.0, tint).paint_at(ui, icon_rect);
    let text_x = tile.max.x + 10.0;
    let cy = rect.center().y;
    let actions_right = rect.max.x - 8.0;
    let actions_left = actions_right - 78.0;
    let time_right = actions_left - 12.0;
    let size_right = time_right - 104.0;
    ui.painter().text(
        pos2(text_x, cy - 7.0),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(13.0),
        p.text,
    );
    ui.painter().text(
        pos2(text_x, cy + 8.0),
        egui::Align2::LEFT_CENTER,
        detail,
        egui::FontId::proportional(11.0),
        if state == 2 { p.text_secondary } else { p.text_muted },
    );
    ui.painter().text(
        pos2(size_right, cy),
        egui::Align2::RIGHT_CENTER,
        "1.2 MB",
        egui::FontId::proportional(11.0),
        p.text_muted,
    );
    ui.painter().text(
        pos2(time_right, cy),
        egui::Align2::RIGHT_CENTER,
        "2026-12-23",
        egui::FontId::proportional(11.0),
        p.text_muted,
    );
    if state > 0 {
        let actions = Rect::from_min_max(pos2(actions_left, cy - 13.0), pos2(actions_right, cy + 13.0));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(actions)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (ic, tip) in [(Icon::ExternalLink, "打开 / 执行"), (Icon::Copy, "复制路径")] {
                    theme::icon_button(ui, icons, ic, 11.0, p, tip);
                }
            },
        );
    }
}

#[cfg(test)]
fn hairline(ui: &mut egui::Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
    let line = glass::premul(p.text_muted.r(), p.text_muted.g(), p.text_muted.b(), 64);
    let half = Rect::from_min_size(rect.min, vec2(rect.width() * 0.5, 1.0));
    let half2 = Rect::from_min_size(pos2(rect.center().x, rect.min.y), vec2(rect.width() * 0.5, 1.0));
    glass::paint_rounded_gradient(ui.painter(), half, 0.0, glass::CLEAR, line, false);
    glass::paint_rounded_gradient(ui.painter(), half2, 0.0, line, glass::CLEAR, false);
}

/// 用真实主题组件搭建一页覆盖所有材质与控件的展示面板（与启动器/设置页同一 API）。
/// `showcase` 为 false 时隐藏仅在视觉回归里出现的交互控件/菜单/Toast，得到官网用的启动器画面。
#[cfg(test)]
fn draw_gallery(ctx: &egui::Context, p: &Palette, icons: &mut IconCache, showcase: bool) {
    theme::paint_window_glass(ctx, p, 1.0);

    egui::TopBottomPanel::top("g_top")
        .frame(Frame::NONE.inner_margin(Margin { left: 10, right: 10, top: 8, bottom: 0 }))
        .show(ctx, |ui| {
            theme::glass_card(
                ui,
                p,
                Material::Panel,
                tokens::RADIUS_PANEL as f32,
                Margin::symmetric(12, 6),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (logo, _) = ui.allocate_exact_size(vec2(30.0, 30.0), egui::Sense::hover());
                        glass::paint_glass(ui.painter(), logo, 9.0, &p.glass.accent);
                        icons
                            .image_tinted(ctx, Icon::Sparkles, 17.0, p.accent_text)
                            .paint_at(ui, Rect::from_center_size(logo.center(), vec2(17.0, 17.0)));
                        ui.label(RichText::new("Craftools").strong().size(15.0).color(p.text));
                        ui.label(RichText::new("v0.1.0").size(10.0).color(p.text_muted));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for (ic, tip) in [
                                (Icon::Sparkles, "液态玻璃已开启，点击切换为普通毛玻璃"),
                                (Icon::Close, "隐藏到托盘（Esc）"),
                                (Icon::Settings, "设置"),
                                (Icon::Moon, "切换深色 / 浅色主题"),
                                (Icon::Camera, "区域截图（F1）"),
                            ] {
                                theme::icon_button(ui, icons, ic, 15.0, p, tip);
                            }
                        });
                    });
                },
            );
        });

    egui::TopBottomPanel::bottom("g_bottom")
        .frame(Frame::NONE.inner_margin(Margin { left: 10, right: 10, top: 4, bottom: 8 }))
        .show(ctx, |ui| {
            theme::glass_card(
                ui,
                p,
                Material::Panel,
                tokens::RADIUS_CARD as f32,
                Margin::symmetric(14, 5),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        theme::badge(ui, "820,000 条目", p.text_secondary, p.surface_alt);
                        theme::badge(ui, "缓存 34.4 MB", p.text_muted, p.surface_alt);
                        theme::badge(ui, "索引就绪", p.success, p.success_soft);
                        theme::badge(ui, "保持唤醒", p.success, p.success_soft);
                        theme::progress_bar(ui, 0.62, 104.0, true, p);
                        if ui.available_width() >= 200.0 {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new("Enter 打开 · Ctrl+Enter 定位 · Tab 预览").size(11.0).color(p.text_muted));
                            });
                        }
                    });
                },
            );
        });

    egui::CentralPanel::default()
        .frame(Frame::NONE.inner_margin(Margin { left: 10, right: 10, top: 4, bottom: 0 }))
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                // 分类胶囊
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (idx, (ic, label)) in [
                        (Icon::Sparkles, "全部"),
                        (Icon::File, "文件"),
                        (Icon::App, "应用"),
                        (Icon::Command, "命令"),
                        (Icon::Bookmark, "书签"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        theme::glass_pill(ui, Some(icons), Some(ic), label, idx == 0, p, 28.0);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        theme::badge(ui, "4.20 ms", p.accent, p.accent_soft);
                        ui.label(RichText::new("12 条结果").size(11.5).color(p.text_muted));
                    });
                });
                ui.add_space(8.0);

                // 嵌入搜索输入层
                let mut query = "ext:pdf report".to_string();
                let search_w = if showcase {
                    ui.available_width() - 320.0
                } else {
                    ui.available_width() - 12.0
                };
                ui.horizontal(|ui| {
                    let focused = true;
                    let mut spec = p.glass.recessed.clone();
                    if focused {
                        let accent_rim = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 200);
                        let accent_soft = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 92);
                        spec.rim_a = glass::lerp_color(spec.rim_a, accent_rim, 1.0);
                        spec.rim_b = glass::lerp_color(spec.rim_b, accent_soft, 0.85);
                        spec.inner_glow = glass::lerp_color(
                            spec.inner_glow,
                            glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 42),
                            0.75,
                        );
                        spec.bevel += 0.45;
                    }
                    glass::glass_show(ui, &spec, 12.0, Margin::symmetric(12, 7), |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let (chip, _) = ui.allocate_exact_size(vec2(28.0, 28.0), egui::Sense::hover());
                            glass::paint_glass(ui.painter(), chip, 8.0, &p.glass.control_active);
                            icons
                                .image_tinted(ctx, Icon::Search, 16.0, p.accent)
                                .paint_at(ui, Rect::from_center_size(chip.center(), vec2(16.0, 16.0)));
                            ui.add(
                                egui::TextEdit::singleline(&mut query)
                                    .id(egui::Id::new("gallery_search"))
                                    .font(egui::TextStyle::Heading)
                                    .frame(false)
                                    .desired_width(search_w.max(120.0) - 78.0),
                            );
                            theme::icon_button(ui, icons, Icon::Close, 12.0, p, "清空搜索");
                        });
                    });
                    if showcase {
                        ui.add_space(4.0);
                        theme::button(ui, Some(icons), Some(Icon::Settings), "设置页", p, ButtonKind::Primary);
                        theme::button(ui, None, None, "次要", p, ButtonKind::Secondary);
                        theme::button(ui, None, None, "幽灵", p, ButtonKind::Ghost);
                    }
                });
                ui.add_space(10.0);

                // 结果面板；交互展示（showcase）额外保留一枚悬浮预览卡片用于覆盖材质组件，
                // 官网启动器画面与真实界面一致：预览在独立窗口中显示，启动器结果列表占满宽度。
                let compact = ui.available_height() < 300.0;
                let reserved = if showcase { 144.0 } else { 0.0 };
                let avail_h = ui.available_height() - if compact { 0.0 } else { reserved };
                ui.horizontal_top(|ui| {
                    let full_w = ui.available_width();
                    let left_w = if showcase {
                        ((full_w * 0.56) as i32 as f32).max(260.0)
                    } else {
                        full_w
                    };
                    ui.allocate_ui_with_layout(vec2(left_w, avail_h.max(170.0)), egui::Layout::top_down(egui::Align::Min), |ui| {
                        theme::glass_card(
                            ui,
                            p,
                            Material::Panel,
                            tokens::RADIUS_PANEL as f32,
                            Margin::symmetric(10, 8),
                            |ui| {
                                ui.set_min_size(vec2(ui.available_width(), (avail_h - 16.0).max(150.0)));
                                let hw = ui.available_width();
                                let (head_rect, _) = ui.allocate_exact_size(vec2(hw, 26.0), egui::Sense::empty());
                                ui.painter().text(pos2(head_rect.min.x + 44.0, head_rect.center().y), egui::Align2::LEFT_CENTER, "名称 / 位置", egui::FontId::proportional(11.0), p.text_muted);
                                ui.painter().text(pos2(head_rect.max.x - 202.0, head_rect.center().y), egui::Align2::RIGHT_CENTER, "大小", egui::FontId::proportional(11.0), p.text_muted);
                                ui.painter().text(pos2(head_rect.max.x - 98.0, head_rect.center().y), egui::Align2::RIGHT_CENTER, "修改时间", egui::FontId::proportional(11.0), p.text_muted);
                                hairline(ui, p);
                                ui.add_space(2.0);
                                demo_row(ui, icons, "年度报告-2026.pdf", "D:\\Documents\\Work\\Reports", Icon::Doc, p.icon_doc, 2, p);
                                demo_row(ui, icons, "Liquid Glass 设计稿.png", "D:\\WorkSpace\\Design\\Assets", Icon::Image, p.icon_image, 1, p);
                                demo_row(ui, icons, "项目计划.md", "D:\\WorkSpace\\Craftools\\docs", Icon::Doc, p.icon_doc, 0, p);
                                demo_row(ui, icons, "recording_2026.mp4", "C:\\Users\\Kris\\Videos\\Craftools", Icon::Video, p.icon_video, 0, p);
                            },
                        );
                    });
                    if showcase {
                        ui.add_space(8.0);
                        ui.allocate_ui_with_layout(vec2(ui.available_width(), avail_h.max(170.0)), egui::Layout::top_down(egui::Align::Min), |ui| {
                            theme::glass_card(
                                ui,
                                p,
                                Material::Floating,
                                tokens::RADIUS_PANEL as f32,
                                Margin::symmetric(12, 10),
                                |ui| {
                                    ui.set_min_size(vec2(ui.available_width(), (avail_h - 20.0).max(140.0)));
                                    ui.horizontal(|ui| {
                                        let (chip, _) = ui.allocate_exact_size(vec2(24.0, 24.0), egui::Sense::hover());
                                        glass::paint_glass(ui.painter(), chip, 7.0, &p.glass.control_active);
                                        icons
                                            .image_tinted(ctx, Icon::Doc, 14.0, p.icon_doc)
                                            .paint_at(ui, Rect::from_center_size(chip.center(), vec2(14.0, 14.0)));
                                        ui.add(egui::Label::new(RichText::new("项目计划.md").strong().color(p.text)).truncate());
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            theme::icon_button(ui, icons, Icon::Close, 12.0, p, "关闭预览（Tab）");
                                        });
                                    });
                                    ui.add_space(6.0);
                                    hairline(ui, p);
                                    ui.add_space(4.0);
                                    ui.label(RichText::new("文本预览 · 1.2 KB\n修改时间: 2026-12-23 18:20").size(11.5).color(p.text_muted));
                                    ui.add_space(6.0);
                                    let text = "# 项目计划\n\n- 统一 Liquid Glass 材质系统\n- 完成启动器、设置页、预览与截图工具条重构\n- 真机验证深色与浅色主题\n\n// 嵌入玻璃底板 + 等宽排版";
                                    theme::glass_card(
                                        ui,
                                        p,
                                        Material::Recessed,
                                        tokens::RADIUS_CARD as f32,
                                        Margin::symmetric(10, 8),
                                        |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.label(RichText::new(text).monospace().size(11.5).color(p.text));
                                        },
                                    );
                                    ui.add_space(8.0);
                                    theme::accent_button(ui, icons, Icon::ExternalLink, "用系统程序打开", p, true);
                                },
                            );
                        });
                    }
                });
                ui.add_space(8.0);

                // 交互控件面板（窗口高度不足时让位给结果列表）
                if showcase && !compact {
                    theme::glass_card(
                        ui,
                        p,
                        Material::Panel,
                        tokens::RADIUS_CARD as f32,
                        Margin::symmetric(14, 10),
                        |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
                                theme::section_header(ui, icons, Icon::Sparkles, "交互控件", "", p);
                                let mut on = true;
                                theme::glass_toggle(ui, &mut on, p);
                                let mut checked = true;
                                theme::glass_checkbox_with_icon(ui, icons, &mut checked, "排除 build 目录", p);
                                let mut fps = 30u32;
                                theme::glass_slider(ui, &mut fps, 15..=60, 190.0, " fps", p);
                                theme::progress_bar(ui, 0.78, 140.0, true, p);
                                theme::badge(ui, "运行中", p.success, p.success_soft);
                                theme::badge(ui, "已排除 12 条", p.warning, p.warning_soft);
                                theme::badge(ui, "失败", p.danger, p.danger_soft);
                            });
                        },
                    );
                }

                // 弹出菜单与工具提示（走 egui 实际 Frame::menu / Frame::popup 样式）
                if showcase && !compact {
                    let menu_pos = pos2((ui.max_rect().right() - 200.0).max(16.0), ui.max_rect().top() + 160.0);
                egui::Area::new(egui::Id::new("gallery_menu"))
                    .fixed_pos(menu_pos)
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        Frame::menu(&ctx.style()).show(ui, |ui| {
                            ui.set_min_width(150.0);
                            let _ = ui.selectable_label(false, RichText::new("复制").size(12.5).color(p.text));
                            let _ = ui.selectable_label(true, RichText::new("保存 PNG…").size(12.5).color(p.text));
                            ui.separator();
                            let _ = ui.selectable_label(false, RichText::new("关闭").size(12.5).color(p.text));
                        });
                        ui.add_space(8.0);
                        Frame::popup(&ctx.style()).show(ui, |ui| {
                            ui.label(RichText::new("打开所在文件夹").size(11.5).color(p.text));
                        });
                    });
                }
            });
        });

    // Toast 悬浮层
    if showcase {
        let toast_pos = ctx.screen_rect().right_bottom() + vec2(-22.0, -66.0);
        egui::Area::new(egui::Id::new("gallery_toast"))
        .pivot(egui::Align2::RIGHT_BOTTOM)
        .fixed_pos(toast_pos)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let mut spec = p.glass.floating.clone();
            spec.top = glass::lerp_color(spec.top, p.glass.control_hover.top, 0.35);
            spec.bottom = glass::lerp_color(spec.bottom, p.glass.control_hover.bottom, 0.35);
            spec.rim_a = glass::lerp_color(spec.rim_a, glass::scale_alpha(p.success, 0.55), 0.25);
            glass::glass_show(ui, &spec, tokens::RADIUS_CARD as f32, Margin::symmetric(14, 10), |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 9.0;
                    let (chip, _) = ui.allocate_exact_size(vec2(24.0, 24.0), egui::Sense::hover());
                    ui.painter().rect_filled(chip, CornerRadius::same(7), glass::scale_alpha(p.success, 0.22));
                    icons
                        .image_tinted(ctx, Icon::Check, 14.0, p.success)
                        .paint_at(ui, Rect::from_center_size(chip.center(), vec2(14.0, 14.0)));
                    ui.label(RichText::new("已复制路径: D:\\WorkSpace\\Craftools\\docs\\项目计划.md").size(12.5).color(p.text));
                });
            });
        });
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Scene {
    #[cfg(test)]
    Gallery,
    #[cfg(feature = "render")]
    SiteLauncher,
    Settings,
}

/// 离屏出图使用的示例索引统计（固定数值，不读取本机索引）。
fn mock_stats() -> craftools_index::IndexStats {
    craftools_index::IndexStats {
        entries: 820_000,
        files: 793_000,
        dirs: 27_000,
        cache_bytes: (34.4 * 1024.0 * 1024.0) as u64,
        scanning: false,
        progress_scanned: 0,
        progress_total: 0,
        ready: true,
        excluded_entries: 1_286,
        last_updated: 0,
    }
}

fn mock_file_item(
    name: &str,
    detail: &str,
    path: &str,
    size: u64,
    p: &Palette,
) -> crate::launcher::LauncherItem {
    let path_buf = PathBuf::from(path);
    let (icon, tint) = theme::file_icon(&path_buf, false, p);
    crate::launcher::LauncherItem {
        kind: crate::launcher::ItemKind::File,
        name: name.to_string(),
        detail: detail.to_string(),
        path: path_buf,
        is_dir: false,
        size,
        modified: 1_797_984_000,
        icon,
        tint,
        command: None,
        previewable: true,
        shell_icon_path: None,
        shell_is_dir: false,
        shell_is_app: false,
        note_action: None,
        pinned: false,
        clipboard_text: None,
    }
}

fn mock_items(p: &Palette) -> Vec<crate::launcher::LauncherItem> {
    vec![
        mock_file_item(
            "年度报告-2026.pdf",
            "D:\\Documents\\Work\\Reports",
            "D:\\Documents\\Work\\Reports\\年度报告-2026.pdf",
            1_200_000,
            p,
        ),
        mock_file_item(
            "Liquid Glass 设计稿.png",
            "D:\\WorkSpace\\Design\\Assets",
            "D:\\WorkSpace\\Design\\Assets\\Liquid Glass 设计稿.png",
            820_000,
            p,
        ),
        mock_file_item(
            "项目计划-2026.md",
            "D:\\WorkSpace\\Craftools\\docs",
            "D:\\WorkSpace\\Craftools\\docs\\项目计划-2026.md",
            1_280,
            p,
        ),
        mock_file_item(
            "recording_2026.mp4",
            "C:\\Users\\Kris\\Videos\\Craftools",
            "C:\\Users\\Kris\\Videos\\Craftools\\recording_2026.mp4",
            18_600_000,
            p,
        ),
        mock_file_item(
            "预算表-2026.xlsx",
            "D:\\WorkSpace\\Finance",
            "D:\\WorkSpace\\Finance\\预算表-2026.xlsx",
            46_080,
            p,
        ),
        mock_file_item(
            "release-2026.zip",
            "D:\\WorkSpace\\Craftools\\dist",
            "D:\\WorkSpace\\Craftools\\dist\\release-2026.zip",
            2_400_000,
            p,
        ),
        mock_file_item(
            "配置说明-2026.json",
            "D:\\WorkSpace\\Craftools\\config",
            "D:\\WorkSpace\\Craftools\\config\\配置说明-2026.json",
            640,
            p,
        ),
    ]
}

static MOCK_PACK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 构造只用于离屏渲染的示例应用：走与真实窗口相同的 `ui::render_ui` / `settings::ui_settings`
/// 绘制代码，不发事件、不读写配置与真实索引；仅组件包管理器需要一个临时目录，渲染结束后删除。
fn make_mock_app(
    ctx: &egui::Context,
    mode: ThemeMode,
    liquid: bool,
    scene: Scene,
    packs_dir: PathBuf,
) -> crate::app::CraftoolsApp {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    let palette = Palette::for_mode(mode).with_liquid(liquid);
    let (emitter, events_rx) = crate::hotkeys::Emitter::new(ctx.clone());
    let view = if matches!(scene, Scene::Settings) {
        crate::app::View::Settings
    } else {
        crate::app::View::Launcher
    };
    let mut app = crate::app::CraftoolsApp {
        config: craftools_core::AppConfig::default(),
        engine: None,
        engine_error: None,
        packs: craftools_packs::PackManager::new(
            packs_dir,
            craftools_packs::PackManager::builtin_manifest(),
        ),
        emitter,
        events_rx,
        view,
        theme_pref: match mode {
            ThemeMode::Dark => ThemePreference::Dark,
            ThemeMode::Light => ThemePreference::Light,
        },
        system_light: mode == ThemeMode::Light,
        theme: mode,
        theme_sync: Arc::new(craftools_ui::ThemeSync::new(
            match mode {
                ThemeMode::Dark => craftools_ui::ThemeMode::Dark,
                ThemeMode::Light => craftools_ui::ThemeMode::Light,
            },
            liquid,
            liquid,
        )),
        palette,
        query: "2026".to_string(),
        category: crate::launcher::Category::All,
        items: Vec::new(),
        apps: Vec::new(),
        notes: Vec::new(),
        selected: 0,
        scroll_to_selected: false,
        last_search_us: 4_200,
        focus_search: false,
        list_mode: false,
        preview_open: false,
        preview: crate::preview::PreviewState::new(),
        preview_window: Arc::new(Mutex::new(crate::preview::PreviewWindowState::new())),
        preview_window_visible: false,
        preview_window_pos: None,
        recognize_window: None,
        launcher_window: None,
        launcher_focus_nonce: 0,
        launcher_dirty: false,
        last_launcher_sync: Instant::now(),
        status_msg: None,
        window_visible: true,
        window_focused: true,
        closing: false,
        recorder: None,
        recording_ui: None,
        record_manager: None,
        video_editor_error: None,
        note_inline_editor: None,
        settings: crate::settings::SettingsState::default(),
        settings_tab: crate::settings::SettingsTab::Index,
        icons: IconCache::new(),
        awake: craftools_core::AwakeController::new(),
        awake_active: Arc::new(AtomicBool::new(false)),
        awake_state: Arc::new(Mutex::new(crate::hotkeys::TrayAwakeState::default())),
        tray_control: None,
        first_frame: false,
        stats_cache: Some((Instant::now(), mock_stats())),
        memory_cache: Some((Instant::now(), 48 * 1024 * 1024)),
        last_paint: Instant::now(),
        hotkey_capture: None,
        glass_supported: liquid,
        last_chrome_size: None,
        window_alpha: 1.0,
        hide_pending: None,
        ime_commit_at: None,
    };
    app.items = mock_items(&app.palette);
    app.sync_settings_buffers();
    app
}

fn is_gallery_scene(scene: Scene) -> bool {
    #[cfg(test)]
    {
        matches!(scene, Scene::Gallery)
    }
    #[cfg(not(test))]
    {
        let _ = scene;
        false
    }
}

pub(crate) fn render_scenario(
    scene: Scene,
    mode: ThemeMode,
    liquid: bool,
    w_pts: f32,
    h_pts: f32,
    ppp: f32,
    out_path: Option<&PathBuf>,
) -> (usize, usize, Vec<u8>) {
    let ctx = egui::Context::default();
    crate::app::setup_fonts(&ctx);
    let p = Palette::for_mode(mode).with_liquid(liquid);
    theme::apply(&ctx, &p);
    ctx.set_pixels_per_point(ppp);
    #[cfg(test)]
    let mut icons = IconCache::new();
    let mut textures: HashMap<TextureId, Tex> = HashMap::new();
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(w_pts, h_pts));
    let gallery = is_gallery_scene(scene);
    let pack_seq = MOCK_PACK_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let packs_dir = std::env::temp_dir().join(format!(
        "craftools-render-packs-{}-{pack_seq}",
        std::process::id()
    ));
    let mut app = if gallery {
        None
    } else {
        Some(make_mock_app(&ctx, mode, liquid, scene, packs_dir.clone()))
    };
    let mut output = None;
    for pass in 0..5 {
        let mut raw = egui::RawInput {
            screen_rect: Some(rect),
            time: Some(pass as f64 * 0.25),
            ..Default::default()
        };
        raw.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(ppp),
                inner_rect: Some(rect),
                focused: Some(true),
                ..Default::default()
            },
        );
        let out = ctx.run(raw, |ctx| {
            if gallery {
                #[cfg(test)]
                draw_gallery(ctx, &p, &mut icons, true);
            } else if let Some(app) = app.as_mut() {
                // 示例统计每帧刷新，避免多帧离屏渲染耗时超过缓存有效期后回退为空统计。
                app.stats_cache = Some((std::time::Instant::now(), mock_stats()));
                if app.view == crate::app::View::Launcher {
                    app.focus_search = true;
                }
                crate::ui::render_ui(app, ctx);
            }
        });
        apply_textures(&mut textures, &out.textures_delta);
        output = Some(out);
    }
    if let Some(app) = app {
        app.awake.shutdown();
        drop(app);
    }
    if !gallery {
        let _ = std::fs::remove_dir_all(&packs_dir);
    }
    let out = output.expect("at least one frame");
    let prims = ctx.tessellate(out.shapes, ppp);
    let out_w = (w_pts * ppp).round() as usize;
    let out_h = (h_pts * ppp).round() as usize;
    let bg = wallpaper(out_w, out_h);
    let rgba = rasterize(&prims, &textures, out_w, out_h, ppp, &bg);
    if let Some(path) = out_path {
        let img = ColorImage::from_rgba_unmultiplied([out_w, out_h], &rgba);
        let raw_bytes: Vec<u8> = img.pixels.iter().flat_map(|c| [c.r(), c.g(), c.b(), c.a()]).collect();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = image::save_buffer(path, &raw_bytes, out_w as u32, out_h as u32, image::ColorType::Rgba8);
    }
    (out_w, out_h, rgba)
}

/// `--render`: 把界面离屏画成 PNG（供官网/商店出图；仅在 `render` feature 下编译，不进 release）。
/// 参数：`Craftools --render <out.png> [--view launcher|settings] [--theme dark|light] [--frosted] [--width N] [--height N] [--scale N]`
#[cfg(feature = "render")]
pub(crate) fn run_from_args(args: &[String]) -> Option<i32> {
    let at = args.iter().position(|a| a == "--render")?;
    let rest = &args[at + 1..];
    Some(match shot(rest) {
        Ok((out, scene, mode, liquid, width, height, scale)) => {
            render_scenario(scene, mode, liquid, width, height, scale, Some(&out));
            if out.is_file() {
                println!("{}", out.display());
                0
            } else {
                eprintln!("render failed: {} was not written", out.display());
                1
            }
        }
        Err(message) => {
            eprintln!("{message}");
            eprintln!("usage: Craftools --render <out.png> [--view launcher|settings] [--theme dark|light] [--frosted] [--width N] [--height N] [--scale N]");
            2
        }
    })
}

#[cfg(feature = "render")]
#[allow(clippy::type_complexity)]
fn shot(
    rest: &[String],
) -> Result<(PathBuf, Scene, ThemeMode, bool, f32, f32, f32), String> {
    let out = rest
        .first()
        .filter(|value| !value.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| "missing output path after --render".to_string())?;
    let mut scene = Scene::SiteLauncher;
    let mut mode = ThemeMode::Dark;
    let mut liquid = true;
    let mut width = 860.0f32;
    let mut height = 580.0f32;
    let mut scale = 1.0f32;
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--view" => {
                i += 1;
                scene = match rest.get(i).map(String::as_str) {
                    Some("launcher") => Scene::SiteLauncher,
                    Some("settings") => Scene::Settings,
                    other => return Err(format!("unknown view: {other:?} (expected launcher|settings)")),
                };
            }
            "--theme" => {
                i += 1;
                mode = match rest.get(i).map(String::as_str) {
                    Some("dark") => ThemeMode::Dark,
                    Some("light") => ThemeMode::Light,
                    other => return Err(format!("unknown theme: {other:?} (expected dark|light)")),
                };
            }
            "--liquid" => liquid = true,
            "--frosted" => liquid = false,
            "--width" => {
                i += 1;
                width = parse_num(rest.get(i), "--width", 320.0, 4096.0)?;
            }
            "--height" => {
                i += 1;
                height = parse_num(rest.get(i), "--height", 240.0, 4096.0)?;
            }
            "--scale" => {
                i += 1;
                scale = parse_num(rest.get(i), "--scale", 1.0, 4.0)?;
            }
            other => return Err(format!("unknown option: {other}")),
        }
        i += 1;
    }
    Ok((out, scene, mode, liquid, width, height, scale))
}

#[cfg(feature = "render")]
fn parse_num(value: Option<&String>, name: &str, min: f32, max: f32) -> Result<f32, String> {
    let raw = value.ok_or_else(|| format!("{name} needs a number"))?;
    let parsed: f32 = raw
        .parse()
        .map_err(|_| format!("{name} expects a number, got {raw:?}"))?;
    if !parsed.is_finite() || parsed < min || parsed > max {
        return Err(format!("{name} must be in {min}..={max}, got {raw}"));
    }
    Ok(parsed)
}

