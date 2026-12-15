use super::*;

#[test]
fn a_deleted_bookmark_restores_the_note_instead_of_opening_a_dead_link() {
    let folder = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) = writing::live_note(folder.path(), "验收记录.md", "原文保留。");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    rt.update(|s, _| {
        s.kb.sidebar_bookmarks_open = true;
        s.kb_toggle_bookmark(kb.clone(), "验收记录.md".into(), "验收记录".into());
    });
    let wait = Duration::from_secs(8);
    assert!(poll_until(&mut rt, wait, |s| !s.kb.caches[&kb]
        .bookmarks
        .is_empty()));
    rt.frame(0.);
    assert!(rt.find("kb-bookmark-0").is_some());
    rt.update(|s, _| s.kb_delete_note(kb.clone(), "验收记录.md".into()));
    assert!(poll_until(&mut rt, wait, |s| !s.kb.caches[&kb]
        .trash
        .is_empty()
        && s.kb.caches[&kb].note_summaries.is_empty()));
    rt.frame(0.);
    assert!(
        rt.find("kb-bookmark-0").is_none(),
        "dead link still actionable"
    );
    assert!(rt.find("kb-bookmark-restore-0").is_some());
    rt.click("kb-bookmark-restore-0");
    assert!(poll_until(&mut rt, wait, |s| s.kb.caches[&kb]
        .trash
        .is_empty()
        && s.kb
            .focused_tab()
            .is_some_and(|tab| tab.rel_path == "验收记录.md")));
    rt.frame(0.);
    assert!(rt.find("kb-bookmark-0").is_some());
    assert!(rt.find("kb-bookmark-restore-0").is_none());
    assert_eq!(
        rt.state
            .kb
            .focused_tab()
            .unwrap()
            .editor
            .current_raw_markdown(),
        "原文保留。"
    );
}

#[test]
fn rename_history_explains_the_destination_and_requires_an_explicit_choice() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    state.kb.inspector.open = true;
    state.kb.inspector.tab = KbInspectorTab::History;
    let snap = &mut state.kb.inspector.history[0];
    let target = "归档/改名前的名称.md";
    snap.rel_path = target.into();
    let key = snap.id.0.clone();
    state.kb.inspector.selected_snapshot_diff = Some(pigcode_protocol::kb::KbHistoryDiffResult {
        snapshot: snap.clone(),
        against_snapshot_id: None,
        unified_diff: String::new(),
        snapshot_content: String::new(),
    });
    let mut rt = Runtime::new(state, view, (1360., 860.), Env::new(false, 1.));
    rt.frame(0.);
    let visible = |rt: &Runtime<DesktopState>| {
        rt.elements()
            .into_iter()
            .filter_map(|e| e.text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        visible(&rt).contains(target),
        "an empty text diff can still rename a file"
    );
    for (button, expected) in [("restore", "恢复此版本"), ("batch", "恢复整组")] {
        rt.click(&format!("kb-hist-{button}-btn-{key}"));
        rt.frame(0.);
        rt.frame(0.);
        assert!(rt.find("kb-history-confirm").is_some());
        assert_eq!(rt.presented_focus_key(), Some("kb-history-cancel"));
        let ui = visible(&rt);
        assert!(
            ui.contains(target)
                && ui.contains("adr/ADR-0001 知识库架构总览.md")
                && ui.contains(expected)
        );
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.);
        assert!(rt.find("kb-history-confirm").is_none());
        assert_eq!(
            rt.state.kb.focused_tab().unwrap().rel_path,
            "adr/ADR-0001 知识库架构总览.md"
        );
    }
}

#[test]
fn a_trash_entry_does_not_hide_a_live_note_with_the_same_path() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    let cache = state
        .kb
        .caches
        .get_mut(state.kb.active_kb_id.as_ref().unwrap())
        .unwrap();
    cache.trash[0].original_path = cache.bookmarks[0].target.clone();
    state.kb.sidebar_bookmarks_open = true;
    let mut rt = Runtime::new(state, view, (1200., 760.), Env::new(true, 1.));
    rt.frame(0.);
    assert!(rt.find("kb-bookmark-0").is_some());
    assert!(rt.find("kb-bookmark-restore-0").is_none());
}

#[test]
fn a_previous_library_read_cannot_displace_the_new_library_home() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let (_profile, mut rt, old) = writing::live_note(first.path(), "旧库.md", "原库正文");
    let kb = rt.state.kb.focused_tab().unwrap().kb_id.clone();
    let host = rt.state.local_host_id.clone().unwrap();
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: host.clone(),
            params: KbRegisterParams {
                root_path: second.path().to_string_lossy().into_owned(),
                name: Some("新库".into()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .active_kb_id
        .as_ref()
        .is_some_and(|id| id != &kb)));
    assert!(rt.state.kb.focused_tab().is_none());
    let fresh = rt.state.kb.active_kb_id.clone().unwrap();
    rt.update(|s, _| {
        s.kb_switch_library(kb.clone());
        s.kb_open_note(host.clone(), kb.clone(), "旧库.md".into(), 0, true, None);
        s.kb_switch_library(fresh.clone());
        s.kb_open_data_view(None, 0);
    });
    assert!(poll_until(&mut rt, Duration::from_secs(8), |s| s
        .kb
        .tabs
        .iter()
        .any(|tab| tab.kb_id == fresh
            && tab
                .data_view
                .as_ref()
                .is_some_and(|dv| dv.result.is_some()))));
    assert_eq!(rt.state.kb.focused_tab().unwrap().kb_id, fresh);
    assert!(rt.state.kb.tab_by_id(&old).is_some());
}

#[test]
fn bookmark_feedback_follows_host_confirmation_even_with_a_collapsed_section() {
    let folder = tempfile::tempdir().unwrap();
    let (_profile, mut rt, _) = writing::live_note(folder.path(), "核对.md", "不改正文。");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    for (added, message) in [(true, "已添加书签"), (false, "已取消书签")] {
        rt.update(|s, _| {
            s.kb.sidebar_bookmarks_open = false;
            s.toast_message = None;
            s.kb_toggle_bookmark(kb.clone(), "核对.md".into(), "核对".into());
            assert!(s.toast_message.is_none());
        });
        assert!(poll_until(&mut rt, Duration::from_secs(6), |s| {
            let present = s.kb.caches[&kb]
                .bookmarks
                .iter()
                .any(|b| b.kind == "note" && b.target == "核对.md");
            present == added && s.toast_message.as_deref() == Some(message)
        }));
        assert!(!rt.state.kb.sidebar_bookmarks_open);
    }
    assert_eq!(
        std::fs::read_to_string(folder.path().join("核对.md")).unwrap(),
        "不改正文。"
    );
}

#[test]
fn late_history_replies_do_not_reopen_a_closed_preview_or_replace_a_newer_revision() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::kb::KbHistoryDiffResult;
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    let tab = s.kb.focused_tab().unwrap();
    let (kb, note, rev) = (tab.kb_id.clone(), tab.note_key.clone(), tab.revision);
    let snap = s.kb.inspector.history[0].clone();
    let result = || BridgeEvent::KbHistoryDiffLoaded {
        revision: rev,
        kb_id: kb.clone(),
        snapshot_id: snap.id.clone(),
        diff: Ok(Box::new(KbHistoryDiffResult {
            snapshot: snap.clone(),
            against_snapshot_id: None,
            unified_diff: "+已更新".into(),
            snapshot_content: String::new(),
        })),
    };
    s.kb_load_history_diff(kb.clone(), snap.id.clone());
    assert_eq!(s.kb.inspector.pending_diff.as_ref(), Some(&snap.id));
    s.kb_load_history_diff(kb.clone(), snap.id.clone());
    s.apply_bridge_event(result());
    assert!(s.kb.inspector.selected_snapshot_diff.is_none());
    s.kb_load_history_diff(kb.clone(), snap.id.clone());
    s.apply_bridge_event(result());
    assert!(s.kb.inspector.selected_snapshot_diff.is_some());
    s.kb_load_history_diff(kb.clone(), snap.id.clone());
    assert!(s.kb.inspector.selected_snapshot_diff.is_none());
    let list = |revision, snapshots| BridgeEvent::KbHistoryLoaded {
        kb_id: kb.clone(),
        note_key: Some(note.clone()),
        revision,
        snapshots,
    };
    s.kb.inspector.history_loading = true;
    s.apply_bridge_event(list(rev + 1, Ok(Vec::new())));
    assert!(!s.kb.inspector.history.is_empty() && s.kb.inspector.history_loading);
    s.apply_bridge_event(list(rev, Err("断开".into())));
    assert!(s.kb.inspector.history_failed && !s.kb.inspector.history_loading);
    s.kb.inspector.open = true;
    s.kb.inspector.tab = KbInspectorTab::History;
    let mut rt = Runtime::new(s, view, (1360., 860.), Env::new(false, 1.));
    rt.frame(0.);
    assert!(rt.find("kb-history-retry").is_some());
    rt.update(|s, _| s.apply_bridge_event(list(rev, Ok(vec![snap.clone()]))));
    rt.frame(0.);
    assert!(rt.find("kb-history-retry").is_none());
    assert!(rt.find(&format!("kb-hist-diff-btn-{}", snap.id)).is_some());
}

#[test]
fn the_last_line_of_a_long_diff_is_reachable_and_the_user_can_collapse_it() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.kb.inspector.open = true;
    s.kb.inspector.tab = KbInspectorTab::History;
    let snap = s.kb.inspector.history[0].clone();
    let btn = format!("kb-hist-diff-btn-{}", snap.id);
    let scroll = format!("kb-diff-history-{}-scroll", snap.id);
    let raw = format!(
        "--- 旧版\n+++ 现在\n@@ -1,0 +1,3001 @@\n{}+最后一处改动\n",
        "+新增\n".repeat(3000)
    );
    s.kb.inspector.selected_snapshot_diff = Some(pigcode_protocol::kb::KbHistoryDiffResult {
        snapshot: snap,
        against_snapshot_id: None,
        unified_diff: raw,
        snapshot_content: String::new(),
    });
    let mut rt = Runtime::new(s, view, (1360., 860.), Env::new(false, 1.));
    let settle = |rt: &mut Runtime<DesktopState>| {
        rt.frame(0.);
        rt.frame(0.1);
        rt.settle_all();
        rt.frame(0.);
    };
    settle(&mut rt);
    assert!(rt.find(&scroll).is_some());
    assert!(rt.elements().len() < 1000);
    rt.update(|_, tx| tx.scroll_to_instant(scroll.clone(), 0., 200_000.));
    settle(&mut rt);
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("+最后一处改动"))
    );
    assert!(rt.elements().len() < 1000);
    rt.click(&btn);
    settle(&mut rt);
    assert!(rt.state.kb.inspector.selected_snapshot_diff.is_none());
    assert!(rt.find(&scroll).is_none());
}

#[test]
fn deleting_across_libraries_keeps_context_and_offers_a_scoped_undo() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (name, data) = ("同名.md", "只恢复这个库的内容。");
    let original = "不能切回的另一个库。";
    std::fs::write(b.path().join(name), data).unwrap();
    std::fs::write(b.path().join("参考.md"), "待阅读").unwrap();
    let (_profile, mut rt, first_id) = writing::live_note(a.path(), name, original);
    let first = rt.state.kb.active_kb().unwrap().clone();
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: first.host_id.clone(),
            params: KbRegisterParams {
                root_path: b.path().to_string_lossy().into_owned(),
                name: Some("交接".into()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        })
    });
    let wait = Duration::from_secs(10);
    assert!(poll_until(&mut rt, wait, |s| s.kb.kbs.len() == 2));
    let second = rt
        .state
        .kb
        .kbs
        .iter()
        .find(|k| k.id != first.id)
        .unwrap()
        .clone();
    let kb = &second.id;
    rt.update(|s, _| s.kb_switch_library(kb.clone()));
    for path in ["参考.md", name] {
        rt.update(|s, _| {
            s.kb_open_note(
                second.host_id.clone(),
                kb.clone(),
                path.into(),
                0,
                true,
                None,
            )
        });
        assert!(poll_until(&mut rt, wait, |s| s
            .kb
            .focused_tab()
            .is_some_and(|t| &t.kb_id == kb && t.rel_path == path)));
    }
    rt.update(|s, _| s.kb_delete_note(kb.clone(), name.into()));
    assert!(poll_until(&mut rt, wait, |s| !s.kb.caches[kb]
        .trash
        .is_empty()));
    assert_eq!(rt.state.kb.active_kb_id.as_ref(), Some(kb));
    assert_eq!(rt.state.kb.focused_tab().unwrap().rel_path, "参考.md");
    let action = "kb-toast-undo-trash";
    rt.frame(0.);
    assert!(rt.find(action).is_some());
    assert!(!b.path().join(name).exists());
    rt.click(action);
    assert!(poll_until(&mut rt, wait, |s| s.kb.caches[kb]
        .trash
        .is_empty()
        && s.kb
            .focused_tab()
            .is_some_and(|t| &t.kb_id == kb && t.rel_path == name)));
    assert_eq!(std::fs::read_to_string(b.path().join(name)).unwrap(), data);
    rt.frame(0.);
    assert!(rt.find(action).is_none());
    let other = rt.state.kb.find_tab_for_note(kb, "参考.md").unwrap().1;
    rt.update(|s, _| s.kb_close_tab(0, &other));
    rt.update(|s, _| s.kb_delete_note(kb.clone(), name.into()));
    assert!(poll_until(&mut rt, wait, |s| !s.kb.caches[kb]
        .trash
        .is_empty()));
    assert_eq!(rt.state.kb.active_kb_id.as_ref(), Some(kb));
    assert!(
        rt.state.kb.focused_tab().is_none(),
        "show this library's home"
    );
    assert!(rt.state.kb.tab_by_id(&first_id).is_some());
    assert_eq!(
        std::fs::read_to_string(a.path().join(name)).unwrap(),
        original
    );
    rt.update(|s, _| s.show_toast("新的无关消息"));
    rt.frame(0.);
    assert!(
        rt.find(action).is_none(),
        "a different toast must not undo a delete"
    );
}

#[test]
fn deleting_a_temporary_pair_closes_the_reader_and_protects_edits_after_dispatch() {
    let folder = tempfile::tempdir().unwrap();
    let (_profile, mut rt, id) =
        writing::live_note(folder.path(), "小记.md", "正文\n## 小节\n片段");
    rt.update(|s, _| assert!(s.kb_compare_chapter(0)));
    assert!(poll_until(&mut rt, Duration::from_secs(9), |s| s
        .kb
        .pane_active_tab(1)
        .is_some()));
    let kb = &mut rt.state.kb;
    let library = kb.active_kb_id.clone().unwrap();
    let tab = kb.tab_by_id_mut(&id).unwrap();
    tab.editor.reload_markdown("还没有写入的最后一句");
    tab.dirty = true;
    kb.detach_deleted(&library, "小记.md");
    assert_eq!(kb.split_mode, KbSplitMode::Single);
    assert!(kb.panes[1].tab_ids.is_empty());
    let writer = kb.focused_tab().unwrap();
    assert_eq!(writer.id, id);
    assert!(writer.dirty && writer.source_missing);
    assert_eq!(writer.editor.current_raw_markdown(), "还没有写入的最后一句");
}

#[test]
fn restoring_while_the_delete_was_in_flight_keeps_typing_and_can_save_again() {
    let wait = Duration::from_secs(9);
    let root = tempfile::tempdir().unwrap();
    let name = "交接.md";
    let (_profile, mut rt, id) = writing::live_note(root.path(), name, "未完成");
    let kb = rt.state.kb.focused_tab().unwrap().kb_id.clone();
    rt.update(|s, _| s.kb_delete_note(kb.clone(), name.into()));
    // The host has not been polled for the reply yet.
    rt.ime(rune::Ime::Commit("的验收".into()));
    rt.frame(0.);
    assert!(poll_until(&mut rt, wait, |s| !s.kb.caches[&kb]
        .trash
        .is_empty()));
    let writer = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(writer.dirty && writer.source_missing);
    let trash = rt.state.kb.caches[&kb].trash[0].id.clone();
    rt.update(|s, _| s.kb_restore_trash_item(kb.clone(), trash));
    assert!(poll_until(&mut rt, wait, |s| s.kb.caches[&kb]
        .trash
        .is_empty()
        && s.toast_message
            .as_ref()
            .is_some_and(|m| m.contains("已从回收站恢复"))));
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert!(
        !tab.source_missing,
        "restored original is still marked missing"
    );
    assert_eq!(tab.editor.current_raw_markdown(), "未完成的验收");
    assert_eq!(tab.editor.doc.undo_len(), 1);
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, wait, |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| !t.dirty
            && t.save_in_flight_seq.is_none()
            && t.conflict.is_none())));
    assert_eq!(
        std::fs::read_to_string(root.path().join(name)).unwrap(),
        "未完成的验收"
    );
}

#[test]
fn a_different_restore_cannot_claim_a_pending_draft_at_the_same_path() {
    use pigcode_protocol::kb::KbNoteDetail;
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    let tab = s.kb.focused_tab().unwrap();
    let (host, kb, id, rev) = (
        tab.host_id.clone(),
        tab.kb_id.clone(),
        tab.id.clone(),
        tab.revision,
    );
    let mut summary = s.kb.caches[&kb]
        .note_summaries
        .iter()
        .find(|n| n.rel_path == tab.rel_path)
        .unwrap()
        .clone();
    summary.revision = rev + 1;
    let mut detail = KbNoteDetail {
        summary,
        raw_content: "同名的另一个版本".into(),
        body: "同名的另一个版本".into(),
        content_sha256: "other-content".into(),
        properties: Default::default(),
        source: None,
        diagnostics: Vec::new(),
        anchors: Vec::new(),
    };
    let tab = s.kb.tab_by_id_mut(&id).unwrap();
    tab.editor.reload_markdown("本地修改");
    tab.dirty = true;
    tab.source_missing = true;
    tab.content_sha256 = "saved-base".into();
    s.kb.reconnect_restored(&host, &kb, &detail);
    assert!(s.kb.tab_by_id(&id).unwrap().source_missing);
    detail.content_sha256 = "saved-base".into();
    detail.summary.note_key = "other-note".into();
    s.kb.reconnect_restored(&host, &kb, &detail);
    let tab = s.kb.tab_by_id(&id).unwrap();
    assert!(tab.source_missing && tab.dirty);
    assert_eq!(tab.revision, rev);
    assert_eq!(tab.editor.current_raw_markdown(), "本地修改");
}
