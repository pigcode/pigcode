//! Compare a live note without replacing a draft or promoting a search to a full tab.
use super::*;

#[test]
fn closing_a_searched_reference_discards_only_the_temporary_reader_on_either_side() {
    let root = tempfile::tempdir().unwrap();
    let (_profile, mut rt, src) = writing::live_note(
        root.path(),
        "协作.md",
        "我在这里写。\n## 后续\n核对后续工作",
    );
    for swap in [false, true] {
        rt.update(|s, _| assert!(s.kb_compare_chapter(0)));
        assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
            .kb
            .pane_active_tab(1)
            .is_some()));
        settle(&mut rt);
        let reader = usize::from(!swap);
        rt.update(|s, tx| {
            if swap {
                s.kb_swap_panes();
            }
            s.kb_focus_pane(reader);
            assert!(s.kb_open_find(reader, tx));
        });
        settle(&mut rt);
        rt.paste("核对");
        settle(&mut rt);
        assert!(
            rt.state
                .kb
                .pane_active_tab(reader)
                .unwrap()
                .editor
                .find
                .open
        );
        rt.click("kb-btn-close-split-pane");
        settle(&mut rt);
        assert_eq!(rt.state.kb.panes[0].tab_ids, std::slice::from_ref(&src));
        assert_eq!(rt.state.kb.active_pane, 0);
        assert_eq!(rt.state.kb.focused_tab().unwrap().id, src);
        assert!(
            rt.presented_focus_key()
                .is_some_and(|key| key.contains("-input-"))
        );
    }
}

fn compare_from_find(rt: &mut Desk) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            shift: true,
            ..Mods::default()
        },
    });
    settle(rt);
}

#[test]
fn compare_find_result_resumes_the_writer_and_routes_next_to_the_reader() {
    let root = tempfile::tempdir().unwrap();
    let raw = format!(
        "这里继续写。\n\n{}## 地铁里的续写\n\n先验收，再验收。\n\n{}到站验收。\n\n{}",
        "准备工作。\n".repeat(270),
        "沿途记录。\n".repeat(240),
        "收尾。\n".repeat(65)
    );
    let (_profile, mut rt, id) = writing::live_note(root.path(), "写作.md", &raw);
    let key = rt.presented_focus_key().unwrap().to_owned();
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("验收");
    settle(&mut rt);
    press(&mut rt, Key::Enter);
    assert!(rt.find("kb-find-compare-0").is_some());
    compare_from_find(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    assert_eq!(rt.state.kb.active_pane, 0);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    assert!(rt.find("kb-find-input-0").is_none());
    assert!(rt.find("kb-find-summary-1").is_some());
    assert!(rt.find("kb-find-options-1").is_none());
    assert!(rt.accessibility_json().to_string().contains("2 / 3"));
    let peer = rt.state.kb.pane_active_tab(1).unwrap();
    let rid = peer.id.clone();
    assert_eq!(peer.editor.view_mode, ViewMode::Reading);
    assert!(peer.editor.visible_block_range.contains(&274));
    assert!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .visible_block_range
            .contains(&0)
    );
    rt.ime(rune::Ime::Commit("追加。".into()));
    settle(&mut rt);
    let next = |rt: &mut Desk, shift| {
        rt.update(|s, tx| {
            assert!(crate::ui::handle_global_shortcut(
                s,
                &KeyEvent {
                    key: Key::Command('g'),
                    mods: Mods {
                        cmd: cfg!(target_os = "macos"),
                        ctrl: !cfg!(target_os = "macos"),
                        shift,
                        ..Default::default()
                    }
                },
                tx
            ))
        });
        settle(rt);
    };
    next(&mut rt, false);
    assert!(rt.accessibility_json().to_string().contains("3 / 3"));
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    assert!(
        rt.state
            .kb
            .tab_by_id(&rid)
            .unwrap()
            .editor
            .visible_block_range
            .contains(&516)
    );
    next(&mut rt, true);
    assert!(rt.accessibility_json().to_string().contains("2 / 3"));
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    rt.click("kb-btn-close-split-pane");
    settle(&mut rt);
    assert_eq!(rt.state.kb.panes[0].tab_ids, [id]);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replacen("这里继续写。", "这里继续写。追加。", 1)
    );
}

#[test]
fn comparison_keeps_the_outline_filter_until_the_requested_read_succeeds() {
    let root = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) =
        writing::live_note(root.path(), "复查.md", "开场。\n\n## 归档\n\n正文");
    open_outline(&mut rt);
    rt.paste("归档");
    settle(&mut rt);
    rt.click("kb-outline-beside");
    rt.frame(0.);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .outline_query
            .text,
        "归档"
    );
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .outline_query
            .text
            .is_empty()
    );
}

#[test]
fn an_outdated_match_cannot_steal_focus_or_discard_the_new_query() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) =
        writing::live_note(dir.path(), "写作.md", "正文\n\n查找甲\n\n查找乙");
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("查找");
    settle(&mut rt);
    rt.click("kb-find-compare-0");
    settle(&mut rt);
    assert!(rt.state.kb.session.comparing());
    rt.paste("乙");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| !s
        .kb
        .session
        .comparing()));
    settle(&mut rt);
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
    let find = &rt.state.kb.tab_by_id(&id).unwrap().editor.find;
    assert_eq!(find.query.text, "查找乙");
    assert!(find.open && find.query.focused);
    compare_from_find(&mut rt);
    assert!(rt.state.kb.session.comparing());
    press(&mut rt, Key::Escape);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| !s
        .kb
        .session
        .comparing()));
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Single);
    assert!(
        rt.presented_focus_key()
            .is_some_and(|key| key.contains("-input-"))
    );
}

#[test]
fn compare_rebuilds_the_section_and_case_on_the_saved_copy_and_reuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let body = "# 交接\n平台 A 和 a\n\n## 子节\n先检查 A。\n\n# 结束\n平台 A";
    let (_profile, mut rt, id) = writing::live_note(dir.path(), "交接.md", body);
    let bid = rt.state.kb.focused_tab().unwrap().editor.doc.blocks()[1].id;
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, bid, 0, 0, tx));
    settle(&mut rt);
    rt.ime(rune::Ime::Commit("原稿".into()));
    settle(&mut rt);
    let key = rt.presented_focus_key().unwrap().to_owned();
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("A");
    settle(&mut rt);
    for key in ["case", "section", "next", "compare"] {
        rt.click(&format!("kb-find-{key}-0"));
        settle(&mut rt);
    }
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    assert!(rt.accessibility_json().to_string().contains("2 / 2"));
    let peer = rt.state.kb.pane_active_tab(1).unwrap();
    let read_id = peer.id.clone();
    assert_eq!(peer.editor.find.selected_block(), Some(4));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("交接.md")).unwrap(),
        body.replacen("平台", "原稿平台", 1)
    );
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("结束");
    settle(&mut rt);
    rt.click("kb-find-heading-0");
    settle(&mut rt);
    compare_from_find(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| !s
        .kb
        .session
        .comparing()));
    settle(&mut rt);
    let reader = rt.state.kb.pane_active_tab(1).unwrap();
    assert_eq!(reader.id, read_id);
    assert_eq!(reader.editor.find.selected_block(), Some(6));
    assert_eq!(rt.state.kb.panes[1].tab_ids.len(), 1);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    rt.update(|s, tx| {
        s.kb_toggle_pin_tab(1, &read_id);
        assert!(!s.kb_step_find(0, false, tx));
        assert!(s.kb_open_find(0, tx));
    });
    settle(&mut rt);
    rt.paste("原稿");
    settle(&mut rt);
    compare_from_find(&mut rt);
    assert!(!rt.state.kb.session.comparing());
    assert!(rt.state.kb.focused_tab().unwrap().editor.find.open);
    assert_eq!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .find
            .query
            .text,
        "结束"
    );
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Single));
    assert!(rt.state.kb.panes[0].tab_ids.contains(&read_id));
}

#[test]
fn a_body_save_does_not_break_a_scoped_reference_or_reset_its_match() {
    let root = tempfile::tempdir().unwrap();
    let body = "# 范围\n开工\n\n现场验收\n\n最后验收\n\n# 其他\n另一次验收";
    let (_profile, mut rt, id) = writing::live_note(root.path(), "本节.md", body);
    let block = rt.state.kb.focused_tab().unwrap().editor.doc.blocks()[1].id;
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, block, 0, 0, tx));
    settle(&mut rt);
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("验收");
    settle(&mut rt);
    for key in ["section", "next", "compare"] {
        rt.click(&format!("kb-find-{key}-0"));
        settle(&mut rt);
    }
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    let reader = rt.state.kb.pane_active_tab(1).unwrap();
    let revision = reader.revision;
    assert_eq!(reader.editor.find.selected_block(), Some(5));
    rt.ime(rune::Ime::Commit("验收准备，".into()));
    settle(&mut rt);
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .pane_active_tab(1)
        .is_some_and(|t| t.revision > revision)));
    settle(&mut rt);
    let reader = rt.state.kb.pane_active_tab(1).unwrap();
    assert_eq!(
        reader.editor.current_raw_markdown(),
        body.replacen("开工", "验收准备，开工", 1)
    );
    assert_eq!(reader.editor.find.selected_block(), Some(5));
    assert_eq!(reader.editor.doc.undo_len(), 0);
    assert!(rt.accessibility_json().to_string().contains("3 / 3"));
    assert_eq!(rt.state.kb.active_pane, 0);
    assert!(
        rt.presented_focus_key()
            .is_some_and(|k| k.contains("-input-"))
    );
    rt.click("kb-btn-close-split-pane");
    settle(&mut rt);
    assert_eq!(rt.state.kb.panes[0].tab_ids, [id]);
}

#[test]
fn one_line_reader_expands_into_an_editable_find_with_a_single_click() {
    let root = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) =
        writing::live_note(root.path(), "对照.md", "甲段。\n\n目标。\n\n另一目标。");
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("目标");
    settle(&mut rt);
    compare_from_find(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    assert!(element_rect(&rt, "kb-find-bar-1").unwrap()[3] < 42.);
    assert!(rt.accessibility_json().to_string().contains("下一处"));
    let original = rt.presented_focus_key().unwrap().to_owned();
    rt.click("kb-find-next-1");
    settle(&mut rt);
    assert_eq!(rt.state.kb.active_pane, 0);
    assert_eq!(rt.presented_focus_key(), Some(original.as_str()));
    assert!(rt.accessibility_json().to_string().contains("2 / 2"));
    let (x, y) = rt.find("kb-splitter-center").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 420., y);
    rt.frame(0.016);
    rt.pointer_up(x + 420., y);
    settle(&mut rt);
    let bar = element_rect(&rt, "kb-find-bar-1").unwrap();
    assert!(bar[2] < 315. && bar[3] < 42., "{bar:?}");
    let mut left = bar[0];
    for name in [
        "summary", "original", "counter", "previous", "next", "list", "close",
    ] {
        let r = element_rect(&rt, &format!("kb-find-{name}-1")).unwrap();
        assert!(
            r[0] >= left - 0.5 && r[0] + r[2] <= bar[0] + bar[2] + 0.5,
            "{name}: {r:?} in {bar:?}"
        );
        left = r[0] + r[2];
    }
    rt.click("kb-find-summary-1");
    settle(&mut rt);
    assert!(rt.find("kb-find-input-1").is_some());
    assert!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .find
            .query
            .focused
    );
    rt.paste("另一");
    settle(&mut rt);
    assert!(rt.find("kb-find-heading-1").is_some());
    assert!(rt.find("kb-find-compare-1").is_none());
    assert_eq!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .find
            .query
            .text,
        "另一"
    );
    rt.click("kb-btn-close-split-pane");
    settle(&mut rt);
    assert_eq!(rt.state.kb.tabs.len(), 1);
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown(),
        "甲段。\n\n目标。\n\n另一目标。"
    );
}

#[test]
fn jump_to_the_exact_hit_in_the_original_then_go_back_without_forking_the_note() {
    let root = tempfile::tempdir().unwrap();
    let body = format!(
        "原稿。\n\n{}先验收，再验收。最后交接。\n\n{}",
        "沿途。\n".repeat(310),
        "收尾。\n".repeat(80)
    );
    let (_profile, mut rt, id) = writing::live_note(root.path(), "途中.md", &body);
    let original = rt.presented_focus_key().unwrap().to_owned();
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("验收");
    settle(&mut rt);
    press(&mut rt, Key::Enter);
    compare_from_find(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    rt.ime(rune::Ime::Commit("未存。".into()));
    settle(&mut rt);
    let edit = "kb-find-original-1";
    assert!(rt.find(edit).is_some());
    rt.click(edit);
    settle(&mut rt);
    assert_eq!(rt.state.kb.active_pane, 0);
    let writer = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(writer.visible_block_range.contains(&312));
    assert_eq!(writer.active_edit.focus, "先验收，再验收".len());
    assert_eq!(writer.active_edit.anchor, writer.active_edit.focus);
    rt.ime(rune::Ime::Commit("一次".into()));
    settle(&mut rt);
    let expected = body
        .replacen("原稿。", "原稿。未存。", 1)
        .replacen("再验收", "再验收一次", 1);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        expected
    );
    assert_eq!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .current_raw_markdown(),
        body
    );
    rt.update(|s, tx| s.kb_navigate_history(0, false, tx));
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some(original.as_str()));
    let writer = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(writer.active_edit.focus, "原稿。未存。".len());
    // The prior hit changed before the reader received its update.
    rt.click(edit);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some(original.as_str()));
    assert!(
        rt.state
            .toast_message
            .as_deref()
            .is_some_and(|msg| msg.contains("变更"))
    );
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        expected
    );
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| !t.dirty)));
    assert_eq!(
        std::fs::read_to_string(root.path().join("途中.md")).unwrap(),
        expected
    );
}

#[test]
fn a_search_reader_is_not_an_editor_after_pinning_or_switching_away() {
    let root = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) = writing::live_note(root.path(), "交班.md", "第一行\n\n交接记录。");
    rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
    settle(&mut rt);
    rt.paste("交接");
    settle(&mut rt);
    compare_from_find(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    settle(&mut rt);
    rt.update(|s, _| s.kb_swap_panes());
    settle(&mut rt);
    assert!(rt.find("kb-find-original-0").is_some());
    rt.click("kb-find-summary-0");
    settle(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    settle(&mut rt);
    assert_eq!(rt.state.kb.active_pane, 1);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, id);
    assert_eq!(
        rt.state.kb.focused_tab().unwrap().editor.active_edit.focus,
        "交接".len()
    );
    rt.update(|s, _| {
        let rid = s.kb.pane_active_tab(0).unwrap().id.clone();
        s.kb_toggle_pin_tab(0, &rid);
    });
    settle(&mut rt);
    assert!(rt.find("kb-find-original-0").is_none());
}

#[test]
fn every_search_result_can_open_its_own_occurrence_beside_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, writer) = writing::live_note(
        dir.path(),
        "交班.md",
        "从这里开始。\n\n这里验收，再验收。\n\n下一站验收。",
    );
    let start = rt.presented_focus_key().unwrap().to_owned();
    for shortcut in [false, true] {
        rt.update(|s, tx| assert!(s.kb_open_find(0, tx)));
        settle(&mut rt);
        rt.paste("验收");
        settle(&mut rt);
        rt.click("kb-find-list-0");
        settle(&mut rt);
        if shortcut {
            rt.physical_input(rune::PhysicalInput::Modifiers(Mods {
                cmd: cfg!(target_os = "macos"),
                ctrl: !cfg!(target_os = "macos"),
                ..Mods::default()
            }));
            rt.click("kb-find-hit-0-1");
            settle(&mut rt);
            rt.physical_input(rune::PhysicalInput::Modifiers(Mods::default()));
        } else {
            let button = "kb-find-beside-0-1";
            assert!(rt.find(button).is_some());
            rt.click(button);
        }
        settle(&mut rt);
        assert!(
            rt.state.kb.session.comparing(),
            "comparison must be requested"
        );
        assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
            .kb
            .pane_active_tab(1)
            .is_some()));
        settle(&mut rt);
        assert_eq!(rt.presented_focus_key(), Some(start.as_str()));
        assert!(rt.accessibility_json().to_string().contains("2 / 3"));
        assert!(rt.find("kb-find-hit-0-1").is_none());
        rt.click("kb-btn-close-split-pane");
        settle(&mut rt);
        assert_eq!(rt.state.kb.focused_tab().unwrap().id, writer);
    }
}
