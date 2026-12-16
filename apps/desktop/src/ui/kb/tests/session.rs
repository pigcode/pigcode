use super::*;
use crate::ui::kb::{ExitIntent, state::KbTabKind};
use pigcode_protocol::kb::KbViewLayout;

type Desk = Runtime<DesktopState>;
const WAIT: Duration = Duration::from_secs(10);

fn paint(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
}

fn open(rt: &mut Desk, file: &str, pane: usize) {
    rt.update(|s, _| {
        let kb = s.kb.active_kb().unwrap().clone();
        s.kb_open_note(kb.host_id, kb.id, file.into(), pane, false, None);
    });
    assert!(poll_until(rt, WAIT, |s| s
        .kb
        .pane_active_tab(pane)
        .is_some_and(|t| t.rel_path == file)));
    paint(rt);
}

fn reopen(rt: &mut Desk) {
    rt.update(|s, tx| {
        assert!(crate::ui::handle_global_shortcut(
            s,
            &KeyEvent {
                key: Key::Command('t'),
                mods: Mods {
                    cmd: cfg!(target_os = "macos"),
                    ctrl: !cfg!(target_os = "macos"),
                    shift: true,
                    ..Default::default()
                }
            },
            tx
        ));
    });
    paint(rt);
}

fn exit(rt: &mut Desk) {
    rt.update(|s, tx| {
        s.kb_request_exit(ExitIntent::Quit, tx);
    });
    drain_exit(rt);
}

fn drain_exit(rt: &mut Desk) {
    let start = Instant::now();
    while rt.state.kb.pending_exit.is_some() {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.);
        assert!(start.elapsed() < WAIT);
    }
}

fn desktop(profile: &std::path::Path) -> Desk {
    let mut rt = live_kb_runtime_at(profile);
    rt.update(|s, _| s.open_kb_workspace());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.active_kb().is_some()));
    rt
}

#[test]
fn close_and_reopen_uses_saved_host_contents_and_the_original_pane() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("参考.md");
    std::fs::write(&target, "原先的段落").unwrap();
    let (_profile, mut rt, source) = writing::live_note(root.path(), "左侧.md", "左栏正在写作。");
    rt.update(|s, _| {
        s.kb.split_mode = KbSplitMode::Vertical;
    });
    open(&mut rt, "参考.md", 1);
    rt.update(|s, _| {
        let t = s.kb.pane_active_tab_mut(1).unwrap();
        t.editor.view_mode = ViewMode::Reading;
        let id = t.id.clone();
        s.kb_close_tab(1, &id);
    });
    paint(&mut rt);
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
    std::fs::write(&target, "关闭后改过的段落").unwrap();
    rt.click("kb-btn-more-p0");
    paint(&mut rt);
    assert!(rt.find("kb-menu-reopen-p0").is_some());
    rt.click("kb-menu-reopen-p0");
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Vertical);
    assert_eq!(rt.state.kb.pane_active_tab(0).unwrap().id, source);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.rel_path, "参考.md");
    assert_eq!(tab.editor.view_mode, ViewMode::Reading);
    assert!(tab.editor.doc.to_markdown().contains("关闭后改过的段落"));
    assert!(!tab.dirty);
    let id = tab.id.clone();
    rt.update(|s, _| s.kb_close_tab(1, &id));
    reopen(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
}

#[test]
fn real_restart_restores_order_pins_split_reading_position_and_inspector_without_saving_content() {
    let root = tempfile::tempdir().unwrap();
    let body = (0..80)
        .map(|n| format!("## 第 {n} 节\n\n不会写入桌面配置的内容-{n}\n\n"))
        .collect::<String>();
    let (profile, mut rt, id) = writing::live_note(root.path(), "长文.md", &body);
    rt.update(|s, tx| {
        s.kb_toggle_pin_tab(0, &id);
        s.kb_editor_set_view_mode(0, &id, ViewMode::Reading, tx);
        s.kb_open_global_graph(0);
        s.kb_select_tab(0, &id);
        s.kb.split_mode = KbSplitMode::Vertical;
        s.kb_open_data_view(None, 1);
        s.kb_data_view_set_layout(&s.kb.focused_tab().unwrap().id.clone(), KbViewLayout::Card);
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
        s.kb.inspector.width = 311.;
        s.kb.left_width = 291.;
        s.kb.restore_split_preferences([4075, 6175]);
        s.persist_ui_prefs();
        tx.instant();
    });
    paint(&mut rt);
    let key = format!("kb-p0-{id}-viewport");
    rt.update(|_, tx| tx.scroll_to_instant(key, 0., 1450.));
    paint(&mut rt);
    let y = |s: &DesktopState| s.kb.pane_active_tab(0).unwrap().editor.scroll_y_cell.get();
    let before = y(&rt.state);
    assert!(before > 1400.);
    exit(&mut rt);
    drop(rt);
    let config = std::fs::read_to_string(profile.path().join("settings.json")).unwrap();
    assert!(!config.contains("不会写入桌面配置的内容"));
    assert!(config.contains("desktop.kbWorkspace"));
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.tabs.len() == 3));
    paint(&mut rt);
    let kb = &rt.state.kb;
    assert_eq!(kb.split_mode, KbSplitMode::Vertical);
    assert_eq!(kb.split_preferences(), Some([4075, 6175]));
    assert_eq!(kb.panes[0].tab_ids.len(), 2);
    let note = kb.pane_active_tab(0).unwrap();
    assert_eq!(note.rel_path, "长文.md");
    assert_eq!(kb.panes[0].tab_ids[0], note.id);
    assert!(note.pinned && !note.dirty);
    assert_eq!(note.editor.view_mode, ViewMode::Reading);
    assert!(
        (y(&rt.state) - before).abs() < 24.,
        "scroll y {}, expected {before}",
        y(&rt.state)
    );
    assert_eq!(
        kb.tab_by_id(&kb.panes[0].tab_ids[1]).unwrap().kind,
        KbTabKind::GlobalGraph
    );
    assert_eq!(kb.active_pane, 1);
    assert_eq!(
        kb.focused_tab()
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .view
            .layout,
        KbViewLayout::Card
    );
    assert!(kb.inspector.open);
    assert_eq!(kb.inspector.tab, KbInspectorTab::Outline);
    assert_eq!(kb.inspector.width, 311.);
    assert_eq!(kb.left_width, 291.);
    assert_eq!(
        std::fs::read_to_string(root.path().join("长文.md")).unwrap(),
        body
    );
}

#[test]
fn missing_notes_never_reappear_on_disk_and_an_empty_secondary_pane_is_removed() {
    let root = tempfile::tempdir().unwrap();
    let other = root.path().join("远方.md");
    std::fs::write(&other, "不再打开").unwrap();
    let (profile, mut rt, _) = writing::live_note(root.path(), "日记.md", "保留");
    rt.update(|s, _| s.kb.split_mode = KbSplitMode::Horizontal);
    open(&mut rt, "远方.md", 1);
    exit(&mut rt);
    drop(rt);
    std::fs::remove_file(&other).unwrap();
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.rel_path == "日记.md")));
    assert_eq!(rt.state.kb.tabs.len(), 1);
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
    assert_eq!(rt.state.kb.active_pane, 0);
    assert!(!other.exists());
}

#[test]
fn disabling_resume_clears_the_saved_locations_and_keeps_the_library_attached() {
    let root = tempfile::tempdir().unwrap();
    let (profile, mut rt, _) = writing::live_note(root.path(), "私有标题.md", "正文");
    exit(&mut rt);
    paint(&mut rt);
    rt.click("kb-left-more-btn");
    paint(&mut rt);
    assert!(rt.find("kb-remember-workspace").is_some());
    rt.click("kb-remember-workspace");
    paint(&mut rt);
    assert!(!rt.state.kb.session.enabled());
    exit(&mut rt);
    drop(rt);
    let config = std::fs::read_to_string(profile.path().join("settings.json")).unwrap();
    let doc: Value = serde_json::from_str(&config).unwrap();
    assert_eq!(doc["desktop.kbWorkspace"], "disabled");
    let mut rt = desktop(profile.path());
    paint(&mut rt);
    assert!(rt.state.kb.tabs.is_empty());
    assert!(!rt.state.kb.session.enabled());
    assert!(rt.find("kb-home-loaded-0").is_some());
    assert_eq!(
        std::fs::read_to_string(root.path().join("私有标题.md")).unwrap(),
        "正文"
    );
}

#[test]
fn session_remembers_named_views_but_never_saves_filter_terms_or_global_sidebar_changes() {
    let root = tempfile::tempdir().unwrap();
    let (profile, mut rt, _) = writing::live_note(root.path(), "标题.md", "记录");
    let chat_sidebar = rt.state.sidebar_open;
    rt.update(|s, _| {
        s.kb_open_create_view_modal();
        s.kb.view_create_draft.name.replace_text("复查清单");
        s.kb.view_create_draft.layout = KbViewLayout::Board;
        s.kb.view_create_draft.group_by.replace_text("$folder");
        s.kb_submit_create_view();
    });
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t
            .data_view
            .as_ref()
            .is_some_and(|v| v.result.is_some()))));
    rt.update(|s, _| {
        let id = s.kb.focused_tab().unwrap().id.clone();
        s.kb.tab_by_id_mut(&id)
            .unwrap()
            .data_view
            .as_mut()
            .unwrap()
            .filter_text
            .replace_text("仅限当次的关键词");
        s.toggle_sidebar();
    });
    assert!(!rt.state.kb.left_open);
    assert_eq!(chat_sidebar, rt.state.sidebar_open);
    exit(&mut rt);
    drop(rt);
    let config = std::fs::read_to_string(profile.path().join("settings.json")).unwrap();
    assert!(!config.contains("仅限当次的关键词"));
    // General preferences can be read and written before visiting Knowledge Base.
    let mut rt = live_kb_runtime_at(profile.path());
    rt.update(|s, _| s.persist_ui_prefs());
    assert!(rt.state.kb.tabs.is_empty());
    rt.update(|s, _| s.open_kb_workspace());
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t
            .data_view
            .as_ref()
            .is_some_and(|v| v.result.is_some()))));
    let view = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .data_view
        .as_ref()
        .unwrap();
    assert_eq!(view.view.name, "复查清单");
    assert_eq!(view.view.layout, KbViewLayout::Board);
    assert!(view.filter_text.text.is_empty());
    assert!(!rt.state.kb.left_open);
    assert_eq!(chat_sidebar, rt.state.sidebar_open);
    rt.click("topbar-sidebar-toggle");
    paint(&mut rt);
    assert!(rt.state.kb.left_open);
}

#[test]
fn closing_a_dirty_note_only_offers_reopen_after_the_save_ack_and_reopens_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) = writing::live_note(dir.path(), "起稿.md", "第一段");
    rt.paste("补上这句");
    paint(&mut rt);
    rt.update(|s, _| {
        s.kb_close_tab(0, &id);
        assert!(!s.kb.session.can_reopen());
    });
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.tabs.is_empty()
        && s.kb.session.can_reopen()));
    paint(&mut rt);
    rt.click("kb-home-reopen-0");
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.focused_tab().is_some()));
    let t = rt.state.kb.focused_tab().unwrap();
    assert!(t.editor.doc.to_markdown().contains("补上这句"));
    assert!(!t.dirty && !rt.state.kb.session.can_reopen());
}

#[test]
fn quitting_directly_after_a_jump_waits_for_the_new_layout_to_reach_the_profile() {
    let root = tempfile::tempdir().unwrap();
    let text = (1..=50)
        .map(|i| format!("## 标题 {i}\n\n段落 {i}\n\n"))
        .collect::<String>();
    let (profile, mut rt, id) = writing::live_note(root.path(), "长文.md", &text);
    rt.update(|s, tx| {
        s.kb_editor_set_view_mode(0, &id, ViewMode::Reading, tx);
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
    });
    paint(&mut rt);
    rt.click("kb-outline-jump-11");
    paint(&mut rt);
    let before = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .editor
        .scroll_y_cell
        .get();
    assert!(before > 650., "jump to chapter 12: {before}");
    rt.update(|s, tx| {
        assert!(
            !s.kb_request_exit(ExitIntent::Quit, tx),
            "quit must wait for preferences too"
        )
    });
    drain_exit(&mut rt);
    let read = || std::fs::read_to_string(profile.path().join("settings.json")).unwrap();
    let config: Value = serde_json::from_str(&read()).unwrap();
    assert_eq!(
        config["desktop.kbWorkspace"]["v1"]["tabs"][0][0]["page"]["note"]["y"],
        before.round() as u32
    );
    drop(rt);
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.focused_tab().is_some()));
    paint(&mut rt);
    let after = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .editor
        .scroll_y_cell
        .get();
    assert!((after - before).abs() < 24., "y:{before} -> {after}");
}

#[test]
fn restoring_at_another_width_keeps_the_first_visible_paragraph_in_place() {
    let root = tempfile::tempdir().unwrap();
    let raw = (0..60)
        .map(|i| {
            format!(
                "## 小节 {i}\n\n{}\n\n",
                "这段正文在较窄的窗格里会多换几行，重开后仍需从这一段继续读。".repeat(5)
            )
        })
        .collect::<String>();
    let (profile, mut rt, id) = writing::live_note(root.path(), "窄窗阅读.md", &raw);
    rt.update(|s, tx| {
        s.kb_editor_set_view_mode(0, &id, ViewMode::Reading, tx);
        s.kb.inspector.open = true;
    });
    rt.set_viewport((974., 684.), 2.);
    paint(&mut rt);
    rt.update(|s, tx| s.kb_jump_to_heading(9, tx));
    paint(&mut rt);
    let position = |rt: &Desk| {
        let ed = &rt.state.kb.focused_tab().unwrap().editor;
        let idx = ed.visible_block_range.start;
        let rect = ed.block_rects[&ed.doc.block_by_index(idx).unwrap().id];
        (idx, (rect[1] - ed.viewport_rect[1]).round() as i32)
    };
    let before = position(&rt);
    assert!(before.0 > 25);
    exit(&mut rt);
    drop(rt);
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.focused_tab().is_some()));
    paint(&mut rt);
    let after = position(&rt);
    assert_eq!(
        before.0, after.0,
        "first visible block {before:?} -> {after:?}"
    );
    assert!(
        before.1.abs_diff(after.1) < 6,
        "paragraph offset {before:?} -> {after:?}"
    );
}

#[test]
fn reopening_after_a_split_close_returns_typing_to_the_saved_caret_not_the_other_title() {
    let r = tempfile::tempdir().unwrap();
    std::fs::write(r.path().join("对照.md"), "另一栏的原文").unwrap();
    let (_profile, mut rt, id) = writing::live_note(r.path(), "正在写作.md", "第一句。");
    rt.update(|s, _| {
        s.kb.split_mode = KbSplitMode::Horizontal;
    });
    open(&mut rt, "对照.md", 1);
    rt.update(|s, tx| {
        s.kb_open_data_view(None, 0);
        s.kb_select_tab(0, &id);
        let b = s.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[0].id;
        s.kb_editor_focus_block_from_doc(0, &id, b, "第一句。".len(), "第一句。".len(), tx);
    });
    paint(&mut rt);
    rt.paste("第二句。");
    paint(&mut rt);
    rt.key(KeyEvent {
        key: Key::Command('w'),
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    paint(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.tab_by_id(&id).is_none()));
    paint(&mut rt);
    rt.update(|_, tx| {
        assert_ne!(
            tx.focused(),
            Some("kb-inline-title-p1"),
            "closing a note should not start renaming the opposite note"
        )
    });
    reopen(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(0)
        .is_some_and(|t| t.rel_path == "正在写作.md")));
    paint(&mut rt);
    rt.paste("第三句。");
    paint(&mut rt);
    let other = rt.state.kb.pane_active_tab(1).unwrap();
    assert_eq!(other.inline_title_edit.text, "对照");
    assert_eq!(other.editor.doc.to_markdown(), "另一栏的原文");
    assert!(!other.dirty);
    assert_eq!(
        rt.state.kb.focused_tab().unwrap().editor.active_edit.text,
        "第一句。第二句。第三句。"
    );
}

#[test]
fn closing_from_the_title_waits_for_rename_then_reopens_the_new_filename() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) = writing::live_note(root.path(), "待命名.md", "我的正文");
    rt.update(|_, tx| tx.focus("kb-inline-title-p0", false));
    paint(&mut rt);
    rt.update(|s, _| {
        let t = s.kb.tab_by_id_mut(&id).unwrap();
        assert!(t.inline_title_focused);
        t.inline_title_edit.replace_text("工作记录");
    });
    paint(&mut rt);
    rt.key(KeyEvent {
        key: Key::Command('w'),
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    paint(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.tab_by_id(&id).is_none()));
    assert!(root.path().join("工作记录.md").is_file());
    assert!(!root.path().join("待命名.md").exists());
    reopen(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.rel_path == "工作记录.md")));
}

#[test]
fn a_layout_change_without_pointer_activity_reaches_disk_while_the_window_stays_open() {
    let root = tempfile::tempdir().unwrap();
    let (profile, mut rt, _) = writing::live_note(root.path(), "阅读.md", "笔记");
    let poll = |rt: &mut Desk| {
        rt.update(|s, tx| {
            s.kb_poll_write_deadlines(tx);
        })
    };
    // UI automation, accessibility actions and late host replies need not
    // produce a pointer or keyboard event.
    rt.update(|s, _| {
        s.last_user_interaction = Instant::now() - Duration::from_secs(60);
        s.kb_save_workspace();
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
        s.kb.split_mode = KbSplitMode::Horizontal;
        s.kb_open_data_view(None, 1);
    });
    poll(&mut rt);
    for _ in 0..18 {
        rt.frame(0.1);
    }
    poll(&mut rt);
    let snapshot = || -> Option<Value> {
        let json: Value =
            serde_json::from_slice(&std::fs::read(profile.path().join("settings.json")).ok()?)
                .ok()?;
        Some(json["desktop.kbWorkspace"]["v1"].clone())
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if snapshot().is_some_and(|v| {
            v["inspector"] == true
                && v["split"] == "Horizontal"
                && v["tabs"][1].as_array().is_some_and(|tabs| tabs.len() == 1)
        }) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!(
        "layout missing after the last non-pointer action: {:?}",
        snapshot()
    );
}

#[test]
fn restart_remembers_manual_library_height_but_not_tag_fields() {
    let root = tempfile::tempdir().unwrap();
    let (profile, mut rt, id) = writing::live_note(
        root.path(),
        "值班表.md",
        "---\ntags: [发布/夜班]\n---\n\n# 交接",
    );
    rt.update(|s, tx| {
        s.kb.sidebar_tags_open = true;
        tx.focus("kb-splitter-tools", false);
    });
    paint(&mut rt);
    for _ in 0..5 {
        rt.key(KeyEvent {
            key: Key::Up,
            mods: Mods::default(),
        });
        paint(&mut rt);
    }
    let height = rt.state.kb.library_split.preferred.unwrap();
    rt.update(|s, _| {
        s.kb.tag_query.replace_text("临时查找内容");
        s.kb.tag_nav.note_query.replace_text("仅当次筛选");
        assert!(!s.kb.tab_by_id(&id).unwrap().dirty);
    });
    exit(&mut rt);
    drop(rt);
    let config = std::fs::read_to_string(profile.path().join("settings.json")).unwrap();
    assert!(config.contains("toolsHeight"));
    assert!(!config.contains("临时查找内容") && !config.contains("仅当次筛选"));
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.focused_tab().is_some()));
    assert_eq!(rt.state.kb.library_split.preferred, Some(height));
    assert!(
        rt.state.kb.tag_query.text.is_empty() && rt.state.kb.tag_nav.note_query.text.is_empty()
    );
    rt.set_viewport((890., 510.), 1.);
    paint(&mut rt);
    let tree = element_rect(&rt, "kb-tree-scroll").unwrap();
    assert!(tree[3] >= 80., "tree {tree:?}");
    rt.set_viewport((1360., 860.), 1.);
    paint(&mut rt);
    assert!((element_rect(&rt, "kb-sections-scroll").unwrap()[3] - f32::from(height)).abs() < 2.);
}

#[test]
fn restarting_a_chapter_comparison_can_still_return_to_one_writer() {
    let root = tempfile::tempdir().unwrap();
    let (profile, mut rt, _) = writing::live_note(
        root.path(),
        "对照.md",
        "开场。\n## 小节\n临时内容不存入会话配置",
    );
    rt.update(|s, _| assert!(s.kb_compare_chapter(0)));
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    paint(&mut rt);
    exit(&mut rt);
    drop(rt);
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    paint(&mut rt);
    assert_eq!(
        rt.state.kb.pane_active_tab(1).unwrap().preview_ordinal(),
        Some(0)
    );
    rt.click("kb-btn-close-split-pane");
    paint(&mut rt);
    assert_eq!(rt.state.kb.panes[0].tab_ids.len(), 1);
    assert_eq!(
        rt.state.kb.focused_tab().unwrap().editor.view_mode,
        ViewMode::LivePreview
    );
}

#[test]
fn restart_remembers_inactive_libraries_even_when_folder_names_match() {
    let seed = |root: &std::path::Path| {
        std::fs::create_dir(root.join("归档")).unwrap();
        std::fs::write(root.join("归档/备忘.md"), "资料").unwrap();
    };
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    seed(a.path());
    seed(b.path());
    std::fs::write(b.path().join("参考.md"), "第二个库").unwrap();
    let (profile, mut rt, _) = writing::live_note(a.path(), "首页.md", "第一个库");
    let first = rt.state.kb.active_kb().unwrap().clone();
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.caches[&first.id].tree_loaded));
    paint(&mut rt);
    let nested = "kb-tree-note-归档/备忘.md";
    assert!(rt.find(nested).is_some());
    rt.click("kb-tree-dir-归档");
    paint(&mut rt);
    assert!(rt.find(nested).is_none());
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: first.host_id.clone(),
            params: KbRegisterParams {
                root_path: b.path().to_string_lossy().into_owned(),
                name: Some("资料库".into()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        })
    });
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.kbs.len() == 2));
    let other = rt
        .state
        .kb
        .kbs
        .iter()
        .find(|k| k.id != first.id)
        .unwrap()
        .id
        .clone();
    rt.update(|s, _| s.kb_switch_library(other.clone()));
    open(&mut rt, "参考.md", 0);
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.caches[&other].tree_loaded));
    paint(&mut rt);
    assert!(rt.find(nested).is_some());
    exit(&mut rt);
    drop(rt);

    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.tabs.len() == 2
        && s.kb.active_kb_id.as_ref() == Some(&other)));
    for (library, visible) in [(&first.id, false), (&other, true)] {
        rt.update(|s, _| s.kb_switch_library(library.clone()));
        assert!(poll_until(&mut rt, WAIT, |s| s.kb.caches[library].tree_loaded));
        paint(&mut rt);
        assert_eq!(rt.find(nested).is_some(), visible);
    }
}

#[test]
fn a_search_reader_restores_the_position_without_persisting_search_text() {
    let root = tempfile::tempdir().unwrap();
    let body = format!(
        "我的原稿。\n\n{}只在文档出现的关键词。\n\n{}",
        "起程。\n".repeat(180),
        "下车。\n".repeat(95)
    );
    let (profile, mut rt, _) = writing::live_note(root.path(), "原稿.md", &body);
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    paint(&mut rt);
    rt.paste("只在文档出现的关键词");
    paint(&mut rt);
    rt.click("kb-find-compare-0");
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    paint(&mut rt);
    let peer = rt.state.kb.pane_active_tab(1).unwrap();
    assert!(peer.editor.visible_block_range.contains(&182));
    exit(&mut rt);
    drop(rt);
    let config = std::fs::read_to_string(profile.path().join("settings.json")).unwrap();
    assert!(!config.contains("只在文档出现的关键词"));
    let mut rt = desktop(profile.path());
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.tabs.len() == 2));
    paint(&mut rt);
    let peer = rt.state.kb.pane_active_tab(1).unwrap();
    assert!(peer.reference.is_some());
    assert!(peer.editor.visible_block_range.contains(&182));
    assert!(!peer.editor.find.open);
    let writer = rt.state.kb.pane_active_tab(0).unwrap().id.clone();
    rt.click("kb-btn-close-split-pane");
    paint(&mut rt);
    assert_eq!(rt.state.kb.panes[0].tab_ids, [writer]);
}
