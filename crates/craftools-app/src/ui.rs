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
    render_ui(app, ctx);
}

/// 主界面渲染入口（离屏出图直接复用同一份代码，保证官网截图与当前版本一致）。
pub(crate) fn render_ui(app: &mut CraftoolsApp, ctx: &egui::Context) {
    let p = app.palette.clone();
    // 启动器由独立原生窗口承载：隐藏的 eframe 主窗口只继续维护独立预览子视口，
    // 不再绘制旧 egui 启动器，避免两条渲染路径同时响应同一状态。
    if app.view == View::Launcher && app.using_native_launcher() {
        render_preview_window(app, ctx, &p);
        return;
    }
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
            }
        });

    ui_toast(app, ctx, &p);

    // 预览使用独立原生窗口：放在主界面渲染之后声明子视口，避免与启动器面板争抢宽度。
    render_preview_window(app, ctx, &p);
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
                            } else if app.view == View::Settings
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
                                app.go_launcher(ctx);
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
                                app.toggle_theme(ctx);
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
                        let chip_w = 18.0;
                        let edit_w = (row_w - chip_w - gaps - trailing - 2.0).max(60.0);
                        // 搜索图标：无背景，仅保留简洁图标本身。
                        let (chip_rect, _) =
                            ui.allocate_exact_size(egui::vec2(chip_w, chip_w), egui::Sense::empty());
                        let icon_rect =
                            egui::Rect::from_center_size(chip_rect.center(), egui::vec2(16.0, 16.0));
                        app.icons
                            .image_tinted(ctx, Icon::Search, 16.0, p.accent)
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
                                .on_hover_text("将当前搜索内容保存为置顶笔记")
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
            let notes_listing = app.category == Category::Notes && app.query.trim().is_empty();
            if !app.query.trim().is_empty() || notes_listing {
                let count_text = if notes_listing {
                    format!("{} 条笔记", app.items.len())
                } else {
                    format!("{} 条结果", app.items.len())
                };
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
            pinned_notes_strip(app, ui, p);

            // 笔记内嵌编辑：直接在搜索面板内编辑正文与详细内容，不跳转设置页。
            if app.note_inline_editor.is_some() {
                ui_note_editor_panel(app, ui, p);
                return;
            }

            let notes_listing = app.category == Category::Notes && app.query.trim().is_empty();
            if app.query.trim().is_empty() && !notes_listing {
                // 置顶笔记较多或窗口较矮时允许滚动，避免空状态底部快捷按钮被状态栏裁切。
                egui::ScrollArea::vertical()
                    .id_salt("craftools_empty_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui_empty_state(app, ui, ctx, p);
                    });
                return;
            }

            ui_results(app, ui, ctx, p);
        },
    );
}

/// 搜索面板内嵌的笔记编辑器：编辑正文与可选详细内容，Ctrl+Enter 保存、Esc 取消。
fn ui_note_editor_panel(app: &mut CraftoolsApp, ui: &mut egui::Ui, p: &Palette) {
    let Some(mut editor) = app.note_inline_editor.take() else {
        return;
    };
    let pinned = app
        .notes
        .iter()
        .find(|n| n.id == editor.id)
        .map(|n| n.pinned);
    let Some(pinned) = pinned else {
        // 笔记已被删除：关闭编辑器回到结果列表。
        app.cancel_note_editor();
        return;
    };
    let mut save = false;
    let mut cancel = false;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        theme::centered_row(ui, 24.0, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let (chip, _) =
                ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::empty());
            let tile_spec = p.glass.control_active.clone();
            glass::paint_glass(ui.painter(), chip, 7.0, &tile_spec);
            let icon_rect =
                egui::Rect::from_center_size(chip.center(), egui::vec2(12.0, 12.0));
            let ictx = ui.ctx().clone();
            app.icons
                .image_tinted(&ictx, Icon::Text, 12.0, p.accent)
                .paint_at(ui, icon_rect);
            ui.label(egui::RichText::new("编辑笔记").strong().size(13.0).color(p.text));
            if pinned {
                theme::badge(ui, "置顶笔记", p.accent, p.accent_soft);
            } else {
                theme::badge(ui, "快捷笔记", p.warning, p.warning_soft);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new("Ctrl+Enter 保存 · Esc 取消")
                        .size(10.0)
                        .color(p.text_muted),
                );
            });
        });
        ui.add_space(2.0);
        hairline(ui, p);
        ui.add_space(4.0);
        let field_w = (ui.available_width() - 20.0).max(160.0);

        ui.label(egui::RichText::new("正文").size(11.0).color(p.text_secondary));
        let text_resp = theme::glass_text_edit(
            ui,
            p,
            "craftools_note_inline_text",
            &mut editor.text,
            "笔记正文（必填）",
            field_w,
            2,
        );
        if editor.focus_text {
            text_resp.request_focus();
            editor.focus_text = false;
        }
        ui.add_space(3.0);

        ui.label(
            egui::RichText::new("详细内容（可选，支持多行，参与搜索匹配）")
                .size(11.0)
                .color(p.text_secondary),
        );
        theme::glass_text_edit(
            ui,
            p,
            "craftools_note_inline_desc",
            &mut editor.description,
            "补充说明、步骤、链接等（可留空）",
            field_w,
            3,
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let can_save = !editor.text.trim().is_empty();
            if theme::accent_button_enabled(
                ui,
                &mut app.icons,
                Icon::Save,
                "保存笔记",
                p,
                true,
                can_save,
            )
            .clicked()
                && can_save
            {
                save = true;
            }
            if theme::text_button(ui, "取消", p, crate::theme::ButtonKind::Ghost).clicked() {
                cancel = true;
            }
            if !can_save {
                ui.label(egui::RichText::new("正文不能为空").size(11.0).color(p.danger));
            }
        });
    });
    if save {
        app.note_inline_editor = Some(editor);
        let _ = app.commit_inline_note_editor();
    } else if cancel {
        app.cancel_note_editor();
    } else {
        app.note_inline_editor = Some(editor);
    }
}

/// 结果行的 hover 判定：除父响应外还查看整行矩形是否包含指针。
/// 行尾操作按钮是同一层里更靠上的子控件，只用 `resp.hovered()` 会在指针移到按钮上时
/// 让父行失去 hover，导致按钮被条件渲染移除后又出现，表现为鼠标掠过列表时抽动；
/// `rect_contains_pointer` 不检查同层子控件遮挡，整行（含按钮）内保持稳定悬停。
pub(crate) fn row_hover_active(ui: &egui::Ui, resp: &egui::Response, rect: egui::Rect) -> bool {
    resp.hovered() || ui.rect_contains_pointer(rect)
}

/// 结果行紧凑高度：内容（26px 图标与两行文字）上下各留约 4–6px，不预留悬停“扩张”空间。
pub(crate) const RESULT_ROW_H: f32 = 38.0;
const RESULT_ICON_SIZE: f32 = 26.0;
const RESULT_ICON_INSET_X: f32 = 12.0;
/// 行尾操作区固定宽度（3 个 26px 图标按钮；笔记多一个「编辑」按钮）。
const RESULT_ACTIONS_W_FILE: f32 = 78.0;
const RESULT_ACTIONS_W_NOTE: f32 = 104.0;

/// 结果行的固定几何。只由行矩形与条目类型决定，与悬停/选中状态无关：
/// 所有状态共用同一份坐标，悬停只替换配色，不改动任何矩形或文字位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResultRowLayout {
    /// 高亮底色矩形：铺满整行高度，仅横向内缩 1px，不预留纵向扩张空间。
    pub(crate) highlight: egui::Rect,
    pub(crate) icon: egui::Rect,
    pub(crate) text_x: f32,
    pub(crate) name_y: f32,
    pub(crate) detail_y: f32,
    /// 行尾操作按钮的固定区域（始终参与布局，非激活时仅透明不可见）。
    pub(crate) actions: egui::Rect,
    pub(crate) time_right: f32,
    pub(crate) size_right: f32,
    pub(crate) name_max_w: f32,
}

/// 结果行高亮配色 `(填充色, 强调色描边)`：在玻璃悬停/选中材质上叠加强调色，
/// 深浅主题下都清晰可辨；仅用于绘制同一固定矩形，不改变任何几何。
pub(crate) fn result_row_highlight(p: &Palette, selected: bool) -> (egui::Color32, egui::Color32) {
    let accent_at = |a: u8| glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), a);
    if selected {
        (
            glass::lerp_color(p.glass.control_active.top, accent_at(168), 0.38),
            accent_at(215),
        )
    } else {
        (
            glass::lerp_color(p.glass.control_hover.top, accent_at(108), 0.68),
            accent_at(140),
        )
    }
}

pub(crate) fn result_row_layout(rect: egui::Rect, kind: ItemKind) -> ResultRowLayout {
    let cy = rect.center().y;
    let icon = egui::Rect::from_min_size(
        egui::pos2(rect.min.x + RESULT_ICON_INSET_X, cy - RESULT_ICON_SIZE * 0.5),
        egui::vec2(RESULT_ICON_SIZE, RESULT_ICON_SIZE),
    );
    let text_x = icon.max.x + 10.0;
    let actions_w = if kind == ItemKind::Note {
        RESULT_ACTIONS_W_NOTE
    } else {
        RESULT_ACTIONS_W_FILE
    };
    let actions_right = rect.max.x - 8.0;
    let actions_left = actions_right - actions_w;
    let actions = egui::Rect::from_min_max(
        egui::pos2(actions_left, cy - 13.0),
        egui::pos2(actions_right, cy + 13.0),
    );
    let time_right = actions_left - 12.0;
    let size_right = time_right - 104.0;
    ResultRowLayout {
        highlight: rect.shrink2(egui::vec2(1.0, 0.0)),
        icon,
        text_x,
        name_y: cy - 7.0,
        detail_y: cy + 8.0,
        actions,
        time_right,
        size_right,
        name_max_w: (size_right - text_x - 8.0).max(40.0),
    }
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

/// 搜索框下方的固定笔记标签条：置顶笔记以强调高亮固定在此处展示，点击标签解除固定。
fn pinned_notes_strip(app: &mut CraftoolsApp, ui: &mut egui::Ui, p: &Palette) {
    let pinned: Vec<(u64, String, String, String)> = app
        .notes
        .iter()
        .filter(|n| n.pinned)
        .map(|n| {
            (
                n.id,
                crate::notes::note_summary(n, 24),
                n.text.clone(),
                n.description.clone(),
            )
        })
        .collect();
    if pinned.is_empty() {
        return;
    }
    let mut unpin_id: Option<u64> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (id, summary, full, description) in &pinned {
            let resp = theme::glass_pill(
                ui,
                Some(&mut app.icons),
                Some(Icon::Pin),
                summary,
                true,
                p,
                26.0,
            );
            let mut tip = format!("点击解除固定\n{full}");
            let desc = description.trim();
            if !desc.is_empty() {
                tip.push_str("\n\n");
                tip.push_str(desc);
            }
            if resp.on_hover_text(tip).clicked() {
                unpin_id = Some(*id);
            }
        }
    });
    if let Some(id) = unpin_id {
        app.toggle_note_pin(id);
    }
    ui.add_space(8.0);
}

fn ui_empty_state(app: &mut CraftoolsApp, ui: &mut egui::Ui, ctx: &egui::Context, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space(18.0);
        let (chip, _) = ui.allocate_exact_size(egui::vec2(52.0, 52.0), egui::Sense::empty());
        if p.liquid {
            theme::soft_glow(
                ui.painter(),
                chip.center(),
                86.0,
                glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 34),
            );
        }
        if let Some(logo) = app.icons.brand_logo(ctx, 52.0) {
            logo.paint_at(ui, chip);
        } else {
            let spec = p.glass.control_active.clone();
            glass::paint_glass(ui.painter(), chip, 18.0, &spec);
            let icon_rect = egui::Rect::from_center_size(chip.center(), egui::vec2(24.0, 24.0));
            app.icons
                .image_tinted(ctx, Icon::Sparkles, 24.0, p.accent)
                .paint_at(ui, icon_rect);
        }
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

/// 计算键盘选中行在滚动内容坐标系中的矩形。
/// `ScrollArea::show_rows` 只渲染可见范围内的行，选中项滚出视口后不能在行循环里找到它，
/// 因此必须按行号与渲染起始行独立推算目标位置，才能让列表跟随键盘选择滚动。
fn result_scroll_target_rect(
    selected: usize,
    range_start: usize,
    content: egui::Rect,
    row_h: f32,
    spacing_y: f32,
) -> egui::Rect {
    let row_stride = row_h + spacing_y;
    let y = content.min.y + (selected as f32 - range_start as f32) * row_stride;
    egui::Rect::from_min_size(
        egui::pos2(content.min.x, y),
        egui::vec2(content.width(), row_h),
    )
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
            if app.engine_error.is_some() && app.category != Category::Notes {
                ui.colored_label(
                    p.danger,
                    format!("索引引擎不可用: {}", app.engine_error.as_deref().unwrap_or("")),
                );
            } else if app.category == Category::Notes && app.query.trim().is_empty() {
                ui.label(
                    egui::RichText::new("还没有笔记")
                        .strong()
                        .color(p.text_secondary),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("在搜索框输入 note:内容 回车或点击「+笔记」创建笔记")
                        .size(12.0)
                        .color(p.text_muted),
                );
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
    let (head_rect, _) = ui.allocate_exact_size(egui::vec2(w, 24.0), egui::Sense::empty());
    ui.painter().text(
        egui::pos2(
            head_rect.min.x + RESULT_ICON_INSET_X + RESULT_ICON_SIZE + 10.0,
            head_rect.center().y,
        ),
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

    let row_h = RESULT_ROW_H;
    let total = app.items.len();
    let mut clicked: Option<usize> = None;
    let mut double_clicked: Option<usize> = None;
    let mut action: Option<(usize, &'static str)> = None;
    let selected_idx = app.selected.min(total.saturating_sub(1));
    let scroll_flag = app.scroll_to_selected;
    // ScrollArea 会消费并清零 smooth_scroll_delta，进入前先记录本帧是否存在滚动输入，
    // 结束后据此请求下一帧继续消费 egui 的指数平滑余量，滚动才连贯跟手。
    let scrolling_this_frame = ctx.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO);

    egui::ScrollArea::vertical()
        .id_salt("craftools_results_scroll")
        .auto_shrink([false, false])
        .show_rows(ui, row_h, total, |ui, range| {
            if scroll_flag {
                // 在 ScrollArea 内部设置滚动目标才会被本帧的 ScrollArea::end 消费；
                // 此前放在 show_rows 之后设置时目标无人接收，选中项滚出可见范围后列表不会跟随。
                let target = result_scroll_target_rect(
                    selected_idx,
                    range.start,
                    ui.max_rect(),
                    row_h,
                    ui.spacing().item_spacing.y,
                );
                ui.scroll_to_rect(target, None);
            }
            for i in range {
                let Some(item) = app.items.get(i).cloned() else {
                    continue;
                };
                let w = ui.available_width();
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(w, row_h), egui::Sense::click());
                let selected = i == selected_idx;
                // 悬停即时命中（不再防抖延迟）：行尾按钮始终参与布局且整行矩形包含判断，
                // 不存在子控件抢 hover 导致的闪烁；颜色用 80ms 平滑过渡，跟手且丝滑。
                let hovered = row_hover_active(ui, &resp, rect);
                // 悬停/选中只替换固定几何上的配色：行高、图标、文字与列坐标全部来自
                // `result_row_layout`，与状态无关，因此不会产生任何文字或控件位移。
                let row = result_row_layout(rect, item.kind);
                let sel_t = ctx.animate_bool_with_time(resp.id.with("row_sel"), selected, 0.08);
                let hov_t = ctx.animate_bool_with_time(
                    resp.id.with("row_hov"),
                    hovered && !selected,
                    0.08,
                );
                let active_t = sel_t.max(hov_t);
                if active_t > 0.01 {
                    let (fill, rim) = result_row_highlight(p, selected);
                    let radius = egui::CornerRadius::same(10);
                    ui.painter().rect_filled(
                        row.highlight,
                        radius,
                        glass::scale_alpha(fill, active_t),
                    );
                    ui.painter().rect_stroke(
                        row.highlight.shrink(0.5),
                        radius,
                        egui::Stroke::new(1.0_f32, glass::scale_alpha(rim, active_t)),
                        egui::epaint::StrokeKind::Inside,
                    );
                    if selected {
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(row.highlight.min.x + 4.0, row.highlight.center().y - 9.0),
                            egui::vec2(3.0, 18.0),
                        );
                        ui.painter().rect_filled(
                            bar,
                            egui::CornerRadius::same(2),
                            glass::scale_alpha(p.accent, sel_t),
                        );
                    }
                }

                let icon_rect = row.icon;
                let tile_target = if selected {
                    p.glass.control_active.bottom
                } else {
                    p.glass.control_hover.bottom
                };
                let tile_fill =
                    glass::lerp_color(p.glass.control.bottom, tile_target, active_t);
                ui.painter().rect_filled(icon_rect, egui::CornerRadius::same(8), tile_fill);
                let ictx = ui.ctx().clone();
                let shell_tex = item.shell_icon_path.as_ref().and_then(|path| {
                    app.icons
                        .shell_texture(&ictx, path, item.shell_is_dir, item.shell_is_app)
                });
                if let Some(tex) = shell_tex {
                    let r = egui::Rect::from_center_size(icon_rect.center(), egui::vec2(19.0, 19.0));
                    ui.painter().image(
                        tex,
                        r,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                } else {
                    let icon_img = app.icons.image_tinted(&ictx, item.icon, 14.0, item.tint);
                    icon_img.paint_at(
                        ui,
                        egui::Rect::from_center_size(icon_rect.center(), egui::vec2(14.0, 14.0)),
                    );
                }

                // 操作区占据行尾固定宽度（笔记多一个「编辑」按钮），元数据列在其左侧排布：
                // 行尾 8px 内边距 → 图标按钮 → 12px 间隔 → 修改时间 → 104px → 大小。
                // 悬停/选中时右侧列不跳动，也与表头“大小/修改时间”右对齐位置一致。
                let cy = rect.center().y;
                elided_text(
                    ui,
                    egui::pos2(row.text_x, row.name_y),
                    egui::Align2::LEFT_CENTER,
                    &item.name,
                    egui::FontId::proportional(13.0),
                    p.text,
                    row.name_max_w,
                );
                let detail_color =
                    glass::lerp_color(p.text_muted, p.text_secondary, active_t);
                elided_text(
                    ui,
                    egui::pos2(row.text_x, row.detail_y),
                    egui::Align2::LEFT_CENTER,
                    &item.detail,
                    egui::FontId::proportional(11.0),
                    detail_color,
                    row.name_max_w,
                );

                let size_text = item.size_label();
                if !size_text.is_empty() {
                    ui.painter().text(
                        egui::pos2(row.size_right, cy),
                        egui::Align2::RIGHT_CENTER,
                        size_text,
                        egui::FontId::proportional(11.0),
                        p.text_muted,
                    );
                }
                let time_text = item.time_label();
                if !time_text.is_empty() {
                    ui.painter().text(
                        egui::pos2(row.time_right, cy),
                        egui::Align2::RIGHT_CENTER,
                        time_text,
                        egui::FontId::proportional(11.0),
                        p.text_muted,
                    );
                }

                // 操作按钮始终以固定矩形参与布局；非激活行只把透明度置 0。这样悬停时
                // 不新增/移除控件，只改变底色、文字与按钮的配色/透明度，零位移。
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .id_salt(("craftools_row_actions", i))
                        .max_rect(row.actions)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        ui.set_opacity(active_t.clamp(0.0, 1.0));
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let pin_tip = if item.pinned { "取消置顶" } else { "置顶笔记" };
                        let actions: &[(Icon, &str, &str)] = match item.kind {
                            ItemKind::Note => &[
                                (Icon::Copy, "复制笔记", "open"),
                                (Icon::Text, "编辑笔记", "edit"),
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

                if resp.clicked() {
                    clicked = Some(i);
                }
                if resp.double_clicked() {
                    double_clicked = Some(i);
                }
            }
        });

    if scrolling_this_frame {
        // egui 对滚轮做指数平滑，本帧只消费部分增量；主动请求连续帧直到平滑余量耗尽。
        ctx.request_repaint();
    }

    if scroll_flag {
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
            "edit" => {
                if let Some(crate::launcher::NoteAction::Copy(id)) = item.note_action {
                    app.open_note_editor(id);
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

fn preview_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("craftools_preview_window")
}

/// 独立预览窗口的初始尺寸与位置（全部为 egui 逻辑点）：
/// 优先摆在启动器右侧/左侧的显示器剩余空间里，并随剩余宽度放大；两侧都放不下时
/// 取较宽的 460 点窗口贴工作区右缘，仍明显大于原先内嵌的约 326 点面板。
pub(crate) fn preview_window_layout(
    main: egui::Rect,
    work: egui::Rect,
) -> (egui::Pos2, egui::Vec2) {
    let gap = 12.0;
    let margin = 14.0;
    let target_w = (work.width() * 0.42).clamp(520.0, 820.0);
    let target_h = (work.height() - 120.0).clamp(420.0, 760.0);
    let min_side = 400.0;
    let right_space = work.max.x - (main.max.x + gap + margin);
    let left_space = main.min.x - (work.min.x + gap + margin);
    let (width, x) = if right_space >= min_side {
        (target_w.min(right_space), main.max.x + gap)
    } else if left_space >= min_side {
        let w = target_w.min(left_space);
        (w, main.min.x - gap - w)
    } else {
        let w = target_w.min(460.0).min(work.width() - margin * 2.0);
        (w, (work.max.x - margin - w).max(work.min.x + margin))
    };
    let height = target_h.min(work.height() - margin * 2.0).max(280.0);
    let min_y = work.min.y + margin;
    let max_y = (work.max.y - height - margin).max(min_y);
    let y = main.min.y.clamp(min_y, max_y);
    (egui::pos2(x, y), egui::vec2(width, height))
}

fn preview_window_rects(ctx: &egui::Context, ppp: f32) -> (egui::Rect, egui::Rect) {
    let fallback_monitor = egui::vec2(1920.0, 1080.0);
    match winutil::main_and_work_area_rects() {
        Some(((ml, mt, mr, mb), (wl, wt, wr, wb))) => (
            egui::Rect::from_min_max(
                egui::pos2(ml as f32 / ppp, mt as f32 / ppp),
                egui::pos2(mr as f32 / ppp, mb as f32 / ppp),
            ),
            egui::Rect::from_min_max(
                egui::pos2(wl as f32 / ppp, wt as f32 / ppp),
                egui::pos2(wr as f32 / ppp, wb as f32 / ppp),
            ),
        ),
        None => {
            let outer = ctx
                .input(|i| i.viewport().outer_rect)
                .unwrap_or_else(|| {
                    egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(860.0, 580.0),
                    )
                });
            (
                outer,
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), fallback_monitor),
            )
        }
    }
}

fn preview_window_builder(
    size: egui::Vec2,
    position: Option<egui::Pos2>,
) -> egui::ViewportBuilder {
    let mut builder = egui::ViewportBuilder::default()
        .with_title(crate::winutil::PREVIEW_WINDOW_TITLE)
        .with_inner_size(size)
        .with_resizable(false)
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_taskbar(false)
        .with_active(false)
        .with_visible(true);
    // 位置只在首次创建时下发：用户拖动后不再每帧重置，窗口可独立摆放。
    if let Some(pos) = position {
        builder = builder.with_position(pos);
    }
    builder
}

/// 把保存的手工拖放位置限制在工作区内，避免显示器变化后窗口落在屏幕外。
fn clamp_preview_window_pos(
    pos: egui::Pos2,
    size: egui::Vec2,
    work: egui::Rect,
) -> egui::Pos2 {
    let margin = 8.0;
    let min_x = work.min.x + margin;
    let max_x = (work.max.x - size.x - margin).max(min_x);
    let min_y = work.min.y + margin;
    let max_y = (work.max.y - size.y - margin).max(min_y);
    egui::pos2(pos.x.clamp(min_x, max_x), pos.y.clamp(min_y, max_y))
}

/// 主窗口每帧同步预览快照并声明独立预览视口；不需要预览时不声明，eframe 会自动销毁子窗口。
fn render_preview_window(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let shared = app.preview_window.clone();
    let (close_req, open_req) = {
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        (std::mem::take(&mut sh.action_close), sh.action_open.take())
    };
    if close_req {
        app.preview_open = false;
    }
    if let Some(action) = open_req {
        let res = match &action {
            crate::preview::PreviewOpenAction::Path(path) => winutil::shell_open(path),
            crate::preview::PreviewOpenAction::Url(url) => winutil::open_url(url),
        };
        match res {
            Ok(()) => app.set_status(format!("已打开: {}", action.describe()), true),
            Err(e) => app.set_status(format!("打开失败: {e:#}"), false),
        }
    }

    let ppp = ctx.pixels_per_point().max(0.1);
    let selected = app.items.get(app.selected).filter(|i| i.previewable).cloned();
    let show = app.view == View::Launcher
        && app.window_visible
        && app.preview_open
        && app.note_inline_editor.is_none()
        && selected.is_some();
    let Some(item) = selected.filter(|_| show) else {
        if app.preview_window_visible {
            app.preview_window_visible = false;
            if let Some((left, top, _, _)) = winutil::preview_window_rect_physical() {
                app.preview_window_pos =
                    Some(egui::pos2(left as f32 / ppp, top as f32 / ppp));
            }
        }
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        sh.path = None;
        return;
    };

    let first_show = !app.preview_window_visible;
    app.preview_window_visible = true;
    app.preview
        .sync(ctx, &item.path, item.is_dir, item.size, item.modified);
    {
        let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
        sh.kind = app.preview.kind.clone();
        sh.item_name = item.name.clone();
        sh.item_icon = item.icon;
        sh.item_tint = item.tint;
        sh.path = Some(item.path.clone());
        sh.palette = Some(p.clone());
        sh.alpha = app.window_alpha.clamp(0.0, 1.0);
    }

    let id = preview_viewport_id();
    let (main_rect, work_rect) = preview_window_rects(ctx, ppp);
    let (default_pos, size) = preview_window_layout(main_rect, work_rect);
    let position = if first_show {
        Some(match app.preview_window_pos {
            Some(saved) => clamp_preview_window_pos(saved, size, work_rect),
            None => default_pos,
        })
    } else {
        None
    };
    let builder = preview_window_builder(size, position);
    let dark = app.theme == crate::theme::ThemeMode::Dark;
    // 子窗口由 eframe 在父帧结束后创建；首次找到 HWND 后立即加上不抢焦点样式与圆角区域。
    if !winutil::configure_preview_window(dark) {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    ctx.show_viewport_deferred(id, builder, move |pctx, class| {
        preview_window_ui(pctx, class, &shared);
    });
    // 选中项或主题变化后驱动子视口重绘（共享 GL 上下文，预览纹理可直接复用）。
    ctx.request_repaint_of(id);
}

fn preview_window_contents(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    p: &Palette,
    sh: &mut crate::preview::PreviewWindowState,
) {
    ui.set_min_width(ui.available_width());
    ui.set_min_height(ui.available_height());

    // 整块预览内容区域都可按住拖动窗口（空白/图片区）；文字滚动区关闭 drag_to_scroll，
    // 避免抢走拖动。标题栏稍后再叠一层置顶拖动区，按下即开始移动，不受标题文字命中影响。
    let full_rect = ui.available_rect_before_wrap();
    let drag = ui
        .interact(
            full_rect,
            ui.id().with("preview_window_drag"),
            egui::Sense::click_and_drag(),
        )
        .on_hover_cursor(egui::CursorIcon::Move);
    if drag.is_pointer_button_down_on() || drag.drag_started() {
        winutil::begin_preview_window_drag();
    }
    let header_top = ui.cursor().min.y;

    theme::centered_row(ui, 36.0, |ui| {
        ui.spacing_mut().item_spacing.x = 9.0;
        let ictx = ui.ctx().clone();
        let (grip, _) = ui.allocate_exact_size(egui::vec2(6.0, 18.0), egui::Sense::hover());
        for col in 0..2 {
            for row in 0..3 {
                ui.painter().circle_filled(
                    egui::pos2(
                        grip.min.x + 1.2 + col as f32 * 3.4,
                        grip.center().y - 4.2 + row as f32 * 4.2,
                    ),
                    1.05,
                    glass::scale_alpha(p.text_muted, 0.75),
                );
            }
        }
        let (chip, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::empty());
        glass::paint_glass(ui.painter(), chip, 8.0, &p.glass.control_active);
        let icon_rect = egui::Rect::from_center_size(chip.center(), egui::vec2(16.0, 16.0));
        sh.icons
            .image_tinted(&ictx, sh.item_icon, 16.0, sh.item_tint)
            .paint_at(ui, icon_rect);
        // 先为关闭按钮预留固定宽度，长路径/文件名只在剩余宽度内截断，不会把按钮挤出标题栏。
        let text_w = (ui.available_width() - 34.0 - 12.0).max(60.0);
        ui.allocate_ui_with_layout(
            egui::vec2(text_w, 36.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&sh.item_name)
                            .strong()
                            .size(13.5)
                            .color(p.text),
                    )
                    .truncate(),
                );
                if let Some(path) = sh.path.as_ref() {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(path.display().to_string())
                                .size(10.0)
                                .color(p.text_muted),
                        )
                        .truncate(),
                    );
                }
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::icon_button(ui, &mut sh.icons, Icon::Close, 12.0, p, "关闭预览（Tab）")
                .clicked()
            {
                sh.action_close = true;
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
        });
    });
    // 标题栏置顶拖动区：覆盖标题图标/文字/空白区域，但排除右侧关闭按钮（44px），
    // 按下左键即触发窗口移动，无需先超过拖拽阈值，也不会挡住关闭按钮点击。
    let header_bottom = ui.cursor().min.y;
    let header_rect = egui::Rect::from_min_max(
        egui::pos2(full_rect.min.x, header_top),
        egui::pos2((full_rect.max.x - 44.0).max(full_rect.min.x), header_bottom),
    );
    let header_drag = ui
        .interact(
            header_rect,
            ui.id().with("preview_window_header_drag"),
            egui::Sense::click_and_drag(),
        )
        .on_hover_cursor(egui::CursorIcon::Move);
    if header_drag.is_pointer_button_down_on() || header_drag.drag_started() {
        winutil::begin_preview_window_drag();
    }
    ui.add_space(6.0);
    hairline(ui, p);
    ui.add_space(4.0);
    let open_req = crate::preview::show(
        ui,
        &sh.kind,
        sh.path.as_deref(),
        &mut sh.icons,
        p,
    );
    if let Some(action) = open_req {
        sh.action_open = Some(action);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

fn preview_window_ui(
    ctx: &egui::Context,
    class: egui::ViewportClass,
    shared: &std::sync::Arc<std::sync::Mutex<crate::preview::PreviewWindowState>>,
) {
    let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = sh.palette.clone() else {
        return;
    };

    // 正常桌面后端不会走到 Embedded；若后端不支持多视口，退化为启动器内的浮动窗口，
    // 保证预览仍可用而不是直接消失。
    if matches!(class, egui::ViewportClass::Embedded) {
        egui::Window::new("预览")
            .id(egui::Id::new("craftools_preview_window_embedded"))
            .collapsible(false)
            .resizable(true)
            .default_size([520.0, 560.0])
            .show(ctx, |ui| {
                preview_window_contents(ui, ctx, &p, &mut sh);
            });
        return;
    }

    // 子视口通常不抢焦点；若因平台行为收到键盘事件，Tab / Space / Esc 都关闭预览。
    let close_by_key = ctx.input_mut(|i| {
        let esc = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        let tab = i.consume_key(egui::Modifiers::NONE, egui::Key::Tab);
        let space = i.consume_key(egui::Modifiers::NONE, egui::Key::Space);
        esc || tab || space
    });
    let close_requested = ctx.input(|i| i.viewport().close_requested());
    if close_by_key || close_requested {
        sh.action_close = true;
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    let alpha = sh.alpha.clamp(0.0, 1.0);
    theme::paint_window_glass(ctx, &p, alpha);
    // 窗口本身已是整窗玻璃底板，内容直接排在同一层表面上，不再额外套 Panel 卡片。
    let frame = egui::Frame::NONE.inner_margin(Margin {
        left: 16,
        right: 16,
        top: 10,
        bottom: 12,
    });
    egui::CentralPanel::default()
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            preview_window_contents(ui, ctx, &p, &mut sh);
        });
    // 无边框窗口的拖动由鼠标位移驱动：拖动期间在子视口中推进并持续重绘，
    // 同时唤醒主视口以便下一帧重新声明子视口（避免子视口停帧导致窗口卡住）。
    if winutil::tick_preview_window_drag() {
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        ctx.request_repaint();
    }
}

fn ui_status_bar(app: &mut CraftoolsApp, ctx: &egui::Context, p: &Palette) {
    let alpha = app.window_alpha.clamp(0.0, 1.0);
    let memory_bytes = app.memory_bytes();
    let frame = egui::Frame::NONE.inner_margin(Margin {
        left: 14,
        right: 14,
        top: 2,
        bottom: 5,
    });
    egui::TopBottomPanel::bottom("craftools_status_bar")
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            // 底部状态栏不再绘制独立背景/边框/阴影，直接固定在窗口最外层容器底部。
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
                let stats_opt = app.status_stats();
                let engine_present = stats_opt.is_some();
                let stats = stats_opt.unwrap_or_default();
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, Rect};

    #[test]
    fn compact_result_row_fits_content_without_vertical_reserved_space() {
        let rect = Rect::from_min_size(pos2(0.0, 10.0), vec2(640.0, RESULT_ROW_H));
        assert!(
            rect.height() < 44.0,
            "result rows should be tighter than the previous 44px layout"
        );
        let row = result_row_layout(rect, ItemKind::File);
        assert_eq!(
            row.highlight.height(),
            rect.height(),
            "highlight must fill the whole row height with no vertical inset"
        );
        assert!(row.icon.min.y >= rect.min.y && row.icon.max.y <= rect.max.y);
        // 两行文字（13px/11px 字号）上下边界均落在行内。
        assert!(row.name_y - 9.0 >= rect.min.y);
        assert!(row.detail_y + 8.0 <= rect.max.y);
    }

    #[test]
    fn result_row_columns_align_with_header_and_never_overlap_name_area() {
        let rect = Rect::from_min_size(pos2(12.0, 0.0), vec2(700.0, RESULT_ROW_H));
        for kind in [ItemKind::File, ItemKind::Note, ItemKind::Calculator] {
            let row = result_row_layout(rect, kind);
            assert_eq!(row.time_right, row.actions.min.x - 12.0);
            assert_eq!(row.size_right, row.time_right - 104.0);
            if kind != ItemKind::Note {
                assert_eq!(row.time_right, rect.max.x - 98.0);
                assert_eq!(row.size_right, rect.max.x - 202.0);
            }
            assert!(row.text_x + row.name_max_w <= row.size_right - 8.0 + 0.01);
            assert_eq!(row.actions.max.x, rect.max.x - 8.0);
            assert!(row.actions.min.x > row.time_right);
            assert_eq!(row.actions.min.x - row.time_right, 12.0);
            assert!(row.actions.min.y >= rect.min.y && row.actions.max.y <= rect.max.y);
        }
    }

    #[test]
    fn result_row_highlight_is_more_prominent_than_plain_glass_in_both_themes() {
        for palette in [Palette::dark(), Palette::light()] {
            let (hover_fill, hover_rim) = result_row_highlight(&palette, false);
            assert!(
                hover_fill.a() >= 64,
                "hover fill should be clearly visible, got alpha {}",
                hover_fill.a()
            );
            let tint = hover_fill.b() as i32 - hover_fill.r() as i32;
            assert!(tint >= 20, "hover fill should carry an accent tint, got {tint}");
            assert!(hover_rim.a() >= 120, "hover rim should outline the row");
            let base = palette.glass.control_hover.top;
            assert!(
                hover_fill.a() > base.a() || tint > base.b() as i32 - base.r() as i32,
                "highlight must be more visible than the plain control hover color"
            );
            let (sel_fill, sel_rim) = result_row_highlight(&palette, true);
            assert!(sel_fill.a() > hover_fill.a());
            assert!(sel_rim.a() > hover_rim.a());
        }
    }

    #[test]
    fn stacked_result_rows_keep_identical_relative_geometry() {
        let first = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, RESULT_ROW_H));
        let second = first.translate(vec2(0.0, RESULT_ROW_H));
        let a = result_row_layout(first, ItemKind::File);
        let b = result_row_layout(second, ItemKind::File);
        assert_eq!(b.icon.min.y - a.icon.min.y, RESULT_ROW_H);
        assert_eq!(b.name_y - a.name_y, RESULT_ROW_H);
        assert_eq!(b.detail_y - a.detail_y, RESULT_ROW_H);
        assert_eq!(b.actions.min.y - a.actions.min.y, RESULT_ROW_H);
        assert_eq!(a.text_x, b.text_x);
        assert_eq!(a.name_max_w, b.name_max_w);
    }

    #[test]
    fn preview_window_uses_full_side_space_next_to_centered_launcher() {
        let work = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1040.0));
        let main = Rect::from_center_size(work.center(), vec2(860.0, 580.0));
        let (pos, size) = preview_window_layout(main, work);
        let right_space = work.max.x - main.max.x - 12.0 - 14.0;
        assert!(pos.x >= main.max.x + 12.0, "preview should sit right of the launcher");
        assert!((size.x - right_space).abs() < 0.01, "preview should use the available side width");
        assert!(size.x > 420.0, "preview should be wider than the old 326-point side panel");
        assert!(size.y > 580.0, "preview should be taller than the launcher");
        assert!(pos.y >= 14.0 && pos.y + size.y <= work.max.y - 14.0 + 0.01);
    }

    #[test]
    fn preview_window_moves_to_left_when_right_side_is_crowded() {
        let work = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1040.0));
        let main = Rect::from_min_size(pos2(900.0, 200.0), vec2(860.0, 580.0));
        let (pos, size) = preview_window_layout(main, work);
        assert!(pos.x + size.x <= main.min.x - 12.0, "preview should sit left of the launcher");
        assert!(size.x >= 400.0);
    }

    #[test]
    fn preview_window_stays_readable_and_on_screen_when_no_side_room_exists() {
        let work = Rect::from_min_size(pos2(0.0, 0.0), vec2(1366.0, 728.0));
        let main = Rect::from_center_size(work.center(), vec2(860.0, 580.0));
        let (pos, size) = preview_window_layout(main, work);
        assert!(size.x >= 420.0, "fallback window must stay readable");
        assert!(size.y >= 420.0);
        assert!(pos.x >= 14.0 && pos.x + size.x <= work.max.x - 14.0 + 0.01);
        assert!(pos.y >= 14.0 && pos.y + size.y <= work.max.y - 14.0 + 0.01);
    }

    #[test]
    fn saved_preview_position_is_clamped_inside_work_area() {
        let work = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1040.0));
        let size = vec2(504.0, 760.0);
        let off_right = clamp_preview_window_pos(pos2(1800.0, -120.0), size, work);
        assert_eq!(off_right, pos2(1920.0 - 504.0 - 8.0, 8.0));
        let inside = clamp_preview_window_pos(pos2(600.0, 180.0), size, work);
        assert_eq!(inside, pos2(600.0, 180.0));
    }

    #[test]
    fn keyboard_selection_scroll_target_tracks_rows_outside_rendered_range() {
        let content = Rect::from_min_size(pos2(20.0, 100.0), vec2(500.0, 200.0));
        let row_h = RESULT_ROW_H;
        let spacing_y = 6.0;
        // 可见范围从第 20 行开始渲染，但选中第 25 行（范围外）时目标仍在正确的内容坐标。
        let below = result_scroll_target_rect(25, 20, content, row_h, spacing_y);
        assert_eq!(below.min.y, 100.0 + 5.0 * (row_h + spacing_y));
        assert_eq!(below.height(), row_h);
        assert_eq!(below.width(), 500.0);
        // 选中项位于可见范围上方时得到负向偏移，向上滚动同样有正确目标。
        let above = result_scroll_target_rect(3, 20, content, row_h, spacing_y);
        assert_eq!(above.min.y, 100.0 - 17.0 * (row_h + spacing_y));
        // 相邻行的目标间隔必须等于“行高 + 行间距”，与 show_rows 的布局一致。
        let a = result_scroll_target_rect(20, 20, content, row_h, spacing_y);
        let b = result_scroll_target_rect(21, 20, content, row_h, spacing_y);
        assert_eq!(b.min.y - a.min.y, row_h + spacing_y);
    }
}

