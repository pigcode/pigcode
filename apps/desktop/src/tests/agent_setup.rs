use crate::state::{AddAgentWizardStep, DesktopState, MultiInstanceProvider};

#[test]
fn first_selection_and_back_never_create_an_instance_and_ids_remain_visible() {
    let mut state = DesktopState::default();
    state
        .settings
        .agents
        .retain(|a| matches!(a.id.as_str(), "codex" | "claude"));
    state.open_add_agent_wizard();
    assert_eq!(
        state.settings.new_instance_draft.provider,
        MultiInstanceProvider::Codex
    );
    state.wizard_confirm_agent_type();
    assert_eq!(
        state.settings.new_instance_draft.instance_id_edit.text,
        "codex_2"
    );
    state.wizard_go_to_step(AddAgentWizardStep::SelectType);
    state.select_new_instance_provider(MultiInstanceProvider::OpenCode);
    state.wizard_confirm_agent_type();
    assert!(state.settings.add_agent_wizard.open);
    assert_eq!(
        state.settings.add_agent_wizard.step,
        AddAgentWizardStep::Identity
    );
    assert_eq!(
        state.settings.new_instance_draft.instance_id_edit.text,
        "opencode"
    );
    state.close_add_agent_wizard();
    assert_eq!(state.settings.agents.len(), 2);
}

#[test]
fn host_catalog_preserves_edited_id_and_create_waits_for_its_own_receipt() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::{
        HostId,
        methods::{AgentCatalogResult, AgentDriver, AgentMutationResult},
    };
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut s = DesktopState::new_live();
    s.settings.active_host_id = "lab".into();
    s.attach_host_bridge(bridge);
    s.open_add_agent_wizard();
    let BridgeCommand::AgentCatalog {
        host_id,
        request_id,
    } = rx.try_recv().unwrap()
    else {
        panic!("expected catalog")
    };
    assert_eq!(host_id.0, "lab");
    s.apply_bridge_event(BridgeEvent::AgentCatalogLoaded {
        host_id: host_id.clone(),
        request_id,
        result: Ok(Some(AgentCatalogResult {
            references: Vec::new(),
            unsupported_instance_ids: Vec::new(),
            supports_project_availability: true,
            version: 1,
            drivers: AgentDriver::ALL
                .into_iter()
                .map(AgentDriver::info)
                .collect(),
            reserved_instance_ids: vec!["codex".into(), "claude".into(), "opencode".into()],
        })),
    });
    s.select_new_instance_provider(MultiInstanceProvider::OpenCode);
    s.wizard_confirm_agent_type();
    assert_eq!(
        s.settings.new_instance_draft.instance_id_edit.text,
        "opencode_2"
    );
    s.settings
        .new_instance_draft
        .display_name_edit
        .replace_text("Work");
    s.sync_agent_identity();
    assert_eq!(
        s.settings.new_instance_draft.instance_id_edit.text,
        "opencode_work"
    );
    s.settings.new_instance_draft.custom_id_edited = true;
    s.settings
        .new_instance_draft
        .instance_id_edit
        .replace_text("My_WORK");
    s.settings
        .new_instance_draft
        .display_name_edit
        .replace_text("研发");
    s.sync_agent_identity();
    assert_eq!(
        s.settings.new_instance_draft.instance_id_edit.text,
        "My_WORK"
    );
    s.wizard_go_to_step(AddAgentWizardStep::SelectType);
    s.select_new_instance_provider(MultiInstanceProvider::Codex);
    s.wizard_confirm_agent_type();
    assert_eq!(
        s.settings.new_instance_draft.instance_id_edit.text,
        "codex_2"
    );
    s.wizard_go_to_step(AddAgentWizardStep::SelectType);
    s.select_new_instance_provider(MultiInstanceProvider::OpenCode);
    s.wizard_confirm_agent_type();
    s.wizard_advance_from_identity();
    s.save_new_agent_instance_with_auth(false);
    s.save_new_agent_instance_with_auth(false);
    let BridgeCommand::AgentCreate {
        host_id: target,
        params,
    } = rx.try_recv().unwrap()
    else {
        panic!("expected create")
    };
    assert!(rx.try_recv().is_err());
    assert_eq!(target, host_id);
    assert_eq!(params.instance_id, "My_WORK");
    assert_eq!(params.driver_kind, "opencode");
    assert_eq!(params.display_name.as_deref(), Some("研发"));
    assert!(params.config.get("presetId").is_none());
    assert!(s.settings.add_agent_wizard.open);
    s.apply_bridge_event(BridgeEvent::AgentCreated {
        host_id: HostId("elsewhere".into()),
        command_id: params.command_id.clone(),
        result: Ok(AgentMutationResult {
            instance_id: "My_WORK".into(),
            visible: true,
        }),
    });
    assert!(s.settings.add_agent_wizard.awaiting_creation);
    s.apply_bridge_event(BridgeEvent::AgentCreated {
        host_id: target.clone(),
        command_id: params.command_id.clone(),
        result: Err("连接中断".into()),
    });
    assert_eq!(s.settings.new_instance_draft.display_name_edit.text, "研发");
    assert!(s.settings.add_agent_wizard.open);
    assert!(!s.settings.add_agent_wizard.awaiting_creation);
    s.save_new_agent_instance_with_auth(false);
    let BridgeCommand::AgentCreate { params: retry, .. } = rx.try_recv().unwrap() else {
        panic!("expected retry")
    };
    assert_eq!(retry.command_id, params.command_id);
    s.apply_bridge_event(BridgeEvent::AgentCreated {
        host_id: target,
        command_id: params.command_id,
        result: Ok(AgentMutationResult {
            instance_id: "My_WORK".into(),
            visible: true,
        }),
    });
    assert!(!s.settings.add_agent_wizard.open);
    assert_eq!(
        s.settings.pending_select_agent_id.as_deref(),
        Some("My_WORK")
    );
}

#[test]
fn add_dialog_shows_featured_before_extensions_and_keeps_the_identity_step() {
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    state.open_settings(crate::state::SettingsSection::Agents);
    state.open_add_agent_wizard();
    let mut ui = Runtime::new(state, crate::view, (960., 620.), Env::new(false, 1.));
    ui.frame(0.);
    ui.settle_all();
    let tap = |r: &mut Runtime<DesktopState>, key: &str| {
        let (x, y) = r.find(key).unwrap_or_else(|| panic!("missing {key}"));
        r.pointer_down(x, y);
        r.pointer_up(x, y);
        r.frame(0.1);
        r.settle_all();
        r.frame(0.);
    };
    for id in [
        "codex",
        "claude",
        "cursor",
        "opencode",
        "antigravity",
        "muse",
        "pi",
    ] {
        assert!(
            ui.find(&format!("new-instance-provider-{id}")).is_some(),
            "{id}"
        );
    }
    assert!(ui.find("new-instance-provider-kiro").is_none());
    assert!(ui.find("wizard-login-codex").is_some());
    tap(&mut ui, "wizard-managed-codex");
    assert!(ui.find("wizard-account-name").is_some() && ui.find("wizard-account-create").is_some());
    tap(&mut ui, "wizard-back-btn");
    assert!(ui.find("wizard-account-name").is_none());
    assert!(ui.find("wizard-breadcrumb").is_some());
    tap(&mut ui, "wizard-more-sources-toggle");
    assert!(ui.find("new-instance-provider-kiro").is_some());
    assert!(ui.find("new-instance-provider-fx").is_some());
    assert!(ui.find("new-instance-provider-opencode").is_some());
    tap(&mut ui, "new-instance-provider-opencode");
    tap(&mut ui, "wizard-next-btn");
    assert!(ui.find("wizard-custom-id-input").is_some());
    tap(&mut ui, "wizard-next-btn");
    assert_eq!(
        ui.state.settings.add_agent_wizard.step,
        AddAgentWizardStep::AuthConfig
    );
}

#[test]
fn enterprise_setup_requires_project_and_local_acp_does_not_interpret_arguments() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::methods::{AgentCatalogResult, AgentDriver};
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut s = DesktopState::new_live();
    s.settings.active_host_id = "lab".into();
    s.attach_host_bridge(bridge);
    let open = |state: &mut DesktopState,
                rx: &mut tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>| {
        state.open_add_agent_wizard();
        let BridgeCommand::AgentCatalog {
            host_id,
            request_id,
        } = rx.try_recv().unwrap()
        else {
            panic!("expected catalog")
        };
        state.apply_bridge_event(BridgeEvent::AgentCatalogLoaded {
            host_id,
            request_id,
            result: Ok(Some(AgentCatalogResult {
                references: Vec::new(),
                unsupported_instance_ids: Vec::new(),
                supports_project_availability: true,
                version: 1,
                drivers: AgentDriver::ALL
                    .into_iter()
                    .map(AgentDriver::info)
                    .collect(),
                reserved_instance_ids: vec!["codex".into(), "claude".into()],
            })),
        });
    };
    open(&mut s, &mut rx);
    s.select_new_instance_provider(MultiInstanceProvider::Antigravity);
    s.wizard_confirm_agent_type();
    s.wizard_advance_from_identity();
    s.settings.new_instance_draft.antigravity_auth_mode =
        crate::state::AntigravityAuthMode::from_method_id(Some("oauth-business"));
    s.save_new_agent_instance_with_auth(true);
    assert!(rx.try_recv().is_err(), "project must be supplied");
    s.settings
        .new_instance_draft
        .gcp_project_edit
        .replace_text("my-project");
    s.settings
        .new_instance_draft
        .gcp_location_edit
        .replace_text("us-central1");
    s.save_new_agent_instance_with_auth(true);
    let BridgeCommand::AgentCreate { params, .. } = rx.try_recv().unwrap() else {
        panic!("expected create")
    };
    assert_eq!(params.config["authMethodId"], "oauth-business");
    assert_eq!(params.config["gcpProject"], "my-project");
    assert_eq!(params.config["gcpLocation"], "us-central1");
    s.close_add_agent_wizard();
    open(&mut s, &mut rx);
    s.settings.custom_acp.command_edit.replace_text("mycli");
    s.settings.custom_acp.env_rows = vec![
        crate::state::SecretKvRow::new(7, "vendor_Api_Key", "  保留空格  ", false, false),
        crate::state::SecretKvRow::new(8, "MAX_TOKENS", "4096", false, false),
    ];
    s.settings.agent_setup.local_args = ["arg one", "", "'two'", "a\\b"]
        .into_iter()
        .map(rune::TextEdit::new)
        .collect();
    s.wizard_confirm_local_acp();
    s.wizard_advance_from_identity();
    let BridgeCommand::AgentCreate { params, .. } = rx.try_recv().unwrap() else {
        panic!("expected local create")
    };
    assert_eq!(params.source.kind, "local");
    assert_eq!(
        params.config["env"],
        serde_json::json!({"MAX_TOKENS":"4096"})
    );
    assert_eq!(
        params.config["secretEnv"],
        serde_json::json!({"vendor_Api_Key":"  保留空格  "})
    );
    assert_eq!(
        params.config["launchArgs"],
        serde_json::json!(["arg one", "", "'two'", "a\\b"])
    );
}

#[test]
fn welcome_recommends_antigravity_without_activating_it() {
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    state
        .settings
        .agents
        .retain(|row| matches!(row.id.as_str(), "claude" | "codex"));
    state.open_onboarding_modal();
    state.onboarding_next();
    let mut ui = Runtime::new(state, crate::view, (960., 620.), Env::new(false, 1.));
    ui.frame(0.);
    ui.settle_all();
    assert!(ui.find("onboarding-setup-antigravity").is_some());
    assert_eq!(ui.state.settings.agents.len(), 2);
    let (x, y) = ui.find("onboarding-setup-antigravity").unwrap();
    ui.pointer_down(x, y);
    ui.pointer_up(x, y);
    ui.frame(0.2);
    ui.settle_all();
    assert!(ui.state.settings.add_agent_wizard.open);
    assert_eq!(
        ui.state.settings.new_instance_draft.provider,
        MultiInstanceProvider::Antigravity
    );
    assert_eq!(
        ui.state.settings.add_agent_wizard.step,
        AddAgentWizardStep::Identity
    );
}

#[test]
fn editing_an_acp_display_name_keeps_every_literal_argument() {
    use crate::host_bridge::{BridgeCommand, HostBridge};
    use crate::state::AgentConfigItem;
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut state = DesktopState::new_live();
    state.attach_host_bridge(bridge);
    let args: Vec<String> = ["--name", "a b", "", "'quotes'", "\\server path\\sh", "a\"b"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    state.settings.agents.push(AgentConfigItem {
        id: "team".into(),
        agent_id: "acp".into(),
        driver_kind: Some("acpRegistry".into()),
        name: "Team".into(),
        config_summary: Some(pigcode_protocol::AgentConfigSummary {
            command: Some("my-cli".into()),
            args: args.clone(),
            ..Default::default()
        }),
        ..Default::default()
    });
    state.sync_agent_detail_from_item("team", true);
    state
        .settings
        .agent_detail
        .display_name_edit
        .replace_text("研发");
    state.save_agent_launch_config();
    let BridgeCommand::AgentConfigure { config, .. } = rx.try_recv().unwrap() else {
        panic!("expected configuration")
    };
    assert_eq!(config["launchArgs"], serde_json::json!(args));
    assert!(config.get("configDir").is_none());
}

#[test]
fn managed_chatgpt_is_an_explicit_independent_account_and_retries_the_same_create() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::methods::{AgentCatalogResult, AgentDriver, AgentMutationResult};
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut s = DesktopState::new_live();
    s.settings.active_host_id = "lab".into();
    s.attach_host_bridge(bridge);
    s.open_add_agent_wizard();
    let BridgeCommand::AgentCatalog {
        host_id,
        request_id,
    } = rx.try_recv().unwrap()
    else {
        panic!()
    };
    s.apply_bridge_event(BridgeEvent::AgentCatalogLoaded {
        host_id: host_id.clone(),
        request_id,
        result: Ok(Some(AgentCatalogResult {
            references: Vec::new(),
            unsupported_instance_ids: Vec::new(),
            supports_project_availability: true,
            version: 1,
            drivers: AgentDriver::ALL
                .into_iter()
                .map(AgentDriver::info)
                .collect(),
            reserved_instance_ids: vec!["codex".into()],
        })),
    });
    s.settings
        .new_instance_draft
        .auth_api_key_edit
        .replace_text("never-forward");
    s.open_managed_codex();
    assert!(rx.try_recv().is_err());
    s.wizard_go_to_step(AddAgentWizardStep::SelectType);
    assert!(s.settings.agent_setup.managed.is_none());
    assert!(rx.try_recv().is_err());
    s.open_managed_codex();
    s.settings
        .agent_setup
        .managed
        .as_mut()
        .unwrap()
        .name
        .replace_text("  ");
    s.create_managed_codex();
    assert!(rx.try_recv().is_err());
    s.settings
        .agent_setup
        .managed
        .as_mut()
        .unwrap()
        .name
        .replace_text(" 工作 ");
    s.create_managed_codex();
    let BridgeCommand::AgentCreate { params, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(params.display_name.as_deref(), Some("ChatGPT - 工作"));
    assert!(uuid::Uuid::parse_str(params.instance_id.strip_prefix("codex_").unwrap()).is_ok());
    assert_eq!(params.config, serde_json::json!({"setupMode":"managed"}));
    s.apply_bridge_event(BridgeEvent::AgentCreated {
        host_id: host_id.clone(),
        command_id: params.command_id.clone(),
        result: Err("网络中断".to_string()),
    });
    s.create_managed_codex();
    let BridgeCommand::AgentCreate { params: retry, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(params.command_id, retry.command_id);
    assert_eq!(params.instance_id, retry.instance_id);
    s.apply_bridge_event(BridgeEvent::AgentCreated {
        host_id,
        command_id: params.command_id,
        result: Ok(AgentMutationResult {
            instance_id: params.instance_id.clone(),
            visible: true,
        }),
    });
    assert_eq!(
        s.settings.add_agent_wizard.step,
        AddAgentWizardStep::Authenticate
    );
    let BridgeCommand::AgentAuthStart { instance_id, .. } = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(instance_id, params.instance_id);
    assert!(rx.try_recv().is_err());
}

#[test]
fn project_drafts_cannot_replace_the_host_or_a_different_project() {
    use crate::host_bridge::BridgeEvent;
    use pigcode_protocol::{HostId, ProjectId, methods::ThreadDraftOptionsResult};
    let mut state = DesktopState::default();
    let host = HostId(state.selected_host_id.clone());
    let original = state.store.host_slot(&host).unwrap().agents.clone();
    let mut disabled = original.clone();
    assert!(disabled.iter().any(|a| a.is_selectable()));
    for agent in &mut disabled {
        agent.enabled = false;
    }
    let reply = |project: &str| BridgeEvent::DraftOptionsLoaded {
        host_id: host.clone(),
        project_id: Some(ProjectId(project.into())),
        result: Ok(ThreadDraftOptionsResult {
            instances: disabled.clone(),
            default_instance_id: None,
            default_model_id: None,
            fallback_notice: None,
        }),
    };
    state.selected_project_id = Some("A".to_owned());
    state.apply_bridge_event(reply("B"));
    assert_eq!(state.store.host_slot(&host).unwrap().agents, original);
    assert!(!state.enabled_composer_agent_options().is_empty());
    state.apply_bridge_event(reply("A"));
    assert!(state.enabled_composer_agent_options().is_empty());
    assert_eq!(state.store.host_slot(&host).unwrap().agents, original);
    state.home_schedules.form.project_id = Some("A".to_owned());
    assert!(
        state
            .home_schedule_agent_options_for_host(&host.0)
            .is_empty()
    );
    state.home_schedules.form.project_id = None;
    assert!(
        !state
            .home_schedule_agent_options_for_host(&host.0)
            .is_empty()
    );
    state.selected_project_id = Some("C".to_owned());
    assert!(!state.enabled_composer_agent_options().is_empty());
}

#[test]
fn project_switch_is_a_separate_setting_and_can_return_to_inherit() {
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    crate::scene_agent_projects_light(&mut state);
    let project = state.settings_host_projects()[0].clone();
    let host = project.host_id.clone();
    let id = project.id;
    let mut ui = Runtime::new(state, crate::view, (1280., 986.), Env::new(false, 1.));
    ui.frame(0.);
    ui.settle_all();
    for (i, expected) in [(1, Some(true)), (0, None)] {
        let (x, y) = ui
            .find(&format!("agent-project-{id}-{i}"))
            .expect("project switch");
        ui.pointer_down(x, y);
        ui.pointer_up(x, y);
        ui.frame(0.1);
        ui.settle_all();
        ui.frame(0.);
        let prefs = ui.state.active_agent_defaults(&host);
        assert_eq!(
            prefs
                .project_availability
                .get(&id)
                .and_then(|row| row.get("codex"))
                .copied(),
            expected
        );
        assert!(prefs.project_overrides.is_empty());
    }
}

#[test]
fn deletion_lists_dependencies_and_hides_confirmation_until_unbound() {
    use pigcode_protocol::methods::AgentInstanceReferences;
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    state.open_settings(crate::state::SettingsSection::Agents);
    state.request_agent_catalog();
    state.select_agent_instance("claude-glm");
    state
        .settings
        .agent_setup
        .catalog
        .as_mut()
        .unwrap()
        .references
        .push(AgentInstanceReferences {
            instance_id: "claude-glm".into(),
            threads: 3,
            bots: 1,
            ..Default::default()
        });
    state.confirm_agent_removal("claude-glm");
    let mut ui = Runtime::new(state, crate::view, (1300., 930.), Env::new(false, 1.));
    ui.frame(0.);
    ui.settle_all();
    assert!(ui.find("agent-removal-summary").is_some());
    assert!(ui.find("agent-delete-confirm-claude-glm").is_none());
    ui.update(|s, _| s.settings.agent_setup.catalog.as_mut().unwrap().references[0].bots = 0);
    ui.frame(0.);
    ui.settle_all();
    assert!(ui.find("agent-delete-confirm-claude-glm").is_some());
}

#[test]
fn renamed_agents_keep_their_driver_icon() {
    use crate::ui::icons::{self, AgentBrand};
    for (kind, brand) in [
        ("cursor", AgentBrand::Grok),
        ("kiro", AgentBrand::Kiro),
        ("fx", AgentBrand::Fx),
        ("claudeAgent", AgentBrand::Claude),
    ] {
        assert_eq!(
            icons::detect_agent_brand(
                icons::driver_key("acp", Some(kind)),
                Some("codex-work"),
                "研发"
            ),
            Some(brand)
        );
    }
    assert!(
        icons::detect_agent_brand(
            icons::driver_key("acp", Some("acpRegistry")),
            Some("codex-team"),
            "Codex"
        )
        .is_none()
    );
}

#[test]
fn claude_compaction_draft_preserves_existing_settings_and_clears_a_window_explicitly() {
    use crate::state::ClaudeCompactionDraft;
    use pigcode_protocol::domain::ClaudeIdleCompaction as Mode;
    let saved = pigcode_protocol::AgentConfigSummary {
        idle_compaction: Some(Mode::Off),
        auto_compact_window: Some(350_000),
        ..Default::default()
    };
    let mut draft = ClaudeCompactionDraft::from_config(Some(&saved));
    assert!(draft.patch(Some(&saved)).unwrap().is_empty());
    for bad in ["5000", "1000001", "300k", "123 456"] {
        draft.window.replace_text(bad);
        assert!(draft.settings().is_err());
    }
    draft.window.replace_text("");
    draft.idle = Mode::BeforeCacheExpires;
    let patch = draft.patch(Some(&saved)).unwrap();
    assert!(patch["autoCompactWindow"].is_null());
    assert_eq!(patch["idleCompaction"], "beforeCacheExpires");
    assert_eq!(ClaudeCompactionDraft::default().idle, Mode::OnReturn);
}

#[test]
fn idle_reminder_respects_account_and_is_dismissible_without_starting_a_turn() {
    use pigcode_protocol::{HostEvent, ThreadContextUsage, ThreadId, ThreadStatus};
    let mut s = DesktopState::default();
    crate::scene_active_thread_light(&mut s);
    let id = ThreadId("th_showcase".into());
    let mut th = s.store.thread(&id).unwrap().clone();
    th.status = ThreadStatus::Completed;
    s.store.apply_event(HostEvent::ThreadChanged { thread: th });
    let usage = ThreadContextUsage {
        context_used_tokens: 225_000,
        updated_at_ms: Some(1000),
        prompt_cache_expires_at_ms: Some(301000),
        ..Default::default()
    };
    s.store.apply_event(HostEvent::ThreadContextUsageUpdated {
        thread_id: id.clone(),
        usage,
    });
    s.selected_instance_id = Some("claude".into());
    assert!(s.idle_compaction_reminder(300999).is_none());
    let reminder = s.idle_compaction_reminder(301000).expect("eligible");
    s.selected_instance_id = Some("claude-glm".into());
    assert!(s.idle_compaction_reminder(301001).is_none());
    s.selected_instance_id = Some("claude".into());
    s.dismissed_claude_compaction = Some(reminder);
    assert!(s.idle_compaction_reminder(301002).is_none());
}

#[test]
fn local_command_env_rows_must_be_unambiguous() {
    use crate::state::SecretKvRow;
    let mut state = DesktopState::default();
    state.settings.custom_acp.command_edit.replace_text("mycli");
    for key in ["", "MY_SETTING", "NO=NAME", "BAD\nKEY"] {
        state.settings.custom_acp.env_rows = vec![
            SecretKvRow::new(1, "MY_SETTING", "a", false, false),
            SecretKvRow::new(2, key, "b", true, false),
        ];
        assert!(state.build_custom_acp_config_json().is_err(), "{key}");
    }
}

#[test]
fn unsent_draft_keeps_its_account_and_input_through_host_changes() {
    use crate::state::HomeView;
    use pigcode_protocol::{HostId, ProjectId, methods::ThreadDraftOptionsResult};
    use rune::{Key, KeyEvent, Mods, Tx};
    for attachment_only in [false, true] {
        let mut state = DesktopState {
            home_view: HomeView::NewThread,
            selected_project_id: Some("project".into()),
            ..Default::default()
        };
        let host = HostId(state.selected_host_id.clone());
        let choices: Vec<_> = state
            .enabled_composer_agent_options()
            .into_iter()
            .take(2)
            .collect();
        assert_eq!(choices.len(), 2);
        let load = |s: &mut DesktopState, n: usize, remove: bool| {
            s.receive_agent_draft(
                host.clone(),
                Some(ProjectId("project".into())),
                ThreadDraftOptionsResult {
                    instances: choices[usize::from(remove)..].to_vec(),
                    default_instance_id: Some(choices[n].id.clone()),
                    default_model_id: None,
                    fallback_notice: None,
                },
            );
        };
        state.composer.clear_draft();
        state.draft_model_explicitly_chosen = false;
        load(&mut state, 0, false);
        if attachment_only {
            state
                .composer
                .pending_images
                .push(crate::composer::ComposerImageDraft {
                    local_id: 1,
                    file_name: "image.png".into(),
                    mime_type: "image/png".into(),
                    bytes: vec![0u8; 8].into(),
                    size_bytes: 8,
                    width: None,
                    height: None,
                });
        } else {
            state.composer.edit.replace_text("发给之前的账号");
        }
        load(&mut state, 1, false);
        assert_eq!(state.selected_instance_id.as_ref(), Some(&choices[0].id));
        load(&mut state, 1, true);
        assert!(state.selected_composer_agent().is_none());
        state.ensure_selected_agent_valid();
        load(&mut state, 1, false);
        assert!(state.selected_composer_agent().is_none());
        state.live_mode = true;
        let mut tx = Tx::default();
        let count = state.composer.submit_count;
        state.handle_composer_key_tx(
            &KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            },
            &mut tx,
        );
        state.submit_composer_live_tx(&mut tx);
        assert_eq!(state.composer.submit_count, count);
        assert!(state.composer.has_content());
        if attachment_only {
            assert_eq!(state.composer.pending_images.len(), 1);
        } else {
            assert_eq!(state.composer.edit.text, "发给之前的账号");
        }
        state.select_composer_agent(&choices[1].id, None);
        assert_eq!(state.selected_composer_agent().unwrap().id, choices[1].id);
    }
}

#[test]
fn matching_instance_ids_on_different_hosts_do_not_share_effort_or_accept_an_unsent_draft() {
    use crate::state::HomeView;
    use pigcode_protocol::HostId;
    let mut state = DesktopState::default();
    crate::scene_rfc06v2_model_picker_light(&mut state);
    state.home_view = HomeView::NewThread;
    state.composer.clear_draft();
    let first = state.selected_host_id.clone();
    let mut second = state
        .store
        .host_slot(&HostId(first.clone()))
        .unwrap()
        .clone();
    second.summary.id = HostId("alternate".into());
    second.default_instance_id = Some("antigravity".into());
    state.store.upsert_host_slot(second);
    let mut other = state.host_meta(&first).unwrap().clone();
    other.id = "alternate".into();
    other.is_local = false;
    other.online = true;
    state.hosts.push(other);
    let choose =
        |s: &mut DesktopState| s.select_composer_agent("antigravity", Some("gemini-4-neon".into()));
    choose(&mut state);
    state.set_composer_effort(Some("high".into()));
    assert_eq!(state.effective_selected_effort().as_deref(), Some("high"));
    state.select_draft_host("alternate");
    choose(&mut state);
    assert_eq!(state.effective_selected_effort(), None);
    state.set_composer_effort(Some("low".into()));
    state.select_draft_host(&first);
    choose(&mut state);
    assert_eq!(state.effective_selected_effort().as_deref(), Some("high"));
    state.composer.edit.replace_text("只发往当前主机");
    state.select_draft_host("alternate");
    assert!(state.selected_composer_agent().is_none());
    assert_eq!(state.composer.edit.text, "只发往当前主机");
    choose(&mut state);
    assert_eq!(state.effective_selected_effort().as_deref(), Some("low"));
}

#[test]
fn new_and_legacy_model_favorites_can_be_changed_on_one_host_without_touching_another() {
    use crate::host_bridge::{BridgeCommand, HostBridge};
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut state = DesktopState::new_live();
    state.attach_host_bridge(bridge);
    state.favorite_models.insert("claude/legacy".into());
    state.selected_host_id = "host-a".into();
    state.toggle_favorite_model("pi", "provider/model");
    state.toggle_favorite_model("claude", "legacy");
    state.selected_host_id = "host-b".into();
    assert!(!state.is_favorite_model("pi", "provider/model"));
    assert!(state.is_favorite_model("claude", "legacy"));
    let mut last = None;
    while let Ok(cmd) = rx.try_recv() {
        if let BridgeCommand::SaveUiPrefs(prefs) = cmd {
            last = Some(prefs);
        }
    }
    let mut restored = DesktopState::new_live();
    restored.apply_ui_prefs(*last.unwrap());
    restored.selected_host_id = "host-a".into();
    assert!(restored.is_favorite_model("pi", "provider/model"));
    assert!(!restored.is_favorite_model("claude", "legacy"));
    restored.selected_host_id = "host-b".into();
    assert!(!restored.is_favorite_model("pi", "provider/model"));
    assert!(restored.is_favorite_model("claude", "legacy"));
}

#[test]
fn manual_registry_id_previews_metadata_and_reuses_installed_or_builtin_actions() {
    use crate::state::AddAgentMoreSourceTab;
    use rune::{Env, Runtime};
    let mut state = DesktopState::default();
    state.open_settings(crate::state::SettingsSection::Agents);
    state.open_add_agent_wizard();
    state.wizard_toggle_more_sources();
    state.wizard_select_more_sources_tab(AddAgentMoreSourceTab::ManualId);
    let mut ui = Runtime::new(state, crate::view, (1100., 980.), Env::new(false, 1.));
    ui.update(|s, _| {
        s.settings
            .agent_setup
            .manual_id
            .replace_text("invalid local command")
    });
    ui.frame(0.);
    ui.settle_all();
    assert!(ui.find("wizard-prepare-manual").is_none());
    ui.update(|s, _| s.settings.agent_setup.manual_id.replace_text("goose-acp"));
    ui.frame(0.1);
    ui.settle_all();
    assert!(ui.find("wizard-manual-preview").is_some());
    assert!(ui.find("wizard-prepare-manual").is_some());
    assert!(ui.state.settings.agent_setup.prepared.is_none());
    ui.update(|s, _| s.settings.agent_setup.manual_id.replace_text("codex-acp"));
    ui.frame(0.2);
    ui.settle_all();
    assert!(ui.find("wizard-open-manual-installed").is_some());
    ui.update(|s, _| s.settings.agent_setup.manual_id.replace_text("opencode-v2"));
    ui.frame(0.3);
    ui.settle_all();
    assert!(ui.find("wizard-use-manual-builtin").is_some());
    ui.click("wizard-use-manual-builtin");
    ui.settle_all();
    assert_eq!(
        ui.state.settings.new_instance_draft.provider,
        MultiInstanceProvider::OpenCode
    );
    assert!(ui.state.settings.agent_setup.prepared.is_none());
}

#[test]
fn manual_id_change_ignores_previous_preparation_and_search_waits_for_last_edit() {
    use crate::state::AddAgentMoreSourceTab;
    use pigcode_protocol::{AcpDistributionKind, methods::AcpRegistryPrepareResult};
    use std::time::{Duration, Instant};
    let mut s = DesktopState::default();
    s.open_add_agent_wizard();
    s.wizard_toggle_more_sources();
    let now = Instant::now();
    s.settings.acp_registry_search_edit.replace_text("goo");
    s.schedule_registry_search(now);
    assert!(!s.poll_registry_search(now + Duration::from_millis(249)));
    s.settings.acp_registry_search_edit.replace_text("Goose");
    s.schedule_registry_search(now + Duration::from_millis(250));
    assert!(!s.poll_registry_search(now + Duration::from_millis(549)));
    assert!(s.settings.agent_setup.registry_query.is_empty());
    assert!(s.poll_registry_search(now + Duration::from_millis(550)));
    assert_eq!(s.settings.agent_setup.registry_query, "goose");
    s.wizard_select_more_sources_tab(AddAgentMoreSourceTab::ManualId);
    s.settings.agent_setup.manual_id.replace_text("goose-acp");
    let request = uuid::Uuid::new_v4();
    s.settings.agent_setup.preparing = Some((request, "goose-acp".into()));
    s.settings
        .agent_setup
        .manual_id
        .replace_text("different-entry");
    s.receive_registry_prepared(
        s.settings_target_host_id(),
        request,
        Ok(AcpRegistryPrepareResult {
            registry_id: "goose-acp".into(),
            prepared_id: "prepared".into(),
            name: "Goose".into(),
            version: "1.0.0".into(),
            distribution_kind: AcpDistributionKind::Uvx,
        }),
    );
    assert!(s.settings.agent_setup.preparing.is_none());
    assert!(s.settings.agent_setup.prepared.is_none());
    assert_eq!(
        s.settings.add_agent_wizard.step,
        AddAgentWizardStep::SelectType
    );
}
