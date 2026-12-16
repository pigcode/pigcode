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

pub(super) fn live_note(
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

#[test]
fn live_rename_collision_restores_title_and_allows_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("重复.md"), "已有文件").unwrap();
    let (_profile, mut rt, id) = live_note(root, "原名.md", "正文");
    let request = |rt: &mut Runtime<DesktopState>| {
        rt.update(|s, tx| {
            let tab = s.kb.tab_by_id_mut(&id).unwrap();
            tab.inline_title_edit.replace_text("重复");
            s.kb_commit_inline_title(0, &id, true, tx);
        });
    };
    request(&mut rt);
    assert!(
        poll_until(&mut rt, Duration::from_secs(3), |s| {
            let tab = s.kb.tab_by_id(&id).unwrap();
            tab.inline_title_edit.text == "原名" && tab.title == "原名"
        }),
        "failed rename must restore canonical title"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("重复.md")).unwrap(),
        "已有文件"
    );
    std::fs::rename(root.join("重复.md"), root.join("其他.md")).unwrap();
    request(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| s
        .kb
        .tab_by_id(&id)
        .unwrap()
        .rel_path
        == "重复.md"));
    assert_eq!(
        std::fs::read_to_string(root.join("重复.md")).unwrap(),
        "正文"
    );
}

#[test]
fn live_rename_waits_for_dirty_body_and_respects_writing_preferences() {
    for enabled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join(".pigcode-kb")).unwrap();
        let mut manifest = pigcode_kb::KbManifest::default_with_name("示例", "");
        manifest.links.auto_update_on_rename = enabled;
        std::fs::write(
            root.join(".pigcode-kb/manifest.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("引用.md"), "[[原名]]").unwrap();
        let (_profile, mut rt, id) = live_note(root, "原名.md", "[[原名]]");
        rt.paste("刚刚输入");
        rt.frame(0.);
        rt.update(|s, tx| {
            s.kb.tab_by_id_mut(&id)
                .unwrap()
                .inline_title_edit
                .replace_text("新名");
            s.kb_commit_inline_title(0, &id, true, tx);
        });
        let expected = if enabled { "[[新名]]" } else { "[[原名]]" };
        assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
            let tab = s.kb.tab_by_id(&id).unwrap();
            tab.rel_path == "新名.md" && !tab.dirty && tab.save_in_flight_seq.is_none()
        }));
        assert_eq!(
            std::fs::read_to_string(root.join("引用.md")).unwrap(),
            expected
        );
        assert_eq!(
            std::fs::read_to_string(root.join("新名.md")).unwrap(),
            format!("{expected}刚刚输入")
        );
    }
}

#[test]
fn exit_waits_for_writes_and_failure_cancels_pending_close() {
    use crate::host_bridge::BridgeEvent;
    use crate::ui::kb::ExitIntent;
    let (s, id) = dirty_note_scene();
    let mut rt = Runtime::new(s, view, (1200., 700.), Env::new(true, 1.));
    rt.frame(0.);
    rt.update(|s, tx| assert!(!s.kb_request_exit(ExitIntent::Quit, tx)));
    let seq = rt
        .state
        .kb
        .tab_by_id(&id)
        .unwrap()
        .save_in_flight_seq
        .unwrap();
    assert!(rt.state.kb.pending_exit.is_some());
    rt.update(|s, tx| {
        s.apply_bridge_event(BridgeEvent::KbNoteSaveFailed {
            tab_id: id.clone(),
            request_seq: seq,
            error: "连接中断".into(),
        });
        assert!(s.kb_poll_write_deadlines(tx));
        assert!(s.kb.pending_exit.is_none());
        assert!(s.kb.tab_by_id(&id).unwrap().dirty);
    });
}

#[test]
fn unregister_refuses_unsaved_work_and_a_late_success_keeps_newer_edits() {
    use crate::host_bridge::BridgeEvent;
    let (mut s, id) = dirty_note_scene();
    let tab = s.kb.tab_by_id(&id).unwrap();
    let kb = tab.kb_id.clone();
    let host = tab.host_id.clone();
    s.kb_open_unregister_modal(kb.clone());
    s.kb_submit_unregister();
    assert!(s.kb.tab_by_id(&id).unwrap().dirty);
    s.apply_bridge_event(BridgeEvent::KbUnregistered {
        host_id: host,
        kb_id: kb,
        deleted_files: false,
    });
    assert_eq!(
        s.kb.tab_by_id(&id).unwrap().editor.current_body_markdown(),
        "本地输入"
    );
}

#[test]
fn host_manifest_controls_writing_settings_and_retains_other_fields() {
    let root = tempfile::tempdir().unwrap();
    let meta = root.path().join(".pigcode-kb");
    std::fs::create_dir(&meta).unwrap();
    let path = meta.join("manifest.json");
    let fixture = serde_json::json!({
        "schemaVersion":1,"format":"pigcode-kb/v1","name":"小团队发布手册",
        "dailyNotes":{"dir":"日记","template":"日报","customProperty":"模板参数"},
        "inbox":{"dir":"收件箱"},"ignoreGlobs":["私密/**"],
        "extensions":{"color":"teal"}
    });
    std::fs::write(&path, serde_json::to_string_pretty(&fixture).unwrap()).unwrap();
    let (_profile, mut rt, _id) = live_note(root.path(), "示例.md", "一行正文");
    // A path from a remote host must never be read on this client.
    rt.update(|s, _| {
        let mut summary = s.kb.active_kb().unwrap().clone();
        summary.root_path = Some("/remote-only/does-not-exist".into());
        s.kb_load_settings_draft(&summary);
    });
    assert_eq!(rt.state.kb.draft.manifest_daily_dir.text, "日记");
    assert_eq!(rt.state.kb.draft.manifest_inbox_dir.text, "收件箱");
    assert_eq!(rt.state.kb.draft.manifest_daily_template.text, "日报");
    rt.update(|s, _| {
        s.kb.draft.manifest_auto_update_links = false;
        s.kb_save_manifest_settings();
    });
    assert!(poll_until(&mut rt, Duration::from_secs(5), |_| {
        let conf: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        conf["links"]["autoUpdateOnRename"] == false
    }));
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["ignoreGlobs"], fixture["ignoreGlobs"]);
    assert_eq!(saved["extensions"], fixture["extensions"]);
    assert_eq!(saved["dailyNotes"]["customProperty"], "模板参数");
    assert_eq!(saved["dailyNotes"]["template"], "日报");
    assert_eq!(saved["dailyNotes"]["dir"], "日记");
    assert_eq!(saved["inbox"]["dir"], "收件箱");
    assert_eq!(saved["name"], fixture["name"]);
}

#[test]
fn property_edit_stays_on_its_tab_and_round_trips_typed_values() {
    let root = tempfile::tempdir().unwrap();
    let body = "---\nowner: \"001\" # 员工号\ntags: [one, two] # 标签\n---\n内容";
    std::fs::write(root.path().join("B.md"), body).unwrap();
    let (_profile, mut rt, a) = live_note(root.path(), "A.md", body);
    let tab = rt.state.kb.tab_by_id(&a).unwrap();
    let (host, kb) = (tab.host_id.clone(), tab.kb_id.clone());
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(&a).unwrap();
        tab.prop_draft.editing_key = Some("owner".into());
        tab.prop_draft.editing_val.replace_text("002");
        s.kb_open_note(host, kb, "B.md".into(), 0, true, None);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.rel_path == "B.md")));
    assert!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .prop_draft
            .editing_key
            .is_none()
    );
    rt.update(|s, _| {
        s.kb_select_tab(0, &a);
        s.kb_submit_property(&a, Some("owner"));
        let tab = s.kb.tab_by_id_mut(&a).unwrap();
        tab.prop_draft.editing_key = Some("tags".into());
        tab.prop_draft.editing_val.replace_text("新建， 研发");
        s.kb_submit_property(&a, Some("tags"));
    });
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .tab_by_id(&a)
        .is_some_and(|t| !t.dirty && t.save_in_flight_seq.is_none())));
    let text = std::fs::read_to_string(root.path().join("A.md")).unwrap();
    assert!(text.contains("owner: \"002\" # 员工号"), "{text}");
    let yaml = pigcode_kb::YamlFrontmatter::split_markdown(&text)
        .0
        .unwrap();
    assert_eq!(yaml.get("tags"), Some(&serde_json::json!(["新建", "研发"])));
    assert_eq!(
        std::fs::read_to_string(root.path().join("B.md")).unwrap(),
        body
    );
}

#[test]
fn type_editor_retains_template_labels_and_hidden_field_metadata() {
    use pigcode_protocol::kb::KbNoteType;
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    let kb = state.kb.active_kb_id.clone().unwrap();
    let mut original: KbNoteType=serde_json::from_value(serde_json::json!({
      "slug":"task","name":"任务","schemaVersion":1,"icon":"list","color":"teal","defaultFolder":"任务","defaultTemplate":"task",
      "fields":[
        {"key":"status","label":"进度","kind":"select","required":true,"defaultValue":"todo","options":[{"label":"待办","value":"todo","color":"zinc"}]},
        {"key":"project","label":"关联","kind":"relation","multiple":true,"targetTypes":["project"],"description":"请保留说明"}
      ]
    })).unwrap();
    state.kb_load_type_editor_draft(&original);
    state.kb.type_editor_draft.name.replace_text("发布任务");
    state.kb_submit_note_type();
    original.name = "发布任务".into();
    let saved = state.kb.caches[&kb]
        .note_types
        .iter()
        .find(|t| t.slug == "task")
        .unwrap();
    assert_eq!(*saved, original);
}

#[test]
fn live_preview_follows_aliased_links_and_reveals_parent_folders() {
    let dir = tempfile::tempdir().unwrap();
    let dest = "手册/流程/检查.md";
    std::fs::create_dir_all(dir.path().join("手册/流程")).unwrap();
    std::fs::write(dir.path().join(dest), "## 离线\n\n检查同步").unwrap();
    let (_profile, mut rt, id) = live_note(
        dir.path(),
        "入门.md",
        "入门\n\n先看 [[手册/流程/检查#离线|操作方法]]。",
    );
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| s.kb.caches
        [&kb]
        .note_summaries
        .len()
        == 2));
    rt.update(|s, _| {
        s.kb.caches.get_mut(&kb).unwrap().expanded_folders.clear();
    });
    rt.frame(0.);
    assert!(rt.find(&format!("kb-tree-note-{dest}")).is_none());
    let (x, y) = rt.find("手册/流程/检查#离线").expect("link hit area");
    rt.pointer_down(x, y);
    rt.frame(0.);
    rt.pointer_up(x, y);
    rt.frame(0.);
    assert!(
        poll_until(&mut rt, Duration::from_secs(2), |s| s
            .kb
            .focused_tab()
            .is_some_and(|t| t.rel_path == dest)),
        "link should follow a single mouse click"
    );
    assert!(rt.find(&format!("kb-tree-note-{dest}")).is_some());
    let opened = rt.state.kb.focused_tab().unwrap().id.clone();
    rt.update(|s, _| {
        s.kb_select_tab(0, &id);
        s.kb.caches.get_mut(&kb).unwrap().expanded_folders.clear();
        s.kb_select_tab(0, &opened);
    });
    rt.frame(0.);
    assert!(rt.find(&format!("kb-tree-note-{dest}")).is_some());
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().dirty);
}

#[test]
fn preview_tag_opens_scoped_search_without_creating_a_note() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) =
        live_note(dir.path(), "入门.md", "前言\n\n请看 #运维/发布 的记录。");
    let (x, y) = rt.find("运维/发布").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.);
    assert!(rt.state.kb.quick_switcher.open);
    assert!(!rt.state.kb.quick_switcher.scope_all_kbs);
    assert_eq!(rt.state.kb.quick_switcher.query.text, "#运维/发布");
    assert!(!dir.path().join("运维/发布.md").exists());
}

#[test]
fn missing_link_stays_editable_and_external_or_markdown_clicks_cannot_create_notes() {
    let dir = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) = live_note(
        dir.path(),
        "入门.md",
        "前言\n\n见 [[未写]]。\n\n[附件](a.pdf)\n\n[联系](mailto:demo@example.com)",
    );
    rt.click("未写");
    rt.frame(0.);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.editor.active_block, Some(tab.editor.doc.blocks()[2].id));
    rt.update(|s, tx| s.kb_editor_set_view_mode(0, &id, ViewMode::Reading, tx));
    rt.frame(0.);
    rt.click("a.pdf");
    rt.frame(0.);
    rt.click("mailto:demo@example.com");
    rt.frame(0.);
    assert!(!poll_until(&mut rt, Duration::from_millis(450), |s| s
        .kb
        .tabs
        .len()
        != 1
        || dir.path().join("a.pdf.md").exists()
        || dir.path().join("mailto:demo@example.com.md").exists()));
}

#[test]
fn relative_markdown_uses_the_source_folder_even_with_a_matching_root_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("资料/FAQ")).unwrap();
    std::fs::write(dir.path().join("入门.md"), "根目录").unwrap();
    std::fs::write(dir.path().join("资料/入门.md"), "## 说明\n\n正文").unwrap();
    let (_profile, mut rt, _) = live_note(
        dir.path(),
        "资料/FAQ/起点.md",
        "前言\n\n[上一级](../入门.md#说明)\n\n[[入门]]",
    );
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| s.kb.caches
        [&kb]
        .note_summaries
        .len()
        == 3));
    rt.update(|s, _| {
        s.kb.inspector.outlinks.clear();
    });
    rt.frame(0.);
    rt.click("../入门.md#说明");
    assert!(poll_until(&mut rt, Duration::from_secs(2), |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.rel_path == "资料/入门.md")));
}

#[test]
fn templates_use_the_entered_title_as_filename_and_keep_slash_commands_out_of_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let folder = path.join(".pigcode-kb/templates");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("check.md"), "标题 {{title}}\n\n- [ ] 复测").unwrap();
    let (_profile, mut rt, id) = live_note(path, "原笔记.md", "");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| !s
        .kb
        .caches[&kb]
        .templates
        .is_empty()));
    rt.update(|s, _| {
        s.kb_open_apply_template_modal();
        s.kb_select_template_for_apply("check");
        s.kb.template_apply_draft.title.replace_text("iOS 复测");
        s.kb_submit_apply_template();
    });
    assert!(poll_until(&mut rt, Duration::from_secs(4), |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.rel_path == "iOS 复测.md")));
    assert!(
        std::fs::read_to_string(path.join("iOS 复测.md"))
            .unwrap()
            .contains("标题 iOS 复测")
    );
    rt.update(|s, tx| {
        s.kb_select_tab(0, &id);
        let bid = s.kb.focused_tab().unwrap().editor.doc.blocks()[0].id;
        s.kb_editor_focus_block_from_doc(0, &id, bid, 0, 0, tx);
    });
    rt.frame(0.);
    rt.paste("/check");
    rt.frame(0.);
    rt.update(|s, tx| {
        s.kb.tab_by_id_mut(&id).unwrap().editor.popup_armed = true;
        let choices = crate::ui::kb::editor::completion_candidates_for_tab(s, &id);
        let n = choices
            .iter()
            .position(|it| it.id == "kb-tpl:check")
            .unwrap();
        assert!(s.kb_accept_completion_candidate(0, &id, n, tx));
        s.kb_save_tab_now(&id);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(4), |s| s
        .kb
        .focused_tab()
        .is_some_and(|t| t.rel_path == "未命名.md")
        && !s.kb.tab_by_id(&id).unwrap().dirty));
    assert_eq!(std::fs::read_to_string(path.join("原笔记.md")).unwrap(), "");
    assert_eq!(
        rt.state.kb.tab_by_id(&id).unwrap().editor.active_edit.text,
        ""
    );
}

#[test]
fn closing_find_after_a_long_jump_distinguishes_staying_from_resuming_and_keeps_the_filename_safe()
{
    let body = format!("起点\n\n{}最后一行 星河归档", "普通正文\n\n".repeat(4998));
    for by_button in [false, true] {
        let (mut rt, id) = writing_scene(&body);
        let original = rt
            .state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .inline_title_edit
            .text
            .clone();
        cmd(&mut rt, 'f', false);
        rt.frame(0.);
        rt.paste("星河归档");
        rt.frame(0.);
        rt.settle_all();
        rt.frame(0.);
        let last = rt.state.kb.tab_by_id(&id).unwrap().editor.doc.block_count() - 1;
        let at_end = |rt: &Runtime<DesktopState>| {
            rt.state
                .kb
                .tab_by_id(&id)
                .unwrap()
                .editor
                .visible_block_range
                .contains(&last)
        };
        assert!(at_end(&rt));
        if by_button {
            rt.click("kb-find-close-0");
        } else {
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            });
        }
        rt.frame(0.);
        rt.settle_all();
        rt.frame(0.);
        if !by_button {
            assert!(!at_end(&rt));
            rt.ime(rune::Ime::Commit("续写".into()));
            rt.frame(0.);
            let tab = rt.state.kb.tab_by_id(&id).unwrap();
            assert_eq!(tab.inline_title_edit.text, original);
            assert_eq!(
                tab.editor.current_raw_markdown(),
                body.replacen("起点", "起点续写", 1)
            );
            continue;
        }
        assert_eq!(rt.presented_focus_key(), Some("kb-workspace-root"));
        assert!(at_end(&rt));
        rt.ime(rune::Ime::Commit("意外输入".into()));
        rt.frame(0.);
        let tab = rt.state.kb.tab_by_id(&id).unwrap();
        assert_eq!(tab.inline_title_edit.text, original);
        assert!(tab.editor.current_raw_markdown() == body);
        assert!(!tab.dirty);
    }
}

#[test]
fn closing_find_returns_typing_to_the_paragraph_instead_of_the_filename() {
    for by_button in [false, true] {
        let (mut rt, id) = writing_scene("光标在这里\n\n另外一段");
        let original = rt.presented_focus_key().unwrap().to_owned();
        let title = rt
            .state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .inline_title_edit
            .text
            .clone();
        cmd(&mut rt, 'f', false);
        rt.frame(0.);
        rt.key(KeyEvent {
            key: Key::Text("另外".into()),
            mods: Mods::default(),
        });
        rt.frame(0.);
        assert!(rt.find("kb-find-bar-0").is_some());
        if by_button {
            rt.click("kb-find-close-0");
        } else {
            rt.key(KeyEvent {
                key: Key::Escape,
                mods: Mods::default(),
            });
        }
        rt.frame(0.);
        rt.frame(0.);
        assert!(rt.find("kb-find-bar-0").is_none());
        assert_eq!(rt.presented_focus_key(), Some(original.as_str()));
        rt.key(KeyEvent {
            key: Key::Text("续写".into()),
            mods: Mods::default(),
        });
        rt.frame(0.);
        let note = rt.state.kb.tab_by_id(&id).unwrap();
        assert_eq!(note.inline_title_edit.text, title);
        assert_eq!(
            note.editor.current_raw_markdown(),
            "光标在这里续写\n\n另外一段"
        );
    }
}

#[test]
fn reading_mode_tasks_describe_their_status_without_offering_an_unavailable_edit() {
    let (mut rt, _) = writing_scene("开始\n\n- [ ] 待勾选\n- [x] 已勾选");
    rt.click("kb-btn-mode-toggle-p0");
    rt.frame(0.);
    rt.settle_all();
    rt.frame(0.);
    let labels: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.contains("-task-cb-")))
        .filter_map(|e| e.label)
        .collect();
    assert_eq!(labels, ["任务未完成（只读）", "任务已完成（只读）"]);
}

#[test]
fn opening_templates_while_writing_sends_all_typing_to_the_new_title() {
    let (mut rt, id) = writing_scene("这段日记绝不能被表单改写。");
    rt.update(|s, _| {
        let current = s.kb.active_kb_id.clone().unwrap();
        s.kb.caches.get_mut(&current).unwrap().templates.push(
            pigcode_protocol::kb::KbTemplateSummary {
                slug: "review".into(),
                name: "复盘".into(),
                rel_path: ".pigcode-kb/templates/review.md".into(),
                note_type: None,
                variables: Vec::new(),
            },
        );
    });
    rt.frame(0.);
    rt.click("kb-left-more-btn");
    rt.frame(0.);
    rt.click("kb-menu-apply-template");
    rt.frame(0.);
    rt.frame(0.);
    assert!(rt.find("kb-tpl-title-input").is_some());
    rt.paste("模板焦点探针");
    rt.frame(0.);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        "这段日记绝不能被表单改写。"
    );
    assert_eq!(rt.state.kb.template_apply_draft.title.text, "模板焦点探针");
    assert_eq!(rt.presented_focus_key(), Some("kb-tpl-title-input"));
    cmd(&mut rt, 'n', false);
    assert!(rt.find("kb-tpl-title-input").is_some());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.);
    rt.frame(0.);
    assert!(rt.state.kb.manage_modal.is_none());
    assert_eq!(rt.state.kb.tabs.len(), 1);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        "这段日记绝不能被表单改写。"
    );
}

#[test]
fn each_setup_dialog_accepts_typing_without_leaking_to_the_open_note() {
    use crate::ui::kb::state::KbManageModal as Dialog;
    let mut wrong = Vec::new();
    for dialog in [
        Dialog::CreateKb,
        Dialog::RegisterFolder,
        Dialog::ImportExternal,
        Dialog::NewFolder {
            parent_prefix: String::new(),
        },
        Dialog::CreateView,
        Dialog::ManageTypes,
    ] {
        let (mut rt, id) = writing_scene("原始正文");
        rt.update(|s, _| s.kb.manage_modal = Some(dialog.clone()));
        rt.frame(0.);
        rt.frame(0.);
        rt.paste("当日复盘");
        rt.frame(0.);
        let kb = &rt.state.kb;
        let name = match dialog {
            Dialog::CreateKb => &kb.draft.create_name,
            Dialog::RegisterFolder => &kb.draft.create_path,
            Dialog::ImportExternal => &kb.import_modal.source_path,
            Dialog::NewFolder { .. } => &kb.draft.new_folder_name,
            Dialog::CreateView => &kb.view_create_draft.name,
            Dialog::ManageTypes => &kb.type_editor_draft.name,
            _ => unreachable!(),
        };
        if name.text != "当日复盘" {
            wrong.push(format!("{dialog:?} => {:?}", rt.presented_focus_key()));
        }
        assert_eq!(
            kb.tab_by_id(&id).unwrap().editor.current_raw_markdown(),
            "原始正文"
        );
        cmd(&mut rt, 'o', false);
        assert!(!rt.state.kb.quick_switcher.open);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.);
        assert!(rt.state.kb.manage_modal.is_none(), "{dialog:?}");
    }
    assert!(wrong.is_empty(), "wrong target: {wrong:?}");
}

#[test]
fn adding_a_property_takes_focus_before_the_next_character() {
    let (mut rt, id) = writing_scene("继续写作前要保存的正文");
    rt.click("kb-btn-more-p0");
    rt.frame(0.);
    rt.click("kb-menu-add-prop-p0");
    rt.frame(0.);
    rt.frame(0.);
    assert_eq!(rt.presented_focus_key(), Some("kb-prop-add-key-input"));
    rt.paste("phase");
    rt.frame(0.);
    let note = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(note.prop_draft.adding_key.text, "phase");
    assert_eq!(note.editor.current_raw_markdown(), "继续写作前要保存的正文");
}

#[test]
fn line_edits_keep_the_selected_result_and_unaffected_row_heights() {
    let raw = format!(
        "前言\n\n{}第一处 校对\n\n第二处 校对\n\n结尾",
        "说明文字\n\n".repeat(5000)
    );
    let (mut rt, id) = writing_scene(&raw);
    rt.update(|s, tx| {
        assert!(s.kb_open_find(0, tx));
    });
    rt.frame(0.);
    rt.paste("校对");
    rt.frame(0.);
    rt.click("kb-find-next-0");
    rt.frame(0.);
    let (before, anchor) = {
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        let target = ed
            .doc
            .blocks()
            .iter()
            .position(|b| b.raw.starts_with("第二处"))
            .unwrap();
        assert!(ed.find.ranges(target).any(|(_, selected)| selected));
        (ed.doc.blocks()[0].id, ed.doc.blocks()[target].id)
    };
    rt.update(|s, _| {
        let ed = &mut s.kb.tab_by_id_mut(&id).unwrap().editor;
        let anchor_index = ed.doc.block_index(anchor).unwrap();
        ed.row_heights_cache[anchor_index] = 73.5;
        ed.doc
            .replace_block_raw(before, "校对\n\n前言", None)
            .unwrap();
        ed.bump_structure();
        s.kb_mark_tab_dirty(&id);
    });
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    let target = ed.doc.block_index(anchor).unwrap();
    assert!(
        ed.find.ranges(target).any(|(_, selected)| selected),
        "the selected match moved to another paragraph"
    );
    assert_eq!(ed.row_heights_cache.len(), ed.doc.block_count());
    assert_eq!(ed.row_heights_cache[target], 73.5);
    rt.update(|s, _| {
        let ed = &mut s.kb.tab_by_id_mut(&id).unwrap().editor;
        ed.doc.undo();
        ed.bump_structure();
        s.kb_mark_tab_dirty(&id);
    });
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(
        ed.find
            .ranges(ed.doc.block_index(anchor).unwrap())
            .any(|(_, active)| active)
    );
    assert_eq!(ed.row_heights_cache.len(), ed.doc.block_count());
    assert!(ed.current_raw_markdown() == raw);
}

#[test]
fn blank_line_accepts_an_edit_and_undo_in_normal_and_source_views() {
    let (mut rt, id) = writing_scene("上文\n\n下文");
    for mode in [ViewMode::LivePreview, ViewMode::Source] {
        rt.update(|s, tx| s.kb_editor_set_view_mode(0, &id, mode, tx));
        rt.frame(0.);
        rt.settle_all();
        let bid = rt.state.kb.focused_tab().unwrap().editor.doc.blocks()[1].id;
        let key = crate::ui::kb::editor::block_text_key(0, &id, bid);
        let Some((x, y)) = rt.find(&key) else {
            assert_eq!(
                rt.state.kb.focused_tab().unwrap().editor.active_block,
                Some(bid)
            );
            continue;
        };
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.);
        rt.settle_all();
        rt.frame(0.);
        rt.ime(rune::Ime::Commit("新段落".into()));
        rt.frame(0.);
        assert_eq!(
            rt.state
                .kb
                .focused_tab()
                .unwrap()
                .editor
                .current_raw_markdown(),
            "上文\n新段落\n下文"
        );
        cmd(&mut rt, 'z', false);
        rt.frame(0.);
        assert_eq!(
            rt.state
                .kb
                .focused_tab()
                .unwrap()
                .editor
                .current_raw_markdown(),
            "上文\n\n下文"
        );
        rt.update(|s, tx| {
            s.kb_editor_focus_block_from_doc(0, &id, pigcode_kb::BlockId(1), 0, 0, tx)
        });
        rt.frame(0.);
    }
}

#[test]
fn a_long_edit_skips_unused_row_hints_and_restores_them_at_the_threshold() {
    use crate::ui::kb::state::KbNoteEditorState;
    let limit = KbNoteEditorState::HEIGHT_HINT_LIMIT;
    let mut ed = KbNoteEditorState::from_markdown(&format!("{}尾声", "段落\n".repeat(limit)));
    let id = ed.doc.blocks()[0].id;
    let last = ed.doc.blocks().last().unwrap().id;
    let old = ed.row_heights_cache[0];
    let mut raw = "段落".to_owned();
    for _ in 0..320 {
        raw.push('续');
        ed.doc.replace_block_raw(id, &raw, None).unwrap();
        ed.update_row_height_for_block(id);
    }
    let exact = pigcode_kb::DocumentBuffer::estimate_block_height_px(
        &ed.doc.blocks()[0],
        ed.row_heights_width,
    );
    assert!(exact > old);
    assert_eq!(ed.row_heights_cache[0], old);
    ed.doc.merge_with_previous(last).unwrap();
    ed.bump_structure();
    assert_eq!(ed.row_heights_cache.len(), limit);
    assert_eq!(ed.row_heights_cache[0], exact);
}

fn queue_text(rt: &mut Runtime<DesktopState>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent {
            key: Key::Text(ch.into()),
            mods: Mods::default(),
        });
    }
}

#[test]
fn a_burst_updates_the_document_per_key_but_lays_out_only_the_last_visible_text() {
    let source = "核对原文。";
    let (mut rt, id) = writing_scene(source);
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    rt.frame(0.);
    let focus = rt.presented_focus_key().unwrap().to_owned();
    let before = rt.stats.commits;
    let added = "a1234 文本，6789。Ready! z";
    queue_text(&mut rt, added);
    rt.frame(0.016);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    let expected = format!("{source}{added}");
    assert_eq!(ed.current_raw_markdown(), expected);
    assert_eq!(ed.active_edit.focus, expected.len());
    assert_eq!(ed.doc.undo_len(), added.chars().count());
    assert_eq!(rt.presented_focus_key(), Some(focus.as_str()));
    assert!(rt.accessibility_json().to_string().contains(&expected));
    let count = rt.stats.commits - before;
    assert_eq!(
        count, 1,
        "intermediate keyboard layouts are not visible to the user"
    );
    cmd(&mut rt, 'z', false);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        expected.trim_end_matches('z')
    );
    cmd(&mut rt, 'z', true);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        expected
    );
}

#[test]
fn burst_boundaries_preserve_caret_markdown_and_ime_order() {
    let (mut rt, id) = writing_scene("开头");
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    let key = |key| KeyEvent {
        key,
        mods: Mods::default(),
    };
    queue_text(&mut rt, "abc");
    rt.key(key(Key::Left));
    queue_text(&mut rt, "X");
    rt.frame(0.016);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .current_raw_markdown(),
        "开头abXc"
    );
    rt.key(key(Key::Right));
    queue_text(&mut rt, "def");
    rt.ime(rune::Ime::Commit("输入法".into()));
    queue_text(&mut rt, "ghi");
    rt.key(key(Key::Backspace));
    rt.key(key(Key::Enter));
    queue_text(&mut rt, "## 标题");
    rt.frame(0.016);
    rt.settle_all();
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.current_raw_markdown(), "开头abXcdef输入法gh\n## 标题");
    assert_eq!(ed.doc.heading_indices(), [1]);
    assert!(!rt.state.kb.tab_by_id(&id).unwrap().inline_title_focused);
}

#[test]
fn native_bursts_preserve_ime_composition_completion_and_last_line_following() {
    let (mut rt, id) = writing_scene("备忘。");
    rt.set_viewport((990., 520.), 1.);
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    let key = rt.presented_focus_key().unwrap().to_owned();
    let mut raw = "备忘。".to_owned();
    for _ in 0..100 {
        let part = "a009xyzq";
        queue_text(&mut rt, part);
        raw.push_str(part);
        rt.frame(0.016);
    }
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.current_raw_markdown(), raw);
    assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    let (row, _) = rt.presented(&key).expect("editable row");
    let (vp, _) = rt.presented(&format!("kb-p0-{id}-viewport")).unwrap();
    assert!(
        row[1] + row[3] <= vp[1] + vp[3] + 4.,
        "caret below viewport {row:?} {vp:?}"
    );
    queue_text(&mut rt, "abc");
    rt.ime(rune::Ime::Preedit("zhong".into(), Some((0, 5)), Vec::new()));
    rt.frame(0.016);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(ed.active_edit.preedit().is_some());
    assert_eq!(ed.doc.body_markdown(), format!("{raw}abc"));
    rt.ime(rune::Ime::Commit("中".into()));
    queue_text(&mut rt, "abc[[草稿");
    rt.frame(0.016);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.current_raw_markdown(), format!("{raw}abc中abc[[草稿"));
    assert!(crate::ui::kb::editor::active_completion_trigger(ed).is_some());
}

#[test]
fn navigating_after_a_wrapping_burst_matches_unbatched_input() {
    let run = |batch: bool, tail: u8| {
        let (mut rt, id) = writing_scene("准备");
        if batch {
            rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
        }
        queue_text(&mut rt, &"延长段落".repeat(32));
        rt.key(KeyEvent {
            key: Key::Up,
            mods: Mods::default(),
        });
        match tail {
            0 => queue_text(&mut rt, "New"),
            1 => rt.paste("粘贴"),
            _ => rt.ime(rune::Ime::Commit("中文".into())),
        }
        rt.frame(0.016);
        let tab = rt.state.kb.tab_by_id(&id).unwrap();
        (
            tab.editor.active_edit.text.clone(),
            tab.editor.active_edit.focus,
        )
    };
    for tail in 0..3 {
        let expected = run(false, tail);
        let actual = run(true, tail);
        assert_eq!(actual.1, expected.1, "incorrect caret for tail {tail}");
        assert_eq!(actual.0, expected.0);
    }
}

#[test]
fn closing_immediately_after_a_shared_frame_waits_for_all_the_text() {
    let root = tempfile::tempdir().unwrap();
    let body = "校对原文。";
    let (_profile, mut rt, id) = live_note(root.path(), "确认写入.md", body);
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    let edits = "没有丢失abc123";
    queue_text(&mut rt, edits);
    rt.key(KeyEvent {
        key: Key::Command('w'),
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    rt.frame(0.016);
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| s
        .kb
        .tab_by_id(&id)
        .is_none()));
    assert_eq!(
        std::fs::read_to_string(root.path().join("确认写入.md")).unwrap(),
        format!("{body}{edits}")
    );
}

#[test]
fn a_single_key_never_needs_a_second_frame_or_steals_the_following_composition() {
    let (mut rt, id) = writing_scene("记录");
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    rt.frame(0.);
    queue_text(&mut rt, "Z");
    rt.frame(0.016);
    assert!(rt.accessibility_json().to_string().contains("记录Z"));
    let editor = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(editor.doc.body_markdown(), "记录Z");
    assert_eq!(editor.doc.undo_len(), 1);
    queue_text(&mut rt, "P");
    rt.ime(rune::Ime::Preedit("shi".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.016);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert!(ed.active_edit.preedit().is_some());
    assert_eq!(ed.doc.body_markdown(), "记录ZP");
    rt.ime(rune::Ime::Commit("事".into()));
    rt.frame(0.016);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&id)
            .unwrap()
            .editor
            .doc
            .body_markdown(),
        "记录ZP事"
    );
}

#[test]
fn typing_then_page_down_in_the_same_frame_must_scroll_the_document() {
    let body = "开场\n\n第一段内容。\n\n".repeat(110);
    let run = |batch: bool| {
        let (mut rt, id) = writing_scene(&body);
        rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
        rt.frame(0.);
        queue_text(&mut rt, "Append");
        if !batch {
            rt.frame(0.016);
        }
        rt.key(KeyEvent {
            key: Key::PageDown,
            mods: Mods::default(),
        });
        rt.frame(0.016);
        rt.settle_all();
        rt.frame(0.);
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        assert_eq!(
            ed.current_raw_markdown(),
            body.replacen("开场", "开场Append", 1)
        );
        ed.scroll_y_cell.get()
    };
    let separate = run(false);
    let together = run(true);
    assert!(separate > 100., "separate {separate}");
    assert!(
        (separate - together).abs() < 2.,
        "separate {separate}, together {together}"
    );
}

#[test]
fn typing_without_an_idle_gap_saves_a_checkpoint_and_keeps_newer_input() {
    let root = tempfile::tempdir().unwrap();
    let file = "连续编辑.md";
    let (_profile, mut rt, id) = live_note(root.path(), file, "起点");
    let revision = rt.state.kb.tab_by_id(&id).unwrap().revision;
    rt.ime(rune::Ime::Commit("甲".into()));
    rt.frame(0.);
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        assert!(tab.dirty);
        // Simulate an ongoing run. One further keystroke must not reset its limit.
        tab.autosave = None;
        tab.schedule_autosave(Instant::now() - Duration::from_secs(11));
    });
    rt.ime(rune::Ime::Commit("乙".into()));
    rt.frame(0.);
    rt.update(|s, _| {
        assert!(
            s.poll_kb_autosave(),
            "continuous typing must not starve autosave"
        );
        assert!(!s.poll_kb_autosave(), "wait for the in-flight save");
    });
    rt.ime(rune::Ime::Commit("丙".into()));
    rt.frame(0.);
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.tab_by_id(&id).is_some_and(|t| t.revision > revision)
    }));
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(tab.editor.current_body_markdown(), "起点甲乙丙");
    assert!(
        tab.dirty,
        "the first reply must not mark the later input saved"
    );
    let path = root.path().join(file);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "起点甲乙");
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.tab_by_id(&id).is_some_and(|t| !t.dirty)
    }));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "起点甲乙丙");
}

#[test]
fn autosave_waits_for_composition_and_uses_the_earlier_deadline() {
    let (mut rt, id) = writing_scene("正文");
    let now = Instant::now();
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        tab.dirty = true;
        tab.autosave = None;
        tab.schedule_autosave(now);
        assert_eq!(tab.autosave_delay(now), Some(Duration::from_millis(500)));
        let at = now + Duration::from_millis(9750);
        tab.schedule_autosave(at);
        assert_eq!(tab.autosave_delay(at), Some(Duration::from_millis(250)));
        tab.source_missing = true;
        assert_eq!(tab.autosave_delay(now + Duration::from_secs(30)), None);
        tab.source_missing = false;
    });
    rt.ime(rune::Ime::Preedit("shi".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(tab.editor.active_edit.preedit().is_some());
    assert_eq!(tab.autosave_delay(now + Duration::from_secs(30)), None);
    rt.ime(rune::Ime::Commit("试".into()));
    rt.frame(0.);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(
        tab.autosave_delay(now + Duration::from_secs(30)),
        Some(Duration::ZERO)
    );
    assert_eq!(tab.editor.current_body_markdown(), "正文试");
}

#[test]
fn queued_chinese_commits_keep_their_boundaries_and_pending_candidates() {
    let (mut rt, id) = writing_scene("交班");
    rt.poll = Some(|s, _, tx| s.kb_poll_write_deadlines(tx));
    rt.frame(0.);
    let chunks = ["先", "核对", "日期", "，", "再", "看", "最后一句", "。"];
    for s in chunks {
        rt.ime(rune::Ime::Commit(s.into()));
    }
    rt.frame(0.016);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    let text = "交班先核对日期，再看最后一句。";
    assert_eq!(ed.current_raw_markdown(), text);
    assert_eq!(ed.active_edit.focus, text.len());
    assert_eq!(ed.doc.undo_len(), chunks.len());
    assert!(rt.accessibility_json().to_string().contains(text));
    // Composition commits belong to the input method. Do not combine
    // their individual undo records into one large replacement.
    for n in (0..chunks.len()).rev() {
        cmd(&mut rt, 'z', false);
        let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
        assert_eq!(
            ed.current_raw_markdown(),
            format!("交班{}", chunks[..n].concat())
        );
    }
    for _ in chunks {
        cmd(&mut rt, 'z', true);
    }
    rt.ime(rune::Ime::Preedit("hao".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.016);
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(tab.editor.active_edit.preedit().is_some());
    assert_eq!(tab.editor.current_raw_markdown(), text);
    assert_eq!(
        tab.autosave_delay(Instant::now() + Duration::from_secs(12)),
        None
    );
    rt.ime(rune::Ime::Commit("好".into()));
    rt.frame(0.016);
    let ed = &rt.state.kb.tab_by_id(&id).unwrap().editor;
    assert_eq!(ed.current_raw_markdown(), format!("{text}好"));
    assert_eq!(ed.doc.undo_len(), chunks.len() + 1);
}
