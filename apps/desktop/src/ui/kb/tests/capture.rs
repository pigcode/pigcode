use super::*;
type Desk = Runtime<DesktopState>;
fn settle(rt: &mut Desk) {
    rt.frame(0.);
    rt.frame(0.05);
    rt.settle_all();
    rt.frame(0.);
}
fn press(rt: &mut Desk, key: Key, shift: bool) {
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
fn setup() -> (tempfile::TempDir, tempfile::TempDir, Desk, String) {
    let root = tempfile::tempdir().unwrap();
    let meta = root.path().join(".pigcode-kb");
    std::fs::create_dir_all(&meta).unwrap();
    let mut manifest = pigcode_kb::KbManifest::default_with_name("速记", "");
    manifest.inbox.dir = "归档/收件箱".into();
    std::fs::write(
        meta.join("manifest.json"),
        serde_json::to_string(&manifest).unwrap(),
    )
    .unwrap();
    let (profile, mut rt, id) = writing::live_note(root.path(), "正在写.md", "原始段落");
    settle(&mut rt);
    (root, profile, rt, id)
}
#[test]
fn capture_creates_a_unique_inbox_note_without_stealing_the_editor_or_losing_its_caret() {
    let (root, _profile, mut rt, id) = setup();
    let location = root.path().join("归档/收件箱");
    std::fs::create_dir_all(&location).unwrap();
    std::fs::write(location.join("见面记录.md"), "不能覆盖").unwrap();
    let focus = rt.presented_focus_key().map(str::to_owned);
    press(&mut rt, Key::Command('n'), true);
    assert!(rt.find("kb-capture-card").is_some());
    assert_eq!(rt.presented_focus_key(), Some("kb-capture-body"));
    rt.paste("见面记录\n\n明天核对 [[正在写]]。");
    settle(&mut rt);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(rt.find("kb-capture-card").is_none());
    assert_eq!(rt.state.kb.tabs.len(), 1);
    assert!(!location.join("见面记录 2.md").exists());
    press(&mut rt, Key::Command('n'), true);
    assert!(rt.find("kb-capture-card").is_some());
    press(&mut rt, Key::Enter, false);
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| s.kb.caches
        [&s.kb.active_kb_id.clone().unwrap()]
        .note_summaries
        .iter()
        .any(|n| n.rel_path == "归档/收件箱/见面记录 2.md")));
    settle(&mut rt);
    assert!(rt.find("kb-capture-card").is_none());
    assert_eq!(rt.presented_focus_key(), focus.as_deref());
    rt.paste("继续写");
    settle(&mut rt);
    assert_eq!(rt.state.kb.focused_tab().unwrap().id, id);
    assert_eq!(
        rt.state.kb.focused_tab().unwrap().editor.active_edit.text,
        "原始段落继续写"
    );
    assert_eq!(
        std::fs::read_to_string(location.join("见面记录.md")).unwrap(),
        "不能覆盖"
    );
    assert_eq!(
        std::fs::read_to_string(location.join("见面记录 2.md")).unwrap(),
        "见面记录\n\n明天核对 [[正在写]]。"
    );
}

#[test]
fn quick_tasks_handle_multiple_lines_and_hidden_drafts_survive_exit_attempts() {
    let (root, _profile, mut rt, _) = setup();
    assert!(rt.find("kb-nav-capture").is_some());
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.click("kb-capture-task");
    settle(&mut rt);
    rt.paste("确认收件人\n- [x] 核对链接");
    settle(&mut rt);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    rt.update(|s, tx| assert!(!s.kb_request_exit(crate::ui::kb::ExitIntent::Quit, tx)));
    settle(&mut rt);
    assert!(rt.find("kb-capture-card").is_some());
    rt.click("kb-capture-save");
    settle(&mut rt);
    let file = root.path().join("归档/收件箱/确认收件人.md");
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| file
        .exists()
        && s.kb.caches[&s.kb.active_kb_id.clone().unwrap()]
            .note_summaries
            .len()
            == 2));
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "- [ ] 确认收件人\n- [x] 核对链接"
    );
}
#[test]
fn cancelling_search_restores_the_original_editor_and_a_match_jumps_to_the_paragraph() {
    let root = tempfile::tempdir().unwrap();
    let body = format!(
        "{}\n\n这一步要确认隔离目录里的内容没有改变。",
        "在这里补充背景。\n\n".repeat(84)
    );
    let (_p, mut rt, id) = writing::live_note(root.path(), "验证记录.md", &body);
    settle(&mut rt);
    let focus = rt.presented_focus_key().map(str::to_owned);
    press(&mut rt, Key::Command('o'), false);
    assert!(rt.find("kb-quick-switcher-card").is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), focus.as_deref());
    press(&mut rt, Key::Command('o'), false);
    rt.paste("隔离目录");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| {
        s.kb.quick_switcher.query.text == "隔离目录" && !s.kb.quick_switcher.results.is_empty()
    }));
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.id, id);
    assert!(tab.editor.scroll_y_cell.get() > 1000.);
    assert!(!tab.dirty);
    assert_eq!(
        std::fs::read_to_string(root.path().join("验证记录.md")).unwrap(),
        body
    );
}
