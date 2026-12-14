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
    assert_eq!(rt.state.kb.panes[0].tab_ids, [id.clone()]);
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
    rt.update(|s, _| s.sidebar_open = false);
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
