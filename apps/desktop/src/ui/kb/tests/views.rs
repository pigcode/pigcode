use super::writing::live_note;
use super::*;
use pigcode_protocol::kb::{KbDataView, KbViewLayout, KbViewQueryResult};

fn view_result(s: &DesktopState) -> Option<&KbViewQueryResult> {
    let dv = s.kb.focused_tab()?.data_view.as_ref()?;
    if dv.loading {
        return None;
    }
    dv.result.as_ref()
}

#[test]
fn live_library_reads_past_five_hundred_notes_and_transient_filter_stays_local() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..506 {
        std::fs::write(
            dir.path().join(format!("笔记-{i:04}.md")),
            format!("---\ntags: [跨页/组{i}]\n---\n正文 {i}"),
        )
        .unwrap();
    }
    let (_profile, mut rt, _) = live_note(dir.path(), "起始.md", "一");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    rt.update(|s, _| s.kb_open_data_view(None, 0));
    assert!(poll_until(&mut rt, Duration::from_secs(15), |s| {
        view_result(s).is_some()
    }));
    let rows = view_result(&rt.state).unwrap();
    assert_eq!(rows.total_count, 507);
    assert_eq!(rows.rows.len(), 507, "all pages must be accessible");
    assert_eq!(rows.groups.iter().map(|g| g.rows.len()).sum::<usize>(), 507);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s.kb.caches
        [&kb]
        .note_summaries
        .len()
        == 507));
    let tab = rt.state.kb.focused_tab().unwrap().id.clone();
    rt.update(|s, _| {
        let dv =
            s.kb.tab_by_id_mut(&tab)
                .unwrap()
                .data_view
                .as_mut()
                .unwrap();
        dv.filter_text.replace_text("笔记-0002");
        s.kb_data_view_toggle_sort(&tab, "$title");
    });
    assert!(poll_until(&mut rt, Duration::from_secs(15), |s| {
        view_result(s).is_some()
    }));
    rt.update(|s, _| {
        let dv =
            s.kb.tab_by_id_mut(&tab)
                .unwrap()
                .data_view
                .as_mut()
                .unwrap();
        assert!(dv.view.filter.is_none());
        dv.filter_text.replace_text("");
    });
    assert_eq!(view_result(&rt.state).unwrap().rows.len(), 507);
}

#[test]
fn creating_a_saved_view_opens_the_actual_definition_without_waiting_for_a_list_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) = live_note(dir.path(), "一.md", "一");
    rt.update(|s, _| {
        s.kb_open_create_view_modal();
        s.kb.view_create_draft.name.replace_text("发布追踪");
        s.kb.view_create_draft.layout = KbViewLayout::Board;
        s.kb.view_create_draft.group_by.replace_text("$folder");
        s.kb_submit_create_view();
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| {
        view_result(s).is_some()
    }));
    let view: &KbDataView = &rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .data_view
        .as_ref()
        .unwrap()
        .view;
    assert_eq!(view.name, "发布追踪");
    assert_eq!(view.layout, KbViewLayout::Board);
    assert_eq!(view.group_by.as_deref(), Some("$folder"));
    assert_ne!(view.slug, "__all__");
}

#[test]
fn deleting_a_view_is_scoped_to_the_originating_tab() {
    let mut s = DesktopState::default();
    s.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    let original = s.kb.focused_tab().unwrap();
    let a = original.kb_id.clone();
    let view = original.data_view.as_ref().unwrap().view.clone();
    let id = original.id.clone();
    let b = s.kb.kbs.iter().find(|kb| kb.id != a).unwrap().id.clone();
    for kb in [&a, &b] {
        s.kb.caches.entry(kb.clone()).or_default().views = vec![view.clone()];
    }
    s.kb_select_active(b.clone());
    s.kb_delete_data_view(&view.slug, Some(&id));
    let toast = s.toast_message.as_deref().unwrap();
    assert!(
        toast.contains(&view.name) && !toast.contains(&view.slug) && toast.contains("笔记"),
        "{toast}"
    );
    assert!(s.kb.caches[&a].views.is_empty());
    assert_eq!(s.kb.caches[&b].views, vec![view]);
}

#[test]
fn narrow_board_titles_cannot_push_move_controls_outside_their_cards() {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Board);
    let mut rt = Runtime::new(state, view, (960., 620.), Env::new(true, 1.));
    rt.frame(0.);
    let board = element_rect(&rt, "kb-dv-board-p0").unwrap();
    let last = element_rect(&rt, "kb-dv-board-col-p0-2").unwrap();
    assert!(
        last[0] + last[2] <= board[0] + board[2] + 1.,
        "board {board:?}, last {last:?}"
    );
    let elements = rt.elements();
    let mut count = 0;
    for item in elements.iter() {
        let Some(path) = item
            .key
            .as_deref()
            .and_then(|s| s.strip_prefix("kb-dv-board-move-p0-"))
        else {
            continue;
        };
        let card = element_rect(&rt, &format!("kb-dv-board-card-p0-{path}")).unwrap();
        let btn = item.rect;
        assert!(
            btn[0] + btn[2] <= card[0] + card[2] + 1. && btn[2] >= 20.,
            "{path} card {card:?} button {btn:?}"
        );
        count += 1;
    }
    assert!(count >= 3, "tested {count} controls");
}

#[test]
fn narrow_split_with_both_sidebars_keeps_editors_inside_window() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    state.kb_set_split_mode(KbSplitMode::Horizontal);
    state.kb.left_width = 380.;
    state.kb.inspector.width = 440.;
    state.kb.inspector.open = true;
    let mut rt = Runtime::new(state, view, (960., 620.), Env::new(true, 1.));
    for _ in 0..3 {
        rt.frame(0.);
    }
    let side = element_rect(&rt, "kb-right-inspector").unwrap();
    assert!(side[0] + side[2] <= 960., "{side:?}");
    let a = element_rect(&rt, "kb-center-pane-0").unwrap();
    let b = element_rect(&rt, "kb-center-pane-1").unwrap();
    assert!(
        a[2] >= 300. && b[2] >= 300. && b[1] > a[1],
        "panes {a:?} {b:?}"
    );
    assert!(b[1] + b[3] <= 620.);
    assert_eq!(
        rt.state.kb.split_mode,
        KbSplitMode::Horizontal,
        "do not discard the preferred layout"
    );
}

#[test]
fn empty_pane_displays_the_selected_library_and_local_starting_points() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    state.kb.panes = Default::default();
    state.kb.tabs.clear();
    let mut rt = Runtime::new(state, view, (960., 620.), Env::new(true, 1.));
    rt.frame(0.);
    assert!(rt.find("kb-home-search-0").is_some());
    assert!(rt.find("kb-empty-new-note-0").is_some());
    assert!(rt.find("kb-home-list-0").is_some());
    let app = rt.state.kb.active_kb().unwrap();
    for note in rt.state.kb.caches[&app.id].note_summaries.iter().take(3) {
        assert!(
            rt.find(&format!("kb-home-item-0-{}", note.rel_path))
                .is_some()
        );
    }
}

#[test]
fn keyword_filter_counts_visible_rows_and_can_be_dismissed_and_cleared() {
    for layout in [KbViewLayout::Table, KbViewLayout::Board, KbViewLayout::Card] {
        let mut state = DesktopState::default();
        state.load_kb_dataview_scene_fixture(layout);
        let current = state.kb.focused_tab().unwrap();
        let expected = current.data_view.as_ref().unwrap().result.as_ref().unwrap();
        let keyword = expected.rows[0].note.rel_path.clone();
        let label = format!("1 / {} 篇", expected.total_count);
        let tab = current.id.clone();
        let mut rt = Runtime::new(state, view, (1360., 860.), Env::new(true, 1.));
        rt.frame(0.);
        rt.click("kb-dv-filter-btn-p0");
        rt.frame(0.);
        rt.click("kb-dv-filter-text-input");
        rt.paste(&keyword);
        rt.frame(0.);
        assert!(
            rt.elements()
                .iter()
                .any(|it| it.text.as_deref() == Some(&label)),
            "{layout:?} must show {label}"
        );
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.);
        assert!(rt.find("kb-dv-filter-text-input").is_none());
        assert_eq!(
            rt.state
                .kb
                .tab_by_id(&tab)
                .unwrap()
                .data_view
                .as_ref()
                .unwrap()
                .filter_text
                .text,
            keyword
        );
        rt.click("kb-dv-filter-btn-p0");
        rt.frame(0.);
        rt.click("kb-dv-filter-clear");
        rt.frame(0.);
        assert!(
            rt.state
                .kb
                .tab_by_id(&tab)
                .unwrap()
                .data_view
                .as_ref()
                .unwrap()
                .filter_text
                .text
                .is_empty()
        );
        rt.click("kb-dv-filter-text-input");
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        rt.frame(0.);
        assert!(rt.find("kb-dv-filter-text-input").is_none());
        rt.click("kb-dv-sort-btn-p0");
        rt.frame(0.);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.);
        assert!(
            !rt.state
                .kb
                .tab_by_id(&tab)
                .unwrap()
                .data_view
                .as_ref()
                .unwrap()
                .sort_popover_open
        );
    }
}

#[test]
fn deleting_saved_views_requires_confirmation_and_escape_resets_it() {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    let original = state.kb.focused_tab().unwrap().id.clone();
    let mut rt = Runtime::new(state, view, (1360., 860.), Env::new(true, 1.));
    rt.frame(0.);
    rt.click("kb-dv-filter-btn-p0");
    rt.frame(0.);
    assert!(rt.find("kb-dv-filter-popover").is_some());
    assert!(rt.find("kb-dv-delete-view-btn").is_none());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.);
    for attempt in 0..3 {
        rt.click("kb-btn-more-p0");
        rt.frame(0.);
        assert!(rt.find("kb-dv-delete-view-confirm").is_none());
        rt.click("kb-dv-delete-view-btn");
        rt.frame(0.);
        assert!(rt.state.kb.tab_by_id(&original).is_some());
        assert!(rt.find("kb-dv-delete-view-confirm").is_some());
        if attempt == 1 {
            rt.key(KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            });
            rt.frame(0.);
            assert!(rt.state.kb.tab_by_id(&original).is_some());
            if rt.find("kb-dv-delete-view-cancel").is_some() {
                rt.click("kb-dv-delete-view-cancel");
                rt.frame(0.);
            }
            assert!(rt.find("kb-dv-delete-view-confirm").is_none());
        } else if attempt == 0 {
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            });
            rt.frame(0.);
            assert!(
                rt.find("kb-dv-delete-view-confirm").is_none(),
                "Esc closes confirmation"
            );
        }
    }
    rt.click("kb-dv-delete-view-confirm");
    rt.frame(0.);
    assert!(rt.state.kb.tab_by_id(&original).is_none());
}

fn open_editable_table(
    root: &std::path::Path,
) -> (tempfile::TempDir, Runtime<DesktopState>, String) {
    let (profile, mut rt, _) = live_note(
        root,
        "验收.md",
        "---\nowner: 小林\nstatus: 初稿\n---\n正文必须保留",
    );
    rt.update(|s, _| s.kb_open_data_view(None, 0));
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some()
    }));
    let tab = rt.state.kb.focused_tab().unwrap().id.clone();
    let id = rt.state.kb.focused_tab().unwrap().kb_id.clone();
    rt.update(|s, _| {
        s.kb.caches.get_mut(&id).unwrap().note_types.clear();
        let view = &mut s
            .kb
            .tab_by_id_mut(&tab)
            .unwrap()
            .data_view
            .as_mut()
            .unwrap()
            .view;
        view.columns = vec!["$title".into(), "owner".into(), "status".into()];
        s.kb_data_view_requery(&tab);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some()
    }));
    (profile, rt, tab)
}

fn edit_cell(rt: &mut Runtime<DesktopState>, key: &str, text: &str) {
    rt.click(&format!("kb-dv-cell-验收.md-{key}"));
    rt.frame(0.);
    assert!(
        rt.find(&format!("kb-dv-cell-input-验收.md-{key}"))
            .is_some()
    );
    rt.key(KeyEvent {
        key: Key::Command('a'),
        mods: Mods {
            cmd: true,
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    rt.paste(text);
    rt.frame(0.);
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .editing_cell
            .as_ref()
            .unwrap()
            .edit
            .text,
        text
    );
}

#[test]
fn table_blur_persists_without_clobbering_the_next_cell_and_close_waits_for_ack() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, tab) = open_editable_table(dir.path());
    let file = dir.path().join("验收.md");
    edit_cell(&mut rt, "owner", "小雨");
    edit_cell(&mut rt, "status", "待审核");
    assert!(poll_until(&mut rt, Duration::from_secs(3), |_| {
        std::fs::read_to_string(&file).unwrap().contains("小雨")
    }));
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .editing_cell
            .as_ref()
            .unwrap()
            .edit
            .text,
        "待审核"
    );
    rt.update(|s, _| s.kb_close_tab(0, &tab));
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| s
        .kb
        .tab_by_id(&tab)
        .is_none()));
    let data = std::fs::read_to_string(&file).unwrap();
    assert!(
        data.contains("小雨") && data.contains("待审核") && data.contains("正文必须保留"),
        "{data}"
    );
}

#[test]
fn fast_table_edits_preserve_the_order_of_two_updates_to_one_note() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) = open_editable_table(dir.path());
    edit_cell(&mut rt, "owner", "小赵");
    edit_cell(&mut rt, "status", "已校验");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.);
    assert!(poll_until(&mut rt, Duration::from_secs(4), |s| {
        view_result(s).is_some_and(|r| {
            r.rows.first().is_some_and(|row| {
                row.values.get("owner") == Some(&Value::from("小赵"))
                    && row.values.get("status") == Some(&Value::from("已校验"))
            })
        }) && std::fs::read_to_string(dir.path().join("验收.md"))
            .unwrap()
            .contains("已校验")
    }));
    let data = std::fs::read_to_string(dir.path().join("验收.md")).unwrap();
    assert!(
        data.contains("小赵") && data.contains("已校验") && data.contains("正文必须保留"),
        "{data}"
    );
}

#[test]
fn failed_table_save_is_visible_and_blocks_close_until_explicit_discard() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, tab) = open_editable_table(dir.path());
    let file = dir.path().join("验收.md");
    edit_cell(&mut rt, "owner", "暂存草稿");
    let new_text = "---\nowner: 另一位编辑者\n---\n外部内容";
    std::fs::write(&file, new_text).unwrap();
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.);
    assert!(poll_until(&mut rt, Duration::from_secs(4), |s| s
        .kb
        .tab_by_id(&tab)
        .is_some_and(|t| t.save_error.is_some())));
    assert!(rt.find("kb-view-retry-write-0").is_some());
    assert!(rt.find("kb-view-copy-write-0").is_some());
    rt.update(|s, _| s.kb_close_tab(0, &tab));
    assert!(rt.state.kb.tab_by_id(&tab).is_some());
    rt.click("kb-view-discard-write-0");
    rt.frame(0.);
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s)
            .is_some_and(|r| r.rows[0].values.get("owner") == Some(&Value::from("另一位编辑者")))
    }));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), new_text);
}

#[test]
fn startup_distinguishes_loading_failed_and_truly_empty_registry() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::HostId;
    let host = HostId("local".into());
    let s = DesktopState {
        nav: PrimaryNav::KnowledgeBase,
        live_mode: true,
        local_host_id: Some(host.clone()),
        ..Default::default()
    };
    let mut rt = Runtime::new(s, view, (960., 620.), Env::new(true, 1.));
    rt.frame(0.);
    assert!(rt.find("kb-home-loading-0").is_some());
    assert!(rt.find("kb-empty-register-kb").is_none());
    rt.update(|s, _| {
        s.apply_bridge_event(BridgeEvent::KbListFailed {
            host_id: host.clone(),
            error: "连接中断".into(),
        })
    });
    rt.frame(0.);
    assert!(rt.find("kb-home-retry-0").is_some());
    rt.update(|s, _| {
        s.apply_bridge_event(BridgeEvent::KbListLoaded {
            host_id: host,
            kbs: Vec::new(),
        })
    });
    rt.frame(0.);
    assert!(rt.find("kb-empty-register-kb").is_some());
    assert!(rt.find("kb-home-loading-0").is_none());
}

#[test]
fn sidebar_index_refresh_starts_a_real_reconciliation_and_updates_visible_views() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) = open_editable_table(dir.path());
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    std::fs::write(dir.path().join("新到.md"), "刷新目录").unwrap();
    rt.click("kb-left-more-btn");
    rt.frame(0.);
    rt.click("kb-menu-refresh");
    rt.frame(0.);
    assert!(rt.state.kb.caches[&kb].reindexing);
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| {
        let cache = &s.kb.caches[&kb];
        !cache.reindexing
            && cache.total_notes == 2
            && cache.note_summaries.len() == 2
            && view_result(s).is_some_and(|v| v.rows.iter().any(|r| r.note.rel_path == "新到.md"))
    }));
}

#[test]
fn board_drag_updates_only_the_dropped_note_and_cancellation_never_writes() {
    let dir = tempfile::tempdir().unwrap();
    let first = "---\nstatus: 初稿\npriority: 2\n---\n保留正文";
    let second = "---\nstatus: 审核\n---\n目标不能被修改";
    let path = dir.path().join("文案.md");
    let target = dir.path().join("测试.md");
    std::fs::write(&target, second).unwrap();
    let (_p, mut rt, _) = live_note(dir.path(), "文案.md", first);
    rt.update(|s, _| s.kb_open_data_view(None, 0));
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some()
    }));
    let id = rt.state.kb.focused_tab().unwrap().id.clone();
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        tab.data_view.as_mut().unwrap().view.group_by = Some("status".into());
        s.kb_data_view_set_layout(&id, KbViewLayout::Board);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some_and(|r| r.groups.len() == 2)
    }));
    let (x, y) = rt.find("kb-dv-board-open-p0-文案.md").unwrap();
    let (dx, dy) = rt.find("kb-dv-board-open-p0-测试.md").unwrap();
    for pass in 0..5 {
        rt.pointer_down(x, y);
        rt.pointer_move(x + (dx - x) * 0.25, y);
        rt.frame(0.);
        rt.pointer_move(dx, dy);
        rt.frame(0.);
        assert!(
            rt.find("kb-board-drag-preview-0").is_some(),
            "visible feedback over another card"
        );
        if pass == 0 {
            rt.cancel_pointer();
        } else if pass == 1 {
            rt.pointer_move(60., 64.);
            rt.pointer_up(60., 64.);
        } else if pass == 2 {
            rt.pointer_move(x, y);
            rt.pointer_up(x, y);
        } else if pass == 3 {
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            });
            rt.frame(0.);
            assert!(
                rt.find("kb-board-drag-preview-0").is_none(),
                "escape cancels the gesture"
            );
            rt.pointer_up(dx, dy);
        } else {
            rt.pointer_up(dx, dy);
        }
        rt.frame(0.);
        assert!(rt.find("kb-board-drag-preview-0").is_none());
        assert_eq!(rt.state.kb.focused_tab().unwrap().id, id);
        if pass < 4 {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
            assert!(
                rt.state
                    .kb
                    .focused_tab()
                    .unwrap()
                    .save_in_flight_seq
                    .is_none()
            );
        }
    }
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some_and(|r| {
            r.groups
                .iter()
                .any(|g| g.key.as_deref() == Some("审核") && g.rows.len() == 2)
        })
    }));
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("审核") && written.contains("priority: 2") && written.contains("保留正文")
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), second);
}

#[test]
fn unclassified_board_group_represents_no_value_and_folder_move_targets_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("待整理");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("草稿.md"), "保留文件内容").unwrap();
    let (_profile, mut rt, _) = live_note(dir.path(), "首页.md", "指向 [[待整理/草稿]]。");
    rt.update(|s, _| s.kb_open_data_view(None, 0));
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some()
    }));
    let id = rt.state.kb.focused_tab().unwrap().id.clone();
    rt.update(|s, _| {
        let dv = s.kb.tab_by_id_mut(&id).unwrap().data_view.as_mut().unwrap();
        dv.view.group_by = Some("$folder".into());
        s.kb_data_view_set_layout(&id, KbViewLayout::Board);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some_and(|r| r.groups.len() == 2)
    }));
    let root = view_result(&rt.state)
        .unwrap()
        .groups
        .iter()
        .position(|g| g.key.is_none() && g.label == "根目录")
        .expect("root column must not be a literal folder name");
    rt.click("kb-dv-board-move-p0-待整理/草稿.md");
    rt.frame(0.);
    rt.click(&format!("kb-dv-board-move-opt-{root}"));
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some_and(|r| r.rows.iter().any(|row| row.note.rel_path == "草稿.md"))
    }));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("草稿.md")).unwrap(),
        "保留文件内容"
    );
    assert!(!dir.path().join("(uncategorized)").exists());
}

#[test]
fn board_new_note_follows_type_folder_template_and_focuses_a_unique_title() {
    let root = tempfile::tempdir().unwrap();
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/knowledge-base/.pigcode-kb");
    let meta = root.path().join(".pigcode-kb");
    for path in [
        "manifest.json",
        "types/task.json",
        "templates/task.md",
        "views/release-board.json",
    ] {
        let dest = meta.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::copy(example.join(path), dest).unwrap();
    }
    let folder = root.path().join("任务");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("未命名.md"), "已有内容").unwrap();
    let (_profile, mut rt, _) = live_note(root.path(), "首页.md", "从这里开始");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| {
        let c = &s.kb.caches[&kb];
        c.note_types.len() == 1 && c.views.len() == 1 && c.total_notes == 2
    }));
    rt.update(|s, _| s.kb_open_data_view(Some("release-board".into()), 0));
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        view_result(s).is_some()
    }));
    rt.click("kb-dv-new-note-p0");
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.note_type.as_deref() == Some("task"))));
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.rel_path, "任务/未命名 2.md");
    assert_eq!(tab.properties.get("status"), Some(&Value::from("todo")));
    assert_eq!(tab.properties.get("priority"), Some(&Value::from(2)));
    assert!(tab.tags.iter().any(|tag| tag == "发布/检查"));
    assert_eq!(tab.inline_title_edit.selected(), "未命名 2");
    let data = std::fs::read_to_string(folder.join("未命名 2.md")).unwrap();
    assert!(data.contains("要解决的问题") && !data.contains("{{date}}"));
    assert_eq!(
        std::fs::read_to_string(folder.join("未命名.md")).unwrap(),
        "已有内容"
    );
}

#[test]
fn saved_layout_survives_reopening_but_a_keyword_never_becomes_a_view_definition() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) = live_note(dir.path(), "一.md", "内容");
    rt.update(|s, _| {
        s.kb_open_create_view_modal();
        s.kb.view_create_draft.name.replace_text("验收看板");
        s.kb.view_create_draft.layout = KbViewLayout::Table;
        s.kb_submit_create_view();
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| {
        view_result(s).is_some()
    }));
    let tab = rt.state.kb.focused_tab().unwrap();
    let id = tab.id.clone();
    let kb = tab.kb_id.clone();
    let original = tab.data_view.as_ref().unwrap().view.clone();
    let path = dir
        .path()
        .join(format!(".pigcode-kb/views/{}.json", original.slug));
    assert!(rt.find("kb-dv-save-view-p0").is_none());
    rt.click("kb-dv-layout-1");
    rt.frame(0.);
    assert!(rt.find("kb-dv-save-view-p0").is_some());
    rt.click("kb-dv-reset-view-p0");
    rt.frame(0.);
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .view,
        original
    );
    rt.update(|s, _| {
        s.kb_data_view_set_layout(&id, KbViewLayout::Board);
        s.kb_data_view_toggle_sort(&id, "$title");
        s.kb.tab_by_id_mut(&id)
            .unwrap()
            .data_view
            .as_mut()
            .unwrap()
            .filter_text
            .replace_text("本次临时关键词");
    });
    rt.frame(0.);
    rt.click("kb-dv-save-view-p0");
    rt.update(|s, _| s.kb_close_tab(0, &id));
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .tab_by_id(&id)
        .is_none()
        && s.kb.caches[&kb].views.iter().any(|v| v.slug
            == original.slug
            && v.layout == KbViewLayout::Board)));
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("本次临时关键词"));
    rt.update(|s, _| s.kb_open_data_view(Some(original.slug.clone()), 0));
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| {
        view_result(s).is_some()
    }));
    let view = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .data_view
        .as_ref()
        .unwrap();
    assert_eq!(view.view.layout, KbViewLayout::Board);
    assert_eq!(view.view.sort[0].field, "$title");
    assert_eq!(view.result.as_ref().unwrap().rows.len(), 1);
    assert!(view.filter_text.text.is_empty());
    assert!(rt.find("kb-dv-save-view-p0").is_none());
}

#[test]
fn a_visible_keyword_can_be_cleared_without_resetting_the_saved_type_filter() {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Board);
    let mut rt = Runtime::new(state, view, (1200., 760.), Env::new(false, 1.));
    rt.frame(0.);
    rt.click("kb-dv-filter-btn-p0");
    rt.frame(0.);
    rt.click("kb-dv-filter-text-input");
    rt.paste("核心架构组");
    rt.frame(0.);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.);
    let key = "kb-dv-keyword-p0";
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(key)
        && e.label.as_deref().is_some_and(|l| l.contains("核心架构组"))));
    rt.click(key);
    rt.frame(0.);
    let dv = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .data_view
        .as_ref()
        .unwrap();
    assert!(dv.filter_text.text.is_empty());
    assert_eq!(dv.view.source.note_types, ["adr"]);
    assert!(rt.find(key).is_none());
    assert!(rt.find("kb-dv-filter-popover").is_none());
}

#[test]
fn sorting_uses_view_fields_and_tracks_direction_even_in_a_board() {
    let mut state = DesktopState::default();
    state.load_kb_dataview_scene_fixture(KbViewLayout::Board);
    let mut rt = Runtime::new(state, view, (1140., 720.), Env::new(false, 1.));
    rt.frame(0.);
    for ascending in [true, false] {
        rt.click("kb-dv-sort-btn-p0");
        rt.frame(0.);
        assert!(rt.elements().iter().any(|item| {
            item.key.as_deref() == Some("kb-dv-sort-owner")
                && item
                    .label
                    .as_deref()
                    .is_some_and(|label| label.contains("负责人"))
        }));
        rt.click("kb-dv-sort-owner");
        rt.frame(0.);
        assert!(rt.find("kb-dv-sort-popover").is_none());
        let sort = &rt
            .state
            .kb
            .focused_tab()
            .unwrap()
            .data_view
            .as_ref()
            .unwrap()
            .view
            .sort[0];
        assert_eq!(sort.field, "owner");
        assert_eq!(
            sort.dir == pigcode_protocol::kb::KbSortDirection::Asc,
            ascending
        );
    }
}
