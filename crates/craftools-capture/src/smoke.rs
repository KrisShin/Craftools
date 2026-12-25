//! 真机冒烟测试（默认 `#[ignore]`，不会在普通 `cargo test` 中执行；不会真的请求人工操作）。
//!
//! 运行方式：`cargo test -p craftools-capture -- --ignored --test-threads=1`
//!
//! 注意：`smoke_clipboard_roundtrip` 与 `smoke_overlay_select_autocopy` 会覆盖系统剪贴板，
//! 浮层/贴图冒烟会在桌面上短暂显示窗口（约 1 秒内自动关闭）。

use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{clipboard, wutil, CaptureOptions, ImageBuf};

fn find_window(class: &str) -> HWND {
    let w = wutil::wide(class);
    let mut hwnd = HWND::default();
    for _ in 0..200 {
        hwnd = unsafe { FindWindowW(PCWSTR(w.as_ptr()), PCWSTR::null()) }.unwrap_or_default();
        if !hwnd.0.is_null() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    hwnd
}

fn window_exists(class: &str) -> bool {
    let w = wutil::wide(class);
    !unsafe { FindWindowW(PCWSTR(w.as_ptr()), PCWSTR::null()) }.unwrap_or_default().0.is_null()
}

fn wait_window_gone(class: &str, tries: u32) -> bool {
    for _ in 0..tries {
        std::thread::sleep(Duration::from_millis(20));
        if !window_exists(class) {
            return true;
        }
    }
    false
}

fn lparam_xy(x: i32, y: i32) -> LPARAM {
    LPARAM(((x as isize) & 0xFFFF) | (((y as isize) & 0xFFFF) << 16))
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe {
        GetWindowRect(hwnd, &mut rc).expect("GetWindowRect");
    }
    rc
}

#[test]
#[ignore]
fn smoke_capture_screen() {
    wutil::ensure_dpi_aware();
    let s = crate::capture::capture_screen().expect("capture_screen");
    assert!(s.width >= 640 && s.height >= 480, "unexpected screen size {}x{}", s.width, s.height);
    assert_eq!(s.bgra.len(), (s.width as usize) * (s.height as usize) * 4);
    assert!(s.bgra.chunks_exact(4).all(|p| p[3] == 255));
    println!("captured {}x{} at ({},{})", s.width, s.height, s.origin_x, s.origin_y);
}

#[test]
#[ignore]
fn smoke_clipboard_roundtrip() {
    let mut img = ImageBuf::new_filled(37, 23, [10, 200, 30, 255]);
    for (i, px) in img.data.chunks_exact_mut(4).enumerate() {
        px[0] = (i % 251) as u8;
        px[1] = ((i / 3) % 241) as u8;
        px[2] = ((i * 7) % 239) as u8;
    }
    clipboard::copy_image_to_clipboard(HWND::default(), &img).expect("copy_image_to_clipboard");
    // "PNG" 格式应已注册
    assert!(clipboard::png_clipboard_format() != 0);
    let back = clipboard::read_image_from_clipboard().expect("read_image_from_clipboard");
    assert_eq!(back.width, img.width);
    assert_eq!(back.height, img.height);
    // 经由 24 位 CF_DIB 往返，RGB 不变、alpha 归 255
    assert_eq!(back.data, img.data);
}

#[test]
#[ignore]
fn smoke_compose_annotations() {
    use crate::annot::{AnnotRgb, Annotation, RED};
    let (w, h) = (200i32, 120i32);
    let screen = ImageBuf::new_filled(w as u32, h as u32, [255, 255, 255, 255]).data;
    let sel = crate::Rect { x: 0, y: 0, w, h };
    let anns = vec![
        Annotation::Rect { x0: 10, y0: 10, x1: 80, y1: 60, color: RED, width: 2 },
        Annotation::Arrow { x0: 20, y0: 100, x1: 150, y1: 70, color: RED, width: 2 },
        Annotation::Text { x: 90, y: 20, text: "测试ab".into(), color: AnnotRgb::new(52, 199, 89) },
    ];
    let face = wutil::wide("Microsoft YaHei UI");
    let font = unsafe {
        CreateFontW(
            -18,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            0,
            PCWSTR(face.as_ptr()),
        )
    };
    assert!(!font.0.is_null(), "CreateFontW failed");
    let img = crate::capture::compose_annotated_region(&screen, w, h, sel, &anns, font, 2, 1.0).expect("composite");
    assert_eq!((img.width, img.height), (200, 120));
    assert!(img.data.chunks_exact(4).all(|p| p[3] == 255));
    let red = img.data.chunks_exact(4).filter(|p| p[2] > 180 && p[1] < 120 && p[0] < 120).count();
    println!("red annotation pixels: {red}");
    assert!(red > 300, "expected red annotation pixels, got {red}");
    // 远处未标注区域仍为白色
    let idx = ((5 * 200) + 180) * 4;
    assert_eq!(&img.data[idx..idx + 3], &[255, 255, 255]);
    // 裁剪偏移：从更大底图裁剪时标注应按 -sel 平移
    let mut big = ImageBuf::new_filled(300, 200, [255, 255, 255, 255]);
    for px in big.data.chunks_exact_mut(4) {
        px[0] = 200;
    }
    let sel2 = crate::Rect { x: 50, y: 30, w: 100, h: 80 };
    let ann2 = vec![Annotation::Rect { x0: 60, y0: 40, x1: 140, y1: 100, color: RED, width: 2 }];
    let img2 = crate::capture::compose_annotated_region(&big.data, 300, 200, sel2, &ann2, font, 2, 1.0).expect("composite2");
    unsafe {
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
    assert_eq!((img2.width, img2.height), (100, 80));
    // 标注边框左边缘在裁剪图 x=10 附近：应有红色像素
    let mut found = false;
    for y in 0..80usize {
        let i = (y * 100 + 10) * 4;
        let p = &img2.data[i..i + 4];
        if p[2] > 180 && p[1] < 120 {
            found = true;
            break;
        }
    }
    assert!(found, "cropped annotation not found at expected offset");
}

#[test]
#[ignore]
fn smoke_pin_window_interactions() {
    let img = ImageBuf::new_filled(80, 60, [0, 120, 255, 255]);
    crate::pin::spawn_pin_window(img).expect("spawn_pin_window");
    let hwnd = find_window("CraftoolsPinWindowWnd");
    assert!(!hwnd.0.is_null(), "pin window not found");
    std::thread::sleep(Duration::from_millis(250));

    let rc = window_rect(hwnd);
    let (w0, h0) = (rc.right - rc.left, rc.bottom - rc.top);
    assert_eq!((w0, h0), (80, 60), "pin window should start at original size");

    // 滚轮放大一档（×1.1）→ 窗口变大
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    unsafe {
        let _ = PostMessageW(hwnd, WM_MOUSEWHEEL, WPARAM((120usize) << 16), lparam_xy(cx, cy));
    }
    std::thread::sleep(Duration::from_millis(250));
    let rc2 = window_rect(hwnd);
    let (w1, h1) = (rc2.right - rc2.left, rc2.bottom - rc2.top);
    assert!(w1 > w0 && h1 > h0, "wheel zoom did not grow window: {w0}x{h0} -> {w1}x{h1}");
    assert_eq!((w1, h1), (88, 66));

    // 滚轮缩小两档（delta = -240）→ 变小但不会低于 25%
    unsafe {
        let neg = (-240i16 as u16) as usize;
        let _ = PostMessageW(hwnd, WM_MOUSEWHEEL, WPARAM(neg << 16), lparam_xy(cx, cy));
    }
    std::thread::sleep(Duration::from_millis(200));
    let rc3 = window_rect(hwnd);
    let (w2, h2) = (rc3.right - rc3.left, rc3.bottom - rc3.top);
    assert!(w2 < w1 && h2 < h1, "wheel zoom out did not shrink window: {w1}x{h1} -> {w2}x{h2}");

    // 左键双击关闭
    unsafe {
        let _ = PostMessageW(hwnd, WM_LBUTTONDBLCLK, WPARAM(0), lparam_xy(5, 5));
    }
    assert!(wait_window_gone("CraftoolsPinWindowWnd", 100), "pin window did not close on double click");
}

#[test]
#[ignore]
fn smoke_pin_window_close_esc() {
    // 通过公开入口 pin_image_from_clipboard 走完整链路：剪贴板读取 → 贴图窗口
    let img = ImageBuf::new_filled(40, 30, [0, 120, 255, 255]);
    clipboard::copy_image_to_clipboard(HWND::default(), &img).expect("copy to clipboard");
    crate::pin_image_from_clipboard().expect("pin_image_from_clipboard");
    let hwnd = find_window("CraftoolsPinWindowWnd");
    assert!(!hwnd.0.is_null(), "pin window not found");
    std::thread::sleep(Duration::from_millis(250));
    let rc = window_rect(hwnd);
    assert_eq!((rc.right - rc.left, rc.bottom - rc.top), (40, 30), "pin should open at original size");
    unsafe {
        let _ = PostMessageW(hwnd, WM_KEYDOWN, WPARAM(0x1B), LPARAM(0));
    }
    assert!(wait_window_gone("CraftoolsPinWindowWnd", 100), "pin window did not close on Esc");
}

#[test]
#[ignore]
fn smoke_overlay_select_autocopy() {
    wutil::ensure_dpi_aware();
    let dir = std::env::temp_dir().join("craftools-capture-smoke-save");
    let _ = std::fs::create_dir_all(&dir);
    crate::start_region_capture(CaptureOptions { save_dir: dir.clone(), auto_copy: true, allow_pin: true, on_action: None }).expect("start_region_capture");
    let hwnd = find_window("CraftoolsCaptureOverlayWnd");
    assert!(!hwnd.0.is_null(), "overlay window not found");
    std::thread::sleep(Duration::from_millis(300));

    // 模拟框选 (100,100) -> (500,400)
    unsafe {
        let _ = PostMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), lparam_xy(100, 100));
        let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), lparam_xy(300, 250));
        let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), lparam_xy(500, 400));
        let _ = PostMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), lparam_xy(500, 400));
    }
    std::thread::sleep(Duration::from_millis(500));

    let back = clipboard::read_image_from_clipboard().expect("clipboard should hold auto-copied selection");
    assert_eq!((back.width, back.height), (400, 300), "unexpected auto-copy size {}x{}", back.width, back.height);

    // 选区内拖拽矩形标注（默认工具），验证标注绘制路径不崩溃
    unsafe {
        let _ = PostMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), lparam_xy(200, 200));
        let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), lparam_xy(260, 260));
        let _ = PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), lparam_xy(320, 320));
        let _ = PostMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), lparam_xy(320, 320));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(window_exists("CraftoolsCaptureOverlayWnd"), "overlay window vanished after annotation drag");

    // Esc 关闭浮层
    unsafe {
        let _ = PostMessageW(hwnd, WM_KEYDOWN, WPARAM(0x1B), LPARAM(0));
    }
    assert!(wait_window_gone("CraftoolsCaptureOverlayWnd", 100), "overlay window did not close on Esc");
}

#[test]
#[ignore]
fn smoke_ocr_recognizes_rendered_text() {
    if !crate::ocr::is_available() {
        println!("system OCR unavailable (no OCR language pack); skipping");
        return;
    }
    let (w, h) = (420i32, 110i32);
    let Some(dib) = crate::gdi::Dib::new(w, h) else { panic!("dib") };
    let Some(dc) = crate::gdi::MemDc::new() else { panic!("dc") };
    unsafe {
        let old = SelectObject(dc.0, HGDIOBJ(dib.bmp.0));
        let brush = CreateSolidBrush(wutil::rgb(255, 255, 255));
        let rc = RECT { left: 0, top: 0, right: w, bottom: h };
        FillRect(dc.0, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let face = wutil::wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -44, 0, 0, 0, FW_BOLD.0 as i32, 0, 0, 0,
            DEFAULT_CHARSET.0 as u32, OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32, ANTIALIASED_QUALITY.0 as u32, 0,
            PCWSTR(face.as_ptr()),
        );
        crate::draw::draw_text_line(dc.0, 20, 25, "Hello 123", font, wutil::rgb(0, 0, 0));
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = GdiFlush();
        SelectObject(dc.0, old);
    }
    let img = ImageBuf::from_bgra(unsafe { dib.as_slice().to_vec() }, w as u32, h as u32).expect("img");
    let (text, engine) = crate::ocr::recognize_with_engine(&img).expect("ocr");
    println!("ocr engine: {engine}, result: {text:?}");
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(compact.contains("Hello") || compact.contains("123"), "unexpected OCR result: {text:?}");
}
