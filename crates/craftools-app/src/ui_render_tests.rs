//! 离屏视觉回归：用 egui 的真实布局与网格输出（`Context::run` + `tessellate`）做软件光栅化，
//! 生成深/浅主题、液态/毛玻璃、不同窗口尺寸与 DPI 缩放下主要材质与控件的快照。
//!
//! 目的：在无头/不可交互环境中也能机器化验证 Liquid Glass 分层、对比度、圆角与布局，
//! 不依赖窗口焦点或桌面会话；设置 `CRAFTOOLS_UI_SNAPSHOT_DIR` 时把 PNG 快照写入该目录。
//! 不使用任何第三方渲染依赖，测试默认只做像素级不变量断言。

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui::{
    self, pos2, vec2, Color32, ColorImage, CornerRadius, Frame, Margin, Pos2, Rect, RichText, TextureId,
};
use craftools_icons::Icon;

use crate::glass::{self, tokens, Material};
use crate::icons::IconCache;
use crate::theme::{self, ButtonKind, Palette, ThemeMode};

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
fn wallpaper(w: usize, h: usize) -> Vec<u8> {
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

fn hairline(ui: &mut egui::Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
    let line = glass::premul(p.text_muted.r(), p.text_muted.g(), p.text_muted.b(), 64);
    let half = Rect::from_min_size(rect.min, vec2(rect.width() * 0.5, 1.0));
    let half2 = Rect::from_min_size(pos2(rect.center().x, rect.min.y), vec2(rect.width() * 0.5, 1.0));
    glass::paint_rounded_gradient(ui.painter(), half, 0.0, glass::CLEAR, line, false);
    glass::paint_rounded_gradient(ui.painter(), half2, 0.0, line, glass::CLEAR, false);
}

/// 用真实主题组件搭建一页覆盖所有材质与控件的展示面板（与启动器/设置页同一 API）。
fn draw_gallery(ctx: &egui::Context, p: &Palette, icons: &mut IconCache) {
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
                let search_w = ui.available_width() - 320.0;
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
                    ui.add_space(4.0);
                    theme::button(ui, Some(icons), Some(Icon::Settings), "设置页", p, ButtonKind::Primary);
                    theme::button(ui, None, None, "次要", p, ButtonKind::Secondary);
                    theme::button(ui, None, None, "幽灵", p, ButtonKind::Ghost);
                });
                ui.add_space(10.0);

                // 结果面板 + 悬浮预览面板
                let compact = ui.available_height() < 300.0;
                let avail_h = ui.available_height() - if compact { 0.0 } else { 144.0 };
                ui.horizontal_top(|ui| {
                    let full_w = ui.available_width();
                    let left_w = ((full_w * 0.56) as i32 as f32).max(260.0);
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
                });
                ui.add_space(8.0);

                // 交互控件面板（窗口高度不足时让位给结果列表）
                if !compact {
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
                if !compact {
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

#[derive(Clone, Copy)]
enum Scene {
    Gallery,
    Settings,
}

fn settings_nav_demo(
    ui: &mut egui::Ui,
    icons: &mut IconCache,
    icon: Icon,
    label: &str,
    active: bool,
    p: &Palette,
    width: f32,
) {
    let ctx = ui.ctx().clone();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 36.0), egui::Sense::hover());
    let spec = if active {
        p.glass.control_active.clone()
    } else {
        p.glass.control.clone()
    };
    glass::paint_glass(ui.painter(), rect, tokens::RADIUS_CONTROL as f32, &spec);
    if active {
        let bar = Rect::from_min_size(pos2(rect.min.x + 4.0, rect.center().y - 8.0), vec2(3.0, 16.0));
        ui.painter().rect_filled(bar, CornerRadius::same(2), p.accent);
    }
    let icon_rect = Rect::from_center_size(pos2(rect.min.x + 23.0, rect.center().y), vec2(15.0, 15.0));
    icons
        .image_tinted(&ctx, icon, 15.0, if active { p.accent } else { p.text_muted })
        .paint_at(ui, icon_rect);
    ui.painter().text(
        pos2(rect.min.x + 43.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        if active { p.text } else { p.text_secondary },
    );
}

fn keycap_demo(ui: &mut egui::Ui, label: &str, recording: bool, p: &Palette) {
    let mut spec = p.glass.recessed.clone();
    if recording {
        spec.rim_a = glass::lerp_color(spec.rim_a, glass::scale_alpha(p.accent, 0.9), 1.0);
        spec.bevel += 0.4;
    }
    glass::glass_show(ui, &spec, 8.0, Margin::symmetric(10, 5), |ui| {
        ui.label(RichText::new(label).monospace().size(12.0).color(if recording { p.accent } else { p.text }));
    });
}

/// 设置页同款结构：独立左侧导航玻璃层 + 右侧卡片分组、输入框、开关、滑块与键帽。
fn draw_settings(ctx: &egui::Context, p: &Palette, icons: &mut IconCache) {
    theme::paint_window_glass(ctx, p, 1.0);
    egui::TopBottomPanel::top("s_top")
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
                        theme::icon_button(ui, icons, Icon::ArrowLeft, 15.0, p, "返回搜索启动器（Esc）");
                        let (chip, _) = ui.allocate_exact_size(vec2(26.0, 26.0), egui::Sense::hover());
                        glass::paint_glass(ui.painter(), chip, 8.0, &p.glass.control_active);
                        icons
                            .image_tinted(ctx, Icon::Settings, 15.0, p.accent)
                            .paint_at(ui, Rect::from_center_size(chip.center(), vec2(15.0, 15.0)));
                        ui.label(RichText::new("设置").strong().size(15.0).color(p.text));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            theme::icon_button(ui, icons, Icon::Close, 15.0, p, "隐藏到托盘（Esc）");
                            theme::icon_button(ui, icons, Icon::Moon, 15.0, p, "切换深色 / 浅色主题");
                        });
                    });
                },
            );
        });
    egui::TopBottomPanel::bottom("s_bottom")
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
                        theme::badge(ui, "配置已保存", p.success, p.success_soft);
                        theme::badge(ui, "config.json", p.text_muted, p.surface_alt);
                        if ui.available_width() >= 200.0 {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new("更改即时生效并写入本机配置").size(11.0).color(p.text_muted));
                            });
                        }
                    });
                },
            );
        });
    egui::CentralPanel::default()
        .frame(Frame::NONE.inner_margin(Margin { left: 10, right: 10, top: 4, bottom: 0 }))
        .show(ctx, |ui| {
            let avail = ui.available_size();
            ui.horizontal(|ui| {
                let nav_w = 186.0;
                theme::glass_card(
                    ui,
                    p,
                    Material::Panel,
                    tokens::RADIUS_PANEL as f32,
                    Margin::symmetric(8, 12),
                    |ui| {
                        ui.set_width(nav_w);
                        ui.set_min_height((avail.y - 24.0).max(0.0));
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                let (chip, _) = ui.allocate_exact_size(vec2(26.0, 26.0), egui::Sense::hover());
                                glass::paint_glass(ui.painter(), chip, 8.0, &p.glass.control_active);
                                icons
                                    .image_tinted(ctx, Icon::Settings, 15.0, p.accent)
                                    .paint_at(ui, Rect::from_center_size(chip.center(), vec2(15.0, 15.0)));
                                ui.label(RichText::new("设置").strong().size(16.0).color(p.text));
                            });
                            ui.add_space(8.0);
                            hairline(ui, p);
                            ui.add_space(8.0);
                            let nav_scroll_h = ui.available_height().max(0.0);
                            egui::ScrollArea::vertical()
                                .id_salt("s_nav_scroll")
                                .auto_shrink([false, false])
                                .max_height(nav_scroll_h)
                                .show(ui, |ui| {
                                    for (idx, (ic, label)) in [
                                        (Icon::Sparkles, "启动器与书签"),
                                        (Icon::Database, "搜索索引"),
                                        (Icon::Camera, "截图与录屏"),
                                        (Icon::Coffee, "保持唤醒"),
                                        (Icon::Package, "组件包"),
                                        (Icon::Keyboard, "快捷键"),
                                        (Icon::Info, "关于与更新"),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    {
                                        let item_w = (nav_w - 4.0).min(ui.available_width());
                                        settings_nav_demo(ui, icons, ic, label, idx == 2, p, item_w);
                                    }
                                    ui.add_space(8.0);
                                    hairline(ui, p);
                                    ui.add_space(8.0);
                                    ui.vertical_centered(|ui| {
                                        theme::badge(ui, "Craftools v0.1.0", p.text_muted, p.surface_alt);
                                    });
                                });
                        });
                    },
                );
                ui.add_space(10.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), avail.y),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("s_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                // 卡片 1：外观与材质
                                theme::glass_card(
                                    ui,
                                    p,
                                    Material::Panel,
                                    tokens::RADIUS_PANEL as f32,
                                    Margin::symmetric(16, 14),
                                    |ui| {
                                        ui.set_width(ui.available_width());
                                        theme::section_header(ui, icons, Icon::Sparkles, "外观与材质", "", p);
                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new("主题").size(12.5).color(p.text_secondary));
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                theme::glass_pill(ui, None, None, "浅色", false, p, 28.0);
                                                theme::glass_pill(ui, None, None, "跟随系统", false, p, 28.0);
                                                theme::glass_pill(ui, None, None, "深色", true, p, 28.0);
                                            });
                                        });
                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new("液态玻璃").size(12.5).color(p.text_secondary));
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                let mut on = true;
                                                theme::glass_toggle(ui, &mut on, p);
                                            });
                                        });
                                        ui.label(
                                            RichText::new("开启后使用方向性高光与折射层；关闭则回退为高不透明度毛玻璃。")
                                                .size(11.5)
                                                .color(p.text_muted),
                                        );
                                    },
                                );
                                ui.add_space(12.0);
                                // 卡片 2：搜索索引
                                theme::glass_card(
                                    ui,
                                    p,
                                    Material::Panel,
                                    tokens::RADIUS_PANEL as f32,
                                    Margin::symmetric(16, 14),
                                    |ui| {
                                        ui.set_width(ui.available_width());
                                        theme::section_header(ui, icons, Icon::Database, "搜索索引", "", p);
                                        ui.add_space(6.0);
                                        ui.label(RichText::new("索引根目录").size(11.5).color(p.text_muted));
                                        for (idx, root) in ["C:\\Users\\Kris\\Documents", "D:\\WorkSpace"].into_iter().enumerate() {
                                            ui.horizontal(|ui| {
                                                let mut path = root.to_string();
                                                let edit_w = (ui.available_width() - 78.0).max(80.0);
                                                let salt = format!("s_root_{idx}");
                                                theme::glass_text_edit(ui, p, &salt, &mut path, "", edit_w, 0);
                                                theme::button(ui, None, None, "移除", p, ButtonKind::Ghost);
                                            });
                                        }
                                        ui.add_space(4.0);
                                        theme::button(ui, Some(icons), Some(Icon::Folder), "添加目录", p, ButtonKind::Secondary);
                                        ui.add_space(8.0);
                                        let mut rule1 = true;
                                        let mut rule2 = false;
                                        theme::glass_checkbox_with_icon(ui, icons, &mut rule1, "排除 node_modules 与 target", p);
                                        theme::glass_checkbox_with_icon(ui, icons, &mut rule2, "排除 .git 目录", p);
                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            theme::progress_bar(ui, 0.74, 220.0, true, p);
                                            ui.label(RichText::new("索引扫描 74%").size(12.0).color(p.text_secondary));
                                        });
                                    },
                                );
                                ui.add_space(12.0);
                                // 卡片 3：截图与录屏
                                theme::glass_card(
                                    ui,
                                    p,
                                    Material::Panel,
                                    tokens::RADIUS_PANEL as f32,
                                    Margin::symmetric(16, 14),
                                    |ui| {
                                        ui.set_width(ui.available_width());
                                        theme::section_header(ui, icons, Icon::Camera, "截图与录屏", "", p);
                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new("录屏帧率").size(12.5).color(p.text_secondary));
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                let mut fps = 30u32;
                                                theme::glass_slider(ui, &mut fps, 15..=60, 190.0, " fps", p);
                                            });
                                        });
                                        ui.add_space(4.0);
                                        ui.label(RichText::new("截图保存目录").size(11.5).color(p.text_muted));
                                        let mut dir = "C:\\Users\\Kris\\Pictures\\Craftools\\Screenshots".to_string();
                                        theme::glass_text_edit(ui, p, "s_dir", &mut dir, "", ui.available_width(), 0);
                                    },
                                );
                                ui.add_space(12.0);
                                // 卡片 4：快捷键
                                theme::glass_card(
                                    ui,
                                    p,
                                    Material::Panel,
                                    tokens::RADIUS_PANEL as f32,
                                    Margin::symmetric(16, 14),
                                    |ui| {
                                        ui.set_width(ui.available_width());
                                        theme::section_header(ui, icons, Icon::Keyboard, "快捷键", "", p);
                                        ui.add_space(6.0);
                                        for (label, keys, rec) in [
                                            ("呼出启动器", "Alt + Space", false),
                                            ("区域截图", "F1", false),
                                            ("开始 / 结束录屏", "F9", true),
                                        ] {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(label).size(12.5).color(p.text_secondary));
                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                    keycap_demo(ui, keys, rec, p);
                                                });
                                            });
                                            ui.add_space(4.0);
                                        }
                                        ui.horizontal(|ui| {
                                            theme::accent_button(ui, icons, Icon::Check, "保存设置", p, true);
                                            theme::text_button(ui, "取消", p, ButtonKind::Ghost);
                                            theme::text_button(ui, "恢复默认", p, ButtonKind::Secondary);
                                        });
                                    },
                                );
                                ui.add_space(16.0);
                            });
                    },
                );
            });
        });
}

fn render_scenario(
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
    let mut icons = IconCache::new();
    let mut textures: HashMap<TextureId, Tex> = HashMap::new();
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(w_pts, h_pts));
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
        let out = ctx.run(raw, |ctx| match scene {
            Scene::Gallery => draw_gallery(ctx, &p, &mut icons),
            Scene::Settings => draw_settings(ctx, &p, &mut icons),
        });
        apply_textures(&mut textures, &out.textures_delta);
        output = Some(out);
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

fn snapshot_dir() -> Option<PathBuf> {
    std::env::var_os("CRAFTOOLS_UI_SNAPSHOT_DIR").map(PathBuf::from)
}

#[test]
fn offscreen_snapshots_render_all_themes_sizes_and_scales() {
    let dir = snapshot_dir();
    let scenarios: [(Scene, ThemeMode, bool, f32, f32, f32, &str); 12] = [
        (Scene::Gallery, ThemeMode::Dark, true, 860.0, 580.0, 1.0, "gallery_dark_liquid_860x580@1.0"),
        (Scene::Gallery, ThemeMode::Light, true, 860.0, 580.0, 1.0, "gallery_light_liquid_860x580@1.0"),
        (Scene::Gallery, ThemeMode::Dark, true, 640.0, 420.0, 1.0, "gallery_dark_liquid_640x420@1.0"),
        (Scene::Gallery, ThemeMode::Light, true, 1100.0, 720.0, 1.0, "gallery_light_liquid_1100x720@1.0"),
        (Scene::Gallery, ThemeMode::Dark, true, 860.0, 580.0, 1.5, "gallery_dark_liquid_860x580@1.5"),
        (Scene::Gallery, ThemeMode::Light, true, 860.0, 580.0, 1.25, "gallery_light_liquid_860x580@1.25"),
        (Scene::Gallery, ThemeMode::Dark, false, 860.0, 580.0, 1.0, "gallery_dark_frosted_860x580@1.0"),
        (Scene::Gallery, ThemeMode::Light, false, 860.0, 580.0, 1.0, "gallery_light_frosted_860x580@1.0"),
        (Scene::Settings, ThemeMode::Dark, true, 860.0, 580.0, 1.0, "settings_dark_liquid_860x580@1.0"),
        (Scene::Settings, ThemeMode::Light, true, 860.0, 580.0, 1.0, "settings_light_liquid_860x580@1.0"),
        (Scene::Settings, ThemeMode::Dark, true, 640.0, 420.0, 1.0, "settings_dark_liquid_640x420@1.0"),
        (Scene::Settings, ThemeMode::Light, false, 860.0, 580.0, 1.0, "settings_light_frosted_860x580@1.0"),
    ];
    for (scene, mode, liquid, w, h, scale, name) in scenarios {
        let path = dir.as_ref().map(|d| d.join(format!("{name}.png")));
        let (ow, oh, rgba) = render_scenario(scene, mode, liquid, w, h, scale, path.as_ref());
        assert_eq!(ow, (w * scale).round() as usize);
        assert_eq!(oh, (h * scale).round() as usize);
        assert_eq!(rgba.len(), ow * oh * 4);
        // 画面必须包含明显的亮度层次（玻璃高光、文字、壁纸透出），而不是纯色帧。
        let mut min_l = 255u8;
        let mut max_l = 0u8;
        for px in rgba.as_chunks::<4>().0.iter().step_by(37) {
            let l = ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8;
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
        assert!(max_l.saturating_sub(min_l) > 40, "{name}: contrast too flat");
    }
}

#[test]
fn hovering_child_action_button_keeps_parent_row_hover_active() {
    // 结果列表行尾的操作按钮是行内的子控件，且只在 hover 时渲染。若仅以父行
    // `Response::hovered()` 判断，指针移到按钮上时父行会让出最上层 hover，导致按钮
    // 消失又重新出现（抽动）。行的 hover 必须用矩形包含判断并覆盖子控件区域。
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(500.0, 200.0));
    let child_rect = Rect::from_min_size(pos2(360.0, 29.0), vec2(26.0, 26.0));
    let pointer = child_rect.center();
    let mut saw_child_hovered = false;
    let mut saw_row_hover_active = false;
    for pass in 0..3 {
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(pass as f64 * 0.05),
            events: vec![egui::Event::PointerMoved(pointer)],
            ..Default::default()
        };
        raw.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(1.0),
                inner_rect: Some(screen),
                focused: Some(true),
                ..Default::default()
            },
        );
        let _ = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (rect, resp) =
                    ui.allocate_exact_size(vec2(400.0, 44.0), egui::Sense::click());
                let child_resp = ui.interact(
                    Rect::from_min_size(
                        pos2(rect.min.x + 350.0, rect.min.y + 9.0),
                        vec2(26.0, 26.0),
                    ),
                    ui.id().with("row_child_action"),
                    egui::Sense::click(),
                );
                // 列表真实实现使用的 hover 判定：父响应或整行矩形（无视同层子控件遮挡）。
                let row_hover_active = crate::ui::row_hover_active(ui, &resp, rect);
                if child_resp.hovered() && row_hover_active {
                    saw_child_hovered = true;
                    saw_row_hover_active = true;
                }
            });
        });
    }
    assert!(saw_child_hovered, "pointer over child action button should hover it");
    assert!(
        saw_row_hover_active,
        "parent row hover must stay active while pointer is over its action button"
    );
}

#[test]
fn corner_pixels_preserve_wallpaper_outside_window_radius() {
    // 圆角区域外的像素保持桌面背景（预乘混合后仍与壁纸一致），验证窗口圆角裁剪视觉。
    let (_, _, rgba) = render_scenario(Scene::Gallery, ThemeMode::Dark, true, 860.0, 580.0, 1.0, None);
    let bg = wallpaper(860, 580);
    let corner = 0usize;
    for ch in 0..3 {
        let diff = (rgba[corner * 4 + ch] as i32 - bg[corner * 4 + ch] as i32).abs();
        assert!(diff <= 12, "corner channel {ch} differs from wallpaper by {diff}");
    }
}
