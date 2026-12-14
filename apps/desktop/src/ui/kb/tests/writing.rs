use super::*;

fn writing_scene(body: &str) -> (Runtime<DesktopState>, String) {
    let (mut s, id) = dirty_note_scene();
    s.kb.active_pane = 0;
    let tab = s.kb.tab_by_id_mut(&id).unwrap();
    tab.editor.reload_markdown(body);
    tab.dirty = false;
    let bid = tab.editor.doc.blocks()[0].id;
    let offset = tab.editor.doc.blocks()[0].raw.len();
    let mut rt = Runtime::new(s, view, (1280., 800.), Env::new(true, 1.));
    rt.frame(0.);
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, bid, offset, offset, tx));
    rt.frame(0.);
    (rt, id)
}

fn cmd(rt: &mut Runtime<DesktopState>, c: char, shift: bool) {
    rt.key(KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            shift,
            ..Default::default()
        },
    });
    rt.frame(0.);
}

#[test]
fn pasted_frontmatter_is_included_in_first_save() {
    let (mut rt, id) = writing_scene("");
    let md = "---\nowner: me\ntags: [review, writing]\n---\n第一行内容\n\n第二段原文";
    rt.paste(md);
    rt.frame(0.);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_body_markdown(),
        md
    );
}

#[test]
fn undo_redo_reloads_active_block_and_reading_is_immutable() {
    let (mut rt, id) = writing_scene("第一行\n\n第二段");
    rt.paste("追加🍊");
    rt.frame(0.);
    cmd(&mut rt, 'z', false);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.doc.body_markdown(), "第一行\n\n第二段");
    assert_eq!(ed.active_edit.text, "第一行");
    assert!(!rt.state.kb_editor_sync_active_to_doc(&id));
    cmd(&mut rt, 'z', true);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.doc.body_markdown(), "第一行追加🍊\n\n第二段");
    assert_eq!(ed.active_edit.text, "第一行追加🍊");
    rt.update(|s, tx| {
        s.kb_editor_set_view_mode(0, &id, ViewMode::Reading, tx);
        s.kb_editor_undo(0, &id, tx);
    });
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .doc
            .body_markdown(),
        "第一行追加🍊\n\n第二段"
    );
}

#[test]
fn paste_after_select_all_replaces_only_the_selected_note_and_undo_restores() {
    let before = "第一行内容\n\n第二段原文";
    let after = "替换完毕\n\n保留空行";
    let (mut rt, id) = writing_scene(before);
    cmd(&mut rt, 'a', false);
    assert!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .is_cross_block_selection()
    );
    rt.paste(after);
    rt.frame(0.);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_body_markdown(),
        after
    );
    cmd(&mut rt, 'z', false);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_body_markdown(),
        before
    );
    cmd(&mut rt, 'z', true);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_body_markdown(),
        after
    );
}

fn live_note(
    root: &std::path::Path,
    file: &str,
    body: &str,
) -> (tempfile::TempDir, Runtime<DesktopState>, String) {
    let (profile, mut rt) = start_live_kb_runtime();
    let host_id = rt.state.local_host_id.clone().unwrap();
    std::fs::write(root.join(file), body).unwrap();
    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: host_id.clone(),
            params: KbRegisterParams {
                root_path: root.to_string_lossy().into_owned(),
                name: Some("写作".into()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .active_kb()
        .is_some()));
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    rt.update(|s, _| s.kb_open_note(host_id, kb, file.into(), 0, true, None));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .focused_tab()
        .is_some()));
    let id = rt.state.kb.focused_tab().unwrap().id.clone();
    let block = &rt.state.kb.focused_tab().unwrap().editor.doc.blocks()[0];
    let (bid, end) = (block.id, block.raw.len());
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, bid, end, end, tx));
    rt.frame(0.);
    (profile, rt, id)
}

#[test]
fn live_full_document_paste_and_property_edit_preserve_new_input_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) = live_note(dir.path(), "全文.md", "");
    let raw = "---\nowner: me\ntags: [review, writing]\n---\n第一段";
    rt.paste(raw);
    rt.frame(0.);
    rt.update(|s, _| s.kb_save_tab_now(&id));
    rt.paste("追加");
    rt.frame(0.);
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| !t.dirty && t.save_in_flight_seq.is_none())));
    let disk = || std::fs::read_to_string(dir.path().join("全文.md")).unwrap();
    assert_eq!(disk(), format!("{raw}追加"));
    let block = &rt.state.kb.tab_by_id(&id).unwrap().editor.doc.blocks()[0];
    let (bid, end) = (block.id, block.raw.len());
    rt.update(|s, tx| s.kb_editor_focus_block_from_doc(0, &id, bid, end, end, tx));
    rt.frame(0.);
    rt.paste("正文保留");
    rt.frame(0.);
    rt.update(|s, _| s.kb_patch_note_property(&id, "priority".into(), Value::from(7)));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(
            |t| !t.dirty && t.properties.get("priority") == Some(&Value::from(7))
        )));
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(ed.doc.can_undo());
    assert_eq!(ed.active_block, Some(bid));
    assert_eq!(ed.current_raw_markdown(), disk());
    cmd(&mut rt, 'z', false);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_body_markdown(),
        "第一段追加"
    );
}
