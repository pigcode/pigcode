use super::*;
type Desk = Runtime<DesktopState>;
const WAIT: Duration = Duration::from_secs(7);

fn paint(rt: &mut Desk) {
    for _ in 0..3 {
        rt.frame(0.05);
    }
    rt.settle_all();
    rt.frame(0.);
}

fn key(rt: &mut Desk, ch: char) {
    rt.key(KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    paint(rt);
}

fn edit_owner(rt: &mut Desk) {
    rt.click("kb-prop-toggle-p0");
    paint(rt);
    rt.click("kb-prop-val-p0-owner");
    paint(rt);
    assert_eq!(rt.presented_focus_key(), Some("kb-prop-edit-input-owner"));
    rt.paste("新负责人");
    paint(rt);
}

#[test]
fn an_unconfirmed_property_is_part_of_save_close_and_switching_fields() {
    for action in ["save", "close", "field"] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("复核.md");
        let (_profile, mut rt, id) = writing::live_note(
            root.path(),
            "复核.md",
            "---\nowner: 初始值 # 作者\nstage: 草稿\n---\n正文",
        );
        paint(&mut rt);
        edit_owner(&mut rt);
        assert!(rt.state.kb.focused_tab().unwrap().has_pending_changes());
        match action {
            "save" => key(&mut rt, 's'),
            "close" => key(&mut rt, 'w'),
            _ => {
                rt.click("kb-prop-val-p0-stage");
                paint(&mut rt);
            }
        }
        assert!(
            poll_until(&mut rt, WAIT, |s| {
                let ok = std::fs::read_to_string(&path).unwrap().contains("新负责人");
                ok && if action == "close" {
                    s.kb.tabs.is_empty()
                } else {
                    s.kb.tab_by_id(&id)
                        .is_some_and(|t| !t.dirty && t.save_in_flight_seq.is_none())
                }
            }),
            "{action} {:?}",
            std::fs::read_to_string(&path).unwrap()
        );
        let saved = std::fs::read_to_string(path).unwrap();
        assert!(saved.contains("# 作者") && saved.ends_with("正文"));
    }
}

#[test]
fn invalid_properties_keep_the_draft_and_block_close() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) = writing::live_note(root.path(), "记录.md", "内容");
    rt.update(|s, _| {
        s.kb_start_add_property(0);
        let d = &mut s.kb.tab_by_id_mut(&id).unwrap().prop_draft;
        d.adding_key.replace_text("bad:name");
        d.adding_val.replace_text("保留");
        s.kb_close_tab(0, &id);
    });
    let tab = rt
        .state
        .kb
        .tab_by_id(&id)
        .expect("invalid edits should keep their tab");
    assert!(tab.prop_draft.adding_open);
    assert_eq!(tab.prop_draft.adding_val.text, "保留");
    assert_eq!(
        std::fs::read_to_string(root.path().join("记录.md")).unwrap(),
        "内容"
    );
}

#[test]
fn a_disappearing_source_can_be_rescued_and_typing_during_copy_survives() {
    let root = tempfile::tempdir().unwrap();
    let initial = "---\nowner: 林 # 来源\n---\n原文";
    let (_profile, mut rt, id) = writing::live_note(root.path(), "出差.md", initial);
    let old = root.path().join("出差.md");
    let moved = root.path().join("已移走.txt");
    std::fs::rename(&old, &moved).unwrap();
    rt.paste("（保留本地修改）");
    paint(&mut rt);
    rt.update(|s, _| s.kb_save_tab_now(&id));
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(
            |t| t.save_error.is_some() && t.save_in_flight_seq.is_none()
        )));
    paint(&mut rt);
    assert!(rt.find(&format!("kb-recover-copy-{id}")).is_some());
    rt.click(&format!("kb-recover-copy-{id}"));
    paint(&mut rt);
    rt.update(|s, tx| {
        let t = s.kb.tab_by_id(&id).unwrap();
        let b = &t.editor.doc.blocks()[0];
        s.kb_editor_focus_block_from_doc(0, &id, b.id, b.raw.len(), b.raw.len(), tx);
    });
    paint(&mut rt);
    rt.paste("（副本保存期间续写）");
    paint(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| t.rel_path != "出差.md"
            && !t.dirty
            && t.save_in_flight_seq.is_none())));
    let t = rt.state.kb.tab_by_id(&id).unwrap();
    let copy = std::fs::read_to_string(root.path().join(&t.rel_path)).unwrap();
    assert!(
        copy.contains("原文（保留本地修改）（副本保存期间续写）") && copy.contains("# 来源"),
        "{copy}"
    );
    assert!(!old.exists());
    assert_eq!(std::fs::read_to_string(moved).unwrap(), initial);
    rt.update(|s, _| s.kb_close_tab(0, &id));
    assert!(rt.state.kb.tabs.is_empty());
}

#[test]
fn deliberately_collapsed_tree_survives_a_real_restart() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("案例")).unwrap();
    std::fs::write(root.path().join("案例/备忘.md"), "记录").unwrap();
    let (profile, mut rt, _) = writing::live_note(root.path(), "首页.md", "开始");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.caches[&kb].tree_loaded));
    paint(&mut rt);
    if rt.find("kb-tree-note-案例/备忘.md").is_some() {
        rt.click("kb-tree-dir-案例");
        paint(&mut rt);
    }
    assert!(rt.state.kb.caches[&kb].expanded_folders.is_empty());
    rt.update(|s, _| s.kb_save_workspace());
    drop(rt);
    let mut rt = live_kb_runtime_at(profile.path());
    rt.update(|s, _| s.open_kb_workspace());
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .caches
        .get(&kb)
        .is_some_and(|c| c.tree_loaded)
        && s.kb.focused_tab().is_some()));
    paint(&mut rt);
    assert!(
        rt.find("kb-tree-note-案例/备忘.md").is_none(),
        "closed folder reopened"
    );
}

#[test]
fn saving_or_cancelling_a_property_does_not_move_typing_to_the_filename() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) =
        writing::live_note(root.path(), "保留文件名.md", "---\nowner: 小李\n---\n正文");
    paint(&mut rt);
    edit_owner(&mut rt);
    key(&mut rt, 's');
    assert_eq!(rt.presented_focus_key(), Some("kb-workspace-root"));
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| !t.has_pending_changes())));
    rt.click("kb-prop-val-p0-owner");
    paint(&mut rt);
    rt.paste("忽略");
    paint(&mut rt);
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    paint(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("kb-workspace-root"));
    rt.click("kb-prop-add-btn-p0");
    paint(&mut rt);
    rt.paste("priority");
    paint(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    paint(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("kb-prop-add-val-input"));
    rt.paste("3");
    paint(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    paint(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("kb-workspace-root"));
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .tab_by_id(&id)
        .is_some_and(|t| !t.has_pending_changes())));
    let disk = std::fs::read_to_string(root.path().join("保留文件名.md")).unwrap();
    assert!(
        disk.contains("priority:") && disk.contains("新负责人") && !disk.contains("忽略"),
        "{disk}"
    );
    assert_eq!(
        rt.state.kb.tab_by_id(&id).unwrap().inline_title_edit.text,
        "保留文件名"
    );
}

#[test]
fn template_previews_a_unique_filename_and_keeps_the_form_until_success() {
    let root = tempfile::tempdir().unwrap();
    let meta = root.path().join(".pigcode-kb/templates");
    std::fs::create_dir_all(&meta).unwrap();
    std::fs::write(meta.join("week.md"), "## {{title}}\n\n- [ ] 复查").unwrap();
    let (_profile, mut rt, _) = writing::live_note(root.path(), "周报.md", "原来的周报");
    let kb = rt.state.kb.active_kb_id.clone().unwrap();
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.caches[&kb]
        .templates
        .len()
        == 1));
    rt.update(|s, _| s.kb_open_apply_template_modal());
    paint(&mut rt);
    rt.paste("周报");
    paint(&mut rt);
    assert_eq!(rt.state.kb.template_apply_draft.suggested, "周报 2.md");
    rt.click("kb-tpl-path-input");
    rt.paste("周报.md");
    paint(&mut rt);
    rt.click("kb-tpl-submit");
    paint(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .template_apply_draft
        .error
        .is_some()));
    assert!(rt.find("kb-tpl-error").is_some());
    assert_eq!(rt.state.kb.template_apply_draft.title.text, "周报");
    assert_eq!(
        std::fs::read_to_string(root.path().join("周报.md")).unwrap(),
        "原来的周报"
    );
    rt.update(|s, tx| {
        s.kb.template_apply_draft.target_rel_path.replace_text("");
        tx.focus("kb-tpl-title-input", false);
    });
    paint(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    paint(&mut rt);
    assert!(poll_until(&mut rt, WAIT, |s| s.kb.manage_modal.is_none()
        && s.kb
            .focused_tab()
            .is_some_and(|t| t.rel_path == "周报 2.md")));
    assert!(
        std::fs::read_to_string(root.path().join("周报 2.md"))
            .unwrap()
            .contains("## 周报")
    );
}
