use super::*;
use rune::{Env, Runtime};

fn rendered(mut state: DesktopState, width: f32) -> Runtime<DesktopState> {
    state.appearance.ui_font_size = 18;
    let mut rt = Runtime::new(state, crate::view, (width, 620.0), Env::new(false, 1.0));
    for _ in 0..4 {
        rt.frame(0.1);
    }
    rt.settle_all();
    rt.frame(0.0);
    rt
}

#[test]
fn section_description_stays_below_actions_with_large_type() {
    for (section, action) in [
        (SettingsSection::Mcp, "settings-mcp-add-btn"),
        (SettingsSection::Skills, "settings-skills-new-btn"),
        (SettingsSection::Subagents, "settings-subagents-new-btn"),
    ] {
        let mut state = DesktopState::default();
        state.open_settings(section);
        let rt = rendered(state, 960.0);
        let (subtitle, _) = rt.presented("settings-section-subtitle").unwrap();
        let (button, _) = rt.presented(action).unwrap();
        let (page, _) = rt.presented("settings-content-column").unwrap();
        assert!(
            subtitle[1] >= button[1] + button[3],
            "{action} {button:?} vs {subtitle:?}"
        );
        assert!(subtitle[0] + subtitle[2] <= page[0] + page[2] + 0.5);
        assert!(button[0] + button[2] <= page[0] + page[2] + 0.5);
    }
}

#[test]
fn form_actions_and_validation_remain_visible_with_long_content() {
    for button in [
        "mcp-editor-save-probe",
        "mcp-import-submit",
        "skill-import-submit",
    ] {
        let mut s = DesktopState::default();
        let error = "请检查目录与配置，确认后重试。".repeat(32);
        match button {
            "mcp-editor-save-probe" => {
                s.open_settings(SettingsSection::Mcp);
                s.open_mcp_create_modal();
                for _ in 0..10 {
                    s.add_mcp_kv_row();
                }
                s.settings.mcp_editor.error = Some(error);
            }
            "mcp-import-submit" => {
                s.open_settings(SettingsSection::Mcp);
                s.open_mcp_import_modal();
                s.settings.mcp_import.error = Some(error);
            }
            _ => {
                s.open_settings(SettingsSection::Skills);
                s.open_skill_import_modal();
                s.settings.skill_import.error = Some(error);
            }
        }
        let rt = rendered(s, 960.0);
        let rect = |key: &str| {
            rt.presented(key)
                .unwrap_or_else(|| panic!("missing {key}"))
                .0
        };
        let header = rect("settings-form-header");
        let fields = rect("settings-modal-scroll");
        let warning = rect("settings-form-error");
        let action = rect(button);
        assert!(header[1] >= 23.5 && fields[1] >= header[1] + header[3] - 0.5);
        assert!(fields[3] > 150.0 && fields[1] + fields[3] <= warning[1] + 0.5);
        assert!(warning[3] > 0.0 && warning[1] + warning[3] <= action[1] + 0.5);
        assert!(action[1] + action[3] <= 596.5, "{button} {action:?}");
    }
}

#[test]
fn mcp_auto_masks_known_names_and_keeps_transport_drafts_separate() {
    use crate::state::McpTransportChoice;
    let mut s = DesktopState::default();
    s.open_settings(SettingsSection::Mcp);
    s.open_mcp_create_modal();
    s.add_mcp_kv_row();
    let env = &mut s.settings.mcp_editor.kv_rows[0];
    env.key_edit.replace_text("DEMO_API_KEY");
    env.value_edit.replace_text("mock-value");
    let mut rt = rendered(s, 960.0);
    assert!(rt.find("mcp-kv-value-1-secure").is_some());
    assert!(rt.find("mcp-kv-value-1-plain").is_none());
    rt.update(|s, _| {
        s.settings
            .mcp_editor
            .select_transport(McpTransportChoice::Http);
        assert!(s.settings.mcp_editor.kv_rows.is_empty());
        s.add_mcp_kv_row();
        s.settings.mcp_editor.kv_rows[0]
            .key_edit
            .replace_text("X-Local");
        s.toggle_mcp_kv_secret(2);
        s.settings
            .mcp_editor
            .select_transport(McpTransportChoice::Sse);
    });
    rt.frame(0.1);
    rt.settle_all();
    assert!(rt.find("mcp-kv-value-2-secure").is_some());
    rt.update(|s, _| {
        s.settings
            .mcp_editor
            .select_transport(McpTransportChoice::Stdio);
        assert_eq!(
            s.settings.mcp_editor.kv_rows[0].value_edit.text,
            "mock-value"
        );
        s.close_mcp_modal();
        assert!(s.settings.mcp_editor.kv_rows.is_empty());
        assert!(s.settings.mcp_editor.inactive_kv_rows.is_empty());
    });
}

#[test]
fn mcp_save_errors_stay_with_the_original_form_and_retry_only_once() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use crate::state::McpModal;
    use pigcode_protocol::McpTransport;
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut s = DesktopState::new_live();
    s.attach_host_bridge(bridge);
    s.settings.active_host_id = "test".into();
    s.open_mcp_create_modal();
    s.settings.mcp_editor.name_edit.replace_text("original");
    s.settings.mcp_editor.command_edit.replace_text("mock");
    s.add_mcp_kv_row();
    let row = &mut s.settings.mcp_editor.kv_rows[0];
    row.key_edit.replace_text("DEMO_API_KEY");
    row.value_edit.replace_text("fictional");
    s.save_mcp_editor(false);
    s.save_mcp_editor(false);
    let BridgeCommand::McpUpsert {
        request_id, params, ..
    } = rx.try_recv().unwrap()
    else {
        panic!("expected MCP save")
    };
    assert!(rx.try_recv().is_err());
    assert!(matches!(params.transport,McpTransport::Stdio{env,..} if env.is_empty()));
    assert_eq!(params.secret_env["DEMO_API_KEY"], "fictional");
    let host_id = pigcode_protocol::HostId("test".into());
    s.apply_bridge_event(BridgeEvent::McpSaveFailed {
        host_id: host_id.clone(),
        request_id,
        probe_id: None,
        error: "retry".into(),
    });
    assert_eq!(s.settings.mcp_editor.error.as_deref(), Some("retry"));
    assert_eq!(s.settings.mcp_editor.name_edit.text, "original");
    s.save_mcp_editor(false);
    let BridgeCommand::McpUpsert {
        request_id: retry, ..
    } = rx.try_recv().unwrap()
    else {
        panic!("retry")
    };
    assert_ne!(request_id, retry);
    s.close_mcp_modal();
    s.open_mcp_import_modal();
    s.settings.mcp_import.json_edit.replace_text("new draft");
    let server = DesktopState::default().settings.mcp_servers.remove(0);
    s.apply_bridge_event(BridgeEvent::McpUpserted {
        probe_after_save: false,
        list_project_id: None,
        host_id,
        request_id: retry,
        server,
    });
    assert_eq!(s.settings.mcp_modal, Some(McpModal::ImportJson));
    assert_eq!(s.settings.mcp_import.json_edit.text, "new draft");
}

#[test]
fn mcp_delete_needs_explicit_confirmation_and_the_original_host() {
    use crate::host_bridge::{BridgeCommand, HostBridge};
    let mut state = DesktopState::default();
    state.open_settings(SettingsSection::Mcp);
    let server = state.settings.mcp_servers[0].clone();
    let id = &server.id;
    state.request_mcp_delete(id);
    let mut rt = rendered(state, 960.0);
    assert!(rt.find("mcp-delete-confirm").is_some());
    let (x, y) = rt.find("mcp-delete-cancel").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert!(rt.state.settings.mcp_modal.is_none());
    assert!(rt.state.settings.mcp_servers.iter().any(|s| &s.id == id));

    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut live = DesktopState::new_live();
    live.attach_host_bridge(bridge);
    live.settings.active_host_id = "original".into();
    live.settings.mcp_servers = vec![server.clone()];
    live.request_mcp_delete(id);
    assert!(rx.try_recv().is_err());
    live.settings.active_host_id = "different".into();
    live.confirm_mcp_delete();
    assert!(rx.try_recv().is_err());
    live.settings.active_host_id = "original".into();
    live.request_mcp_delete(id);
    live.confirm_mcp_delete();
    live.confirm_mcp_delete();
    assert!(
        matches!(rx.try_recv().unwrap(), BridgeCommand::McpDelete {id: deleted, ..} if deleted == *id)
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn mcp_http_header_check_is_case_insensitive() {
    use crate::state::{McpTransportChoice, SecretKvRow};
    let mut s = DesktopState::default();
    s.open_mcp_create_modal();
    let draft = &mut s.settings.mcp_editor;
    draft.name_edit.replace_text("local");
    draft.select_transport(McpTransportChoice::Http);
    draft.url_edit.replace_text("https://example.invalid/mcp");
    draft.kv_rows = vec![
        SecretKvRow::new(1, "Authorization", "mock", false, false),
        SecretKvRow::new(2, "authorization", "other", false, false),
    ];
    s.save_mcp_editor(false);
    assert!(
        s.settings
            .mcp_editor
            .error
            .as_deref()
            .unwrap()
            .contains("重复")
    );
}

#[test]
fn mcp_blank_rename_never_clears_a_stored_secret_but_header_case_only_is_safe() {
    use crate::state::{McpTransportChoice, SecretKvRow};
    let mut s = DesktopState::default();
    s.open_mcp_create_modal();
    let draft = &mut s.settings.mcp_editor;
    draft.select_transport(McpTransportChoice::Http);
    draft.name_edit.replace_text("fixture");
    draft.url_edit.replace_text("https://example.invalid");
    let mut field = SecretKvRow::new(1, "X-Session", "", true, true);
    field.key_edit.replace_text("X-Changed");
    draft.kv_rows.push(field);
    draft.original_secret_keys.push("X-Session".into());
    s.save_mcp_editor(false);
    assert!(
        s.settings
            .mcp_editor
            .error
            .as_deref()
            .is_some_and(|s| s.contains("重新填写"))
    );
    assert!(s.settings.mcp_modal.is_some());
    s.settings.mcp_editor.kv_rows[0]
        .key_edit
        .replace_text("x-session");
    s.save_mcp_editor(false);
    assert!(s.settings.mcp_editor.error.is_none());
    assert!(s.settings.mcp_modal.is_none());
}

#[test]
fn mcp_probe_replies_follow_the_latest_request_and_saved_configuration() {
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::{HostId, ProjectId};
    let (bridge, mut rx) = HostBridge::mock_channel();
    let mut s = DesktopState::new_live();
    s.attach_host_bridge(bridge);
    let host_id = HostId("test".into());
    s.settings.active_host_id = host_id.0.clone();
    let mut server = DesktopState::default().settings.mcp_servers.remove(0);
    let probe = server.last_probe.take().unwrap();
    let id = server.id.clone();
    s.settings.mcp_servers = vec![server.clone()];
    let mut start = |s: &mut DesktopState| {
        s.probe_mcp_server(&id);
        loop {
            match rx.try_recv().unwrap() {
                BridgeCommand::McpProbe { request_id, .. } => break request_id,
                BridgeCommand::McpUpsert { .. } => continue,
                _ => panic!("expected probe"),
            }
        }
    };
    let reply = |request_id| BridgeEvent::McpProbed {
        host_id: host_id.clone(),
        id: id.clone(),
        request_id,
        result: Ok(probe.clone()),
    };
    let stale = start(&mut s);
    let latest = start(&mut s);
    s.apply_bridge_event(BridgeEvent::McpUpserted {
        host_id: host_id.clone(),
        server: server.clone(),
        request_id: uuid::Uuid::new_v4(),
        probe_after_save: true,
        list_project_id: Some(ProjectId("old-project".into())),
    });
    s.apply_bridge_event(reply(stale));
    assert_eq!(s.settings.mcp_pending_probes.get(&id), Some(&latest));
    assert!(s.settings.mcp_servers[0].last_probe.is_none());
    s.apply_bridge_event(reply(latest));
    assert!(s.settings.mcp_pending_probes.is_empty());
    assert_eq!(s.settings.mcp_servers[0].last_probe.as_ref(), Some(&probe));

    let old = start(&mut s);
    s.open_mcp_edit_modal(&id);
    s.save_mcp_editor(false);
    let save = s.settings.mcp_editor.pending_request.unwrap();
    s.apply_bridge_event(BridgeEvent::McpUpserted {
        host_id: host_id.clone(),
        server: server.clone(),
        request_id: save,
        probe_after_save: false,
        list_project_id: None,
    });
    s.apply_bridge_event(reply(old));
    assert!(s.settings.mcp_servers[0].last_probe.is_none());
    let old = start(&mut s);
    s.select_mcp_project(Some("new".into()));
    s.settings.mcp_servers = vec![server];
    s.apply_bridge_event(reply(old));
    assert!(s.settings.mcp_servers[0].last_probe.is_none());
    s.apply_bridge_event(BridgeEvent::McpListLoaded {
        host_id,
        project_id: Some(ProjectId("old".into())),
        for_composer: false,
        result: Err("old project".into()),
    });
    assert!(s.settings.mcp_error.is_none());
}

#[test]
fn mcp_probe_uses_the_saved_project_not_an_unrelated_list_filter() {
    use crate::host_bridge::mcp_probe_project;
    use pigcode_protocol::{McpServerScope, ProjectId};
    let selected = Some(ProjectId("list".into()));
    let owned = ProjectId("server".into());
    assert_eq!(
        mcp_probe_project(
            &McpServerScope::Project {
                project_id: owned.clone()
            },
            selected.clone()
        ),
        Some(owned)
    );
    assert_eq!(
        mcp_probe_project(&McpServerScope::Global {}, selected.clone()),
        selected
    );
}

#[test]
fn settings_search_filters_both_groups_without_discarding_the_active_form() {
    let mut state = DesktopState::default();
    state.open_settings(SettingsSection::Daemon);
    state
        .settings
        .relay_url_edit
        .replace_text("https://draft.test");
    let mut rt = rendered(state, 960.0);
    rt.click("settings-search-input");
    rt.frame(0.0);
    let key = |key| rune::KeyEvent {
        key,
        mods: rune::Mods::default(),
    };
    rt.key(key(rune::Key::Text("mCp".into())));
    rt.frame(0.1);
    assert!(rt.find("settings-nav-Mcp").is_some());
    assert!(rt.find("settings-nav-Agents").is_none());
    assert!(rt.find("settings-nav-Mobile").is_none());
    assert_eq!(rt.state.settings.section, SettingsSection::Daemon);
    rt.key(key(rune::Key::Text("-unknown".into())));
    rt.frame(0.1);
    assert!(rt.find("settings-no-results").is_some());
    assert!(rt.find("settings-host-picker").is_none());
    rt.click("settings-search-clear");
    rt.frame(0.1);
    assert!(rt.find("settings-nav-Agents").is_some());
    rt.key(key(rune::Key::Text("字体".into())));
    rt.frame(0.1);
    assert!(rt.find("settings-nav-Appearance").is_some());
    assert!(rt.find("settings-nav-Mcp").is_none());
    rt.key(key(rune::Key::Enter));
    rt.frame(0.1);
    assert_eq!(rt.state.settings.section, SettingsSection::Appearance);
    assert!(rt.state.settings.search_edit.text.is_empty());
    assert_eq!(rt.state.settings.relay_url_edit.text, "https://draft.test");
}

#[test]
fn settings_host_switch_keeps_same_host_drafts_and_resets_secrets_on_fallback() {
    use pigcode_protocol::{HostId, HostSummary, methods::RelayViewResult};
    let mut s = DesktopState::new_live();
    for id in ["a", "b"] {
        let hid = HostId(id.into());
        s.store.register_host(HostSummary {
            id: hid.clone(),
            name: id.into(),
            is_local: id == "a",
            protocol_version: 1,
        });
        s.store.host_slot_mut(&hid).unwrap().relay_view = Some(RelayViewResult {
            configured: true,
            connected: true,
            relay_url: Some(format!("https://{id}.test")),
            relay_revision: None,
        });
    }
    s.sync_from_store();
    assert_eq!(s.settings.relay_url_edit.text, "https://a.test");
    s.settings.relay_url_edit.clear();
    s.settings.relay_token_edit.replace_text("a-test-secret");
    s.settings.config_host_menu_open = true;
    s.select_settings_host("a".into(), "a".into());
    s.sync_from_store();
    assert!(!s.settings.config_host_menu_open);
    assert!(s.settings.relay_url_edit.text.is_empty());
    assert_eq!(s.settings.relay_token_edit.text, "a-test-secret");

    s.select_settings_host("b".into(), "b".into());
    assert_eq!(s.settings.relay_url_edit.text, "https://b.test");
    assert!(s.settings.relay_token_edit.text.is_empty());
    s.settings.relay_token_edit.replace_text("b-test-secret");
    s.settings.share_name_edit.replace_text("test");
    s.store.remove_host(&HostId("b".into()));
    s.sync_from_store();
    assert_eq!(s.settings.active_host_id, "a");
    assert_eq!(s.settings.relay_url_edit.text, "https://a.test");
    assert!(s.settings.relay_token_edit.text.is_empty());
    assert!(s.settings.share_name_edit.text.is_empty());
}

#[test]
fn lan_status_never_offers_bind_wildcards_as_destinations() {
    for address in ["ws://0.0.0.0:39871/ws", "ws://[::]:39871/ws"] {
        assert_eq!(lan_listener_label(address), "局域网监听已开启 · 端口 39871");
    }
    assert_eq!(
        lan_listener_label("ws://[::1]:5555/ws"),
        "仅监听本机 · 端口 5555"
    );
}
