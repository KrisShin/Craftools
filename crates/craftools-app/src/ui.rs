//! 界面渲染：Liquid Glass 统一材质下的启动器、结果列表、预览卡片、状态栏与 Toast。
//!
//! 所有面板与控件都通过 `theme` / `glass` 的材质系统绘制，不在此处自行定义透明度或描边。

use eframe::egui::{self, Margin};
use craftools_icons::Icon;

use crate::app::{CraftoolsApp, View, SEARCH_INPUT_ID};
use crate::glass::{self, tokens, Material};
use crate::hotkeys::AppEvent;
use crate::launcher::{Category, ItemKind};
use crate::theme::{self, Palette};
use crate::util;
use crate::winutil;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TOAST_LIFETIME_MS: u64 = 5400;
const TOAST_FADE_IN_MS: f32 = 220.0;
const TOAST_FADE_OUT_MS: f32 = 380.0;

pub(crate) fn render(app: &mut CraftoolsApp, ctx: &egui::Context, _frame: &mut eframe::Frame) {
    let p = app.palette.clone();
    let alpha = app.window_alpha.clamp(0.0, 1.0);
    // 整窗圆角玻璃底板（Liquid Glass / 毛玻璃兜底）绘制在最底层，供所有面板透出。
    theme::paint_window_glass(ctx, &p, alpha);
    ui_top_bar(app, ctx, &p);
    if app.view == View::Launcher {
        ui_search_bar(app, ctx, &p);
    }
    // 底部状态栏必须在 CentralPanel 之前声明：egui 中后声明的 CentralPanel 才会
    // 扣除顶/底面板占用的高度；此前放在 CentralPanel 之后导致主界面高度包含 footer，
    // 底部内容被状态栏覆盖。
    ui_status_bar(app, ctx, &p);

    let central_frame = egui::Frame::NONE.inner_margin(Margin {
        left: 10,
        right: 10,
        top: 4,
        bottom: 0,
    });
    egui::CentralPanel::default()
        .frame(central_frame)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            match app.view {
                View::Launcher => ui_launcher(app, ui, ctx, &p),
                View::Settings => app.ui_settings(ui, ctx),
                View::RecordManager => app.ui_record_manager(ui, ctx, &p),
            }
        });

    ui_toast(app, ctx, &p);
}

/// 顶栏：独立悬浮的次级玻璃条，品牌标识使用强调色玻璃，右侧为统一玻璃图标按钮。
fn ui_top_bar(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let alpha = app.window_alpha.clamp(0.0, 1.0);
    // 出现/消失时整块内容随透明度轻微上移，形成"淡入 + 位移"的窗口入场感；
    // 仅调整顶栏上边距（其余面板随之整体平移），动画结束后恢复静态布局。
    let ease = 1.0 - (1.0 - alpha).powi(3);
    let top_pad = (3.0 + (1.0 - ease) * 6.0).round() as i8;
    let frame = egui::Frame::NONE.inner_margin(Margin {
        left: 8,
        right: 8,
        top: top_pad,
        bottom: 0,
    });
    egui::TopBottomPanel::top("craftools_top_bar")
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            theme::glass_card(
                ui,
                p,
                Material::Panel,
                10.0,
                Margin::symmetric(8, 2),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    // 顶栏空白区域也可拖动窗口：先注册整条背景的拖动响应，后续按钮控件
                    // 在 egui 命中测试中位于其上，仍优先接收点击。
                    let bar_rect = ui.available_rect_before_wrap();
                    let bar_drag = ui.interact(
                        bar_rect,
                        ui.id().with("craftools_top_bar_drag"),
                        egui::Sense::click_and_drag(),
                    );
                    if bar_drag.drag_started() {
                        winutil::begin_window_drag();
                    }
                    if bar_drag.double_clicked() {
                        let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                    }
                    theme::centered_row(ui, 22.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        // 品牌标识（可拖动窗口）
                        let (drag_rect, drag_resp) = ui
                            .allocate_exact_size(egui::vec2(172.0, 21.0), egui::Sense::click_and_drag());
                        let logo_rect = egui::Rect::from_min_size(drag_rect.min, egui::vec2(17.0, 17.0));
                        if let Some(logo) = app.icons.brand_logo(ctx, 17.0) {
                            logo.paint_at(ui, logo_rect);
                        } else {
                            let logo_spec = p.glass.accent.clone();
                            glass::paint_glass(ui.painter(), logo_rect, 5.0, &logo_spec);
                            let img = app.icons.image_tinted(ctx, Icon::Sparkles, 10.0, p.accent_text);
                            img.paint_at(
                                ui,
                                egui::Rect::from_center_size(logo_rect.center(), egui::vec2(10.0, 10.0)),
                            );
                        }
                        ui.painter().text(
                            egui::pos2(logo_rect.max.x + 5.0, drag_rect.center().y - 0.5),
                            egui::Align2::LEFT_CENTER,
                            "Craftools",
                            egui::FontId::new(12.5, egui::FontFamily::Proportional),
                            p.text,
                        );
                        ui.painter().text(
                            egui::pos2(logo_rect.max.x + 61.0, drag_rect.center().y - 0.5),
                            egui::Align2::LEFT_CENTER,
                            "· TopUtils",
                            egui::FontId::new(10.0, egui::FontFamily::Proportional),
                            p.text_muted,
                        );
                        ui.painter().text(
                            egui::pos2(logo_rect.max.x + 112.0, drag_rect.center().y + 0.5),
                            egui::Align2::LEFT_CENTER,
                            format!("v{VERSION}"),
                            egui::FontId::proportional(8.5),
                            p.text_muted,
                        );
                        if drag_resp.drag_started() {
                            winutil::begin_window_drag();
                        }
                        if drag_resp.double_clicked() {
                            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if theme::icon_button_sized(
                                ui,
                                &mut app.icons,
                                Icon::Close,
                                11.5,
                                 21.0,
                                p,
                                "隐藏到托盘（Esc）",
                            )
                            .clicked()
                            {
                                app.hide_window(ctx);
                            }
                            if app.view == View::Launcher
                                && theme::icon_button_sized(
                                    ui,
                                    &mut app.icons,
                                    Icon::Settings,
                                    11.5,
                                     21.0,
                                    p,
                                    "设置",
                                )
                                .clicked()
                            {
                                app.open_settings();
                            } else if matches!(app.view, View::Settings | View::RecordManager)
                                && theme::icon_button_sized(
                                    ui,
                                    &mut app.icons,
                                    Icon::ArrowLeft,
                                    11.5,
                                     21.0,
                                    p,
                                    "返回搜索启动器（Esc）",
                                )
                                .clicked()
                            {
                                app.go_launcher();
                            }
                            if theme::icon_button_sized(
                                ui,
                                &mut app.icons,
                                app.theme.icon(),
                                11.5,
                                 21.0,
                                p,
                                "切换深色 / 浅色主题",
                            )
                            .clicked()
                            {
                                let next = app.theme.toggle();
                                app.set_theme(ctx, next);
                            }
                            if app.view == View::Launcher {
                                let recording = app.recorder.is_some();
                                if theme::icon_button_sized(
                                    ui,
                                    &mut app.icons,
                                    if recording { Icon::Stop } else { Icon::Video },
                                    11.5,
                                     21.0,
                                    p,
                                    if recording {
                                        "停止录屏（F9）"
                                    } else {
                                        "开始录屏（F9）"
                                    },
                                )
                                .clicked()
                                {
                                    app.handle_event(ctx, AppEvent::ToggleRecord);
                                }
                                if theme::icon_button_sized(
                                    ui,
                                    &mut app.icons,
                                    Icon::Pin,
                                    11.5,
                                     21.0,
                                    p,
                                    "贴图（F3）",
                                )
                                .clicked()
                                {
                                    app.handle_event(ctx, AppEvent::PinClipboard);
                                }
                                if theme::icon_button_sized(
                                    ui,
                                    &mut app.icons,
                                    Icon::Camera,
                                    11.5,
                                     21.0,
                                    p,
                                    "区域截图（F1）",
                                )
                                .clicked()
                                {
                                    app.handle_event(ctx, AppEvent::Screenshot);
                                }
                                let awake = app.awake.status().is_on();
                                let mut resp = theme::icon_button_sized(
                                    ui,
                                    &mut app.icons,
                                    Icon::Coffee,
                                    11.5,
                                     21.0,
                                    p,
                                    "保持唤醒开关",
                                );
                                if awake {
                                    resp = resp.on_hover_text("保持唤醒已开启，点击关闭");
                                }
                                if resp.clicked() {
                                    app.handle_event(ctx, AppEvent::ToggleAwake);
                                }
                            }
                        });
                    });
                },
            );
        });
}

/// 搜索输入区：独立的嵌入玻璃材质层，聚焦时边缘过渡为强调色并带内发光。
fn ui_search_bar(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let alpha = app.window_alpha.clamp(0.0, 1.0);
    let frame = egui::Frame::NONE.inner_margin(Margin {
        left: 8,
        right: 8,
        top: 4,
        bottom: 3,
    });
    egui::TopBottomPanel::top("craftools_search_bar")
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            let id = egui::Id::new(SEARCH_INPUT_ID);
            let focused = ctx.memory(|m| m.has_focus(id));
            let focus_t = ctx.animate_bool_with_time(id.with("bar_focus"), focused, tokens::MOTION_FAST);
            let mut spec = p.glass.recessed.clone();
            if focus_t > 0.0 {
                let accent_rim = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 200);
                let accent_soft = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 92);
                spec.rim_a = glass::lerp_color(spec.rim_a, accent_rim, focus_t);
                spec.rim_b = glass::lerp_color(spec.rim_b, accent_soft, focus_t * 0.85);
                let glow = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 42);
                spec.inner_glow = glass::lerp_color(spec.inner_glow, glow, focus_t * 0.75);
                spec.bevel += 0.45 * focus_t;
            }
            glass::glass_show(
                ui,
                &spec,
                10.0,
                Margin::symmetric(10, 5),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    theme::centered_row(ui, 28.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        // 精确预留整个尾部控件宽度，确保 TextEdit 不会因内容变化把按钮挤出可视区。
                        let row_w = ui.available_width();
                        let has_text = !app.query.trim().is_empty();
                        let has_any = !app.query.is_empty();
                        let pill_w = 62.0;
                        let icon_btn_w = 24.0;
                        let trailing = if has_text {
                            pill_w + 6.0 + icon_btn_w + 6.0 + icon_btn_w
                        } else if has_any {
                            icon_btn_w
                        } else {
                            0.0
                        };
                        let gaps = if has_text {
                            6.0 * 4.0
                        } else if has_any {
                            6.0 * 2.0
                        } else {
                            6.0
                        };
                        let chip_w = 26.0;
                        let edit_w = (row_w - chip_w - gaps - trailing - 2.0).max(60.0);
                        // 搜索图标底座：小型强调色玻璃块，建立输入区内的视觉锚点。
                        let chip_spec = p.glass.control_active.clone();
                        let (chip_rect, _) =
                            ui.allocate_exact_size(egui::vec2(chip_w, chip_w), egui::Sense::empty());
                        glass::paint_glass(ui.painter(), chip_rect, 8.0, &chip_spec);
                        let icon_rect =
                            egui::Rect::from_center_size(chip_rect.center(), egui::vec2(15.0, 15.0));
                        app.icons
                            .image_tinted(ctx, Icon::Search, 15.0, p.accent)
                            .paint_at(ui, icon_rect);
                        let te = egui::TextEdit::singleline(&mut app.query)
                            .id(id)
                            .font(egui::TextStyle::Heading)
                            .frame(false)
                            .hint_text("搜索文件、应用、命令、书签、笔记…  支持 ext: / content: / app: / cmd: / bm: / note: / 1+2*3")
                            .desired_width(edit_w)
                            .margin(egui::Margin::symmetric(2, 4));
                        let resp = ui.add_sized([edit_w, 24.0], te);
                        if resp.changed() {
                            app.run_search();
                        }
                        if app.focus_search {
                            resp.request_focus();
                            app.focus_search = false;
                            app.list_mode = false;
                        }
                        if resp.lost_focus() && winutil::is_ime_composing() {
                            resp.request_focus();
                        }
                        if has_text
                            && theme::glass_pill(ui, None, None, "+笔记", false, p, 24.0)
                                .on_hover_text("将当前搜索内容保存为笔记")
                                .clicked()
                        {
                            app.save_query_as_note();
                            resp.request_focus();
                        }
                        if has_text
                            && theme::icon_button_sized(
                                ui,
                                &mut app.icons,
                                Icon::Pin,
                                11.0,
                                icon_btn_w,
                                p,
                                "保存输入为置顶笔记",
                            )
                            .clicked()
                        {
                            app.save_query_as_pinned_note();
                            resp.request_focus();
                        }
                        if has_any
                            && theme::icon_button_sized(
                                ui,
                                &mut app.icons,
                                Icon::Close,
                                11.0,
                                icon_btn_w,
                                p,
                                "清空搜索",
                            )
                            .clicked()
                        {
                            app.query.clear();
                            app.run_search();
                            resp.request_focus();
                        }
                    });
                },
            );
        });
}

fn category_tabs(app: &mut CraftoolsApp, ui: &mut egui::Ui, p: &Palette) {
    theme::centered_row(ui, 30.0, |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for &cat in Category::ALL {
            let active = app.category == cat;
            let resp = theme::glass_pill(
                ui,
                Some(&mut app.icons),
                Some(cat.icon()),
                cat.label(),
                active,
                p,
                28.0,
            );
            if resp.clicked() {
                app.set_category(cat);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !app.query.trim().is_empty() {
                let count_text = format!("{} 条结果", app.items.len());
                ui.label(egui::RichText::new(count_text).size(11.5).color(p.text_muted));
                if app.last_search_us > 0 {
                    let ms = app.last_search_us as f64 / 1000.0;
                    theme::badge(ui, &format!("{ms:.2} ms"), p.accent, p.accent_soft);
                }
            } else {
                ui.label(
                    egui::RichText::new("Alt+Space 呼出 · Enter 打开 · Tab 预览")
                        .size(11.5)
                        .color(p.text_muted),
                );
            }
        });
    });
    ui.add_space(8.0);
}

fn ui_launcher(app: &mut CraftoolsApp, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
    // 主内容区：独立的次级玻璃面板，承载分类胶囊、结果列表与预览。
    theme::glass_card(
        ui,
        p,
        Material::Panel,
        tokens::RADIUS_PANEL as f32,
        Margin::symmetric(12, 10),
        |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height());
            category_tabs(app, ui, p);

            if app.query.trim().is_empty() {
                // 置顶笔记较多或窗口较矮时允许滚动，避免空状态底部快捷按钮被状态栏裁切。
                egui::ScrollArea::vertical()
                    .id_salt("craftools_empty_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui_empty_state(app, ui, ctx, p);
                    });
                return;
            }

            let selected_item = app.items.get(app.selected).cloned();
            let show_preview = app.preview_open
                && selected_item.as_ref().is_some_and(|i| i.previewable);
            if show_preview {
                if let Some(item) = &selected_item {
                    app.preview
                        .sync(ctx, &item.path, item.is_dir, item.size, item.modified);
                }
                let full = ui.available_size();
                let preview_w = (full.x * 0.38).clamp(250.0, 420.0);
                ui.horizontal(|ui| {
                    let left_w = (ui.available_width() - preview_w - 10.0).max(220.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(left_w, full.y),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| ui_results(app, ui, ctx, p),
                    );
                    ui.add_space(2.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), full.y),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| ui_preview_card(app, ui, selected_item.as_ref(), p),
                    );
                });
            } else {
                ui_results(app, ui, ctx, p);
            }
        },
    );
}

/// 单行截断文本（超宽以省略号结尾），避免结果行名称/路径压到右侧大小与时间列。
fn elided_text(
    ui: &egui::Ui,
    pos: egui::Pos2,
    align: egui::Align2,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    max_width: f32,
) {
    let max_width = max_width.max(24.0);
    let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_width);
    job.wrap = egui::text::TextWrapping {
        max_width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts(|f| f.layout_job(job));
    let rect = align.anchor_size(pos, galley.size());
    ui.painter().galley(rect.min, galley, color);
}

/// 低频使用的细渐变分隔线：两端渐隐，避免生硬的整条实线。
fn hairline(ui: &mut egui::Ui, p: &Palette) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::empty());
    let line = glass::premul(p.text_muted.r(), p.text_muted.g(), p.text_muted.b(), 64);
    let half = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * 0.5, 1.0));
    let half2 = egui::Rect::from_min_size(
        egui::pos2(rect.center().x, rect.min.y),
        egui::vec2(rect.width() * 0.5, 1.0),
    );
    glass::paint_rounded_gradient(ui.painter(), half, 0.0, glass::CLEAR, line, false);
    glass::paint_rounded_gradient(ui.painter(), half2, 0.0, line, glass::CLEAR, false);
}

fn ui_empty_state(app: &mut CraftoolsApp, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space(18.0);
        let (chip, _) = ui.allocate_exact_size(egui::vec2(50.0, 50.0), egui::Sense::empty());
        if p.liquid {
            theme::soft_glow(
                ui.painter(),
                chip.center(),
                86.0,
                glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 34),
            );
        }
        let spec = p.glass.control_active.clone();
        glass::paint_glass(ui.painter(), chip, 18.0, &spec);
        let icon_rect = egui::Rect::from_center_size(chip.center(), egui::vec2(24.0, 24.0));
        app.icons
            .image_tinted(ctx, Icon::Sparkles, 24.0, p.accent)
            .paint_at(ui, icon_rect);
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new("秒搜 · 预览 · 截图 · 录屏")
                .strong()
                .size(20.0)
                .color(p.text),
        );
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("输入关键词即时检索文件、应用与笔记，支持前缀过滤、快捷笔记与算术计算")
                .size(12.5)
                .color(p.text_secondary),
        );
        ui.add_space(10.0);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            for (syntax, desc) in [
                ("ext:pdf", "按扩展名"),
                ("content:关键词", "全文检索"),
                ("app:微信", "查找应用"),
                ("cmd:截图", "执行命令"),
                ("bm:文档", "打开书签"),
                ("note:内容", "保存 / 搜索笔记"),
                ("1+2*3", "快捷计算"),
            ] {
                let resp = theme::glass_pill(
                    ui,
                    None,
                    None,
                    &format!("{syntax}  ·  {desc}"),
                    false,
                    p,
                    28.0,
                );
                if resp.clicked() {
                    app.query = syntax.to_string();
                    app.run_search();
                }
            }
        });
        let pinned_notes: Vec<(String, String)> = app
            .notes
            .iter()
            .filter(|n| n.pinned)
            .map(|n| (crate::notes::note_summary(n, 36), n.text.clone()))
            .collect();
        if !pinned_notes.is_empty() {
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("置顶笔记（常显，点击复制）")
                    .size(11.5)
                    .color(p.text_muted),
            );
            ui.add_space(2.0);
            let mut copy_text: Option<String> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for (summary, text) in &pinned_notes {
                    let resp = theme::glass_pill(
                        ui,
                        Some(&mut app.icons),
                        Some(Icon::Pin),
                        summary,
                        false,
                        p,
                        28.0,
                    );
                    if resp.on_hover_text(text.as_str()).clicked() {
                        copy_text = Some(text.clone());
                    }
                }
            });
            if let Some(text) = copy_text {
                app.copy_text_value(&text, "已复制笔记");
            }
        }
        ui.add_space(10.0);
        // 分隔线限制宽度，保持居中与空状态的留白节奏。
        ui.allocate_ui_with_layout(
            egui::vec2(520.0_f32.min(ui.available_width()), 1.0),
            egui::Layout::top_down(egui::Align::Center),
            |ui| {
                hairline(ui, p);
            },
        );
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
            if theme::accent_button(ui, &mut app.icons, Icon::Camera, "截图", p, true).clicked() {
                app.handle_event(ctx, AppEvent::Screenshot);
            }
            if theme::accent_button(ui, &mut app.icons, Icon::Pin, "贴图", p, false).clicked() {
                app.handle_event(ctx, AppEvent::PinClipboard);
            }
            if theme::accent_button(ui, &mut app.icons, Icon::Video, "录屏", p, false).clicked() {
                app.handle_event(ctx, AppEvent::ToggleRecord);
            }
            if theme::accent_button(ui, &mut app.icons, Icon::Coffee, "保持唤醒", p, false).clicked()
            {
                app.handle_event(ctx, AppEvent::ToggleAwake);
            }
            if theme::accent_button(ui, &mut app.icons, Icon::Settings, "设置", p, false).clicked()
            {
                app.open_settings();
            }
        });
        ui.add_space(6.0);
    });
}

fn ui_results(app: &mut CraftoolsApp, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
    if app.items.is_empty() {
        ui.vertical_centered(|ui| {
            ui.add_space(28.0);
            let (chip, _) = ui.allocate_exact_size(egui::vec2(46.0, 46.0), egui::Sense::empty());
            let spec = p.glass.recessed.clone();
            glass::paint_glass(ui.painter(), chip, 14.0, &spec);
            let icon_rect = egui::Rect::from_center_size(chip.center(), egui::vec2(22.0, 22.0));
            app.icons
                .image_tinted(ctx, Icon::Search, 22.0, p.text_muted)
                .paint_at(ui, icon_rect);
            ui.add_space(10.0);
            if let Some(err) = &app.engine_error {
                ui.colored_label(p.danger, format!("索引引擎不可用: {err}"));
            } else {
                ui.label(
                    egui::RichText::new("没有找到匹配的结果")
                        .strong()
                        .color(p.text_secondary),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("可尝试更换关键词、切换分类，或等待索引构建完成")
                        .size(12.0)
                        .color(p.text_muted),
                );
            }
            ui.add_space(28.0);
        });
        return;
    }

    // 列标题
    let w = ui.available_width();
    let (head_rect, _) = ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::empty());
    ui.painter().text(
        egui::pos2(head_rect.min.x + 44.0, head_rect.center().y),
        egui::Align2::LEFT_CENTER,
        "名称 / 位置",
        egui::FontId::proportional(11.0),
        p.text_muted,
    );
    ui.painter().text(
        egui::pos2(head_rect.max.x - 202.0, head_rect.center().y),
        egui::Align2::RIGHT_CENTER,
        "大小",
        egui::FontId::proportional(11.0),
        p.text_muted,
    );
    ui.painter().text(
        egui::pos2(head_rect.max.x - 98.0, head_rect.center().y),
        egui::Align2::RIGHT_CENTER,
        "修改时间",
        egui::FontId::proportional(11.0),
        p.text_muted,
    );
    hairline(ui, p);
    ui.add_space(2.0);

    let row_h = 44.0;
    let total = app.items.len();
    let mut clicked: Option<usize> = None;
    let mut double_clicked: Option<usize> = None;
    let mut scroll_to: Option<egui::Rect> = None;
    let mut action: Option<(usize, &'static str)> = None;
    let selected_idx = app.selected;
    let scroll_flag = app.scroll_to_selected;

    egui::ScrollArea::vertical()
        .id_salt("craftools_results_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_h, total, |ui, range| {
            for i in range {
                let Some(item) = app.items.get(i).cloned() else {
                    continue;
                };
                let w = ui.available_width();
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::click());
                if i == selected_idx && scroll_flag {
                    scroll_to = Some(rect);
                }
                let selected = i == selected_idx;
                let hovered = resp.hovered();
                let sel_t = ctx.animate_bool_with_time(
                    resp.id.with("sel"),
                    selected,
                    tokens::MOTION_BASE,
                );
                let hov_t = ctx.animate_bool_with_time(
                    resp.id.with("hov"),
                    hovered && !selected,
                    tokens::MOTION_FAST,
                );
                let row_rect = rect.shrink2(egui::vec2(2.0, 1.5));
                if sel_t > 0.01 || hov_t > 0.01 {
                    let hover_spec = theme::fade_spec(&p.glass.control_hover, hov_t);
                    let spec = hover_spec.mix(&p.glass.control_active, sel_t);
                    glass::paint_glass(ui.painter(), row_rect, 10.0, &spec);
                    // 选中项左侧强调色指示条（克制、不带霓虹光）。
                    if sel_t > 0.02 {
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(row_rect.min.x + 4.0, row_rect.center().y - 9.0),
                            egui::vec2(3.0, 18.0),
                        );
                        let c = glass::premul(
                            p.accent.r(),
                            p.accent.g(),
                            p.accent.b(),
                            (255.0 * sel_t).round() as u8,
                        );
                        ui.painter().rect_filled(bar, egui::CornerRadius::same(2), c);
                    }
                }

                let icon_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.min.x + 14.0, rect.center().y - 14.0),
                    egui::vec2(28.0, 28.0),
                );
                let tile_spec = p
                    .glass
                    .control
                    .hovered(hov_t * 0.6)
                    .mix(&p.glass.control_active, sel_t * 0.8);
                glass::paint_glass(ui.painter(), icon_rect, 8.0, &tile_spec);
                let ictx = ui.ctx().clone();
                let shell_tex = item.shell_icon_path.as_ref().and_then(|path| {
                    app.icons
                        .shell_texture(&ictx, path, item.shell_is_dir, item.shell_is_app)
                });
                if let Some(tex) = shell_tex {
                    let r = egui::Rect::from_center_size(icon_rect.center(), egui::vec2(21.0, 21.0));
                    ui.painter().image(
                        tex,
                        r,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                } else {
                    let icon_img = app.icons.image_tinted(&ictx, item.icon, 15.0, item.tint);
                    icon_img.paint_at(
                        ui,
                        egui::Rect::from_center_size(icon_rect.center(), egui::vec2(15.0, 15.0)),
                    );
                }

                let text_x = icon_rect.max.x + 10.0;
                // 操作区固定占据行尾 78px，元数据列在其左侧排布，互不覆盖：
                // 行尾 8px 内边距 → 3 个 26px 图标按钮 → 12px 间隔 → 修改时间 → 104px → 大小。
                // 这样悬停/选中时右侧列不跳动，也与表头“大小/修改时间”右对齐位置一致。
                let actions_right = rect.max.x - 8.0;
                let actions_left = actions_right - 78.0;
                let cy = rect.center().y;
                let time_right = actions_left - 12.0;
                let size_right = time_right - 104.0;

                let name_max_w = (size_right - text_x - 8.0).max(40.0);
                elided_text(
                    ui,
                    egui::pos2(text_x, cy - 7.0),
                    egui::Align2::LEFT_CENTER,
                    &item.name,
                    egui::FontId::proportional(13.0),
                    p.text,
                    name_max_w,
                );
                let detail_color = glass::lerp_color(
                    p.text_muted,
                    p.text_secondary,
                    sel_t.max(hov_t * 0.6),
                );
                elided_text(
                    ui,
                    egui::pos2(text_x, cy + 8.0),
                    egui::Align2::LEFT_CENTER,
                    &item.detail,
                    egui::FontId::proportional(11.0),
                    detail_color,
                    name_max_w,
                );

                let size_text = item.size_label();
                if !size_text.is_empty() {
                    ui.painter().text(
                        egui::pos2(size_right, cy),
                        egui::Align2::RIGHT_CENTER,
                        size_text,
                        egui::FontId::proportional(11.0),
                        p.text_muted,
                    );
                }
                let time_text = item.time_label();
                if !time_text.is_empty() {
                    ui.painter().text(
                        egui::pos2(time_right, cy),
                        egui::Align2::RIGHT_CENTER,
                        time_text,
                        egui::FontId::proportional(11.0),
                        p.text_muted,
                    );
                }

                if selected || hovered {
                    let actions_rect = egui::Rect::from_min_max(
                        egui::pos2(actions_left, cy - 13.0),
                        egui::pos2(actions_right, cy + 13.0),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(actions_rect)
                            .layout(egui::Layout::right_to_left(egui::Align::Center)),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let pin_tip = if item.pinned { "取消置顶" } else { "置顶笔记" };
                            let actions: &[(Icon, &str, &str)] = match item.kind {
                                ItemKind::Note => &[
                                    (Icon::Copy, "复制笔记", "open"),
                                    (Icon::Pin, pin_tip, "pin"),
                                    (Icon::Trash, "删除笔记", "delete"),
                                ],
                                ItemKind::Calculator => {
                                    &[(Icon::Copy, "复制结果", "open")]
                                }
                                ItemKind::File => &[
                                    (Icon::ExternalLink, "打开 / 执行", "open"),
                                    (Icon::Folder, "打开所在文件夹", "reveal"),
                                    (Icon::Copy, "复制路径", "copy"),
                                ],
                                _ => &[(Icon::ExternalLink, "打开 / 执行", "open")],
                            };
                            for (icon, tip, act) in actions {
                                if theme::icon_button(
                                    ui,
                                    &mut app.icons,
                                    *icon,
                                    11.0,
                                    p,
                                    tip,
                                )
                                .clicked()
                                {
                                    action = Some((i, *act));
                                }
                            }
                        },
                    );
                }

                if resp.clicked() {
                    clicked = Some(i);
                }
                if resp.double_clicked() {
                    double_clicked = Some(i);
                }
            }
        });

    if let Some(rect) = scroll_to {
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
        app.scroll_to_selected = false;
    }
    if let Some((i, act)) = action {
        app.selected = i;
        let Some(item) = app.items.get(i).cloned() else {
            return;
        };
        match act {
            "reveal" => app.reveal_item(ctx, i),
            "pin" => {
                if let Some(crate::launcher::NoteAction::Copy(id)) = item.note_action {
                    app.toggle_note_pin(id);
                }
            }
            "delete" => {
                if let Some(crate::launcher::NoteAction::Copy(id)) = item.note_action {
                    app.delete_quick_note(id);
                }
            }
            "copy" => {
                if let Some(text) = item.clipboard_text.clone() {
                    let what = if item.kind == ItemKind::Note { "已复制笔记" } else { "已复制计算结果" };
                    app.copy_text_value(&text, what);
                } else if item.kind == ItemKind::File {
                    app.copy_path(&item.path);
                }
            }
            _ => app.execute_item(ctx, i),
        }
        return;
    }
    if let Some(i) = double_clicked {
        app.selected = i;
        app.execute_item(ctx, i);
        return;
    }
    if let Some(i) = clicked {
        app.selected = i;
        app.list_mode = true;
        app.scroll_to_selected = false;
    }
}

fn ui_preview_card(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    item: Option<&crate::launcher::LauncherItem>,
    p: &Palette,
) {
    theme::glass_card(
        ui,
        p,
        Material::Floating,
        tokens::RADIUS_PANEL as f32,
        Margin::symmetric(12, 10),
        |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(ui.available_height());
            theme::centered_row(ui, 28.0, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(it) = item {
                    let ictx = ui.ctx().clone();
                    let (chip, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::empty());
                    let tile_spec = p.glass.control_active.clone();
                    glass::paint_glass(ui.painter(), chip, 7.0, &tile_spec);
                    let icon_rect =
                        egui::Rect::from_center_size(chip.center(), egui::vec2(14.0, 14.0));
                    app.icons
                        .image_tinted(&ictx, it.icon, 14.0, it.tint)
                        .paint_at(ui, icon_rect);
                    ui.add(
                        egui::Label::new(egui::RichText::new(&it.name).strong().color(p.text))
                            .truncate(),
                    );
                } else {
                    ui.label(egui::RichText::new("预览").strong().color(p.text));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, &mut app.icons, Icon::Close, 12.0, p, "关闭预览（Tab）")
                        .clicked()
                    {
                        app.preview_open = false;
                    }
                });
            });
            ui.add_space(6.0);
            hairline(ui, p);
            ui.add_space(4.0);
            let open_req = crate::preview::show(
                ui,
                &app.preview,
                item.map(|i| i.path.as_path()),
                &mut app.icons,
                p,
            );
            if let Some(path) = open_req {
                match winutil::shell_open(&path) {
                    Ok(()) => app.set_status(format!("已打开: {}", path.display()), true),
                    Err(e) => app.set_status(format!("打开失败: {e:#}"), false),
                }
            }
        },
    );
}

fn ui_status_bar(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let alpha = app.window_alpha.clamp(0.0, 1.0);
    let memory_bytes = app.memory_bytes();
    let frame = egui::Frame::NONE.inner_margin(Margin {
        left: 10,
        right: 10,
        top: 2,
        bottom: 5,
    });
    egui::TopBottomPanel::bottom("craftools_status_bar")
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            theme::glass_card(
                ui,
                p,
                Material::Panel,
                10.0,
                Margin::symmetric(10, 3),
                |ui| {
                    ui.set_min_width(ui.available_width());
                    let bar_rect = ui.available_rect_before_wrap();
                    let bar_drag = ui.interact(
                        bar_rect,
                        ui.id().with("craftools_status_bar_drag"),
                        egui::Sense::click_and_drag(),
                    );
                    if bar_drag.drag_started() {
                        winutil::begin_window_drag();
                    }
                    theme::centered_row(ui, 20.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let stats = app.engine.as_ref().map(|e| e.stats()).unwrap_or_default();
                        let engine_present = app.engine.is_some();
                        if engine_present {
                            theme::badge_small(
                                ui,
                                &format!("{} 条目", stats.entries),
                                p.text_secondary,
                                p.surface_alt,
                            );
                            theme::badge_small(
                                ui,
                                &format!("缓存 {}", util::format_mb(stats.cache_bytes)),
                                p.text_muted,
                                p.surface_alt,
                            );
                            if memory_bytes > 0 {
                                theme::badge_small(
                                    ui,
                                    &format!("内存 {}", util::format_mb(memory_bytes)),
                                    p.text_muted,
                                    p.surface_alt,
                                );
                            }
                            if stats.excluded_entries > 0 {
                                theme::badge_small(
                                    ui,
                                    &format!("已排除 {}", stats.excluded_entries),
                                    p.text_muted,
                                    p.surface_alt,
                                );
                            }
                            if stats.scanning {
                                let txt = if stats.progress_total > 0 {
                                    format!("扫描中 {}/{}", stats.progress_scanned, stats.progress_total)
                                } else {
                                    "索引中…".to_string()
                                };
                                theme::badge_small(ui, &txt, p.warning, p.warning_soft);
                                let ratio = if stats.progress_total > 0 {
                                    stats.progress_scanned as f32 / stats.progress_total as f32
                                } else {
                                    0.0
                                };
                                theme::progress_bar(ui, ratio, 96.0, true, p);
                            } else if !stats.ready {
                                theme::badge_small(ui, "加载中…", p.warning, p.warning_soft);
                            } else {
                                theme::badge_small(ui, "索引就绪", p.success, p.success_soft);
                            }
                        } else {
                            theme::badge_small(ui, "索引不可用", p.danger, p.danger_soft);
                        }

                        if app.recorder.is_some() {
                            theme::badge_small(ui, "● 录屏中", p.danger, p.danger_soft);
                        }
                        let awake = app.awake.status();
                        if awake.is_on() {
                            // 保持唤醒不再展示倒计时；定时模式按系统空闲时间自动到期。
                            theme::badge_small(ui, "保持唤醒", p.success, p.success_soft);
                        }

                        // 最小窗口宽度下左侧徽章会占满整行，此时不再挤出被截断的操作提示。
                        if ui.available_width() >= 260.0 {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    egui::RichText::new(
                                        "Enter 打开 · Ctrl+Enter 定位 · Ctrl+Shift+C 复制路径 · Tab 预览",
                                    )
                                    .size(10.0)
                                    .color(p.text_muted),
                                );
                            });
                        }
                    });
                },
            );
        });
}

fn ui_toast(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let Some(msg) = app.status_msg.as_ref() else {
        return;
    };
    let elapsed_ms = msg.at.elapsed().as_secs_f32() * 1000.0;
    if elapsed_ms > TOAST_LIFETIME_MS as f32 {
        return;
    }
    let fade_in = (elapsed_ms / TOAST_FADE_IN_MS).clamp(0.0, 1.0);
    let ease_in = 1.0 - (1.0 - fade_in).powi(3);
    let out_start = TOAST_LIFETIME_MS as f32 - TOAST_FADE_OUT_MS;
    let fade_out = ((elapsed_ms - out_start) / TOAST_FADE_OUT_MS).clamp(0.0, 1.0);
    let ease_out = fade_out * fade_out;
    let alpha = ease_in * (1.0 - ease_out);
    let slide = (1.0 - ease_in) * 10.0 - ease_out * 6.0;
    let fg = if msg.ok { p.success } else { p.danger };
    let text = msg.text.clone();
    let ok = msg.ok;
    let window_alpha = app.window_alpha.clamp(0.0, 1.0);
    egui::Area::new(egui::Id::new("craftools_toast"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-22.0, -58.0 + slide))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            ui.set_opacity((alpha * window_alpha).clamp(0.0, 1.0));
            let mut spec = p.glass.floating.clone();
            // Toast 需要比普通悬浮层更高的可读性：略压暗/提亮底色并保留方向性高光。
            spec.top = glass::lerp_color(spec.top, p.glass.control_hover.top, 0.35);
            spec.bottom = glass::lerp_color(spec.bottom, p.glass.control_hover.bottom, 0.35);
            spec.rim_a = glass::lerp_color(spec.rim_a, glass::scale_alpha(fg, 0.55), 0.25);
            glass::glass_show(
                ui,
                &spec,
                tokens::RADIUS_CARD as f32,
                Margin::symmetric(14, 10),
                |ui| {
                    theme::centered_row(ui, 26.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 9.0;
                        let (chip, _) =
                            ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::empty());
                        ui.painter()
                            .rect_filled(chip, egui::CornerRadius::same(7), glass::scale_alpha(fg, 0.22));
                        ui.painter().rect_stroke(
                            chip.shrink(0.5),
                            egui::CornerRadius::same(7),
                            egui::Stroke::new(1.0_f32, glass::scale_alpha(fg, 0.45)),
                            egui::epaint::StrokeKind::Inside,
                        );
                        let icon_rect =
                            egui::Rect::from_center_size(chip.center(), egui::vec2(14.0, 14.0));
                        app.icons
                            .image_tinted(ui.ctx(), if ok { Icon::Check } else { Icon::Info }, 14.0, fg)
                            .paint_at(ui, icon_rect);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(text.as_str())
                                    .size(12.5)
                                    .color(p.text),
                            )
                            .truncate(),
                        );
                    });
                },
            );
            ui.set_max_width(440.0);
        });
}

