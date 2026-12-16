use super::*;
use pigcode_protocol::kb::KbViewLayout;

type Desk = Runtime<DesktopState>;

fn settle(rt: &mut Desk) {
    for _ in 0..3 {
        rt.frame(0.05);
    }
    rt.settle_all();
    rt.frame(0.);
}

fn split(mode: KbSplitMode) -> Desk {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    state.kb_set_split_mode(mode);
    let mut rt = Runtime::new(state, view, (1360., 860.), Env::new(false, 1.));
    settle(&mut rt);
    rt
}

fn pane(rt: &Desk, i: usize) -> [f32; 4] {
    element_rect(rt, &format!("kb-center-pane-{i}")).unwrap()
}

fn move_divider(rt: &mut Desk, dx: f32, dy: f32) {
    let (x, y) = rt.find("kb-splitter-center").expect("中心分隔条");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + dx / 3., y + dy / 3.);
    rt.frame(0.016);
    rt.pointer_move(x + dx, y + dy);
    rt.frame(0.016);
    rt.pointer_up(x + dx, y + dy);
    settle(rt);
}

#[test]
fn divider_changes_only_the_split_axis_in_both_directions() {
    for (mode, axis) in [(KbSplitMode::Horizontal, 2), (KbSplitMode::Vertical, 3)] {
        let mut rt = split(mode);
        let before = pane(&rt, 0);
        let other = pane(&rt, 1);
        assert!(
            (before[axis] - other[axis]).abs() < 2.,
            "should open evenly: {before:?}, {other:?}"
        );
        move_divider(&mut rt, 117., -83.);
        let target = if axis == 2 { 117. } else { -83. };
        let a = pane(&rt, 0);
        let b = pane(&rt, 1);
        assert!(
            (a[axis] - before[axis] - target).abs() < 2.,
            "{mode:?}: {before:?} -> {a:?}"
        );
        assert!((b[axis] - other[axis] + target).abs() < 2.);
        assert_eq!(before[5 - axis], a[5 - axis]);
        assert!(element_rect(&rt, "kb-splitter-center").unwrap()[axis] >= 8.);
        assert!(rt.find("kb-dv-table-p0").is_some());
        assert!(rt.find("kb-crumb-p1-kbtab-1").is_some());
    }
}

#[test]
fn keyboard_and_double_click_resize_or_reset_the_current_axis_only() {
    for (mode, axis, key) in [
        (KbSplitMode::Horizontal, 2, Key::Right),
        (KbSplitMode::Vertical, 3, Key::Down),
    ] {
        let mut rt = split(mode);
        let initial = pane(&rt, 0)[axis];
        rt.update(|_, tx| tx.focus("kb-splitter-center", false));
        settle(&mut rt);
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        settle(&mut rt);
        assert!((pane(&rt, 0)[axis] - initial - 16.).abs() < 1.);
        let (x, y) = rt.find("kb-splitter-center").unwrap();
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.04);
        }
        settle(&mut rt);
        assert!(
            (pane(&rt, 0)[axis] - initial).abs() < 1.,
            "did not reset: {mode:?}"
        );
    }
}

#[test]
fn separate_split_preferences_survive_resize_and_the_narrow_window_fallback() {
    let mut rt = split(KbSplitMode::Horizontal);
    let saved: crate::host_bridge::DesktopUiPrefs =
        serde_json::from_value(serde_json::json!({"kbSplitRatios":[6500,3500]})).unwrap();
    rt.update(|s, _| s.apply_ui_prefs(saved.clone()));
    settle(&mut rt);
    let share = |rt: &Desk, dim: usize| {
        let a: f32 = pane(rt, 0)[dim];
        let b: f32 = pane(rt, 1)[dim];
        a / (a + b)
    };
    assert!((share(&rt, 2) - 0.65).abs() < 0.002);
    rt.set_viewport((1510., 900.), 1.);
    settle(&mut rt);
    assert!((share(&rt, 2) - 0.65).abs() < 0.002);
    rt.set_viewport((960., 620.), 1.);
    rt.update(|s, _| s.kb.inspector.open = true);
    settle(&mut rt);
    assert!(rt.find("kb-split-vertical").is_some());
    assert!((share(&rt, 3) - 0.35).abs() < 0.002);
    move_divider(&mut rt, 0., 440.);
    assert!((pane(&rt, 1)[3] - 164.).abs() < 1.);
    rt.set_viewport((1510., 900.), 1.);
    settle(&mut rt);
    assert!(rt.find("kb-split-horizontal").is_some());
    assert!((share(&rt, 2) - 0.65).abs() < 0.002);
    move_divider(&mut rt, -800., 0.);
    assert!((pane(&rt, 0)[2] - 280.).abs() < 1.);
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Single));
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Horizontal));
    settle(&mut rt);
    assert!((pane(&rt, 0)[2] - 280.).abs() < 1.);
}

#[test]
fn dragging_and_cancelling_a_split_do_not_commit_the_cell_under_edit() {
    let mut rt = split(KbSplitMode::Horizontal);
    let rel = "adr/ADR-0001 知识库架构总览.md";
    let input = format!("kb-dv-cell-input-{rel}-owner");
    rt.click(&format!("kb-dv-cell-{rel}-owner"));
    settle(&mut rt);
    assert!(rt.find(&input).is_some());
    rt.key(KeyEvent {
        key: Key::Text("校".into()),
        mods: Mods::default(),
    });
    settle(&mut rt);
    let before = pane(&rt, 0);
    let (x, y) = rt.find("kb-splitter-center").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_move(x + 80., y);
    rt.frame(0.03);
    rt.cancel_pointer();
    settle(&mut rt);
    assert_eq!(before, pane(&rt, 0));
    assert_eq!(rt.presented_focus_key(), Some(input.as_str()));
    move_divider(&mut rt, 115., 0.);
    assert_eq!(rt.presented_focus_key(), Some(input.as_str()));
    rt.key(KeyEvent {
        key: Key::Text("对".into()),
        mods: Mods::default(),
    });
    settle(&mut rt);
    let editor = &rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .data_view
        .as_ref()
        .unwrap()
        .editing_cell
        .as_ref()
        .unwrap()
        .edit;
    assert!(editor.text.ends_with("校对"), "lost text: {}", editor.text);
}

#[test]
fn clicking_inside_a_pane_routes_navigation_and_merge_to_that_pane() {
    let mut rt = split(KbSplitMode::Horizontal);
    rt.click("kb-crumb-p1-kbtab-1");
    settle(&mut rt);
    assert_eq!(rt.state.kb.active_pane, 1);
    rt.click("kb-dv-layout-1");
    settle(&mut rt);
    assert_eq!(
        rt.state.kb.active_pane, 0,
        "the view I just used owns the next sidebar action"
    );
    assert!(rt.find("kb-pane-indicator-0").is_some());
    rt.click("kb-crumb-p1-kbtab-1");
    settle(&mut rt);
    assert!(rt.find("kb-pane-indicator-1").is_some());
    rt.click("kb-btn-split-toggle");
    settle(&mut rt);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, "kbtab-1");
    assert!(rt.find("kb-tab-p0-kbtab-dataview").is_some());
    assert!(rt.find("kb-pane-indicator-1").is_none());
}

#[test]
fn swapping_panes_keeps_the_focused_document_and_divider_position() {
    for mode in [KbSplitMode::Horizontal, KbSplitMode::Vertical] {
        let mut rt = split(mode);
        move_divider(&mut rt, -80., 50.);
        let rect = pane(&rt, 0);
        rt.click("kb-crumb-p1-kbtab-1");
        settle(&mut rt);
        rt.click("kb-btn-more-p1");
        settle(&mut rt);
        assert!(rt.find("kb-menu-swap-p1").is_some());
        rt.click("kb-menu-swap-p1");
        settle(&mut rt);
        assert_eq!(pane(&rt, 0), rect);
        assert_eq!(rt.state.kb.active_pane, 0);
        assert_eq!(rt.state.kb.focused_tab().unwrap().id, "kbtab-1");
        assert!(rt.find("kb-dv-table-p1").is_some());
        assert!(rt.find("kb-crumb-p0-kbtab-1").is_some());
        assert!(rt.state.kb.pane_more_menu_open.is_none());
    }
}

#[test]
fn temporary_zoom_restores_the_same_document_split_and_proportion() {
    let mut rt = split(KbSplitMode::Horizontal);
    move_divider(&mut rt, -138., 0.);
    let left = pane(&rt, 0);
    let right = pane(&rt, 1);
    for index in [1, 0] {
        rt.click(&format!("kb-btn-more-p{index}"));
        settle(&mut rt);
        let key = format!("kb-menu-zoom-p{index}");
        assert!(rt.find(&key).is_some());
        rt.click(&key);
        settle(&mut rt);
        assert_eq!(rt.state.kb.active_pane, index);
        assert!(rt.find("kb-splitter-center").is_none());
        assert!(rt.find(&format!("kb-center-pane-{}", 1 - index)).is_none());
        assert!(pane(&rt, index)[2] >= left[2] + right[2]);
        assert!(rt.find("kb-btn-restore-split").is_some());
        rt.click("kb-btn-restore-split");
        settle(&mut rt);
        assert_eq!(pane(&rt, 0), left);
        assert_eq!(pane(&rt, 1), right);
    }
}

fn drag_tab(rt: &mut Desk, key: &str, to: usize, cancel: bool) {
    let (x, y) = rt.find(key).unwrap();
    let [a, b, w, h] = pane(rt, to);
    let (dx, dy) = (a + w * 0.52, b + h * 0.32);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 10., y + 9.);
    rt.frame(0.02);
    rt.pointer_move(dx, dy);
    rt.frame(0.02);
    assert!(
        rt.find(&format!("kb-tab-drop-{to}")).is_some(),
        "missing destination preview"
    );
    if cancel {
        rt.cancel_pointer();
    } else {
        rt.pointer_up(dx, dy);
    }
    settle(rt);
    assert!(rt.find(&format!("kb-tab-drop-{to}")).is_none());
}

#[test]
fn dragging_a_pinned_dirty_note_moves_the_original_buffer_and_can_be_cancelled() {
    let mut rt = split(KbSplitMode::Horizontal);
    rt.update(|s, _| {
        s.kb_open_global_graph(1);
        s.kb_toggle_pin_tab(1, "kbtab-1");
        let note = s.kb.tab_by_id_mut("kbtab-1").unwrap();
        note.editor
            .reload_markdown("跨窗格的草稿\n\n这段话必须保留。");
        note.dirty = true;
    });
    settle(&mut rt);
    let key = "kb-tab-p1-kbtab-1";
    drag_tab(&mut rt, key, 0, true);
    assert!(rt.find(key).is_some());
    assert!(rt.find("kb-tab-p0-kbtab-1").is_none());
    drag_tab(&mut rt, key, 0, false);
    assert_eq!(rt.state.kb.active_pane, 0);
    assert!(rt.find("kb-tab-pin-p0-kbtab-1").is_some());
    assert!(rt.find(key).is_none());
    let tab = rt.state.kb.focused_tab().unwrap();
    assert!(tab.dirty && tab.pinned);
    assert!(tab.editor.doc.to_markdown().contains("这段话必须保留"));
    assert_eq!(rt.state.kb.tabs.len(), 3);
}

#[test]
fn switching_orientation_keeps_both_panes_and_their_chosen_sizes() {
    let mut rt = split(KbSplitMode::Horizontal);
    move_divider(&mut rt, 90., 0.);
    let wide = pane(&rt, 0);
    for turn in 0..3 {
        for item in ["kb-btn-more-p0", "kb-menu-vsplit-p0"] {
            rt.click(item);
            settle(&mut rt);
        }
        if turn == 0 {
            move_divider(&mut rt, 0., -60.);
        }
        assert!(rt.find("kb-dv-table-p0").is_some() && rt.find("kb-crumb-p1-kbtab-1").is_some());
        if turn == 1 {
            assert_eq!(pane(&rt, 0), wide);
        } else {
            assert!((pane(&rt, 1)[3] - pane(&rt, 0)[3] - 120.).abs() <= 2.);
        }
    }
}

#[test]
fn bottom_pane_actions_stay_on_their_menu_surface_in_a_small_window() {
    let mut rt = split(KbSplitMode::Vertical);
    rt.set_viewport((960., 620.), 1.);
    settle(&mut rt);
    rt.click("kb-btn-more-p1");
    settle(&mut rt);
    let [x, y, w, h] = element_rect(&rt, "kb-pane-more-popover-p1").unwrap();
    for key in [
        "kb-menu-rename-p1",
        "kb-menu-review-p1",
        "kb-menu-zoom-p1",
        "kb-menu-swap-p1",
        "kb-menu-delete-p1",
    ] {
        let [a, b, c, d] = element_rect(&rt, key).unwrap();
        assert!(
            a >= x && a + c <= x + w + 1. && b >= y && b + d <= y + h + 1. && b + d <= 620.,
            "{key} escapes its popup: y={b}, height={d}, surface={y}..{}",
            y + h
        );
    }
}

#[test]
fn graph_toolbar_stays_in_its_pane_at_minimum_width_and_large_text() {
    let mut state = DesktopState::default();
    state.load_kb_graph_scene_fixture();
    state.appearance.ui_font_size = 18;
    state.kb_set_split_mode(KbSplitMode::Horizontal);
    let mut rt = Runtime::new(state, view, (1240., 800.), Env::new(true, 1.));
    settle(&mut rt);
    move_divider(&mut rt, -300., 0.);
    let bar = element_rect(&rt, "kb-graph-toolbar-p0").unwrap();
    assert!((bar[2] - 280.).abs() < 1.);
    for control in [
        "search",
        "ghost-toggle",
        "filter-btn",
        "zoom-out",
        "zoom-in",
        "fit",
    ] {
        let [x, y, w, h] = element_rect(&rt, &format!("kb-graph-{control}-p0")).unwrap();
        assert!(
            x >= bar[0] && x + w <= bar[0] + bar[2] + 1. && y + h <= bar[1] + bar[3] + 1.,
            "graph {control} outside {bar:?}: {x}+{w} {y}+{h}"
        );
    }
    rt.click("kb-graph-filter-btn-p0");
    settle(&mut rt);
    assert!(rt.find("kb-graph-filter-popover").is_some());
}

#[test]
fn users_can_move_a_tab_from_more_and_merge_the_last_tab_without_dragging() {
    let mut rt = split(KbSplitMode::Horizontal);
    rt.update(|s, _| s.kb_open_global_graph(1));
    settle(&mut rt);
    let graph = rt.state.kb.focused_tab().unwrap().id.clone();
    for remaining in [2, 1] {
        rt.click("kb-btn-more-p1");
        settle(&mut rt);
        assert!(rt.find("kb-menu-move-p1").is_some());
        rt.click("kb-menu-move-p1");
        settle(&mut rt);
        if remaining == 2 {
            assert!(rt.find("kb-splitter-center").is_some());
            assert_eq!(rt.state.kb.focused_tab().unwrap().id, graph);
        }
    }
    assert!(rt.find("kb-splitter-center").is_none());
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, "kbtab-1");
    assert_eq!(rt.state.kb.panes[0].tab_ids.len(), 3);
}

#[test]
fn a_narrow_pane_exposes_full_tab_names_and_switches_without_horizontal_scrolling() {
    let mut rt = split(KbSplitMode::Horizontal);
    rt.update(|s, _| s.kb_open_global_graph(0));
    settle(&mut rt);
    move_divider(&mut rt, -186., 0.);
    let target = "kb-tab-picker-0";
    assert!(rt.find(target).is_some());
    rt.click(target);
    settle(&mut rt);
    let choice = "kb-tab-choice-p0-kbtab-dataview";
    assert!(rt.find(choice).is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(rt.find(choice).is_none());
    rt.click(target);
    settle(&mut rt);
    rt.click(choice);
    settle(&mut rt);
    assert!(rt.find("kb-dv-table-p0").is_some());
    assert!(rt.find(choice).is_none());
    assert!(rt.find("kb-crumb-p1-kbtab-1").is_some());
    move_divider(&mut rt, 260., 0.);
    assert!(rt.find(target).is_none());
    assert!(rt.find("kb-tab-list-0").is_some());
}

#[test]
fn choosing_a_library_never_leaves_a_different_library_active() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    let first = state.kb.active_kb_id.clone().unwrap();
    let target = state
        .kb
        .kbs
        .iter()
        .find(|kb| kb.id != first)
        .unwrap()
        .id
        .clone();
    let original = state.kb.focused_tab().unwrap().id.clone();
    let tab = state.kb.tab_by_id_mut(&original).unwrap();
    tab.editor.reload_markdown("这篇草稿要保留在原来的知识库");
    tab.dirty = true;
    let mut rt = Runtime::new(state, view, (1360., 860.), Env::new(false, 1.));
    settle(&mut rt);
    let switch = |rt: &mut Desk, kb: &pigcode_protocol::kb::KbId| {
        rt.click("kb-switcher-trigger");
        settle(rt);
        rt.click(&format!("kb-switch-opt-{}", kb.0));
        settle(rt);
        assert_eq!(rt.state.kb.active_kb_id.as_ref(), Some(kb));
    };
    switch(&mut rt, &target);
    assert!(rt.state.kb.focused_tab().is_none());
    assert!(rt.find("kb-inline-title-p0").is_none());
    assert!(rt.find("kb-home-loaded-0").is_some());
    assert!(
        rt.find("kb-tab-p0-kbtab-1").is_some(),
        "the old tab should remain accessible"
    );
    rt.update(|s, _| s.kb_open_data_view(None, 0));
    settle(&mut rt);
    let second = rt.state.kb.focused_tab().unwrap().id.clone();
    switch(&mut rt, &first);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.id, original);
    assert!(tab.dirty && tab.editor.current_raw_markdown().contains("这篇草稿"));
    switch(&mut rt, &target);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, second);
    rt.click(&format!("kb-tab-close-p0-{second}"));
    settle(&mut rt);
    assert!(
        rt.state
            .kb
            .focused_tab()
            .is_none_or(|tab| Some(&tab.kb_id) == rt.state.kb.active_kb_id.as_ref())
    );
}

#[test]
fn navigation_editor_and_inspector_use_one_rule_with_the_same_invisible_grip() {
    for dark in [false, true] {
        let mut state = DesktopState::default();
        state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
        state.kb.inspector.open = true;
        state.kb_set_split_mode(KbSplitMode::Horizontal);
        state.theme_mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        let mut rt = Runtime::new(state, view, (1620., 800.), Env::new(dark, 2.));
        settle(&mut rt);
        let before = [pane(&rt, 0), pane(&rt, 1)];
        let left = element_rect(&rt, "kb-left-pane").unwrap();
        let right = element_rect(&rt, "kb-right-inspector").unwrap();
        let mut colors = Vec::new();
        for (key, a, b) in [
            ("left", left, before[0]),
            ("center", before[0], before[1]),
            ("right", before[1], right),
        ] {
            let gap = b[0] - (a[0] + a[2]);
            assert!(
                (gap - 1.).abs() < 0.05,
                "{key} reserves {gap} layout points"
            );
            let grip = format!("kb-splitter-{key}");
            let line = format!("kb-divider-{key}");
            let bounds = element_rect(&rt, &grip).unwrap();
            assert!((bounds[2] - 9.).abs() < 0.1);
            let (x, y) = rt.find(&grip).unwrap();
            assert!((x - (b[0] - 0.5)).abs() < 0.6);
            let rgba = |rt: &mut Desk| rt.capture_subtree_pixels(&line).unwrap().rgba();
            let idle = rgba(&mut rt);
            rt.pointer_move(x + 3., y);
            settle(&mut rt);
            assert_eq!(rt.cursor(), rune::Cursor::ResizeEw);
            let over = rgba(&mut rt);
            assert_ne!(idle, over);
            rt.pointer_down(x + 3., y);
            settle(&mut rt);
            let down = rgba(&mut rt);
            assert_ne!(over, down);
            rt.pointer_up(x + 3., y);
            rt.pointer_move(10., 100.);
            settle(&mut rt);
            assert_eq!(idle, rgba(&mut rt));
            assert_eq!(before, [pane(&rt, 0), pane(&rt, 1)]);
            colors.push((idle, over, down));
        }
        assert!(colors.windows(2).all(|pair| pair[0] == pair[1]));
    }
}

#[test]
fn side_dividers_drag_step_and_reset_in_the_same_direction_as_the_pointer() {
    let mut rt = split(KbSplitMode::Horizontal);
    rt.click("kb-btn-toggle-inspector");
    settle(&mut rt);
    for (id, key, sign) in [
        ("kb-splitter-left", "kb-left-pane", 1.),
        ("kb-splitter-right", "kb-right-inspector", -1.),
    ] {
        let start = element_rect(&rt, key).unwrap()[2];
        let (x, y) = rt.find(id).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_move(x + 30., y);
        rt.frame(0.);
        rt.cancel_pointer();
        settle(&mut rt);
        assert!((element_rect(&rt, key).unwrap()[2] - start).abs() < 0.6);
        rt.update(|_, tx| tx.focus(id, false));
        settle(&mut rt);
        rt.key(KeyEvent {
            key: Key::Right,
            mods: Mods::default(),
        });
        settle(&mut rt);
        assert!((element_rect(&rt, key).unwrap()[2] - start - sign * 16.).abs() < 1.);
        let (x, y) = rt.find(id).unwrap();
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
        }
        settle(&mut rt);
        assert!((element_rect(&rt, key).unwrap()[2] - start).abs() < 1.);
    }
}

#[test]
fn merging_two_clean_readers_of_one_file_keeps_the_focused_location_and_pin() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, first) = writing::live_note(root.path(), "同一篇.md", &"正文\n\n".repeat(70));
    rt.update(|s, _| {
        s.kb.tab_by_id_mut(&first).unwrap().pinned = true;
        s.kb_set_split_mode(KbSplitMode::Horizontal);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    let second = rt.state.kb.pane_active_tab(1).unwrap().id.clone();
    assert_ne!(first, second);
    rt.update(|s, _| {
        s.kb_focus_pane(1);
        s.kb.pane_active_tab(1)
            .unwrap()
            .editor
            .scroll_y_cell
            .set(124.);
        s.kb_set_split_mode(KbSplitMode::Single);
        assert_eq!(s.kb.panes[0].tab_ids, vec![second.clone()]);
        assert_eq!(s.kb.focused_tab().unwrap().id, second);
        assert_eq!(s.kb.focused_tab().unwrap().editor.scroll_y_cell.get(), 124.);
        assert!(s.kb.focused_tab().unwrap().pinned);
        assert!(s.kb.tab_by_id(&first).is_none());
        assert!(!s.kb.session.can_reopen());
    });
}

#[test]
fn merging_panes_never_drops_unsaved_edits_or_an_undo_history() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, first) = writing::live_note(root.path(), "写作.md", "行首");
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Horizontal));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    let second = rt.state.kb.pane_active_tab(1).unwrap().id.clone();
    rt.update(|s, tx| {
        let block = s.kb.tab_by_id(&first).unwrap().editor.doc.blocks()[0].id;
        s.kb_editor_focus_block_from_doc(0, &first, block, 6, 6, tx);
    });
    settle(&mut rt);
    rt.paste("继续写");
    settle(&mut rt);
    rt.update(|s, _| {
        assert!(s.kb.tab_by_id(&first).unwrap().dirty);
        s.kb_focus_pane(1);
        s.kb_set_split_mode(KbSplitMode::Single);
        assert_eq!(s.kb.panes[0].tab_ids.len(), 2);
        assert!(
            s.kb.tab_by_id(&first)
                .unwrap()
                .editor
                .active_edit
                .text
                .contains("继续写")
        );
        assert_eq!(s.kb.focused_tab().unwrap().id, second);
    });
}

#[test]
fn merged_task_pages_keep_different_filters_but_identical_lists_only_appear_once() {
    use crate::ui::kb::tasks::Filter;
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, _) = writing::live_note(root.path(), "计划.md", "- [ ] 发布验证\n- [x] 复查");
    let mut special = String::new();
    rt.update(|s, tx| {
        s.kb_open_tasks(0);
        s.kb_other_pane(0);
        s.kb_focus_pane(1);
        s.kb_apply_task_filter(Filter::Overdue, "path:收件箱/", tx);
        special = s.kb.focused_tab().unwrap().id.clone();
        s.kb_set_split_mode(KbSplitMode::Single);
    });
    settle(&mut rt);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("标签页 逾期 · 收件箱")
    );
    rt.update(|s, tx| {
        s.kb_open_tasks(0);
        s.kb_apply_task_filter(Filter::Overdue, "path:收件箱/", tx);
        assert_eq!(s.kb.focused_tab().unwrap().id, special);
        s.kb_other_pane(0);
        s.kb_open_tasks(1);
        s.kb_set_split_mode(KbSplitMode::Single);
        assert_eq!(s.kb.tabs.iter().filter(|t| t.tasks.is_some()).count(), 2);
    });
}

fn editing_note(mode: KbSplitMode) -> Desk {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.inspector.open = true;
    s.kb.inspector.tab = KbInspectorTab::Outline;
    s.kb.split_mode = mode;
    let text=(0..200).map(|i|format!("## 第 {i} 节\n\n{}","检查这份长文的阅读位置，在另一侧打开笔记并且调整宽度时应该仍能看到原来的段落。\n\n".repeat(24))).collect::<String>();
    let ed = &mut s.kb.tab_by_id_mut("kbtab-1").unwrap().editor;
    ed.reload_markdown(&text);
    ed.frontmatter_expanded = false;
    let mut rt = Runtime::new(s, view, (1360., 860.), Env::new(false, 1.));
    settle(&mut rt);
    rt.update(|s, tx| s.kb_jump_to_heading(198, tx));
    settle(&mut rt);
    rt
}

#[test]
fn long_reading_place_survives_split_reflow_and_inspector_changes() {
    let mut rt = editing_note(KbSplitMode::Single);
    let check = |rt: &Desk| {
        let ed = &rt.state.kb.tab_by_id("kbtab-1").unwrap().editor;
        let index = ed.doc.heading_indices()[198];
        let bid = ed.doc.blocks()[index].id;
        let y = ed.block_rects.get(&bid).map(|r| r[1] - ed.viewport_rect[1]);
        assert!(
            ed.visible_block_range.contains(&index),
            "the reading location should still be on screen"
        );
        assert!(
            y.is_some_and(|dy| (-2.0..96.).contains(&dy)),
            "unexpected heading position {y:?}"
        );
        assert!(!ed.is_cross_block_selection());
    };
    check(&rt);
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Horizontal));
    settle(&mut rt);
    check(&rt);
    move_divider(&mut rt, -78., 0.);
    check(&rt);
    rt.click("kb-btn-toggle-inspector");
    settle(&mut rt);
    check(&rt);
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Vertical));
    settle(&mut rt);
    check(&rt);
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Single));
    settle(&mut rt);
    check(&rt);
}

#[test]
fn dragging_a_divider_through_an_editor_does_not_select_or_replace_text() {
    let mut rt = editing_note(KbSplitMode::Horizontal);
    let initial = rt.state.kb.tab_by_id("kbtab-1").unwrap().editor.selection;
    let (x, y) = rt.find("kb-splitter-center").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x - 94., y + 88.);
    rt.frame(0.016);
    rt.pointer_move(x - 145., y + 102.);
    rt.frame(0.016);
    rt.pointer_up(x - 145., y + 102.);
    settle(&mut rt);
    let ed = &rt.state.kb.tab_by_id("kbtab-1").unwrap().editor;
    assert_eq!(ed.selection, initial);
    assert!(!ed.is_cross_block_selection());
}

#[test]
fn editing_a_note_never_mounts_a_hidden_file_preview() {
    let mut rt = editing_note(KbSplitMode::Single);
    assert!(rt.find("kb-workspace-root").is_some());
    let hidden = rt
        .elements()
        .into_iter()
        .filter_map(|el| el.key)
        .filter(|k| {
            matches!(k.as_str(), "work-sidebar" | "right-workbench") || k.starts_with("wb-files-")
        })
        .collect::<Vec<_>>();
    assert!(hidden.is_empty(), "hidden file controls {hidden:?}");
    let selected = rt.state.kb.focused_tab().unwrap().id.clone();
    rt.update(|s, _| {
        s.nav = PrimaryNav::Home;
        s.workbench.open = true;
        s.sidebar_open = true;
    });
    settle(&mut rt);
    for key in ["work-sidebar", "right-workbench"] {
        assert!(element_rect(&rt, key).is_some(), "restore {key}");
    }
    rt.update(|s, _| s.nav = PrimaryNav::KnowledgeBase);
    settle(&mut rt);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, selected);
    assert!(rt.state.workbench.open && rt.state.sidebar_open);
}

#[test]
fn real_text_drag_in_both_active_and_inactive_rows_still_selects_the_intended_range() {
    for (origin, from, to) in [("input", 9901, 9903), ("text", 9903, 9905)] {
        let mut rt = editing_note(KbSplitMode::Single);
        let start = element_rect(&rt, &format!("kb-p0-kbtab-1-{origin}-{from}")).unwrap();
        let end = element_rect(&rt, &format!("kb-p0-kbtab-1-text-{to}")).unwrap();
        let (x, y) = (start[0] + 8., start[1] + start[3] / 2.);
        let (x1, y1) = (end[0] + 45., end[1] + end[3] / 2.);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(0.016);
        rt.pointer_move(x1, y1);
        rt.frame(0.016);
        rt.pointer_up(x1, y1);
        settle(&mut rt);
        let ed = &rt.state.kb.tab_by_id("kbtab-1").unwrap().editor;
        let selected = ed.selection.expect("text selection");
        assert_eq!(selected.anchor.block_id.0, from);
        assert_eq!(selected.focus.block_id.0, to);
        assert!(ed.is_cross_block_selection());
    }
}

#[test]
fn find_and_replace_remain_in_their_own_split_pane_after_resizing() {
    let mut rt = split(KbSplitMode::Horizontal);
    let other = rt.state.kb.pane_active_tab(0).unwrap().id.clone();
    assert!(rt.find("kb-btn-find-p1").is_some());
    rt.click("kb-btn-find-p1");
    settle(&mut rt);
    rt.paste("记录");
    settle(&mut rt);
    rt.click("kb-find-replace-1");
    settle(&mut rt);
    rt.paste("笔记");
    settle(&mut rt);
    move_divider(&mut rt, 136., 0.);
    assert_eq!(rt.state.kb.pane_active_tab(0).unwrap().id, other);
    assert_eq!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .find
            .query
            .text,
        "记录"
    );
    let bounds = pane(&rt, 1);
    for key in [
        "kb-find-replace-1",
        "kb-find-line-jump-1",
        "kb-find-clear-1",
        "kb-replace-input-1",
        "kb-replace-all-1",
    ] {
        let rect = element_rect(&rt, key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            rect[0] >= bounds[0] - 0.5 && rect[0] + rect[2] <= bounds[0] + bounds[2] + 0.5,
            "{key} {rect:?} outside {bounds:?}"
        );
    }
    move_divider(&mut rt, -300., 0.);
    assert!(rt.find("kb-save-status-1").is_some());
    assert!(rt.find("kb-replace-input-1").is_some());
    assert!(rt.find("kb-replace-input-0").is_none());
}

#[test]
fn search_actions_do_not_shift_the_text_or_overlap_in_a_minimal_split() {
    let mut rt = split(KbSplitMode::Horizontal);
    let id = rt.state.kb.panes[1].active_tab_id.clone().unwrap();
    let raw = format!(
        "# 写作\n{}\n收尾命中\n{}",
        "记录与命中\n".repeat(4967),
        "后续命中\n".repeat(5030)
    );
    rt.update(|s, tx| {
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        tab.editor.reload_markdown(&raw);
        let bid = tab.editor.doc.blocks()[4969].id;
        s.kb_editor_focus_block_from_doc(1, &id, bid, 0, 0, tx);
        tx.scroll_key_to(crate::ui::kb::editor::block_row_key(1, &id, bid), 60.);
    });
    settle(&mut rt);
    move_divider(&mut rt, 500., 0.);
    let bounds = pane(&rt, 1);
    assert!(bounds[2] < 350., "{bounds:?}");
    rt.click("kb-btn-find-p1");
    settle(&mut rt);
    let bar = |rt: &Desk| element_rect(rt, "kb-find-bar-1").unwrap();
    let height = bar(&rt)[3];
    rt.paste("命中");
    settle(&mut rt);
    rt.click("kb-find-next-1");
    settle(&mut rt);
    assert_eq!(height, bar(&rt)[3]);
    let mut boxes = Vec::new();
    for action in [
        "field",
        "previous",
        "next",
        "clear",
        "close",
        "heading",
        "section",
        "replace",
        "line-jump",
        "resume",
        "edit",
        "compare",
        "list",
        "counter",
    ] {
        let key = format!("kb-find-{action}-1");
        let rect = element_rect(&rt, &key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            rect[0] >= bounds[0] - 0.5 && rect[0] + rect[2] <= bounds[0] + bounds[2] + 0.5,
            "{key} outside {bounds:?}, {rect:?}"
        );
        if action == "field" {
            assert!(rect[2] >= 75., "input is too narrow: {rect:?} / {bounds:?}");
        }
        if action == "counter" {
            assert!(rect[2] >= 58., "result count too short: {rect:?}");
        }
        for (prev, r) in &boxes {
            let r: &[f32; 4] = r;
            assert!(
                r[0] + r[2] <= rect[0] + 0.5
                    || r[1] + r[3] <= rect[1] + 0.5
                    || rect[0] + rect[2] <= r[0] + 0.5
                    || rect[1] + rect[3] <= r[1] + 0.5,
                "{key} {rect:?} overlaps {prev} {r:?}"
            );
        }
        boxes.push((key, rect));
    }
    rt.click("kb-find-edit-1");
    settle(&mut rt);
    rt.ime(rune::Ime::Commit("确认".into()));
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw.replacen("后续命中", "后续命中确认", 1)
    );
}

#[test]
fn finding_in_a_short_vertical_split_keeps_the_current_line_in_view() {
    let mut rt = split(KbSplitMode::Vertical);
    let id = rt.state.kb.panes[1].active_tab_id.clone().unwrap();
    let raw = "# 修订\n这段请审阅\n".repeat(100);
    rt.update(|s, tx| {
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        tab.editor.reload_markdown(&raw);
        let bid = tab.editor.doc.blocks()[1].id;
        s.kb_editor_focus_block_from_doc(1, &id, bid, 0, 0, tx);
    });
    settle(&mut rt);
    move_divider(&mut rt, 0., 700.);
    let bottom = pane(&rt, 1);
    assert!(bottom[3] < 210., "{bottom:?}");
    rt.click("kb-btn-find-p1");
    settle(&mut rt);
    rt.paste("审阅");
    settle(&mut rt);
    rt.click("kb-find-list-1");
    settle(&mut rt);
    let viewport = format!("kb-p1-{id}-viewport");
    let usable = |rt: &Desk| {
        let v = element_rect(rt, &viewport).unwrap();
        let inner = pane(rt, 1);
        assert!(
            v[3] >= 32. && v[1] + v[3] <= inner[1] + inner[3] + 1.,
            "no room for the article: {v:?} in {inner:?}"
        );
    };
    usable(&rt);
    assert!(rt.find("kb-find-hit-1-0").is_some());
    rt.click("kb-find-replace-1");
    settle(&mut rt);
    usable(&rt);
    rt.paste("复核");
    settle(&mut rt);
    rt.click("kb-replace-all-1");
    settle(&mut rt);
    assert!(rt.find("kb-replace-confirm-1").is_some());
    usable(&rt);
    rt.click("kb-replace-cancel-1");
    settle(&mut rt);
    move_divider(&mut rt, 0., -300.);
    assert!(element_rect(&rt, "kb-find-results-1").is_some_and(|r| r[3] >= 126.));
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        raw
    );
}
