use super::*;

type Desk = Runtime<DesktopState>;

fn settle(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.08);
    rt.settle_all();
    rt.frame(0.);
}

fn key(rt: &mut Desk, key: Key, shift: bool) {
    rt.key(KeyEvent {
        key,
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            shift,
            ..Default::default()
        },
    });
    settle(rt);
}

fn assert_open(rt: &mut Desk, pane: usize, path: &str) {
    assert!(
        poll_until(rt, Duration::from_secs(6), |s| s
            .kb
            .pane_active_tab(pane)
            .is_some_and(|t| t.rel_path == path)),
        "{path} missing from pane {pane}"
    );
    settle(rt);
}

fn notes() -> (tempfile::TempDir, tempfile::TempDir, Desk, String) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("手册")).unwrap();
    std::fs::write(
        root.path().join("手册/检查.md"),
        "# 检查\n\n## 离线\n\n需要复核的正文。",
    )
    .unwrap();
    std::fs::write(root.path().join("记录.md"), "这是另一篇记录。").unwrap();
    let (profile, mut rt, id) = writing::live_note(
        root.path(),
        "起点.md",
        "原稿\n\n查看 [[手册/检查#离线|操作清单]]",
    );
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .active_kb_id
        .as_ref()
        .and_then(|id| s.kb.caches.get(id))
        .is_some_and(|c| c.tree_loaded && c.note_summaries.len() == 3)));
    settle(&mut rt);
    (root, profile, rt, id)
}

#[test]
fn quick_search_opens_beside_without_replacing_the_source_or_seeding_a_random_note() {
    let (_root, _profile, mut rt, id) = notes();
    key(&mut rt, Key::Command('o'), false);
    rt.paste("检查");
    settle(&mut rt);
    assert!(rt.find("kb-qs-beside-0").is_some());
    key(&mut rt, Key::Enter, false);
    assert_open(&mut rt, 1, "手册/检查.md");
    assert_eq!(
        rt.state.kb.panes[0].active_tab_id.as_deref(),
        Some(id.as_str())
    );
    assert_eq!(rt.state.kb.panes[1].tab_ids.len(), 1);
    assert!(!rt.state.kb.quick_switcher.open);
    rt.update(|s, _| s.kb_select_tab(0, &id));
    key(&mut rt, Key::Command('o'), false);
    rt.paste("检查");
    settle(&mut rt);
    assert!(
        rt.state.kb.quick_switcher.open,
        "search can be opened again immediately from a split"
    );
    rt.click("kb-qs-beside-0");
    settle(&mut rt);
    assert_open(&mut rt, 1, "手册/检查.md");
    assert_eq!(rt.state.kb.tabs.len(), 2);
    assert_eq!(rt.state.kb.active_pane, 1);
}

#[test]
fn tree_context_action_can_target_either_pane_and_never_moves_other_tabs() {
    let (_root, _profile, mut rt, id) = notes();
    let open = |rt: &mut Desk, path: &str| {
        let (x, y) = rt.find(&format!("kb-tree-note-{path}")).unwrap();
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(rt);
        let menu = rt.elements();
        let key = menu
            .iter()
            .find(|entry| entry.label.as_deref() == Some("在另一侧打开"))
            .and_then(|entry| entry.key.as_deref())
            .expect("tree context entry");
        rt.click(key);
        settle(rt);
    };
    open(&mut rt, "记录.md");
    assert_open(&mut rt, 1, "记录.md");
    assert_eq!(rt.state.kb.panes[0].tab_ids, std::slice::from_ref(&id));
    rt.update(|s, _| s.kb_set_split_mode(KbSplitMode::Vertical));
    settle(&mut rt);
    open(&mut rt, "手册/检查.md");
    assert_open(&mut rt, 0, "手册/检查.md");
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Vertical);
    assert!(rt.state.kb.tab_by_id(&id).is_some());
    assert_eq!(rt.state.kb.panes[1].tab_ids.len(), 1);
}

#[test]
fn opening_a_link_beside_resolves_the_heading_from_the_source_even_with_the_tree_hidden() {
    let (_root, _profile, mut rt, id) = notes();
    rt.update(|s, _| s.toggle_sidebar());
    settle(&mut rt);
    let (x, y) = rt.find("手册/检查#离线").unwrap();
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(&mut rt);
    let items = rt.elements();
    let key = items
        .iter()
        .find(|e| e.label.as_deref() == Some("在另一侧打开"))
        .and_then(|e| e.key.as_deref())
        .expect("link context action");
    rt.click(key);
    assert_open(&mut rt, 1, "手册/检查.md");
    assert_eq!(rt.state.kb.panes[0].active_tab_id.as_ref(), Some(&id));
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
}
#[test]
fn back_and_forward_are_pane_local_and_a_new_destination_discards_only_forward() {
    let mut s = DesktopState::default();
    s.load_kb_dataview_scene_fixture(pigcode_protocol::kb::KbViewLayout::Table);
    s.kb_set_split_mode(KbSplitMode::Horizontal);
    let mut rt = Runtime::new(s, view, (1600., 860.), Env::new(false, 1.));
    settle(&mut rt);
    rt.update(|s, _| s.kb_open_global_graph(1));
    settle(&mut rt);
    let graph = rt.state.kb.focused_tab().unwrap().id.clone();
    let get = |r: &Desk| r.state.kb.focused_tab().unwrap().id.clone();
    assert!(rt.find("kb-nav-back-p1").is_some());
    rt.click("kb-nav-back-p1");
    settle(&mut rt);
    assert_eq!(get(&rt), "kbtab-1");
    assert_eq!(rt.state.kb.pane_active_tab(0).unwrap().id, "kbtab-dataview");
    key(&mut rt, Key::Command(']'), false);
    assert_eq!(get(&rt), graph);
    key(&mut rt, Key::Command('['), false);
    assert_eq!(get(&rt), "kbtab-1");
    rt.update(|s, _| s.kb_open_data_view(None, 1));
    settle(&mut rt);
    let last = get(&rt);
    key(&mut rt, Key::Command(']'), false);
    assert_eq!(get(&rt), last);
    key(&mut rt, Key::Command('['), false);
    assert_eq!(get(&rt), "kbtab-1");
    rt.click("kb-nav-forward-p1");
    settle(&mut rt);
    assert_eq!(get(&rt), last);
}

#[test]
fn history_returns_to_the_reading_position_and_does_not_revive_a_closed_tab() {
    let root = tempfile::tempdir().unwrap();
    let body = (0..160)
        .map(|n| format!("## 章节 {n}\n\n校对文字 {n}\n\n"))
        .collect::<String>();
    let (_profile, mut rt, id) = writing::live_note(root.path(), "长文.md", &body);
    let focused_y = |rt: &Desk| {
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .scroll_y_cell
            .get()
    };
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant(format!("kb-p0-{id}-viewport"), 0., 920.));
    settle(&mut rt);
    assert!(
        (focused_y(&rt) - 920.).abs() < 2.,
        "setup y {}",
        focused_y(&rt)
    );
    rt.update(|s, tx| {
        s.kb_open_global_graph(0);
        tx.focus("kb-workspace-root", false);
    });
    settle(&mut rt);
    key(&mut rt, Key::Command('['), false);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, id);
    assert!(
        (focused_y(&rt) - 920.).abs() < 2.,
        "returned y {}",
        focused_y(&rt)
    );
    key(&mut rt, Key::Command(']'), false);
    key(&mut rt, Key::Command('w'), false);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, id);
    assert!(rt.find("kb-nav-forward-p0").is_none());
}

#[test]
fn outline_is_read_only_while_reading_and_jumps_are_part_of_the_pane_history() {
    let root = tempfile::tempdir().unwrap();
    let body = (1..=42)
        .map(|n| format!("## 第 {n} 节\n\n段落 {n}\n\n"))
        .collect::<String>();
    let (_profile, mut rt, id) = writing::live_note(root.path(), "章节.md", &body);
    rt.update(|s, tx| {
        s.kb_editor_set_view_mode(0, &id, ViewMode::Reading, tx);
        s.kb.inspector.open = true;
        s.kb.inspector.tab = KbInspectorTab::Outline;
    });
    settle(&mut rt);
    let y = |rt: &Desk| {
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .scroll_y_cell
            .get()
    };
    assert!(rt.find("kb-outline-up-1").is_none());
    rt.update(|s, tx| s.kb_reorder_heading(1, true, tx));
    assert!(!rt.state.kb.focused_tab().unwrap().dirty);
    rt.click("kb-outline-jump-7");
    settle(&mut rt);
    assert!(rt.find(&format!("kb-outline-current-{id}-7")).is_some());
    let first = y(&rt);
    assert!(first > 540.);
    rt.click("kb-outline-jump-16");
    settle(&mut rt);
    let second = y(&rt);
    assert!(second > first + 550.);
    rt.click("kb-nav-back-p0");
    settle(&mut rt);
    assert!((y(&rt) - first).abs() < 24., "{} vs {}", y(&rt), first);
    rt.click("kb-nav-forward-p0");
    settle(&mut rt);
    assert!((y(&rt) - second).abs() < 24.);
    rt.update(|s, tx| s.kb_editor_set_view_mode(0, &id, ViewMode::LivePreview, tx));
    settle(&mut rt);
    // Move controls are mounted on hover or keyboard focus.
    let (x, y) = rt.find("kb-outline-jump-1").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert!(rt.find("kb-outline-up-1").is_some());
}

#[test]
fn repeated_backlinks_share_one_source_and_keep_each_distinct_context_accessible() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.inspector.open = true;
    s.kb.inspector.tab = KbInspectorTab::Backlinks;
    let first = s.kb.inspector.backlinks[0].clone();
    let mut second = first.clone();
    second.context_snippet = Some("有用的另一段原文".into());
    second.line_no = Some(50);
    s.kb.inspector.backlinks = vec![first.clone(), first, second];
    let mut rt = Runtime::new(s, view, (1440., 800.), Env::new(false, 1.));
    settle(&mut rt);
    assert!(rt.find("kb-backlink-item-0").is_some());
    assert!(rt.find("kb-backlink-item-1").is_none());
    assert!(rt.find("kb-backlink-item-2").is_none());
    assert!(rt.find("kb-backlink-expand-0").is_some());
    rt.click("kb-backlink-expand-0");
    settle(&mut rt);
    assert!(rt.find("kb-backlink-preview-2").is_some());
    assert!(rt.find("kb-backlink-preview-1").is_none());
    rt.click("kb-backlink-expand-0");
    settle(&mut rt);
    assert!(rt.find("kb-backlink-preview-2").is_none());
}

#[test]
fn repeated_outgoing_links_collapse_without_hiding_different_headings() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.inspector.open = true;
    s.kb.inspector.tab = KbInspectorTab::Outlinks;
    let item = s.kb.inspector.outlinks[0].clone();
    let mut heading = item.clone();
    heading.subpath = Some("校对章节".into());
    s.kb.inspector.outlinks = vec![item.clone(), item, heading];
    let mut rt = Runtime::new(s, view, (1360., 760.), Env::new(false, 1.));
    settle(&mut rt);
    assert!(rt.find("kb-outlink-item-0").is_some());
    assert!(rt.find("kb-outlink-item-1").is_none());
    assert!(rt.find("kb-outlink-item-2").is_some());
}

#[test]
fn graph_search_cycles_matches_reveals_nodes_and_opens_beside_without_losing_the_graph() {
    let (root, _p, mut rt, _) = notes();
    rt.click("kb-section-graph");
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .focused_tab()
        .and_then(|t| t.graph.as_ref())
        .and_then(|g| g.result.as_ref())
        .is_some()));
    settle(&mut rt);
    let graph = rt.state.kb.focused_tab().unwrap().id.clone();
    key(&mut rt, Key::Command('f'), false);
    assert_eq!(rt.presented_focus_key(), Some("kb-graph-search-p0"));
    rt.paste(".md");
    settle(&mut rt);
    assert!(rt.find("kb-graph-result-p0").is_some());
    let first = rt
        .state
        .kb
        .focused_tab()
        .unwrap()
        .graph
        .as_ref()
        .unwrap()
        .pan;
    rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert_ne!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .graph
            .as_ref()
            .unwrap()
            .pan,
        first
    );
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(rt.find("kb-graph-result-p0").is_none());
    rt.paste("没有此节点");
    settle(&mut rt);
    assert!(rt.find("kb-graph-no-hit-p0").is_some());
    rt.click("kb-graph-search-clear-p0");
    settle(&mut rt);
    rt.paste("手册/检查");
    settle(&mut rt);
    assert!(rt.find("kb-graph-result-p0").is_some());
    key(&mut rt, Key::Enter, false);
    assert_open(&mut rt, 1, "手册/检查.md");
    assert_eq!(rt.state.kb.pane_active_tab(0).unwrap().id, graph);
    assert!(!root.path().join("没有此节点.md").exists());
    assert_ne!(rt.presented_focus_key(), Some("kb-inline-title-p1"));
}

#[test]
fn a_missing_graph_node_opens_its_reference_and_never_creates_a_placeholder_file() {
    let root = tempfile::tempdir().unwrap();
    let body = "查看 [[临时条目]]，这里还没有正文。";
    let (_profile, mut rt, _) = writing::live_note(root.path(), "初稿.md", body);
    settle(&mut rt);
    rt.click("kb-section-graph");
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .focused_tab()
        .and_then(|t| t.graph.as_ref())
        .and_then(|g| g.result.as_ref())
        .is_some_and(|r| r.nodes.iter().any(|n| n.is_ghost))));
    settle(&mut rt);
    let graph = rt.state.kb.focused_tab().unwrap().graph.as_ref().unwrap();
    let ghost = graph
        .result
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .position(|n| n.is_ghost)
        .unwrap();
    let label = format!("kb-global-graph-canvas-p0-lbl-{ghost}");
    assert!(rt.find(&label).is_some());
    rt.click(&label);
    settle(&mut rt);
    assert_open(&mut rt, 0, "初稿.md");
    assert!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .reveal_mark
            .is_some()
    );
    assert!(!root.path().join("临时条目.md").exists());
    assert_eq!(
        std::fs::read_to_string(root.path().join("初稿.md")).unwrap(),
        body
    );
}

#[test]
fn a_visible_graph_tracks_link_changes_without_resetting_zoom_for_plain_text_edits() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) = writing::live_note(root.path(), "讨论.md", "[[缺少说明]]");
    rt.update(|s, _| {
        s.kb.split_mode = KbSplitMode::Horizontal;
        s.kb_open_global_graph(1);
    });
    let wait = |rt: &mut Desk, expected| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(7) {
            rt.update(|s, tx| {
                s.poll_runtime();
                s.kb_poll_write_deadlines(tx);
            });
            rt.frame(0.);
            if rt
                .state
                .kb
                .pane_active_tab(1)
                .and_then(|t| t.graph.as_ref())
                .and_then(|g| g.result.as_ref())
                .is_some_and(|r| r.edges.len() == expected)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(17));
        }
        false
    };
    assert!(wait(&mut rt, 1));
    let update = |rt: &mut Desk, value: &str| {
        rt.update(|s, tx| {
            let block = &s.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[0];
            s.kb_editor_focus_block_from_doc(0, &id, block.id, 0, block.raw.len(), tx);
        });
        settle(rt);
        rt.paste(value);
        settle(rt);
        rt.update(|s, _| s.kb_save_tab_now(&id));
    };
    update(&mut rt, "换为普通说明");
    assert!(
        wait(&mut rt, 0),
        "the graph should drop a removed reference"
    );
    rt.update(|s, _| {
        s.kb.pane_active_tab_mut(1)
            .unwrap()
            .graph
            .as_mut()
            .unwrap()
            .zoom = 1.8
    });
    update(&mut rt, "改成另一句普通说明");
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(960) {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .graph
            .as_ref()
            .unwrap()
            .zoom,
        1.8
    );
}

#[test]
fn find_previews_are_selectable_case_aware_and_keep_the_original_markdown() {
    let root = tempfile::tempdir().unwrap();
    let doc = format!(
        "# 发布 API\n\n🌱 小写 api\n\n{}\n\n## 历史 API\n\n使用 API 或 Api 说明。",
        "背景信息\n\n".repeat(90)
    );
    let (_profile, mut rt, id) = super::writing::live_note(root.path(), "长文.md", &doc);
    rt.update(|s, tx| {
        assert!(s.kb_open_find(0, tx));
    });
    settle(&mut rt);
    rt.paste("API");
    settle(&mut rt);
    assert!(rt.accessibility_json().to_string().contains("1 / 5"));
    assert!(rt.find("kb-find-list-0").is_some());
    rt.click("kb-find-case-0");
    settle(&mut rt);
    assert!(rt.accessibility_json().to_string().contains("1 / 3"));
    rt.click("kb-find-heading-0");
    settle(&mut rt);
    assert!(rt.accessibility_json().to_string().contains("1 / 2"));
    rt.click("kb-find-list-0");
    settle(&mut rt);
    assert!(rt.find("kb-find-hit-0-1").is_some());
    rt.click("kb-find-hit-0-1");
    settle(&mut rt);
    assert!(rt.accessibility_json().to_string().contains("2 / 2"));
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .scroll_y_cell
            .get()
            > 1000.
    );
    assert!(rt.find("kb-find-hit-0-1").is_none());
    rt.click("kb-find-clear-0");
    settle(&mut rt);
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .find
            .query
            .text
            .is_empty()
    );
    rt.paste("发布");
    settle(&mut rt);
    rt.click("kb-find-close-0");
    settle(&mut rt);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        doc
    );
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
}

#[test]
fn outline_filters_by_heading_and_enter_jumps_without_reordering() {
    let root = tempfile::tempdir().unwrap();
    let body = (1..=200)
        .map(|n| format!("## 第 {n} 章\n\n正文 {n}\n\n"))
        .collect::<String>();
    let (_profile, mut rt, id) = super::writing::live_note(root.path(), "工作记录.md", &body);
    rt.update(|s, tx| {
        assert!(s.kb_open_outline_search(tx));
    });
    settle(&mut rt);
    assert!(rt.find("kb-outline-filter").is_some());
    rt.paste("第 196 章");
    settle(&mut rt);
    assert!(rt.find("kb-outline-jump-195").is_some());
    assert!(rt.find("kb-outline-jump-19").is_none());
    assert!(rt.find("kb-outline-up-195").is_none());
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(tab.editor.scroll_y_cell.get() > 10000.);
    assert!(!tab.dirty);
    assert_eq!(tab.editor.current_raw_markdown(), body);
    assert!(rt.find(&format!("kb-outline-current-{id}-195")).is_some());
    rt.click("kb-outline-filter");
    rt.paste("不存在的章节");
    settle(&mut rt);
    assert!(rt.find("kb-outline-empty").is_some());
    rt.click("kb-outline-clear");
    settle(&mut rt);
    assert!(rt.find("kb-outline-empty").is_none());
    rt.key(KeyEvent {
        key: Key::Down,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(rt.find(&format!("kb-outline-current-{id}-196")).is_some());
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(rt.find(&format!("kb-outline-current-{id}-196")).is_some());
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        body
    );
}

#[test]
fn find_reveals_the_matching_line_inside_one_tall_block_and_hidden_alias() {
    let root = tempfile::tempdir().unwrap();
    let source = format!(
        "标题\n\n看看 [[资料/交接手册|手册]]。\n\n河畔 {} 河畔\n\n结束",
        "段落中间的说明文字。".repeat(240)
    );
    let (_profile, mut rt, id) = super::writing::live_note(root.path(), "段内定位.md", &source);
    rt.update(|s, tx| {
        s.kb_open_find(0, tx);
    });
    settle(&mut rt);
    rt.paste("河畔");
    settle(&mut rt);
    let at = |rt: &Desk| {
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .scroll_y_cell
            .get()
    };
    let y = at(&rt);
    rt.click("kb-find-next-0");
    settle(&mut rt);
    assert!(
        at(&rt) > y + 300.,
        "next hit is at the other end of a tall paragraph: {y} -> {}",
        at(&rt)
    );
    rt.click("kb-find-previous-0");
    settle(&mut rt);
    assert!(at(&rt) < y + 300.);
    rt.click("kb-find-clear-0");
    settle(&mut rt);
    rt.paste("资料/交接");
    settle(&mut rt);
    let hidden = |rt: &Desk| {
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        let block = ed
            .doc
            .blocks()
            .iter()
            .find(|b| b.raw.contains("资料/"))
            .unwrap();
        let proj = ed.effective_projection(block);
        !proj.concealed.is_empty() || !proj.replacements.is_empty()
    };
    assert!(!hidden(&rt));
    rt.click("kb-find-close-0");
    settle(&mut rt);
    assert!(hidden(&rt));
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(tab.editor.current_raw_markdown(), source);
    assert!(!tab.dirty);
}
