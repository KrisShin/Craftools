//! 离屏样式画廊集成测试：无桌面会话依赖，验证 WIC + D2D 目标可渲染、DPI 缩放尺寸正确、
//! 毛玻璃降级比液态玻璃更不透明、图标位图缓存生效，并可选输出对照 PNG。

// MSRV 1.85 尚无稳定 `slice::as_chunks`，继续使用 `chunks_exact(4)` 读取像素。
#![allow(clippy::chunks_exact_to_as_chunks)]

use craftools_icons::Icon;
use craftools_ui::gallery::{draw_style_gallery, wallpaper_bgra};
use craftools_ui::{Color, GfxDevice, IconCache, Palette, ThemeMode};

fn render(theme: ThemeMode, liquid: bool, w: f32, h: f32, scale: f32, wallpaper: bool) -> craftools_ui::Offscreen {
    let gfx = GfxDevice::new().expect("D3D11/D2D 设备应可创建");
    let palette = Palette::for_mode(theme).with_liquid(liquid);
    let mut icons = IconCache::new();
    gfx.render_offscreen(w, h, scale, Color::TRANSPARENT, |canvas| {
        draw_style_gallery(canvas, &palette, &mut icons, wallpaper);
    })
    .expect("离屏渲染应成功")
}

fn distinct_colors(os: &craftools_ui::Offscreen) -> usize {
    let rgba = os.read_rgba().expect("读取 RGBA 应成功");
    let mut set = std::collections::HashSet::new();
    for px in rgba.chunks_exact(4).step_by(97) {
        set.insert([px[0], px[1], px[2], px[3]]);
    }
    set.len()
}

#[test]
fn wallpaper_gradient_matches_egui_reference_at_known_corners() {
    let px = wallpaper_bgra(10, 10);
    // 左上角 (0,0)：r=26+0+40=66, g=44+80=124, b=90 => BGRA
    assert_eq!(&px[0..4], &[90, 124, 66, 255]);
    // 右下角 (9,9)：无光斑影响区域内，r>=26, g>=44, b>=90；这里仅验证不透明且通道顺序正确
    let last = &px[px.len() - 4..];
    assert_eq!(last[3], 255);
    assert_ne!(px[0..4], px[px.len() - 4..]);
}

#[test]
fn offscreen_gallery_renders_rich_pixels_for_all_theme_variants() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        for liquid in [true, false] {
            let os = render(mode, liquid, 430.0, 290.0, 1.0, true);
            assert_eq!(os.size_px(), (430, 290));
            let colors = distinct_colors(&os);
            assert!(colors > 200, "{mode:?} liquid={liquid} 颜色过少: {colors}");
            let rgba = os.read_rgba().unwrap();
            assert!(rgba.chunks_exact(4).all(|p| p[3] == 255), "铺壁纸后应完全不透明");
        }
    }
}

#[test]
fn frosted_fallback_is_more_opaque_than_liquid_on_window_glass() {
    let liquid = render(ThemeMode::Dark, true, 320.0, 240.0, 1.0, false);
    let frosted = render(ThemeMode::Dark, false, 320.0, 240.0, 1.0, false);
    let l_px = liquid.read_rgba().unwrap();
    let f_px = frosted.read_rgba().unwrap();
    // 取左侧窗口边缘玻璃区域（x=3..7, y=100..140），无面板遮挡：比较平均 alpha
    let mut l_sum = 0u64;
    let mut f_sum = 0u64;
    let mut n = 0u64;
    for y in 100..140 {
        for x in 3..8 {
            let i = ((y * 320 + x) * 4) as usize;
            l_sum += l_px[i + 3] as u64;
            f_sum += f_px[i + 3] as u64;
            n += 1;
        }
    }
    let l_avg = l_sum as f64 / n as f64;
    let f_avg = f_sum as f64 / n as f64;
    assert!(l_avg > 60.0, "液态玻璃窗口底板应带透明度，实测 {l_avg:.1}");
    assert!(f_avg > l_avg + 60.0, "毛玻璃兜底应显著更不透明：liquid={l_avg:.1} frosted={f_avg:.1}");
}

#[test]
fn offscreen_scale_multiplies_physical_pixel_size_without_changing_layout() {
    let gfx = GfxDevice::new().unwrap();
    let palette = Palette::for_mode(ThemeMode::Light);
    let mut icons = IconCache::new();
    for (scale, expect) in [(1.0f32, (860u32, 580u32)), (1.25, (1075, 725)), (1.5, (1290, 870))] {
        let os = gfx
            .render_offscreen(860.0, 580.0, scale, Color::TRANSPARENT, |canvas| {
                draw_style_gallery(canvas, &palette, &mut icons, true);
            })
            .unwrap();
        assert_eq!(os.size_px(), expect, "scale={scale}");
        let colors = distinct_colors(&os);
        assert!(colors > 100, "scale={scale} 渲染内容异常");
    }
}

#[test]
fn icon_cache_reuses_bitmap_for_identical_icon_size_and_color() {
    let gfx = GfxDevice::new().unwrap();
    let mut icons = IconCache::new();
    let os = gfx
        .render_offscreen(64.0, 64.0, 1.0, Color::TRANSPARENT, |canvas| {
            let rt = canvas.rt;
            icons.draw(rt, Icon::Search, 8.0, 8.0, 24.0, Color::WHITE, 1.0);
            icons.draw(rt, Icon::Search, 30.0, 8.0, 24.0, Color::WHITE, 1.0);
            icons.draw(rt, Icon::Search, 8.0, 30.0, 24.0, Color::from_rgb(255, 0, 0), 1.0);
        })
        .unwrap();
    assert_eq!(icons.len(), 2, "同图标同尺寸同色应命中缓存，不同颜色另建一份");
    let rgba = os.read_rgba().unwrap();
    let opaque = rgba.chunks_exact(4).filter(|p| p[3] > 64).count();
    assert!(opaque > 100, "图标应实际光栅化出可见像素，opaques={opaque}");
    // 红色图标像素应偏红
    let mut red_found = false;
    for (idx, px) in rgba.chunks_exact(4).enumerate() {
        let x = idx % 64;
        let y = idx / 64;
        if (8..32).contains(&x) && (30..54).contains(&y) && px[3] > 128 && px[0] > px[2] + 40 {
            red_found = true;
            break;
        }
    }
    assert!(red_found, "着色后的图标应带目标颜色");
    icons.clear();
    assert!(icons.is_empty());
}

#[test]
fn offscreen_png_output_can_be_written_when_snapshot_dir_is_set() {
    let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") else {
        // 未指定输出目录时只验证 PNG 编码可写临时文件
        let os = render(ThemeMode::Dark, true, 320.0, 240.0, 1.0, true);
        let dir = std::env::temp_dir().join(format!("craftools-ui-snapshot-{}", std::process::id()));
        let path = dir.join("gallery_check.png");
        os.save_png(&path).expect("PNG 应可写入临时目录");
        let meta = std::fs::metadata(&path).unwrap();
        assert!(meta.len() > 1024);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    let out_dir = std::path::PathBuf::from(dir);
    let cases: [(&str, ThemeMode, bool, f32, f32, f32); 8] = [
        ("gallery_dark_liquid_860x580@1.0", ThemeMode::Dark, true, 860.0, 580.0, 1.0),
        ("gallery_light_liquid_860x580@1.0", ThemeMode::Light, true, 860.0, 580.0, 1.0),
        ("gallery_dark_liquid_640x420@1.0", ThemeMode::Dark, true, 640.0, 420.0, 1.0),
        ("gallery_light_liquid_1100x720@1.0", ThemeMode::Light, true, 1100.0, 720.0, 1.0),
        ("gallery_dark_liquid_860x580@1.5", ThemeMode::Dark, true, 860.0, 580.0, 1.5),
        ("gallery_light_liquid_860x580@1.25", ThemeMode::Light, true, 860.0, 580.0, 1.25),
        ("gallery_dark_frosted_860x580@1.0", ThemeMode::Dark, false, 860.0, 580.0, 1.0),
        ("gallery_light_frosted_860x580@1.0", ThemeMode::Light, false, 860.0, 580.0, 1.0),
    ];
    let gfx = GfxDevice::new().unwrap();
    for (name, mode, liquid, w, h, scale) in cases {
        let palette = Palette::for_mode(mode).with_liquid(liquid);
        let mut icons = IconCache::new();
        let os = gfx
            .render_offscreen(w, h, scale, Color::TRANSPARENT, |canvas| {
                draw_style_gallery(canvas, &palette, &mut icons, true);
            })
            .unwrap();
        let path = out_dir.join(format!("{name}.png"));
        os.save_png(&path).unwrap();
        assert!(path.is_file(), "应写出 {}", path.display());
    }
}
