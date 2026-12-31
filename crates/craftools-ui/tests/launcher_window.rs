//! 阶段 4 原生启动器窗口离屏集成测试：用 WIC 离屏目标驱动真实 `draw_launcher_window`，
//! 通过合成 `FrameInput` 覆盖搜索输入、键盘选择、命令输出、行操作、笔记编辑与主题渲染。

#![allow(clippy::chunks_exact_to_as_chunks)]

use craftools_ui::input::Modifiers;
use craftools_ui::launcher::{
    draw_launcher_window, results_scroll_id, search_id, LauncherCategory, LauncherCommand,
    LauncherGlyph, LauncherModel, LauncherRow, LauncherState, NoteEditorView, QuickRow, RowAction,
    RowKind,
};
use craftools_ui::{
    Color, FrameInput, GfxDevice, IconCache, InputEvent, Offscreen, Palette, PointerButton,
    ThemeMode, UiState,
};

const W: f32 = craftools_ui::launcher::DEFAULT_WIDTH;
const H: f32 = craftools_ui::launcher::DEFAULT_HEIGHT;

struct Harness {
    gfx: GfxDevice,
    palette: Palette,
    icons: IconCache,
    ui: UiState,
    state: LauncherState,
    model: LauncherModel,
}

impl Harness {
    fn new(model: LauncherModel) -> Self {
        Self {
            gfx: GfxDevice::new().expect("D3D11/D2D 设备应可创建"),
            palette: Palette::for_mode(ThemeMode::Dark),
            icons: IconCache::new(),
            ui: UiState::new(),
            state: LauncherState::new(),
            model,
        }
    }

    fn render(&mut self, input: &FrameInput) -> Offscreen {
        let Harness { gfx, palette, icons, ui, state, model } = self;
        gfx.render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
            draw_launcher_window(canvas, palette, icons, input, ui, state, model, true);
        })
        .expect("离屏渲染应成功")
    }

    fn idle(&mut self) {
        let _ = self.render(&FrameInput::default());
    }

    fn keys(&mut self, events: Vec<InputEvent>) {
        let _ = self.render(&FrameInput {
            events,
            pointer: None,
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn click(&mut self, x: f32, y: f32) {
        let _ = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x, y },
                InputEvent::PointerDown {
                    button: PointerButton::Left,
                    x,
                    y,
                    modifiers: Modifiers::NONE,
                },
            ],
            pointer: Some((x, y)),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::PointerUp {
                button: PointerButton::Left,
                x,
                y,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn wheel(&mut self, x: f32, y: f32, delta: f32) {
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::Wheel {
                delta,
                x,
                y,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn right_click(&mut self, x: f32, y: f32) {
        let _ = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x, y },
                InputEvent::PointerDown {
                    button: PointerButton::Right,
                    x,
                    y,
                    modifiers: Modifiers::NONE,
                },
            ],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::PointerUp {
                button: PointerButton::Right,
                x,
                y,
                modifiers: Modifiers::NONE,
            }],
            pointer: Some((x, y)),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    /// 左键按下后拖到目标点再松开（用于常用行拖拽排序）。
    fn drag(&mut self, from: (f32, f32), to: (f32, f32)) {
        let _ = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x: from.0, y: from.1 },
                InputEvent::PointerDown {
                    button: PointerButton::Left,
                    x: from.0,
                    y: from.1,
                    modifiers: Modifiers::NONE,
                },
            ],
            pointer: Some(from),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        let _ = self.render(&FrameInput {
            events: vec![InputEvent::PointerMove { x: to.0, y: to.1 }],
            pointer: Some(to),
            pointer_down: true,
            modifiers: Modifiers::NONE,
            focused: true,
        });
        let _ = self.render(&FrameInput {
            events: vec![
                InputEvent::PointerMove { x: to.0, y: to.1 },
                InputEvent::PointerUp {
                    button: PointerButton::Left,
                    x: to.0,
                    y: to.1,
                    modifiers: Modifiers::NONE,
                },
            ],
            pointer: Some(to),
            pointer_down: false,
            modifiers: Modifiers::NONE,
            focused: true,
        });
    }

    fn take_commands(&mut self) -> Vec<LauncherCommand> {
        self.state.take_commands()
    }
}

fn base_model() -> LauncherModel {
    LauncherModel {
        version: "0.9.7".to_string(),
        query: "report".to_string(),
        category: LauncherCategory::All,
        items: vec![
            LauncherRow {
                kind: RowKind::File,
                glyph: LauncherGlyph::Doc,
                name: "report.pdf".to_string(),
                detail: r"D:\Docs\2026".to_string(),
                size: "12.0 KB".to_string(),
                time: "2026-01-01 10:00".to_string(),
                previewable: true,
                pinned: false,
                shell_icon: None,
                menu_actions: vec![
                    RowAction::Open,
                    RowAction::ToggleQuickPin,
                    RowAction::Reveal,
                    RowAction::Copy,
                ],
            },
            LauncherRow {
                kind: RowKind::Note,
                glyph: LauncherGlyph::Note,
                name: "周报".to_string(),
                detail: "修复启动器迁移问题".to_string(),
                size: String::new(),
                time: "2026-01-02 09:00".to_string(),
                previewable: false,
                pinned: false,
                shell_icon: None,
                menu_actions: vec![
                    RowAction::Open,
                    RowAction::ToggleQuickPin,
                    RowAction::Copy,
                ],
            },
            LauncherRow {
                kind: RowKind::Calculator,
                glyph: LauncherGlyph::Calculator,
                name: "2+2".to_string(),
                detail: "= 4".to_string(),
                size: String::new(),
                time: String::new(),
                previewable: false,
                pinned: false,
                shell_icon: None,
                menu_actions: vec![RowAction::Open],
            },
        ],
        selected: 0,
        focus_search_nonce: 1,
        last_search_us: 12_340,
        pinned_notes: vec![craftools_ui::launcher::PinnedNoteView {
            id: 42,
            summary: "置顶笔记：会议纪要".to_string(),
        }],
        recording: false,
        awake: true,
        status_badges: vec![
            craftools_ui::launcher::StatusBadge {
                text: "820 条目".to_string(),
                tone: craftools_ui::BadgeTone::Neutral,
            },
            craftools_ui::launcher::StatusBadge {
                text: "索引就绪".to_string(),
                tone: craftools_ui::BadgeTone::Success,
            },
            craftools_ui::launcher::StatusBadge {
                text: "保持唤醒".to_string(),
                tone: craftools_ui::BadgeTone::Success,
            },
        ],
        status: Some(craftools_ui::launcher::StatusLine {
            text: "已复制路径: D:\\Docs\\2026\\report.pdf".to_string(),
            ok: true,
        }),
        ..Default::default()
    }
}

fn key_down(vk: u32, ctrl: bool, shift: bool) -> InputEvent {
    InputEvent::KeyDown {
        vk,
        modifiers: Modifiers { ctrl, shift, alt: false },
    }
}

#[test]
fn offscreen_launcher_renders_rich_pixels_for_dark_and_light() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let gfx = GfxDevice::new().unwrap();
        let palette = Palette::for_mode(mode);
        let mut icons = IconCache::new();
        let mut ui = UiState::new();
        let mut state = LauncherState::new();
        let model = base_model();
        let input = FrameInput::default();
        let off = gfx
            .render_offscreen(W, H, 1.0, Color::TRANSPARENT, |canvas| {
                draw_launcher_window(canvas, &palette, &mut icons, &input, &mut ui, &mut state, &model, true);
            })
            .unwrap();
        let rgba = off.read_rgba().unwrap();
        let mut colors = std::collections::HashSet::new();
        for px in rgba.chunks_exact(4).step_by(37) {
            colors.insert([px[0], px[1], px[2], px[3]]);
        }
        assert!(colors.len() > 200, "{mode:?} 启动器窗口颜色过少: {}", colors.len());
        assert!(rgba.chunks_exact(4).all(|p| p[3] == 255));
        assert_eq!(state.last_row_rects.len(), 3);
        assert!(state.last_list_viewport.h > 120.0);
        assert!(ui.is_focused(search_id()), "首次展示应聚焦搜索框");
        if let Ok(dir) = std::env::var("CRAFTOOLS_D2D_SNAPSHOT_DIR") {
            let path = std::path::Path::new(&dir)
                .join(format!("launcher_{}_860x580@1.0.png", mode.as_str()));
            off.save_png(&path).expect("应写出启动器窗口快照");
            assert!(path.is_file());
        }
    }
}

#[test]
fn empty_query_launcher_renders_empty_state_and_notes_category() {
    let mut model = base_model();
    model.query = String::new();
    model.items.clear();
    model.last_search_us = 0;
    model.pinned_notes.clear();
    model.status = None;
    let mut h = Harness::new(model);
    h.idle();
    assert!(h.state.last_row_rects.is_empty());

    let mut notes = base_model();
    notes.query = String::new();
    notes.category = LauncherCategory::Notes;
    notes.notes_listing = true;
    notes.items.truncate(1);
    notes.items[0].kind = RowKind::Note;
    notes.items[0].glyph = LauncherGlyph::Note;
    let mut h2 = Harness::new(notes);
    h2.idle();
    assert_eq!(h2.state.last_row_rects.len(), 1, "笔记分类空查询应展示笔记列表");
}

#[test]
fn typing_in_search_focus_emits_query_changed_and_keeps_local_text() {
    let mut model = base_model();
    model.query = String::new();
    model.items.clear();
    let mut h = Harness::new(model);
    h.idle();
    h.keys(vec![
        InputEvent::Char { ch: 'a' as u16 },
        InputEvent::Char { ch: 'b' as u16 },
    ]);
    assert_eq!(h.state.editor.text(), "ab");
    assert_eq!(h.take_commands(), vec![LauncherCommand::QueryChanged("ab".to_string())]);
    // 应用快照尚未回显（仍为空查询）时，本地输入不能被覆盖。
    h.idle();
    assert_eq!(h.state.editor.text(), "ab");
}

#[test]
fn arrow_keys_move_selection_and_emit_select_item_with_scroll_flag() {
    let mut h = Harness::new(base_model());
    h.idle();
    h.keys(vec![key_down(0x28, false, false)]); // Down
    assert_eq!(h.state.selected, 1);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);
    h.keys(vec![key_down(0x22, false, false)]); // PageDown
    assert_eq!(h.state.selected, 2);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(2)]);
    h.keys(vec![key_down(0x26, false, false)]); // Up
    assert_eq!(h.state.selected, 1);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);
}

#[test]
fn enter_activates_and_tab_emits_toggle_preview_and_escape_requests_hide() {
    let mut h = Harness::new(base_model());
    h.idle();
    h.keys(vec![key_down(0x0D, false, false)]); // Enter
    assert_eq!(h.take_commands(), vec![LauncherCommand::ActivateItem(0)]);
    h.keys(vec![key_down(0x09, false, false)]); // Tab
    assert_eq!(h.take_commands(), vec![LauncherCommand::TogglePreview]);
    h.keys(vec![key_down(0x1B, false, false)]); // Esc
    assert_eq!(h.take_commands(), vec![LauncherCommand::RequestHide]);
    h.idle();
    h.keys(vec![key_down(0x0D, true, false)]); // Ctrl+Enter
    assert_eq!(h.take_commands(), vec![LauncherCommand::RevealItem(0)]);
}

#[test]
fn clicking_file_row_action_copy_emits_row_action_and_selects_row() {
    let mut h = Harness::new(base_model());
    h.idle();
    let row = h.state.last_row_rects[0];
    // 文件行三个操作按钮：打开、定位、复制，固定在行尾 8px 内边距处。
    let actions_left = row.right() - 8.0 - 3.0 * 26.0;
    let copy_cx = actions_left + 2.0 * 26.0 + 13.0;
    let cy = row.y + row.h * 0.5;
    h.click(copy_cx, cy);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::RowAction {
            index: 0,
            action: RowAction::Copy,
        }]
    );
}

#[test]
fn clicking_result_row_selects_and_double_click_activates() {
    let mut h = Harness::new(base_model());
    h.idle();
    let row = h.state.last_row_rects[1];
    let x = row.x + 80.0;
    let y = row.y + row.h * 0.5;
    h.click(x, y);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);
    assert!(h.state.list_mode);
    // 同一行 400ms 内第二次点击视为双击：激活该行。
    h.click(x, y);
    let cmds = h.take_commands();
    assert!(cmds.contains(&LauncherCommand::ActivateItem(1)), "cmds={cmds:?}");
}

#[test]
fn clicking_pinned_note_pill_requests_unpin() {
    let mut h = Harness::new(base_model());
    h.idle();
    // 置顶笔记条位于分类胶囊行下方；取第一个胶囊内的位置（按当前顶栏/搜索框/面板间距）。
    h.click(48.0, 174.0);
    assert_eq!(h.take_commands(), vec![LauncherCommand::UnpinNote(42)]);
}

#[test]
fn note_editor_emits_text_changes_and_ctrl_enter_or_escape_controls_panel() {
    let mut model = base_model();
    model.note_editor = Some(NoteEditorView {
        id: 7,
        text: "old".to_string(),
        description: "desc".to_string(),
        pinned: false,
    });
    let mut h = Harness::new(model);
    h.idle();
    assert_eq!(h.state.note_text_editor.text(), "old");
    assert_eq!(h.state.note_desc_editor.text(), "desc");
    // 首次进入编辑器时全选正文，输入直接替换。
    h.keys(vec![InputEvent::Char { ch: 'n' as u16 }]);
    assert_eq!(h.state.note_text_editor.text(), "n");
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::NoteEditorText("n".to_string())]
    );
    h.keys(vec![key_down(0x0D, true, false)]); // Ctrl+Enter
    assert_eq!(h.take_commands(), vec![LauncherCommand::NoteEditorSave]);
    h.keys(vec![key_down(0x1B, false, false)]); // Esc
    assert_eq!(h.take_commands(), vec![LauncherCommand::NoteEditorCancel]);
}

#[test]
fn long_result_list_scrolls_with_wheel_and_keeps_row_hit_test_aligned() {
    let mut model = base_model();
    model.query = "many".to_string();
    model.items = (0..60)
        .map(|i| LauncherRow {
            kind: RowKind::File,
            glyph: LauncherGlyph::Doc,
            name: format!("file_{i}.txt"),
            detail: r"D:\Many".to_string(),
            size: "1.0 KB".to_string(),
            time: "2026-01-01 00:00".to_string(),
            previewable: true,
            pinned: false,
            shell_icon: None,
            menu_actions: vec![RowAction::Open],
        })
        .collect();
    model.pinned_notes.clear();
    model.status = None;
    let mut h = Harness::new(model);
    h.idle();
    let vp = h.state.last_list_viewport;
    h.wheel(vp.x + vp.w * 0.5, vp.y + vp.h * 0.5, -480.0);
    h.idle();
    let offset = h.ui.scroll_offset(results_scroll_id());
    assert!(offset > 100.0, "滚轮应滚动结果列表，offset={offset}");
    // 滚动后点击视口内第一行可见位置，应按内容坐标命中对应行而不是第 0 行。
    let visible_y = vp.y + 20.0;
    let expected = ((offset + 20.0) / (craftools_ui::launcher::ROW_H + craftools_ui::launcher::ROW_GAP))
        .floor() as usize;
    h.click(vp.x + 80.0, visible_y);
    let cmds = h.take_commands();
    assert!(
        cmds.contains(&LauncherCommand::SelectItem(expected)),
        "expected row {expected}, cmds={cmds:?}, offset={offset}"
    );
}

#[test]
fn query_change_from_model_updates_editor_when_no_local_pending_input() {
    let mut h = Harness::new(base_model());
    h.idle();
    assert_eq!(h.state.editor.text(), "report");
    h.model.query = "note:测试".to_string();
    h.idle();
    assert_eq!(h.state.editor.text(), "note:测试");
    // focus_search_nonce 再次递增：全选搜索框以便直接输入新查询。
    h.model.focus_search_nonce = 2;
    h.idle();
    h.keys(vec![InputEvent::Char { ch: 'z' as u16 }]);
    assert_eq!(h.state.editor.text(), "z");
    assert_eq!(h.take_commands(), vec![LauncherCommand::QueryChanged("z".to_string())]);
}

#[test]
fn space_in_list_mode_toggles_preview_without_inserting_space_into_search() {
    let mut h = Harness::new(base_model());
    h.idle();
    // 方向键进入列表模式后搜索框仍保持键盘焦点。
    h.keys(vec![key_down(0x28, false, false)]);
    assert!(h.state.list_mode);
    h.take_commands();
    // Windows 对空格会同时派发 WM_KEYDOWN 与 WM_CHAR(' ')：只触发预览，不插入空格。
    h.keys(vec![
        key_down(0x20, false, false),
        InputEvent::Char { ch: b' ' as u16 },
    ]);
    assert_eq!(h.state.editor.text(), "report");
    assert_eq!(h.take_commands(), vec![LauncherCommand::TogglePreview]);
}

#[test]
fn matched_apps_render_in_top_tile_row_and_files_stay_in_list_below() {
    let mut model = base_model();
    model.query = "weixin".to_string();
    model.items = vec![
        LauncherRow {
            kind: RowKind::App,
            glyph: LauncherGlyph::App,
            name: "微信".to_string(),
            detail: "应用 · 微信".to_string(),
            shell_icon: None,
            ..Default::default()
        },
        LauncherRow {
            kind: RowKind::File,
            glyph: LauncherGlyph::Folder,
            name: "Weixin".to_string(),
            detail: r"C:\Program Files\Tencent".to_string(),
            shell_icon: None,
            ..Default::default()
        },
    ];
    model.pinned_notes.clear();
    model.status = None;
    let mut h = Harness::new(model);
    h.idle();
    assert_eq!(h.state.last_app_rects.len(), 1, "应用应显示为顶部格子");
    assert_eq!(h.state.last_row_rects.len(), 1, "应用不再以列表行重复显示");
    assert_eq!(h.state.visible_items, vec![0, 1]);
    let tile = h.state.last_app_rects[0];
    let row = h.state.last_row_rects[0];
    assert!(tile.bottom() <= row.y, "应用格子区域应位于文件列表上方: {tile:?} vs {row:?}");
    assert!(h.state.last_list_viewport.y >= row.y, "列表视口应在格子区域下方");

    // 初始选中第一个应用；向下键切换到下方文件夹，向上键回到应用。
    h.keys(vec![key_down(0x28, false, false)]);
    assert_eq!(h.state.selected, 1);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);
    h.keys(vec![key_down(0x26, false, false)]);
    assert_eq!(h.state.selected, 0);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(0)]);

    // 点击应用格子只选中并发送原始条目下标（0）。
    h.click(tile.x + tile.w * 0.5, tile.y + tile.h * 0.5);
    assert_eq!(h.state.selected, 0);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(0)]);
}

#[test]
fn app_row_uses_left_right_while_down_jumps_to_first_list_row() {
    let app = |name: &str| LauncherRow {
        kind: RowKind::App,
        glyph: LauncherGlyph::App,
        name: name.to_string(),
        shell_icon: None,
        ..Default::default()
    };
    let file = |name: &str| LauncherRow {
        kind: RowKind::File,
        glyph: LauncherGlyph::Doc,
        name: name.to_string(),
        detail: r"C:\Code".to_string(),
        shell_icon: None,
        ..Default::default()
    };
    let mut model = base_model();
    model.query = "code".to_string();
    model.items = vec![
        app("微信"),
        app("WorkBu…"),
        app("ChatGPT"),
        file("code.log"),
        file("code.txt"),
    ];
    model.pinned_notes.clear();
    model.status = None;
    let mut h = Harness::new(model);
    h.idle();
    assert_eq!(h.state.visible_items, vec![0, 1, 2, 3, 4]);
    assert_eq!(h.state.visible_app_count, 3);

    // 应用行内左右切换选中，且不把搜索框光标带走。
    h.state.editor.set_selection(2, 2);
    h.keys(vec![key_down(0x27, false, false)]); // Right
    assert_eq!(h.state.selected, 1);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);
    assert_eq!(h.state.editor.caret(), 2, "应用行左右切换不应移动搜索框光标");
    h.keys(vec![key_down(0x27, false, false)]);
    assert_eq!(h.state.selected, 2);
    h.take_commands();
    h.keys(vec![key_down(0x27, false, false)]); // 已在最后一个应用
    assert_eq!(h.state.selected, 2);
    assert!(h.take_commands().is_empty());
    h.keys(vec![key_down(0x25, false, false)]); // Left
    assert_eq!(h.state.selected, 1);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);

    // 下键从当前应用直接跳到下方列表第一项（不经过同排右侧应用）。
    h.keys(vec![key_down(0x28, false, false)]);
    assert_eq!(h.state.selected, 3);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(3)]);
    // 列表内上下逐项移动，左右键不改变选中。
    h.keys(vec![key_down(0x28, false, false)]);
    assert_eq!(h.state.selected, 4);
    h.take_commands();
    h.keys(vec![key_down(0x25, false, false)]);
    assert_eq!(h.state.selected, 4);
    assert!(h.take_commands().is_empty());
    assert_eq!(h.state.editor.caret(), 1, "列表内左右键交还搜索框移动光标");
    // 列表首项按上键回到上次选中的应用。
    h.keys(vec![key_down(0x26, false, false)]);
    assert_eq!(h.state.selected, 3);
    h.take_commands();
    h.keys(vec![key_down(0x26, false, false)]);
    assert_eq!(h.state.selected, 1);
    assert_eq!(h.take_commands(), vec![LauncherCommand::SelectItem(1)]);
}

#[test]
fn empty_query_main_screen_renders_frequent_and_recent_rows_and_click_activates_by_key() {
    use craftools_ui::launcher::{LauncherQuickTile, PAD};
    let quick_row = |name: &str| LauncherRow {
        kind: RowKind::App,
        glyph: LauncherGlyph::App,
        name: name.to_string(),
        shell_icon: None,
        ..Default::default()
    };
    let mut model = base_model();
    model.query = String::new();
    model.items.clear();
    model.pinned_notes.clear();
    model.status = None;
    model.frequent_items = vec![
        LauncherQuickTile { key: "cmd:Settings".to_string(), row: quick_row("打开设置"), pinned: false },
        LauncherQuickTile { key: "app:c:/fake/code.exe".to_string(), row: quick_row("Code"), pinned: false },
    ];
    model.recent_items = vec![LauncherQuickTile {
        key: "file:c:/docs/report.pdf".to_string(),
        row: LauncherRow {
            kind: RowKind::File,
            glyph: LauncherGlyph::Doc,
            name: "report.pdf".to_string(),
            ..Default::default()
        },
        pinned: false,
    }];
    let mut h = Harness::new(model);
    h.idle();

    // 空查询无置顶笔记时 body 起点：顶栏 10+42、搜索框 48+8、面板内边距 12、分类行 32+4。
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let first_tile_cx = PAD + 14.0 + craftools_ui::launcher::QUICK_TILE_W * 0.5;
    // 第一行「常用」格子中心位于 body 起点 + 标题 16 + 格子半高 31。
    let frequent_cy = body_y + 16.0 + 31.0;
    // 第二行「最近」紧跟第一行（标题 16 + 格子 62 + 行尾 4）。
    let recent_cy = frequent_cy + 82.0;

    h.click(first_tile_cx, frequent_cy);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "cmd:Settings".to_string() }]
    );
    h.click(first_tile_cx, recent_cy);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "file:c:/docs/report.pdf".to_string() }]
    );
}

#[test]
fn quick_rows_hide_when_disabled_by_settings() {
    use craftools_ui::launcher::{LauncherQuickTile, PAD};
    let mut model = base_model();
    model.query = String::new();
    model.items.clear();
    model.pinned_notes.clear();
    model.status = None;
    // 设置关闭「常用」只下发空的 frequent_items，保留「最近」仍可点击。
    model.recent_items = vec![LauncherQuickTile {
        key: "cmd:Settings".to_string(),
        row: LauncherRow {
            kind: RowKind::App,
            glyph: LauncherGlyph::App,
            name: "打开设置".to_string(),
            shell_icon: None,
            ..Default::default()
        },
        pinned: false,
    }];
    let mut h = Harness::new(model);
    h.idle();
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let cx = PAD + 14.0 + craftools_ui::launcher::QUICK_TILE_W * 0.5;
    // 「最近」行上移到第一行位置（标题 16 + 格子半高 31），点击应命中。
    h.click(cx, body_y + 16.0 + 31.0);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "cmd:Settings".to_string() }]
    );
}

#[test]
fn app_tile_row_shows_at_most_one_row_of_ten_icons() {
    let mut model = base_model();
    model.query = "app".to_string();
    model.items = (0..14)
        .map(|i| LauncherRow {
            kind: RowKind::App,
            glyph: LauncherGlyph::App,
            name: format!("App{i}"),
            shell_icon: None,
            ..Default::default()
        })
        .collect();
    model.pinned_notes.clear();
    model.status = None;
    let mut h = Harness::new(model);
    h.idle();
    assert_eq!(h.state.last_app_rects.len(), 10, "默认宽度只排一排 10 个应用");
    assert!(h.state.last_row_rects.is_empty());
    assert_eq!(h.state.visible_items.len(), 10, "超额应用不进入列表与键盘导航");
    let first = h.state.last_app_rects[0];
    let last = h.state.last_app_rects[9];
    assert!(last.right() <= W, "第 10 个格子不应超出窗口");
    assert!(last.y == first.y, "所有应用格子必须在同一行");
}

#[test]
fn shell_icon_loading_is_deferred_to_background_and_consumed_next_frames() {
    let dir = std::env::temp_dir().join(format!(
        "craftools-async-shell-icon-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("weixin-probe.html");
    std::fs::write(&file, b"<html></html>").unwrap();

    let mut model = base_model();
    model.query = "weixin".to_string();
    model.items = vec![LauncherRow {
        kind: RowKind::File,
        glyph: LauncherGlyph::Doc,
        name: "微信".to_string(),
        detail: file.display().to_string(),
        size: "1 KB".to_string(),
        time: "2026-01-01 10:00".to_string(),
        previewable: false,
        pinned: false,
        shell_icon: Some(craftools_ui::ShellIconRef {
            path: file.display().to_string(),
            is_dir: false,
            is_app: false,
        }),
        menu_actions: vec![RowAction::Open],
    }];
    model.pinned_notes.clear();
    model.status = None;

    let mut h = Harness::new(model);
    let started = std::time::Instant::now();
    h.idle();
    assert!(
        started.elapsed() < std::time::Duration::from_millis(900),
        "首帧不应同步等待 Shell 图标提取，实际耗时 {:?}",
        started.elapsed()
    );
    assert!(
        h.icons.has_pending_shell_icons(),
        "首帧应把 Shell 图标请求投递到后台线程并先显示 SVG 回退图标"
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.icons.has_pending_shell_icons() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        h.idle();
    }
    assert!(
        !h.icons.has_pending_shell_icons(),
        "后台提取完成后应在后续帧被上传消费，而不是长期挂起"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn quick_tile_row(name: &str) -> LauncherRow {
    LauncherRow {
        kind: RowKind::App,
        glyph: LauncherGlyph::App,
        name: name.to_string(),
        shell_icon: None,
        ..Default::default()
    }
}

fn quick_row_model(tiles: Vec<craftools_ui::launcher::LauncherQuickTile>) -> LauncherModel {
    let mut model = base_model();
    model.query = String::new();
    model.items.clear();
    model.pinned_notes.clear();
    model.status = None;
    model.frequent_items = tiles;
    model
}

#[test]
fn dragging_pinned_quick_tile_emits_reorder_while_plain_click_activates() {
    use craftools_ui::launcher::{LauncherQuickTile, PAD, QUICK_TILE_W};
    let model = quick_row_model(vec![
        LauncherQuickTile { key: "cmd:Settings".into(), row: quick_tile_row("打开设置"), pinned: true },
        LauncherQuickTile { key: "cmd:Theme".into(), row: quick_tile_row("切换主题"), pinned: true },
        LauncherQuickTile { key: "cmd:Quit".into(), row: quick_tile_row("退出"), pinned: true },
    ]);
    let mut h = Harness::new(model);
    h.idle();
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let body_x = PAD + 14.0;
    let cy = body_y + 16.0 + 31.0;
    let step = QUICK_TILE_W + 8.0;
    let first_x = body_x + QUICK_TILE_W * 0.5;
    let third_x = body_x + 2.0 * step + QUICK_TILE_W * 0.5;
    h.drag((first_x, cy), (third_x, cy));
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ReorderQuick { row: QuickRow::Frequent, key: "cmd:Settings".into(), to: 2 }],
        "把第一个固定格子拖到第三格中心应请求移动到第 2 位，且不触发打开"
    );
    assert_eq!(
        h.state.quick_anims[QuickRow::Frequent.index()]
            .pending_order
            .as_ref()
            .map(|(order, _)| order.clone()),
        Some(vec![
            "cmd:Theme".to_string(),
            "cmd:Quit".to_string(),
            "cmd:Settings".to_string()
        ]),
        "松手后先保持预览顺序等待应用模型回包，换位动画期间格子已按新槽位排列"
    );
    h.click(body_x + step + QUICK_TILE_W * 0.5, cy);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "cmd:Quit".into() }],
        "未拖动的单击仍直接打开点击位置的条目（预览顺序中间槽位现在是退出）"
    );
}

#[test]
fn dragging_unpinned_frequent_and_recent_tiles_reorders_their_own_row() {
    use craftools_ui::launcher::{LauncherQuickTile, PAD, QUICK_TILE_W};
    let mut model = quick_row_model(vec![
        LauncherQuickTile { key: "cmd:A".into(), row: quick_tile_row("A"), pinned: false },
        LauncherQuickTile { key: "cmd:B".into(), row: quick_tile_row("B"), pinned: false },
        LauncherQuickTile { key: "cmd:C".into(), row: quick_tile_row("C"), pinned: true },
    ]);
    model.recent_items = vec![
        LauncherQuickTile { key: "file:1".into(), row: quick_tile_row("1"), pinned: false },
        LauncherQuickTile { key: "file:2".into(), row: quick_tile_row("2"), pinned: false },
        LauncherQuickTile { key: "file:3".into(), row: quick_tile_row("3"), pinned: false },
    ];
    let mut h = Harness::new(model);
    h.idle();
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let body_x = PAD + 14.0;
    let cy = body_y + 16.0 + 31.0;
    let step = QUICK_TILE_W + 8.0;
    let first_x = body_x + QUICK_TILE_W * 0.5;
    let third_x = body_x + 2.0 * step + QUICK_TILE_W * 0.5;
    let recent_cy = cy + 82.0;
    // 单击最近行格子仍直接打开，不因新增拖拽支持而失效。
    h.click(body_x + step + QUICK_TILE_W * 0.5, recent_cy);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "file:2".into() }],
        "最近行未拖动时单击仍激活对应条目"
    );
    h.drag((first_x, cy), (third_x, cy));
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ReorderQuick { row: QuickRow::Frequent, key: "cmd:A".into(), to: 2 }],
        "常用行未固定补齐项也可拖拽重排"
    );
    h.drag((first_x, recent_cy), (third_x, recent_cy));
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ReorderQuick { row: QuickRow::Recent, key: "file:1".into(), to: 2 }],
        "最近行同样支持拖拽重排"
    );
}

#[test]
fn pressing_pin_button_and_dragging_away_neither_reorders_nor_activates_tile() {
    use craftools_ui::launcher::{quick_pin_rect, LauncherQuickTile, PAD, QUICK_TILE_W};
    let model = quick_row_model(vec![LauncherQuickTile {
        key: "cmd:Settings".into(),
        row: quick_tile_row("打开设置"),
        pinned: true,
    }]);
    let mut h = Harness::new(model);
    h.idle();
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let body_x = PAD + 14.0;
    let tile = craftools_ui::Rect::new(body_x, body_y + 16.0, QUICK_TILE_W, 62.0);
    let pin_center = quick_pin_rect(tile).center();
    h.drag(pin_center, (body_x + QUICK_TILE_W * 0.5, body_y + 16.0 + 31.0));
    assert!(
        h.take_commands().is_empty(),
        "从图钉按钮开始拖动既不重排也不激活格子"
    );
    assert!(h.state.quick_drag.is_none(), "图钉按钮上的按下不应建立拖拽状态");
}

#[test]
fn hover_pin_button_on_quick_tile_toggles_pin_and_right_click_does_not() {
    use craftools_ui::launcher::{quick_pin_rect, LauncherQuickTile, PAD, QUICK_TILE_W};
    let mut model = quick_row_model(vec![
        LauncherQuickTile { key: "cmd:Settings".into(), row: quick_tile_row("打开设置"), pinned: true },
        LauncherQuickTile { key: "file:c:/docs/report.pdf".into(), row: quick_tile_row("report.pdf"), pinned: false },
    ]);
    model.recent_items = vec![LauncherQuickTile {
        key: "cmd:Theme".into(),
        row: quick_tile_row("切换主题"),
        pinned: false,
    }];
    let mut h = Harness::new(model);
    h.idle();
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let body_x = PAD + 14.0;
    let tile = |k: usize, row_y: f32| {
        craftools_ui::Rect::new(body_x + k as f32 * (QUICK_TILE_W + 8.0), row_y + 16.0, QUICK_TILE_W, 62.0)
    };
    let first_pin = quick_pin_rect(tile(0, body_y));
    h.click(first_pin.center().0, first_pin.center().1);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ToggleQuickPin { key: "cmd:Settings".into() }],
        "点击已固定格子右上角图钉应取消固定，且不触发打开"
    );
    let second_pin = quick_pin_rect(tile(1, body_y));
    h.click(second_pin.center().0, second_pin.center().1);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ToggleQuickPin { key: "file:c:/docs/report.pdf".into() }],
        "点击未固定格子右上角图钉应请求固定"
    );
    let recent_pin = quick_pin_rect(tile(0, body_y + 82.0));
    h.click(recent_pin.center().0, recent_pin.center().1);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ToggleQuickPin { key: "cmd:Theme".into() }],
        "最近行格子右上角图钉同样可固定"
    );
    // 右键快捷格子不切换固定、不发出命令。
    let first_center = tile(0, body_y).center();
    h.right_click(first_center.0, first_center.1);
    assert!(h.take_commands().is_empty(), "右键快捷格子不应再切换固定");
}

#[test]
fn right_click_on_result_row_opens_in_window_menu_and_item_click_emits_row_action() {
    let mut model = base_model();
    model.pinned_notes.clear();
    let mut h = Harness::new(model);
    h.idle();
    let rect = h.state.last_row_rects[1];
    let anchor = (rect.x + 40.0, rect.y + rect.h * 0.5);
    h.right_click(anchor.0, anchor.1);
    let menu = h
        .state
        .context_menu
        .clone()
        .expect("右键结果行应在窗口内打开自绘菜单");
    assert_eq!(menu.index, 1, "菜单应绑定被右键的那一行");
    assert!(h.take_commands().is_empty(), "打开菜单本身不应执行任何命令");
    // 第二条为 ToggleQuickPin，前面有 Open 分组的分隔线：项高 32、分隔 9、上边距 6。
    let item_y = anchor.1 + 6.0 + 32.0 + 9.0 + 16.0;
    h.click(anchor.0 + 60.0, item_y);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::RowAction {
            index: 1,
            action: RowAction::ToggleQuickPin,
        }],
        "点击菜单项应执行对应 RowAction 并关闭菜单"
    );
    assert!(h.state.context_menu.is_none(), "执行后菜单应关闭");
}

#[test]
fn clicking_outside_in_window_context_menu_dismisses_without_activating_underlying_row() {
    let mut model = base_model();
    model.pinned_notes.clear();
    let mut h = Harness::new(model);
    h.idle();
    let rect = h.state.last_row_rects[1];
    h.right_click(rect.x + 40.0, rect.y + rect.h * 0.5);
    assert!(h.state.context_menu.is_some());
    // 点菜单外的结果行区域：菜单关闭且底层行不被激活/选中。
    let other = h.state.last_row_rects[0];
    h.click(other.x + 60.0, other.y + other.h * 0.5);
    assert!(h.state.context_menu.is_none(), "点击菜单外应关闭菜单");
    assert!(
        h.take_commands().is_empty(),
        "点击菜单外不应穿透触发底层行操作"
    );
}

#[test]
fn context_menu_keyboard_navigation_selects_action_and_escape_only_closes_menu() {
    let mut model = base_model();
    model.pinned_notes.clear();
    let mut h = Harness::new(model);
    h.idle();
    h.keys(vec![key_down(0x5D, false, false)]);
    let menu = h
        .state
        .context_menu
        .clone()
        .expect("菜单键应为选中行打开窗口内菜单");
    assert_eq!(menu.index, 0);
    h.keys(vec![key_down(0x1B, false, false)]);
    assert!(
        h.state.context_menu.is_none(),
        "Esc 应先关闭菜单"
    );
    assert!(
        h.take_commands().is_empty(),
        "关闭菜单的 Esc 不应同时请求隐藏启动器"
    );
    h.keys(vec![key_down(0x79, false, true)]);
    assert!(
        h.state.context_menu.is_some(),
        "Shift+F10 应等同菜单键打开菜单"
    );
    // 第一次下移高亮首项，继续下移到 Copy（Open → ToggleQuickPin → Reveal → Copy）并回车执行。
    for _ in 0..4 {
        h.keys(vec![key_down(0x28, false, false)]);
    }
    assert_eq!(h.state.context_menu.as_ref().unwrap().hover, Some(3));
    h.keys(vec![key_down(0x0D, false, false)]);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::RowAction {
            index: 0,
            action: RowAction::Copy,
        }],
        "Enter 应执行当前悬停的菜单项"
    );
    assert!(h.state.context_menu.is_none(), "回车执行后菜单应关闭");
}

#[test]
fn recent_row_stays_visible_after_its_only_item_is_pinned() {
    use craftools_ui::launcher::{LauncherQuickTile, PAD, QUICK_TILE_W};
    let pinned_tile = LauncherQuickTile {
        key: "cmd:Theme".into(),
        row: quick_tile_row("切换主题"),
        pinned: true,
    };
    // 常用行是该固定项，最近行仍保留同一个最近项（pinned=true 只用于显示图钉状态）。
    let mut model = quick_row_model(vec![pinned_tile.clone()]);
    model.recent_items = vec![LauncherQuickTile { pinned: true, ..pinned_tile }];
    let mut h = Harness::new(model);
    h.idle();
    let body_y = 10.0 + 42.0 + 6.0 + 48.0 + 8.0 + 12.0 + 32.0 + 4.0;
    let cx = PAD + 14.0 + QUICK_TILE_W * 0.5;
    let frequent_cy = body_y + 16.0 + 31.0;
    h.click(cx, frequent_cy);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "cmd:Theme".into() }]
    );
    h.click(cx, frequent_cy + 82.0);
    assert_eq!(
        h.take_commands(),
        vec![LauncherCommand::ActivateQuick { key: "cmd:Theme".into() }],
        "固定后最近行仍然存在且可点击，不会消失让首页布局回退"
    );
}
