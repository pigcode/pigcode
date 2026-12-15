use super::*;
type Desk = Runtime<DesktopState>;
const WAIT: Duration = Duration::from_secs(9);

fn paint(rt: &mut Desk) {
    for _ in 0..3 {
        rt.frame(0.05);
    }
    rt.settle_all();
    rt.frame(0.);
}
fn wait_for(rt: &mut Desk, key: &str) -> bool {
    let start = Instant::now();
    loop {
        rt.update(|s, tx| {
            s.poll_runtime();
            s.kb_poll_write_deadlines(tx);
        });
        rt.frame(0.);
        if rt.find(key).is_some() {
            paint(rt);
            return true;
        }
        if start.elapsed() > WAIT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(18));
    }
}

#[test]
fn tasks_search_apply_undo_and_jump_to_exact_block_beside() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("记录.md");
    let body = format!(
        "---\nowner: 小林 # 保留\n---\n{}\n- [ ] 提交 [[会议纪要]]\n- [x] 已复核\n- [ ] 发布测试包 ^block1\n",
        "背景材料。\n\n".repeat(80)
    );
    let (_p, mut rt, _) = writing::live_note(root.path(), "记录.md", &body);
    paint(&mut rt);
    assert!(rt.find("kb-nav-tasks").is_some());
    rt.click("kb-nav-tasks");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    assert!(rt.find("kb-task-toggle-p0-2").is_none());
    rt.click("kb-task-toggle-p0-0");
    assert!(wait_for(&mut rt, "kb-task-undo-p0"));
    let contents = || std::fs::read_to_string(&path).unwrap();
    assert_eq!(contents(), body.replacen("- [ ]", "- [x]", 1));
    rt.click("kb-task-undo-p0");
    assert!(poll_until(&mut rt, WAIT, |_| contents() == body));
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    rt.click("kb-task-done-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
    rt.click("kb-task-all-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-2"));
    rt.click("kb-task-search-p0");
    rt.paste("测试包");
    paint(&mut rt);
    assert!(wait_for(&mut rt, "kb-task-match-p0-1"));
    rt.click("kb-task-beside-p0-0");
    assert!(poll_until(&mut rt, WAIT, |s| s
        .kb
        .pane_active_tab(1)
        .is_some_and(|t| t.rel_path == "记录.md")));
    paint(&mut rt);
    assert!(
        rt.state
            .kb
            .pane_active_tab(1)
            .unwrap()
            .editor
            .scroll_y_cell
            .get()
            > 1000.
    );
    assert!(rt.find("kb-task-toggle-p0-0").is_some());
    assert_eq!(
        rt.presented_focus_key(),
        Some("kb-workspace-root"),
        "opening the source must move keyboard focus out of task search"
    );
    assert_eq!(contents(), body);
}
#[test]
fn edits_in_a_split_block_stale_task_changes_and_home_does_not_close_tabs() {
    let root = tempfile::tempdir().unwrap();
    let body = "- [ ] 请核对";
    let (_p, mut rt, id) = writing::live_note(root.path(), "核对.md", body);
    rt.update(|s, _| s.kb.split_mode = KbSplitMode::Horizontal);
    rt.update(|s, _| s.kb.active_pane = 1);
    paint(&mut rt);
    assert!(rt.find("kb-nav-tasks").is_some());
    rt.click("kb-nav-tasks");
    assert!(wait_for(&mut rt, "kb-task-toggle-p1-0"));
    rt.update(|s, _| {
        let tab = s.kb.tab_by_id_mut(&id).unwrap();
        tab.dirty = true;
        tab.dirty_since = None;
        tab.editor.reload_markdown("- [ ] 我正在输入");
    });
    rt.click("kb-task-toggle-p1-0");
    paint(&mut rt);
    assert!(rt.find("kb-task-error-p1").is_some());
    assert_eq!(
        std::fs::read_to_string(root.path().join("核对.md")).unwrap(),
        body
    );
    rt.click("kb-nav-overview");
    paint(&mut rt);
    assert!(rt.find("kb-home-loaded-1").is_some());
    assert_eq!(rt.state.kb.pane_active_tab(0).unwrap().id, id);
    assert_eq!(rt.state.kb.tabs.len(), 2);
    assert!(rt.state.kb.tab_by_id(&id).unwrap().dirty);
}

#[test]
fn a_burst_of_a_hundred_disk_changes_shares_one_round_of_library_queries() {
    use pigcode_protocol::{HostEvent, kb::KbNoteChangeKind};
    let mut state = DesktopState::default();
    let (bridge, mut rx) = HostBridge::mock_channel();
    state.attach_host_bridge(bridge);
    state.load_kb_workspace_scene_fixture(false);
    let kb = state.kb.active_kb().unwrap().clone();
    while rx.try_recv().is_ok() {}
    for i in 0..100 {
        state.kb_handle_host_event(
            &kb.host_id,
            &HostEvent::KbNoteChanged {
                kb_id: kb.id.clone(),
                note_key: format!("test-{i}"),
                rel_path: format!("新建-{i}.md"),
                previous_rel_path: None,
                revision: 1,
                kind: if i == 0 {
                    KbNoteChangeKind::Created
                } else {
                    KbNoteChangeKind::Updated
                },
                actor: "external".into(),
                batch_group_id: None,
            },
        );
    }
    assert!(rx.try_recv().is_err());
    let cache = state.kb.caches.get_mut(&kb.id).unwrap();
    assert!(cache.pending_refresh.is_some() && cache.refresh_files);
    cache.pending_refresh = Some(Instant::now());
    state.kb_flush_library_refresh();
    state.kb_flush_library_refresh();
    let mut counts = [0; 5];
    while let Ok(command) = rx.try_recv() {
        counts[match command {
            BridgeCommand::KbSearch { .. } => 0,
            BridgeCommand::KbTree { .. } => 1,
            BridgeCommand::KbTrashList { .. } => 2,
            BridgeCommand::KbBookmarksList { .. } => 3,
            BridgeCommand::KbTaskList { .. } => 4,
            _ => panic!("unexpected library query"),
        }] += 1;
    }
    assert_eq!(counts, [1; 5]);
}

#[test]
fn overview_keeps_tasks_and_recent_notes_in_reach_at_each_pane_width() {
    let root = tempfile::tempdir().unwrap();
    let (_p, mut rt, id) = writing::live_note(
        root.path(),
        "开会.md",
        "决议\n\n- [ ] 明天下午提交 [[排期]]\n",
    );
    rt.click("kb-nav-overview");
    assert!(wait_for(&mut rt, "kb-home-task-0-0"));
    let recent = "kb-home-item-0-开会.md";
    let tasks = "kb-home-task-0-0";
    let rect = |rt: &Desk, key: &str| element_rect(rt, key).unwrap();
    let a = rect(&rt, recent);
    let b = rect(&rt, tasks);
    assert!(a[0] + a[2] < b[0], "{a:?} {b:?}");
    rt.set_viewport((960., 660.), 1.);
    paint(&mut rt);
    let a = rect(&rt, recent);
    let b = rect(&rt, tasks);
    assert!(a[1] + a[3] < b[1] && b[0] + b[2] < 960., "{a:?} {b:?}");
    rt.click(tasks);
    paint(&mut rt);
    let tab = rt.state.kb.focused_tab().unwrap();
    assert_eq!(tab.id, id);
    assert!(tab.editor.reveal_mark.is_some());
    rt.click("kb-nav-overview");
    paint(&mut rt);
    rt.click("kb-home-tasks-0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
}

#[test]
fn a_calendar_edit_is_undoable_and_filters_and_reminders_follow_the_markdown() {
    let root = tempfile::tempdir().unwrap();
    let day = chrono::Local::now().date_naive();
    let yesterday = day.pred_opt().unwrap();
    let raw =
        format!("- [ ] 复核说明 ^release\n- [ ] 往期账目 📅 {yesterday}\n- [x] 已处理 📅 {day}\n");
    let (profile, mut rt, _) = writing::live_note(root.path(), "工作.md", &raw);
    let contents = || std::fs::read_to_string(root.path().join("工作.md")).unwrap();
    rt.click("kb-nav-tasks");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    assert!(rt.find("kb-task-today-p0").is_some());
    assert!(rt.find("kb-task-reminder-p0").is_some());
    assert!(rt.find("kb-reminder-overdue").is_none());
    rt.click("kb-task-reminder-p0");
    paint(&mut rt);
    rt.click("kb-task-date-p0-0");
    paint(&mut rt);
    assert!(rt.find("kb-deadline-picker").is_some());
    rt.click("kb-date-today");
    assert!(wait_for(&mut rt, "kb-task-undo-p0"));
    assert_eq!(
        contents(),
        raw.replacen("复核说明", &format!("复核说明 📅 {day}"), 1)
    );
    rt.click("kb-task-today-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
    assert!(rt.find("kb-task-toggle-p0-1").is_none());
    rt.click("kb-task-undo-p0");
    assert!(poll_until(&mut rt, WAIT, |_| contents() == raw));
    assert!(wait_for(&mut rt, "kb-task-empty-today-p0"));
    rt.click("kb-task-overdue-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
    assert!(rt.accessibility_json().to_string().contains("往期账目"));
    rt.click("kb-nav-overview");
    assert!(wait_for(&mut rt, "kb-reminder-overdue"));
    rt.click("kb-reminder-overdue");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
    rt.click("kb-nav-overview");
    paint(&mut rt);
    rt.click("kb-reminder-dismiss");
    paint(&mut rt);
    drop(rt);
    let mut rt = live_kb_runtime_at(profile.path());
    rt.update(|s, _| s.open_kb_workspace());
    assert!(wait_for(&mut rt, "kb-nav-overview"));
    rt.click("kb-nav-overview");
    paint(&mut rt);
    assert!(rt.find("kb-reminder-overdue").is_none());
    rt.click("kb-nav-tasks");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    rt.click("kb-task-date-p0-1");
    paint(&mut rt);
    rt.click("kb-date-clear");
    assert!(wait_for(&mut rt, "kb-task-undo-p0"));
    assert_eq!(contents(), raw.replacen(&format!(" 📅 {yesterday}"), "", 1));
}

#[test]
fn choose_a_source_folder_without_typing_search_syntax() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("发布 资料")).unwrap();
    std::fs::write(root.path().join("发布 资料/排期.md"), "- [ ] 核实对接时间").unwrap();
    let (_p, mut rt, _) = writing::live_note(root.path(), "其他.md", "- [ ] 核实分组");
    rt.click("kb-nav-tasks");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    rt.click("kb-task-search-p0");
    rt.paste("核实");
    paint(&mut rt);
    assert!(rt.find("kb-task-folder-p0").is_some());
    rt.click("kb-task-folder-p0");
    paint(&mut rt);
    rt.click("kb-task-from-p0-发布 资料");
    assert!(wait_for(&mut rt, "kb-task-match-p0-1"));
    rt.click("kb-task-pin-p0");
    paint(&mut rt);
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("打开搜索 未完成 · 发布 资料 · 核实")
    );
    rt.click("kb-task-folder-p0");
    paint(&mut rt);
    rt.click("kb-task-from-all-p0");
    assert!(wait_for(&mut rt, "kb-task-match-p0-2"));
    assert!(rt.accessibility_json().to_string().contains("核实分组"));
}

#[test]
fn last_match_can_be_followed_to_done_and_back_without_resetting_search() {
    let root = tempfile::tempdir().unwrap();
    let body = "- [ ] 新建草稿\n- [ ] 归档续写证据\n";
    let (_p, mut rt, _) = writing::live_note(root.path(), "交接.md", body);
    paint(&mut rt);
    rt.click("kb-nav-tasks");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    rt.click("kb-task-search-p0");
    rt.paste("归档");
    assert!(wait_for(&mut rt, "kb-task-match-p0-1"));
    rt.click("kb-task-toggle-p0-0");
    assert!(wait_for(&mut rt, "kb-task-empty-other-p0"));
    let ax = rt.accessibility_json().to_string();
    assert!(ax.contains("匹配的 1 项待办均已完成"));
    assert!(!ax.contains("没有匹配的待办"));
    rt.click("kb-task-empty-action-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("重新打开 归档续写证据")
    );
    rt.click("kb-task-undo-p0");
    assert!(wait_for(&mut rt, "kb-task-empty-action-p0"));
    rt.click("kb-task-empty-action-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-0"));
    assert!(rt.find("kb-task-toggle-p0-1").is_none());
    rt.click("kb-task-search-p0");
    rt.paste("无匹配");
    assert!(wait_for(&mut rt, "kb-task-match-p0-0"));
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("没有匹配的待办")
    );
    rt.click("kb-task-empty-action-p0");
    assert!(wait_for(&mut rt, "kb-task-toggle-p0-1"));
    assert_eq!(
        std::fs::read_to_string(root.path().join("交接.md")).unwrap(),
        body
    );
}
