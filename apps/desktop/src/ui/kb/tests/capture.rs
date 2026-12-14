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
fn quick_tasks_handle_multiple_lines_and_hidden_drafts_survive_restart() {
    let (root, profile, mut rt, _) = setup();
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
    rt.update(|s, tx| {
        let can_leave = s.kb_request_exit(crate::ui::kb::ExitIntent::Quit, tx);
        assert!(
            can_leave || s.kb.pending_exit.is_some(),
            "a saved draft should not require publishing or discarding on quit"
        );
    });
    let end = Instant::now() + Duration::from_secs(6);
    while rt.state.kb.pending_exit.is_some() {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.);
        assert!(Instant::now() < end, "quit did not finish saving");
    }
    assert!(!rt.state.kb.capture.open);
    drop(rt);
    let mut rt = restart(profile.path());
    wait_for(&mut rt, "kb-nav-draft");
    rt.click("kb-nav-capture");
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

fn wait_for(rt: &mut Desk, key: &str) {
    let end = Instant::now() + Duration::from_secs(7);
    loop {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.01);
        if rt.find(key).is_some() {
            settle(rt);
            return;
        }
        assert!(Instant::now() < end, "missing {key}");
        std::thread::sleep(Duration::from_millis(12));
    }
}
fn restart(profile: &std::path::Path) -> Box<Desk> {
    let mut rt = live_kb_runtime_at(profile);
    rt.update(|s, _| s.open_kb_workspace());
    wait_for(&mut rt, "kb-nav-capture");
    Box::new(rt)
}
#[test]
fn reopening_after_interruption_restores_the_local_capture_without_publishing() {
    let (root, profile, mut rt, _) = setup();
    press(&mut rt, Key::Command('n'), true);
    rt.click("kb-capture-task");
    settle(&mut rt);
    rt.click("kb-capture-title");
    rt.paste("中断后从这里继续");
    settle(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    rt.paste("复查长文 📝\n和小林核对发布清单");
    settle(&mut rt);
    wait_for(&mut rt, "kb-capture-saved");
    drop(rt); // Simulate teardown without a window-close or application-exit hook.
    assert!(!root.path().join("归档/收件箱/中断后从这里继续.md").exists());
    let mut rt = restart(profile.path());
    wait_for(&mut rt, "kb-nav-draft");
    assert!(
        rt.find("kb-capture-card").is_none(),
        "never interrupt another editor on boot"
    );
    rt.click("kb-nav-capture");
    settle(&mut rt);
    let ax = rt.accessibility_json().to_string();
    for visible in [
        "中断后从这里继续",
        "复查长文 📝",
        "和小林核对发布清单",
        "归档/收件箱",
    ] {
        assert!(ax.contains(visible), "missing {visible}");
    }
    press(&mut rt, Key::Enter, false);
    let file = root.path().join("归档/收件箱/中断后从这里继续.md");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| file
        .is_file()
        && !s.kb.capture.open));
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "- [ ] 复查长文 📝\n- [ ] 和小林核对发布清单"
    );
    drop(rt);
    let mut rt = restart(profile.path());
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(
        !rt.accessibility_json()
            .to_string()
            .contains("和小林核对发布清单")
    );
}

#[test]
fn if_a_note_exists_before_the_window_gets_the_reply_restart_reconciles_its_receipt() {
    let (root, profile, mut rt, _) = setup();
    let path = root.path().join("归档/收件箱/回执验证.md");
    press(&mut rt, Key::Command('n'), true);
    rt.paste("回执验证\n落盘后再退出。");
    settle(&mut rt);
    wait_for(&mut rt, "kb-capture-saved");
    press(&mut rt, Key::Enter, false);
    let until = Instant::now() + Duration::from_secs(6);
    while rt.find("kb-capture-submitting").is_none() && !path.exists() {
        rt.update(|s, _| {
            s.poll_runtime();
        });
        rt.frame(0.);
        assert!(Instant::now() < until);
    }
    // Freeze the UI while the actual in-process host completes the request.
    while !path.exists() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        rt.state.kb.capture.open,
        "host reply must not have reached the UI yet"
    );
    drop(rt);
    let mut rt = restart(profile.path());
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb_active_capture_draft()
        .is_none()));
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(
        !rt.accessibility_json()
            .to_string()
            .contains("落盘后再退出。")
    );
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "回执验证\n落盘后再退出。"
    );
}

#[test]
fn changing_the_capture_destination_moves_only_that_draft_and_preserves_other_libraries() {
    let (_root, profile, mut rt, _) = setup();
    let second = tempfile::tempdir().unwrap();
    let first = rt.state.kb.active_kb().unwrap().clone();
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: first.host_id.clone(),
            params: KbRegisterParams {
                root_path: second.path().to_string_lossy().into_owned(),
                name: Some("另一个库".into()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            },
        })
    });
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| s
        .kb
        .kbs
        .len()
        == 2));
    let other = rt
        .state
        .kb
        .kbs
        .iter()
        .find(|k| k.id != first.id)
        .unwrap()
        .id
        .clone();
    rt.update(|s, _| s.kb_switch_library(first.id.clone()));
    settle(&mut rt);
    let pos = rt.state.kb.kbs.iter().position(|k| k.id == other).unwrap();
    let dest = format!("kb-capture-target-{pos}");
    rt.click("kb-nav-capture");
    rt.paste("要留给另一个库的草稿");
    settle(&mut rt);
    rt.click("kb-capture-destination");
    settle(&mut rt);
    rt.click(&dest);
    settle(&mut rt);
    wait_for(&mut rt, "kb-capture-saved");
    rt.click("kb-capture-close");
    settle(&mut rt);
    assert!(
        rt.find("kb-nav-draft").is_none(),
        "old library must not keep a copy"
    );
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(
        !rt.accessibility_json()
            .to_string()
            .contains("要留给另一个库的草稿")
    );
    rt.paste("当前库未提交的记录");
    settle(&mut rt);
    rt.click("kb-capture-destination");
    settle(&mut rt);
    rt.click(&dest);
    settle(&mut rt);
    assert!(rt.accessibility_json().to_string().contains("已有草稿"));
    rt.click("kb-capture-close");
    settle(&mut rt);
    wait_for(&mut rt, "kb-nav-drafts");
    drop(rt);
    let mut rt = restart(profile.path());
    rt.update(|s, _| s.kb_switch_library(other));
    settle(&mut rt);
    rt.click("kb-nav-capture");
    settle(&mut rt);
    let ax = rt.accessibility_json().to_string();
    assert!(ax.contains("要留给另一个库的草稿"));
    assert!(!ax.contains("当前库未提交的记录"));
    rt.click("kb-capture-discard");
    settle(&mut rt);
    rt.click("kb-capture-confirm");
    settle(&mut rt);
    drop(rt);
    let mut rt = restart(profile.path());
    rt.update(|s, _| s.kb_switch_library(first.id.clone()));
    settle(&mut rt);
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("当前库未提交的记录")
    );
    assert!(
        !rt.accessibility_json()
            .to_string()
            .contains("要留给另一个库的草稿")
    );
    rt.click("kb-capture-close");
    settle(&mut rt);
    assert_eq!(rt.state.kb.local.drafts().len(), 1);
    let other = rt
        .state
        .kb
        .kbs
        .iter()
        .find(|k| k.id != first.id)
        .unwrap()
        .id
        .clone();
    rt.update(|s, _| s.kb_switch_library(other.clone()));
    settle(&mut rt);
    rt.click("kb-nav-drafts");
    settle(&mut rt);
    rt.click("kb-draft-open-0");
    settle(&mut rt);
    press(&mut rt, Key::Enter, false);
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| !s
        .kb
        .capture
        .open
        && s.kb.local.drafts().is_empty()));
    assert_eq!(rt.state.kb.active_kb_id, Some(other));
    assert!(rt.state.toast_message.as_ref().is_some_and(
        |msg| msg.contains(&first.name) && msg.contains("归档/收件箱/当前库未提交的记录.md")
    ));
}

fn writing_settings(rt: &mut Desk) {
    rt.update(|s, _| {
        s.kb.settings_open = true;
        s.kb.settings_tab = KbSettingsTab::Writing;
    });
    settle(rt);
}
#[test]
fn opting_out_of_autosave_never_discards_a_draft_without_consent() {
    let (_root, profile, mut rt, _) = setup();
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.paste("一份未公开的草稿");
    wait_for(&mut rt, "kb-capture-saved");
    rt.click("kb-capture-close");
    settle(&mut rt);
    writing_settings(&mut rt);
    assert!(rt.find("kb-settings-draft-autosave").is_some());
    rt.click("kb-settings-draft-autosave");
    settle(&mut rt);
    assert!(rt.find("kb-settings-draft-confirm-off").is_some());
    rt.click("kb-settings-draft-cancel-off");
    settle(&mut rt);
    assert!(rt.state.kb.local.autosave());
    rt.click("kb-settings-draft-autosave");
    settle(&mut rt);
    rt.click("kb-settings-draft-confirm-off");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| !s
        .kb
        .local
        .autosave()
        && s.kb.local.durable()));
    rt.update(|s, tx| {
        s.kb.settings_open = false;
        assert!(!s.kb_request_exit(crate::ui::kb::ExitIntent::Quit, tx));
    });
    settle(&mut rt);
    assert!(rt.find("kb-capture-session-only").is_some());
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("一份未公开的草稿")
    );
    drop(rt);
    let mut rt = restart(profile.path());
    assert!(rt.find("kb-nav-drafts").is_none());
    assert!(!rt.state.kb.local.autosave());
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.paste("只留在内存");
    settle(&mut rt);
    assert!(rt.find("kb-capture-session-only").is_some());
    drop(rt);
    let mut rt = restart(profile.path());
    assert!(rt.find("kb-nav-drafts").is_none());
    writing_settings(&mut rt);
    rt.click("kb-settings-draft-autosave");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .local
        .autosave()
        && s.kb.local.durable()));
}

#[test]
fn failed_local_writes_block_exit_and_discard_until_the_user_can_retry() {
    let (root, profile, mut rt, _) = setup();
    let sealed = profile.path().join("kb-local.v1.sealed");
    std::fs::create_dir(&sealed).unwrap();
    rt.click("kb-nav-capture");
    settle(&mut rt);
    let secret = "加密验证-JdW81F-未提交的草稿";
    rt.paste(secret);
    wait_for(&mut rt, "kb-capture-storage-error");
    rt.click("kb-capture-close");
    settle(&mut rt);
    rt.update(|s, tx| assert!(!s.kb_request_exit(crate::ui::kb::ExitIntent::Quit, tx)));
    settle(&mut rt);
    assert!(rt.accessibility_json().to_string().contains(secret));
    assert!(rt.find("kb-capture-saved").is_none());
    std::fs::remove_dir(&sealed).unwrap();
    rt.click("kb-capture-retry");
    wait_for(&mut rt, "kb-capture-saved");
    let raw = std::fs::read_to_string(&sealed).unwrap();
    assert!(raw.starts_with("local:v1:"));
    assert!(!raw.contains(secret));
    let key = pigcode_host::crypto::MasterKey::load_or_create(profile.path()).unwrap();
    assert!(
        key.unseal_bytes(&raw).is_err(),
        "drafts must not be interchangeable with host credentials"
    );
    std::fs::remove_file(&sealed).unwrap();
    std::fs::create_dir(&sealed).unwrap();
    rt.click("kb-capture-discard");
    settle(&mut rt);
    rt.click("kb-capture-confirm");
    wait_for(&mut rt, "kb-capture-storage-error");
    assert!(rt.accessibility_json().to_string().contains(secret));
    std::fs::remove_dir(&sealed).unwrap();
    rt.click("kb-capture-discard");
    settle(&mut rt);
    rt.click("kb-capture-confirm");
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| !s
        .kb
        .capture
        .open
        && s.kb.local.durable()));
    drop(rt);
    let rt = restart(profile.path());
    assert!(rt.find("kb-nav-drafts").is_none());
    assert!(!root.path().join("归档/收件箱").exists());
}

#[test]
fn unreadable_local_storage_never_gets_overwritten_by_a_blank_session() {
    let (_root, profile, rt, _) = setup();
    drop(rt);
    let sealed = profile.path().join("kb-local.v1.sealed");
    let original = b"broken envelope";
    std::fs::write(&sealed, original).unwrap();
    let mut rt = restart(profile.path());
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(rt.find("kb-capture-storage-error").is_some());
    assert!(rt.find("kb-capture-retry").is_none());
    rt.paste("记得写入正式文档");
    settle(&mut rt);
    rt.update(|s, tx| assert!(!s.kb_request_exit(crate::ui::kb::ExitIntent::Quit, tx)));
    rt.click("kb-capture-discard");
    settle(&mut rt);
    rt.click("kb-capture-confirm");
    settle(&mut rt);
    assert!(!rt.state.kb.capture.open);
    drop(rt);
    assert_eq!(std::fs::read(sealed).unwrap(), original);
}

#[test]
fn saved_searches_reapply_the_original_note_and_task_filters_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("复查");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("发布.md"),
        "- [ ] 部署前检查 #上线\n- [x] 已经检查 #上线",
    )
    .unwrap();
    let (profile, mut rt, _) = writing::live_note(
        root.path(),
        "其他.md",
        "- [ ] 文字里提到复查/ 的另一项检查\n",
    );
    settle(&mut rt);
    press(&mut rt, Key::Command('o'), false);
    rt.paste("检查 #上线");
    settle(&mut rt);
    assert!(rt.find("kb-qs-pin").is_some());
    rt.click("kb-qs-pin");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| s
        .kb
        .local
        .durable()));
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    rt.click("kb-nav-tasks");
    wait_for(&mut rt, "kb-task-toggle-p0-0");
    rt.click("kb-task-search-p0");
    rt.paste("path:复查/ 检查");
    settle(&mut rt);
    wait_for(&mut rt, "kb-task-match-p0-2");
    assert!(rt.find("kb-task-toggle-p0-1").is_none());
    rt.click("kb-task-pin-p0");
    settle(&mut rt);
    wait_for(&mut rt, "kb-search-open-1");
    drop(rt);
    let mut rt = restart(profile.path());
    wait_for(&mut rt, "kb-search-open-1");
    rt.click("kb-search-open-1");
    settle(&mut rt);
    assert_eq!(&rt.state.kb.quick_switcher.query.text, "检查 #上线");
    wait_for(&mut rt, "kb-qs-item-0");
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    rt.click("kb-search-open-0");
    settle(&mut rt);
    wait_for(&mut rt, "kb-task-match-p0-2");
    assert!(rt.accessibility_json().to_string().contains("部署前检查"));
    rt.click("kb-search-remove-0");
    settle(&mut rt);
    assert!(rt.find("kb-search-open-1").is_none());
    drop(rt);
    let rt = restart(profile.path());
    assert!(rt.find("kb-search-open-0").is_some());
    assert!(rt.find("kb-search-open-1").is_none());
}

#[test]
fn the_quick_task_calendar_survives_restart_and_never_overwrites_an_explicit_date() {
    let (root, profile, mut rt, _) = setup();
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.click("kb-capture-task");
    settle(&mut rt);
    rt.click("kb-capture-title");
    rt.paste("本周计划");
    settle(&mut rt);
    rt.click("kb-capture-body");
    rt.paste("核对清单 ^review\n- [ ] 例会 📅 2032-04-05");
    settle(&mut rt);
    rt.click("kb-capture-date");
    settle(&mut rt);
    rt.click("kb-date-tomorrow");
    settle(&mut rt);
    wait_for(&mut rt, "kb-capture-saved");
    drop(rt);
    let mut rt = restart(profile.path());
    rt.click("kb-nav-drafts");
    settle(&mut rt);
    rt.click("kb-draft-open-0");
    settle(&mut rt);
    let day = chrono::Local::now().date_naive().succ_opt().unwrap();
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains(&day.to_string())
    );
    press(&mut rt, Key::Enter, false);
    let note = root.path().join("归档/收件箱/本周计划.md");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| note
        .is_file()
        && !s.kb.capture.open));
    assert_eq!(
        std::fs::read_to_string(note).unwrap(),
        format!("- [ ] 核对清单 📅 {day} ^review\n- [ ] 例会 📅 2032-04-05")
    );
}

#[test]
fn late_receipts_never_drop_newer_edits_or_discard_a_reused_title() {
    let (_root, profile, mut rt, _) = setup();
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.paste("第一版");
    wait_for(&mut rt, "kb-capture-saved");
    let first = rt.state.kb_active_capture_draft().unwrap().clone();
    rt.paste("追加说明");
    settle(&mut rt);
    rt.update(|s, _| {
        s.kb_capture_finished(
            &first.host,
            &first.kb,
            &first.token,
            true,
            Ok(Some("第一版.md".into())),
        )
    });
    wait_for(&mut rt, "kb-capture-saved");
    let updated = rt.state.kb_active_capture_draft().unwrap().clone();
    assert_ne!(updated.token, first.token);
    assert_eq!(updated.body, "第一版追加说明");
    drop(rt);
    let mut rt = restart(profile.path());
    wait_for(&mut rt, "kb-nav-draft");
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("第一版追加说明")
    );
    rt.click("kb-capture-discard");
    settle(&mut rt);
    rt.click("kb-capture-confirm");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| !s
        .kb
        .capture
        .open));
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.paste("第一版追加说明");
    wait_for(&mut rt, "kb-capture-saved");
    assert_ne!(
        rt.state.kb_active_capture_draft().unwrap().token,
        updated.token
    );
    drop(rt);
    let mut rt = restart(profile.path());
    rt.click("kb-nav-capture");
    settle(&mut rt);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("第一版追加说明")
    );
}

#[test]
fn losing_disk_access_during_publish_does_not_hide_the_failed_autosave() {
    let (root, profile, mut rt, _) = setup();
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.paste("提交前故障");
    wait_for(&mut rt, "kb-capture-saved");
    let record = profile.path().join("kb-local.v1.sealed");
    let backup = profile.path().join("moved");
    std::fs::rename(&record, &backup).unwrap();
    std::fs::create_dir(&record).unwrap();
    rt.click("kb-capture-save");
    settle(&mut rt);
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| s
        .kb
        .local
        .error
        .is_some()
        && !s.kb.capture.busy));
    settle(&mut rt);
    assert!(rt.find("kb-capture-card").is_some());
    assert!(rt.find("kb-capture-storage-error").is_some());
    let doc = root.path().join("归档/收件箱/提交前故障.md");
    assert!(!doc.exists());
    std::fs::remove_dir(&record).unwrap();
    std::fs::rename(&backup, &record).unwrap();
    rt.click("kb-capture-retry");
    wait_for(&mut rt, "kb-capture-saved");
    rt.click("kb-capture-save");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| doc
        .exists()
        && !s.kb.capture.open));
    assert_eq!(std::fs::read_to_string(doc).unwrap(), "提交前故障");
}

#[test]
fn an_unwritten_autosave_preference_cannot_pretend_old_copies_were_removed() {
    let (_root, profile, mut rt, _) = setup();
    rt.click("kb-nav-capture");
    settle(&mut rt);
    rt.paste("保留原始草稿");
    wait_for(&mut rt, "kb-capture-saved");
    rt.click("kb-capture-close");
    settle(&mut rt);
    writing_settings(&mut rt);
    let file = profile.path().join("kb-local.v1.sealed");
    let moved = profile.path().join("original.sealed");
    std::fs::rename(&file, &moved).unwrap();
    std::fs::create_dir(&file).unwrap();
    rt.click("kb-settings-draft-autosave");
    settle(&mut rt);
    rt.click("kb-settings-draft-confirm-off");
    assert!(poll_until(&mut rt, Duration::from_secs(7), |s| s
        .kb
        .local
        .error
        .is_some()));
    assert!(
        rt.state.kb.local.autosave(),
        "an unconfirmed preference must roll back"
    );
    assert!(
        rt.state
            .kb
            .local
            .error
            .unwrap()
            .contains("自动保存设置未更改")
    );
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&moved, &file).unwrap();
    settle(&mut rt);
    rt.click("kb-settings-draft-retry");
    assert!(poll_until(&mut rt, Duration::from_secs(6), |s| s
        .kb
        .local
        .durable()));
    drop(rt);
    let rt = restart(profile.path());
    assert!(rt.state.kb.local.autosave());
    assert!(rt.find("kb-nav-draft").is_some());
}
