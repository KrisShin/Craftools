//! 离屏视觉回归测试：绘制与软件光栅化共用 `render` 模块（`--render` 命令行也走同一份代码）。
//! 设置 `CRAFTOOLS_UI_SNAPSHOT_DIR` 时把 PNG 快照写入该目录，否则只做像素级不变量断言。

use std::path::PathBuf;

use eframe::egui::{self, pos2, vec2, Pos2, Rect};

use crate::render::{render_scenario, wallpaper, Scene};
use crate::theme::ThemeMode;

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
