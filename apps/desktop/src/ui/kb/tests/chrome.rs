use super::*;
use crate::ui::kb::state::{KbTabKind, KbTabState};
use pigcode_protocol::kb::KbViewLayout;

fn board(dark: bool) -> Runtime<DesktopState> {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Board);
    state.theme_mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let mut rt = Runtime::new(state, view, (1240., 780.), Env::new(dark, 1.));
    settle(&mut rt);
    rt
}

fn settle(rt: &mut Runtime<DesktopState>) {
    for _ in 0..3 {
        rt.frame(0.1);
    }
    rt.settle_all();
    rt.frame(0.);
}

#[test]
fn inactive_tabs_reveal_the_close_control_without_shifting_titles_or_dimming_the_active_tab() {
    for dark in [false, true] {
        let mut rt = board(dark);
        let key = "kb-tab-p0-kbtab-1";
        let active = "kb-tab-p0-kbtab-dataview";
        let close = "kb-tab-close-p0-kbtab-1";
        let alpha = |rt: &Runtime<DesktopState>, key: &str| {
            rt.elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap()
                .opacity
        };
        let before = element_rect(&rt, key).unwrap();
        let active_rect = element_rect(&rt, active).unwrap();
        let pill = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
            .clone();
        assert!(
            pill.radius >= 6. && before[3] <= 28.,
            "inset tabs, got {before:?} radius={}",
            pill.radius
        );
        assert!(alpha(&rt, close) < 0.05, "inactive close visible at rest");
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert!(alpha(&rt, close) > 0.95, "hover must reveal close");
        assert_eq!(element_rect(&rt, key).unwrap(), before);
        assert_eq!(element_rect(&rt, active).unwrap(), active_rect);
        assert_eq!(rt.state.kb.focused_tab().unwrap().id, "kbtab-dataview");
        rt.click(close);
        settle(&mut rt);
        assert!(rt.state.kb.tab_by_id("kbtab-1").is_none());
        assert_eq!(rt.state.kb.focused_tab().unwrap().id, "kbtab-dataview");
    }
}

#[test]
fn selected_tabs_stay_visible_after_overflow_switches() {
    let mut rt = board(false);
    rt.update(|s, _| {
        let tab = s.kb.focused_tab().unwrap();
        let (host, kb) = (tab.host_id.clone(), tab.kb_id.clone());
        for i in 0..12 {
            let id = format!("overflow-{i}");
            let tab = KbTabState::new_global_graph(
                id.clone(),
                host.clone(),
                kb.clone(),
                "跨知识库的产品研发进展与每周回顾",
            );
            s.kb.tabs.push(tab);
            s.kb.panes[0].tab_ids.push(id);
        }
    });
    for id in ["overflow-11", "kbtab-1", "overflow-8"] {
        rt.update(|s, _| s.kb_select_tab(0, id));
        settle(&mut rt);
        let (strip, _) = rt.presented("kb-tab-strip-0").unwrap();
        let (tab, _) = rt.presented(&format!("kb-tab-p0-{id}")).unwrap();
        let (close, _) = rt.presented(&format!("kb-tab-close-p0-{id}")).unwrap();
        assert!(
            tab[0] >= strip[0] - 0.5 && tab[0] + tab[2] <= strip[0] + strip[2] + 0.5,
            "{tab:?} outside {strip:?}"
        );
        assert!(close[0] + close[2] <= tab[0] + tab[2] + 0.5);
    }
}

#[test]
fn pinned_tabs_keep_their_pin_when_hovered() {
    let mut rt = board(true);
    rt.update(|s, _| s.kb_toggle_pin_tab(0, "kbtab-1"));
    settle(&mut rt);
    let (x, y) = rt.find("kb-tab-p0-kbtab-1").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(rt.find("kb-tab-close-p0-kbtab-1").is_none());
    rt.click("kb-tab-pin-p0-kbtab-1");
    settle(&mut rt);
    assert!(!rt.state.kb.tab_by_id("kbtab-1").unwrap().pinned);
}

// The theme's hover color is already translucent. Sample the rendered fill
// (over transparency) away from glyphs and rounded corners, so accidentally
// replacing its alpha with e.g. 0.55 fails in both themes.
fn tab_fill_alpha(rt: &mut Runtime<DesktopState>, key: &str) -> u8 {
    let pixels = rt.capture_subtree_pixels(key).unwrap();
    pixels
        .with_rgba(|width, _, rgba| rgba[((width * 2 + width / 2) * 4 + 3) as usize])
        .unwrap()
}

#[test]
fn hover_is_subtle_and_selected_tabs_keep_their_background() {
    for dark in [false, true] {
        let mut rt = board(dark);
        let key = "kb-tab-p0-kbtab-1";
        let current = "kb-tab-p0-kbtab-dataview";
        let at_rest = tab_fill_alpha(&mut rt, current);
        assert_eq!(tab_fill_alpha(&mut rt, key), 0);
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_move(x, y);
        settle(&mut rt);
        let hover = tab_fill_alpha(&mut rt, key);
        assert!(
            (4..=25).contains(&hover),
            "dark={dark}, hover alpha={hover}/255"
        );
        let (x, y) = rt.find(current).unwrap();
        rt.pointer_move(x, y);
        settle(&mut rt);
        assert_eq!(tab_fill_alpha(&mut rt, current), at_rest);
        assert_eq!(tab_fill_alpha(&mut rt, key), 0);
    }
}

#[test]
fn navigation_reacts_to_index_and_library_changes_after_reusing_collapsed_sections() {
    use pigcode_protocol::kb::KbTaskListResult;
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.sidebar_bookmarks_open = false;
    s.kb.sidebar_tags_open = false;
    s.kb.sidebar_views_open = false;
    s.kb.sidebar_trash_open = false;
    let mut rt = Runtime::new(s, view, (1240., 800.), Env::new(false, 1.));
    settle(&mut rt);
    let count = |rt: &Runtime<DesktopState>, n: &str| {
        rt.elements().iter().any(|e| e.text.as_deref() == Some(n))
    };
    for (name, remaining) in [("实验室", 237), ("产品草案", 154)] {
        rt.update(|s, _| {
            let id = s.kb.active_kb_id.clone().unwrap();
            s.kb.kbs.iter_mut().find(|k| k.id == id).unwrap().name = name.into();
            s.kb.caches.get_mut(&id).unwrap().task_overview = Some(KbTaskListResult {
                kb_id: id.clone(),
                due_today: None,
                overdue: None,
                items: Vec::new(),
                remaining,
                total: remaining,
                next_offset: None,
            });
        });
        settle(&mut rt);
        let label = format!("切换知识库：{name}");
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.label.as_deref() == Some(label.as_str()))
        );
        assert!(count(&rt, &remaining.to_string()));
    }
    assert!(!count(&rt, "237"));
    for _ in 0..2 {
        rt.click("kb-section-views");
        settle(&mut rt);
        assert!(rt.find("kb-view-item-all").is_some());
        rt.click("kb-section-views");
        settle(&mut rt);
        assert!(rt.find("kb-view-item-all").is_none());
    }
    rt.click("kb-left-more-btn");
    settle(&mut rt);
    assert!(rt.find("kb-menu-new-folder").is_some());
}

#[test]
fn collapsed_tags_open_a_scoped_search_without_mutating_the_note() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    state.kb.quick_switcher.scope_all_kbs = true;
    let mut rt = Runtime::new(state, view, (1240., 780.), Env::new(false, 1.));
    settle(&mut rt);
    let id = rt.state.kb.focused_tab().unwrap().id.clone();
    let tag = "kb-prop-tag-p0-架构/知识库";
    assert!(rt.find(tag).is_some());
    rt.click(tag);
    settle(&mut rt);
    let q = &rt.state.kb.quick_switcher;
    assert!(q.open && !q.scope_all_kbs);
    assert_eq!(q.query.text, "#架构/知识库");
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.id, id);
    assert!(!tab.dirty);
}

#[test]
fn home_shortcuts_open_the_requested_view() {
    for (key, slug) in [
        ("kb-home-view-0-arch-decisions", Some("arch-decisions")),
        ("kb-home-all-0", None),
    ] {
        let mut rt = board(false);
        rt.update(|s, _| {
            s.kb.tabs.clear();
            s.kb.panes = Default::default();
        });
        settle(&mut rt);
        assert!(rt.find(key).is_some(), "missing {key}");
        rt.click(key);
        settle(&mut rt);
        assert_eq!(
            rt.state.kb.focused_tab().unwrap().kind,
            KbTabKind::DataView {
                slug: slug.map(str::to_owned)
            }
        );
    }
}

#[test]
fn card_grid_and_toolbar_adapt_to_large_text_and_narrow_panes() {
    for (width, inspector, split, columns) in [
        (960., true, false, 1),
        (960., false, false, 2),
        (1240., false, false, 3),
        (1600., false, false, 4),
        (1160., false, true, 1),
    ] {
        let mut state = DesktopState::default();
        state.load_kb_dataview_scene_fixture(KbViewLayout::Card);
        state.appearance.ui_font_size = 18;
        state.kb.inspector.open = inspector;
        if split {
            state.kb_set_split_mode(KbSplitMode::Horizontal);
        }
        let mut rt = Runtime::new(state, view, (width, 780.), Env::new(false, 1.));
        settle(&mut rt);
        let rect = |key: &str| element_rect(&rt, key).unwrap_or_else(|| panic!("missing {key}"));
        let pane = rect("kb-dataview-p0");
        let first = rect("kb-dv-card-row-p0-0");
        let elements = rt.elements();
        let keys: Vec<_> = elements
            .iter()
            .filter_map(|e| e.key.as_deref())
            .filter(|k| k.starts_with("kb-dv-card-p0-"))
            .collect();
        let count = keys
            .iter()
            .filter(|&&key| (rect(key)[1] - first[1]).abs() < 1.)
            .count();
        assert_eq!(count, columns, "width {width}, pane {pane:?}");
        for key in keys.into_iter().chain([
            "kb-dv-layout-0",
            "kb-dv-new-note-p0",
            "kb-dv-sort-btn-p0",
            "kb-dv-filter-btn-p0",
        ]) {
            let [x, _, w, _] = rect(key);
            assert!(
                x >= pane[0] - 1. && x + w <= pane[0] + pane[2] + 1.,
                "{key} {x}+{w} outside {pane:?}"
            );
        }
    }
}

#[test]
fn backlink_preview_preserves_prose_and_shows_the_authored_link_labels() {
    use crate::ui::kb::chrome::excerpt;
    assert_eq!(
        excerpt("看 [[任务/清单]] 和 [[复盘/记录|原因]]，见 [说明](guides/a.md)。"),
        "看 清单 和 原因，见 说明。"
    );
    assert_eq!(excerpt("含有未闭合的 [[标签"), "含有未闭合的 [[标签");
    assert_eq!(excerpt("- [ ] 完成 [[清单]] ^t0"), "☐ 完成 清单");
    assert_eq!(excerpt("- [X] 已完成"), "☑ 已完成");
}

#[test]
fn more_menu_tracks_the_open_page_and_never_offers_to_delete_all_notes() {
    let mut rt = board(false);
    rt.update(|s, _| s.kb_open_data_view(None, 0));
    settle(&mut rt);
    rt.click("kb-btn-more-p0");
    settle(&mut rt);
    assert!(rt.find("kb-menu-refresh-view-p0").is_some());
    assert!(rt.find("kb-menu-add-prop-p0").is_none());
    assert!(rt.find("kb-dv-delete-view-btn").is_none());
    rt.click("kb-menu-pin-p0");
    settle(&mut rt);
    assert!(rt.state.kb.focused_tab().unwrap().pinned);
    assert!(rt.state.kb.pane_more_menu_open.is_none());
    rt.click("kb-tab-p0-kbtab-1");
    settle(&mut rt);
    rt.click("kb-btn-more-p0");
    settle(&mut rt);
    assert!(rt.find("kb-menu-add-prop-p0").is_some());
    assert!(rt.find("kb-menu-refresh-view-p0").is_none());
    rt.click("kb-menu-find-p0");
    settle(&mut rt);
    assert!(rt.state.kb.focused_tab().unwrap().editor.find.open);
    assert!(rt.state.kb.pane_more_menu_open.is_none());
}

#[test]
fn changing_panes_reflows_the_content_without_an_overlapping_old_frame() {
    let mut rt = board(false);
    rt.click("kb-dv-layout-1");
    settle(&mut rt);
    for toggle in [
        "kb-btn-split-toggle",
        "kb-btn-split-toggle",
        "kb-btn-toggle-inspector",
        "kb-inspector-close",
    ] {
        rt.click(toggle);
        rt.frame(0.);
        rt.frame(0.05);
        let key = "kb-dv-card-row-p0-0";
        let (presented, alpha) = rt.presented(key).unwrap();
        let layout = element_rect(&rt, key).unwrap();
        assert!(
            (presented[2] - layout[2]).abs() < 1. && alpha > 0.98,
            "{toggle} shows {presented:?} at {alpha} instead of {layout:?}"
        );
        settle(&mut rt);
    }
}

#[test]
fn tag_previews_skip_empty_and_duplicate_yaml_values() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    let tab = state.kb.pane_active_tab_mut(0).unwrap();
    tab.properties.insert(
        "tags".into(),
        serde_json::json!(["", "发布", "#发布", "复盘"]),
    );
    let mut rt = Runtime::new(state, view, (1240., 780.), Env::new(false, 1.));
    settle(&mut rt);
    for id in ["kb-prop-tag-p0-发布", "kb-prop-tag-p0-复盘"] {
        assert_eq!(
            rt.elements()
                .iter()
                .filter(|e| e.key.as_deref() == Some(id))
                .count(),
            1,
            "{id}"
        );
    }
}

#[test]
fn table_shares_column_widths_and_keeps_the_last_column_visible() {
    for (size, all) in [(960., false), (1040., false), (1180., true), (1460., true)] {
        let mut state = DesktopState::default();
        state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
        let dv = state
            .kb
            .pane_active_tab_mut(0)
            .unwrap()
            .data_view
            .as_mut()
            .unwrap();
        let table = dv.result.as_mut().unwrap();
        if all {
            table.columns.insert(1, "type".into());
            table.columns.insert(5, "$folder".into());
        }
        let path = table.rows[0].note.rel_path.clone();
        let mut rt = Runtime::new(state, view, (size, 760.), Env::new(false, 1.));
        settle(&mut rt);
        let rect = |key: &str| element_rect(&rt, key).unwrap();
        let pane = rect("kb-dataview-p0");
        let header = rect("kb-dv-th-p0-$title");
        let title = rect(&format!("kb-dv-cell-title-{path}"));
        let last = rect("kb-dv-th-p0-$updated_at");
        assert!(
            (header[2] - title[2]).abs() < 1.,
            "title {title:?}, header {header:?}"
        );
        assert!(header[2] >= 164., "insufficient title width {header:?}");
        assert!(
            last[0] + last[2] <= pane[0] + pane[2],
            "last column {last:?}, title {title:?}, pane {pane:?}"
        );
    }
}

#[test]
fn matching_rows_in_split_tables_anchor_their_own_controls() {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    state.kb_set_split_mode(KbSplitMode::Horizontal);
    let dv = state
        .kb
        .pane_active_tab(0)
        .unwrap()
        .data_view
        .clone()
        .unwrap();
    let path = dv.result.as_ref().unwrap().rows[0].note.rel_path.clone();
    state.kb_open_data_view(Some(dv.view.slug.clone()), 1);
    state.kb.pane_active_tab_mut(1).unwrap().data_view = Some(dv);
    let mut rt = Runtime::new(state, view, (1680., 900.), Env::new(false, 1.));
    settle(&mut rt);
    let key = format!("kb-dv-cell-p1-sel-{path}-status");
    let pane = element_rect(&rt, "kb-dataview-p1").unwrap();
    let cell = element_rect(&rt, &key).unwrap();
    assert!(cell[0] > pane[0]);
    rt.click(&key);
    settle(&mut rt);
    let picker = |pane| {
        rt.state
            .kb
            .pane_active_tab(pane)
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .select_popover
            .as_ref()
    };
    assert!(picker(0).is_none());
    assert_eq!(picker(1).unwrap().anchor_key, key);
    let choices = element_rect(&rt, "kb-dv-select-cell-popover").unwrap();
    assert!(choices[0] > pane[0], "menu {choices:?} outside {pane:?}");
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    rt.click(&format!("kb-dv-cell-p1-{path}-owner"));
    settle(&mut rt);
    assert!(
        rt.find(&format!("kb-dv-cell-p1-input-{path}-owner"))
            .is_some()
    );
    assert!(rt.find(&format!("kb-dv-cell-{path}-owner")).is_some());
}

#[test]
fn a_library_without_templates_does_not_offer_a_template_submission_dead_end() {
    let mut rt = board(false);
    rt.update(|s, _| {
        let id = s.kb.active_kb_id.clone().unwrap();
        s.kb.caches.get_mut(&id).unwrap().templates.clear();
    });
    rt.click("kb-left-more-btn");
    settle(&mut rt);
    assert!(rt.find("kb-menu-apply-template").is_none());
    assert!(rt.find("kb-menu-new-folder").is_some());
    assert!(rt.find("kb-menu-import").is_some());
}

#[test]
fn a_large_folder_mounts_only_visible_rows_and_reveals_a_selected_note_offscreen() {
    use pigcode_protocol::kb::{KbTreeNode, KbTreeNodeKind};
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    let kb = s.kb.active_kb().unwrap().clone();
    let folder = "资料";
    let mut tree = s.kb.caches[&kb.id].tree[0].clone();
    tree.kind = KbTreeNodeKind::Folder;
    tree.name = folder.into();
    tree.rel_path = folder.into();
    tree.children = (0..2000)
        .map(|i| KbTreeNode {
            content_sha256: None,
            kind: KbTreeNodeKind::Note,
            name: format!("笔记{i}.md"),
            rel_path: format!("资料/笔记{i}.md"),
            note_key: Some(format!("n{i}")),
            note_id: None,
            title: None,
            note_type: None,
            mime_type: None,
            byte_size: None,
            updated_at: None,
            children: vec![],
        })
        .collect();
    s.kb_apply_bridge_event(crate::host_bridge::BridgeEvent::KbTreeLoaded {
        kb_id: kb.id.clone(),
        root: vec![tree],
        total_notes: 2000,
    });
    let mut rt = Runtime::new(s, view, (1270., 720.), Env::new(false, 1.));
    settle(&mut rt);
    let dir = "kb-tree-dir-资料";
    if rt.find("kb-tree-note-资料/笔记0.md").is_none() {
        rt.click(dir);
        settle(&mut rt);
    }
    let count = |rt: &Runtime<DesktopState>| {
        rt.elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_ref()
                    .is_some_and(|k| k.starts_with("kb-tree-note-"))
            })
            .count()
    };
    assert!(rt.find("kb-tree-note-资料/笔记0.md").is_some());
    assert!(count(&rt) < 80, "mounted {} rows", count(&rt));
    rt.click(dir);
    settle(&mut rt);
    assert_eq!(count(&rt), 0);
    let last = "资料/笔记1999.md";
    rt.update(|s, _| {
        let id = s.kb.focused_tab().unwrap().id.clone();
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        tab.rel_path = last.into();
        s.kb_select_tab(0, &id);
    });
    settle(&mut rt);
    let rect = element_rect(&rt, "kb-tree-note-资料/笔记1999.md").expect("selected note mounted");
    let left = element_rect(&rt, "kb-tree-scroll").unwrap();
    assert!(
        rect[1] >= left[1] - 1. && rect[1] + rect[3] <= left[1] + left[3] + 1.,
        "{rect:?} in {left:?}"
    );
    assert!(count(&rt) < 80);
}

#[test]
fn an_earlier_settings_ack_does_not_overwrite_subsequent_input_or_move_the_caret() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(true);
    let mut kb = s.kb.active_kb().unwrap().clone();
    kb.name = "计划".into();
    s.kb.draft.settings_name.replace_text("计划");
    s.kb.draft.settings_desc.replace_text("正在编辑的简介");
    s.kb.draft.settings_desc.anchor = 3;
    s.kb.draft.settings_desc.focus = 3;
    s.kb.draft.settings_desc.focused = true;
    s.kb.draft.manifest_inbox_dir.replace_text("稍后处理");
    s.kb_apply_bridge_event(crate::host_bridge::BridgeEvent::KbMutated {
        host_id: kb.host_id.clone(),
        kb: kb.clone(),
        select_kb: false,
        toast: "已保存".into(),
    });
    assert_eq!(s.kb.draft.settings_desc.text, "正在编辑的简介");
    assert_eq!(s.kb.draft.settings_desc.focus, 3);
    assert_eq!(s.kb.draft.manifest_inbox_dir.text, "稍后处理");
    let other = s.kb.kbs.iter().find(|k| k.id != kb.id).unwrap().clone();
    s.kb_select_active(other.id);
    assert_eq!(s.kb.draft.settings_desc.text, other.description);
}

#[test]
fn a_clipped_tab_bar_has_a_picker_without_disabling_the_tab_strip() {
    let mut rt = board(false);
    assert!(rt.find("kb-tab-picker-0").is_none());
    rt.update(|s, _| {
        let tab = s.kb.focused_tab().unwrap();
        let (host, kb) = (tab.host_id.clone(), tab.kb_id.clone());
        for i in 0..12 {
            let id = format!("extra-{i}");
            let tab = KbTabState::new_global_graph(
                id.clone(),
                host.clone(),
                kb.clone(),
                &format!("线路验收记录 {i}"),
            );
            s.kb.tabs.push(tab);
            s.kb.panes[0].tab_ids.push(id);
        }
    });
    settle(&mut rt);
    assert!(rt.find("kb-tab-list-0").is_some());
    let button = "kb-tab-picker-0";
    assert!(
        rt.find(button).is_some(),
        "wide screen still clips the title strip"
    );
    rt.click(button);
    settle(&mut rt);
    let choice = "kb-tab-choice-p0-extra-0";
    assert!(rt.find(choice).is_some());
    rt.click(choice);
    settle(&mut rt);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, "extra-0");
    assert!(rt.find("kb-tab-choices-0").is_none());
    assert!(rt.find("kb-tab-list-0").is_some());
    rt.update(|s, _| {
        for i in 0..12 {
            s.kb_close_tab(0, &format!("extra-{i}"));
        }
    });
    settle(&mut rt);
    assert!(rt.find(button).is_none());
}

#[test]
fn reused_note_tabs_follow_renames_status_updates_and_selection() {
    let mut rt = board(false);
    let id = "kbtab-1";
    let item = "kb-tab-p0-kbtab-1";
    let title = "kb-tab-title-p0-kbtab-1";
    let close = "kb-tab-close-p0-kbtab-1";
    // The file name can change while another tab remains selected.
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(id).unwrap();
        assert_eq!(tab.kind, KbTabKind::Note);
        tab.rel_path = "交接/晚班.md".into();
        tab.title = "晚班".into();
        tab.dirty = false;
        tab.autosave = None;
        tab.save_error = None;
        tab.pinned = false;
    });
    settle(&mut rt);
    let label = |rt: &Runtime<DesktopState>| {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(title))
            .unwrap()
            .text
            .clone()
    };
    assert_eq!(label(&rt).as_deref(), Some("晚班"));
    let clean = element_rect(&rt, item).unwrap();
    rt.update(|s, _| s.kb_mark_tab_dirty(id));
    settle(&mut rt);
    assert!(element_rect(&rt, item).unwrap()[2] > clean[2]);
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(id).unwrap();
        tab.rel_path = "交接/早班.md".into();
        tab.title = "早班".into();
        tab.dirty = false;
        tab.autosave = None;
    });
    settle(&mut rt);
    assert_eq!(label(&rt).as_deref(), Some("早班"));
    assert_eq!(element_rect(&rt, item).unwrap()[2], clean[2]);
    rt.click(item);
    settle(&mut rt);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, id);
    assert!(rt.find(close).is_some());
    rt.click(close);
    settle(&mut rt);
    assert!(rt.state.kb.tab_by_id(id).is_none());
}
