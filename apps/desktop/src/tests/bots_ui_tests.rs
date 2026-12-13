//! Pigcode Bots desktop UI tests (extracted from `main.rs` to keep shared entrypoints slim).

use super::*;

#[test]
fn bots_rail_click_switches_nav_without_mutating_home_selection() {
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    let initial_home_view = state.home_view.clone();
    let initial_project_id = state.selected_project_id.clone();

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.click("rail-nav-bots");

    assert_eq!(rt.state.nav, PrimaryNav::Bots);
    assert_eq!(
        rt.state.home_view, initial_home_view,
        "switching to Bots MUST preserve Home active thread"
    );
    assert_eq!(
        rt.state.selected_project_id, initial_project_id,
        "switching to Bots MUST preserve Home selected project"
    );
    assert!(
        rt.state.bots.selected_bot.is_some(),
        "Bots page should select a Bot cleanly"
    );
}

#[test]
fn bots_rail_badge_counts_only_unsnoozed_needs_you_and_pending_approvals() {
    use pigcode_protocol::{
        ApprovalPayload, BotAvatarConfig, BotEstopStatus, BotId, BotItemId, BotItemStatus,
        BotItemSummary, BotListResult, BotPermissionLevel, BotSummary, HostId, PendingRequestKind,
        PendingRequestView, RequestId, RunId, ThreadId,
    };

    let mut state = DesktopState::default();
    let hid = HostId("host_badge_test".into());
    let bid = BotId("bot_silent".into());
    let home_tid = ThreadId("th_bot_silent_home".into());

    // 1. Bot with ONLY silent routine completions (`main_unread` + `side_unread_dot`), zero NeedsYou.
    state.store.bots_mut().set_host_bots(
        &hid,
        BotListResult {
            bots: vec![BotSummary {
                id: bid.clone(),
                host_id: hid.clone(),
                slug: "silent-bot".into(),
                name: "静默值班".into(),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "claude".into(),
                default_instance_id: None,
                default_model_id: None,
                home_thread_id: Some(home_tid.clone()),
                permission_level: BotPermissionLevel::Workspace,
                paused: false,
                needs_you_count: 0,
                active_task_count: 0,
                main_unread: true,
                side_unread_dot: true,
                last_preview: Some("例程静默完成".into()),
                updated_at: "2026-12-06T09:00:00.000Z".into(),
            }],
            estop: BotEstopStatus::default(),
        },
    );
    assert_eq!(
        state.bots_badge_count(),
        0,
        "silent routine unread dots MUST NOT inflate the Bots rail badge"
    );

    // 2. Snoozed NeedsYou item MUST NOT count, while unsnoozed NeedsYou item DOES count.
    let future_snooze = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    state.store.bots_mut().set_host_items(
        &hid,
        Some(&bid),
        vec![
            BotItemSummary {
                id: BotItemId("item_snoozed".into()),
                bot_id: bid.clone(),
                host_id: hid.clone(),
                number: 1,
                title: "Snoozed item".into(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "routine".into(),
                thread_id: None,
                question: None,
                wait_reason: None,
                close_note: None,
                snoozed_until: Some(future_snooze),
                version: 1,
                created_at: "2026-12-06T09:00:00.000Z".into(),
                updated_at: "2026-12-06T09:00:00.000Z".into(),
            },
            BotItemSummary {
                id: BotItemId("item_active".into()),
                bot_id: bid.clone(),
                host_id: hid.clone(),
                number: 2,
                title: "Active item".into(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "routine".into(),
                thread_id: None,
                question: None,
                wait_reason: None,
                close_note: None,
                snoozed_until: None,
                version: 1,
                created_at: "2026-12-06T09:05:00.000Z".into(),
                updated_at: "2026-12-06T09:05:00.000Z".into(),
            },
        ],
    );
    assert_eq!(state.bots_badge_count(), 1);

    // 3. Pending Approval request on a Bot-owned thread increments the badge to 2.
    state
        .store
        .timeline_mut(&home_tid)
        .apply_request_pending(PendingRequestView {
            id: RequestId("req_bot_1".into()),
            thread_id: home_tid.clone(),
            run_id: RunId("run_bot_1".into()),
            kind: PendingRequestKind::Approval,
            created_at: "2026-12-06T09:06:00.000Z".into(),
            approval: Some(ApprovalPayload {
                tool_name: "bash".into(),
                summary: Some("Run deploy".into()),
                command: Some("deploy.sh".into()),
                input: None,
                risk_level: Some("high".into()),
                allows_session_grant: false,
            }),
            questions: None,
        });
    assert_eq!(state.bots_badge_count(), 2);
}

#[test]
fn bots_drawer_defaults_collapsed_and_navigates_subpages_cleanly() {
    use crate::state::BotDrawerPage;

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    assert!(
        !state.bot_settings_open(),
        "right Bot Settings Drawer MUST default to collapsed"
    );

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.click("bot-tab-main");
    assert!(rt.state.bot_settings_open());
    assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Root);

    for (nav_key, expected_page) in [
        ("bot-drawer-nav-backup-models", BotDrawerPage::BackupModels),
        ("bot-drawer-nav-soul", BotDrawerPage::Soul),
        ("bot-drawer-nav-memory", BotDrawerPage::Memory),
        ("bot-drawer-nav-routines", BotDrawerPage::Routines),
        ("bot-drawer-nav-items", BotDrawerPage::Items),
        ("bot-drawer-nav-permissions", BotDrawerPage::Permissions),
        ("bot-drawer-nav-policies", BotDrawerPage::Policies),
    ] {
        rt.update(|_, tx| tx.scroll_key_to(nav_key, 40.0));
        rt.click(nav_key);
        assert_eq!(rt.state.bots.drawer_page, expected_page);
        rt.click("bot-drawer-back-btn");
        assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Root);
    }
}

#[test]
fn bots_side_thread_opens_worktree_diff_and_checkpoints_in_place() {
    for (size, compact) in [((1360.0, 860.0), false), ((960.0, 620.0), true)] {
        let mut state = DesktopState::default();
        state.populate_sample_bots();
        state.open_bots_page();
        if compact {
            state.sidebar_width = 320.0;
        }
        let home_tab = state.workbench.active_tab_id.clone();
        let mut rt = Runtime::new(state, view, size, Env::new(compact, 1.0));

        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.2);
        assert!(rt.find("bot-workbench-toggle").is_some());
        if rt.find("bot-tab-side-th_bot_side_wt").is_some() {
            rt.click("bot-tab-side-th_bot_side_wt");
        } else {
            rt.click("bot-tabs-more");
            rt.click("bot-menu-tab-th_bot_side_wt");
        }
        assert!(
            rt.find("bot-workbench-toggle").is_some(),
            "the selected Worktree side thread should provide a workbench entry"
        );
        rt.click("bot-workbench-toggle");
        rt.frame(0.4);
        assert_eq!(rt.state.nav, crate::state::PrimaryNav::Bots);
        assert!(rt.find("bot-workbench-launcher").is_some());
        assert!(rt.find("wb-tab-tab:checkpoints").is_none());
        rt.update(|s, _| s.open_diff_for_turn_or_session(None));
        rt.frame(0.0);
        assert!(rt.find("wb-diff-pane").is_some());
        rt.click("wb-diff-mode-toggle");
        assert_eq!(
            rt.state.current_workbench().diff_state.mode(),
            rune_kit::diff::DiffMode::Split
        );
        rt.click("wb-tab-tab:checkpoints");
        assert!(rt.find("wb-checkpoints-pane").is_some());
        rt.click("workbench-maximize-btn");
        assert!(rt.state.current_workbench().maximized);
        rt.click("workbench-maximize-btn");
        assert!(!rt.state.current_workbench().maximized);

        assert_eq!(rt.state.workbench_uses_overlay(), compact);
        if compact {
            rt.click("workbench-add-tab-btn");
            rt.click("bot-wb-launch-topics");
            rt.click("workbench-right-toggle");
            rt.click("bot-tab-main");
            assert!(!rt.state.show_workbench());
        } else {
            rt.click("bot-tab-main");
        }
        rt.frame(0.4);
        assert!(rt.state.bots.active_side_thread_id.is_none());
        assert_eq!(
            rt.find("bot-workbench-toggle").is_some(),
            !rt.state.show_workbench()
        );
        assert!(rt.find("wb-checkpoints-pane").is_none());
        rt.click("bot-tab-side-th_bot_side_ci");
        assert_eq!(
            rt.state
                .bots
                .active_side_thread_id
                .as_ref()
                .map(|id| id.0.as_str()),
            Some("th_bot_side_ci")
        );
        assert_eq!(
            rt.find("bot-workbench-toggle").is_some(),
            !rt.state.show_workbench()
        );
        assert_eq!(rt.state.workbench.active_tab_id, home_tab);
    }
}

#[test]
fn assistant_identity_group_menu_and_settings_use_the_workbench() {
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let channel = state.store.bots().all_channels()[0].clone();
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.frame(0.0);
    assert!(rt.find("bots-channels-section-header").is_none());
    assert!(
        rt.find(&format!(
            "bot-channel-row-{}-{}",
            channel.host_id.0, channel.id.0
        ))
        .is_some()
    );
    rt.click("bots-create-btn");
    assert!(rt.find("bots-new-assistant").is_some());
    rt.click("bots-channel-create-btn");
    assert!(rt.state.bots.channel_create_draft.open);
    rt.click("bot-channel-create-cancel");
    assert!(!rt.state.bots.channel_create_draft.open);
    let close = "bot-tab-close-th_bot_side_ci";
    let tab = "bot-tab-side-th_bot_side_ci";
    rt.pointer_move(40.0, 20.0);
    rt.frame(0.35);
    let (pre, opacity) = rt.presented(close).unwrap();
    assert!(opacity < 0.01);
    let (x, y) = rt.find(tab).unwrap();
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    let (post, opacity) = rt.presented(close).unwrap();
    assert!(opacity > 0.99);
    assert_eq!(pre, post);
    let (bounds, _) = rt.presented(tab).unwrap();
    assert!(post[0] + post[2] <= bounds[0] + bounds[2]);
    rt.click(tab);
    assert_eq!(
        rt.state
            .bots
            .active_side_thread_id
            .as_ref()
            .map(|id| id.0.as_str()),
        Some("th_bot_side_ci")
    );
    rt.click("bot-tab-main");
    assert!(rt.state.bots.active_side_thread_id.is_none());
    assert!(!rt.state.bot_settings_open());
    rt.click("bot-tab-main");
    assert!(rt.state.bot_settings_open());
    assert!(rt.find("bot-drawer-header").is_none());
    rt.click("bot-tab-main");
    assert_eq!(rt.state.current_workbench().tabs.len(), 1);
    let (left, _) = rt.presented("bots-chat-topbar").unwrap();
    let (right, _) = rt.presented("workbench-top-bar").unwrap();
    assert!((left[1] - right[1]).abs() < 1.0 && (left[3] - right[3]).abs() < 1.0);
    rt.click("wb-tab-close-tab:bot-settings");
    rt.frame(0.4);
    assert!(rt.find("bot-settings-drawer").is_none());
    rt.click("bot-chat-model-chip");
    assert!(rt.find("model-picker-popover").is_some());
    assert!(rt.find("model-picker-rail").is_some());
    rt.key(key(Key::Escape));
    rt.click("bots-create-btn");
    rt.click("bots-new-assistant");
    rt.click("bot-create-model-trigger");
    assert!(rt.find("model-picker-popover").is_some());
    assert!(rt.find("model-picker-search-input").is_some());
}

#[test]
fn projectless_tools_share_a_local_draft_directory_and_the_sidebar_keeps_its_width() {
    let profile = tempfile::tempdir().unwrap();
    let mut state = DesktopState::new_live();
    state.local_profile_dir = Some(profile.path().into());
    state.set_sidebar_width(10.0);
    assert_eq!(state.sidebar_width, crate::state::SIDEBAR_MIN_W);
    let mut rt = Runtime::new(state, view, (1100.0, 720.0), Env::default());
    rt.frame(0.0);
    let (x, y) = rt.find("topbar-search-pill").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), rune::Cursor::Pointer);
    rt.click("panel-right-toggle");
    assert!(rt.find("wb-launch-files").is_some());
    assert_eq!(
        rt.state.workbench.files.root,
        profile.path().join("draft-workspace")
    );
    assert!(rt.state.projects.is_empty());
    rt.click("wb-launch-files");
    rt.click("workbench-right-toggle");
    rt.click("panel-terminal-toggle");
    assert!(rt.state.terminal_drawer_open);
    assert!(rt.state.workbench.files.root.is_dir());
    rt.click("rail-nav-usage");
    rt.click("rail-nav-home");
    let (list, _) = rt.presented("sidebar-shell").unwrap();
    assert!(list[2] >= crate::state::SIDEBAR_MIN_W - 1.0);
}

#[test]
fn removing_the_final_project_switches_open_tools_to_the_draft_and_preserves_the_project_terminal()
{
    let root = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let mut state = DesktopState::new_live();
    let host = pigcode_protocol::HostId("local-test".into());
    state.store.set_host_projects(
        &host,
        vec![pigcode_protocol::ProjectSummary {
            id: pigcode_protocol::ProjectId("only".into()),
            name: "唯一项目".into(),
            root_path: Some(project.path().to_string_lossy().into_owned()),
            is_git: Some(false),
            created_at: "2026-12-12T00:00:00Z".into(),
            archived_at: None,
        }],
    );
    state.sync_from_store();
    state.selected_project_id = Some("only".into());
    state.selected_host_id = host.0.clone();
    state.local_profile_dir = Some(root.path().into());
    state
        .workbench
        .switch_workspace_root_deferred_diff(project.path().into());
    let original = state.open_new_bottom_terminal();
    state.workbench.open = true;
    state.store.set_host_projects(&host, vec![]);
    state.sync_from_store(); // The refreshed project list is empty.
    assert!(state.projects.is_empty());
    assert!(state.selected_project_id.is_none());
    assert_eq!(
        state.workbench.files.root,
        root.path().join("draft-workspace")
    );
    assert_eq!(
        state
            .active_bottom_terminal()
            .unwrap()
            .launch_directory
            .as_ref(),
        Some(&state.workbench.files.root)
    );
    assert!(state.bottom_terminals.iter().any(|tab| tab.seq == original
        && tab.terminal.launch_directory.as_deref() == Some(project.path())));
}

#[test]
fn assistant_header_sends_the_topic_model_and_preserves_other_conversations() {
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (host, bot_id) = state.bots.selected_bot.clone().unwrap();
    let agent = |id: &str, brand: &str, model: &str| {
        serde_json::from_value(serde_json::json!({
            "id":id, "agentId":brand,"displayName":id,"available":true,"enabled":true,
            "models":[{"id":model,"displayName":model,"efforts":[{"value":"high","label":"高"}]}],
            "defaultModelId":model
        }))
        .unwrap()
    };
    state.store.set_host_agents(
        &host,
        vec![
            agent("one", "claude", "first"),
            agent("two", "codex", "second"),
        ],
        Some("one".into()),
    );
    state.set_bot_primary_model("claude".into(), Some("one".into()), Some("first".into()));
    let home = state.current_bot_draft_key().unwrap();
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.click("bot-tab-side-th_bot_side_ci");
    let topic = rt.state.current_bot_draft_key().unwrap();
    rt.click("bot-chat-model-chip");
    rt.click("model-rail-agent-two");
    rt.click("model-row-two-second");
    rt.click("model-effort-high");
    assert_eq!(rt.state.bot_chat_model(&home).unwrap().instance_id, "one");
    assert_eq!(
        rt.state
            .bot_default_model(&host, &bot_id)
            .unwrap()
            .model_id
            .as_deref(),
        Some("first")
    );
    let (bridge, mut rx) = crate::host_bridge::HostBridge::mock_channel();
    rt.update(|s, _| {
        s.host_bridge = Some(bridge);
        s.bots.chat_composer_edit.replace_text("测试话题模型");
        s.send_bot_chat_message();
    });
    let mut sent = false;
    while let Ok(command) = rx.try_recv() {
        if let crate::host_bridge::BridgeCommand::RunStart {
            thread_id,
            instance_id,
            model_id,
            effort,
            ..
        } = command
        {
            assert_eq!(thread_id, topic.2);
            assert_eq!(instance_id.as_deref(), Some("two"));
            assert_eq!(model_id.as_deref(), Some("second"));
            assert_eq!(effort.as_deref(), Some("high"));
            sent = true;
        }
    }
    assert!(sent);
}

#[test]
fn assistant_inherits_host_effort_before_detail_load_and_verifies_legacy_notifications() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::{BotId, BotTaskState, BotTaskSummary, HostEvent, ThreadId};

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let mut summary = state.selected_bot_summary().unwrap().clone();
    let host = summary.host_id.clone();
    summary.id = BotId("bot_summary_only".into());
    summary.default_model_id = Some("host-model".into());
    summary.default_instance_id = Some("host-instance".into());
    let bot = summary.id.clone();
    state.store.bots_mut().apply_event(
        &host,
        &HostEvent::BotChanged {
            bot: summary,
            removed: false,
        },
    );
    state.bots.selected_bot = Some((host.clone(), bot.clone()));
    assert!(state.store.bots().bot_detail(&host, &bot).is_none());
    let thread = ThreadId("legacy-side".into());
    let (bridge, mut rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.dispatch_bot_chat_payload(
        host.clone(),
        bot.clone(),
        thread.clone(),
        "继承主机设置".into(),
        vec![],
        vec![],
    );
    assert!(
        matches!(rx.try_recv(), Ok(BridgeCommand::RunStart { instance_id: Some(id), model_id: None, effort: None, .. }) if id == "host-instance")
    );

    let mut task = BotTaskSummary {
        bot_id: bot.clone(),
        host_id: host.clone(),
        thread_id: thread.clone(),
        title: "新话题".into(),
        has_conversation: None,
        state: BotTaskState::Idle,
        project_id: None,
        worktree_id: None,
        routine_id: None,
        hold_reason: None,
        is_archived_topic: false,
        unread: false,
        updated_at: "2026-12-11T00:00:00Z".into(),
    };
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: host.clone(),
        event: HostEvent::BotTaskChanged { task: task.clone() },
    });
    assert!(!state.bot_topic_has_conversation(&task));
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .any(|cmd| matches!(cmd, BridgeCommand::BotTaskList {params,..} if params.bot_id==bot))
    );
    task.has_conversation = Some(true);
    state.apply_bridge_event(BridgeEvent::BotTasksLoaded {
        host_id: host.clone(),
        bot_id: bot.clone(),
        tasks: vec![task],
    });
    assert!(state.bot_topic_has_conversation(&state.store.bots().tasks_for_bot(&host, &bot)[0]));
}

#[test]
fn assistant_replies_fit_the_chat_column_as_the_workbench_is_resized() {
    for full_width in [false, true] {
        let mut state = DesktopState::default();
        state.populate_sample_bots();
        state.open_bots_page();
        state.appearance.full_width_page = full_width;
        state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
        let (_, thread) = state.active_bot_thread_id().unwrap();
        let reply_keys: Vec<_> = state
            .store
            .timeline(&thread)
            .unwrap()
            .projected_turns()
            .iter()
            .filter(|turn| turn.answer.is_some())
            .map(|turn| format!("bot-msg-bubble-{}", turn.key))
            .collect();
        assert!(!reply_keys.is_empty());
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
        for width in [390.0, 640.0, 460.0] {
            rt.update(|s, _| s.drag_workbench_to(width));
            rt.frame(0.0);
            rt.frame(0.5);
            let (chat, _) = rt.presented("bots-chat-pane").unwrap();
            for key in &reply_keys {
                let (bubble, _) = rt.presented(key).unwrap();
                assert!(
                    bubble[0] >= chat[0] && bubble[0] + bubble[2] <= chat[0] + chat[2] - 8.0,
                    "reply {key} at {bubble:?} escapes chat {chat:?} with tool width {width}"
                );
            }
        }
    }
}

#[test]
fn assistant_workbench_uses_its_home_and_preserves_an_open_topic() {
    use crate::state::WorkbenchTabKind;
    use pigcode_host::bots::home::BotHome;

    let profile = tempfile::tempdir().expect("profile");
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let bot = state.selected_bot_summary().unwrap().clone();
    let home = BotHome::provision(profile.path(), &bot.id, &bot.slug, &bot.name).unwrap();
    std::fs::write(home.root().join("preview.txt"), "assistant only").unwrap();
    state.local_profile_dir = Some(profile.path().to_owned());
    state.local_host_id = Some(bot.host_id.clone());
    state.desktop_leases = Some(pigcode_computer_use::DesktopLeaseManager::new());
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.click("bot-workbench-toggle");
    rt.click("bot-wb-launch-files");
    assert_eq!(rt.state.current_workbench().files.root, home.root());
    assert!(rt.find("bot-workbench-files").is_some());
    rt.click("workbench-add-tab-btn");
    rt.click("bot-wb-launch-topics");
    rt.click("bot-topics-new");
    let thread = rt
        .state
        .bots
        .active_side_thread_id
        .clone()
        .expect("new topic");
    rt.update(|s, _| s.bots.chat_composer_edit.replace_text("这个话题的草稿"));
    assert!(rt.find("bot-topic-home").is_none());
    assert!(rt.find("bot-topics-archive-main").is_none());
    rt.click("bot-tab-main");
    assert_ne!(rt.state.bots.chat_composer_edit.text, "这个话题的草稿");
    assert!(rt.find(&format!("bot-topic-{}", thread.0)).is_none());
    rt.click(&format!("bot-tab-side-{}", thread.0));
    assert_eq!(rt.state.bots.chat_composer_edit.text, "这个话题的草稿");
    rt.click(&format!("bot-tab-close-{}", thread.0));
    assert!(rt.find(&format!("bot-tab-side-{}", thread.0)).is_none());
    rt.click("bot-new-side-task-btn");
    assert_eq!(rt.state.bots.active_side_thread_id.as_ref(), Some(&thread));
    assert_eq!(rt.state.bots.chat_composer_edit.text, "这个话题的草稿");
    rt.update(|s, _| s.send_bot_chat_message());
    rt.frame(0.2);
    let task = rt
        .state
        .store
        .bots()
        .tasks_for_bot(&bot.host_id, &bot.id)
        .iter()
        .find(|task| task.thread_id == thread)
        .unwrap();
    assert!(rt.state.bot_topic_has_conversation(task));
    if rt.find("bot-workbench-topics").is_none() {
        rt.click("workbench-add-tab-btn");
        rt.click("bot-wb-launch-topics");
    }
    let row_key = format!("bot-topic-{}", thread.0);
    let actions = format!("bot-topic-actions-{}", thread.0);
    assert!(rt.find("bot-topics-project-new").is_none());
    rt.pointer_move(200.0, 10.0);
    rt.frame(0.35);
    assert!(rt.presented(&actions).unwrap().1 < 0.01);
    let (x, y) = rt.find(&row_key).unwrap();
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.presented(&actions).unwrap().1 > 0.99,
        "topic {:?} actions {:?} pointer {x} {y}",
        rt.presented(&row_key),
        rt.presented(&actions)
    );
    rt.click(&format!("bot-topic-rename-{}", thread.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("bot-topic-rename-input").is_some());
    rt.key(key(Key::Escape));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.bot_topic_rename.is_none());
    assert!(rt.find("bot-topic-rename-input").is_none());
    rt.update(|s, _| {
        s.bot_workbench
            .as_mut()
            .unwrap()
            .topic_search
            .replace_text("NoSuchTopic5678")
    });
    rt.frame(0.0);
    assert!(rt.find(&row_key).is_none());
    rt.click("bot-topic-search-clear");
    assert!(rt.find(&row_key).is_some());
    rt.update(|s, _| {
        s.bot_workbench
            .as_mut()
            .unwrap()
            .topic_search
            .replace_text("这个话题")
    });
    rt.click("bot-tab-main");
    rt.click(&format!("bot-tab-side-{}", thread.0));
    assert!(
        rt.state
            .bot_workbench
            .as_ref()
            .unwrap()
            .topic_search
            .text
            .is_empty()
    );
    rt.click(&format!("bot-tab-close-{}", thread.0));
    assert!(rt.find(&format!("bot-tab-side-{}", thread.0)).is_none());
    rt.click(&format!("bot-topic-{}", thread.0));
    assert_eq!(rt.state.bots.active_side_thread_id.as_ref(), Some(&thread));
    rt.click("workbench-add-tab-btn");
    rt.click("bot-wb-launch-terminal");
    assert!(matches!(
        rt.state
            .current_workbench()
            .active_tab()
            .map(|tab| &tab.kind),
        Some(WorkbenchTabKind::Terminal(_))
    ));
    assert!(!rt.state.workbench.terminals.contains_key(&1));
    rt.click("workbench-add-tab-btn");
    assert!(rt.find("bot-wb-launch-computer").is_none());
    assert!(rt.find("bot-workbench-toggle").is_none());
    rt.click("bot-wb-launch-topics");
    rt.click(&format!("bot-topic-archive-{}", thread.0));
    rt.click(&format!("bot-topic-{}", thread.0));
    assert!(rt.state.is_active_bot_thread_archived());
    assert!(rt.state.current_workbench().terminals.is_empty());
    assert!(!rt.state.save_file_draft("preview.txt"));
}

#[test]
fn bots_workbench_routes_diff_and_checkpoint_actions_to_the_selected_host() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent};
    use pigcode_protocol::methods::CheckpointDiffResult;
    use pigcode_protocol::{CheckpointId, CheckpointPhase, CheckpointSummary, HostId, ThreadId};

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let host_id = state.selected_bot_summary().unwrap().host_id.clone();
    let thread_id = ThreadId("th_bot_side_wt".into());
    let (bridge, mut commands) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.live_mode = true;
    let original_home_files = state.workbench.diff_file_count;
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());

    rt.click("bot-tab-side-th_bot_side_wt");
    while commands.try_recv().is_ok() {}
    rt.click("bot-workbench-toggle");
    rt.frame(0.4);
    assert!(rt.find("bot-workbench-launcher").is_some());
    while let Ok(command) = commands.try_recv() {
        assert!(!matches!(
            command,
            BridgeCommand::CheckpointDiff { .. } | BridgeCommand::CheckpointList { .. }
        ));
    }
    rt.update(|s, _| s.open_diff_for_turn_or_session(None));
    assert!(matches!(
        commands.try_recv().unwrap(),
        BridgeCommand::CheckpointList { host_id: host, thread_id: thread }
            if host == host_id && thread == thread_id
    ));
    let BridgeCommand::CheckpointDiff {
        host_id: diff_host,
        thread_id: diff_thread,
        from_checkpoint_id: None,
        to_checkpoint_id: None,
        request_id: Some(live_request),
    } = commands.try_recv().unwrap()
    else {
        panic!("expected a live Worktree diff for the selected side thread");
    };
    assert_eq!(
        (diff_host, diff_thread),
        (host_id.clone(), thread_id.clone())
    );

    let baseline = CheckpointSummary {
        id: CheckpointId("cp_bot_before".into()),
        thread_id: thread_id.clone(),
        run_id: None,
        phase: CheckpointPhase::Baseline,
        git_ref: "refs/checkpoints/bot-before".into(),
        commit_sha: None,
        label: None,
        created_at: "2026-12-06T09:00:00Z".into(),
    };
    let other_host = HostId("another-host".into());
    let diff_reply = |host: HostId, request, path: &str| BridgeEvent::CheckpointDiffLoaded {
        host_id: host,
        thread_id: thread_id.clone(),
        request_id: Some(request),
        result: Ok(CheckpointDiffResult {
            patch: format!(
                "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-before\n+after\n"
            ),
            changed_paths: vec![path.into()],
            has_more: false,
            next_cursor: None,
        }),
    };
    rt.update(|s, _| {
        s.apply_bridge_event(diff_reply(
            other_host.clone(),
            live_request,
            "wrong-host.rs",
        ));
        s.apply_bridge_event(diff_reply(host_id.clone(), live_request, "side-tree.rs"));
        s.apply_bridge_event(BridgeEvent::CheckpointsLoaded {
            host_id: other_host,
            thread_id: thread_id.clone(),
            checkpoints: vec![CheckpointSummary {
                id: CheckpointId("cp_wrong_host".into()),
                ..baseline.clone()
            }],
        });
        assert!(s.current_workbench().checkpoints.is_empty());
        s.apply_bridge_event(BridgeEvent::CheckpointsLoaded {
            host_id: host_id.clone(),
            thread_id: thread_id.clone(),
            checkpoints: vec![baseline.clone()],
        });
    });
    assert!(
        rt.state
            .current_workbench()
            .diff_state
            .file_index("side-tree.rs")
            .is_some()
    );
    assert!(
        rt.state
            .current_workbench()
            .diff_state
            .file_index("wrong-host.rs")
            .is_none()
    );

    rt.click("wb-tab-tab:checkpoints");
    assert!(rt.find("cp-card-cp_bot_before").is_some());
    assert!(rt.find("cp-card-cp_wrong_host").is_none());
    rt.click("cp-diff-cp_bot_before");
    let BridgeCommand::CheckpointDiff {
        host_id: compare_host,
        thread_id: compare_thread,
        from_checkpoint_id: Some(from),
        to_checkpoint_id: None,
        request_id: Some(compare_request),
    } = std::iter::from_fn(|| commands.try_recv().ok())
        .find(|command| matches!(command, BridgeCommand::CheckpointDiff { .. }))
        .unwrap()
    else {
        panic!("expected a comparison against the chosen checkpoint");
    };
    assert_eq!(
        (compare_host, compare_thread, from),
        (host_id.clone(), thread_id.clone(), baseline.id.clone())
    );
    rt.update(|s, _| {
        s.apply_bridge_event(diff_reply(
            host_id.clone(),
            compare_request,
            "checkpoint-tree.rs",
        ));
        s.apply_bridge_event(diff_reply(host_id.clone(), live_request, "late.rs"));
    });
    assert!(
        rt.state
            .current_workbench()
            .diff_state
            .file_index("checkpoint-tree.rs")
            .is_some()
    );
    assert!(
        rt.state
            .current_workbench()
            .diff_state
            .file_index("late.rs")
            .is_none()
    );

    rt.click("wb-tab-tab:checkpoints");
    rt.click("cp-restore-cp_bot_before");
    assert!(
        commands.try_recv().is_err(),
        "restore requires confirmation"
    );
    rt.click("cp-confirm-cp_bot_before");
    assert!(matches!(
        commands.try_recv().unwrap(),
        BridgeCommand::CheckpointRestore { host_id: host, thread_id: thread, checkpoint_id }
            if host == host_id && thread == thread_id && checkpoint_id == baseline.id
    ));
    assert_eq!(rt.state.workbench.diff_file_count, original_home_files);
}

#[test]
fn bots_permission_widening_requires_confirmation_while_narrowing_dispatches_immediately() {
    use crate::host_bridge::BridgeCommand;
    use pigcode_protocol::BotPermissionLevel;

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.host_bridge = Some(bridge);
    // Drain any initial commands.
    while cmd_rx.try_recv().is_ok() {}

    let (hid, bid) = state
        .bots
        .selected_bot
        .clone()
        .expect("sample bot selected");
    assert_eq!(
        state
            .store
            .bots()
            .bot(&hid, &bid)
            .map(|b| b.permission_level),
        Some(BotPermissionLevel::Workspace)
    );

    // 1. Widening `Workspace -> Full` opens confirmation dialog WITHOUT dispatching `BotUpdate`.
    state.request_bot_permission_level(BotPermissionLevel::Full);
    assert!(
        state.bots.permission_confirm.is_some(),
        "Workspace -> Full must open secondary confirmation dialog"
    );
    assert!(
        cmd_rx.try_recv().is_err(),
        "BotUpdate MUST NOT be sent before confirmation"
    );

    // 2. Confirming dispatches `BotUpdate { permission_level: Some(Full) }`.
    state.confirm_bot_permission_widening();
    assert!(state.bots.permission_confirm.is_none());
    let cmd = cmd_rx.try_recv().expect("expected BotUpdate after confirm");
    match cmd {
        BridgeCommand::BotUpdate { params, .. } => {
            assert_eq!(params.permission_level, Some(BotPermissionLevel::Full));
        }
        other => panic!("expected BotUpdate, got {other:?}"),
    }

    // Reflect `Full` in store, then test narrowing `Full -> Workspace` dispatches immediately.
    if let Some(mut detail) = state.store.bots().bot_detail(&hid, &bid).cloned() {
        detail.summary.permission_level = BotPermissionLevel::Full;
        state.store.bots_mut().set_bot_detail(&hid, detail);
    }
    state.request_bot_permission_level(BotPermissionLevel::Workspace);
    assert!(
        state.bots.permission_confirm.is_none(),
        "narrowing Full -> Workspace must NOT require confirmation"
    );
    let narrow_cmd = cmd_rx
        .try_recv()
        .expect("narrowing Full -> Workspace must dispatch BotUpdate immediately");
    match narrow_cmd {
        BridgeCommand::BotUpdate { params, .. } => {
            assert_eq!(params.permission_level, Some(BotPermissionLevel::Workspace));
        }
        other => panic!("expected BotUpdate, got {other:?}"),
    }

    // 3. Widening `Ask -> Workspace` ALSO requires secondary confirmation without immediate RPC.
    if let Some(mut detail) = state.store.bots().bot_detail(&hid, &bid).cloned() {
        detail.summary.permission_level = BotPermissionLevel::Ask;
        state.store.bots_mut().set_bot_detail(&hid, detail);
    }
    state.request_bot_permission_level(BotPermissionLevel::Workspace);
    assert!(
        state.bots.permission_confirm.is_some(),
        "Ask -> Workspace must require confirmation dialog"
    );
    assert!(
        cmd_rx.try_recv().is_err(),
        "BotUpdate MUST NOT be sent on Ask -> Workspace before confirm"
    );
}

#[test]
fn desktop_activity_heartbeat_throttles_15s_and_fires_immediately_on_focus_change() {
    use crate::host_bridge::BridgeCommand;
    use std::time::{Duration, Instant};

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::new_live();
    state.host_bridge = Some(bridge);
    state.window_focused = true;
    let t0 = Instant::now();
    state.record_user_interaction(t0);

    // First heartbeat fires immediately (and returns `false` so poll never triggers needless UI rebuilds).
    assert!(!state.poll_desktop_activity_heartbeat(t0));
    match cmd_rx.try_recv().expect("initial heartbeat") {
        BridgeCommand::HostDesktopActivity {
            idle_secs,
            window_focused,
        } => {
            assert_eq!(idle_secs, 0);
            assert!(window_focused);
        }
        other => panic!("expected HostDesktopActivity, got {other:?}"),
    }

    // 5 seconds later with same focus: throttled.
    assert!(!state.poll_desktop_activity_heartbeat(t0 + Duration::from_secs(5)));
    assert!(cmd_rx.try_recv().is_err());

    // Focus lost at +6s: fires immediately without waiting 15s!
    state.window_focused = false;
    assert!(!state.poll_desktop_activity_heartbeat(t0 + Duration::from_secs(6)));
    match cmd_rx.try_recv().expect("focus-lost heartbeat") {
        BridgeCommand::HostDesktopActivity {
            idle_secs,
            window_focused,
        } => {
            assert_eq!(idle_secs, 6);
            assert!(!window_focused);
        }
        other => panic!("expected HostDesktopActivity, got {other:?}"),
    }

    // 15 seconds after +6s (at +21s): interval elapsed -> fires again!
    assert!(!state.poll_desktop_activity_heartbeat(t0 + Duration::from_secs(21)));
    match cmd_rx.try_recv().expect("15s interval heartbeat") {
        BridgeCommand::HostDesktopActivity {
            idle_secs,
            window_focused,
        } => {
            assert_eq!(idle_secs, 21);
            assert!(!window_focused);
        }
        other => panic!("expected HostDesktopActivity, got {other:?}"),
    }

    // Focus regained at +22s: fires immediately!
    state.window_focused = true;
    state.record_user_interaction(t0 + Duration::from_secs(22));
    assert!(!state.poll_desktop_activity_heartbeat(t0 + Duration::from_secs(22)));
    match cmd_rx.try_recv().expect("focus-regained heartbeat") {
        BridgeCommand::HostDesktopActivity {
            idle_secs,
            window_focused,
        } => {
            assert_eq!(idle_secs, 0);
            assert!(window_focused);
        }
        other => panic!("expected HostDesktopActivity, got {other:?}"),
    }
}

#[test]
fn bots_list_needs_you_filter_and_badge_update_immediately_plus_avatar_emoji_picker_and_pointer_activity()
 {
    use crate::host_bridge::BridgeCommand;
    use crate::state::{BOT_AVATAR_EMOJIS, BotListFilter};
    use pigcode_protocol::{BotItemId, BotItemStatus, HostEvent};
    use std::time::{Duration, Instant};

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.host_bridge = Some(bridge);
    let stale_interaction = Instant::now() - Duration::from_secs(60);
    state.last_user_interaction = stale_interaction;
    while cmd_rx.try_recv().is_ok() {}

    let (hid, bid) = state
        .bots
        .selected_bot
        .clone()
        .expect("sample bot selected");

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());

    // 1. Opening the OpenBot-style `✎` avatar popover and clicking an emoji preset updates
    //    avatar.emoji, dispatches BotUpdate, AND root `on_any_press` advances
    //    `last_user_interaction` on pointer press!
    rt.click("bot-drawer-avatar-edit-btn");
    rt.click("bot-drawer-emoji-0");
    assert!(
        rt.state.last_user_interaction > stale_interaction,
        "pointer press must record user interaction for host.desktopActivity"
    );
    assert_eq!(
        rt.state
            .store
            .bots()
            .bot(&hid, &bid)
            .and_then(|b| b.avatar.emoji.as_deref()),
        Some(BOT_AVATAR_EMOJIS[0])
    );
    match cmd_rx.try_recv().expect("expected BotUpdate for emoji") {
        BridgeCommand::BotUpdate { params, .. } => {
            assert_eq!(
                params.avatar.as_ref().and_then(|a| a.emoji.as_deref()),
                Some(BOT_AVATAR_EMOJIS[0])
            );
        }
        other => panic!("expected BotUpdate, got {other:?}"),
    }

    // Clicking default robot icon clears `avatar.emoji` back to `None`.
    rt.click("bot-drawer-emoji-default");
    assert_eq!(
        rt.state
            .store
            .bots()
            .bot(&hid, &bid)
            .and_then(|b| b.avatar.emoji.as_deref()),
        None
    );
    while cmd_rx.try_recv().is_ok() {}

    // 2. Initially Bot has 1 active NeedsYou item -> visible in `待处理` filter with badge.
    rt.update(|s, _| s.bots.filter = BotListFilter::NeedsYou);
    rt.frame(0.0);
    assert_eq!(rt.state.store.bots().bot_needs_you_count(&hid, &bid), 1);
    let badge_key = format!("bot-needs-badge-{}-{}", hid.0, bid.0);
    assert!(
        rt.find(&badge_key).is_some(),
        "active NeedsYou badge must render on Bot row"
    );
    assert!(
        rt.find(&format!("bot-row-{}-{}", hid.0, bid.0)).is_some(),
        "Bot with active NeedsYou must appear under 待处理 filter"
    );

    // 3. Answering the NeedsYou item immediately drops `bot_needs_you_count` to 0, while
    //    unified `bot_attention_count` keeps the Bot in `待处理` until its pending learnings
    //    and pending connector pairings are also resolved (P1 #29).
    let initial_attention = rt.state.bot_attention_count(&hid, &bid);
    assert!(
        initial_attention >= 1,
        "initial attention count must include NeedsYou + pending learnings/pairings"
    );
    rt.update(|s, _| {
        let mut item = s
            .store
            .bots()
            .items_for_bot(&hid, &bid)
            .into_iter()
            .find(|i| i.id == BotItemId("item_deploy_choice".into()))
            .cloned()
            .expect("sample needs_you item");
        item.status = BotItemStatus::Working;
        item.version = item.version.saturating_add(1);
        s.store
            .apply_event_for_host(&hid, HostEvent::BotItemChanged { item });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.store.bots().bot_needs_you_count(&hid, &bid), 0);
    assert_eq!(
        rt.state.bot_attention_count(&hid, &bid),
        initial_attention.saturating_sub(1),
        "answering NeedsYou must immediately decrement unified attention count"
    );

    // Clearing the remaining pending learnings & pairings drops unified attention to 0,
    // immediately removing the Bot from `待处理` and clearing its row badge.
    rt.update(|s, _| {
        s.store.bots_mut().set_bot_learnings(
            &hid,
            &bid,
            pigcode_protocol::BotLearningListResult {
                proposals: Vec::new(),
                forgotten_count: 0,
                last_reviewed_at: None,
            },
        );
        s.store
            .bots_mut()
            .set_host_pairings(&hid, Some(&bid), Vec::new());
    });
    rt.frame(0.0);
    assert_eq!(rt.state.bot_attention_count(&hid, &bid), 0);
    assert!(
        rt.find(&format!("bot-row-{}-{}", hid.0, bid.0)).is_none(),
        "resolving all attention items must immediately drop Bot from 待处理 filter"
    );

    // Switching back to `全部` shows the Bot row again, still with NO attention badge.
    rt.update(|s, _| s.bots.filter = BotListFilter::All);
    rt.frame(0.0);
    assert!(
        rt.find(&format!("bot-row-{}-{}", hid.0, bid.0)).is_some(),
        "Bot must still appear under 全部 filter"
    );
    assert!(
        rt.find(&badge_key).is_none(),
        "resolving all attention items must immediately clear list badge without waiting for BotChanged"
    );
}

#[test]
fn bots_c1_unloaded_detail_mutations_never_emit_destructive_bot_update() {
    use pigcode_protocol::{
        BotAvatarConfig, BotBackupModel, BotEstopStatus, BotId, BotListResult, BotPermissionLevel,
        BotSummary, HostId, ProjectId,
    };

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::new_live();
    state.host_bridge = Some(bridge);
    let hid = HostId("host_local".into());
    let bid = BotId("bot_unloaded".into());

    // Populate ONLY summary (BotDetail NOT loaded yet!).
    state.store.bots_mut().set_host_bots(
        &hid,
        BotListResult {
            bots: vec![BotSummary {
                id: bid.clone(),
                host_id: hid.clone(),
                slug: "unloaded".into(),
                name: "Unloaded Bot".into(),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "claude".into(),
                default_instance_id: None,
                default_model_id: None,
                home_thread_id: None,
                permission_level: BotPermissionLevel::Workspace,
                paused: false,
                needs_you_count: 0,
                active_task_count: 0,
                main_unread: false,
                side_unread_dot: false,
                last_preview: None,
                updated_at: "2026-12-06T00:00:00Z".into(),
            }],
            estop: BotEstopStatus::default(),
        },
    );
    state.bots.selected_bot = Some((hid.clone(), bid.clone()));
    assert!(state.store.bots().bot_detail(&hid, &bid).is_none());
    while cmd_rx.try_recv().is_ok() {}

    state.bots.excluded_folder_edit.replace_text(".env");
    state.add_bot_excluded_folder();
    state.remove_bot_excluded_folder(0);
    state.toggle_bot_linked_project(ProjectId("proj_1".into()));
    state.add_bot_backup_model(BotBackupModel {
        agent_id: "claude".into(),
        instance_id: None,
        model_id: Some("claude-sonnet-4-5".into()),
        effort: None,
    });
    state.remove_bot_backup_model(0);

    assert!(
        cmd_rx.try_recv().is_err(),
        "mutations while BotDetail is None MUST NOT dispatch BotUpdate"
    );
    assert_eq!(
        state.bots.excluded_folder_edit.text, ".env",
        "rejected excluded_folder input must be preserved"
    );
}

#[test]
fn bots_c2_transcript_user_menu_omits_home_mutating_actions() {
    use crate::state::UserMessageMenuState;

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    let original_home = state.home_view.clone();
    state.open_bots_page();
    state.host_bridge = Some(bridge);
    while cmd_rx.try_recv().is_ok() {}

    // Open the user message menu on the Bot transcript.
    state.user_message_menu = Some(UserMessageMenuState {
        message_key: "msg_bot_1".into(),
        anchor_key: "bot-chat-composer-card".into(),
        body: "hello bot".into(),
        timestamp_label: "09:30".into(),
        user_seq: Some(1),
        fork_through_seq: Some(3),
        checkpoint_id: Some("cp_1".into()),
        skill_refs: Vec::new(),
    });

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.frame(0.0);

    assert!(
        rt.find("user-menu-copy").is_some(),
        "Bot transcript user menu must offer copy"
    );
    assert!(
        rt.find("user-menu-fork").is_none(),
        "Bot transcript user menu MUST NOT offer Home thread fork"
    );
    assert!(
        rt.find("user-menu-undo").is_none(),
        "Bot transcript user menu MUST NOT offer Home thread undo"
    );
    assert!(
        rt.find("user-menu-undo-chat-only").is_none(),
        "Bot transcript user menu MUST NOT offer Home chat-only undo"
    );
    assert_eq!(rt.state.home_view, original_home);
    assert!(cmd_rx.try_recv().is_err());
}

#[test]
fn bots_create_rejects_unavailable_and_signed_out_agents() {
    use crate::host_bridge::{BridgeCommand, HostBridge};
    use pigcode_protocol::AgentInstanceOption;

    let agent = |id, agent_id, name, available, auth_state| -> AgentInstanceOption {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "agentId": agent_id,
            "displayName": name,
            "available": available,
            "authState": auth_state,
        }))
        .expect("Agent fixture")
    };
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (host_id, _) = state.bots.selected_bot.clone().expect("sample local Bot");
    state.local_host_id = Some(host_id.clone());
    state.store.set_host_agents(
        &host_id,
        vec![
            agent("kiro-acp", "acp", "Kiro", false, "unknown"),
            agent("signed-out", "claude", "Claude", true, "unauthenticated"),
            agent("ready-codex", "codex", "Codex", true, "authenticated"),
            agent("custom-acp", "acp", "Custom ACP", true, "unknown"),
        ],
        Some("ready-codex".into()),
    );
    let (bridge, mut rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.open_create_bot_modal();
    state.bots.create_draft.name_edit.replace_text("值班助手");

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.click("bot-create-model-trigger");
    assert!(rt.find("model-rail-agent-kiro-acp").is_none());
    assert!(rt.find("model-rail-agent-signed-out").is_none());
    rt.click("model-row-ready-codex-default");
    assert_eq!(
        rt.state.bots.create_draft.instance_id.as_deref(),
        Some("ready-codex")
    );
    rt.key(key(Key::Escape));
    rt.frame(0.1);
    assert!(rt.state.bots.create_draft.open && !rt.state.bots.create_draft.model_menu_open);
    rt.update(|s, _| {
        let mut refreshed = s
            .store
            .host_slot(&host_id)
            .expect("host slot")
            .agents
            .clone();
        refreshed
            .iter_mut()
            .find(|agent| agent.id == "ready-codex")
            .expect("Codex")
            .available = false;
        s.store.set_host_agents(&host_id, refreshed, None);
        s.submit_create_bot();
    });
    assert!(rt.state.bots.create_draft.error.is_some());
    assert_eq!(rt.state.bots.create_draft.name_edit.text, "值班助手");
    assert!(
        rx.try_recv().is_err(),
        "a stale selection must not reach Host"
    );

    rt.click("bot-create-avatar-1");
    rt.click("bot-create-model-trigger");
    rt.click("model-rail-agent-custom-acp");
    rt.click("model-row-custom-acp-default");
    rt.key(key(Key::Escape));
    rt.click("bot-create-submit-btn");
    let Ok(BridgeCommand::BotCreate {
        host_id: target,
        params,
        ..
    }) = rx.try_recv()
    else {
        panic!("a CLI with unverified credentials can still be chosen explicitly");
    };
    assert_eq!(target, host_id);
    assert_eq!(params.name, "值班助手");
    assert_eq!(params.default_instance_id.as_deref(), Some("custom-acp"));
    assert!(params.avatar.emoji.is_some());
    assert!(params.request_id.is_some());
}

#[test]
fn bots_c3_modal_interior_clicks_do_not_dismiss_while_scrim_does() {
    use pigcode_protocol::BotPermissionLevel;

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.open_create_bot_modal();

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.frame(0.0);
    assert!(rt.state.bots.create_draft.open);

    // Clicking inside dialog background must NOT dismiss.
    let (dx, dy) = rt.find("bot-create-dialog").expect("create modal dialog");
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert!(
        rt.state.bots.create_draft.open,
        "clicking inside bot-create-dialog must absorb pointer hit and stay open"
    );

    rt.click("bot-create-cancel-btn");
    assert!(
        !rt.state.bots.create_draft.open,
        "cancel returns from the inline creation page"
    );

    // Repeat for permission widening confirmation modal.
    rt.update(|s, _| s.request_bot_permission_level(BotPermissionLevel::Full));
    rt.frame(0.0);
    assert!(rt.state.bots.permission_confirm.is_some());
    let (px, py) = rt
        .find("bot-perm-confirm-dialog")
        .expect("permission confirm dialog");
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    assert!(
        rt.state.bots.permission_confirm.is_some(),
        "clicking inside permission confirm dialog must NOT dismiss it"
    );
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(0.0);
    assert!(
        rt.state.bots.permission_confirm.is_none(),
        "clicking scrim outside permission confirm modal must dismiss it"
    );
}

#[test]
fn bots_c4_switching_bots_clears_state_and_ignores_stale_rpc_results() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent};
    use pigcode_protocol::{BotDocWriteResult, BotTaskState, BotTaskSummary, ThreadId};

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.host_bridge = Some(bridge);
    while cmd_rx.try_recv().is_ok() {}

    let (hid_a, bid_a) = state.bots.selected_bot.clone().expect("bot A");
    let (hid_b, bid_b) = state
        .store
        .bots()
        .all_bots()
        .into_iter()
        .find(|b| b.id != bid_a)
        .map(|b| (b.host_id.clone(), b.id.clone()))
        .expect("bot B");

    state.bots.soul_edit.replace_text("Bot A Soul");
    state.bots.memory_edit.replace_text("Bot A Memory");
    state.bots.chat_composer_edit.replace_text("Draft for A");
    state.bots.soul_dirty = true;
    state.bots.memory_dirty = true;

    // Switching to Bot B must wipe Bot A editors & loaded_for markers.
    state.select_bot(hid_b.clone(), bid_b.clone());
    assert!(state.bots.soul_edit.text.is_empty());
    assert!(state.bots.memory_edit.text.is_empty());
    assert!(state.bots.chat_composer_edit.text.is_empty());
    assert!(state.bots.soul_loaded_for.is_none());
    assert!(state.bots.memory_loaded_for.is_none());
    while cmd_rx.try_recv().is_ok() {}

    // Attempting to save SOUL.md before Bot B's SOUL is loaded MUST be a no-op!
    state.save_bot_soul();
    assert!(
        cmd_rx.try_recv().is_err(),
        "save_bot_soul must be blocked until soul_loaded_for matches selected_bot"
    );

    // Stale in-flight BotSoulSaved for Bot A must NOT clear Bot B's dirty flag.
    state.bots.soul_dirty = true;
    state.bots.soul_saving = true;
    state.apply_bridge_event(BridgeEvent::BotSoulSaved {
        host_id: hid_a.clone(),
        bot_id: bid_a.clone(),
        save_gen: 1,
        result: Ok(BotDocWriteResult {
            updated_at: "2026-12-06T10:00:00Z".into(),
        }),
    });
    assert!(
        state.bots.soul_dirty && state.bots.soul_saving,
        "stale BotSoulSaved for Bot A must not clear Bot B editor flags"
    );

    // Stale in-flight BotTaskCreated for Bot A must NOT hijack Bot B's active thread.
    let stale_tid = ThreadId("th_stale_from_a".into());
    state.apply_bridge_event(BridgeEvent::BotTaskCreated {
        host_id: hid_a.clone(),
        bot_id: bid_a.clone(),
        draft_submit_gen: 0,
        result: Ok(BotTaskSummary {
            thread_id: stale_tid.clone(),
            bot_id: bid_a.clone(),
            host_id: hid_a.clone(),
            title: "Stale Task A".into(),
            state: BotTaskState::Running,
            hold_reason: None,
            project_id: None,
            worktree_id: None,
            routine_id: None,
            is_archived_topic: false,
            has_conversation: Some(true),
            unread: false,
            updated_at: "2026-12-06T10:01:00Z".into(),
        }),
    });
    assert_eq!(state.bots.active_side_thread_id, None);
    assert!(
        state
            .bots
            .open_topics
            .get(&(hid_a.clone(), bid_a.clone()))
            .unwrap()
            .contains(&stale_tid)
    );
    assert_eq!(
        state.bots.selected_bot,
        Some((hid_b.clone(), bid_b.clone()))
    );

    // Non-identity BotUpdated (e.g. avatar/policy) must preserve unsaved identity edits on Bot B.
    state.bots.name_edit.replace_text("Unsaved Name Edit");
    state.bots.identity_dirty = true;
    state.bots.identity_saving = false;
    let detail_b = state
        .store
        .bots()
        .bot_detail(&hid_b, &bid_b)
        .cloned()
        .expect("detail B");
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid_b.clone(),
        bot_id: bid_b.clone(),
        identity_save_gen: None,
        update_gen: 0,
        result: Ok(Box::new(detail_b)),
    });
    assert_eq!(state.bots.name_edit.text, "Unsaved Name Edit");
    assert!(state.bots.identity_dirty);

    // Failed BotUpdated must trigger BotGet to roll back optimistic updates.
    while cmd_rx.try_recv().is_ok() {}
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid_b.clone(),
        bot_id: bid_b.clone(),
        identity_save_gen: None,
        update_gen: 0,
        result: Err("boom".into()),
    });
    assert!(matches!(
        cmd_rx.try_recv().ok(),
        Some(BridgeCommand::BotGet { host_id, bot_id, .. }) if host_id == hid_b && bot_id == bid_b
    ));
}

#[test]
fn bots_i1_i4_i6_i7_question_card_send_failed_archived_popovers_and_pruning() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent};
    use pigcode_protocol::{
        BotItemId, BotItemStatus, BotTaskState, HostEvent, PendingRequestKind, PendingRequestView,
        QuestionItem, QuestionOption, RequestId, RunId,
    };
    use rune::TextEdit;

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.host_bridge = Some(bridge);
    while cmd_rx.try_recv().is_ok() {}

    let (hid, bid) = state.bots.selected_bot.clone().expect("bot selected");
    let (_, home_tid) = state.active_bot_thread_id().expect("home thread");

    // I4: SendFailed restores drafted text back into chat_composer_edit.
    state.bots.chat_composer_edit.replace_text("请检查测试失败");
    state.send_bot_chat_message();
    assert!(state.bots.chat_composer_edit.text.is_empty());
    let sent_local_id = match cmd_rx.try_recv().expect("RunStart") {
        BridgeCommand::RunStart { local_send_id, .. } => local_send_id,
        other => panic!("expected RunStart, got {other:?}"),
    };
    state.apply_bridge_event(BridgeEvent::SendFailed {
        local_id: sent_local_id,
        error: "network timeout".into(),
    });
    assert_eq!(
        state.bots.chat_composer_edit.text, "请检查测试失败",
        "SendFailed must restore drafted Bot message"
    );

    // I1: PendingRequestKind::Question renders alongside chat & dispatches AnswerQuestion.
    let q_req_id = RequestId("req_bot_q_1".into());
    state
        .store
        .timeline_mut(&home_tid)
        .pending_requests
        .push(PendingRequestView {
            id: q_req_id.clone(),
            thread_id: home_tid.clone(),
            run_id: RunId("run_q".into()),
            kind: PendingRequestKind::Question,
            created_at: "2026-12-06T10:00:00Z".into(),
            approval: None,
            questions: Some(vec![QuestionItem {
                id: "q1".into(),
                header: Some("部署策略".into()),
                question: "选择目标环境".into(),
                multi_select: false,
                options: vec![
                    QuestionOption {
                        label: "Staging".into(),
                        description: None,
                    },
                    QuestionOption {
                        label: "Production".into(),
                        description: None,
                    },
                ],
            }]),
        });

    let item_id = BotItemId("item_deploy_choice".into());
    state
        .bots
        .item_reply_edits
        .insert((hid.clone(), item_id.clone()), TextEdit::new("custom note"));

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.frame(0.0);

    assert!(
        rt.find(&format!("bot-question-card-{}", q_req_id.0))
            .is_some(),
        "PendingRequestKind::Question card must render on Bot thread"
    );
    rt.click(&format!("bot-q-opt-{}-q1-0", q_req_id.0));
    rt.click(&format!("bot-question-submit-{}", q_req_id.0));
    match cmd_rx.try_recv().expect("AnswerQuestion") {
        BridgeCommand::AnswerQuestion {
            host_id,
            request_id,
            answers,
        } => {
            assert_eq!(host_id, hid);
            assert_eq!(request_id, q_req_id);
            assert_eq!(answers.len(), 1);
            assert_eq!(answers[0].selected, vec!["Staging".to_owned()]);
        }
        other => panic!("expected AnswerQuestion, got {other:?}"),
    }

    // Opening a create form dismisses the sidebar menu and existing popovers.
    rt.click("bots-create-btn");
    assert!(rt.state.bots.create_menu_open);
    rt.update({
        let hid_s = hid.clone();
        let iid_s = item_id.clone();
        move |s, _| {
            s.bots.snooze_menu_item_id = Some((hid_s, iid_s));
            s.open_create_bot_modal();
        }
    });
    assert!(
        !rt.state.bots.create_menu_open && rt.state.bots.snooze_menu_item_id.is_none(),
        "opening modal must close all Bot popovers"
    );
    rt.update(|s, _| s.bots.create_draft.open = false);
    rt.frame(0.0);

    // Opening snooze popover via button, then dismissing cleanly via scrim.
    let snooze_btn_key = format!("bot-item-snooze-btn-{}-{}", hid.0, item_id.0);
    rt.click(&snooze_btn_key);
    assert_eq!(
        rt.state.bots.snooze_menu_item_id,
        Some((hid.clone(), item_id.clone()))
    );
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(0.0);
    assert!(rt.state.bots.snooze_menu_item_id.is_none());

    // I4: Selecting an archived side thread shows restore banner and blocks send!
    let archived_tid = rt
        .state
        .store
        .bots()
        .tasks_for_bot(&hid, &bid)
        .iter()
        .find(|t| t.state == BotTaskState::Archived)
        .map(|t| t.thread_id.clone())
        .expect("sample archived task");
    rt.update(move |s, _| {
        s.select_bot_thread(Some(archived_tid));
        s.bots.chat_composer_edit.replace_text("should not send");
        s.send_bot_chat_message();
    });
    rt.frame(0.0);
    assert!(
        rt.find("bot-archived-thread-banner").is_some(),
        "archived side thread must render restore banner"
    );
    assert!(
        rt.find("bot-chat-composer-card").is_none(),
        "archived side thread must hide active composer"
    );
    while let Ok(cmd) = cmd_rx.try_recv() {
        assert!(
            !matches!(cmd, BridgeCommand::RunStart { .. }),
            "archived side thread MUST NOT dispatch RunStart"
        );
    }

    // I7: Resolving item via BotItemChanged prunes item_reply_edits cleanly.
    let mut resolved = rt
        .state
        .store
        .bots()
        .items_for_bot(&hid, &bid)
        .into_iter()
        .find(|i| i.id == item_id)
        .cloned()
        .expect("item");
    resolved.status = BotItemStatus::Done;
    resolved.version = resolved.version.saturating_add(1);
    let hid_for_item = hid.clone();
    rt.update(move |s, _| {
        s.apply_bridge_event(BridgeEvent::HostEvent {
            host_id: hid_for_item,
            event: HostEvent::BotItemChanged { item: resolved },
        });
    });
    assert!(
        !rt.state
            .bots
            .item_reply_edits
            .contains_key(&(hid.clone(), item_id)),
        "item_reply_edits must be pruned once item leaves NeedsYou"
    );

    // I3 + I7: RemoteHostRemoved prunes host item edits cleanly.
    let remote_hid = rt
        .state
        .store
        .bots()
        .all_bots()
        .into_iter()
        .find(|b| b.host_id != hid)
        .map(|b| b.host_id.clone())
        .expect("remote host bot");
    let remote_item_id = BotItemId("item_remote_stale".into());
    rt.update({
        let rh = remote_hid.clone();
        let rid = remote_item_id.clone();
        move |s, _| {
            s.bots
                .item_reply_edits
                .insert((rh.clone(), rid), TextEdit::new("remote draft"));
            s.apply_bridge_event(BridgeEvent::RemoteHostRemoved(rh));
        }
    });
    assert!(
        !rt.state
            .bots
            .item_reply_edits
            .contains_key(&(remote_hid, remote_item_id)),
        "RemoteHostRemoved must prune item_reply_edits for removed host"
    );
}

#[test]
fn bots_openbot_im_bubbles_welcome_reactions_quote_pin_and_steps_work() {
    use pigcode_protocol::{RunId, ThreadEvent, ThreadEventPayload};

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();

    // 1. Fresh Bot with empty main thread shows OpenBot welcome card & `- 跳过` -> `- 已跳过` + ready bubble.
    let (res_hid, res_bid) = state
        .store
        .bots()
        .all_bots()
        .into_iter()
        .find(|b| b.slug == "research-brief")
        .map(|b| (b.host_id.clone(), b.id.clone()))
        .expect("research-brief sample bot");
    state.select_bot(res_hid, res_bid);

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.frame(0.0);
    assert!(
        rt.find("bot-welcome-card").is_some(),
        "empty Bot main thread must render OpenBot welcome onboarding card"
    );
    assert!(rt.find("bot-welcome-skip-btn").is_some());
    rt.click("bot-welcome-skip-btn");
    assert!(
        rt.find("bot-welcome-skipped-badge").is_some(),
        "skipping welcome card must show `- 已跳过` badge"
    );
    assert!(
        rt.find("bot-welcome-ready-bubble").is_some(),
        "skipping welcome card must reveal companion ready bubble"
    );

    // 2. Switch to a Bot with a multi-step turn and verify the bubble, action row,
    //    reaction toggle, quote-reply banner, and pin bar.
    let (code_hid, code_bid, home_tid) = rt
        .state
        .store
        .bots()
        .all_bots()
        .into_iter()
        .find(|b| b.slug == "code-watch")
        .and_then(|b| Some((b.host_id.clone(), b.id.clone(), b.home_thread_id.clone()?)))
        .expect("code-watch sample bot");
    rt.update(move |s, _| {
        s.select_bot(code_hid, code_bid);
        let tl = s.store.timeline_mut(&home_tid);
        let run_id = RunId("run_im_step_demo".into());
        let base = tl.latest_seq;
        for (offset, payload) in [
            (
                1,
                ThreadEventPayload::MessageUser {
                    text: "你好".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ),
            (
                2,
                ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: Some("claude".into()),
                    model_id: Some("claude-sonnet-4-5".into()),
                },
            ),
            (
                3,
                ThreadEventPayload::ToolStarted {
                    tool_id: "tool_im_1".into(),
                    tool_name: "Bash".into(),
                    summary: Some("cargo clippy --workspace".into()),
                    input: None,
                    parent_tool_use_id: None,
                },
            ),
            (
                4,
                ThreadEventPayload::ToolCompleted {
                    tool_id: "tool_im_1".into(),
                    tool_name: "Bash".into(),
                    is_error: false,
                    output: Some("0 warnings".into()),
                    parent_tool_use_id: None,
                },
            ),
            (
                5,
                ThreadEventPayload::MessageAssistant {
                    text: "随时可以给我发消息，想做什么都行。".into(),
                    parent_tool_use_id: None,
                },
            ),
            (
                6,
                ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            ),
        ] {
            tl.apply_event(ThreadEvent {
                seq: base + offset,
                thread_id: home_tid.clone(),
                run_id: (offset >= 2).then(|| run_id.clone()),
                created_at: "2026-12-06T09:40:00Z".into(),
                payload,
            });
        }
    });
    rt.frame(0.0);

    let turn_key = rt
        .state
        .active_bot_thread_id()
        .and_then(|(_, tid)| {
            rt.state
                .store
                .timeline(&tid)
                .and_then(|tl| tl.projected_turns().last().map(|t| t.key.clone()))
        })
        .expect("projected IM turn");

    let step_pill_key = format!("bot-step-pill-{turn_key}");
    for width in [760.0, 1360.0] {
        rt.set_viewport((width, 860.0), 1.0);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.35);
        let (bubble, _) = rt.presented(&format!("bot-msg-bubble-{turn_key}")).unwrap();
        let (actions, _) = rt
            .presented(&format!("bot-msg-actions-{turn_key}"))
            .unwrap();
        let (step, _) = rt.presented(&step_pill_key).unwrap();
        let (column, _) = rt.presented("bot-im-transcript-column").unwrap();
        assert!(
            actions[1] >= bubble[1] + bubble[3] && (actions[0] - bubble[0]).abs() <= 6.0,
            "short reply actions {actions:?} must sit below the left edge of {bubble:?}"
        );
        assert!(step[0] + step[2] <= column[0] + column[2] + 1.0);
        assert!(
            bubble[2] < column[2],
            "short replies should keep their natural width"
        );
    }
    rt.click(&step_pill_key);
    assert!(
        rt.find(&format!("bot-step-list-{turn_key}")).is_some(),
        "clicking the step pill must expand OpenBot AgentStepList"
    );

    // Reaction picker popover -> adds reaction pill under bubble.
    rt.click(&format!("bot-react-btn-{turn_key}"));
    assert!(rt.find("bot-reaction-picker-popover").is_some());
    rt.click("bot-react-choice-0");
    assert!(
        rt.find(&format!("bot-reaction-pill-{turn_key}-0"))
            .is_some()
    );

    // Quote-reply button mounts ReplyQuote banner in composer.
    rt.click(&format!("bot-reply-btn-{turn_key}"));
    assert!(rt.find("bot-composer-reply-quote").is_some());
    rt.click("bot-composer-reply-clear");
    assert!(rt.find("bot-composer-reply-quote").is_none());

    // Overflow menu -> pin message mounts Pinned bar beneath header.
    rt.click(&format!("bot-more-btn-{turn_key}"));
    assert!(rt.find("bot-message-more-popover").is_some());
    rt.click("bot-more-pin");
    assert!(
        rt.find("bot-pinned-bar").is_some(),
        "pinning a Bot message must show pinned-messages bar"
    );
}

#[test]
fn bots_openbot_composer_add_menu_skills_chat_color_visual_routine_and_advanced_work() {
    use crate::host_bridge::BridgeCommand;
    use crate::state::{BOT_CHAT_COLORS, BotDrawerPage, BotRoutineSchedulePreset, RunningSendMode};

    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.host_bridge = Some(bridge);
    while cmd_rx.try_recv().is_ok() {}

    let (hid, bid) = state
        .bots
        .selected_bot
        .clone()
        .expect("sample bot selected");
    state
        .bots
        .skills_by_host
        .insert(hid.clone(), state.settings.skills.clone());

    let mut rt = Runtime::new(state, view, (1360.0, 1120.0), Env::default());
    rt.frame(0.0);

    // 1. Composer `+` menu -> Skill picker attaches `$skill` chip isolated from Home composer.
    assert!(rt.find("bot-composer-add-btn").is_some());
    assert!(rt.find("bot-composer-context-btn").is_some());
    rt.click("bot-composer-add-btn");
    assert!(rt.find("bot-composer-add-popover").is_some());
    rt.click("bot-composer-add-skill");
    assert!(rt.find("bot-composer-skill-popover").is_some());
    let first_skill_id = rt.state.settings.skills[0].id.clone();
    rt.click(&format!("bot-skill-pick-{first_skill_id}"));
    assert_eq!(rt.state.bots.composer_skills.len(), 1);
    assert!(
        rt.state.composer.pending_skills.is_empty(),
        "Bot composer skill chip must stay isolated from Home composer"
    );

    // 2. Context ring popover renders & triggers compact cleanly.
    rt.click("bot-composer-context-btn");
    assert!(rt.find("bot-composer-context-popover").is_some());
    rt.click("bot-composer-compact-btn");
    assert!(matches!(
        cmd_rx.try_recv(),
        Ok(BridgeCommand::ThreadCompact { .. })
    ));

    // 3. Drawer Root: Chat Color popover persists `avatar.chat_color_hex` via BotUpdate.
    rt.click("bot-drawer-chat-color-trigger");
    assert!(rt.find("bot-chat-color-popover").is_some());
    rt.click("bot-chat-color-opt-1");
    assert_eq!(
        rt.state
            .store
            .bots()
            .bot(&hid, &bid)
            .and_then(|b| b.avatar.chat_color_hex.as_deref()),
        Some(BOT_CHAT_COLORS[1].1)
    );
    match cmd_rx
        .try_recv()
        .expect("expected BotUpdate for chat_color")
    {
        BridgeCommand::BotUpdate { params, .. } => {
            assert_eq!(
                params
                    .avatar
                    .as_ref()
                    .and_then(|a| a.chat_color_hex.as_deref()),
                Some(BOT_CHAT_COLORS[1].1)
            );
        }
        other => panic!("expected BotUpdate, got {other:?}"),
    }

    // 4. Drawer -> Skills subpage toggles default skill cleanly.
    rt.click("bot-drawer-nav-skills");
    assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Skills);
    assert!(rt.find("bot-subpage-skills").is_some());
    rt.click("bot-drawer-back-btn");

    // 5. Drawer -> Routines visual weekly schedule picker generates exact 5-field Cron.
    rt.update(|s, _| s.open_bot_drawer_page(BotDrawerPage::Routines));
    rt.frame(0.0);
    rt.click("bot-routine-new-btn");
    rt.update(|s, _| {
        s.bots.routine_draft.schedule_preset = BotRoutineSchedulePreset::Weekly;
        s.bots.routine_draft.weekdays = [true, false, true, false, false, false, false];
        s.bots.routine_draft.hour = 10;
        s.bots.routine_draft.minute = 15;
        s.bots.routine_draft.sync_schedule_from_visual();
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state.bots.routine_draft.schedule_edit.text,
        "15 10 * * 1,3"
    );
    rt.click("bot-drawer-back-btn");

    // 6. Drawer -> Advanced subpage switches busy-message mode & opens clear-history confirm.
    rt.update(|s, _| s.open_bot_drawer_page(BotDrawerPage::Advanced));
    rt.frame(0.0);
    assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Advanced);
    assert!(rt.find("bot-subpage-advanced").is_some());
    rt.update(|s, _| s.bots.busy_message_mode = RunningSendMode::Steer);
    rt.frame(0.0);
    assert_eq!(rt.state.bots.busy_message_mode, RunningSendMode::Steer);
    assert!(
        rt.find("bot-advanced-clear-btn").is_none(),
        "P2-3: conflicting `清空历史记录` button must be removed"
    );
    assert!(
        rt.find("bot-advanced-compact-btn").is_some(),
        "P2-3: explicit `压缩当前上下文` button must be rendered"
    );
    rt.click("workbench-add-tab-btn");
    rt.click("bot-wb-launch-topics");
    assert!(rt.find("bot-topics-archive-main").is_none());
    assert!(rt.find("bot-topic-home").is_none());
}

#[test]
fn bots_pillar1_learning_proposals_readd_guard_and_bot_skills_work() {
    use crate::state::BotDrawerPage;

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let mut rt = Runtime::new(state, view, (1440.0, 900.0), Env::default());
    rt.frame(0.0);

    // 1. Memory subpage renders pending memory proposal + Re-add Guard counter + review button.
    rt.click("bot-drawer-nav-memory");
    assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Memory);
    assert!(rt.find("bot-memory-review-btn").is_some());
    assert!(rt.find("bot-learning-mem-lrn_sample_mem_1").is_some());
    assert!(rt.find("bot-memory-readd-guard-row").is_some());

    // Approving memory proposal appends fact into MEMORY.md editor and resolves proposal.
    rt.click("bot-learning-approve-lrn_sample_mem_1");
    assert!(
        rt.state.bots.memory_edit.text.contains("禁止嵌套边框卡片"),
        "approved proposal must update memory_edit in offline mode"
    );
    assert!(rt.find("bot-learning-mem-lrn_sample_mem_1").is_none());

    // Clearing Re-add Guard resets forgotten_count to 0.
    assert_eq!(
        rt.state
            .store
            .bots()
            .forgotten_memory_count_for_bot(&hid, &bid),
        2
    );
    rt.click("bot-learning-clear-guards-btn");
    assert_eq!(
        rt.state
            .store
            .bots()
            .forgotten_memory_count_for_bot(&hid, &bid),
        0
    );
    rt.click("bot-drawer-back-btn");

    // 2. Skills subpage renders pending skill draft + BotHome learned skills.
    rt.click("bot-drawer-nav-skills");
    assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Skills);
    assert!(rt.find("bot-skill-draft-lrn_sample_skill_1").is_some());
    assert!(rt.find("bot-home-skill-release-preflight").is_some());

    // Approving skill draft creates the new BotHome skill and removes the draft row.
    rt.click("bot-skill-draft-approve-lrn_sample_skill_1");
    assert!(rt.find("bot-skill-draft-lrn_sample_skill_1").is_none());
    assert!(rt.find("bot-home-skill-worktree-clippy-fix").is_some());

    // Insert attaches skill into composer; Delete removes BotHome skill.
    rt.click("bot-home-skill-insert-worktree-clippy-fix");
    assert!(
        rt.state
            .bots
            .composer_skills
            .iter()
            .any(|s| s.id == "bot-skill:worktree-clippy-fix")
    );
    rt.click("bot-home-skill-del-worktree-clippy-fix");
    assert!(
        rt.find("bot-home-skill-del-confirm-worktree-clippy-fix")
            .is_some(),
        "deleting a Bot skill must require inline confirmation"
    );
    rt.click("bot-home-skill-del-ok-worktree-clippy-fix");
    assert!(rt.find("bot-home-skill-worktree-clippy-fix").is_none());
}

#[test]
fn bots_pillar2_connectors_create_toggle_test_and_delete_work() {
    use crate::state::BotDrawerPage;
    use pigcode_protocol::BotConnectorKind;

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let mut rt = Runtime::new(state, view, (1440.0, 1120.0), Env::default());
    rt.frame(0.0);

    // Navigate to Connectors subpage.
    rt.click("bot-drawer-nav-connectors");
    assert_eq!(rt.state.bots.drawer_page, BotDrawerPage::Connectors);
    assert!(rt.find("bot-subpage-connectors").is_some());
    assert!(rt.find("bot-connector-row-conn_sample_feishu").is_some());
    assert!(rt.find("bot-connector-events-group").is_some());

    // Open create form, select Slack (index 2 -> defaults to Outbound Socket Mode), submit new connector.
    rt.click("bot-connector-new-btn");
    assert!(rt.find("bot-connector-create-form").is_some());
    rt.click("bot-connector-kind-2");
    assert_eq!(rt.state.bots.connector_draft.kind, BotConnectorKind::Slack);
    assert_eq!(
        rt.state.bots.connector_draft.transport,
        pigcode_protocol::BotConnectorTransport::Outbound
    );
    rt.update(|s, _| {
        s.bots
            .connector_draft
            .name_edit
            .replace_text("Slack Ops 频道");
        s.bots
            .connector_draft
            .app_token_edit
            .replace_text("xapp-1-demo");
        s.bots
            .connector_draft
            .bot_token_edit
            .replace_text("xoxb-demo");
    });
    rt.frame(0.0);
    rt.click("bot-connector-save-btn");
    assert_eq!(
        rt.state.store.bots().connectors_for_bot(&hid, &bid).len(),
        3
    );

    // Round-2 P2-4: in-place edit existing IM connector preserves id, route_token, & secrets.
    let orig_route_token = rt
        .state
        .store
        .bots()
        .connectors_for_bot(&hid, &bid)
        .iter()
        .find(|c| c.id.0 == "conn_sample_feishu")
        .and_then(|c| c.route_token.clone())
        .expect("sample feishu route token");
    rt.click("bot-connector-edit-conn_sample_feishu");
    assert!(rt.state.bots.connector_draft.open);
    assert_eq!(
        rt.state
            .bots
            .connector_draft
            .editing_id
            .as_ref()
            .map(|id| id.0.as_str()),
        Some("conn_sample_feishu")
    );
    assert_eq!(
        rt.state.bots.connector_draft.name_edit.text,
        "飞书研发值班群"
    );
    rt.update(|s, _| {
        s.bots
            .connector_draft
            .allowed_senders_edit
            .replace_text("ou_alice, ou_bob");
    });
    rt.frame(0.0);
    rt.click("bot-connector-save-btn");
    assert!(!rt.state.bots.connector_draft.open);
    assert_eq!(
        rt.state.store.bots().connectors_for_bot(&hid, &bid).len(),
        3,
        "editing in place must not create a duplicate connector"
    );
    let edited = rt
        .state
        .store
        .bots()
        .connectors_for_bot(&hid, &bid)
        .iter()
        .find(|c| c.id.0 == "conn_sample_feishu")
        .expect("edited feishu connector");
    assert_eq!(
        edited.route_token.as_deref(),
        Some(orig_route_token.as_str()),
        "editing in place must preserve original webhook route_token"
    );
    assert!(edited.has_app_secret);
    assert_eq!(
        edited.allowed_senders,
        vec!["ou_alice".to_owned(), "ou_bob".to_owned()]
    );

    // Approve sample 8-digit DM pairing code -> adds sender to allowlist and clears queue!
    assert!(rt.find("bot-pairing-row-K7M4P9X2").is_some());
    rt.click("bot-pairing-approve-K7M4P9X2");
    assert!(rt.find("bot-pairing-row-K7M4P9X2").is_none());
    let paired_conn = rt
        .state
        .store
        .bots()
        .connectors_for_bot(&hid, &bid)
        .iter()
        .find(|c| c.id.0 == "conn_sample_feishu")
        .expect("feishu connector after pairing");
    assert!(
        paired_conn
            .allowed_senders
            .contains(&"ou_new_teammate".to_owned()),
        "approving 8-digit pairing code must add sender to connector allowlist"
    );

    // Test existing connector appends a Delivered event to ledger.
    let prev_events = rt
        .state
        .store
        .bots()
        .connector_events_for_bot(&hid, &bid)
        .len();
    rt.click("bot-connector-test-conn_sample_feishu");
    assert_eq!(
        rt.state
            .store
            .bots()
            .connector_events_for_bot(&hid, &bid)
            .len(),
        prev_events + 1
    );

    // Delete sample webhook connector requires inline confirmation before removal.
    rt.click("bot-connector-del-conn_sample_ci");
    assert!(
        rt.find("bot-connector-del-confirm-conn_sample_ci")
            .is_some(),
        "deleting a connector must show inline confirmation first"
    );
    rt.click("bot-connector-del-ok-conn_sample_ci");
    assert!(rt.find("bot-connector-row-conn_sample_ci").is_none());
}

#[test]
fn bots_milestone5_channel_clears_workbench_routine_edit_and_ime_guards() {
    use crate::state::BotDrawerPage;

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let ch_id = state
        .store
        .bots()
        .all_channels()
        .first()
        .expect("sample channel")
        .id
        .clone();

    // 1. Opening side thread workbench and then switching to a group channel must close workbench!
    let wt_tid = state
        .store
        .bots()
        .tasks_for_bot(&hid, &bid)
        .iter()
        .find(|t| t.worktree_id.is_some())
        .expect("sample worktree task")
        .thread_id
        .clone();
    state.select_bot_thread(Some(wt_tid));
    state.open_bot_workbench();
    assert!(state.show_workbench());

    state.select_bot_channel(hid.clone(), ch_id.clone());
    assert!(
        !state.show_workbench(),
        "selecting a group channel must dismiss the previous Bot worktree workbench"
    );
    assert!(state.bot_workbench.is_none());

    // 2. Esc closes channel drawer and channel create modal.
    state.toggle_workbench();
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(!state.channel_workbench.open);

    state.open_create_channel_modal();
    assert!(state.bots.channel_create_draft.open);
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(!state.bots.channel_create_draft.open);

    // 3. Routine editing preserves existing routine ID & updates in place.
    state.select_bot(hid.clone(), bid.clone());
    state.open_bot_drawer_page(BotDrawerPage::Routines);
    let orig_rtn = state
        .store
        .bots()
        .routines_for_bot(&hid, &bid)
        .first()
        .cloned()
        .expect("sample routine");
    let orig_count = state.store.bots().routines_for_bot(&hid, &bid).len();
    state.edit_bot_routine(&orig_rtn);
    assert_eq!(
        state.bots.routine_draft.editing_id,
        Some(orig_rtn.id.clone())
    );
    state
        .bots
        .routine_draft
        .name_edit
        .replace_text("更新后的巡检例程");
    state.submit_bot_routine();
    let updated_routines = state.store.bots().routines_for_bot(&hid, &bid);
    assert_eq!(updated_routines.len(), orig_count);
    assert_eq!(
        updated_routines
            .iter()
            .find(|r| r.id == orig_rtn.id)
            .map(|r| r.name.as_str()),
        Some("更新后的巡检例程")
    );
}

#[test]
fn bots_pillar3_group_channels_mentions_drawer_and_creation_work() {
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, _) = state.bots.selected_bot.clone().expect("selected bot");
    let mut rt = Runtime::new(state, view, (1440.0, 900.0), Env::default());
    rt.frame(0.0);

    // 1. Sidebar displays sample group channel; clicking opens Multi-Bot Group Chat pane.
    let ch_row_key = format!("bot-channel-row-{}-chn_sample_release", hid.0);
    assert!(rt.find(&ch_row_key).is_some());
    rt.click(&ch_row_key);
    assert!(rt.find("bot-channel-pane").is_some());
    assert!(rt.find("bot-channel-msg-cmsg_sample_2").is_some());

    // 2. Quick `@mention` pill inserts `@BotName ` and sending appends a User message.
    rt.click("bot-channel-mention-pill-bot_code_watch");
    assert!(
        rt.state
            .bots
            .channel_composer_edit
            .text
            .contains("@代码值班助手")
    );
    rt.update(|s, _| {
        s.bots
            .channel_composer_edit
            .replace_text("@代码值班助手 帮我确认最终发版检查");
    });
    rt.frame(0.0);
    rt.click("bot-channel-send-btn");
    assert_eq!(
        rt.state
            .store
            .bots()
            .channel_messages(
                &hid,
                &pigcode_protocol::BotChannelId("chn_sample_release".into())
            )
            .len(),
        4
    );

    // 3. Opening right Channel Settings Drawer lets owner toggle default coordinator & delete.
    rt.click("bot-channel-drawer-btn");
    assert!(rt.find("bot-channel-drawer").is_some());
    rt.click("bot-channel-def-none");
    assert_eq!(
        rt.state
            .selected_bot_channel_summary()
            .and_then(|c| c.default_bot_id.as_ref()),
        None
    );

    // 4. The shared sidebar menu creates and selects a second channel.
    rt.click("bots-create-btn");
    rt.click("bots-channel-create-btn");
    assert!(rt.find("bot-channel-create-modal").is_some());
    rt.update(|s, _| {
        s.bots
            .channel_create_draft
            .name_edit
            .replace_text("架构评审群");
    });
    rt.frame(0.0);
    rt.click("bot-channel-create-submit");
    assert_eq!(rt.state.store.bots().all_channels().len(), 2);
    assert_eq!(
        rt.state
            .selected_bot_channel_summary()
            .map(|c| c.name.as_str()),
        Some("架构评审群")
    );

    // 5. Round-7 P2-2: Deleting a group channel invalidates cached items/badges for member
    //    Bots, prunes stale item draft edits, and triggers fresh `BotList` + `BotItemList`.
    let mut online = DesktopState::default();
    let (bridge, mut cmd_rx) = crate::host_bridge::HostBridge::mock_channel();
    online.host_bridge = Some(bridge);
    let h_id = pigcode_protocol::HostId("host_ch_del".into());
    let b_id = pigcode_protocol::BotId("bot_ch_member".into());
    let ch_id = pigcode_protocol::BotChannelId("chn_to_delete".into());
    let item_id = pigcode_protocol::BotItemId("item_ch_private".into());
    online.store.bots_mut().set_host_bots(
        &h_id,
        pigcode_protocol::BotListResult {
            bots: vec![pigcode_protocol::BotSummary {
                id: b_id.clone(),
                host_id: h_id.clone(),
                slug: "member-bot".into(),
                name: "群聊成员 Bot".into(),
                title: "Member".into(),
                description: String::new(),
                avatar: pigcode_protocol::BotAvatarConfig::default(),
                default_agent_id: "claude".into(),
                default_instance_id: None,
                default_model_id: None,
                home_thread_id: Some(pigcode_protocol::ThreadId("th_home".into())),
                permission_level: pigcode_protocol::BotPermissionLevel::Workspace,
                paused: false,
                needs_you_count: 1,
                active_task_count: 0,
                main_unread: false,
                side_unread_dot: false,
                last_preview: None,
                updated_at: "2026-12-07T00:00:00.000Z".into(),
            }],
            estop: pigcode_protocol::BotEstopStatus::default(),
        },
    );
    let home_item_id = pigcode_protocol::BotItemId("item_home_surviving".into());
    let surviving_home_item = pigcode_protocol::BotItemSummary {
        id: home_item_id.clone(),
        bot_id: b_id.clone(),
        host_id: h_id.clone(),
        number: 2,
        title: "私聊保留待办".into(),
        description: String::new(),
        status: pigcode_protocol::BotItemStatus::NeedsYou,
        source: "bot".into(),
        thread_id: Some(pigcode_protocol::ThreadId("th_home".into())),
        question: None,
        wait_reason: None,
        close_note: None,
        snoozed_until: None,
        version: 1,
        created_at: "2026-12-07T00:00:00.000Z".into(),
        updated_at: "2026-12-07T00:00:00.000Z".into(),
    };
    online.store.bots_mut().set_host_items(
        &h_id,
        None,
        vec![
            pigcode_protocol::BotItemSummary {
                id: item_id.clone(),
                bot_id: b_id.clone(),
                host_id: h_id.clone(),
                number: 1,
                title: "群聊内部待审批".into(),
                description: String::new(),
                status: pigcode_protocol::BotItemStatus::NeedsYou,
                source: "bot".into(),
                thread_id: Some(pigcode_protocol::ThreadId("th_bot_channel".into())),
                question: None,
                wait_reason: None,
                close_note: None,
                snoozed_until: None,
                version: 1,
                created_at: "2026-12-07T00:00:00.000Z".into(),
                updated_at: "2026-12-07T00:00:00.000Z".into(),
            },
            surviving_home_item.clone(),
        ],
    );
    online.store.bots_mut().set_host_channels(
        &h_id,
        vec![pigcode_protocol::BotChannelSummary {
            id: ch_id.clone(),
            host_id: h_id.clone(),
            name: "待删群聊".into(),
            topic: String::new(),
            member_bot_ids: vec![b_id.clone()],
            default_bot_id: Some(b_id.clone()),
            needs_attention: Some(false),
            message_count: 1,
            last_message_at: None,
            last_message_preview: None,
            created_at: "2026-12-07T00:00:00.000Z".into(),
            updated_at: "2026-12-07T00:00:00.000Z".into(),
        }],
    );
    online.bots.selected_channel = Some((h_id.clone(), ch_id.clone()));
    online.bots.item_reply_edits.insert(
        (h_id.clone(), item_id.clone()),
        rune::TextEdit::new("群聊待删草稿"),
    );
    online.bots.item_reply_edits.insert(
        (h_id.clone(), home_item_id.clone()),
        rune::TextEdit::new("私聊保留草稿"),
    );
    assert_eq!(online.store.bots().bot_needs_you_count(&h_id, &b_id), 2);

    // Apply `BotChannelDeleted`: stale item cache invalidates immediately while unsent reply
    // draft for surviving `bot-home` item MUST NOT be wiped before `BotItemsLoaded` returns!
    online.apply_bridge_event(crate::host_bridge::BridgeEvent::BotChannelDeleted {
        host_id: h_id.clone(),
        channel_id: ch_id.clone(),
        result: Ok(true),
    });
    assert!(online.bots.selected_channel.is_none());
    assert!(online.store.bots().channel(&h_id, &ch_id).is_none());
    assert!(!online.store.bots().has_item(&h_id, &item_id));
    assert_eq!(
        online
            .bots
            .item_reply_edits
            .get(&(h_id.clone(), home_item_id.clone()))
            .map(|e| e.text.as_str()),
        Some("私聊保留草稿"),
        "Round-8 P2-1: refreshing items after channel delete must not wipe surviving reply drafts"
    );

    // Capture the issued host-wide `BotItemList` request_gen so we can test both a stale
    // earlier response AND the authoritative response!
    let mut saw_bot_list = false;
    let mut saw_item_list_gen: Option<u64> = None;
    let mut saw_channel_list_gen: Option<u64> = None;
    while let Ok(cmd) = cmd_rx.try_recv() {
        match cmd {
            crate::host_bridge::BridgeCommand::BotList { host_id } if host_id == h_id => {
                saw_bot_list = true;
            }
            crate::host_bridge::BridgeCommand::BotItemList {
                host_id,
                params,
                request_gen,
            } if host_id == h_id && params.bot_id.is_none() => {
                saw_item_list_gen = Some(request_gen);
            }
            crate::host_bridge::BridgeCommand::BotChannelList {
                host_id,
                request_gen,
            } if host_id == h_id => {
                saw_channel_list_gen = Some(request_gen);
            }
            _ => {}
        }
    }
    assert!(
        saw_bot_list && saw_item_list_gen.is_some() && saw_channel_list_gen.is_some(),
        "deleting a group channel must refresh BotList, host-wide BotItemList, and BotChannelList"
    );
    let latest_item_gen = saw_item_list_gen.unwrap();

    // Partial per-Bot `BotItemsLoaded` for another Bot while host snapshot is still pending
    // must also keep surviving draft intact!
    online.apply_bridge_event(crate::host_bridge::BridgeEvent::BotItemsLoaded {
        host_id: h_id.clone(),
        bot_id: Some(pigcode_protocol::BotId("bot_other".into())),
        request_gen: latest_item_gen,
        items: Vec::new(),
    });
    assert_eq!(
        online
            .bots
            .item_reply_edits
            .get(&(h_id.clone(), home_item_id.clone()))
            .map(|e| e.text.as_str()),
        Some("私聊保留草稿"),
        "Round-8 P2-1: partial per-bot BotItemsLoaded must not prune other un-hydrated drafts"
    );

    // Stale earlier `BotItemsLoaded` (request_gen = 0 < latest_item_gen) carrying the deleted
    // channel item MUST be ignored completely!
    online.apply_bridge_event(crate::host_bridge::BridgeEvent::BotItemsLoaded {
        host_id: h_id.clone(),
        bot_id: None,
        request_gen: 0,
        items: vec![pigcode_protocol::BotItemSummary {
            id: item_id.clone(),
            bot_id: b_id.clone(),
            host_id: h_id.clone(),
            number: 1,
            title: "过期旧列表里的已删项".into(),
            description: String::new(),
            status: pigcode_protocol::BotItemStatus::NeedsYou,
            source: "bot".into(),
            thread_id: Some(pigcode_protocol::ThreadId("th_bot_channel".into())),
            question: None,
            wait_reason: None,
            close_note: None,
            snoozed_until: None,
            version: 1,
            created_at: "2026-12-07T00:00:00.000Z".into(),
            updated_at: "2026-12-07T00:00:00.000Z".into(),
        }],
    });
    assert!(
        !online.store.bots().has_item(&h_id, &item_id),
        "Round-9 P2-3: stale BotItemsLoaded must never resurrect deleted channel item"
    );
    assert_eq!(
        online
            .bots
            .item_reply_edits
            .get(&(h_id.clone(), home_item_id.clone()))
            .map(|e| e.text.as_str()),
        Some("私聊保留草稿"),
        "Round-9 P2-3: stale BotItemsLoaded must never wipe surviving drafts"
    );

    // Authoritative host-wide `BotItemsLoaded` returns surviving `bot-home` item:
    // deleted channel draft IS pruned, surviving `bot-home` draft IS preserved!
    online.apply_bridge_event(crate::host_bridge::BridgeEvent::BotItemsLoaded {
        host_id: h_id.clone(),
        bot_id: None,
        request_gen: latest_item_gen,
        items: vec![surviving_home_item],
    });
    assert!(
        !online
            .bots
            .item_reply_edits
            .contains_key(&(h_id.clone(), item_id.clone())),
        "deleted channel item draft must be pruned after authoritative BotItemsLoaded"
    );
    assert_eq!(
        online
            .bots
            .item_reply_edits
            .get(&(h_id.clone(), home_item_id.clone()))
            .map(|e| e.text.as_str()),
        Some("私聊保留草稿"),
        "surviving bot-home item draft must remain intact after authoritative BotItemsLoaded"
    );

    // Apply refreshed `BotChanged` (1 surviving `bot-home` needs_you): badge stays accurate!
    online.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
        host_id: h_id.clone(),
        event: pigcode_protocol::HostEvent::BotChanged {
            bot: pigcode_protocol::BotSummary {
                id: b_id.clone(),
                host_id: h_id.clone(),
                slug: "member-bot".into(),
                name: "群聊成员 Bot".into(),
                title: "Member".into(),
                description: String::new(),
                avatar: pigcode_protocol::BotAvatarConfig::default(),
                default_agent_id: "claude".into(),
                default_instance_id: None,
                default_model_id: None,
                home_thread_id: Some(pigcode_protocol::ThreadId("th_home".into())),
                permission_level: pigcode_protocol::BotPermissionLevel::Workspace,
                paused: false,
                needs_you_count: 1,
                active_task_count: 0,
                main_unread: false,
                side_unread_dot: false,
                last_preview: None,
                updated_at: "2026-12-07T00:00:00.000Z".into(),
            },
            removed: false,
        },
    });
    assert_eq!(online.store.bots().bot_needs_you_count(&h_id, &b_id), 1);
    assert_eq!(online.store.bots().total_needs_you_count(), 1);
}

#[test]
fn bots_desktop_host_hydrated_merges_without_clobbering_live_channel_events() {
    let mut state = DesktopState::default();
    let h_id = pigcode_protocol::HostId("host_r8_hydrate".into());

    let make_ch = |id: &str, name: &str, updated_at: &str| pigcode_protocol::BotChannelSummary {
        id: pigcode_protocol::BotChannelId(id.to_owned()),
        host_id: h_id.clone(),
        name: name.to_owned(),
        topic: String::new(),
        member_bot_ids: vec![pigcode_protocol::BotId("bot_a".into())],
        default_bot_id: Some(pigcode_protocol::BotId("bot_a".into())),
        needs_attention: Some(false),
        message_count: 1,
        last_message_at: None,
        last_message_preview: None,
        created_at: "2026-12-07T00:00:00.000Z".into(),
        updated_at: updated_at.to_owned(),
    };

    // Live create, update, and delete arrive BEFORE `HostHydrated` lands.
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
        host_id: h_id.clone(),
        event: pigcode_protocol::HostEvent::BotChannelChanged {
            channel: make_ch("ch_live", "实时新建", "2026-12-07T00:05:00.000Z"),
            removed: false,
        },
    });
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
        host_id: h_id.clone(),
        event: pigcode_protocol::HostEvent::BotChannelChanged {
            channel: make_ch("ch_renamed", "最新标题", "2026-12-07T00:05:00.000Z"),
            removed: false,
        },
    });
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
        host_id: h_id.clone(),
        event: pigcode_protocol::HostEvent::BotChannelChanged {
            channel: make_ch("ch_removed", "已删群聊", "2026-12-07T00:05:00.000Z"),
            removed: true,
        },
    });

    let payload = crate::host_bridge::HostHydrationPayload {
        slot: pigcode_client::HostSlot::from_summary(pigcode_protocol::HostSummary {
            id: h_id.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        }),
        projects: Vec::new(),
        threads: Vec::new(),
        worktrees: std::collections::HashMap::new(),
        project_git_info: std::collections::HashMap::new(),
        agents: Vec::new(),
        default_instance_id: None,
        agent_defaults: pigcode_protocol::AgentDefaultsConfig::default(),
        default_model_id: None,
        fallback_notice: None,
        relay_view: None,
        pairing_view: None,
        devices: Vec::new(),
        host_status: crate::host_bridge::HostM3Status::default(),
        bots: Some(pigcode_protocol::BotListResult {
            bots: Vec::new(),
            estop: pigcode_protocol::BotEstopStatus::default(),
        }),
        bot_items: Some(Vec::new()),
        bot_channels: Some(vec![
            make_ch("ch_renamed", "旧标题", "2026-12-07T00:01:00.000Z"),
            make_ch("ch_removed", "已删群聊", "2026-12-07T00:01:00.000Z"),
            make_ch("ch_baseline", "基线频道", "2026-12-07T00:01:00.000Z"),
        ]),
        bot_pairings: Some(Vec::new()),
    };
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::HostHydrated(Box::new(
        payload,
    )));

    assert!(
        state
            .store
            .bots()
            .channel(&h_id, &pigcode_protocol::BotChannelId("ch_live".into()))
            .is_some(),
        "HostHydrated must preserve live-created channel"
    );
    assert_eq!(
        state
            .store
            .bots()
            .channel(&h_id, &pigcode_protocol::BotChannelId("ch_renamed".into()))
            .map(|c| c.name.as_str()),
        Some("最新标题"),
        "HostHydrated must preserve newer live-updated channel"
    );
    assert!(
        state
            .store
            .bots()
            .channel(&h_id, &pigcode_protocol::BotChannelId("ch_removed".into()))
            .is_none(),
        "HostHydrated must not resurrect live-deleted channel"
    );
    assert!(
        state
            .store
            .bots()
            .channel(&h_id, &pigcode_protocol::BotChannelId("ch_baseline".into()))
            .is_some(),
        "HostHydrated must still load baseline channels"
    );

    // Round-9 P2-2: even AFTER `HostHydrated`, a late `BotChannelsLoaded` carrying a
    // previously deleted channel (or stale request_gen) MUST NEVER resurrect it!
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::BotChannelsLoaded {
        host_id: h_id.clone(),
        request_gen: 0,
        result: Ok(vec![
            make_ch("ch_removed", "已删群聊", "2026-12-07T00:01:00.000Z"),
            make_ch("ch_renamed", "更旧标题", "2026-12-07T00:00:30.000Z"),
        ]),
    });
    assert!(
        state
            .store
            .bots()
            .channel(&h_id, &pigcode_protocol::BotChannelId("ch_removed".into()))
            .is_none(),
        "Round-9 P2-2: late BotChannelsLoaded must never resurrect deleted channel"
    );
    assert_eq!(
        state
            .store
            .bots()
            .channel(&h_id, &pigcode_protocol::BotChannelId("ch_renamed".into()))
            .map(|c| c.name.as_str()),
        Some("最新标题"),
        "Round-9 P2-2: late BotChannelsLoaded must never regress newer channel title"
    );
}

#[test]
fn bots_queue_preserves_host_images_and_real_run_steer_fallback_work() {
    use pigcode_protocol::{
        BotAvatarConfig, BotEstopStatus, BotId, BotListResult, BotPermissionLevel, BotSummary,
        HostEvent, HostId, RunId, SkillRef, ThreadEvent, ThreadEventPayload, ThreadId,
    };

    let mut state = DesktopState::default();
    let (bridge, mut cmd_rx) = crate::host_bridge::HostBridge::mock_channel();
    state.host_bridge = Some(bridge);

    let host_a = HostId("host_alpha".into());
    let host_b = HostId("host_beta".into());
    let bot_a = BotId("bot_alpha".into());
    let bot_b = BotId("bot_beta".into());
    let tid_a = ThreadId("th_bot_alpha_home".into());
    let tid_b = ThreadId("th_bot_beta_home".into());

    let make_bot = |hid: &HostId, bid: &BotId, tid: &ThreadId, name: &str| BotSummary {
        id: bid.clone(),
        host_id: hid.clone(),
        slug: name.to_owned(),
        name: name.to_owned(),
        title: "QA Bot".into(),
        description: String::new(),
        avatar: BotAvatarConfig::default(),
        default_agent_id: "claude".into(),
        default_instance_id: None,
        default_model_id: None,
        home_thread_id: Some(tid.clone()),
        permission_level: BotPermissionLevel::Workspace,
        paused: false,
        needs_you_count: 0,
        active_task_count: 0,
        main_unread: false,
        side_unread_dot: false,
        last_preview: None,
        updated_at: "2026-12-06T12:00:00Z".into(),
    };

    state.store.bots_mut().set_host_bots(
        &host_a,
        BotListResult {
            bots: vec![make_bot(&host_a, &bot_a, &tid_a, "alpha")],
            estop: BotEstopStatus::default(),
        },
    );
    state.store.bots_mut().set_host_bots(
        &host_b,
        BotListResult {
            bots: vec![make_bot(&host_b, &bot_b, &tid_b, "beta")],
            estop: BotEstopStatus::default(),
        },
    );
    state.select_bot(host_a.clone(), bot_a.clone());

    // Mark Thread A as actively running.
    state.store.timeline_mut(&tid_a).apply_event(ThreadEvent {
        seq: 1,
        thread_id: tid_a.clone(),
        run_id: Some(RunId("run_alpha_1".into())),
        created_at: "2026-12-06T12:00:00Z".into(),
        payload: ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: None,
            model_id: None,
        },
    });
    while cmd_rx.try_recv().is_ok() {}

    // 1. Queue a message WITH an image attachment while Bot A on Host A is running.
    state.bots.busy_message_mode = crate::state::RunningSendMode::Queue;
    state
        .bots
        .chat_composer_edit
        .replace_text("稍后分析这张截图");
    state
        .bots
        .composer_images
        .push(crate::composer::ComposerImageDraft {
            local_id: 901,
            file_name: "alert.png".into(),
            mime_type: "image/png".into(),
            bytes: std::sync::Arc::from(vec![137u8, 80, 78, 71]),
            size_bytes: 4,
            width: Some(64),
            height: Some(64),
        });
    state.send_bot_chat_message();
    assert_eq!(
        state
            .bots
            .queued_messages
            .get(&(host_a.clone(), tid_a.clone()))
            .map(Vec::len),
        Some(1)
    );
    assert!(
        cmd_rx.try_recv().is_err(),
        "queued message must wait until run completes"
    );

    // 2. Switch user selection to Bot B on Host B BEFORE Host A's run finishes!
    state.select_bot(host_b.clone(), bot_b.clone());
    while cmd_rx.try_recv().is_ok() {}

    // 3. Host A's run completes -> queued message MUST route to Host A + Thread A + preserve image!
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
        host_id: host_a.clone(),
        event: HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 2,
                thread_id: tid_a.clone(),
                run_id: Some(RunId("run_alpha_1".into())),
                created_at: "2026-12-06T12:00:10Z".into(),
                payload: ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            },
        },
    });
    let mut drained_run_start = None;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let crate::host_bridge::BridgeCommand::RunStart {
            host_id,
            thread_id,
            text,
            images,
            ..
        } = cmd
        {
            drained_run_start = Some((host_id, thread_id, text, images.len()));
        }
    }
    assert_eq!(
        drained_run_start,
        Some((host_a.clone(), tid_a.clone(), "稍后分析这张截图".into(), 1)),
        "queued Bot message must preserve original host_id (NOT selected Host B) and images"
    );

    // 4. Steer mode on running Bot A emits real `BridgeCommand::RunSteer` with images + skill_refs,
    //    and falls back to `RunInterrupt` -> `RunStart` preserving attachments when `steered: false`.
    state.select_bot(host_a.clone(), bot_a.clone());
    state.store.timeline_mut(&tid_a).apply_event(ThreadEvent {
        seq: 3,
        thread_id: tid_a.clone(),
        run_id: Some(RunId("run_alpha_2".into())),
        created_at: "2026-12-06T12:01:00Z".into(),
        payload: ThreadEventPayload::RunStarted {
            agent_id: Some("claude".into()),
            instance_id: None,
            model_id: None,
        },
    });
    while cmd_rx.try_recv().is_ok() {}

    state.bots.busy_message_mode = crate::state::RunningSendMode::Steer;
    state
        .bots
        .chat_composer_edit
        .replace_text("改用方案 B 并附截图");
    state
        .bots
        .composer_images
        .push(crate::composer::ComposerImageDraft {
            local_id: 902,
            file_name: "steer.png".into(),
            mime_type: "image/png".into(),
            bytes: std::sync::Arc::from(vec![137u8, 80, 78, 71]),
            size_bytes: 4,
            width: Some(32),
            height: Some(32),
        });
    state.bots.composer_skills.push(SkillRef {
        id: "bot-skill:release-preflight".into(),
        name: "发布前全量检查".into(),
    });
    state.send_bot_chat_message();

    let mut steer_cmd = None;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let crate::host_bridge::BridgeCommand::RunSteer {
            local_steer_id,
            host_id,
            thread_id,
            text,
            images,
            skill_refs,
            ..
        } = cmd
        {
            steer_cmd = Some((
                local_steer_id,
                host_id,
                thread_id,
                text,
                images.len(),
                skill_refs.len(),
            ));
        }
    }
    let (steer_id, shid, stid, stext, simgs, sskills) =
        steer_cmd.expect("Steer mode on Bot thread must emit BridgeCommand::RunSteer");
    assert_eq!(shid, host_a);
    assert_eq!(stid, tid_a);
    assert_eq!(stext, "改用方案 B 并附截图");
    assert_eq!(simgs, 1);
    assert_eq!(sskills, 1);

    // Switch away to Bot B on Host B before steer outcome arrives!
    state.select_bot(host_b, bot_b);
    while cmd_rx.try_recv().is_ok() {}

    state.apply_bridge_event(crate::host_bridge::BridgeEvent::RunSteerOutcome {
        local_steer_id: steer_id,
        thread_id: tid_a.clone(),
        steered: false,
        error: None,
    });
    let mut saw_interrupt_on_host_a = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let crate::host_bridge::BridgeCommand::RunInterrupt {
            host_id, thread_id, ..
        } = cmd
            && host_id == host_a
            && thread_id == tid_a
        {
            saw_interrupt_on_host_a = true;
        }
    }
    assert!(
        saw_interrupt_on_host_a,
        "steer fallback must interrupt original Host A thread"
    );

    // Once RunInterrupted arrives for Host A, fallback RunStart must fire on Host A with image & skill!
    state.apply_bridge_event(crate::host_bridge::BridgeEvent::HostEvent {
        host_id: host_a.clone(),
        event: HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 4,
                thread_id: tid_a.clone(),
                run_id: Some(RunId("run_alpha_2".into())),
                created_at: "2026-12-06T12:01:05Z".into(),
                payload: ThreadEventPayload::RunInterrupted { reason: None },
            },
        },
    });
    let mut fallback_start = None;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let crate::host_bridge::BridgeCommand::RunStart {
            host_id,
            thread_id,
            text,
            images,
            skill_refs,
            ..
        } = cmd
        {
            fallback_start = Some((host_id, thread_id, text, images.len(), skill_refs.len()));
        }
    }
    assert_eq!(
        fallback_start,
        Some((host_a, tid_a, "改用方案 B 并附截图".into(), 1, 1)),
        "steer fallback after RunInterrupted must preserve host_id, images, and skill_refs"
    );
}

#[test]
fn desktop_step5_policy_confirm_connector_validation_shell_args_and_routine_interval_regressions() {
    // 1. P2 shell args quoting roundtrip
    let parsed = crate::state::split_shell_args(r#"-y "/path/with spaces/bin" 'single arg'"#);
    assert_eq!(parsed, vec!["-y", "/path/with spaces/bin", "single arg"]);
    assert_eq!(
        crate::state::split_shell_args(&crate::state::format_shell_args(&parsed)),
        parsed
    );

    // 2. P2 interval spec backfill parser
    assert_eq!(crate::state::parse_interval_minutes_spec("15m"), Some(15));
    assert_eq!(crate::state::parse_interval_minutes_spec("2h"), Some(120));
    assert_eq!(crate::state::parse_interval_minutes_spec("900"), Some(15));

    // 3. P1 #25 connector draft clears hidden fields on kind/transport switch
    let mut draft = crate::state::BotConnectorDraft::default();
    draft
        .outbound_url_edit
        .replace_text("https://hooks.example/old");
    draft.set_kind(pigcode_protocol::BotConnectorKind::Telegram);
    assert!(draft.outbound_url_edit.text.is_empty());
    assert_eq!(
        draft.transport,
        pigcode_protocol::BotConnectorTransport::Outbound
    );
    draft.app_token_edit.replace_text("xapp-stale");
    draft.set_transport(pigcode_protocol::BotConnectorTransport::Webhook);
    assert!(draft.app_token_edit.text.is_empty());

    // 4. P1 #23 widening external_action_policy / unattended_policy to Auto requires confirmation
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    state.request_bot_external_action_policy(pigcode_protocol::BotExternalActionPolicy::Auto);
    assert!(matches!(
        state.bots.permission_confirm.as_ref().map(|c| c.kind),
        Some(crate::state::BotPolicyConfirmKind::ExternalActionAuto)
    ));
    state.confirm_bot_permission_widening();
    assert!(state.bots.permission_confirm.is_none());
    assert_eq!(
        state
            .store
            .bots()
            .bot_detail(&hid, &bid)
            .map(|d| d.external_action_policy),
        Some(pigcode_protocol::BotExternalActionPolicy::Auto)
    );

    state.request_bot_unattended_policy(pigcode_protocol::BotUnattendedPolicy::Auto);
    assert!(matches!(
        state.bots.permission_confirm.as_ref().map(|c| c.kind),
        Some(crate::state::BotPolicyConfirmKind::UnattendedAuto)
    ));
    state.cancel_bot_permission_widening();
    assert!(state.bots.permission_confirm.is_none());
    assert_ne!(
        state
            .store
            .bots()
            .bot_detail(&hid, &bid)
            .map(|d| d.unattended_policy),
        Some(pigcode_protocol::BotUnattendedPolicy::Auto)
    );
}

#[test]
fn desktop_post_review_identity_gen_connector_draft_isolation_and_reset_regressions() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::{
        BotConnectorConnectionState, BotConnectorId, BotConnectorKind, BotConnectorSummary,
        BotConnectorTransport, BotRoutineId,
    };

    // 1. `set_kind` clears all `existing_has_*` flags so editing a different kind cannot spoof credentials.
    let mut draft = crate::state::BotConnectorDraft {
        existing_has_outbound_url: true,
        existing_has_signing_secret: true,
        existing_has_bot_token: true,
        existing_has_app_secret: true,
        existing_has_app_token: true,
        ..Default::default()
    };
    draft.set_kind(BotConnectorKind::Slack);
    assert!(!draft.existing_has_outbound_url);
    assert!(!draft.existing_has_signing_secret);
    assert!(!draft.existing_has_bot_token);
    assert!(!draft.existing_has_app_secret);
    assert!(!draft.existing_has_app_token);

    // 2. Non-identity `BotUpdated` (`identity_save_gen: None`) while identity save is in-flight
    //    must keep `identity_saving == true`, `identity_dirty == true`, and preserve user typing.
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let detail = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("bot detail");
    state.bots.name_edit.replace_text("正在输入的新名称");
    state.bots.identity_dirty = true;
    state.bots.identity_saving = true;
    state.bots.identity_save_gen = 7;
    state.bots.identity_saving_gen = Some(7);

    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 0,
        result: Ok(Box::new(detail.clone())),
    });
    assert_eq!(state.bots.name_edit.text, "正在输入的新名称");
    assert!(state.bots.identity_dirty);
    assert!(state.bots.identity_saving);

    // 3. Background connector toggle (`draft_submit_gen: None`) must NEVER reset an open draft or
    //    overwrite `connector_draft.error`.
    state
        .bots
        .connector_draft
        .name_edit
        .replace_text("未保存草稿");
    state.bots.connector_draft.submitting = true;
    let fake_conn = BotConnectorSummary {
        id: BotConnectorId("conn_bg_toggle".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        kind: BotConnectorKind::Telegram,
        transport: BotConnectorTransport::Outbound,
        name: "线上 TG".into(),
        enabled: false,
        route_token: None,
        inbound_url: None,
        outbound_url_preview: None,
        app_id: None,
        chat_target: None,
        allowed_senders: Vec::new(),
        group_mention_only: true,
        has_signing_secret: false,
        has_bot_token: true,
        has_app_secret: false,
        has_app_token: false,
        mcp_command: None,
        mcp_args: Vec::new(),
        auto_reply: true,
        connection_state: BotConnectorConnectionState::Idle,
        connection_error: None,
        pending_pairing_count: 0,
        last_event_at: None,
        last_error: None,
        created_at: "2026-12-07T00:00:00Z".into(),
        updated_at: "2026-12-07T00:00:00Z".into(),
    };
    state.apply_bridge_event(BridgeEvent::BotConnectorUpserted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen: None,
        result: Ok(fake_conn),
    });
    assert_eq!(state.bots.connector_draft.name_edit.text, "未保存草稿");
    assert!(state.bots.connector_draft.submitting);
    state.apply_bridge_event(BridgeEvent::BotConnectorUpserted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen: None,
        result: Err("toggle failed".into()),
    });
    assert!(state.bots.connector_draft.error.is_none());

    // 4. Deleting an editing connector/routine resets its active draft, and switching Bots clears
    //    the active confirmation.
    let editing_cid = BotConnectorId("conn_del_me".into());
    state.bots.connector_draft.editing_id = Some(editing_cid.clone());
    state.delete_bot_connector(editing_cid);
    assert!(state.bots.connector_draft.editing_id.is_none());

    let editing_rid = BotRoutineId("rtn_del_me".into());
    state.bots.routine_draft.editing_id = Some(editing_rid.clone());
    state.delete_bot_routine(editing_rid);
    assert!(state.bots.routine_draft.editing_id.is_none());

    state.handle_selected_bot_removed();
}

#[test]
fn round2_desktop_bots_identity_draft_gen_skill_scope_and_drawer_cleanup() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::methods::SkillListResult;
    use pigcode_protocol::{
        BotChannelId, BotConnectorConnectionState, BotConnectorId, BotConnectorKind,
        BotConnectorSummary, BotConnectorTransport, BotRoutineId, BotRoutineMissedPolicy,
        BotRoutineSessionMode, BotRoutineSummary, BotRoutineTriggerKind, ProjectId, SkillScope,
        SkillSource, SkillSummary,
    };

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let mut detail_v2 = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("bot detail");
    let mut detail_v1 = detail_v2.clone();
    detail_v1.summary.name = "旧版名称-gen1".into();
    detail_v2.summary.name = "新版名称-gen2".into();

    // D1: Newer identity response (gen 2) lands first; late out-of-order response (gen 1)
    // MUST NOT roll back the store or clear newer user typing (`identity_dirty`).
    state.bots.identity_save_gen = 3;
    state.bots.identity_saving = true;
    state.bots.identity_saving_gen = Some(2);
    state.bots.identity_dirty = true;
    state.bots.name_edit.replace_text("用户继续输入-gen3");

    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: Some(2),
        update_gen: 2,
        result: Ok(Box::new(detail_v2)),
    });
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.name.as_str()),
        Some("新版名称-gen2")
    );
    assert!(state.bots.identity_dirty);
    assert!(!state.bots.identity_saving);
    assert_eq!(state.bots.name_edit.text, "用户继续输入-gen3");

    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: Some(1),
        update_gen: 1,
        result: Ok(Box::new(detail_v1)),
    });
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.name.as_str()),
        Some("新版名称-gen2"),
        "stale gen 1 response must not overwrite newer gen 2 store state"
    );
    assert!(state.bots.identity_dirty);

    // D2: Silent learning refresh error suppresses user toast; non-silent error displays toast.
    state.toast_message = None;
    state.apply_bridge_event(BridgeEvent::BotLearningsLoaded {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        silent: true,
        result: Err("host unreachable".into()),
    });
    assert!(
        state.toast_message.is_none(),
        "silent background learning fetch must not spam toast on error"
    );
    state.apply_bridge_event(BridgeEvent::BotLearningsLoaded {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        silent: false,
        result: Err("explicit failure".into()),
    });
    assert!(
        state
            .toast_message
            .as_deref()
            .is_some_and(|msg| msg.contains("explicit failure")),
        "explicit learning fetch error should surface toast"
    );

    // D3: Global host skill fetch (`project_id: None`) populates `bots.skills_by_host` without
    // clobbering Settings' project-scoped skills list.
    let project_skill = SkillSummary {
        id: "proj:alpha".into(),
        name: "Project Skill".into(),
        slug: "project-skill".into(),
        description: "Scoped to project".into(),
        scope: SkillScope::Project {
            project_id: ProjectId("proj_alpha".into()),
        },
        source: SkillSource::ProjectAgents { path: None },
        pack: None,
        enabled: true,
        shadowed_by: None,
        diagnostic: None,
        file_count: 1,
        editable: true,
    };
    let global_skill = SkillSummary {
        id: "global:ops".into(),
        name: "Global Ops".into(),
        slug: "global-ops".into(),
        description: "Host global".into(),
        scope: SkillScope::Global {},
        source: SkillSource::ManagedGlobal {},
        pack: None,
        enabled: true,
        shadowed_by: None,
        diagnostic: None,
        file_count: 1,
        editable: true,
    };
    state.settings.active_host_id = hid.0.clone();
    state.settings.skills_project_id = Some("proj_alpha".into());
    state.settings.skills = vec![project_skill];

    state.apply_bridge_event(BridgeEvent::SkillListLoaded {
        host_id: hid.clone(),
        project_id: None,
        for_composer: false,
        result: Ok(SkillListResult {
            skills: vec![global_skill.clone()],
        }),
    });
    assert_eq!(
        state.bots.skills_by_host.get(&hid).map(|v| v.len()),
        Some(1)
    );
    assert_eq!(
        state.settings.skills.len(),
        1,
        "global Bot skill fetch must not overwrite project-scoped Settings skills"
    );
    assert_eq!(state.settings.skills[0].id, "proj:alpha");
    // Matching project_id DOES update Settings skills.
    state.apply_bridge_event(BridgeEvent::SkillListLoaded {
        host_id: hid.clone(),
        project_id: Some(ProjectId("proj_alpha".into())),
        for_composer: false,
        result: Ok(SkillListResult {
            skills: vec![global_skill],
        }),
    });
    assert_eq!(state.settings.skills[0].id, "global:ops");

    // D4: Stale `draft_submit_gen` for both connectors and routines must be ignored after
    // cancelling and opening a fresh draft.
    state.bots.open_new_connector_draft();
    let old_conn_gen = state.bots.connector_draft_gen;
    state.bots.reset_connector_draft();
    state.bots.open_new_connector_draft();
    state
        .bots
        .connector_draft
        .name_edit
        .replace_text("新连接器草稿");
    let fake_conn = BotConnectorSummary {
        id: BotConnectorId("conn_stale_gen".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        kind: BotConnectorKind::Telegram,
        transport: BotConnectorTransport::Outbound,
        name: "旧请求结果".into(),
        enabled: true,
        route_token: None,
        inbound_url: None,
        outbound_url_preview: None,
        app_id: None,
        chat_target: None,
        allowed_senders: Vec::new(),
        group_mention_only: true,
        has_signing_secret: false,
        has_bot_token: true,
        has_app_secret: false,
        has_app_token: false,
        mcp_command: None,
        mcp_args: Vec::new(),
        auto_reply: true,
        connection_state: BotConnectorConnectionState::Idle,
        connection_error: None,
        pending_pairing_count: 0,
        last_event_at: None,
        last_error: None,
        created_at: "2026-12-07T00:00:00Z".into(),
        updated_at: "2026-12-07T00:00:00Z".into(),
    };
    state.apply_bridge_event(BridgeEvent::BotConnectorUpserted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen: Some(old_conn_gen),
        result: Ok(fake_conn),
    });
    assert!(state.bots.connector_draft.open);
    assert_eq!(state.bots.connector_draft.name_edit.text, "新连接器草稿");
    state.apply_bridge_event(BridgeEvent::BotConnectorUpserted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen: Some(old_conn_gen),
        result: Err("old submit failed".into()),
    });
    assert!(state.bots.connector_draft.error.is_none());

    state.bots.open_new_routine_draft();
    let old_rtn_gen = state.bots.routine_draft_gen;
    state.bots.reset_routine_draft();
    state.bots.open_new_routine_draft();
    state
        .bots
        .routine_draft
        .name_edit
        .replace_text("新例程草稿");
    let fake_rtn = BotRoutineSummary {
        id: BotRoutineId("rtn_stale_gen".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        name: "旧例程".into(),
        enabled: true,
        trigger_kind: BotRoutineTriggerKind::Interval,
        schedule_spec: Some("30m".into()),
        timezone: "UTC".into(),
        precheck_cmd: None,
        session_mode: BotRoutineSessionMode::Isolated,
        target_project_id: None,
        unattended_override: None,
        agent_id: None,
        instance_id: None,
        model_id: None,
        effort: None,
        prompt: "ping".into(),
        skill_refs: Vec::new(),
        missed_run_policy: BotRoutineMissedPolicy::Skip,
        next_run_at: None,
        quota_hold_until: None,
        consecutive_failures: 0,
        auto_paused_reason: None,
        updated_at: "2026-12-07T00:00:00Z".into(),
    };
    state.apply_bridge_event(BridgeEvent::BotRoutineUpserted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen: Some(old_rtn_gen),
        result: Ok(fake_rtn),
    });
    assert!(state.bots.routine_draft.open);
    assert_eq!(state.bots.routine_draft.name_edit.text, "新例程草稿");
    state.apply_bridge_event(BridgeEvent::BotRoutineUpserted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen: Some(old_rtn_gen),
        result: Err("old routine failed".into()),
    });
    assert!(state.bots.routine_draft.error.is_none());

    // D5: Closing the drawer and switching to a channel cleans up lingering delete confirmations.
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.bots.confirm_delete_connector = Some((
        hid.clone(),
        bid.clone(),
        BotConnectorId("conn_1".into()),
        "测试".into(),
    ));
    state.bots.confirm_delete_skill = Some((hid.clone(), bid.clone(), "ops".into()));
    state.bots.delete_confirm_open = true;
    state.close_bot_settings();
    assert!(!state.bot_settings_open());
    assert!(state.bots.confirm_delete_connector.is_none());
    assert!(state.bots.confirm_delete_skill.is_none());
    assert!(!state.bots.delete_confirm_open);

    state.bots.delete_confirm_open = true;
    state.bots.confirm_delete_skill = Some((hid.clone(), bid.clone(), "ops".into()));
    state.select_bot_channel(hid, BotChannelId("ch_round2".into()));
    assert!(!state.bots.delete_confirm_open);
    assert!(state.bots.confirm_delete_skill.is_none());
}

#[test]
fn round3_desktop_global_skills_scope_confirmation_cleanup_and_identity_gen_pruning() {
    use crate::bots_types::BotDrawerPage;
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::{
        BotChannelId, BotId, HostId, ProjectId, SkillScope, SkillSource, SkillSummary,
    };

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");

    // 1. Online-mode `global_skills_for_host` MUST NOT fall back to project-scoped `settings.skills`
    //    when `skills_by_host` has not loaded yet and `settings.skills_project_id` is `Some(...)`.
    //    (Simulate online condition via `settings.skills_project_id = Some(...)` + verifying
    //    `global_skills_for_host` uses `skills_by_host` when present and obeys scope predicate.)
    state.settings.active_host_id = hid.0.clone();
    state.settings.skills_project_id = Some("proj_scoped".into());
    state.settings.skills = vec![SkillSummary {
        id: "proj:only".into(),
        name: "Project Only".into(),
        slug: "project-only".into(),
        description: "Must not leak".into(),
        scope: SkillScope::Project {
            project_id: ProjectId("proj_scoped".into()),
        },
        source: SkillSource::ProjectAgents { path: None },
        pack: None,
        enabled: true,
        shadowed_by: None,
        diagnostic: None,
        file_count: 1,
        editable: true,
    }];
    state.bots.skills_by_host.remove(&hid);
    // In offline mode (`host_bridge.is_none()`), sample fallback remains active.
    assert_eq!(state.global_skills_for_host(&hid).len(), 1);
    // In online mode (`host_bridge.is_some()`), `global_skills_for_host` strictly reads
    // per-host `skills_by_host` and NEVER falls back to `settings.skills` (preventing cross-host
    // or project-scope contamination while `skills_by_host` is hydrating).
    let (bridge, _cmd_rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    assert!(state.global_skills_for_host(&hid).is_empty());
    state.settings.skills_project_id = None;
    assert!(state.global_skills_for_host(&hid).is_empty());
    state
        .bots
        .skills_by_host
        .insert(hid.clone(), state.settings.skills.clone());
    assert_eq!(state.global_skills_for_host(&hid).len(), 1);
    state.bots.skills_by_host.insert(hid.clone(), Vec::new());
    assert!(state.global_skills_for_host(&hid).is_empty());
    state.host_bridge = None;

    // 2. Navigating drawer pages, pressing Esc on `delete_confirm_open`, and switching from channel
    //    back to a Bot clears all hidden confirmations so Esc is never silently swallowed.
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.bots.drawer_page = BotDrawerPage::Skills;
    state.bots.confirm_delete_skill = Some((hid.clone(), bid.clone(), "ops".into()));
    state.bots.delete_confirm_open = true;
    state.bots.delete_purge_files = true;
    state.open_bot_drawer_page(BotDrawerPage::Memory);
    assert!(state.bots.confirm_delete_skill.is_none());
    assert!(!state.bots.delete_confirm_open);
    assert!(!state.bots.delete_purge_files);

    state.bots.delete_confirm_open = true;
    state.bots.delete_purge_files = true;
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(!state.bots.delete_confirm_open);
    assert!(!state.bots.delete_purge_files);

    state.select_bot_channel(hid.clone(), BotChannelId("ch_r3".into()));
    state.toggle_workbench();
    state.bots.channel_delete_confirm_open = true;
    state.select_bot(hid.clone(), bid.clone());
    assert!(!state.channel_workbench.open);
    assert!(!state.bots.channel_delete_confirm_open);

    // 3. Deleting a Bot or removing a remote host prunes `identity_last_applied_gen`.
    state
        .bots
        .identity_last_applied_gen
        .insert((hid.clone(), bid.clone()), 42);
    state.apply_bridge_event(BridgeEvent::BotDeleted {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        result: Ok(true),
    });
    assert!(
        !state
            .bots
            .identity_last_applied_gen
            .contains_key(&(hid.clone(), bid.clone()))
    );

    let remote_hid = HostId("host_remote_r3".into());
    state
        .bots
        .identity_last_applied_gen
        .insert((remote_hid.clone(), BotId("bot_r3".into())), 9);
    state.cleanup_removed_host_bots_state(&remote_hid);
    assert!(
        !state
            .bots
            .identity_last_applied_gen
            .keys()
            .any(|(h, _)| h == &remote_hid)
    );
}

#[test]
fn round4_desktop_escape_z_order_routine_confirm_update_gen_and_draft_gen() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::{BotPermissionLevel, BotRoutineId};

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");

    // 1. Esc follows strict top-to-bottom Z-order: topmost modal (the active confirmation)
    //    closes BEFORE inline `confirm_delete_routine` / `delete_confirm_open`.
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.bots.confirm_delete_routine = Some((
        hid.clone(),
        bid.clone(),
        BotRoutineId("rtn_r4".into()),
        "巡检例程".into(),
    ));
    state.bots.side_task_draft.open = true;
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(!state.bots.side_task_draft.open);
    assert!(
        state.bots.confirm_delete_routine.is_some(),
        "topmost modal must close first without dismissing underlying confirmation"
    );
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(state.bots.confirm_delete_routine.is_none());
    assert!(state.bot_settings_open());

    // 2. Non-identity `BotUpdated` honors monotonic `update_gen` so an older out-of-order response
    //    cannot overwrite a newer policy change.
    let mut detail_new = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("bot detail");
    let mut detail_old = detail_new.clone();
    detail_new.summary.permission_level = BotPermissionLevel::Ask;
    detail_old.summary.permission_level = BotPermissionLevel::Full;

    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 12,
        result: Ok(Box::new(detail_new)),
    });
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 11,
        result: Ok(Box::new(detail_old)),
    });
    assert_eq!(
        state
            .store
            .bots()
            .bot_detail(&hid, &bid)
            .map(|d| d.summary.permission_level),
        Some(BotPermissionLevel::Ask),
        "stale BotUpdated with older update_gen must be ignored"
    );

    // 3. Reopening create/side-task/channel modals advances `*_draft_gen` so stale results from a
    //    closed modal never wipe or close the newly opened modal.
    state.open_create_bot_modal();
    let old_create_gen = state.bots.create_draft_gen;
    state.bots.create_draft.submitting = true;
    state.bots.dismiss_create_bot_modal();
    state.open_create_bot_modal();
    assert!(state.bots.create_draft_gen > old_create_gen);
    state
        .bots
        .create_draft
        .name_edit
        .replace_text("重新打开后的名称");
    state.apply_bridge_event(BridgeEvent::BotCreated {
        host_id: hid.clone(),
        draft_submit_gen: old_create_gen,
        result: Err("stale create failure".into()),
    });
    assert!(state.bots.create_draft.open);
    assert!(state.bots.create_draft.error.is_none());
    assert_eq!(state.bots.create_draft.name_edit.text, "重新打开后的名称");

    // 4. Leaving Bots page via `open_settings` clears lingering confirmations.
    state.bots.confirm_delete_routine = Some((
        hid.clone(),
        bid.clone(),
        BotRoutineId("rtn_r4_leave".into()),
        "待删例程".into(),
    ));
    state.open_settings(crate::state::SettingsSection::General);
    assert!(state.bots.confirm_delete_routine.is_none());

    // 5. Offline `confirm_delete_selected_bot` routes through `handle_selected_bot_removed`,
    //    clearing the active confirmation as well as confirmations.
    state.open_bots_page();
    state.bots.delete_confirm_open = true;
    state.confirm_delete_selected_bot();
    assert!(!state.bots.delete_confirm_open);
}

#[test]
fn round5_desktop_stale_update_dirty_esc_popovers_modal_dismiss_gen_and_skills_refresh() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::{
        BotConnectorId, BotPermissionLevel, BotRoutineId, BotRoutineListResult, BotSkillSummary,
    };

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");

    // 1. D3: Floating overlay popovers close BEFORE inline drawer confirmations on `Esc`.
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.bots.confirm_delete_routine = Some((
        hid.clone(),
        bid.clone(),
        BotRoutineId("rtn_r5".into()),
        "巡检例程".into(),
    ));
    state.bots.model_menu_open = true;
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(
        !state.bots.model_menu_open,
        "floating popover must close first on Esc"
    );
    assert!(
        state.bots.confirm_delete_routine.is_some(),
        "underlying inline confirmation must stay open until popover closes"
    );
    assert!(crate::ui::bots::handle_bots_escape(&mut state));
    assert!(state.bots.confirm_delete_routine.is_none());

    // 2. D3 + D5: Reloading routines/skills/connectors prunes vanished confirmation targets, and
    //    opening new/edit drafts clears lingering delete confirmations.
    state.bots.confirm_delete_routine = Some((
        hid.clone(),
        bid.clone(),
        BotRoutineId("rtn_gone".into()),
        "已删例程".into(),
    ));
    state.apply_bridge_event(BridgeEvent::BotRoutinesLoaded {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        result: BotRoutineListResult {
            routines: Vec::new(),
            recent_runs: Vec::new(),
        },
    });
    assert!(state.bots.confirm_delete_routine.is_none());

    state.bots.confirm_delete_skill = Some((hid.clone(), bid.clone(), "gone-skill".into()));
    state.apply_bridge_event(BridgeEvent::BotSkillsLoaded {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        result: Ok(Vec::<BotSkillSummary>::new()),
    });
    assert!(state.bots.confirm_delete_skill.is_none());

    state.bots.confirm_delete_connector = Some((
        hid.clone(),
        bid.clone(),
        BotConnectorId("conn_r5".into()),
        "待删连接器".into(),
    ));
    state.bots.open_new_connector_draft();
    assert!(state.bots.confirm_delete_connector.is_none());

    state.bots.confirm_delete_routine = Some((
        hid.clone(),
        bid.clone(),
        BotRoutineId("rtn_r5_draft".into()),
        "待删例程".into(),
    ));
    state.bots.open_new_routine_draft();
    assert!(state.bots.confirm_delete_routine.is_none());

    // 3. D2: Mouse dismiss helpers (`dismiss_create_bot_modal`, `dismiss_side_task_modal`,
    //    `dismiss_channel_create_modal`) advance draft gens so late responses cannot clobber UI.
    state.open_create_bot_modal();
    let old_create_gen = state.bots.create_draft_gen;
    state.bots.create_draft.submitting = true;
    state.bots.dismiss_create_bot_modal();
    assert!(!state.bots.create_draft.open);
    assert!(!state.bots.create_draft.submitting);
    assert!(state.bots.create_draft_gen > old_create_gen);

    let old_side_gen = state.bots.side_task_draft_gen;
    state.bots.side_task_draft.open = true;
    state.bots.side_task_draft.submitting = true;
    state.bots.dismiss_side_task_modal();
    assert!(!state.bots.side_task_draft.open);
    assert!(state.bots.side_task_draft_gen > old_side_gen);

    let old_ch_gen = state.bots.channel_create_draft_gen;
    state.bots.channel_create_draft.open = true;
    state.bots.channel_create_draft.submitting = true;
    state.bots.dismiss_channel_create_modal();
    assert!(!state.bots.channel_create_draft.open);
    assert!(state.bots.channel_create_draft_gen > old_ch_gen);

    // 4. D1: Stale `BotUpdated` matching the latest `identity_save_gen` clears `identity_dirty`
    //    and `identity_saving` cleanly without rolling back newer store fields.
    let mut detail_newer = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("bot detail");
    let mut detail_older = detail_newer.clone();
    detail_newer.summary.permission_level = BotPermissionLevel::Ask;
    detail_older.summary.permission_level = BotPermissionLevel::Full;
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 20,
        result: Ok(Box::new(detail_newer)),
    });
    state.bots.identity_dirty = true;
    state.bots.identity_saving = true;
    state.bots.identity_save_gen = 7;
    state.bots.identity_saving_gen = Some(7);
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: Some(7),
        update_gen: 19,
        result: Ok(Box::new(detail_older)),
    });
    assert!(!state.bots.identity_saving);
    assert!(!state.bots.identity_dirty);
    assert_eq!(
        state
            .store
            .bots()
            .bot_detail(&hid, &bid)
            .map(|d| d.summary.permission_level),
        Some(BotPermissionLevel::Ask)
    );
}

#[test]
fn round6_desktop_items_load_failed_pruning_stale_bot_get_and_skills_refresh() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::{
        BotItemId, BotItemListParams, BotItemStatus, BotItemSummary, BotPermissionLevel, HostId,
        SkillScope, SkillSummary,
    };

    let mut state = DesktopState::default();
    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    while cmd_rx.try_recv().is_ok() {}

    // 1. D-P2-1: `BotItemsLoadFailed` cancels the tracked `item_list_fetch_seqs` entry &
    //    `BotsState` watermark; `HostDisconnected` prunes per-host entries; >128 entries evict
    //    only the oldest via `pop_first()` without wiping newer live entries.
    state.request_bot_item_list(
        hid.clone(),
        BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        },
    );
    let req_gen_fail = match cmd_rx.try_recv().expect("BotItemList command") {
        BridgeCommand::BotItemList { request_gen, .. } => request_gen,
        other => panic!("expected BotItemList, got {other:?}"),
    };
    assert!(state.bots.item_list_fetch_seqs.contains_key(&req_gen_fail));
    state.apply_bridge_event(BridgeEvent::BotItemsLoadFailed {
        host_id: hid.clone(),
        bot_id: None,
        request_gen: req_gen_fail,
    });
    assert!(
        !state.bots.item_list_fetch_seqs.contains_key(&req_gen_fail),
        "BotItemsLoadFailed must remove tracked request_gen"
    );

    let other_host = HostId("host_r6_other".into());
    for _ in 0..130 {
        state.request_bot_item_list(
            other_host.clone(),
            BotItemListParams {
                bot_id: None,
                only_needs_you: false,
                include_closed: true,
            },
        );
        drop(cmd_rx.try_recv());
    }
    assert_eq!(
        state.bots.item_list_fetch_seqs.len(),
        128,
        "128-cap must evict only oldest via pop_first, never blanket clear"
    );
    // Add one entry for `hid`, then disconnect `other_host`: only `other_host`'s entries prune.
    state.request_bot_item_list(
        hid.clone(),
        BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        },
    );
    let req_gen_keep = match cmd_rx.try_recv().expect("BotItemList keep") {
        BridgeCommand::BotItemList { request_gen, .. } => request_gen,
        other => panic!("expected BotItemList, got {other:?}"),
    };
    state.apply_bridge_event(BridgeEvent::HostDisconnected {
        host_id: other_host.clone(),
        reason: "offline".into(),
    });
    assert_eq!(state.bots.item_list_fetch_seqs.len(), 1);
    assert!(state.bots.item_list_fetch_seqs.contains_key(&req_gen_keep));

    // Stale `BotItemsLoaded` removes its `item_list_fetch_seqs` entry and cancels its watermark.
    state.request_bot_item_list(
        hid.clone(),
        BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        },
    );
    let _req_gen_newer = cmd_rx.try_recv();
    state.apply_bridge_event(BridgeEvent::BotItemsLoaded {
        host_id: hid.clone(),
        bot_id: None,
        request_gen: req_gen_keep,
        items: vec![BotItemSummary {
            id: BotItemId("item_stale".into()),
            bot_id: bid.clone(),
            host_id: hid.clone(),
            number: 99,
            title: "stale".into(),
            description: String::new(),
            status: BotItemStatus::Working,
            source: "bot".into(),
            thread_id: None,
            question: None,
            wait_reason: None,
            close_note: None,
            snoozed_until: None,
            version: 1,
            created_at: "2026-12-08T00:00:00.000Z".into(),
            updated_at: "2026-12-08T00:00:00.000Z".into(),
        }],
    });
    assert!(
        !state.bots.item_list_fetch_seqs.contains_key(&req_gen_keep),
        "stale BotItemsLoaded must remove its fetch token"
    );
    assert!(
        !state
            .store
            .bots()
            .has_item(&hid, &BotItemId("item_stale".into())),
        "stale BotItemsLoaded must not insert stale items"
    );

    // 2. S-P2-4: Stale `BotUpdated` emits `BridgeCommand::BotGet` reconcile.
    while cmd_rx.try_recv().is_ok() {}
    let mut detail_newer = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("bot detail");
    let mut detail_older = detail_newer.clone();
    detail_newer.summary.permission_level = BotPermissionLevel::Ask;
    detail_older.summary.permission_level = BotPermissionLevel::Full;
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 50,
        result: Ok(Box::new(detail_newer)),
    });
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 49,
        result: Ok(Box::new(detail_older)),
    });
    let mut saw_bot_get = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if matches!(cmd, BridgeCommand::BotGet { ref host_id, ref bot_id, .. } if host_id == &hid && bot_id == &bid)
        {
            saw_bot_get = true;
        }
    }
    assert!(
        saw_bot_get,
        "stale BotUpdated must emit BridgeCommand::BotGet to reconcile truth from Host"
    );

    // 3. S-P2-4: Genuine `BridgeEvent::HostHydrated` invalidates `skills_by_host` and
    //    automatically dispatches `BridgeCommand::SkillList` for the selected Bot's host.
    state.bots.skills_by_host.insert(
        hid.clone(),
        vec![SkillSummary {
            id: "old_skill".into(),
            name: "old".into(),
            slug: "old".into(),
            description: "stale".into(),
            scope: SkillScope::Global {},
            source: pigcode_protocol::SkillSource::ManagedGlobal {},
            pack: None,
            enabled: true,
            shadowed_by: None,
            diagnostic: None,
            file_count: 1,
            editable: true,
        }],
    );
    let hydrated_bot_summary = state
        .store
        .bots()
        .bot(&hid, &bid)
        .expect("selected bot summary")
        .clone();
    while cmd_rx.try_recv().is_ok() {}
    let hydrated_payload = crate::host_bridge::HostHydrationPayload {
        slot: pigcode_client::HostSlot::from_summary(pigcode_protocol::HostSummary {
            id: hid.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        }),
        projects: Vec::new(),
        threads: Vec::new(),
        worktrees: std::collections::HashMap::new(),
        project_git_info: std::collections::HashMap::new(),
        agents: Vec::new(),
        default_instance_id: None,
        agent_defaults: pigcode_protocol::AgentDefaultsConfig::default(),
        default_model_id: None,
        fallback_notice: None,
        relay_view: None,
        pairing_view: None,
        devices: Vec::new(),
        host_status: crate::host_bridge::HostM3Status::default(),
        bots: Some(pigcode_protocol::BotListResult {
            bots: vec![hydrated_bot_summary],
            estop: pigcode_protocol::BotEstopStatus::default(),
        }),
        bot_items: Some(Vec::new()),
        bot_channels: Some(Vec::new()),
        bot_pairings: Some(Vec::new()),
    };
    state.apply_bridge_event(BridgeEvent::HostHydrated(Box::new(hydrated_payload)));
    assert!(
        !state.bots.skills_by_host.contains_key(&hid),
        "HostHydrated must clear cached skills_by_host for the hydrated host"
    );
    let mut saw_skills_list = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if matches!(cmd, BridgeCommand::SkillList { ref host_id, .. } if host_id == &hid) {
            saw_skills_list = true;
        }
    }
    assert!(
        saw_skills_list,
        "HostHydrated with selected Bot on that host must automatically dispatch BridgeCommand::SkillList"
    );
}

#[test]
fn round7_desktop_hydrated_items_live_guard_disconnect_gen_bump_stale_bot_detail_and_deleted_channel_selection()
 {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge, HostHydrationPayload};
    use pigcode_protocol::{
        BotChannelId, BotChannelSummary, BotItemId, BotItemListParams, BotItemStatus,
        BotItemSummary, HostEvent, HostId,
    };

    let mut state = DesktopState::default();
    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let bot_detail = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("selected bot detail");
    let bot_summary = bot_detail.summary.clone();
    while cmd_rx.try_recv().is_ok() {}

    // 1. R7-P1-5a: Pre-disconnect `BotItemList` & `BotChannelList` responses MUST be rejected
    //    after `HostDisconnected` + `HostHydrated` (both bump `host_item_list_gen` / `channel_list_gen`),
    //    AND `HostHydrated` preserves a live `BotItemChanged` arriving during the hydration window.
    state.request_bot_item_list(
        hid.clone(),
        BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        },
    );
    let stale_item_gen = match cmd_rx.try_recv().expect("BotItemList cmd") {
        BridgeCommand::BotItemList { request_gen, .. } => request_gen,
        other => panic!("unexpected cmd: {other:?}"),
    };
    state.request_bot_channel_list(hid.clone());
    let stale_channel_gen = match cmd_rx.try_recv().expect("BotChannelList cmd") {
        BridgeCommand::BotChannelList { request_gen, .. } => request_gen,
        other => panic!("unexpected cmd: {other:?}"),
    };

    state.apply_bridge_event(BridgeEvent::HostDisconnected {
        host_id: hid.clone(),
        reason: "net drop".into(),
    });
    // Live `BotItemChanged` arrives after disconnect / during reconnect hydration window.
    let live_item = BotItemSummary {
        id: BotItemId("item_r7_live_hyd".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        number: 77,
        title: "实时水合待处理".into(),
        description: String::new(),
        status: BotItemStatus::NeedsYou,
        source: "routine".into(),
        thread_id: None,
        question: None,
        wait_reason: None,
        close_note: None,
        snoozed_until: None,
        version: 1,
        created_at: "2026-12-08T01:00:00Z".into(),
        updated_at: "2026-12-08T01:00:00Z".into(),
    };
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::BotItemChanged {
            item: live_item.clone(),
        },
    });
    let hydrated_ch = BotChannelSummary {
        id: BotChannelId("ch_r7_fresh".into()),
        host_id: hid.clone(),
        name: "最新群聊".into(),
        topic: String::new(),
        member_bot_ids: vec![bid.clone()],
        default_bot_id: None,
        needs_attention: Some(false),
        message_count: 0,
        last_message_at: None,
        last_message_preview: None,
        created_at: "2026-12-08T01:00:00Z".into(),
        updated_at: "2026-12-08T01:00:00Z".into(),
    };
    state.apply_bridge_event(BridgeEvent::HostHydrated(Box::new(HostHydrationPayload {
        slot: pigcode_client::HostSlot::from_summary(pigcode_protocol::HostSummary {
            id: hid.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        }),
        projects: Vec::new(),
        threads: Vec::new(),
        worktrees: std::collections::HashMap::new(),
        project_git_info: std::collections::HashMap::new(),
        agents: Vec::new(),
        default_instance_id: None,
        agent_defaults: pigcode_protocol::AgentDefaultsConfig::default(),
        default_model_id: None,
        fallback_notice: None,
        relay_view: None,
        pairing_view: None,
        devices: Vec::new(),
        host_status: crate::host_bridge::HostM3Status::default(),
        bots: Some(pigcode_protocol::BotListResult {
            bots: vec![bot_summary.clone()],
            estop: pigcode_protocol::BotEstopStatus::default(),
        }),
        bot_items: Some(Vec::new()),
        bot_channels: Some(vec![hydrated_ch.clone()]),
        bot_pairings: Some(Vec::new()),
    })));
    assert!(
        state.store.bots().has_item(&hid, &live_item.id),
        "HostHydrated must preserve live BotItemChanged arriving during hydration window"
    );

    // Late pre-disconnect `BotItemsLoaded` & `BotChannelsLoaded` MUST be ignored!
    let ghost_item = BotItemSummary {
        id: BotItemId("item_r7_ghost".into()),
        ..live_item.clone()
    };
    state.apply_bridge_event(BridgeEvent::BotItemsLoaded {
        host_id: hid.clone(),
        bot_id: None,
        request_gen: stale_item_gen,
        items: vec![ghost_item.clone()],
    });
    assert!(
        !state.store.bots().has_item(&hid, &ghost_item.id),
        "pre-disconnect BotItemsLoaded must be rejected after HostDisconnected/HostHydrated"
    );
    assert!(state.store.bots().has_item(&hid, &live_item.id));

    state.apply_bridge_event(BridgeEvent::BotChannelsLoaded {
        host_id: hid.clone(),
        request_gen: stale_channel_gen,
        result: Ok(Vec::new()),
    });
    assert!(
        state.store.bots().channel(&hid, &hydrated_ch.id).is_some(),
        "pre-disconnect BotChannelsLoaded must not wipe fresh hydrated channels"
    );

    // 2. R7-P2-11: Fresh `BotChannelsLoaded` omitting the currently selected channel MUST clear
    //    `selected_channel`, `channel_drawer_open`, and `channel_delete_confirm_open`.
    state.select_bot_channel(hid.clone(), hydrated_ch.id.clone());
    state.toggle_workbench();
    state.bots.channel_delete_confirm_open = true;
    while cmd_rx.try_recv().is_ok() {}
    state.request_bot_channel_list(hid.clone());
    let fresh_ch_gen = match cmd_rx.try_recv().expect("fresh BotChannelList") {
        BridgeCommand::BotChannelList { request_gen, .. } => request_gen,
        other => panic!("unexpected cmd: {other:?}"),
    };
    state.apply_bridge_event(BridgeEvent::BotChannelsLoaded {
        host_id: hid.clone(),
        request_gen: fresh_ch_gen,
        result: Ok(Vec::new()),
    });
    assert!(state.bots.selected_channel.is_none());
    assert!(!state.channel_workbench.open);
    assert!(!state.bots.channel_delete_confirm_open);

    // 3. R7-P2-10: Stale `BotDetailLoaded` (`request_gen < last_applied_gen`) MUST NOT revert a
    //    newer committed `BotUpdated`.
    let mut detail_newer = bot_detail.clone();
    detail_newer.summary.name = "最新名称".into();
    detail_newer.summary.paused = true;
    let mut detail_older = bot_detail;
    detail_older.summary.name = "旧详情快照".into();
    detail_older.summary.paused = false;
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: 100,
        result: Ok(Box::new(detail_newer)),
    });
    state.apply_bridge_event(BridgeEvent::BotDetailLoaded {
        host_id: hid.clone(),
        request_gen: 99,
        bot: Box::new(detail_older),
    });
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.name.as_str()),
        Some("最新名称"),
        "stale BotDetailLoaded must not revert newer BotUpdated"
    );
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.paused),
        Some(true)
    );

    // 4. R7-P1-5b: 128-cap eviction advances evicted scope's min_gen so late response for the
    //    evicted host is rejected instead of overwriting live items without a watermark.
    let evicted_host = HostId("host_r7_evicted".into());
    while cmd_rx.try_recv().is_ok() {}
    state.request_bot_item_list(
        evicted_host.clone(),
        BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        },
    );
    let evicted_gen = match cmd_rx.try_recv().expect("evicted host cmd") {
        BridgeCommand::BotItemList { request_gen, .. } => request_gen,
        other => panic!("unexpected cmd: {other:?}"),
    };
    let filler_host = HostId("host_r7_filler".into());
    for _ in 0..128 {
        state.request_bot_item_list(
            filler_host.clone(),
            BotItemListParams {
                bot_id: None,
                only_needs_you: false,
                include_closed: true,
            },
        );
        drop(cmd_rx.try_recv());
    }
    let min_gen_after_evict = state
        .bots
        .host_item_list_gen
        .get(&evicted_host)
        .copied()
        .unwrap_or(0);
    assert!(
        min_gen_after_evict > evicted_gen,
        "128-cap eviction must advance evicted host min_gen ({min_gen_after_evict} > {evicted_gen})"
    );
}

#[test]
fn round8_desktop_same_host_eviction_detail_gen_hydrated_ui_prune_and_dirty_drafts() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge, HostHydrationPayload};
    use pigcode_protocol::{
        BotChannelId, BotChannelSummary, BotItemId, BotItemListParams, BotItemStatus,
        BotItemSummary, HostId,
    };

    let mut state = DesktopState::default();
    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let bot_detail = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("selected bot detail");
    while cmd_rx.try_recv().is_ok() {}

    // 1. R8-P1-14: Same-host host-wide fetch at gen 1 evicted by a 129th single-Bot fetch on the
    //    SAME host MUST reject the evicted gen-1 response while ACCEPTING the brand-new gen-129
    //    single-Bot response (regression fix for `alloc_bot_list_req_gen()` self-invalidation)!
    state.request_bot_item_list(
        hid.clone(),
        BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        },
    );
    let evicted_host_gen = match cmd_rx.try_recv().expect("evicted host cmd") {
        BridgeCommand::BotItemList { request_gen, .. } => request_gen,
        other => panic!("unexpected cmd: {other:?}"),
    };
    let filler_host = HostId("host_r8_filler".into());
    for _ in 0..127 {
        state.request_bot_item_list(
            filler_host.clone(),
            BotItemListParams {
                bot_id: None,
                only_needs_you: false,
                include_closed: true,
            },
        );
        drop(cmd_rx.try_recv());
    }
    // 129th request: single-Bot fetch on the SAME host `hid` triggers eviction of `evicted_host_gen`!
    state.request_bot_item_list(
        hid.clone(),
        BotItemListParams {
            bot_id: Some(bid.clone()),
            only_needs_you: false,
            include_closed: true,
        },
    );
    let new_single_bot_gen = match cmd_rx.try_recv().expect("single bot cmd") {
        BridgeCommand::BotItemList { request_gen, .. } => request_gen,
        other => panic!("unexpected cmd: {other:?}"),
    };
    let evicted_item = BotItemSummary {
        id: BotItemId("item_r8_evicted".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        number: 1,
        title: "已淘汰快照条目".into(),
        description: String::new(),
        status: BotItemStatus::NeedsYou,
        source: "routine".into(),
        thread_id: None,
        question: None,
        wait_reason: None,
        close_note: None,
        snoozed_until: None,
        version: 1,
        created_at: "2026-12-08T00:00:00Z".into(),
        updated_at: "2026-12-08T00:00:00Z".into(),
    };
    let fresh_item = BotItemSummary {
        id: BotItemId("item_r8_fresh".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        number: 2,
        title: "新单 Bot 条目".into(),
        description: String::new(),
        status: BotItemStatus::NeedsYou,
        source: "routine".into(),
        thread_id: None,
        question: None,
        wait_reason: None,
        close_note: None,
        snoozed_until: None,
        version: 1,
        created_at: "2026-12-08T00:01:00Z".into(),
        updated_at: "2026-12-08T00:01:00Z".into(),
    };
    // Evicted gen-1 response arrives -> MUST be discarded!
    state.apply_bridge_event(BridgeEvent::BotItemsLoaded {
        host_id: hid.clone(),
        bot_id: None,
        request_gen: evicted_host_gen,
        items: vec![evicted_item],
    });
    assert!(
        !state
            .store
            .bots()
            .has_item(&hid, &BotItemId("item_r8_evicted".into())),
        "evicted host-wide fetch response must be discarded"
    );
    // Newly dispatched single-Bot gen-129 response arrives -> MUST be accepted!
    state.apply_bridge_event(BridgeEvent::BotItemsLoaded {
        host_id: hid.clone(),
        bot_id: Some(bid.clone()),
        request_gen: new_single_bot_gen,
        items: vec![fresh_item.clone()],
    });
    assert!(
        state
            .store
            .bots()
            .has_item(&hid, &BotItemId("item_r8_fresh".into())),
        "R8-P1-14: newly dispatched single-Bot fetch on evicted host must NOT be self-invalidated"
    );

    // 2. R8-P1-15: Out-of-order `BotDetailLoaded` (gen 2 before gen 1) AND pre-disconnect
    //    `BotDetailLoaded` arriving after `HostDisconnected` MUST be ignored!
    let make_detail = |name: &str| {
        let mut d = bot_detail.clone();
        d.summary.name = name.into();
        d
    };
    let gen_1 = state.alloc_bot_update_gen();
    let gen_2 = state.alloc_bot_update_gen();
    state.apply_bridge_event(BridgeEvent::BotDetailLoaded {
        host_id: hid.clone(),
        request_gen: gen_2,
        bot: Box::new(make_detail("较新详情")),
    });
    state.apply_bridge_event(BridgeEvent::BotDetailLoaded {
        host_id: hid.clone(),
        request_gen: gen_1,
        bot: Box::new(make_detail("过期详情")),
    });
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.name.as_str()),
        Some("较新详情"),
        "R8-P1-15: older out-of-order BotDetailLoaded must not overwrite newer BotDetailLoaded"
    );
    let pre_disc_gen = state.alloc_bot_update_gen();
    state.apply_bridge_event(BridgeEvent::HostDisconnected {
        host_id: hid.clone(),
        reason: "net".into(),
    });
    state.apply_bridge_event(BridgeEvent::BotDetailLoaded {
        host_id: hid.clone(),
        request_gen: pre_disc_gen,
        bot: Box::new(make_detail("断连前旧详情")),
    });
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.name.as_str()),
        Some("较新详情"),
        "R8-P1-15: pre-disconnect BotDetailLoaded must not overwrite state after HostDisconnected"
    );

    // 3. R8-P2-7: `HostHydrated` with missing items prunes `snooze_menu_item_id` & `item_reply_edits`,
    //    and `bot_items`-only hydration does NOT bump `channel_list_gen`.
    let orphan_key = (hid.clone(), BotItemId("item_r8_fresh".into()));
    state.bots.snooze_menu_item_id = Some(orphan_key.clone());
    state
        .bots
        .item_reply_edits
        .entry(orphan_key.clone())
        .or_default()
        .replace_text("unsent");
    let ch_gen_before = state.bots.channel_list_gen.get(&hid).copied().unwrap_or(0);
    state.apply_bridge_event(BridgeEvent::HostHydrated(Box::new(HostHydrationPayload {
        slot: pigcode_client::HostSlot::from_summary(pigcode_protocol::HostSummary {
            id: hid.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        }),
        projects: Vec::new(),
        threads: Vec::new(),
        worktrees: std::collections::HashMap::new(),
        project_git_info: std::collections::HashMap::new(),
        agents: Vec::new(),
        default_instance_id: None,
        agent_defaults: pigcode_protocol::AgentDefaultsConfig::default(),
        default_model_id: None,
        fallback_notice: None,
        relay_view: None,
        pairing_view: None,
        devices: Vec::new(),
        host_status: crate::host_bridge::HostM3Status::default(),
        bots: None,
        bot_items: Some(Vec::new()),
        bot_channels: None,
        bot_pairings: None,
    })));
    assert!(
        state.bots.snooze_menu_item_id.is_none(),
        "R8-P2-7: HostHydrated removing item must clear snooze_menu_item_id"
    );
    assert!(
        !state.bots.item_reply_edits.contains_key(&orphan_key),
        "R8-P2-7: HostHydrated removing item must clear stale item_reply_edits"
    );
    assert_eq!(
        state.bots.channel_list_gen.get(&hid).copied().unwrap_or(0),
        ch_gen_before,
        "R8-P2-7: bot_items-only HostHydrated must not bump channel_list_gen"
    );

    // 4. R8-P2-8: `BotSoulSaved`/`BotMemorySaved` preserve `dirty = true` when user typed newer
    //    content while save was in flight, and `BotChannelUpdated` preserves unsaved name/topic!
    state.bots.selected_bot = Some((hid.clone(), bid.clone()));
    state.bots.soul_loaded_for = Some((hid.clone(), bid.clone()));
    state.bots.soul_edit.replace_text("v1");
    state.bots.soul_dirty = true;
    state.save_bot_soul();
    let soul_save_gen = state.bots.soul_save_gen;
    // User keeps typing while save is in flight:
    state.bots.soul_edit.replace_text("v1 + live typing");
    state.apply_bridge_event(BridgeEvent::BotSoulSaved {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        save_gen: soul_save_gen,
        result: Ok(pigcode_protocol::BotDocWriteResult {
            updated_at: "2026-12-08T00:02:00Z".into(),
        }),
    });
    assert!(
        state.bots.soul_dirty,
        "R8-P2-8: BotSoulSaved(Ok) must keep soul_dirty=true when user edited text while save was in flight"
    );

    state.bots.memory_loaded_for = Some((hid.clone(), bid.clone()));
    state.bots.memory_edit.replace_text("m1");
    state.bots.memory_dirty = true;
    state.save_bot_memory();
    let memory_save_gen = state.bots.memory_save_gen;
    state.bots.memory_edit.replace_text("m1 + live typing");
    state.apply_bridge_event(BridgeEvent::BotMemorySaved {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        save_gen: memory_save_gen,
        result: Ok(pigcode_protocol::BotDocWriteResult {
            updated_at: "2026-12-08T00:02:00Z".into(),
        }),
    });
    assert!(
        state.bots.memory_dirty,
        "R8-P2-8: BotMemorySaved(Ok) must keep memory_dirty=true when user edited text while save was in flight"
    );

    let ch = BotChannelSummary {
        id: BotChannelId("ch_r8_dirty".into()),
        host_id: hid.clone(),
        name: "原频道名".into(),
        topic: "原主题".into(),
        member_bot_ids: vec![bid.clone()],
        default_bot_id: Some(bid.clone()),
        needs_attention: Some(false),
        message_count: 0,
        last_message_preview: None,
        last_message_at: None,
        created_at: "2026-12-08T00:00:00Z".into(),
        updated_at: "2026-12-08T00:00:00Z".into(),
    };
    state
        .store
        .bots_mut()
        .set_host_channels(&hid, vec![ch.clone()]);
    state.bots.selected_channel = Some((hid.clone(), ch.id.clone()));
    state
        .bots
        .channel_name_edit
        .replace_text("未保存的新频道名");
    state.bots.channel_topic_edit.replace_text("未保存的新主题");
    let mut member_updated = ch;
    member_updated.default_bot_id = None;
    state.apply_bridge_event(BridgeEvent::BotChannelUpdated {
        host_id: hid,
        result: Ok(member_updated),
    });
    assert_eq!(
        state.bots.channel_name_edit.text, "未保存的新频道名",
        "R8-P2-8: toggling channel member/coordinator must preserve unsaved channel_name_edit"
    );
    assert_eq!(
        state.bots.channel_topic_edit.text, "未保存的新主题",
        "R8-P2-8: toggling channel member/coordinator must preserve unsaved channel_topic_edit"
    );
}

#[test]
fn round9_desktop_bot_updated_floor_hydrated_bot_get_soul_save_gen_channel_sync_and_bg_delete() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge, HostHydrationPayload};
    use pigcode_protocol::{BotChannelId, BotChannelSummary, BotDocWriteResult, HostEvent};

    let mut state = DesktopState::default();
    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let bot_detail = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("selected bot detail");
    let other_bid = state
        .store
        .bots()
        .bots_for_host(&hid)
        .into_iter()
        .find(|b| b.id != bid)
        .map(|b| b.id.clone())
        .expect("second sample bot");
    while cmd_rx.try_recv().is_ok() {}

    // 1. R9-P1-12 & R9-P1-13: Pre-disconnect `BotUpdated` is dropped after `HostHydrated` raises
    //    `host_bot_detail_floor_gen`, AND `HostHydrated` automatically dispatches a fresh
    //    `BridgeCommand::BotGet` above the new floor for the surviving `selected_bot`.
    let pre_disc_update_gen = state.alloc_bot_update_gen();
    state.apply_bridge_event(BridgeEvent::HostDisconnected {
        host_id: hid.clone(),
        reason: "net".into(),
    });
    let mut hydrated_bot = bot_detail.summary.clone();
    hydrated_bot.name = "重连水合最新名".into();
    while cmd_rx.try_recv().is_ok() {}
    state.apply_bridge_event(BridgeEvent::HostHydrated(Box::new(HostHydrationPayload {
        slot: pigcode_client::HostSlot::from_summary(pigcode_protocol::HostSummary {
            id: hid.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        }),
        projects: Vec::new(),
        threads: Vec::new(),
        worktrees: std::collections::HashMap::new(),
        project_git_info: std::collections::HashMap::new(),
        agents: Vec::new(),
        default_instance_id: None,
        agent_defaults: pigcode_protocol::AgentDefaultsConfig::default(),
        default_model_id: None,
        fallback_notice: None,
        relay_view: None,
        pairing_view: None,
        devices: Vec::new(),
        host_status: crate::host_bridge::HostM3Status::default(),
        bots: Some(pigcode_protocol::BotListResult {
            bots: vec![hydrated_bot.clone()],
            estop: pigcode_protocol::BotEstopStatus::default(),
        }),
        bot_items: Some(Vec::new()),
        bot_channels: Some(Vec::new()),
        bot_pairings: Some(Vec::new()),
    })));
    let floor_after_hydrate = state
        .bots
        .host_bot_detail_floor_gen
        .get(&hid)
        .copied()
        .unwrap_or(0);
    let mut fresh_bot_get_gen = None;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let BridgeCommand::BotGet {
            host_id: cmd_h,
            bot_id: cmd_b,
            request_gen,
        } = cmd
            && cmd_h == hid
            && cmd_b == bid
        {
            fresh_bot_get_gen = Some(request_gen);
        }
    }
    let fresh_gen = fresh_bot_get_gen.expect("R9-P1-13: HostHydrated must dispatch fresh BotGet");
    assert!(
        fresh_gen > floor_after_hydrate,
        "R9-P1-13: fresh BotGet gen ({fresh_gen}) must exceed host_bot_detail_floor_gen ({floor_after_hydrate})"
    );
    let mut stale_updated = bot_detail.clone();
    stale_updated.summary.name = "断连前旧更新".into();
    state.apply_bridge_event(BridgeEvent::BotUpdated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        identity_save_gen: None,
        update_gen: pre_disc_update_gen,
        result: Ok(Box::new(stale_updated)),
    });
    assert_eq!(
        state.store.bots().bot(&hid, &bid).map(|b| b.name.as_str()),
        Some("重连水合最新名"),
        "R9-P1-12: pre-disconnect BotUpdated must NOT clobber freshly hydrated Bot state"
    );

    // 2. R9-P2-6: Switching Bot A -> B -> A invalidates `soul_saving_gen` so delayed `BotSoulSaved`
    //    from RPC #1 cannot clear `soul_dirty` on newly edited `"v2"`.
    state.bots.soul_loaded_for = Some((hid.clone(), bid.clone()));
    state.bots.soul_edit.replace_text("v1");
    state.bots.soul_dirty = true;
    state.save_bot_soul();
    let rpc1_gen = state.bots.soul_save_gen;
    state.select_bot(hid.clone(), other_bid);
    state.select_bot(hid.clone(), bid.clone());
    state.bots.soul_loaded_for = Some((hid.clone(), bid.clone()));
    state.bots.soul_edit.replace_text("v2 unsaved");
    state.bots.soul_dirty = true;
    state.apply_bridge_event(BridgeEvent::BotSoulSaved {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        save_gen: rpc1_gen,
        result: Ok(BotDocWriteResult {
            updated_at: "2026-12-08T00:03:00Z".into(),
        }),
    });
    assert!(
        state.bots.soul_dirty,
        "R9-P2-6: delayed BotSoulSaved from pre-switch RPC #1 must NOT clear dirty state for v2"
    );

    // 3. R9-P2-7: Stale out-of-order `BotChannelUpdated` discarded by store does not roll back
    //    `channel_name_edit`, and live `HostEvent::BotChannelChanged` syncs clean editors.
    let ch_v2 = BotChannelSummary {
        id: BotChannelId("ch_r9_sync".into()),
        host_id: hid.clone(),
        name: "最新频道名".into(),
        topic: "最新主题".into(),
        member_bot_ids: vec![bid.clone()],
        default_bot_id: Some(bid.clone()),
        needs_attention: Some(false),
        message_count: 0,
        last_message_preview: None,
        last_message_at: None,
        created_at: "2026-12-08T00:00:00Z".into(),
        updated_at: "2026-12-08T00:10:00Z".into(),
    };
    state
        .store
        .bots_mut()
        .set_host_channels(&hid, vec![ch_v2.clone()]);
    state.select_bot_channel(hid.clone(), ch_v2.id.clone());
    let mut ch_v1_stale = ch_v2.clone();
    ch_v1_stale.name = "旧频道名".into();
    ch_v1_stale.updated_at = "2026-12-08T00:05:00Z".into();
    state.apply_bridge_event(BridgeEvent::BotChannelUpdated {
        host_id: hid.clone(),
        result: Ok(ch_v1_stale),
    });
    assert_eq!(
        state.bots.channel_name_edit.text, "最新频道名",
        "R9-P2-7: stale BotChannelUpdated discarded by store must NOT revert channel_name_edit"
    );
    let mut ch_v3 = ch_v2;
    ch_v3.name = "远端同步名".into();
    ch_v3.updated_at = "2026-12-08T00:15:00Z".into();
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::BotChannelChanged {
            channel: ch_v3.clone(),
            removed: false,
        },
    });
    assert_eq!(
        state.bots.channel_name_edit.text, "远端同步名",
        "R9-P2-7: live HostEvent::BotChannelChanged must sync clean channel_name_edit"
    );

    // 4. R9-P2-8: Remote deletion of an unrelated background `selected_bot` must NOT evict the
    //    currently viewed Group Channel.
    state.bots.selected_bot = Some((hid.clone(), bid.clone()));
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::BotChanged {
            bot: hydrated_bot,
            removed: true,
        },
    });
    assert_eq!(
        state.bots.selected_channel,
        Some((hid, ch_v3.id)),
        "R9-P2-8: deleting background selected_bot must not kick user out of active Group Channel"
    );
}

#[test]
fn round10_desktop_channel_survives_list_hydrated_open_and_soul_memory_load_gen() {
    use crate::host_bridge::{BridgeEvent, HostBridge, HostHydrationPayload};
    use crate::state::{BotDrawerPage, PrimaryNav};
    use pigcode_protocol::{
        BotChannelId, BotChannelSummary, BotDocReadResult, BotDocWriteResult, BotEstopStatus,
        BotListResult, HostEvent,
    };

    let mut state = DesktopState::default();
    let (bridge, mut cmd_rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bot_a) = state.bots.selected_bot.clone().expect("selected bot");
    let summary_a = state
        .store
        .bots()
        .bot(&hid, &bot_a)
        .cloned()
        .expect("bot a");
    let summary_b = state
        .store
        .bots()
        .bots_for_host(&hid)
        .into_iter()
        .find(|b| b.id != bot_a)
        .cloned()
        .expect("bot b");
    let bot_b = summary_b.id.clone();

    let ch = BotChannelSummary {
        id: BotChannelId("ch_r10_ops".into()),
        host_id: hid.clone(),
        name: "运维群聊".into(),
        topic: "值班".into(),
        member_bot_ids: vec![bot_a.clone(), bot_b.clone()],
        default_bot_id: Some(bot_b.clone()),
        needs_attention: Some(false),
        message_count: 0,
        last_message_preview: None,
        last_message_at: None,
        created_at: "2026-12-08T00:00:00Z".into(),
        updated_at: "2026-12-08T00:00:00Z".into(),
    };
    state
        .store
        .bots_mut()
        .set_host_channels(&hid, vec![ch.clone()]);
    state.select_bot_channel(hid.clone(), ch.id.clone());

    // 1. R10-P2-6: Delete background `bot_a`, leaving `selected_bot = None` and
    //    `selected_channel = Some((hid, ch.id))`. Neither `BotListLoaded`, nor `HostHydrated`,
    //    nor `open_bots_page()` may evict the active Group Channel!
    state.bots.selected_bot = Some((hid.clone(), bot_a.clone()));
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::BotChanged {
            bot: summary_a,
            removed: true,
        },
    });
    assert!(state.bots.selected_bot.is_none());
    assert_eq!(
        state.bots.selected_channel,
        Some((hid.clone(), ch.id.clone()))
    );

    state.apply_bridge_event(BridgeEvent::BotListLoaded {
        host_id: hid.clone(),
        result: BotListResult {
            bots: vec![summary_b.clone()],
            estop: BotEstopStatus::default(),
        },
    });
    assert_eq!(
        state.bots.selected_channel,
        Some((hid.clone(), ch.id.clone())),
        "R10-P2-6: BotListLoaded must NOT evict active Group Channel when selected_bot is None"
    );

    state.apply_bridge_event(BridgeEvent::HostHydrated(Box::new(HostHydrationPayload {
        slot: pigcode_client::HostSlot::from_summary(pigcode_protocol::HostSummary {
            id: hid.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        }),
        projects: Vec::new(),
        threads: Vec::new(),
        worktrees: std::collections::HashMap::new(),
        project_git_info: std::collections::HashMap::new(),
        agents: Vec::new(),
        default_instance_id: None,
        agent_defaults: pigcode_protocol::AgentDefaultsConfig::default(),
        default_model_id: None,
        fallback_notice: None,
        relay_view: None,
        pairing_view: None,
        devices: Vec::new(),
        host_status: crate::host_bridge::HostM3Status::default(),
        bots: Some(BotListResult {
            bots: vec![summary_b],
            estop: BotEstopStatus::default(),
        }),
        bot_items: Some(Vec::new()),
        bot_channels: Some(vec![ch.clone()]),
        bot_pairings: Some(Vec::new()),
    })));
    assert_eq!(
        state.bots.selected_channel,
        Some((hid.clone(), ch.id.clone())),
        "R10-P2-6: HostHydrated must NOT evict active Group Channel when selected_bot is None"
    );

    state.nav = PrimaryNav::Settings;
    state.open_bots_page();
    assert_eq!(
        state.bots.selected_channel,
        Some((hid.clone(), ch.id.clone())),
        "R10-P2-6: open_bots_page() must preserve valid active Group Channel"
    );

    // 2. R10-P2-7: Stale `BotSoulLoaded` and `BotMemoryLoaded` from an older `load_gen` must NEVER
    //    roll back freshly saved `SOUL.md` / `MEMORY.md` after `dirty` clears!
    state.select_bot(hid.clone(), bot_b.clone());
    while cmd_rx.try_recv().is_ok() {}
    state.open_bot_drawer_page(BotDrawerPage::Soul);
    let stale_soul_load_gen = state.bots.soul_load_gen;
    assert!(stale_soul_load_gen >= 1);
    // User switches away and back (or opens fresh load), finishes load #2, edits to "v2", and saves.
    state.bots.soul_loaded_for = None;
    state.open_bot_drawer_page(BotDrawerPage::Soul);
    let fresh_soul_load_gen = state.bots.soul_load_gen;
    assert!(fresh_soul_load_gen > stale_soul_load_gen);
    state.apply_bridge_event(BridgeEvent::BotSoulLoaded {
        host_id: hid.clone(),
        bot_id: bot_b.clone(),
        load_gen: fresh_soul_load_gen,
        result: Ok(BotDocReadResult {
            content: "v1".into(),
            updated_at: Some("2026-12-08T00:01:00Z".into()),
        }),
    });
    state.bots.soul_edit.replace_text("v2 saved");
    state.bots.soul_dirty = true;
    state.save_bot_soul();
    let soul_save_gen = state.bots.soul_save_gen;
    state.apply_bridge_event(BridgeEvent::BotSoulSaved {
        host_id: hid.clone(),
        bot_id: bot_b.clone(),
        save_gen: soul_save_gen,
        result: Ok(BotDocWriteResult {
            updated_at: "2026-12-08T00:02:00Z".into(),
        }),
    });
    assert!(!state.bots.soul_dirty);
    // Delayed `BotSoulLoaded` #1 arrives with `"v1"` after `soul_dirty` became false: MUST be dropped!
    state.apply_bridge_event(BridgeEvent::BotSoulLoaded {
        host_id: hid.clone(),
        bot_id: bot_b.clone(),
        load_gen: stale_soul_load_gen,
        result: Ok(BotDocReadResult {
            content: "v1 stale rollback".into(),
            updated_at: Some("2026-12-08T00:00:00Z".into()),
        }),
    });
    assert_eq!(
        state.bots.soul_edit.text, "v2 saved",
        "R10-P2-7: stale BotSoulLoaded must NOT roll back freshly saved SOUL.md"
    );

    // Same `load_gen` protection for `MEMORY.md`:
    state.open_bot_drawer_page(BotDrawerPage::Memory);
    let stale_mem_load_gen = state.bots.memory_load_gen;
    state.bots.memory_loaded_for = None;
    state.open_bot_drawer_page(BotDrawerPage::Memory);
    let fresh_mem_load_gen = state.bots.memory_load_gen;
    assert!(fresh_mem_load_gen > stale_mem_load_gen);
    state.apply_bridge_event(BridgeEvent::BotMemoryLoaded {
        host_id: hid.clone(),
        bot_id: bot_b.clone(),
        load_gen: fresh_mem_load_gen,
        result: Ok(BotDocReadResult {
            content: "mem v1".into(),
            updated_at: Some("2026-12-08T00:01:00Z".into()),
        }),
    });
    state.bots.memory_edit.replace_text("mem v2 saved");
    state.bots.memory_dirty = true;
    state.save_bot_memory();
    let mem_save_gen = state.bots.memory_save_gen;
    state.apply_bridge_event(BridgeEvent::BotMemorySaved {
        host_id: hid.clone(),
        bot_id: bot_b.clone(),
        save_gen: mem_save_gen,
        result: Ok(BotDocWriteResult {
            updated_at: "2026-12-08T00:02:00Z".into(),
        }),
    });
    assert!(!state.bots.memory_dirty);
    state.apply_bridge_event(BridgeEvent::BotMemoryLoaded {
        host_id: hid,
        bot_id: bot_b,
        load_gen: stale_mem_load_gen,
        result: Ok(BotDocReadResult {
            content: "mem v1 stale rollback".into(),
            updated_at: Some("2026-12-08T00:00:00Z".into()),
        }),
    });
    assert_eq!(
        state.bots.memory_edit.text, "mem v2 saved",
        "R10-P2-7: stale BotMemoryLoaded must NOT roll back freshly saved MEMORY.md"
    );
}

#[test]
fn home_schedules_round11_state_machine_and_picker_invariants() {
    use pigcode_protocol::{
        AgentInstanceOption, AgentModelOption, BotAvatarConfig, BotEstopStatus, BotId,
        BotListResult, BotPermissionLevel, BotRoutineId, BotRoutineMissedPolicy,
        BotRoutineSessionMode, BotRoutineSummary, BotRoutineTriggerKind, BotSummary,
        BotUnattendedPolicy, HostId, HostSummary, ModelEffortOption, ProjectId, SkillRef,
    };
    use rune::{Key, KeyEvent, Mods, Tx};

    use crate::host_bridge::BridgeEvent;
    use crate::state::{
        HOME_SCHEDULE_TEMPLATES, HomeScheduleConfirm, HomeScheduleFrequency, HomeSchedulePopover,
        HomeSchedulesViewMode, HomeView, HostUiMeta, PrimaryNav, ProjectUiItem,
    };

    let mut state = DesktopState::default();
    let hid_a = HostId("host_a".into());
    let hid_b = HostId("host_b".into());
    state.local_host_id = Some(hid_a.clone());
    state.selected_host_id = hid_a.0.clone();
    state.hosts = vec![
        HostUiMeta {
            id: hid_a.0.clone(),
            name: "Mac A".into(),
            dot: crate::ui::theme::HostDotColor::Blue,
            online: true,
            is_local: true,
            channel_label: "本机".into(),
        },
        HostUiMeta {
            id: hid_b.0.clone(),
            name: "Linux B".into(),
            dot: crate::ui::theme::HostDotColor::Teal,
            online: true,
            is_local: false,
            channel_label: "直连".into(),
        },
    ];
    state.projects = vec![
        ProjectUiItem {
            id: "proj_a".into(),
            host_id: hid_a.0.clone(),
            name: "Alpha".into(),
            root_path: Some("/tmp/alpha".into()),
            is_git: true,
            default_branch: Some("main".into()),
        },
        ProjectUiItem {
            id: "proj_b".into(),
            host_id: hid_b.0.clone(),
            name: "Beta".into(),
            root_path: Some("/tmp/beta".into()),
            is_git: true,
            default_branch: Some("main".into()),
        },
    ];
    let make_agent = |id: &str, aid: &str, mid: &str, mname: &str| AgentInstanceOption {
        driver_kind: None,
        id: id.into(),
        agent_id: aid.into(),
        display_name: id.into(),
        available: true,
        enabled: true,
        origin: None,
        version: None,
        status_message: None,
        auth_state: None,
        auth_summary: None,
        can_sign_in: false,
        can_sign_out: false,
        accent_color: None,
        preset_id: None,
        registry_id: None,
        registry_version: None,
        models: vec![AgentModelOption {
            id: mid.into(),
            display_name: mname.into(),
            context_window: Some(200_000),
            efforts: vec![ModelEffortOption {
                value: "high".into(),
                label: "High".into(),
            }],
            default_effort: None,
        }],
        default_model_id: Some(mid.into()),
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: false,
        supported_permission_modes: Vec::new(),
        supports_plan_mode: false,
        config_summary: None,
        version_info: None,
        usage_limits: None,
    };
    state.store.register_host(HostSummary {
        id: hid_a.clone(),
        name: "Mac A".into(),
        is_local: true,
        protocol_version: 1,
    });
    state.store.register_host(HostSummary {
        id: hid_b.clone(),
        name: "Linux B".into(),
        is_local: false,
        protocol_version: 1,
    });
    state.store.set_host_agents(
        &hid_a,
        vec![
            make_agent("claude", "claude", "claude-sonnet-4-5", "Claude Sonnet 4.5"),
            make_agent("codex-work", "codex", "gpt-5.3-codex", "GPT-5.3 Codex"),
        ],
        Some("claude".into()),
    );
    state.store.set_host_agents(
        &hid_b,
        vec![make_agent(
            "opencode-acp",
            "acp",
            "big-pickle",
            "Big Pickle",
        )],
        Some("opencode-acp".into()),
    );

    // 1. Template creation starts clean (`!is_dirty()`): back closes without DiscardEdits modal;
    //    modifying any field makes it dirty and triggers DiscardEdits.
    state.open_schedules();
    state.open_home_schedule_from_template(&HOME_SCHEDULE_TEMPLATES[0]);
    assert_eq!(state.home_schedules.mode, HomeSchedulesViewMode::Create);
    assert!(!state.home_schedules.form.is_dirty());
    state.request_home_schedule_back();
    assert_eq!(state.home_schedules.mode, HomeSchedulesViewMode::List);
    assert!(state.home_schedules.confirm.is_none());

    state.open_home_schedule_from_template(&HOME_SCHEDULE_TEMPLATES[0]);
    state.select_home_schedule_model(&hid_a.0, "codex-work", Some("gpt-5.3-codex".into()));
    state.set_home_schedule_effort(&hid_a.0, Some("high".into()));
    assert!(state.home_schedules.form.is_dirty());
    state.request_home_schedule_back();
    assert_eq!(
        state.home_schedules.confirm,
        Some(HomeScheduleConfirm::DiscardEdits)
    );
    state.home_schedules.confirm = None;

    // 2. Switching Host (direct or via cross-Host project) clears model/effort & picker state.
    state.home_schedules.model_picker_tab = "codex-work".into();
    state.home_schedules.model_picker_search.replace_text("gpt");
    state.set_home_schedule_form_host(hid_b.0.clone());
    assert_eq!(state.home_schedules.form.host_id.as_deref(), Some("host_b"));
    assert_eq!(state.home_schedules.form.agent_id, None);
    assert_eq!(state.home_schedules.form.instance_id, None);
    assert_eq!(state.home_schedules.form.model_id, None);
    assert_eq!(state.home_schedules.form.effort, None);
    assert!(state.home_schedules.model_picker_tab.is_empty());
    assert!(state.home_schedules.model_picker_search.text.is_empty());

    state.select_home_schedule_model(&hid_b.0, "opencode-acp", Some("big-pickle".into()));
    assert_eq!(
        state.home_schedules.form.instance_id.as_deref(),
        Some("opencode-acp")
    );
    state.set_home_schedule_form_project(Some("proj_a".into()));
    assert_eq!(state.home_schedules.form.host_id.as_deref(), Some("host_a"));
    assert_eq!(state.home_schedules.form.instance_id, None);
    assert_eq!(state.home_schedules.form.model_id, None);

    // 3. `cleanup_home_schedules_for_host` also cleans Create mode targeting a removed Host.
    state.set_home_schedule_form_host(hid_b.0.clone());
    state.home_schedules.open_popover = Some(HomeSchedulePopover::FormAgentModel);
    state.cleanup_home_schedules_for_host(&hid_b);
    assert_eq!(state.home_schedules.form.host_id.as_deref(), Some("host_a"));
    assert!(state.home_schedules.open_popover.is_none());

    // 4. Disambiguated `scheduled-assistant-<suffix>` is recognized in Create mode so UI preview
    //    always matches actual Bot default execution.
    let sched_bot_id = BotId("bot_sched_alt".into());
    state.store.bots_mut().set_host_bots(
        &hid_a,
        BotListResult {
            bots: vec![BotSummary {
                id: sched_bot_id.clone(),
                host_id: hid_a.clone(),
                slug: "scheduled-assistant-ab12cd".into(),
                name: "定时助手".into(),
                title: "定时任务助手".into(),
                description: "test".into(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "codex".into(),
                default_instance_id: Some("codex-work".into()),
                default_model_id: Some("gpt-5.3-codex".into()),
                home_thread_id: None,
                permission_level: BotPermissionLevel::Workspace,
                paused: false,
                needs_you_count: 0,
                active_task_count: 0,
                main_unread: false,
                side_unread_dot: false,
                last_preview: None,
                updated_at: "2026-12-09T00:00:00Z".into(),
            }],
            estop: BotEstopStatus::default(),
        },
    );
    let eff_bot = state
        .home_schedule_effective_bot(&hid_a.0, None)
        .expect("scheduled-assistant-<suffix> must be matched in Create mode");
    assert_eq!(eff_bot.id, sched_bot_id);
    assert_eq!(
        state
            .resolve_home_schedule_effective_model(&hid_a.0, Some(eff_bot))
            .map(|m| m.id.as_str()),
        Some("gpt-5.3-codex")
    );

    // 5. Explicit override pointing to a deleted/missing model NEVER falls through to default model.
    state.home_schedules.form.agent_id = Some("codex".into());
    state.home_schedules.form.instance_id = Some("codex-work".into());
    state.home_schedules.form.model_id = Some("deleted-model-99".into());
    assert!(
        state
            .resolve_home_schedule_effective_model(&hid_a.0, None)
            .is_none(),
        "missing explicit model must NOT silently substitute default model"
    );

    // 6. Edit preserves advanced fields, sub-minute Interval (75s), Once, and empty Event spec.
    let sub_min_rtn = BotRoutineSummary {
        id: BotRoutineId("rtn_75s".into()),
        bot_id: sched_bot_id.clone(),
        host_id: hid_a.clone(),
        name: "Sub-minute interval".into(),
        enabled: true,
        trigger_kind: BotRoutineTriggerKind::Interval,
        schedule_spec: Some("75".into()),
        timezone: "UTC".into(),
        precheck_cmd: Some("test -f /tmp/flag".into()),
        session_mode: BotRoutineSessionMode::ReuseSideThread,
        target_project_id: Some(ProjectId("proj_a".into())),
        unattended_override: Some(BotUnattendedPolicy::FailClosed),
        agent_id: Some("codex".into()),
        instance_id: Some("codex-work".into()),
        model_id: Some("gpt-5.3-codex".into()),
        effort: Some("high".into()),
        prompt: "Ping every 75s".into(),
        skill_refs: vec![SkillRef {
            id: "global:audit".into(),
            name: "audit".into(),
        }],
        missed_run_policy: BotRoutineMissedPolicy::RunOnceWithinGrace,
        next_run_at: Some("2026-12-09T10:00:00Z".into()),
        quota_hold_until: None,
        consecutive_failures: 0,
        auto_paused_reason: None,
        updated_at: "2026-12-09T00:00:00Z".into(),
    };
    state.edit_home_schedule(hid_a.clone(), sched_bot_id.clone(), &sub_min_rtn);
    assert_eq!(state.home_schedules.form.interval_secs, 75);
    assert_eq!(
        state.home_schedules.form.resolved_schedule().unwrap(),
        (BotRoutineTriggerKind::Interval, Some("75".into()))
    );
    assert_eq!(
        state.home_schedules.form.preserved_precheck_cmd.as_deref(),
        Some("test -f /tmp/flag")
    );
    assert_eq!(
        state.home_schedules.form.preserved_unattended_override,
        Some(BotUnattendedPolicy::FailClosed)
    );
    assert_eq!(state.home_schedules.form.preserved_skill_refs.len(), 1);
    assert_eq!(
        state.home_schedules.form.preserved_missed_run_policy,
        BotRoutineMissedPolicy::RunOnceWithinGrace
    );
    assert_eq!(state.home_schedules.form.preserved_timezone, "UTC");
    assert_eq!(state.home_schedules.form.effort.as_deref(), Some("high"));

    let mut event_rtn = sub_min_rtn.clone();
    event_rtn.trigger_kind = BotRoutineTriggerKind::Event;
    event_rtn.schedule_spec = None;
    state.edit_home_schedule(hid_a.clone(), sched_bot_id.clone(), &event_rtn);
    assert_eq!(
        state.home_schedules.form.frequency,
        HomeScheduleFrequency::Custom
    );
    assert_eq!(
        state.home_schedules.form.custom_trigger_kind,
        BotRoutineTriggerKind::Event
    );
    assert_eq!(
        state.home_schedules.form.cron_expr.text, "",
        "empty Event spec MUST NOT retain default '0 9 * * *'"
    );

    let mut once_rtn = sub_min_rtn.clone();
    once_rtn.trigger_kind = BotRoutineTriggerKind::Once;
    once_rtn.schedule_spec = Some("2099-01-01T09:00:00+08:00".into());
    state.edit_home_schedule(hid_a.clone(), sched_bot_id.clone(), &once_rtn);
    assert_eq!(
        state.home_schedules.form.validated_schedule().unwrap(),
        (
            BotRoutineTriggerKind::Once,
            Some("2099-01-01T09:00:00+08:00".into())
        )
    );

    // 7. Global shortcut dispatches `Cmd+1` into open schedule model picker and closes Esc in
    //    Z-order (`confirm` -> `open_popover` -> `request_home_schedule_back`).
    state.nav = PrimaryNav::Home;
    state.home_view = HomeView::Schedules;
    state.home_schedules.open_popover = Some(HomeSchedulePopover::FormAgentModel);
    state.home_schedules.model_picker_tab = "claude".into();
    let mut tx = Tx::default();
    assert!(crate::ui::handle_global_shortcut(
        &mut state,
        &KeyEvent {
            key: Key::Command('1'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        },
        &mut tx
    ));
    assert_eq!(
        state.home_schedules.form.instance_id.as_deref(),
        Some("claude")
    );
    assert_eq!(
        state.home_schedules.form.model_id.as_deref(),
        Some("claude-sonnet-4-5")
    );
    state.home_schedules.confirm = Some(HomeScheduleConfirm::DiscardEdits);
    assert!(crate::ui::handle_global_shortcut(
        &mut state,
        &KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        },
        &mut tx
    ));
    assert!(
        state.home_schedules.confirm.is_none(),
        "Escape MUST close top-most confirm dialog before underlying popover"
    );
    assert!(state.home_schedules.open_popover.is_some());

    // 8. BotListLoaded removing the edited Bot cleanly exits Edit mode (no zombie Edit state).
    state.apply_bridge_event(BridgeEvent::BotListLoaded {
        host_id: hid_a,
        result: BotListResult {
            bots: Vec::new(),
            estop: BotEstopStatus::default(),
        },
    });
    assert_eq!(state.home_schedules.mode, HomeSchedulesViewMode::List);
    assert!(state.home_schedules.open_popover.is_none());
}

#[test]
fn post_merge_qa_fixes_model_picker_composer_preservation_channel_status_and_worktree_refresh() {
    use crate::host_bridge::BridgeEvent;
    use crate::state::{BotDrawerPage, HostUiMeta, ProjectUiItem};
    use pigcode_protocol::methods::ThreadDraftOptionsResult;
    use pigcode_protocol::{
        AgentInstanceOption, AgentModelOption, BotAvatarConfig, BotChannelAuthorKind, BotChannelId,
        BotChannelMessage, BotChannelMessageId, BotChannelSendResult, BotChannelSummary,
        BotEstopStatus, BotId, BotItemId, BotItemStatus, BotItemSummary, BotListResult,
        BotPermissionLevel, BotSummary, HostEvent, HostId, HostSummary, PermissionMode, ProjectId,
        ThreadId, ThreadStatus, ThreadSummary, WorktreeId,
    };

    let mut state = DesktopState::default();
    let hid = HostId("host_qa".into());
    let pid = ProjectId("proj_qa".into());
    state.live_mode = true;
    state.local_host_id = Some(hid.clone());
    state.selected_host_id = hid.0.clone();
    state.selected_project_id = Some(pid.0.clone());
    state.home_view = HomeView::NewThread;
    state.hosts = vec![HostUiMeta {
        id: hid.0.clone(),
        name: "QA Mac".into(),
        dot: crate::ui::theme::HostDotColor::Blue,
        online: true,
        is_local: true,
        channel_label: "本机".into(),
    }];
    state.projects = vec![ProjectUiItem {
        id: pid.0.clone(),
        host_id: hid.0.clone(),
        name: "order-service".into(),
        root_path: Some("/tmp/order-service".into()),
        is_git: true,
        default_branch: Some("main".into()),
    }];
    state.store.register_host(HostSummary {
        id: hid.clone(),
        name: "QA Mac".into(),
        is_local: true,
        protocol_version: 1,
    });
    let claude_inst = AgentInstanceOption {
        driver_kind: None,
        id: "claude".into(),
        agent_id: "claude".into(),
        display_name: "Claude Code".into(),
        available: true,
        enabled: true,
        origin: None,
        version: None,
        status_message: None,
        auth_state: None,
        auth_summary: None,
        can_sign_in: false,
        can_sign_out: false,
        accent_color: None,
        preset_id: None,
        registry_id: None,
        registry_version: None,
        models: vec![
            AgentModelOption {
                id: "opencode-go/big-pickle".into(),
                display_name: "Big Pickle".into(),
                context_window: Some(200_000),
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "opencode-go/deepseek-v4.1-flash".into(),
                display_name: "DeepSeek V4.1 Flash 1017".into(),
                context_window: Some(200_000),
                efforts: Vec::new(),
                default_effort: None,
            },
        ],
        default_model_id: Some("opencode-go/big-pickle".into()),
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: false,
        supported_permission_modes: Vec::new(),
        supports_plan_mode: false,
        config_summary: None,
        version_info: None,
        usage_limits: None,
    };
    state
        .store
        .set_host_agents(&hid, vec![claude_inst.clone()], Some("claude".into()));

    // 1. Bug #4: Explicit Composer model selection must survive `DraftOptionsLoaded` (e.g. after
    //    adding/selecting a project on the same host).
    state.select_composer_agent_keep_open("claude", Some("opencode-go/deepseek-v4.1-flash".into()));
    assert!(state.draft_model_explicitly_chosen);
    assert_eq!(
        state.selected_model_id.as_deref(),
        Some("opencode-go/deepseek-v4.1-flash")
    );
    state.apply_bridge_event(BridgeEvent::DraftOptionsLoaded {
        host_id: hid.clone(),
        project_id: Some(pid.clone()),
        result: Ok(ThreadDraftOptionsResult {
            instances: vec![claude_inst],
            default_instance_id: Some("claude".into()),
            default_model_id: Some("opencode-go/big-pickle".into()),
            fallback_notice: None,
        }),
    });
    assert_eq!(
        state.selected_model_id.as_deref(),
        Some("opencode-go/deepseek-v4.1-flash"),
        "DraftOptionsLoaded must NOT clobber user's explicit model selection on the same host"
    );

    // 2. Bug #3: Friendly Bot model display name & two-pane searchable Bot model picker.
    let bid = BotId("bot_reviewer".into());
    let home_tid = ThreadId("th_bot_reviewer_home".into());
    state.store.bots_mut().set_host_bots(
        &hid,
        BotListResult {
            bots: vec![BotSummary {
                id: bid.clone(),
                host_id: hid.clone(),
                slug: "code-reviewer".into(),
                name: "代码巡检官".into(),
                title: "Rust 质量审查".into(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "claude".into(),
                default_instance_id: Some("claude".into()),
                default_model_id: Some("opencode-go/deepseek-v4.1-flash".into()),
                home_thread_id: Some(home_tid.clone()),
                permission_level: BotPermissionLevel::Workspace,
                paused: false,
                needs_you_count: 0,
                active_task_count: 0,
                main_unread: false,
                side_unread_dot: false,
                last_preview: None,
                updated_at: "2026-12-10T12:52:00Z".into(),
            }],
            estop: BotEstopStatus::default(),
        },
    );
    assert_eq!(
        state.resolve_bot_model_display_name(
            &hid,
            "claude",
            Some("claude"),
            Some("opencode-go/deepseek-v4.1-flash"),
        ),
        "DeepSeek V4.1 Flash 1017"
    );

    // 3. Bug #6: `HostEvent::ThreadChanged` with an unknown dynamic worktree records a deduplicated
    //    `WorktreeList` refresh request (cleared once `WorktreesLoaded` arrives).
    let wt_id = WorktreeId("wt_dynamic_routine_01".into());
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::ThreadChanged {
            thread: ThreadSummary {
                id: ThreadId("th_rtn_01".into()),
                host_id: hid.clone(),
                project_id: pid.clone(),
                title: "找问题".into(),
                status: ThreadStatus::Running,
                pinned: false,
                archived: false,
                unread: false,
                read_seq: 0,
                latest_seq: 1,
                default_agent_id: "claude".into(),
                default_instance_id: Some("claude".into()),
                last_agent_id: None,
                last_model_id: None,
                observed_model_id: None,
                observed_model_run_id: None,
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode: false,
                last_run_id: None,
                worktree_id: Some(wt_id.clone()),
                parent_thread_id: None,
                pending_kind: None,
                updated_at: "2026-12-10T13:05:00Z".into(),
            },
        },
    });
    assert!(
        state
            .worktree_refresh_inflight
            .contains(&(hid.clone(), pid.clone(), wt_id.clone())),
        "unknown worktree_id on ThreadChanged must enqueue WorktreeList refresh"
    );
    state.apply_bridge_event(BridgeEvent::WorktreesLoaded {
        project_id: pid.clone(),
        worktrees: Vec::new(),
    });
    assert!(
        state.worktree_refresh_inflight.is_empty(),
        "WorktreesLoaded must clear inflight refresh markers for that project"
    );

    // 4. Bug #2b & #3 UI tree verification via Rune TestRuntime:
    //    - Bot primary model picker renders searchable two-pane popover (`model-picker-search-input`)
    //      and filters to DeepSeek 1017.
    //    - Group Channel renders live working strip after `BotChannelSent`, amber pending-approval
    //      banner with `前往审批` when member has `NeedsYou`, and `bot-estop-banner` on ESTOP.
    let ch_id = BotChannelId("ch_release".into());
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotChannelChanged {
            channel: BotChannelSummary {
                id: ch_id.clone(),
                host_id: hid.clone(),
                name: "发布协同".into(),
                topic: "多 Bot 协同".into(),
                member_bot_ids: vec![bid.clone()],
                default_bot_id: Some(bid.clone()),
                needs_attention: Some(false),
                message_count: 0,
                last_message_preview: None,
                last_message_at: None,
                created_at: "2026-12-10T12:55:00Z".into(),
                updated_at: "2026-12-10T12:55:00Z".into(),
            },
            removed: false,
        },
    );
    state.nav = PrimaryNav::Bots;
    state.bots.selected_bot = Some((hid.clone(), bid.clone()));
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.bots.drawer_page = BotDrawerPage::Root;

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::default());
    rt.update(|_, tx| tx.scroll_key_to("bot-drawer-model-trigger", 40.0));
    rt.click("bot-drawer-model-trigger");
    rt.frame(1.0);
    assert!(
        rt.state.bots.model_menu_open,
        "clicking bot-drawer-model-trigger must open the primary model picker"
    );
    assert!(
        rt.find("model-picker-popover").is_some(),
        "Bot primary model picker popover must mount"
    );
    assert!(
        rt.find("model-picker-search-input").is_some(),
        "Bot primary model picker must render searchable two-pane popover"
    );
    rt.update(|s, _| {
        s.bots.model_picker_search.replace_text("1017");
    });
    rt.frame(1.0);
    assert!(
        rt.find("model-row-claude-opencode-go/deepseek-v4.1-flash")
            .is_some(),
        "search query `1017` must match DeepSeek V4.1 Flash 1017"
    );
    assert!(
        rt.find("model-row-claude-opencode-go/big-pickle").is_none(),
        "search query `1017` must filter out non-matching Big Pickle"
    );

    // Switch to Group Channel, verify live working strip, then NeedsYou amber strip + ESTOP banner.
    rt.update(|s, _| {
        s.close_all_bot_popovers();
        s.bots.selected_channel = Some((hid.clone(), ch_id.clone()));
        s.apply_bridge_event(BridgeEvent::BotChannelSent {
            host_id: hid.clone(),
            channel_id: ch_id.clone(),
            text: "@代码巡检官 请检查".into(),
            explicit_mention_bot_ids: vec![bid.clone()],
            result: Ok(BotChannelSendResult {
                message: BotChannelMessage {
                    id: BotChannelMessageId("cmsg_1".into()),
                    host_id: hid.clone(),
                    channel_id: ch_id.clone(),
                    author_kind: BotChannelAuthorKind::User,
                    author_bot_id: None,
                    author_name: "你".into(),
                    text: "@代码巡检官 请检查".into(),
                    mentioned_bot_ids: vec![bid.clone()],
                    handoff_depth: 0,
                    run_id: None,
                    dispatches: Vec::new(),
                    seq: Some(1),
                    created_at: "2026-12-10T13:00:00Z".into(),
                },
                dispatched_bot_ids: vec![bid.clone()],
                skipped_reasons: Vec::new(),
                dispatches: Vec::new(),
            }),
        });
    });
    rt.frame(1.0);
    assert!(
        rt.find("bot-channel-working-strip").is_some(),
        "Group Channel must show live working strip after dispatching a member Bot"
    );

    rt.update(|s, _| {
        s.apply_bridge_event(BridgeEvent::HostEvent {
            host_id: hid.clone(),
            event: HostEvent::BotItemChanged {
                item: BotItemSummary {
                    id: BotItemId("item_ch_1".into()),
                    host_id: hid.clone(),
                    bot_id: bid.clone(),
                    number: 1,
                    title: "需要确认工具执行".into(),
                    description: "Bash: cargo test".into(),
                    status: BotItemStatus::NeedsYou,
                    source: "channel".into(),
                    thread_id: Some(ThreadId("th_ch_1".into())),
                    question: None,
                    wait_reason: None,
                    close_note: None,
                    snoozed_until: None,
                    version: 1,
                    created_at: "2026-12-10T13:00:05Z".into(),
                    updated_at: "2026-12-10T13:00:05Z".into(),
                },
            },
        });
        s.apply_bridge_event(BridgeEvent::BotEstopUpdated {
            host_id: hid.clone(),
            estop: BotEstopStatus {
                engaged: true,
                reason: Some("桌面端手动触发急停".into()),
                updated_at: Some("2026-12-10T13:00:10Z".into()),
            },
        });
    });
    rt.frame(1.0);
    assert!(
        rt.find("bot-channel-attention-bot_reviewer").is_some(),
        "Group Channel must surface member Bot NeedsYou approval banner"
    );
    assert!(
        rt.find("bot-channel-goto-approve-bot_reviewer").is_some(),
        "Group Channel must provide one-click jump button to approve"
    );
    assert!(
        rt.find("bot-estop-banner").is_some(),
        "Group Channel must display ESTOP banner when host ESTOP is engaged"
    );
}

#[test]
fn code_review_connector_secret_clearing_backup_dedup_approval_expand_and_schedule_paste() {
    use crate::host_bridge::{BridgeCommand, HostBridge};
    use pigcode_protocol::{
        ApprovalPayload, BotBackupModel, BotConnectorConnectionState, BotConnectorId,
        BotConnectorKind, BotConnectorSummary, BotConnectorTransport, HostEvent,
        PendingRequestKind, PendingRequestView, RequestId, RunId, ThreadId,
    };

    // 1. Editing a Telegram connector and switching kind -> Webhook must explicitly clear the old
    //    `bot_token` (preventing cross-endpoint Bearer leakage).
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.nav = PrimaryNav::Bots;
    let (bridge, mut rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let existing_tg = BotConnectorSummary {
        id: BotConnectorId("conn_tg_1".into()),
        bot_id: bid.clone(),
        host_id: hid.clone(),
        kind: BotConnectorKind::Telegram,
        transport: BotConnectorTransport::Outbound,
        name: "TG".into(),
        enabled: true,
        route_token: Some("rt_1".into()),
        inbound_url: None,
        outbound_url_preview: None,
        app_id: None,
        has_app_secret: false,
        has_app_token: false,
        chat_target: None,
        allowed_senders: Vec::new(),
        group_mention_only: true,
        has_signing_secret: false,
        has_bot_token: true,
        mcp_command: None,
        mcp_args: Vec::new(),
        auto_reply: true,
        connection_state: BotConnectorConnectionState::Idle,
        connection_error: None,
        pending_pairing_count: 0,
        last_event_at: None,
        last_error: None,
        created_at: "2026-12-10T00:00:00Z".into(),
        updated_at: "2026-12-10T00:00:00Z".into(),
    };
    state.edit_bot_connector(&existing_tg);
    state
        .bots
        .connector_draft
        .set_kind(BotConnectorKind::Webhook);
    state
        .bots
        .connector_draft
        .outbound_url_edit
        .replace_text("https://hooks.example.com/x");
    state.submit_bot_connector_draft();
    let cmd = rx.try_recv().expect("expected BotConnectorUpsert");
    match cmd {
        BridgeCommand::BotConnectorUpsert { params, .. } => {
            assert_eq!(params.kind, BotConnectorKind::Webhook);
            assert!(
                params.clear_bot_token,
                "switching kind Telegram -> Webhook during edit must set clear_bot_token = true"
            );
        }
        other => panic!("unexpected command: {other:?}"),
    }

    // 2. Backup model dedup must match (agent_id, instance_id, model_id) ignoring `effort`.
    let mut detail = state
        .store
        .bots()
        .bot_detail(&hid, &bid)
        .cloned()
        .expect("bot detail");
    detail.backup_models = vec![BotBackupModel {
        agent_id: "codex".into(),
        instance_id: Some("codex".into()),
        model_id: Some("gpt-5.3-codex".into()),
        effort: Some("high".into()),
    }];
    state.store.bots_mut().set_bot_detail(&hid, detail);
    state.add_bot_backup_model(BotBackupModel {
        agent_id: "codex".into(),
        instance_id: Some("codex".into()),
        model_id: Some("gpt-5.3-codex".into()),
        effort: None,
    });
    assert_eq!(
        state
            .store
            .bots()
            .bot_detail(&hid, &bid)
            .expect("detail")
            .backup_models
            .len(),
        1,
        "backup model with same (agent, instance, model) and effort: None must not duplicate effort: Some entry"
    );

    // 3. Long interactive approval (>2,000 chars) must require explicit expansion before exposing
    //    "允许一次" (anti-truncation safeguard).
    let mut ui_state = DesktopState::default();
    ui_state.populate_sample_bots();
    ui_state.nav = PrimaryNav::Bots;
    let mut rt = Runtime::new(ui_state, view, (1360.0, 860.0), Env::default());
    let (rt_hid, rt_bid) = rt.state.bots.selected_bot.clone().expect("bot");
    let home_tid = rt
        .state
        .store
        .bots()
        .bot(&rt_hid, &rt_bid)
        .and_then(|b| b.home_thread_id.clone())
        .unwrap_or_else(|| ThreadId("th_long_appr".into()));
    let long_cmd = format!("echo {}", "x".repeat(2_500));
    rt.update(|s, _| {
        s.store.apply_event_for_host(
            &rt_hid,
            HostEvent::RequestPending {
                request: PendingRequestView {
                    id: RequestId("req_long_1".into()),
                    thread_id: home_tid.clone(),
                    run_id: RunId("run_long_1".into()),
                    kind: PendingRequestKind::Approval,
                    created_at: "2026-12-10T10:00:00Z".into(),
                    approval: Some(ApprovalPayload {
                        tool_name: "Bash".into(),
                        summary: Some("执行长脚本".into()),
                        command: Some(long_cmd),
                        input: None,
                        risk_level: Some("high".into()),
                        allows_session_grant: true,
                    }),
                    questions: None,
                },
            },
        );
    });
    rt.frame(1.0);
    assert!(
        rt.find("bot-approval-expand-req_long_1").is_some(),
        "approval payload >2,000 chars must render an expand toggle"
    );
    assert!(
        rt.find("bot-approval-once-req_long_1").is_none(),
        "approval payload >2,000 chars must withhold 允许一次 until explicitly expanded"
    );
    assert!(
        rt.find("bot-approval-deny-req_long_1").is_some(),
        "拒绝 must stay clickable even before expansion"
    );
    rt.click("bot-approval-expand-req_long_1");
    rt.frame(1.0);
    assert!(
        rt.find("bot-approval-once-req_long_1").is_some(),
        "允许一次 must become available once user expands full approval payload"
    );

    // 4. HomeView::Schedules must ignore clipboard image paste and file drops.
    let mut sched_state = DesktopState {
        nav: PrimaryNav::Home,
        home_view: crate::state::HomeView::Schedules,
        ..Default::default()
    };
    sched_state.set_composer_drop_hover(true);
    assert!(
        !sched_state.composer.image_drop_hover,
        "HomeView::Schedules must not show hidden thread composer drop hover"
    );
    sched_state.attach_dropped_files(&[std::path::PathBuf::from("/tmp/nonexistent.png")]);
    assert!(
        sched_state.composer.pending_images.is_empty(),
        "HomeView::Schedules must ignore dropped files"
    );
}

#[test]
fn bots_round2_qa_regressions_routine_interval_seconds_and_drawer_items_reviewable() {
    use crate::state::{BotDrawerPage, BotRoutineDraft, BotRoutineSchedulePreset};
    use pigcode_protocol::{
        BotItemId, BotItemQuestion, BotItemStatus, BotItemSummary, BotRoutineTriggerKind,
    };

    // 1. BotRoutineDraft emits canonical unsigned integer seconds matching Host `parse_interval_secs`.
    let mut draft = BotRoutineDraft::default();
    assert_eq!(draft.trigger_kind, BotRoutineTriggerKind::Interval);
    assert_eq!(draft.schedule_edit.text, "1800");

    draft.interval_minutes = 15;
    draft.sync_schedule_from_visual();
    assert_eq!(draft.schedule_edit.text, "900");

    draft.interval_minutes = 60;
    draft.sync_schedule_from_visual();
    assert_eq!(draft.schedule_edit.text, "3600");

    draft.schedule_preset = BotRoutineSchedulePreset::CustomCron;
    draft.sync_schedule_from_visual();
    assert_eq!(draft.trigger_kind, BotRoutineTriggerKind::Cron);
    assert_eq!(draft.schedule_edit.text, "0 9 * * 1-5");

    // 2. Bot Settings -> Items drawer renders full `question.prompt` and ALL options (never hiding 拒绝).
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let item_id = BotItemId("item_policy_r2".into());
    state.store.bots_mut().set_host_items(
        &hid,
        Some(&bid),
        vec![BotItemSummary {
            id: item_id.clone(),
            bot_id: bid.clone(),
            host_id: hid.clone(),
            number: 99,
            title: "确认工具操作 · shell".into(),
            description: String::new(),
            status: BotItemStatus::NeedsYou,
            source: "host-policy".into(),
            thread_id: None,
            question: Some(BotItemQuestion {
                prompt: "允许工具 shell：\ncargo test 2>&1".into(),
                options: vec!["仅允许本次".into(), "拒绝".into()],
                recommended_index: None,
                allow_free_text: false,
            }),
            wait_reason: None,
            snoozed_until: None,
            close_note: None,
            version: 1,
            created_at: "2026-12-10T12:00:00Z".into(),
            updated_at: "2026-12-10T12:00:00Z".into(),
        }],
    );
    state.open_bot_drawer_page(crate::state::BotDrawerPage::Root);
    state.bots.drawer_page = BotDrawerPage::Items;

    let mut rt = Runtime::new(state, view, (1366.0, 864.0), Env::default());
    rt.frame(0.0);
    assert!(
        rt.find("bot-drawer-item-prompt-item_policy_r2").is_some(),
        "Items drawer must render reviewable question.prompt before approval"
    );
    assert!(
        rt.find("bot-drawer-item-opt-item_policy_r2-0").is_some(),
        "Items drawer must render option 0 (仅允许本次)"
    );
    assert!(
        rt.find("bot-drawer-item-opt-item_policy_r2-1").is_some(),
        "Items drawer must render option 1 (拒绝)"
    );
    assert!(
        rt.find("bot-needs-you-prompt-local-item_policy_r2")
            .is_some(),
        "Inline NeedsYou card must wrap prompt in bounded scrollable container"
    );
}

#[test]
fn bots_review_fixes_bot01_to_bot10_desktop_ui_regressions() {
    use crate::bots_types::{BotPendingSendSnapshot, BotPinnedMessage, BotReplyQuote};
    use crate::host_bridge::{BridgeEvent, DesktopUiPrefs};
    use crate::state::SettingsSection;
    use crate::ui::bots::transcript::classify_bot_turn_error;
    use pigcode_protocol::methods::ThreadCompactResult;
    use pigcode_protocol::{
        BotChannelAuthorKind, BotChannelDispatch, BotChannelDispatchStatus, BotChannelId,
        BotChannelMessage, BotChannelMessageId, BotChannelMessagesResult, BotChannelSummary,
        BotCodeWorktreeMode, BotTaskState, BotTaskSummary, HostEvent, ProjectId, ProjectSummary,
        RunId, SkillRef, ThreadId,
    };

    // BOT-01: Actionable Chinese error diagnostics
    let (mcp_title, mcp_hint, mcp_nav) =
        classify_bot_turn_error("failed to load configuration: url is not supported for stdio");
    assert!(mcp_title.contains("MCP"));
    assert!(mcp_hint.is_some());
    assert!(mcp_nav.is_some());
    let (_, _, auth_nav) = classify_bot_turn_error("401 unauthorized invalid api key");
    assert!(auth_nav.is_some());
    let quota = "API Error: Request rejected (429) · Free usage limit reached.";
    let err = format!("agent protocol error (code None): {quota}");
    assert_eq!(classify_bot_turn_error(&err).0, "免费额度已用完");
    assert!(crate::ui::bots::transcript::is_repeated_api_error(
        quota, &err
    ));
    assert!(!crate::ui::bots::transcript::is_repeated_api_error(
        "partial answer",
        &err
    ));

    // BOT-02: Side-thread modal defaults (BotHome / non-Git / Git) & preserve on error
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let home_tid = state.active_bot_thread_id().expect("home tid").1;

    let non_git_pid = ProjectId("proj_plain".into());
    let git_pid = ProjectId("proj_git".into());
    state.store.set_host_projects(
        &hid,
        vec![
            ProjectSummary {
                id: non_git_pid.clone(),
                name: "PlainNotes".into(),
                root_path: Some("/tmp/plain-notes".into()),
                is_git: Some(false),
                archived_at: None,
                created_at: "2026-12-10T00:00:00Z".into(),
            },
            ProjectSummary {
                id: git_pid.clone(),
                name: "GitRepo".into(),
                root_path: Some("/tmp/git-repo".into()),
                is_git: Some(true),
                archived_at: None,
                created_at: "2026-12-10T00:00:00Z".into(),
            },
        ],
    );

    state.open_create_side_task_modal();
    assert!(state.bots.side_task_draft.open);
    assert!(state.bots.side_task_draft.project_id.is_none());
    assert!(!state.bots.side_task_draft.use_worktree);

    state.set_side_task_project(Some(non_git_pid.clone()));
    assert!(!state.side_task_project_supports_worktree(&hid, Some(&non_git_pid)));
    assert!(!state.bots.side_task_draft.use_worktree);

    if let Some(mut detail) = state.store.bots().bot_detail(&hid, &bid).cloned() {
        detail.code_task_worktree_mode = BotCodeWorktreeMode::Auto;
        state.store.bots_mut().set_bot_detail(&hid, detail);
    }
    state.set_side_task_project(Some(git_pid.clone()));
    assert!(state.side_task_project_supports_worktree(&hid, Some(&git_pid)));
    assert!(state.bots.side_task_draft.use_worktree);

    state
        .bots
        .side_task_draft
        .title_edit
        .replace_text("检查发版");
    state
        .bots
        .side_task_draft
        .prompt_edit
        .replace_text("逐项核对 checklist");
    let draft_submit_gen = state.bots.side_task_draft_gen;
    state.apply_bridge_event(BridgeEvent::BotTaskCreated {
        host_id: hid.clone(),
        bot_id: bid.clone(),
        draft_submit_gen,
        result: Err("模拟网络错误".into()),
    });
    assert!(state.bots.side_task_draft.open);
    assert_eq!(state.bots.side_task_draft.title_edit.text, "检查发版");
    assert_eq!(
        state.bots.side_task_draft.prompt_edit.text,
        "逐项核对 checklist"
    );
    state.bots.dismiss_side_task_modal();

    // BOT-03 & BOT-10: Per-thread draft isolation, UiPrefs restart roundtrip,
    // non-destructive send-failure recovery & persisted pins
    let side_tid_1 = ThreadId("th_side_iso_1".into());
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotTaskChanged {
            task: BotTaskSummary {
                thread_id: side_tid_1.clone(),
                bot_id: bid.clone(),
                host_id: hid.clone(),
                title: "侧线程 1".into(),
                state: BotTaskState::Idle,
                project_id: None,
                worktree_id: None,
                routine_id: None,
                is_archived_topic: false,
                has_conversation: Some(true),
                hold_reason: None,
                unread: false,
                updated_at: "2026-12-10T10:00:00Z".into(),
            },
        },
    );

    state.bots.chat_composer_edit.replace_text("主线程草稿");
    state.bots.reply_quote = Some(BotReplyQuote {
        message_key: "bot:m1".into(),
        author_name: "Bot".into(),
        preview: "引用预览".into(),
    });
    state.bots.composer_skills.push(SkillRef {
        id: "sk_1".into(),
        name: "lint".into(),
    });
    state.select_bot_thread(Some(side_tid_1.clone()));
    assert_eq!(state.bots.chat_composer_edit.text, "");
    assert!(state.bots.reply_quote.is_none());
    assert!(state.bots.composer_skills.is_empty());

    state.bots.chat_composer_edit.replace_text("侧线程1草稿");
    state.select_bot_thread(None);
    assert_eq!(state.bots.chat_composer_edit.text, "主线程草稿");
    assert!(state.bots.reply_quote.is_some());
    assert_eq!(state.bots.composer_skills.len(), 1);

    state.restore_failed_bot_send(BotPendingSendSnapshot {
        send_id: 9001,
        host_id: hid.clone(),
        bot_id: bid.clone(),
        thread_id: home_tid.clone(),
        raw_text: "旧失败消息".into(),
        reply_quote: None,
        skills: Vec::new(),
        images: Vec::new(),
        error: Some("离线发送失败".into()),
    });
    assert_eq!(state.bots.chat_composer_edit.text, "主线程草稿");
    assert_eq!(
        state
            .bots
            .failed_bot_sends
            .get(&(hid.clone(), bid.clone(), home_tid.clone()))
            .map(Vec::len),
        Some(1)
    );

    state.toggle_bot_pin_message(
        hid.clone(),
        home_tid.clone(),
        "bot:m_pin_1".into(),
        "Bot".into(),
        "关键决策结论".into(),
    );
    state.dismiss_bot_welcome();

    let mut restored = DesktopState::default();
    restored.populate_sample_bots();
    restored.open_bots_page();
    let mut prefs = DesktopUiPrefs::default();
    prefs.bot_chat_drafts.insert(
        format!("{}\x1f{}\x1f{}", hid.0, bid.0, home_tid.0),
        "重启前未发草稿".into(),
    );
    prefs.bot_pinned_messages.insert(
        format!("{}\x1f{}", hid.0, home_tid.0),
        vec![BotPinnedMessage {
            message_key: "bot:m_pin_1".into(),
            author_name: "Bot".into(),
            preview: "关键决策结论".into(),
        }],
    );
    prefs
        .bot_welcome_dismissed
        .push(format!("{}\x1f{}", hid.0, bid.0));
    restored.apply_ui_prefs(prefs);
    assert_eq!(restored.bots.chat_composer_edit.text, "重启前未发草稿");
    assert!(
        restored
            .bots
            .pinned_messages
            .get(&(hid.clone(), home_tid.clone()))
            .is_some_and(|list| list.len() == 1)
    );
    assert!(
        restored
            .bots
            .welcome_dismissed_bots
            .contains(&(hid.clone(), bid.clone()))
    );

    restored.jump_to_pinned_bot_message(home_tid.clone(), "bot:missing_archived_key".to_owned());
    assert!(
        restored
            .toast_message
            .as_deref()
            .is_some_and(|m| m.contains("归档") || m.contains("暂不在当前")),
        "missing pinned message must surface graceful degradation toast: {:?}",
        restored.toast_message
    );

    // Context compaction stays on the original home thread.
    state.apply_bridge_event(BridgeEvent::ThreadCompacted {
        thread_id: home_tid.clone(),
        result: ThreadCompactResult {
            compacted: false,
            mode: "noop".into(),
            summary_tokens: None,
            message: "当前上下文较短，无需压缩".into(),
        },
    });
    assert!(
        state
            .toast_message
            .as_deref()
            .is_some_and(|m| m.contains("当前上下文较短，无需压缩") && m.contains("历史记录未改动")),
        "noop compact must honestly state history is untouched: {:?}",
        state.toast_message
    );

    // BOT-05 & BOT-07: Recipient preview, duplicate names, durable dispatches,
    // retry button, and upward pagination without jump-to-bottom
    let bots = state.store.bots().bots_for_host(&hid);
    assert!(bots.len() >= 2);
    let mut dup_a = bots[0].clone();
    let mut dup_b = bots[1].clone();
    dup_a.name = "同名专员".into();
    dup_a.slug = "dup-alpha".into();
    dup_b.name = "同名专员".into();
    dup_b.slug = "dup-beta".into();
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotChanged {
            bot: dup_a.clone(),
            removed: false,
        },
    );
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotChanged {
            bot: dup_b.clone(),
            removed: false,
        },
    );
    let ch_id = BotChannelId("chn_review_01".into());
    let ch_summary = BotChannelSummary {
        id: ch_id.clone(),
        host_id: hid.clone(),
        name: "review-channel".into(),
        topic: "测试频道".into(),
        member_bot_ids: vec![dup_a.id.clone(), dup_b.id.clone()],
        default_bot_id: Some(dup_a.id.clone()),
        last_message_preview: None,
        last_message_at: None,
        needs_attention: Some(false),
        message_count: 2,
        created_at: "2026-12-10T09:00:00Z".into(),
        updated_at: "2026-12-10T09:00:00Z".into(),
    };
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotChannelChanged {
            channel: ch_summary.clone(),
            removed: false,
        },
    );
    state.select_bot_channel(hid.clone(), ch_id.clone());

    let (preview_default, is_default) =
        state.preview_channel_recipients(&ch_summary, &[dup_a.clone(), dup_b.clone()]);
    assert!(is_default);
    assert_eq!(preview_default.len(), 1);
    assert_eq!(preview_default[0].id, dup_a.id);

    state.insert_channel_mention_bot(dup_b.id.clone(), &dup_b.slug);
    let (preview_explicit, is_default_after) =
        state.preview_channel_recipients(&ch_summary, &[dup_a.clone(), dup_b.clone()]);
    assert!(!is_default_after);
    assert_eq!(preview_explicit.len(), 1);
    assert_eq!(preview_explicit[0].id, dup_b.id);

    let msg_id = BotChannelMessageId("cmsg_disp_1".into());
    state.apply_bridge_event(BridgeEvent::BotChannelMessagesLoaded {
        host_id: hid.clone(),
        channel_id: ch_id.clone(),
        before_message_id: None,
        result: Ok(BotChannelMessagesResult {
            messages: vec![BotChannelMessage {
                id: msg_id.clone(),
                channel_id: ch_id.clone(),
                host_id: hid.clone(),
                author_kind: BotChannelAuthorKind::User,
                author_bot_id: None,
                author_name: "你".into(),
                text: "@dup-beta 检查日志".into(),
                mentioned_bot_ids: vec![dup_b.id.clone()],
                handoff_depth: 0,
                run_id: None,
                dispatches: vec![BotChannelDispatch {
                    id: "disp_fail_1".into(),
                    host_id: hid.clone(),
                    channel_id: ch_id.clone(),
                    source_message_id: msg_id.clone(),
                    bot_id: dup_b.id.clone(),
                    bot_name: dup_b.name.clone(),
                    run_id: Some(RunId("run_fail_1".into())),
                    thread_id: None,
                    reply_message_id: None,
                    status: BotChannelDispatchStatus::Failed,
                    reason: Some("Agent 进程退出".into()),
                    attempt: Some(1),
                    created_at: "2026-12-10T10:00:00Z".into(),
                    updated_at: "2026-12-10T10:00:05Z".into(),
                }],
                seq: Some(2),
                created_at: "2026-12-10T10:00:00Z".into(),
            }],
            has_more: true,
            next_before_message_id: Some(msg_id.clone()),
        }),
    });
    state.apply_bridge_event(BridgeEvent::BotChannelMessagesLoaded {
        host_id: hid.clone(),
        channel_id: ch_id.clone(),
        before_message_id: Some(msg_id.clone()),
        result: Ok(BotChannelMessagesResult {
            messages: vec![BotChannelMessage {
                id: BotChannelMessageId("cmsg_older_0".into()),
                channel_id: ch_id.clone(),
                host_id: hid.clone(),
                author_kind: BotChannelAuthorKind::User,
                author_bot_id: None,
                author_name: "你".into(),
                text: "更早的一条历史消息".into(),
                mentioned_bot_ids: Vec::new(),
                handoff_depth: 0,
                run_id: None,
                dispatches: Vec::new(),
                seq: Some(1),
                created_at: "2026-12-10T09:50:00Z".into(),
            }],
            has_more: false,
            next_before_message_id: None,
        }),
    });
    assert!(!state.bots.channel_stick_bottom);
    assert_eq!(state.store.bots().channel_messages(&hid, &ch_id).len(), 2);

    let mut rt = Runtime::new(state, view, (1366.0, 864.0), Env::default());
    rt.frame(0.0);
    assert!(
        rt.find("bot-channel-recipient-preview").is_some(),
        "Group Channel must render pre-send recipient preview strip"
    );
    assert!(
        rt.find(&format!(
            "bot-channel-dispatch-retry-{}-{}",
            msg_id.0, dup_b.id.0
        ))
        .is_some(),
        "Failed Bot dispatch must render per-Bot retry button"
    );

    let row_key = format!("bot-channel-row-{}-{}", hid.0, ch_id.0);
    for (flag, visible) in [(None, true), (Some(false), false), (Some(true), true)] {
        rt.update(|s, _| {
            s.bots.filter = crate::state::BotListFilter::NeedsYou;
            let mut channel = s.store.bots().channel(&hid, &ch_id).unwrap().clone();
            channel.needs_attention = flag;
            s.store.bots_mut().apply_event(
                &hid,
                &HostEvent::BotChannelChanged {
                    channel,
                    removed: false,
                },
            );
        });
        rt.frame(0.0);
        assert_eq!(
            rt.find(&row_key).is_some(),
            visible,
            "host attention {flag:?}"
        );
    }

    // BOT-09 Desktop: Mobile pairing modal shows Relay prerequisite jump & navigates to Daemon when clicked
    rt.update(|s, _| {
        s.live_mode = true;
        s.open_settings(SettingsSection::RemoteHosts);
        s.settings.pairing_role_mobile = true;
        s.settings.relay_view = None;
        s.settings.active_pairing = None;
        s.settings.remote_host_dialog = Some(crate::state::RemoteHostDialog::ShareComputer);
    });
    rt.frame(0.0);
    assert!(
        rt.find("pairing-copy-code").is_some(),
        "Mobile pairing modal must render Relay prerequisite jump button"
    );
    rt.click("pairing-copy-code");
    rt.frame(0.0);
    assert_eq!(
        rt.state.settings.section,
        SettingsSection::Daemon,
        "Clicking Relay prerequisite CTA must jump straight to Daemon/Relay settings"
    );
}

#[test]
fn bots_pr6_p1_4_p1_5_p2_4_desktop_regressions() {
    use crate::bots_types::BotReplyQuote;
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::{
        BotChannelId, BotChannelSummary, BotId, HostEvent, RunId, SkillRef, ThreadEvent,
        ThreadEventPayload, ThreadId,
    };

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (bridge, mut rx) = HostBridge::mock_channel();
    state.host_bridge = Some(bridge);
    state.live_mode = true;
    while rx.try_recv().is_ok() {}
    let take_run_start = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>| -> u64 {
        while let Ok(cmd) = rx.try_recv() {
            if let BridgeCommand::RunStart { local_send_id, .. } = cmd {
                return local_send_id;
            }
        }
        panic!("expected BridgeCommand::RunStart");
    };
    let take_channel_send =
        |rx: &mut tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>| -> pigcode_protocol::BotChannelSendParams {
            while let Ok(cmd) = rx.try_recv() {
                if let BridgeCommand::BotChannelSend { params, .. } = cmd {
                    return params;
                }
            }
            panic!("expected BridgeCommand::BotChannelSend");
        };
    let (hid, bid) = state.bots.selected_bot.clone().expect("selected bot");
    let home_v1 = state
        .store
        .bots()
        .bot(&hid, &bid)
        .and_then(|b| b.home_thread_id.clone())
        .expect("home_v1");

    // -----------------------------------------------------------------------
    // P1-4: Per-submission tracking & multi-failure preservation
    // -----------------------------------------------------------------------
    // 1. Submit A (with quote + skill) while bridge is connected.
    state.bots.chat_composer_edit.replace_text("消息 A 待上传");
    state.bots.reply_quote = Some(BotReplyQuote {
        message_key: "m_1".into(),
        author_name: "Bot".into(),
        preview: "引用片段".into(),
    });
    state.bots.composer_skills.push(SkillRef {
        id: "sk_a".into(),
        name: "Skill A".into(),
    });
    state.send_bot_chat_message();
    let cmd_a_id = take_run_start(&mut rx);
    assert!(state.bots.pending_bot_sends.contains_key(&cmd_a_id));

    // 2. A remote device (Mobile) posts a MessageUser + RunStarted on the SAME thread:
    //    must NOT wipe out pending submission A!
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 900,
                thread_id: home_v1.clone(),
                run_id: Some(RunId("run_mobile_other".into())),
                created_at: "2026-12-11T00:00:00Z".into(),
                payload: ThreadEventPayload::MessageUser {
                    text: "手机发来的消息".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            },
        },
    });
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 901,
                thread_id: home_v1.clone(),
                run_id: Some(RunId("run_mobile_other".into())),
                created_at: "2026-12-11T00:00:01Z".into(),
                payload: ThreadEventPayload::RunStarted {
                    agent_id: Some("codex".into()),
                    instance_id: None,
                    model_id: None,
                },
            },
        },
    });
    assert!(
        state.bots.pending_bot_sends.contains_key(&cmd_a_id),
        "P1-4: other device's MessageUser/RunStarted must NOT drop pending submission A"
    );
    // Complete the other device's run so the thread is idle for sending message B next.
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 902,
                thread_id: home_v1.clone(),
                run_id: Some(RunId("run_mobile_other".into())),
                created_at: "2026-12-11T00:00:02Z".into(),
                payload: ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            },
        },
    });

    // 3. User starts typing draft B while A fails -> A is preserved in failed_bot_sends (not overwriting B!).
    state.bots.chat_composer_edit.replace_text("消息 B 新草稿");
    state.apply_bridge_event(BridgeEvent::SendFailed {
        local_id: cmd_a_id,
        error: "上传附件超时".into(),
    });
    let key_v1 = (hid.clone(), bid.clone(), home_v1.clone());
    assert_eq!(state.bots.chat_composer_edit.text, "消息 B 新草稿");
    assert_eq!(
        state.bots.failed_bot_sends.get(&key_v1).map(Vec::len),
        Some(1)
    );

    // 4. User submits B -> B is accepted (SendAccepted) while A MUST remain in failed_bot_sends!
    state.send_bot_chat_message();
    let cmd_b_id = take_run_start(&mut rx);
    assert_eq!(
        state.bots.failed_bot_sends.get(&key_v1).map(Vec::len),
        Some(1),
        "P1-4: submitting message B must NOT delete previously failed message A"
    );
    state.apply_bridge_event(BridgeEvent::SendAccepted {
        local_id: cmd_b_id,
        run_id: pigcode_protocol::RunId("test-run".into()),
    });
    assert!(!state.bots.pending_bot_sends.contains_key(&cmd_b_id));
    assert_eq!(
        state.bots.failed_bot_sends.get(&key_v1).map(Vec::len),
        Some(1)
    );

    // 5. User submits C which also fails -> BOTH A and C exist independently in failed_bot_sends!
    state
        .bots
        .chat_composer_edit
        .replace_text("消息 C 第二次失败");
    state.send_bot_chat_message();
    let cmd_c_id = take_run_start(&mut rx);
    state.apply_bridge_event(BridgeEvent::SendFailed {
        local_id: cmd_c_id,
        error: "主机离线".into(),
    });
    let failed_list = state
        .bots
        .failed_bot_sends
        .get(&key_v1)
        .expect("both A and C preserved");
    assert_eq!(failed_list.len(), 2);
    assert_eq!(failed_list[0].raw_text, "消息 A 待上传");
    assert!(failed_list[0].reply_quote.is_some());
    assert_eq!(failed_list[0].skills.len(), 1);
    assert_eq!(failed_list[1].raw_text, "消息 C 第二次失败");

    // Dismissing A leaves C intact.
    state.dismiss_failed_bot_send(hid.clone(), bid.clone(), home_v1.clone(), cmd_a_id);
    let remaining = state.bots.failed_bot_sends.get(&key_v1).expect("C remains");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].send_id, cmd_c_id);

    // -----------------------------------------------------------------------
    // P1-5: Cross-device `bot.topic.new` rebinds composer before send
    // -----------------------------------------------------------------------
    state
        .bots
        .chat_composer_edit
        .replace_text("旧话题未发草稿内容");
    state.bots.active_draft_key = Some(key_v1.clone());
    let home_v2 = ThreadId("th_remote_new_topic_v2".into());
    let mut rotated_bot = state.store.bots().bot(&hid, &bid).expect("bot").clone();
    rotated_bot.home_thread_id = Some(home_v2.clone());
    state.apply_bridge_event(BridgeEvent::HostEvent {
        host_id: hid.clone(),
        event: HostEvent::BotChanged {
            bot: rotated_bot,
            removed: false,
        },
    });
    assert_eq!(
        state.bots.chat_composer_edit.text, "",
        "P1-5: Desktop composer must switch to empty new-topic draft after remote bot.topic.new"
    );
    assert_eq!(
        state.bots.active_draft_key,
        Some((hid.clone(), bid.clone(), home_v2.clone()))
    );
    assert_eq!(
        state
            .bots
            .thread_drafts
            .get(&key_v1)
            .map(|d| d.text.as_str()),
        Some("旧话题未发草稿内容"),
        "P1-5: old draft must be saved under old topic key so it can be recovered"
    );

    // Defense-in-depth fast-submit race: if active_draft_key still pointed to an older thread when
    // Send is triggered, send_bot_chat_message MUST save & rebind instead of sending into new topic!
    while rx.try_recv().is_ok() {}
    state.bots.active_draft_key = Some(key_v1.clone());
    state.bots.chat_composer_edit.replace_text("快手误触旧草稿");
    state.send_bot_chat_message();
    while let Ok(cmd) = rx.try_recv() {
        assert!(
            !matches!(cmd, BridgeCommand::RunStart { .. }),
            "P1-5: mismatched active_draft_key must refuse sending stale draft into new topic"
        );
    }
    assert_eq!(
        state
            .bots
            .thread_drafts
            .get(&key_v1)
            .map(|d| d.text.as_str()),
        Some("快手误触旧草稿")
    );
    assert_eq!(state.bots.chat_composer_edit.text, "");

    // -----------------------------------------------------------------------
    // P2-4: Edited `@mention` drops stale picker IDs and matches Host boundaries
    // -----------------------------------------------------------------------
    let mut qa_a = state.store.bots().bot(&hid, &bid).expect("bot").clone();
    qa_a.id = BotId("bot_qa_a".into());
    qa_a.slug = "qa-alpha".into();
    qa_a.name = "QA Alpha".into();
    let mut qa_b = qa_a.clone();
    qa_b.id = BotId("bot_qa_b".into());
    qa_b.slug = "qa-beta".into();
    qa_b.name = "QA Alpha".into();
    let mut def_bot = qa_a.clone();
    def_bot.id = BotId("bot_coord".into());
    def_bot.slug = "coord".into();
    def_bot.name = "主协调".into();
    for b in [&qa_a, &qa_b, &def_bot] {
        state.store.bots_mut().apply_event(
            &hid,
            &HostEvent::BotChanged {
                bot: b.clone(),
                removed: false,
            },
        );
    }
    let ch_id = BotChannelId("chn_p2_4".into());
    let ch = BotChannelSummary {
        id: ch_id.clone(),
        host_id: hid.clone(),
        name: "P2-4点名校验".into(),
        topic: String::new(),
        member_bot_ids: vec![qa_a.id.clone(), qa_b.id.clone(), def_bot.id.clone()],
        default_bot_id: Some(def_bot.id.clone()),
        last_message_preview: None,
        last_message_at: None,
        needs_attention: Some(false),
        message_count: 0,
        created_at: "2026-12-11T00:00:00Z".into(),
        updated_at: "2026-12-11T00:00:00Z".into(),
    };
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotChannelChanged {
            channel: ch.clone(),
            removed: false,
        },
    );
    state.select_bot_channel(hid.clone(), ch_id.clone());
    let members = vec![qa_a.clone(), qa_b.clone(), def_bot.clone()];

    // Case 1: Pick `qa_b` (duplicate name "QA Alpha"), keep exact `@QA Alpha 检查` -> ONLY `qa_b`!
    state.bots.channel_explicit_mentions = vec![qa_b.id.clone()];
    state
        .bots
        .channel_composer_edit
        .replace_text("@QA Alpha 检查");
    let (preview_dup, is_def_dup) = state.preview_channel_recipients(&ch, &members);
    assert!(!is_def_dup);
    assert_eq!(preview_dup.len(), 1);
    assert_eq!(preview_dup[0].id, qa_b.id);

    // Case 2: Edit `@QA Alpha` into `@QA Alpha-别名 检查` -> boundary broken -> falls back to default coordinator!
    state
        .bots
        .channel_composer_edit
        .replace_text("@QA Alpha-别名 检查");
    let (preview_edited, is_def_edited) = state.preview_channel_recipients(&ch, &members);
    assert!(
        is_def_edited,
        "P2-4: edited `@QA Alpha-别名` must drop stale picker ID and fall back to default coordinator"
    );
    assert_eq!(preview_edited.len(), 1);
    assert_eq!(preview_edited[0].id, def_bot.id);

    // Submitting must also send empty `explicit_mention_bot_ids`!
    while rx.try_recv().is_ok() {}
    state.send_bot_channel_message();
    let sent_params = take_channel_send(&mut rx);
    assert!(
        sent_params.explicit_mention_bot_ids.is_empty(),
        "P2-4: edited `@QA Alpha-别名` must NOT send stale explicit_mention_bot_ids"
    );
    state.bots.channel_sending.clear();

    // Case 3: Move `@QA Alpha` into inline code or blockquote -> falls back to default coordinator!
    state.bots.channel_explicit_mentions = vec![qa_a.id.clone()];
    state
        .bots
        .channel_composer_edit
        .replace_text("`@QA Alpha` 和\n> @QA Alpha 仅引用");
    let (preview_masked, is_def_masked) = state.preview_channel_recipients(&ch, &members);
    assert!(
        is_def_masked,
        "P2-4: `@QA Alpha` inside inline code or blockquote must NOT trigger mention"
    );
    assert_eq!(preview_masked[0].id, def_bot.id);
}

#[test]
fn bots_pr6_p2_3_and_p2_8_onboarding_readiness_and_bot_chat_header_info() {
    use pigcode_protocol::{AgentAuthState, BotTaskState, BotTaskSummary, HostEvent, ThreadId};

    // 1. P2-8: Onboarding must NOT count an installed-but-unauthenticated CLI as ready.
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.settings.agents.truncate(1);
    let codex_unauthed = state
        .settings
        .agents
        .first_mut()
        .expect("sample agent item");
    codex_unauthed.id = "codex".into();
    codex_unauthed.agent_id = "codex".into();
    codex_unauthed.name = "Codex".into();
    codex_unauthed.installed = true;
    codex_unauthed.enabled = true;
    codex_unauthed.auth_state = Some(AgentAuthState::Unauthenticated);
    state.onboarding.open = true;
    state.onboarding.step = crate::state::OnboardingStep::SetupAgent;

    let theme = crate::ui::theme::PigcodeTheme::build_with_appearance(
        false,
        state.accent,
        &state.appearance,
    );
    let (_, row_status, _, is_ready, is_needs_auth, _) =
        crate::ui::onboarding::classify_onboarding_agent_status(&state.settings.agents[0], &theme);
    assert_eq!(row_status, "待认证");
    assert!(!is_ready);
    assert!(is_needs_auth);
    let summary =
        crate::ui::onboarding::onboarding_agent_summary_text(&state.settings.agents, &theme);
    assert!(
        summary.contains("待认证") && !summary.contains("随时可开启会话"),
        "P2-8: unauthenticated CLI must NOT be counted as ready to start sessions: {summary}"
    );

    let mut rt = Runtime::new(state, view, (1366.0, 864.0), Env::default());
    rt.frame(0.0);
    assert!(rt.find("onboarding-agent-row-codex").is_some());

    // 2. P2-8 & P2-3: Bot chat header exposes active model chip & working scope chip, and archived
    //    popover separates `历史主话题` from `已归档侧线程`.
    rt.update(|s, _| {
        s.onboarding.open = false;
        s.open_bots_page();
        let (hid, bid) = s.bots.selected_bot.clone().expect("selected bot");
        s.store.bots_mut().apply_event(
            &hid,
            &HostEvent::BotTaskChanged {
                task: BotTaskSummary {
                    thread_id: ThreadId("th_archived_main_topic_1".into()),
                    bot_id: bid,
                    host_id: hid.clone(),
                    title: "历史话题 · 上周排查".into(),
                    state: BotTaskState::Archived,
                    hold_reason: None,
                    project_id: None,
                    worktree_id: None,
                    routine_id: None,
                    is_archived_topic: true,
                    has_conversation: Some(true),
                    unread: false,
                    updated_at: "2026-12-11T00:00:00Z".into(),
                },
            },
        );
    });
    rt.frame(0.0);
    assert!(
        rt.find("bot-chat-model-chip").is_some(),
        "P2-8: Bot chat header must render active model chip"
    );
    assert!(
        rt.find("bot-chat-scope-chip").is_none(),
        "workspace paths belong in the file tool"
    );
    rt.click("bot-workbench-toggle");
    rt.click("bot-wb-launch-topics");
    rt.frame(0.0);
    assert!(
        rt.find("bot-topic-th_archived_main_topic_1").is_some(),
        "P2-3: archived main topic must appear in the topics panel"
    );
}

#[test]
fn p1_4_empty_composer_first_failure_preserved_independently_and_stale_retry_id_is_noop() {
    use crate::bots_types::BotReplyQuote;
    use crate::composer::ComposerImageDraft;
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::SkillRef;
    use std::sync::Arc;

    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    state.host_bridge = Some(bridge);
    state.live_mode = true;
    while rx.try_recv().is_ok() {}

    let (hid, bid) = state.bots.selected_bot.clone().expect("bot selected");
    let (_, home_tid) = state.active_bot_thread_id().expect("home thread");
    let key = (hid.clone(), bid.clone(), home_tid.clone());

    let take_run_start = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>| loop {
        match rx.try_recv().expect("expected BridgeCommand::RunStart") {
            BridgeCommand::RunStart {
                local_send_id,
                text,
                images,
                skill_refs,
                ..
            } => return (local_send_id, text, images, skill_refs),
            _ => continue,
        }
    };

    // 1. Composer starts empty. Send A with image + skill + reply quote, then A fails while
    //    composer is empty!
    state
        .bots
        .chat_composer_edit
        .replace_text("消息 A 原始正文");
    state.bots.reply_quote = Some(BotReplyQuote {
        message_key: "bot:m_q_1".into(),
        author_name: "Bot".into(),
        preview: "原引用内容".into(),
    });
    state.bots.composer_skills.push(SkillRef {
        id: "skill_review".into(),
        name: "code-review".into(),
    });
    state.bots.composer_images.push(ComposerImageDraft {
        local_id: 42,
        file_name: "error.png".into(),
        mime_type: "image/png".into(),
        bytes: Arc::from(vec![137u8, 80, 78, 71].into_boxed_slice()),
        width: Some(16),
        height: Some(16),
        size_bytes: 4,
    });
    state.send_bot_chat_message();
    let (id_a, _, _, _) = take_run_start(&mut rx);
    assert!(state.bots.chat_composer_edit.text.is_empty());

    state.apply_bridge_event(BridgeEvent::SendFailed {
        local_id: id_a,
        error: "主机短暂断连".into(),
    });
    // Even though composer was empty (and pre-filled), A MUST ALSO be preserved independently!
    let list_after_a = state
        .bots
        .failed_bot_sends
        .get(&key)
        .expect("A preserved independently in failed_bot_sends");
    assert_eq!(list_after_a.len(), 1);
    assert_eq!(list_after_a[0].send_id, id_a);
    assert_eq!(list_after_a[0].images.len(), 1);
    assert_eq!(list_after_a[0].skills.len(), 1);
    assert!(list_after_a[0].reply_quote.is_some());

    // 2. User edits composer into B (clearing A's attachments/quote/skills) and sends B!
    state
        .bots
        .chat_composer_edit
        .replace_text("消息 B 替换发送");
    state.bots.reply_quote = None;
    state.bots.composer_skills.clear();
    state.bots.composer_images.clear();
    state.send_bot_chat_message();
    let (id_b, text_b, _, _) = take_run_start(&mut rx);
    assert_eq!(text_b, "消息 B 替换发送");
    state.apply_bridge_event(BridgeEvent::SendAccepted {
        local_id: id_b,
        run_id: pigcode_protocol::RunId("test-run".into()),
    });

    // A MUST still remain independently recoverable with its full payload!
    let list_after_b = state
        .bots
        .failed_bot_sends
        .get(&key)
        .expect("A still preserved after sending B");
    assert_eq!(list_after_b.len(), 1);
    assert_eq!(list_after_b[0].send_id, id_a);
    assert_eq!(list_after_b[0].raw_text, "消息 A 原始正文");
    assert_eq!(list_after_b[0].images.len(), 1);
    assert_eq!(list_after_b[0].skills.len(), 1);
    assert!(list_after_b[0].reply_quote.is_some());

    // 3. Another message C also fails so list has [A, C].
    state.bots.chat_composer_edit.replace_text("消息 C 失败");
    state.send_bot_chat_message();
    let (id_c, _, _, _) = take_run_start(&mut rx);
    state.apply_bridge_event(BridgeEvent::SendFailed {
        local_id: id_c,
        error: "超时".into(),
    });
    assert_eq!(state.bots.failed_bot_sends.get(&key).map(Vec::len), Some(2));

    // 4. Retry A by exact `id_a` -> dispatches A with its exact image, skill, and reply quote!
    state.retry_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), id_a);
    let (_retry_a_id, retry_a_text, retry_a_imgs, retry_a_skills) = take_run_start(&mut rx);
    assert!(retry_a_text.contains("消息 A 原始正文"));
    assert!(retry_a_text.contains("原引用内容"));
    assert_eq!(retry_a_imgs.len(), 1);
    assert_eq!(retry_a_skills.len(), 1);
    assert_eq!(retry_a_skills[0].id, "skill_review");

    // Only C remains now.
    let list_after_retry_a = state.bots.failed_bot_sends.get(&key).expect("C remains");
    assert_eq!(list_after_retry_a.len(), 1);
    assert_eq!(list_after_retry_a[0].send_id, id_c);

    // 5. Clicking stale `id_a` AGAIN (or bogus ID 0 / 999999) MUST be a strict no-op and NEVER
    //    accidentally dispatch C (list[0])!
    while rx.try_recv().is_ok() {}
    state.retry_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), id_a);
    state.retry_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), 0);
    state.retry_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), 999_999);
    assert!(
        rx.try_recv().is_err(),
        "P1-4: stale or invalid send_id MUST NOT dispatch another failed item"
    );
    assert_eq!(
        state.bots.failed_bot_sends.get(&key).map(Vec::len),
        Some(1),
        "P1-4: C must remain untouched after stale retry clicks"
    );

    // 6. Dismiss C by exact `id_c` clears it cleanly.
    state.dismiss_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), id_c);
    assert!(!state.bots.failed_bot_sends.contains_key(&key));

    // An untouched recovery draft is consumed by retry and dismissal alike.
    for retry in [true, false] {
        state.bots.chat_composer_edit.replace_text("待恢复正文");
        state.send_bot_chat_message();
        let (id, _, _, _) = take_run_start(&mut rx);
        state.apply_bridge_event(BridgeEvent::SendFailed {
            local_id: id,
            error: "测试断连".into(),
        });
        assert_eq!(state.bots.chat_composer_edit.text, "待恢复正文");
        if retry {
            state.retry_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), id);
            let (_, text, _, _) = take_run_start(&mut rx);
            assert_eq!(text, "待恢复正文");
        } else {
            state.dismiss_failed_bot_send(hid.clone(), bid.clone(), home_tid.clone(), id);
        }
        assert!(state.bots.chat_composer_edit.text.is_empty());
        assert!(!state.bots.failed_bot_sends.contains_key(&key));
    }

    state.bots.chat_composer_edit.replace_text("失败项 A");
    state.send_bot_chat_message();
    let (id, _, _, _) = take_run_start(&mut rx);
    state.apply_bridge_event(BridgeEvent::SendFailed {
        local_id: id,
        error: "测试断连".into(),
    });
    state.bots.chat_composer_edit.replace_text("用户修改的 B");
    state.dismiss_failed_bot_send(hid, bid, home_tid, id);
    assert_eq!(state.bots.chat_composer_edit.text, "用户修改的 B");
}

#[test]
fn p2_5_bot_chat_header_distinguishes_no_session_starting_fallback_and_completed_models() {
    use crate::ui::bots::chat::resolve_bot_header_model_display;
    use pigcode_protocol::{
        HostEvent, ProjectId, RunId, ThreadEvent, ThreadEventPayload, ThreadStatus, ThreadSummary,
    };

    let mut state = DesktopState::default();
    state.populate_sample_bots();
    state.open_bots_page();
    let (hid, bid) = state.bots.selected_bot.clone().expect("bot selected");
    let (_, home_tid) = state.active_bot_thread_id().expect("home thread");
    // Give the Bot an explicit configured default model.
    let mut bot = state.store.bots().bot(&hid, &bid).expect("bot").clone();
    bot.default_model_id = Some("claude-opus-4-6".into());
    state.store.bots_mut().apply_event(
        &hid,
        &HostEvent::BotChanged {
            bot: bot.clone(),
            removed: false,
        },
    );
    // Start with clean no-session state (remove any sample thread/timeline).
    let make_thread = |status: ThreadStatus,
                       last_run_id: Option<RunId>,
                       last_model_id: Option<&str>,
                       observed_model_id: Option<&str>,
                       observed_model_run_id: Option<RunId>| ThreadSummary {
        id: home_tid.clone(),
        host_id: hid.clone(),
        project_id: ProjectId("proj_home".into()),
        parent_thread_id: None,
        title: "主对话".into(),
        status,
        pinned: false,
        archived: false,
        unread: false,
        read_seq: 0,
        latest_seq: 0,
        default_agent_id: bot.default_agent_id.clone(),
        default_instance_id: bot.default_instance_id.clone(),
        last_agent_id: None,
        last_model_id: last_model_id.map(ToOwned::to_owned),
        observed_model_id: observed_model_id.map(ToOwned::to_owned),
        observed_model_run_id,
        permission_mode: pigcode_protocol::PermissionMode::ApprovalRequired,
        plan_mode: false,
        last_run_id,
        worktree_id: None,
        pending_kind: None,
        updated_at: "2026-12-11T00:00:00Z".into(),
    };

    // 1. No session: must explicitly label `默认模型 · ...` (NOT `执行模型`).
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadChanged {
            thread: make_thread(ThreadStatus::Idle, None, None, None, None),
        },
    );
    state.store.timeline_mut(&home_tid).events.clear();
    let d1 = resolve_bot_header_model_display(&state, &bot);
    assert!(
        d1.help.contains("默认配置模型"),
        "no-session must label default model explicitly, got: {}",
        d1.label
    );
    assert!(d1.help.contains("尚未执行"));

    // 2. New turn starting (`RunStarted` planned `claude-opus-4-6`, Adapter not yet reported):
    //    must show `启动模型 · ...` (NOT `执行模型`).
    let run1 = RunId("run_p2_5_1".into());
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadChanged {
            thread: make_thread(
                ThreadStatus::Running,
                Some(run1.clone()),
                Some("claude-opus-4-6"),
                None,
                None,
            ),
        },
    );
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 1,
                thread_id: home_tid.clone(),
                run_id: Some(run1.clone()),
                created_at: "2026-12-11T00:01:00Z".into(),
                payload: ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: None,
                    model_id: Some("claude-opus-4-6".into()),
                },
            },
        },
    );
    let d2 = resolve_bot_header_model_display(&state, &bot);
    assert!(
        d2.help.contains("启动计划模型"),
        "starting turn before adapter confirmation must label planned start model, got: {}",
        d2.label
    );
    assert!(d2.help.contains("等待 Agent 返回实际执行模型"));

    // 3. Runtime fallback: Adapter reports actual executed model `claude-sonnet-4-6` for `run1`!
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadChanged {
            thread: make_thread(
                ThreadStatus::Running,
                Some(run1.clone()),
                Some("claude-sonnet-4-6"),
                Some("claude-sonnet-4-6"),
                Some(run1.clone()),
            ),
        },
    );
    let d3 = resolve_bot_header_model_display(&state, &bot);
    assert!(
        d3.help.contains("实际执行模型"),
        "adapter-confirmed model must label actual execution model, got: {}",
        d3.label
    );
    assert!(
        d3.label.contains("sonnet") || d3.label.contains("Sonnet"),
        "fallback model must be shown in header label, got: {}",
        d3.label
    );
    assert!(
        d3.help.contains("已回退"),
        "fallback tooltip must note runtime fallback from planned model, got: {}",
        d3.help
    );

    // 4. Completed run: retains `执行模型 · ...` for `run1` after `RunCompleted`.
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 2,
                thread_id: home_tid.clone(),
                run_id: Some(run1.clone()),
                created_at: "2026-12-11T00:01:10Z".into(),
                payload: ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            },
        },
    );
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadChanged {
            thread: make_thread(
                ThreadStatus::Completed,
                Some(run1.clone()),
                Some("claude-sonnet-4-6"),
                Some("claude-sonnet-4-6"),
                Some(run1.clone()),
            ),
        },
    );
    let d4 = resolve_bot_header_model_display(&state, &bot);
    assert!(
        d4.help.contains("实际执行模型"),
        "completed run with adapter-reported model must display actual executed model, got: {}",
        d4.label
    );

    let planned = "opencode-go/deepseek-v4.1-flash";
    if let ThreadEventPayload::RunStarted { model_id, .. } =
        &mut state.store.timeline_mut(&home_tid).events[0].payload
    {
        *model_id = Some(planned.into());
    }
    for (reported, fallback) in [
        ("deepseek-v4.1-flash", false),
        ("deepseek-v4.1-flash-free", true),
        ("other/deepseek-v4.1-flash", true),
    ] {
        state.store.apply_event_for_host(
            &hid,
            HostEvent::ThreadChanged {
                thread: make_thread(
                    ThreadStatus::Completed,
                    Some(run1.clone()),
                    Some(reported),
                    Some(reported),
                    Some(run1.clone()),
                ),
            },
        );
        let display = resolve_bot_header_model_display(&state, &bot);
        assert_eq!(
            display.help.contains("已回退"),
            fallback,
            "{reported}: {}",
            display.help
        );
    }

    // 4b. Subsequent new turn `run2` starts on native default (`model_id: None`) while
    //     `observed_model_run_id` is still stale `run1`: must NOT falsely display `run1`'s model!
    let run2 = RunId("run_p2_5_2".into());
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadChanged {
            thread: make_thread(
                ThreadStatus::Running,
                Some(run2.clone()),
                Some("claude-sonnet-4-6"),
                Some("claude-sonnet-4-6"),
                Some(run1),
            ),
        },
    );
    state.store.apply_event_for_host(
        &hid,
        HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 3,
                thread_id: home_tid.clone(),
                run_id: Some(run2),
                created_at: "2026-12-11T00:02:00Z".into(),
                payload: ThreadEventPayload::RunStarted {
                    agent_id: Some("claude".into()),
                    instance_id: None,
                    model_id: None,
                },
            },
        },
    );
    let d4b = resolve_bot_header_model_display(&state, &bot);
    assert!(
        d4b.help.contains("默认配置模型"),
        "new native-default turn must NOT attribute previous run's observed model, got: {}",
        d4b.label
    );
}

#[test]
fn opening_the_same_assistant_draft_twice_keeps_its_identity_and_submission() {
    let mut s = DesktopState::default();
    s.open_bots_page();
    s.open_create_bot_modal();
    s.bots.create_draft.name_edit.replace_text("保留名称");
    s.bots.create_draft.desc_edit.replace_text("保留职责");
    s.bots.create_draft.avatar_emoji = Some("⚡".into());
    let gen_before = s.bots.create_draft_gen;
    let request = s.bots.create_draft.request_id;
    for submitting in [false, true] {
        s.bots.create_draft.submitting = submitting;
        s.open_create_bot_modal();
        assert_eq!(s.bots.create_draft.name_edit.text, "保留名称");
        assert_eq!(s.bots.create_draft.desc_edit.text, "保留职责");
        assert_eq!(s.bots.create_draft.avatar_emoji.as_deref(), Some("⚡"));
        assert_eq!(s.bots.create_draft.submitting, submitting);
        assert_eq!(s.bots.create_draft.request_id, request);
        assert_eq!(s.bots.create_draft_gen, gen_before);
    }
    s.bots.dismiss_create_bot_modal();
    s.open_create_bot_modal();
    assert_ne!(s.bots.create_draft.request_id, request);
    assert!(s.bots.create_draft.name_edit.text.is_empty());
}

#[test]
fn new_assistant_without_models_keeps_the_fix_in_view_in_small_windows() {
    let mut s = DesktopState::new_live();
    s.open_bots_page();
    s.open_create_bot_modal();
    s.appearance.ui_font_size = 18;
    let mut rt = Runtime::new(s, view, (960., 620.), Env::default());
    for _ in 0..4 {
        rt.frame(0.1);
    }
    rt.settle_all();
    rt.frame(0.);
    let (submit, _) = rt.presented("bot-create-submit-btn").unwrap();
    let (settings, _) = rt.presented("bot-create-agent-settings-btn").unwrap();
    assert!(
        (submit[1] - settings[1]).abs() < 2.0,
        "fix should stay beside submit: {submit:?} {settings:?}"
    );
    assert!(settings[1] + settings[3] < 620. && settings[0] + settings[2] < submit[0]);
    assert!(rt.find("bots-empty-create-btn").is_none());
}
