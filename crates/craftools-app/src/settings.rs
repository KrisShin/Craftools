//! 设置页：左侧导航 + 右侧分组卡片；外观、启动器/书签、索引、截图录屏、视频编辑、保持唤醒、组件包、快捷键、关于与更新。

use eframe::egui;
use std::sync::atomic::Ordering;
use craftools_core::{AwakeMode, Bookmark};
use craftools_icons::Icon;
use craftools_packs::InstallStatus;

use crate::app::{awake_duration_label, CraftoolsApp};
use crate::glass::{self, tokens, Material};
use crate::icons;
use crate::theme::{self, ButtonKind, Palette, ThemePreference};
use crate::util;
use crate::winutil;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    Appearance,
    Launcher,
    Index,
    Capture,
    VideoEditor,
    Awake,
    Packs,
    Shortcuts,
    About,
}

impl SettingsTab {
    const ALL: &'static [(Self, &'static str, Icon)] = &[
        (Self::Appearance, "外观", Icon::Sun),
        (Self::Launcher, "启动器与书签", Icon::Sparkles),
        (Self::Index, "搜索索引", Icon::Database),
        (Self::Capture, "截图与录屏", Icon::Camera),
        (Self::VideoEditor, "视频编辑", Icon::Video),
        (Self::Awake, "保持唤醒", Icon::Coffee),
        (Self::Packs, "组件包", Icon::Package),
        (Self::Shortcuts, "快捷键", Icon::Keyboard),
        (Self::About, "关于与更新", Icon::Info),
    ];
}

pub(crate) enum UpdateUi {
    Idle,
    Checking,
    UpToDate(String),
    Available(craftools_core::updater::UpdateInfo),
    Failed(String),
    Downloading,
    Applied,
    ApplyFailed(String),
}

pub(crate) struct SettingsState {
    pub extra_exclusions: String,
    pub whitelist: String,
    pub screenshot_dir: String,
    pub recording_dir: String,
    pub fps: u32,
    pub update: UpdateUi,
    pub awake_mode: AwakeMode,
    pub awake_minutes: Option<u32>,
    /// 新增托盘保持唤醒选项的「天 / 小时 / 分」输入缓冲。
    pub awake_new_days: String,
    pub awake_new_hours: String,
    pub awake_new_mins: String,
    pub bookmarks: Vec<(String, String)>,
    pub new_bm_name: String,
    pub new_bm_url: String,
    pub import_pack_id: String,
    pub import_pack_path: String,
    /// 正在编辑的笔记 id（None 表示未展开编辑器）。
    pub note_edit_id: Option<u64>,
    pub note_edit_text: String,
    pub note_edit_desc: String,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            extra_exclusions: String::new(),
            whitelist: String::new(),
            screenshot_dir: String::new(),
            recording_dir: String::new(),
            fps: 30,
            update: UpdateUi::Idle,
            awake_mode: AwakeMode::SystemAndDisplay,
            awake_minutes: None,
            awake_new_days: String::new(),
            awake_new_hours: String::new(),
            awake_new_mins: String::new(),
            bookmarks: Vec::new(),
            new_bm_name: String::new(),
            new_bm_url: String::new(),
            import_pack_id: String::new(),
            import_pack_path: String::new(),
            note_edit_id: None,
            note_edit_text: String::new(),
            note_edit_desc: String::new(),
        }
    }
}

enum PackAction {
    Install(String),
    Uninstall(String),
    Import(String, String),
}

fn parse_lines(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in s.lines() {
        let l = line.trim();
        if !l.is_empty() && !out.iter().any(|x| x == l) {
            out.push(l.to_string());
        }
    }
    out
}

impl CraftoolsApp {
    pub(crate) fn ui_settings(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context) {
        let p = self.palette.clone();
        let mut want_save = false;
        let mut explicit_save = false;
        let mut want_rebuild = false;
        let mut rule_toggle: Option<(String, bool)> = None;
        let mut save_custom = false;
        let mut save_dirs = false;
        let mut save_bookmarks = false;
        let mut start_check_update = false;
        let mut start_download = false;
        let mut pack_action: Option<PackAction> = None;
        let mut awake_ui = AwakeUiOut::default();

        let rules = craftools_index::default_exclusion_rules();
        let pack_entries = self.packs.manifest().packs.clone();
        let stats = match &self.stats_cache {
            Some((at, s)) if at.elapsed() < std::time::Duration::from_millis(400) => s.clone(),
            _ => {
                let s = self.engine.as_ref().map(|e| e.stats()).unwrap_or_default();
                self.stats_cache = Some((std::time::Instant::now(), s.clone()));
                s
            }
        };
        let default_screenshot = craftools_core::paths::default_screenshot_dir();
        let default_recording = craftools_core::paths::default_recording_dir();
        let data_dir = craftools_core::paths::data_dir();
        let version = env!("CARGO_PKG_VERSION");
        let awake_status = self.awake.status();

        // 在进入横向布局前取整个中央面板的可用尺寸：
        // 横向布局内部的 available_height 会按单行高度计算，导致导航/内容容器只有半高、底部留白。
        let avail = ui.available_size();

        ui.horizontal(|ui| {
            // ---------------- 左侧导航（独立玻璃层） ----------------
            let nav_w = 186.0;
            theme::glass_card(
                ui,
                &p,
                crate::glass::Material::Panel,
                crate::glass::tokens::RADIUS_PANEL as f32,
                egui::Margin::symmetric(8, 12),
                |ui| {
                    ui.set_width(nav_w);
                    // 卡片内边距上下各 12，减去后与右侧内容等高。
                    ui.set_min_height((avail.y - 24.0).max(0.0));
                    ui.vertical(|ui| {
                        theme::centered_row(ui, 23.0, |ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (chip, _) =
                                ui.allocate_exact_size(egui::vec2(23.0, 23.0), egui::Sense::empty());
                            let spec = p.glass.control_active.clone();
                            crate::glass::paint_glass(ui.painter(), chip, 7.0, &spec);
                            let ictx = ui.ctx().clone();
                            let r = egui::Rect::from_center_size(chip.center(), egui::vec2(13.0, 13.0));
                            self.icons
                                .image_tinted(&ictx, Icon::Settings, 13.0, p.accent)
                                .paint_at(ui, r);
                            ui.label(egui::RichText::new("设置").strong().size(15.0).color(p.text));
                        });
                        ui.add_space(8.0);
                        settings_hairline(ui, &p);
                        ui.add_space(8.0);
                        // 最小窗口高度下导航项会超出卡片，用滚动区域保证所有页签可达。
                        let nav_scroll_h = ui.available_height().max(0.0);
                        egui::ScrollArea::vertical()
                            .id_salt("craftools_settings_nav_scroll")
                            .auto_shrink([false, false])
                            .max_height(nav_scroll_h)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for &(tab, label, icon) in SettingsTab::ALL {
                                    let active = self.settings_tab == tab;
                                    let item_w = (nav_w - 4.0).min(ui.available_width());
                                    if settings_nav_item(
                                        ui,
                                        &mut self.icons,
                                        icon,
                                        label,
                                        active,
                                        &p,
                                        item_w,
                                    ) {
                                        self.settings_tab = tab;
                                    }
                                }
                                ui.add_space(8.0);
                                settings_hairline(ui, &p);
                                ui.add_space(8.0);
                                ui.vertical_centered(|ui| {
                                    theme::badge(
                                        ui,
                                        &format!("Craftools v{version}"),
                                        p.text_muted,
                                        p.surface_alt,
                                    );
                                });
                            });
                    });
                },
            );

            ui.add_space(10.0);

            // 页面切换过渡：在导航项可能已更新的本帧内检测标签变化，
            // 使右侧新页面从 0 → 1 平滑淡入并轻微上移，避免切换瞬间闪现一帧。
            let tab_idx = self.settings_tab as usize;
            let trans_key = egui::Id::new("craftools_settings_tab_transition");
            let dt = _ctx.input(|i| i.stable_dt).min(0.05);
            let (mut t, last): (f32, Option<usize>) = _ctx.data(|d| {
                (
                    d.get_temp(trans_key.with("t")).unwrap_or(1.0_f32),
                    d.get_temp(trans_key.with("last")),
                )
            });
            if last != Some(tab_idx) {
                t = 0.0;
                _ctx.data_mut(|d| d.insert_temp(trans_key.with("last"), tab_idx));
            }
            if t < 1.0 {
                t = (t + dt / crate::glass::tokens::MOTION_BASE).min(1.0);
                _ctx.request_repaint();
                _ctx.data_mut(|d| d.insert_temp(trans_key.with("t"), t));
            }
            let eased = 1.0 - (1.0 - t).powi(3);

            // ---------------- 右侧内容 ----------------
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.multiply_opacity(eased.clamp(0.0, 1.0));
                    ui.add_space((1.0 - eased) * 8.0);
                    egui::ScrollArea::vertical()
                        .id_salt("craftools_settings_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            match self.settings_tab {
                                SettingsTab::Appearance => {
                                    ui_appearance_settings(self, ui, &p);
                                }
                                SettingsTab::Launcher => {
                                    ui_launcher_settings(
                                        self,
                                        ui,
                                        &p,
                                        &mut save_bookmarks,
                                        &mut explicit_save,
                                    );
                                }
                                SettingsTab::Index => {
                                    ui_index_settings(
                                        self,
                                        ui,
                                        &p,
                                        &rules,
                                        &stats,
                                        &mut rule_toggle,
                                        &mut save_custom,
                                        &mut want_rebuild,
                                        &mut explicit_save,
                                    );
                                }
                                SettingsTab::Capture => {
                                    ui_capture_settings(
                                        self,
                                        ui,
                                        &p,
                                        &default_screenshot,
                                        &default_recording,
                                        &mut save_dirs,
                                        &mut explicit_save,
                                    );
                                }
                                SettingsTab::VideoEditor => {
                                    self.ui_video_editor(ui, _ctx, &p);
                                }
                                SettingsTab::Awake => {
                                    ui_awake_settings(
                                        self,
                                        ui,
                                        &p,
                                        awake_status,
                                        &mut awake_ui,
                                    );
                                }
                                SettingsTab::Packs => {
                                    ui_pack_settings(
                                        self,
                                        ui,
                                        &p,
                                        &pack_entries,
                                        &mut pack_action,
                                    );
                                }
                                SettingsTab::Shortcuts => ui_shortcuts_settings(self, ui, &p),
                                SettingsTab::About => {
                                    ui_about_settings(
                                        self,
                                        ui,
                                        &p,
                                        version,
                                        &data_dir,
                                        &mut start_check_update,
                                        &mut start_download,
                                    );
                                }
                            }
                            ui.add_space(16.0);
                        });
                },
            );
        });

        // ---------------- 应用变更 ----------------
        if let Some((id, enabled)) = rule_toggle {
            self.config.exclusion_overrides.insert(id, enabled);
            want_save = true;
        }
        if save_custom {
            self.config.extra_exclusions = parse_lines(&self.settings.extra_exclusions);
            self.config.whitelist = parse_lines(&self.settings.whitelist);
            self.settings.extra_exclusions = self.config.extra_exclusions.join("\n");
            self.settings.whitelist = self.config.whitelist.join("\n");
            want_save = true;
        }
        if save_dirs {
            let sd = self.settings.screenshot_dir.trim().to_string();
            self.config.screenshot_dir = if sd.is_empty() { None } else { Some(sd) };
            let rd = self.settings.recording_dir.trim().to_string();
            self.config.recording_dir = if rd.is_empty() { None } else { Some(rd) };
            self.config.record_fps = self.settings.fps.clamp(15, 60);
            want_save = true;
        }
        if save_bookmarks {
            self.config.bookmarks = self
                .settings
                .bookmarks
                .iter()
                .filter(|(n, u)| !n.trim().is_empty() && !u.trim().is_empty())
                .map(|(n, u)| Bookmark {
                    name: n.trim().to_string(),
                    url: u.trim().to_string(),
                })
                .collect();
            want_save = true;
        }
        if want_save && self.persist_config() && explicit_save {
            self.set_status("设置已保存", true);
        }
        if want_rebuild {
            self.rebuild_index();
        }
        match pack_action {
            Some(PackAction::Install(id)) => match self.packs.install_async(&id) {
                Ok(()) => self.set_status(format!("开始安装组件包: {id}"), true),
                Err(e) => self.set_status(format!("安装组件包失败: {e:#}"), false),
            },
            Some(PackAction::Uninstall(id)) => match self.packs.uninstall(&id) {
                Ok(()) => self.set_status(format!("已卸载组件包: {id}"), true),
                Err(e) => self.set_status(format!("卸载组件包失败: {e:#}"), false),
            },
            Some(PackAction::Import(id, path)) => {
                match self.packs.install_from_file(&id, std::path::Path::new(&path)) {
                    Ok(_) => self.set_status(format!("已从本地导入组件包: {id}"), true),
                    Err(e) => self.set_status(format!("本地导入失败: {e:#}"), false),
                }
            }
            None => {}
        }
        if let Some((mode, minutes)) = awake_ui.action {
            self.awake.set(mode, minutes);
            self.awake_active.store(mode.is_on(), Ordering::Relaxed);
            self.config.awake_mode = mode.as_str().to_string();
            self.config.awake_enabled = mode.is_on();
            if mode.is_on() {
                self.config.awake_minutes = minutes.filter(|m| *m > 0);
            }
            self.sync_awake_tray_state();
            let _ = self.persist_config();
            if mode.is_on() {
                self.set_status(
                    format!(
                        "保持唤醒已开启：{}（{}）",
                        mode.label(),
                        awake_duration_label(minutes)
                    ),
                    true,
                );
            } else {
                self.set_status("保持唤醒已关闭", true);
            }
        }
        // 未开启时在设置页改选模式或时长同样写入配置，升级/重装后选择不丢失。
        if awake_ui.prefs_changed {
            self.config.awake_mode = self.settings.awake_mode.as_str().to_string();
            self.config.awake_minutes = self.settings.awake_minutes.filter(|m| *m > 0);
            self.sync_awake_tray_state();
            let _ = self.persist_config();
        }
        if awake_ui.options_changed {
            self.sync_awake_tray_state();
            let _ = self.persist_config();
        }
        if let Some((msg, ok)) = awake_ui.options_msg {
            self.set_status(msg, ok);
        }
        if start_check_update {
            self.start_update_check();
        }
        if start_download {
            if let UpdateUi::Available(info) = &self.settings.update {
                let info = info.clone();
                self.settings.update = UpdateUi::Downloading;
                let em = self.emitter.clone();
                std::thread::spawn(move || {
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || -> anyhow::Result<()> {
                            let staged = craftools_core::updater::download_and_stage(
                                env!("CARGO_PKG_VERSION"),
                                &info,
                            )?;
                            craftools_core::updater::apply_update_and_restart(&staged)?;
                            Ok(())
                        },
                    ));
                    let out = match res {
                        Ok(Ok(())) => Ok(()),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(_) => Err("更新线程异常终止".to_string()),
                    };
                    em.send(crate::hotkeys::AppEvent::UpdateDone(out));
                });
            }
        }
    }
}

/// 设置页内的渐隐分隔线。
fn settings_hairline(ui: &mut egui::Ui, p: &Palette) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::empty());
    let line = glass::premul(p.text_muted.r(), p.text_muted.g(), p.text_muted.b(), 60);
    let half = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * 0.5, 1.0));
    let half2 = egui::Rect::from_min_size(
        egui::pos2(rect.center().x, rect.min.y),
        egui::vec2(rect.width() * 0.5, 1.0),
    );
    glass::paint_rounded_gradient(ui.painter(), half, 0.0, glass::CLEAR, line, false);
    glass::paint_rounded_gradient(ui.painter(), half2, 0.0, line, glass::CLEAR, false);
}

/// 左侧导航项：选中态过渡到强调柔光玻璃胶囊，带左侧强调指示条与悬停提亮。
fn settings_nav_item(
    ui: &mut egui::Ui,
    icons: &mut icons::IconCache,
    icon: Icon,
    label: &str,
    active: bool,
    p: &Palette,
    width: f32,
) -> bool {
    let ctx = ui.ctx().clone();
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 36.0), egui::Sense::click());
    let sel_t = ctx.animate_bool_with_time(resp.id.with("sel"), active, tokens::MOTION_BASE);
    let hov_t = ctx.animate_bool_with_time(resp.id.with("hover"), resp.hovered(), tokens::MOTION_FAST);
    let press_t = ctx.animate_bool_with_time(
        resp.id.with("press"),
        resp.is_pointer_button_down_on(),
        tokens::MOTION_FAST * 0.5,
    );
    let spec = p
        .glass
        .control
        .hovered(hov_t * 0.85)
        .mix(&p.glass.control_active, sel_t)
        .pressed(press_t);
    glass::paint_glass(ui.painter(), rect, tokens::RADIUS_CONTROL as f32, &spec);
    if sel_t > 0.02 {
        let bar = egui::Rect::from_min_size(
            egui::pos2(rect.min.x + 4.0, rect.center().y - 8.0),
            egui::vec2(3.0, 16.0),
        );
        let c = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), (255.0 * sel_t).round() as u8);
        ui.painter().rect_filled(bar, egui::CornerRadius::same(2), c);
    }
    let tint = glass::lerp_color(p.text_muted, p.accent, sel_t);
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.min.x + 23.0, rect.center().y),
        egui::vec2(15.0, 15.0),
    );
    icons.image_tinted(&ctx, icon, 15.0, tint).paint_at(ui, icon_rect);
    let fg = glass::lerp_color(p.text_secondary, p.text, sel_t.max(hov_t * 0.5));
    ui.painter().text(
        egui::pos2(rect.min.x + 43.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// 设置内容卡片的统一内边距与材质：次级玻璃面板 + 柔和投影。
fn settings_card<R>(
    ui: &mut egui::Ui,
    p: &Palette,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    theme::glass_card(
        ui,
        p,
        Material::Panel,
        tokens::RADIUS_PANEL as f32,
        egui::Margin::symmetric(16, 14),
        add_contents,
    )
}

fn card_header(ui: &mut egui::Ui, icons: &mut icons::IconCache, icon: Icon, title: &str, p: &Palette) {
    theme::section_header(ui, icons, icon, title, "", p);
    ui.add_space(4.0);
}

/// 索引状态卡片中的指标瓦片：嵌入玻璃底板 + 上方说明标签 + 下方加粗数值。
fn index_metric_tile(ui: &mut egui::Ui, width: f32, label: &str, value: &str, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 58.0), egui::Sense::hover());
    let mut spec = p.glass.recessed.clone();
    spec.shadow = egui::epaint::Shadow::NONE;
    glass::paint_glass(ui.painter(), rect, 10.0, &spec);
    ui.painter().text(
        egui::pos2(rect.min.x + 12.0, rect.min.y + 18.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(10.5),
        p.text_muted,
    );
    ui.painter().text(
        egui::pos2(rect.min.x + 12.0, rect.min.y + 38.0),
        egui::Align2::LEFT_CENTER,
        value,
        egui::FontId::proportional(15.5),
        p.text,
    );
}

fn ui_appearance_settings(app: &mut CraftoolsApp, ui: &mut egui::Ui, p: &Palette) {
    let ctx = ui.ctx().clone();
    let mut chosen: Option<ThemePreference> = None;
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Sun, "主题外观", p);
        ui.label(
            egui::RichText::new(
                "「跟随系统」会读取 Windows 设置 › 个性化 › 颜色 中的应用模式，并在系统切换浅色/深色时实时更新主窗口、设置页以及识别结果等原生窗口；顶栏月亮/太阳按钮会切换为固定的浅色或深色主题。",
            )
            .size(11.5)
            .color(p.text_muted),
        );
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            for pref in [
                ThemePreference::System,
                ThemePreference::Dark,
                ThemePreference::Light,
            ] {
                let selected = app.theme_pref == pref;
                if theme::glass_pill(
                    ui,
                    Some(&mut app.icons),
                    Some(pref.icon()),
                    pref.label(),
                    selected,
                    p,
                    32.0,
                )
                .clicked()
                    && !selected
                {
                    chosen = Some(pref);
                }
            }
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!(
                "当前系统应用主题：{} · 当前生效主题：{}",
                if app.system_light { "浅色" } else { "深色" },
                app.theme.label()
            ))
            .size(11.5)
            .color(p.text_secondary),
        );
    });
    if let Some(pref) = chosen {
        app.set_theme_preference(&ctx, pref, true);
    }
}

fn ui_launcher_settings(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    p: &Palette,
    save_bookmarks: &mut bool,
    explicit_save: &mut bool,
) {
    let mut start_with_windows = app.config.start_with_windows;
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Settings, "开机启动", p);
        theme::centered_row(ui, 28.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            theme::glass_checkbox_with_icon(
                ui,
                &mut app.icons,
                &mut start_with_windows,
                "登录 Windows 时自动启动 Craftools（启动后静默驻留托盘）",
                p,
            );
        });
        ui.label(
            egui::RichText::new(if craftools_core::autostart::packaged() {
                "Microsoft Store 版使用系统启动任务，可在「设置 > 应用 > 启动」中查看。"
            } else {
                "写入当前用户的启动项（HKCU Run 键），无需管理员权限。"
            })
            .size(11.0)
            .color(p.text_muted),
        );
    });
    if start_with_windows != app.config.start_with_windows {
        // 以系统实际状态回填开关：Windows 可能拒绝（任务管理器关闭、组策略）。
        let desired = start_with_windows;
        let actual = craftools_core::autostart::sync(desired);
        app.config.start_with_windows = actual;
        if app.persist_config() {
            if actual {
                app.set_status("已开启开机启动", true);
            } else if desired {
                app.set_status(
                    "Windows 未能启用开机启动，请检查“设置 > 应用 > 启动”或组策略限制",
                    false,
                );
            } else {
                app.set_status("已关闭开机启动", true);
            }
        }
    }
    ui.add_space(12.0);
    let mut keep_last = app.config.keep_last_results;
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Sparkles, "启动器行为", p);
        theme::centered_row(ui, 28.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            theme::glass_checkbox_with_icon(
                ui,
                &mut app.icons,
                &mut keep_last,
                "隐藏窗口时清空上一次查询与结果（重新唤起启动器始终清空输入）",
                p,
            );
        });
    });
    if keep_last != app.config.keep_last_results {
        app.config.keep_last_results = keep_last;
        if app.persist_config() {
            app.set_status(
                if keep_last {
                    "已开启：保留上一次搜索结果"
                } else {
                    "已关闭：每次隐藏窗口清空上一次搜索结果"
                },
                true,
            );
        }
    }
    ui.add_space(12.0);
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Sparkles, "搜索语法", p);
        let syntax = [
            ("ext:pdf report", "按扩展名过滤，空格为 AND"),
            ("\"exact phrase\"", "精确短语"),
            ("!cache | ext:rs", "取反与 OR 组合"),
            ("path\\to\\file", "匹配完整路径片段"),
            ("app:微信", "在开始菜单应用中搜索"),
            ("cmd:截图", "执行内置命令"),
            ("bm:文档", "打开本地书签"),
            ("content:关键词", "文本文件内容全文检索（≤ 2 MB）"),
            ("note:内容", "快捷笔记：输入内容保存为新笔记，输入关键词搜索"),
            ("1+2*3", "快捷计算表达式，Enter 复制结果"),
        ];
        egui::Grid::new("craftools_syntax_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                for (k, d) in syntax {
                    ui.label(egui::RichText::new(k).monospace().size(12.0).color(p.accent));
                    ui.label(egui::RichText::new(d).size(12.0).color(p.text_secondary));
                    ui.end_row();
                }
            });
    });
    ui.add_space(12.0);
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Bookmark, "本地书签（bm:）", p);
        ui.label(
            egui::RichText::new("书签仅保存在本机 config.json，启动器输入 bm: 即可搜索打开。")
                .size(11.5)
                .color(p.text_muted),
        );
        ui.add_space(6.0);
        let mut remove: Option<usize> = None;
        for (i, (name, url)) in app.settings.bookmarks.iter().enumerate() {
            theme::centered_row(ui, 28.0, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(egui::RichText::new(name).strong().size(12.5).color(p.text));
                ui.add(
                    egui::Label::new(egui::RichText::new(url).size(11.5).color(p.text_muted))
                        .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, &mut app.icons, Icon::Trash, 12.0, p, "删除书签")
                        .clicked()
                    {
                        remove = Some(i);
                    }
                });
            });
        }
        if let Some(i) = remove {
            if i < app.settings.bookmarks.len() {
                app.settings.bookmarks.remove(i);
                *save_bookmarks = true;
                *explicit_save = true;
            }
        }
        ui.add_space(6.0);
        theme::centered_row(ui, 34.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            theme::glass_text_edit(
                ui,
                p,
                "bookmark_name",
                &mut app.settings.new_bm_name,
                "名称",
                150.0,
                0,
            );
            theme::glass_text_edit(
                ui,
                p,
                "bookmark_url",
                &mut app.settings.new_bm_url,
                "https://...",
                280.0,
                0,
            );
            if theme::accent_button(ui, &mut app.icons, Icon::Plus, "添加", p, true).clicked() {
                let n = app.settings.new_bm_name.trim().to_string();
                let u = app.settings.new_bm_url.trim().to_string();
                if !n.is_empty() && !u.is_empty() {
                    app.settings.bookmarks.push((n, u));
                    app.settings.new_bm_name.clear();
                    app.settings.new_bm_url.clear();
                    *save_bookmarks = true;
                    *explicit_save = true;
                }
            }
        });
    });
    ui.add_space(12.0);
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Doc, "快捷笔记（note:）", p);
        ui.label(
            egui::RichText::new(
                "在启动器输入 note:内容 回车或点击「+笔记」即可新建笔记（新建默认置顶，固定为搜索框下方标签）；点击搜索框右侧图钉可显式置顶当前输入。点击笔记右侧的文字图标或搜索结果行的「编辑」按钮，会直接在搜索面板内编辑正文与详细内容（描述支持多行，参与搜索匹配；Ctrl+Enter 保存、Esc 取消）。点击固定标签可解除固定；「笔记」分类会列出全部笔记（固定优先）。笔记缓存在应用数据 notes.json。",
            )
            .size(11.5)
            .color(p.text_muted),
        );
        ui.add_space(6.0);
        if app.notes.is_empty() {
            ui.label(
                egui::RichText::new("还没有笔记，输入 note:买牛奶 试试。")
                    .size(12.0)
                    .color(p.text_secondary),
            );
        }
        let mut delete_id: Option<u64> = None;
        let mut toggle_pin_id: Option<u64> = None;
        let mut edit_note: Option<u64> = None;
        let mut save_note: Option<(u64, String, String)> = None;
        let edit_id = app.settings.note_edit_id;
        for i in 0..app.notes.len() {
            let (id, summary, detail, pinned, editing, has_desc) = {
                let n = &app.notes[i];
                (
                    n.id,
                    crate::notes::note_summary(n, 48),
                    crate::notes::note_detail(n),
                    n.pinned,
                    edit_id == Some(n.id),
                    !n.description.is_empty(),
                )
            };
            theme::centered_row(ui, 28.0, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if pinned {
                    theme::badge(ui, "置顶", p.accent, p.accent_soft);
                }
                ui.label(egui::RichText::new(summary).strong().size(12.5).color(p.text));
                ui.add(
                    egui::Label::new(egui::RichText::new(detail).size(11.5).color(p.text_muted))
                        .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, &mut app.icons, Icon::Trash, 12.0, p, "删除笔记")
                        .clicked()
                    {
                        delete_id = Some(id);
                    }
                    let tip = if pinned { "解除固定" } else { "置顶笔记" };
                    if theme::icon_button(ui, &mut app.icons, Icon::Pin, 12.0, p, tip).clicked() {
                        toggle_pin_id = Some(id);
                    }
                    let edit_tip = if has_desc { "编辑笔记" } else { "编辑笔记/添加描述" };
                    if theme::icon_button(ui, &mut app.icons, Icon::Text, 12.0, p, edit_tip)
                        .clicked()
                    {
                        edit_note = Some(id);
                    }
                });
            });
            if editing {
                let mut text_buf = std::mem::take(&mut app.settings.note_edit_text);
                let mut desc_buf = std::mem::take(&mut app.settings.note_edit_desc);
                let mut save = false;
                let mut cancel = false;
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    theme::glass_text_edit(
                        ui,
                        p,
                        &format!("note_edit_text_{id}"),
                        &mut text_buf,
                        "笔记正文（必填）",
                        (ui.available_width() - 24.0).max(160.0),
                        2,
                    );
                    ui.add_space(4.0);
                    theme::glass_text_edit(
                        ui,
                        p,
                        &format!("note_edit_desc_{id}"),
                        &mut desc_buf,
                        "详细描述（可选，支持多行）",
                        (ui.available_width() - 24.0).max(160.0),
                        3,
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let can_save = !text_buf.trim().is_empty();
                        if theme::accent_button(ui, &mut app.icons, Icon::Save, "保存笔记", p, can_save)
                            .clicked()
                        {
                            save = true;
                        }
                        if theme::text_button(ui, "取消", p, ButtonKind::Ghost).clicked() {
                            cancel = true;
                        }
                        if !can_save {
                            ui.label(
                                egui::RichText::new("正文不能为空").size(11.0).color(p.danger),
                            );
                        }
                    });
                });
                ui.add_space(6.0);
                if save {
                    save_note = Some((id, text_buf, desc_buf));
                } else if cancel {
                    app.settings.note_edit_id = None;
                    app.settings.note_edit_text.clear();
                    app.settings.note_edit_desc.clear();
                } else {
                    app.settings.note_edit_text = text_buf;
                    app.settings.note_edit_desc = desc_buf;
                }
            }
        }
        if let Some(id) = edit_note {
            let current = app
                .notes
                .iter()
                .find(|n| n.id == id)
                .map(|n| (n.text.clone(), n.description.clone()))
                .unwrap_or_default();
            if edit_id == Some(id) {
                app.settings.note_edit_id = None;
                app.settings.note_edit_text.clear();
                app.settings.note_edit_desc.clear();
            } else {
                app.settings.note_edit_id = Some(id);
                app.settings.note_edit_text = current.0;
                app.settings.note_edit_desc = current.1;
            }
        }
        if let Some((id, text, desc)) = save_note {
            if app.update_note(id, &text, &desc) {
                app.settings.note_edit_id = None;
                app.settings.note_edit_text.clear();
                app.settings.note_edit_desc.clear();
            }
        }
        if let Some(id) = delete_id {
            if app.settings.note_edit_id == Some(id) {
                app.settings.note_edit_id = None;
                app.settings.note_edit_text.clear();
                app.settings.note_edit_desc.clear();
            }
            app.delete_quick_note(id);
        }
        if let Some(id) = toggle_pin_id {
            app.toggle_note_pin(id);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn ui_index_settings(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    p: &Palette,
    rules: &[craftools_index::ExclusionRule],
    stats: &craftools_index::IndexStats,
    rule_toggle: &mut Option<(String, bool)>,
    save_custom: &mut bool,
    want_rebuild: &mut bool,
    explicit_save: &mut bool,
) {
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        let ctx = ui.ctx().clone();
        theme::centered_row(ui, 34.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (chip, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::empty());
            glass::paint_glass(ui.painter(), chip, 8.0, &p.glass.control_active);
            let icon_rect = egui::Rect::from_center_size(chip.center(), egui::vec2(15.0, 15.0));
            app.icons
                .image_tinted(&ctx, Icon::Database, 15.0, p.accent)
                .paint_at(ui, icon_rect);
            ui.label(egui::RichText::new("索引状态").strong().size(14.5).color(p.text));
            let (status_text, status_fg, status_bg) = if app.engine_error.is_some() {
                ("索引异常", p.danger, p.danger_soft)
            } else if stats.scanning {
                ("扫描中", p.warning, p.warning_soft)
            } else {
                ("索引就绪", p.success, p.success_soft)
            };
            theme::badge_small(ui, status_text, status_fg, status_bg);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::accent_button(ui, &mut app.icons, Icon::Refresh, "重建索引", p, true)
                    .clicked()
                {
                    *want_rebuild = true;
                }
            });
        });

        ui.add_space(12.0);
        let gap = 8.0;
        let tile_w = ((ui.available_width() - gap * 3.0) / 4.0).floor().max(72.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            index_metric_tile(ui, tile_w, "索引条目", &util::format_count(stats.entries), p);
            index_metric_tile(ui, tile_w, "文件", &util::format_count(stats.files), p);
            index_metric_tile(ui, tile_w, "目录", &util::format_count(stats.dirs), p);
            index_metric_tile(
                ui,
                tile_w,
                "缓存体积",
                &util::format_mb(stats.cache_bytes),
                p,
            );
        });

        if stats.scanning {
            let ratio = if stats.progress_total > 0 {
                stats.progress_scanned as f32 / stats.progress_total as f32
            } else {
                0.0
            };
            ui.add_space(10.0);
            ui.label(
                egui::RichText::new(format!(
                    "正在扫描 {}/{}",
                    util::format_count(stats.progress_scanned),
                    util::format_count(stats.progress_total)
                ))
                .size(11.0)
                .color(p.warning),
            );
            ui.add_space(4.0);
            theme::progress_bar(ui, ratio, ui.available_width(), true, p);
        } else if let Some(err) = &app.engine_error {
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                theme::badge_small(ui, "引擎不可用", p.danger, p.danger_soft);
                ui.label(
                    egui::RichText::new(err.as_str())
                        .size(11.0)
                        .color(p.danger),
                );
            });
        }

        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if stats.excluded_entries > 0 {
                theme::badge_small(
                    ui,
                    &format!("本次跳过 {} 条排除项", util::format_count(stats.excluded_entries)),
                    p.warning,
                    p.warning_soft,
                );
            }
            ui.label(
                egui::RichText::new("修改下方跳过搜索黑名单（排除规则）后，点击「重建索引」生效。")
                    .size(10.5)
                    .color(p.text_muted),
            );
        });
    });

    ui.add_space(12.0);
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(
            ui,
            &mut app.icons,
            Icon::Filter,
            &format!("排除规则（{} 条）", rules.len()),
            p,
        );
        egui::ScrollArea::vertical()
            .id_salt("craftools_rules_scroll")
            // 每行 26px + item_spacing 6px = 32px；160px 正好完整显示 5 行，避免底部露出半截文字。
            .max_height(160.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for rule in rules {
                    let mut enabled = app
                        .config
                        .exclusion_overrides
                        .get(&rule.id)
                        .copied()
                        .unwrap_or(rule.enabled);
                    theme::centered_row(ui, 26.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if theme::glass_checkbox_with_icon(
                            ui,
                            &mut app.icons,
                            &mut enabled,
                            rule.pattern.as_str(),
                            p,
                        )
                        .changed()
                        {
                            *rule_toggle = Some((rule.id.clone(), enabled));
                        }
                        ui.label(
                            egui::RichText::new(if rule.kind == craftools_index::RuleKind::PathPrefix {
                                "路径前缀"
                            } else {
                                "目录名"
                            })
                            .size(10.5)
                            .color(p.text_muted),
                        );
                    });
                }
            });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new("自定义排除（每行一条：目录名或路径前缀）")
                .size(12.0)
                .color(p.text_secondary),
        );
        let ex_resp = theme::glass_text_edit(
            ui,
            p,
            "extra_exclusions",
            &mut app.settings.extra_exclusions,
            "",
            f32::INFINITY,
            3,
        );
        if ex_resp.lost_focus() {
            *save_custom = true;
        }
        ui.label(
            egui::RichText::new("白名单（每行一条路径前缀，优先级高于排除规则）")
                .size(12.0)
                .color(p.text_secondary),
        );
        let wl_resp = theme::glass_text_edit(
            ui,
            p,
            "whitelist",
            &mut app.settings.whitelist,
            "",
            f32::INFINITY,
            3,
        );
        if wl_resp.lost_focus() {
            *save_custom = true;
        }
        if theme::accent_button(ui, &mut app.icons, Icon::Save, "保存规则", p, false).clicked() {
            *save_custom = true;
            *explicit_save = true;
        }
    });
}

/// 路径输入框右侧的目录选择按钮；与输入框等高，保持同一行对齐。
fn directory_picker_button(
    ui: &mut egui::Ui,
    icons: &mut icons::IconCache,
    p: &Palette,
    id_salt: &str,
    hover: &str,
) -> egui::Response {
    ui.push_id(id_salt, |ui| {
        theme::icon_button_sized(ui, icons, Icon::Folder, 15.0, 30.0, p, hover)
    })
    .inner
}

fn picker_start<'a>(configured: &'a str, default: &'a std::path::Path) -> &'a std::path::Path {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        default
    } else {
        std::path::Path::new(trimmed)
    }
}

/// 打开系统文件夹选择对话框（IFileOpenDialog + FOS_PICKFOLDERS）。
/// 仅做目录选择，不创建目录；返回 None 表示用户取消或对话框不可用。
fn pick_folder(start: &std::path::Path) -> Option<std::path::PathBuf> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    unsafe {
        // 主线程可能已由窗口框架初始化过 COM；只有本次初始化成功时才配对反初始化。
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let picked = (|| -> Option<std::path::PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let options = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let title = windows::core::HSTRING::from("选择保存目录");
            let _ = dialog.SetTitle(&title);
            let start_wide: Vec<u16> = start.to_string_lossy().encode_utf16().chain(Some(0)).collect();
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(start_wide.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
            dialog.Show(GetForegroundWindow()).ok()?;
            let item = dialog.GetResult().ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = windows::core::PWSTR(name.0).to_string().ok();
            CoTaskMemFree(Some(name.0 as *const _));
            path.map(std::path::PathBuf::from)
        })();
        if initialized {
            CoUninitialize();
        }
        picked
    }
}

#[allow(clippy::too_many_arguments)]
fn ui_capture_settings(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    p: &Palette,
    default_screenshot: &std::path::Path,
    default_recording: &std::path::Path,
    save_dirs: &mut bool,
    explicit_save: &mut bool,
) {
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Camera, "截图与录屏", p);
        ui.label(egui::RichText::new("截图保存目录").size(12.0).color(p.text_secondary));
        let shot_default = default_screenshot.display().to_string();
        let edit_w = (ui.available_width() - 40.0).clamp(180.0, 420.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let shot_resp = theme::glass_text_edit(
                ui,
                p,
                "screenshot_dir",
                &mut app.settings.screenshot_dir,
                &shot_default,
                edit_w,
                0,
            );
            if shot_resp.lost_focus() {
                *save_dirs = true;
            }
            if directory_picker_button(ui, &mut app.icons, p, "shot_dir_pick", "选择截图保存目录").clicked() {
                let start = picker_start(&app.settings.screenshot_dir, default_screenshot);
                if let Some(dir) = pick_folder(start) {
                    app.settings.screenshot_dir = dir.display().to_string();
                    *save_dirs = true;
                }
            }
        });
        ui.label(
            egui::RichText::new(format!("默认：{}", default_screenshot.display()))
                .size(11.0)
                .color(p.text_muted),
        );
        ui.add_space(4.0);
        ui.label(egui::RichText::new("录屏保存目录").size(12.0).color(p.text_secondary));
        let rec_default = default_recording.display().to_string();
        let edit_w = (ui.available_width() - 40.0).clamp(180.0, 420.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let rec_resp = theme::glass_text_edit(
                ui,
                p,
                "recording_dir",
                &mut app.settings.recording_dir,
                &rec_default,
                edit_w,
                0,
            );
            if rec_resp.lost_focus() {
                *save_dirs = true;
            }
            if directory_picker_button(ui, &mut app.icons, p, "rec_dir_pick", "选择录屏保存目录").clicked() {
                let start = picker_start(&app.settings.recording_dir, default_recording);
                if let Some(dir) = pick_folder(start) {
                    app.settings.recording_dir = dir.display().to_string();
                    *save_dirs = true;
                }
            }
        });
        ui.label(
            egui::RichText::new(format!("默认：{}", default_recording.display()))
                .size(11.0)
                .color(p.text_muted),
        );
        ui.add_space(8.0);
        theme::centered_row(ui, 28.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(egui::RichText::new("录屏帧率").size(12.0).color(p.text_secondary));
            if theme::glass_slider(ui, &mut app.settings.fps, 15..=60, 240.0, " fps", p).changed() {
                *save_dirs = true;
            }
        });
        if theme::accent_button(ui, &mut app.icons, Icon::Save, "保存目录与帧率", p, true).clicked() {
            *save_dirs = true;
            *explicit_save = true;
        }
        if app.record_manager.is_some() {
            ui.add_space(6.0);
            if theme::accent_button(ui, &mut app.icons, Icon::Video, "最近一次录屏编辑", p, false)
                .clicked()
            {
                app.settings_tab = SettingsTab::VideoEditor;
            }
        }
    });
}

/// 解析「天 / 小时 / 分」输入框为总分钟数；空输入按 0 处理，拒绝负数、非数字、全 0 与过长时长。
fn parse_awake_duration_input(days: &str, hours: &str, mins: &str) -> Result<u32, &'static str> {
    fn part(s: &str) -> Result<u32, &'static str> {
        let t = s.trim();
        if t.is_empty() {
            return Ok(0);
        }
        if !t.chars().all(|c| c.is_ascii_digit()) {
            return Err("请输入非负整数天数/小时/分钟");
        }
        t.parse::<u32>().map_err(|_| "时长数值过大")
    }
    let d = part(days)?;
    let h = part(hours)?;
    let m = part(mins)?;
    let total = d
        .checked_mul(1440)
        .and_then(|v| h.checked_mul(60).and_then(|hv| v.checked_add(hv)))
        .and_then(|v| v.checked_add(m))
        .ok_or("时长数值过大")?;
    if total == 0 {
        return Err("时长需大于 0");
    }
    // 上限 10 年，避免极端输入导致难以理解的超长计时。
    if total > 10 * 366 * 24 * 60 {
        return Err("时长不能超过 10 年");
    }
    Ok(total)
}

/// 保持唤醒设置卡片的交互结果：聚合为一个出参，避免函数参数过多。
#[derive(Default)]
struct AwakeUiOut {
    action: Option<(AwakeMode, Option<u32>)>,
    prefs_changed: bool,
    options_changed: bool,
    options_msg: Option<(String, bool)>,
}

fn ui_awake_settings(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    p: &Palette,
    awake_status: craftools_core::AwakeStatus,
    out: &mut AwakeUiOut,
) {
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Coffee, "保持唤醒（PowerToys Awake 风格）", p);
        ui.label(
            egui::RichText::new(
                "通过 Windows SetThreadExecutionState 临时阻止睡眠/熄屏，不修改系统电源计划；退出 Craftools 后自动恢复。定时模式从停止鼠标/键盘操作后开始计时，任何输入都会重置计时，空闲满设定时长后自动关闭。",
            )
            .size(11.5)
            .color(p.text_muted),
        );
        ui.add_space(8.0);
        ui.label(egui::RichText::new("模式").size(12.0).color(p.text_secondary));
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                (AwakeMode::System, "仅保持系统唤醒（屏幕可关闭）"),
                (AwakeMode::SystemAndDisplay, "保持系统与屏幕唤醒"),
            ] {
                let selected = app.settings.awake_mode == mode;
                if theme::glass_pill(ui, None, None, label, selected, p, 32.0).clicked() && !selected
                {
                    app.settings.awake_mode = mode;
                    out.prefs_changed = true;
                    if awake_status.is_on() {
                        out.action = Some((mode, app.settings.awake_minutes));
                    }
                }
            }
        });
        ui.add_space(4.0);
        theme::centered_row(ui, 32.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(egui::RichText::new("持续时间").size(12.0).color(p.text_secondary));
            let mut duration_opts: Vec<Option<u32>> = vec![None];
            for opt in &app.config.awake_options {
                if opt.enabled
                    && opt.minutes > 0
                    && !duration_opts.contains(&Some(opt.minutes))
                {
                    duration_opts.push(Some(opt.minutes));
                }
            }
            if let Some(cur) = app.settings.awake_minutes.filter(|m| *m > 0) {
                if !duration_opts.contains(&Some(cur)) {
                    duration_opts.push(Some(cur));
                }
            }
            egui::ComboBox::from_id_salt("craftools_awake_duration")
                .selected_text(awake_duration_label(app.settings.awake_minutes))
                .show_ui(ui, |ui| {
                    for opt in duration_opts {
                        if ui
                            .selectable_value(
                                &mut app.settings.awake_minutes,
                                opt,
                                awake_duration_label(opt),
                            )
                            .changed()
                        {
                            out.prefs_changed = true;
                            if awake_status.is_on() {
                                out.action =
                                    Some((app.settings.awake_mode, app.settings.awake_minutes));
                            }
                        }
                    }
                });
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new("托盘右键「保持唤醒」二级菜单选项")
                .size(12.0)
                .color(p.text_secondary),
        );
        ui.label(
            egui::RichText::new(
                "可勾选启用或点击垃圾桶删除定时选项；「关闭」与「永久」固定保留。",
            )
            .size(11.0)
            .color(p.text_muted),
        );
        ui.add_space(2.0);
        let mut toggled: Option<(usize, bool)> = None;
        let mut remove_idx: Option<usize> = None;
        for idx in 0..app.config.awake_options.len() {
            let minutes = app.config.awake_options[idx].minutes;
            let mut enabled = app.config.awake_options[idx].enabled;
            let label = crate::hotkeys::awake_option_label(Some(minutes));
            theme::centered_row(ui, 26.0, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let resp = theme::glass_checkbox_with_icon(
                    ui,
                    &mut app.icons,
                    &mut enabled,
                    &label,
                    p,
                );
                if resp.changed() {
                    toggled = Some((idx, enabled));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, &mut app.icons, Icon::Trash, 11.0, p, "删除该选项")
                        .clicked()
                    {
                        remove_idx = Some(idx);
                    }
                });
            });
        }
        if let Some((idx, enabled)) = toggled {
            if let Some(opt) = app.config.awake_options.get_mut(idx) {
                opt.enabled = enabled;
                out.options_changed = true;
                out.options_msg = Some((
                    format!(
                        "已{}托盘唤醒选项：{}",
                        if enabled { "启用" } else { "停用" },
                        crate::hotkeys::awake_option_label(Some(opt.minutes))
                    ),
                    true,
                ));
            }
        }
        if let Some(idx) = remove_idx {
            if idx < app.config.awake_options.len() {
                let removed = app.config.awake_options.remove(idx);
                out.options_changed = true;
                out.options_msg = Some((
                    format!(
                        "已删除托盘唤醒选项：{}",
                        crate::hotkeys::awake_option_label(Some(removed.minutes))
                    ),
                    true,
                ));
            }
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            theme::glass_text_edit(
                ui,
                p,
                "craftools_awake_new_days",
                &mut app.settings.awake_new_days,
                "0",
                42.0,
                1,
            );
            ui.label(egui::RichText::new("天").size(11.5).color(p.text_secondary));
            theme::glass_text_edit(
                ui,
                p,
                "craftools_awake_new_hours",
                &mut app.settings.awake_new_hours,
                "0",
                42.0,
                1,
            );
            ui.label(egui::RichText::new("小时").size(11.5).color(p.text_secondary));
            theme::glass_text_edit(
                ui,
                p,
                "craftools_awake_new_mins",
                &mut app.settings.awake_new_mins,
                "0",
                42.0,
                1,
            );
            ui.label(egui::RichText::new("分").size(11.5).color(p.text_secondary));
            if theme::accent_button(ui, &mut app.icons, Icon::Plus, "添加", p, false).clicked() {
                match parse_awake_duration_input(
                    &app.settings.awake_new_days,
                    &app.settings.awake_new_hours,
                    &app.settings.awake_new_mins,
                ) {
                    Ok(minutes) => {
                        if let Some(existing) = app
                            .config
                            .awake_options
                            .iter_mut()
                            .find(|o| o.minutes == minutes)
                        {
                            existing.enabled = true;
                            out.options_msg = Some((
                                format!(
                                    "选项已存在，已启用：{}",
                                    crate::hotkeys::awake_option_label(Some(minutes))
                                ),
                                true,
                            ));
                        } else {
                            app.config.awake_options.push(craftools_core::config::AwakeOption {
                                minutes,
                                enabled: true,
                            });
                            app.config.awake_options.sort_by_key(|o| o.minutes);
                            out.options_msg = Some((
                                format!(
                                    "已新增托盘唤醒选项：{}",
                                    crate::hotkeys::awake_option_label(Some(minutes))
                                ),
                                true,
                            ));
                        }
                        app.settings.awake_new_days.clear();
                        app.settings.awake_new_hours.clear();
                        app.settings.awake_new_mins.clear();
                        out.options_changed = true;
                    }
                    Err(e) => {
                        out.options_msg = Some((e.to_string(), false));
                    }
                }
            }
        });
        ui.add_space(8.0);
        theme::centered_row(ui, 34.0, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if awake_status.is_on() {
                theme::badge(ui, "运行中", p.success, p.success_soft);
                ui.label(
                    egui::RichText::new(awake_status.mode.label())
                        .size(12.0)
                        .color(p.text),
                );
                let dur = match app.config.awake_minutes {
                    Some(m) if m > 0 => format!("空闲 {m} 分钟后自动关闭"),
                    _ => "无限期".to_string(),
                };
                ui.label(
                    egui::RichText::new(dur)
                        .size(12.0)
                        .color(p.text_secondary),
                );
                if theme::accent_button(ui, &mut app.icons, Icon::Close, "关闭", p, false).clicked() {
                    out.action = Some((AwakeMode::Off, None));
                }
            } else {
                theme::badge(ui, "未启用", p.text_muted, p.surface_alt);
                if theme::accent_button(ui, &mut app.icons, Icon::Coffee, "开始保持唤醒", p, true)
                    .clicked()
                {
                    out.action = Some((app.settings.awake_mode, app.settings.awake_minutes));
                }
            }
        });
        if !awake_status.supported {
            ui.colored_label(p.danger, "系统调用 SetThreadExecutionState 失败，保持唤醒未生效");
        }
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("也可通过托盘菜单或启动器 cmd:保持唤醒 快速开关。")
                .size(11.0)
                .color(p.text_muted),
        );
    });
}

fn ui_pack_settings(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    p: &Palette,
    pack_entries: &[craftools_packs::PackManifestEntry],
    pack_action: &mut Option<PackAction>,
) {
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Package, "可选组件包", p);
        ui.label(
            egui::RichText::new(
                "安装 PP-OCRv6 模型与 ONNX Runtime 后，截图文字识别自动优先使用 PP-OCRv6，未安装或加载失败时回退系统 OCR。组件包按需安装到 %LOCALAPPDATA%\\Craftools\\packs，主源为魔搭社区仓库 KrisShin/Craftools-Packs，也可用本地 zip 导入。",
            )
            .size(11.5)
            .color(p.text_muted),
        );
        ui.add_space(8.0);
        for entry in pack_entries {
            let status = app.packs.status(&entry.id);
            theme::glass_card(
                ui,
                p,
                Material::Recessed,
                tokens::RADIUS_CARD as f32,
                egui::Margin::symmetric(12, 10),
                |ui| {
                    ui.set_width(ui.available_width());
                    theme::centered_row(ui, 24.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(egui::RichText::new(&entry.name).strong().size(13.0).color(p.text));
                        theme::badge(ui, &format!("v{}", entry.version), p.text_muted, p.surface);
                        theme::badge(ui, &entry.kind, p.accent, p.accent_soft);
                        ui.label(
                            egui::RichText::new(util::format_size(entry.size_bytes))
                                .size(11.0)
                                .color(p.text_muted),
                        );
                    });
                    ui.label(
                        egui::RichText::new(entry.description.as_str())
                            .size(11.5)
                            .color(p.text_secondary),
                    );
                    theme::centered_row(ui, 34.0, |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        match status {
                        InstallStatus::NotInstalled => {
                            if theme::accent_button(ui, &mut app.icons, Icon::Download, "安装", p, false)
                                .clicked()
                            {
                                *pack_action = Some(PackAction::Install(entry.id.clone()));
                            }
                            ui.label(egui::RichText::new("未安装").size(11.0).color(p.text_muted));
                        }
                        InstallStatus::Downloading { progress } => {
                            theme::progress_bar(ui, progress.clamp(0.0, 1.0), 200.0, true, p);
                        }
                        InstallStatus::Installed {
                            version,
                            size_bytes,
                            ..
                        } => {
                            theme::badge(
                                ui,
                                &format!("已安装 v{version} · {}", util::format_size(size_bytes)),
                                p.success,
                                p.success_soft,
                            );
                            if theme::accent_button(ui, &mut app.icons, Icon::Trash, "卸载", p, false)
                                .clicked()
                            {
                                *pack_action = Some(PackAction::Uninstall(entry.id.clone()));
                            }
                        }
                        InstallStatus::Failed { error } => {
                            ui.colored_label(p.danger, format!("失败: {error}"));
                            if theme::accent_button(ui, &mut app.icons, Icon::Refresh, "重试", p, false)
                                .clicked()
                            {
                                *pack_action = Some(PackAction::Install(entry.id.clone()));
                            }
                        }
                        }
                    });
                });
            ui.add_space(8.0);
        }

        if !pack_entries.is_empty() {
            settings_hairline(ui, p);
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("本地 zip 离线导入").strong().size(12.5).color(p.text),
            );
            if app.settings.import_pack_id.is_empty() {
                app.settings.import_pack_id = pack_entries[0].id.clone();
            }
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("craftools_pack_import")
                    .selected_text(app.settings.import_pack_id.as_str())
                    .show_ui(ui, |ui| {
                        for e in pack_entries {
                            ui.selectable_value(
                                &mut app.settings.import_pack_id,
                                e.id.clone(),
                                e.name.as_str(),
                            );
                        }
                    });
                theme::glass_text_edit(
                    ui,
                    p,
                    "pack_import_path",
                    &mut app.settings.import_pack_path,
                    "本地 .zip 完整路径",
                    300.0,
                    0,
                );
                if theme::accent_button(ui, &mut app.icons, Icon::Download, "导入", p, true)
                    .clicked()
                {
                    let path = app.settings.import_pack_path.trim().to_string();
                    if !path.is_empty() {
                        *pack_action = Some(PackAction::Import(
                            app.settings.import_pack_id.clone(),
                            path,
                        ));
                    }
                }
            });
        }
    });
}

/// 把 egui 的按键事件转换为可自定义热键字符串，非法/不支持的按键返回 `None`。
pub(crate) fn hotkey_from_egui(modifiers: egui::Modifiers, key: egui::Key) -> Option<String> {
    use craftools_core::hotkeys::{format_binding, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
    let mut mods = 0u32;
    if modifiers.ctrl {
        mods |= MOD_CONTROL;
    }
    if modifiers.alt {
        mods |= MOD_ALT;
    }
    if modifiers.shift {
        mods |= MOD_SHIFT;
    }
    // 注意：egui 在 Windows/Linux 上把 `command` 设为与 `ctrl` 相同，不能据此添加 Win 修饰键，
    // 否则 Ctrl+Alt+F10 会被误记成 Ctrl+Alt+Win+F10。只有 macOS 的 Command 才映射为 MOD_WIN。
    if modifiers.mac_cmd {
        mods |= MOD_WIN;
    }
    let name = key.name();
    let vk = if let Some(n) = name.strip_prefix('F') {
        let num: u32 = n.parse().ok()?;
        if !(1..=24).contains(&num) {
            return None;
        }
        0x70 + num - 1
    } else {
        match name {
            "Space" => 0x20,
            "Enter" => 0x0D,
            "Escape" => 0x1B,
            "Tab" => 0x09,
            "Backspace" => 0x08,
            "Delete" => 0x2E,
            "Insert" => 0x2D,
            "Home" => 0x24,
            "End" => 0x23,
            "PageUp" => 0x21,
            "PageDown" => 0x22,
            "Up" => 0x26,
            "Down" => 0x28,
            "Left" => 0x25,
            "Right" => 0x27,
            _ if name.len() == 1 => {
                let b = name.as_bytes()[0];
                if b.is_ascii_alphanumeric() {
                    b.to_ascii_uppercase() as u32
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    };
    format_binding(mods, vk)
}

fn ui_shortcuts_settings(app: &mut CraftoolsApp, ui: &mut egui::Ui, p: &Palette) {
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        theme::section_header(
            ui,
            &mut app.icons,
            Icon::Sparkles,
            "托盘图标左键单击",
            "选择单击任务栏托盘图标时执行的动作，立即生效并保存",
            p,
        );
        let current_tray = app.config.tray_click_action.clone();
        let mut next_tray: Option<&'static str> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            for &(value, label) in crate::hotkeys::TRAY_CLICK_ACTIONS {
                if theme::glass_pill(
                    ui,
                    None,
                    None,
                    label,
                    current_tray == value,
                    p,
                    28.0,
                )
                .clicked()
                {
                    next_tray = Some(value);
                }
            }
        });
        if let Some(value) = next_tray {
            if value != current_tray {
                app.config.tray_click_action = value.to_string();
                if app.persist_config() {
                    let label = crate::hotkeys::TRAY_CLICK_ACTIONS
                        .iter()
                        .find(|(v, _)| *v == value)
                        .map(|(_, l)| *l)
                        .unwrap_or(value);
                    app.set_status(format!("托盘左键单击已设为：{label}"), true);
                }
            }
        }
        ui.add_space(12.0);
        theme::section_header(
            ui,
            &mut app.icons,
            Icon::Filter,
            "托盘右键菜单",
            "搜索、截图、保持唤醒、设置、退出固定显示；勾选其他功能加入右键菜单，立即生效并保存",
            p,
        );
        let mut tray_menu_changed: Option<String> = None;
        for &(value, menu_label, desc) in crate::hotkeys::TRAY_MENU_OPTIONAL_ACTIONS {
            let mut selected = app.config.tray_menu_items.iter().any(|v| v == value);
            let was = selected;
            theme::centered_row(ui, 28.0, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                theme::glass_checkbox_with_icon(ui, &mut app.icons, &mut selected, desc, p);
                ui.label(
                    egui::RichText::new(format!("菜单显示：{menu_label}"))
                        .size(11.0)
                        .color(p.text_muted),
                );
            });
            if selected != was {
                if selected {
                    if !app.config.tray_menu_items.iter().any(|v| v == value) {
                        app.config.tray_menu_items.push(value.to_string());
                    }
                } else {
                    app.config.tray_menu_items.retain(|v| v != value);
                }
                tray_menu_changed = Some(format!(
                    "托盘右键菜单已{}：{}",
                    if selected { "添加" } else { "移除" },
                    desc
                ));
            }
        }
        if let Some(msg) = tray_menu_changed {
            if app.persist_config() {
                app.sync_awake_tray_state();
                app.set_status(msg, true);
            }
        }
        ui.add_space(12.0);
        theme::section_header(
            ui,
            &mut app.icons,
            Icon::Keyboard,
            "全局快捷键（全部功能可自定义）",
            "点击「录制」按下新组合键，Esc 取消；清除后不注册",
            p,
        );

        let rows: Vec<(&'static str, &'static str, String)> =
            craftools_core::hotkeys::HOTKEY_ACTIONS
                .iter()
                .map(|&id| {
                    (
                        id,
                        crate::hotkeys::hotkey_action_label(id),
                        app.config.hotkeys.binding(id).to_string(),
                    )
                })
                .collect();
        let mut action: Option<(&'static str, String)> = None;
        egui::ScrollArea::vertical()
            .id_salt("craftools_hotkey_scroll")
            .max_height(300.0)
            .show(ui, |ui| {
                let row_h = 30.0;
                let key_w = 148.0;
                for (id, desc, binding) in rows {
                    let recording = app.hotkey_capture == Some(id);
                    let text = if recording {
                        "请按下快捷键…".to_string()
                    } else if binding.is_empty() {
                        "未设置".to_string()
                    } else {
                        binding.clone()
                    };
                    let key_spec = if recording {
                        let mut spec = p.glass.control_active.clone();
                        let accent_rim = glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 220);
                        spec.rim_a = accent_rim;
                        spec.inner_glow =
                            glass::premul(p.accent.r(), p.accent.g(), p.accent.b(), 42);
                        spec
                    } else {
                        p.glass.recessed.clone()
                    };
                    theme::centered_row(ui, row_h, |ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(key_w, row_h),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                glass::glass_show(
                                    ui,
                                    &key_spec,
                                    tokens::RADIUS_SMALL as f32,
                                    egui::Margin::symmetric(10, 5),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(&text)
                                                .monospace()
                                                .size(11.5)
                                                .color(if recording {
                                                    p.accent
                                                } else if binding.is_empty() {
                                                    p.text_muted
                                                } else {
                                                    p.text
                                                }),
                                        );
                                    },
                                );
                            },
                        );
                        let buttons_w = 156.0;
                        let desc_w = (ui.available_width() - buttons_w - 12.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(desc_w, row_h),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(desc)
                                            .size(12.0)
                                            .color(p.text_secondary),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if !recording
                                && theme::text_button(ui, "恢复默认", p, ButtonKind::Ghost).clicked()
                            {
                                let val = craftools_core::hotkeys::HotkeyConfig::default_binding(id);
                                action = Some((id, val));
                            }
                            if !recording
                                && !binding.is_empty()
                                && theme::text_button(ui, "清除", p, ButtonKind::Ghost).clicked()
                            {
                                action = Some((id, String::new()));
                            }
                            if recording {
                                if theme::text_button(ui, "取消", p, ButtonKind::Ghost).clicked() {
                                    app.hotkey_capture = None;
                                }
                            } else if theme::text_button(ui, "录制", p, ButtonKind::Secondary)
                                .clicked()
                            {
                                app.hotkey_capture = Some(id);
                            }
                        });
                    });
                }
            });
        if let Some((id, val)) = action {
            app.set_hotkey(id, val);
        }

        ui.add_space(12.0);
        ui.label(egui::RichText::new("启动器内置按键").size(13.0).color(p.accent));
        let shortcuts = [
            ("Enter", "打开选中项 / 执行内置命令"),
            ("Ctrl + Enter", "打开所在文件夹并选中"),
            ("Ctrl + Shift + C", "复制选中项完整路径"),
            ("↑ / ↓ / PgUp / PgDn", "移动选择"),
            ("Tab / Space（列表模式）", "切换预览面板"),
            ("Esc", "隐藏启动器 / 返回搜索"),
        ];
        for (k, desc) in shortcuts {
            theme::centered_row(ui, 26.0, |ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.allocate_ui_with_layout(
                    egui::vec2(190.0, 26.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        glass::glass_show(
                            ui,
                            &p.glass.recessed,
                            tokens::RADIUS_SMALL as f32,
                            egui::Margin::symmetric(8, 3),
                            |ui| {
                                ui.label(
                                    egui::RichText::new(k)
                                        .monospace()
                                        .size(11.5)
                                        .color(p.accent),
                                );
                            },
                        );
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 26.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(desc).size(12.0).color(p.text_secondary),
                            )
                            .truncate(),
                        );
                    },
                );
            });
        }
    });
}

fn ui_about_settings(
    app: &mut CraftoolsApp,
    ui: &mut egui::Ui,
    p: &Palette,
    version: &str,
    data_dir: &std::path::Path,
    start_check_update: &mut bool,
    start_download: &mut bool,
) {
    settings_card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        card_header(ui, &mut app.icons, Icon::Info, "关于", p);
        let ictx = ui.ctx().clone();
        ui.horizontal(|ui| {
            if let Some(logo) = app.icons.brand_logo(&ictx, 40.0) {
                ui.add(logo);
            }
            ui.vertical(|ui| {
                ui.label(
                    egui::RichText::new(format!("Craftools v{version}"))
                        .strong()
                        .size(15.0)
                        .color(p.text),
                );
                ui.label(
                    egui::RichText::new("TopUtils · 顶尖工具")
                        .size(12.0)
                        .color(p.accent),
                );
                ui.label(
                    egui::RichText::new("Windows 原生效率工具 · Rust + Win32 / egui · MIT 许可")
                        .size(11.5)
                        .color(p.text_secondary),
                );
            });
        });
        ui.add_space(4.0);
        if ui
            .link(egui::RichText::new("https://toputils.top").size(11.5))
            .clicked()
        {
            let _ = winutil::open_url("https://toputils.top");
        }
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!("数据目录：{}", data_dir.display()))
                .size(11.5)
                .color(p.text_muted),
        );
        ui.label(
            egui::RichText::new(format!(
                "日志文件：{}",
                craftools_core::paths::logs_dir().join("craftools.log").display()
            ))
            .size(11.5)
            .color(p.text_muted),
        );
        ui.add_space(10.0);
        if craftools_core::autostart::packaged() {
            // 商店版 exe 在受保护的 WindowsApps 下，不能自我替换，更新由商店托管。
            ui.label(
                egui::RichText::new("Microsoft Store 版：更新由 Microsoft Store 自动提供")
                    .size(11.5)
                    .color(p.text_muted),
            );
        } else {
        ui.horizontal_wrapped(|ui| match &app.settings.update {
            UpdateUi::Idle => {
                if theme::accent_button(ui, &mut app.icons, Icon::Refresh, "检查更新", p, true)
                    .clicked()
                {
                    *start_check_update = true;
                }
            }
            UpdateUi::Checking => {
                ui.spinner();
                ui.label(egui::RichText::new("正在检查更新…").color(p.text_secondary));
            }
            UpdateUi::UpToDate(v) => {
                theme::badge(ui, &format!("已是最新版本 {v}"), p.success, p.success_soft);
                if theme::accent_button(ui, &mut app.icons, Icon::Refresh, "重新检查", p, false)
                    .clicked()
                {
                    *start_check_update = true;
                }
            }
            UpdateUi::Available(info) => {
                theme::badge(
                    ui,
                    &format!("发现新版本 {}", info.latest),
                    p.accent,
                    p.accent_soft,
                );
                if theme::accent_button(ui, &mut app.icons, Icon::Download, "下载并安装", p, true)
                    .clicked()
                {
                    *start_download = true;
                }
            }
            UpdateUi::Failed(e) => {
                ui.label("检查更新失败（离线可正常使用）")
                    .on_hover_text(e.as_str());
                if theme::accent_button(ui, &mut app.icons, Icon::Refresh, "重试", p, false).clicked()
                {
                    *start_check_update = true;
                }
            }
            UpdateUi::Downloading => {
                ui.spinner();
                ui.label(egui::RichText::new("正在下载并安装更新…").color(p.text_secondary));
            }
            UpdateUi::Applied => {
                ui.label(egui::RichText::new("更新完成，正在重启…").color(p.success));
            }
            UpdateUi::ApplyFailed(e) => {
                ui.colored_label(p.danger, format!("更新失败: {e}"));
            }
        });
        }
        if let UpdateUi::Available(info) = &app.settings.update {
            if !info.notes.trim().is_empty() {
                let notes: String = info.notes.chars().take(600).collect();
                ui.add_space(8.0);
                theme::glass_card(
                    ui,
                    p,
                    Material::Recessed,
                    tokens::RADIUS_CARD as f32,
                    egui::Margin::symmetric(12, 10),
                    |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new("更新说明").strong().size(12.0).color(p.text));
                        ui.label(
                            egui::RichText::new(notes)
                                .size(11.5)
                                .color(p.text_secondary),
                        );
                    },
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_start_falls_back_to_default_only_when_configured_path_is_blank() {
        let default = std::path::Path::new("C:/default");
        assert_eq!(picker_start("", default), default);
        assert_eq!(picker_start("   ", default), default);
        assert_eq!(
            picker_start(" D:/shots ", default),
            std::path::Path::new("D:/shots")
        );
    }

    #[test]
    fn awake_option_input_parses_days_hours_and_minutes_into_total_minutes() {
        assert_eq!(parse_awake_duration_input("", "", "45"), Ok(45));
        assert_eq!(parse_awake_duration_input("1", "1", "30"), Ok(1530));
        assert_eq!(parse_awake_duration_input(" 2 ", "", ""), Ok(2880));
        assert_eq!(parse_awake_duration_input("", "", ""), Err("时长需大于 0"));
        assert_eq!(parse_awake_duration_input("0", "0", "0"), Err("时长需大于 0"));
        assert!(parse_awake_duration_input("-1", "", "").is_err());
        assert!(parse_awake_duration_input("abc", "", "").is_err());
        assert!(parse_awake_duration_input("999999999999", "", "").is_err());
    }

    #[test]
    fn ctrl_hotkey_capture_does_not_add_win_modifier() {
        // egui 在 Windows 上同时置 ctrl 与 command，录制结果必须只含 Ctrl。
        let m = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
        assert_eq!(hotkey_from_egui(m, egui::Key::F10), Some("Ctrl+F10".into()));
        let m2 = egui::Modifiers { alt: true, ctrl: true, shift: true, ..Default::default() };
        assert_eq!(hotkey_from_egui(m2, egui::Key::A), Some("Ctrl+Alt+Shift+A".into()));
        assert_eq!(hotkey_from_egui(egui::Modifiers::NONE, egui::Key::F9), Some("F9".into()));
    }
}
