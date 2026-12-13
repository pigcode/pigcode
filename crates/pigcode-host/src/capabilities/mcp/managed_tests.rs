use super::*;
use crate::crypto::MasterKey;
use tempfile::TempDir;

fn manager(dir: &TempDir) -> McpManager {
    McpManager::with_scan_roots(
        dir.path(),
        SettingsStore::in_profile_dir(dir.path()),
        MasterKey::from_bytes([13; 32]),
        None,
        McpScanRoots::default(),
    )
}

fn request(name: &str) -> McpUpsertParams {
    McpUpsertParams {
        id: None,
        name: name.into(),
        scope: McpServerScope::Global {},
        transport: McpTransport::Http {
            url: "https://example.invalid/mcp".into(),
            headers: BTreeMap::new(),
            secret_header_keys: vec![],
        },
        secret_env: BTreeMap::new(),
        secret_headers: BTreeMap::new(),
        enabled: Some(true),
        agent_allowlist: None,
    }
}

fn compiled_values(m: &McpManager, id: &str) -> BTreeMap<String, String> {
    match m.resolve_unsealed_by_id(id, None, None).unwrap().transport {
        CompiledMcpTransport::Stdio { env, .. } => env,
        CompiledMcpTransport::Http { headers, .. } | CompiledMcpTransport::Sse { headers, .. } => {
            headers
        }
    }
}

#[tokio::test]
async fn a_project_probe_never_falls_back_to_an_unrelated_working_directory() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let project = ProjectId("owner".into());
    let saved = m
        .upsert(McpUpsertParams {
            scope: McpServerScope::Project {
                project_id: project.clone(),
            },
            transport: McpTransport::Stdio {
                command: "unused-fixture".into(),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                secret_env_keys: Vec::new(),
            },
            ..request("local")
        })
        .unwrap();
    assert!(matches!(
        m.probe(
            &saved.id,
            Some(&ProjectId("other".into())),
            Some(dir.path()),
            None
        )
        .await,
        Err(McpError::InvalidParams(_))
    ));
    let missing = dir.path().join("absent");
    assert!(matches!(
        m.probe(&saved.id, None, None, None).await,
        Err(McpError::InvalidParams(_))
    ));
    let result = m
        .probe(&saved.id, Some(&project), Some(&missing), None)
        .await
        .unwrap();
    assert!(!result.ok);
    assert!(result.error.unwrap().contains("工作目录"));
}

#[tokio::test]
async fn probes_are_project_scoped_and_cannot_resurrect_old_settings() {
    use tokio::net::TcpListener;
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut add = request("local");
    if let McpTransport::Http { url, .. } = &mut add.transport {
        *url = format!("http://{}/mcp", listener.local_addr().unwrap());
    }
    let id = m.upsert(add.clone()).unwrap().id;
    let a = ProjectId("a".into());
    let b = ProjectId("b".into());
    let cached = |project| {
        m.list(project, None, false)
            .unwrap()
            .servers
            .into_iter()
            .find(|entry| entry.id == id)
            .unwrap()
            .last_probe
    };
    for edit_while_pending in [false, true] {
        let pending = m.probe(&id, Some(&a), None, None);
        tokio::pin!(pending);
        let socket = tokio::select! {
            incoming = listener.accept() => incoming.unwrap().0,
            _ = &mut pending => panic!("local probe did not connect"),
        };
        if edit_while_pending {
            add.id = Some(id.clone());
            add.name = "changed".into();
            m.upsert(add.clone()).unwrap();
        }
        drop(socket);
        let probe = pending.await.unwrap();
        assert!(!probe.ok);
        if edit_while_pending {
            assert_eq!(cached(Some(&a)), None);
        } else {
            assert_eq!(cached(Some(&a)), Some(probe));
            assert_eq!(cached(Some(&b)), None);
            assert_eq!(cached(None), None);
        }
    }
}

#[test]
fn managed_credentials_are_hidden_in_replies_and_settings_even_from_plain_maps() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let private = "fictional-value-for-test";
    for (name, transport, field) in [
        (
            "child",
            McpTransport::Stdio {
                command: "demo".into(),
                args: vec![],
                cwd: None,
                env: BTreeMap::from([
                    ("SERVICE_API_KEY".into(), private.into()),
                    ("LOG_LEVEL".into(), "debug".into()),
                ]),
                secret_env_keys: vec![],
            },
            "SERVICE_API_KEY",
        ),
        (
            "web",
            McpTransport::Http {
                url: "https://example.invalid/mcp".into(),
                headers: BTreeMap::from([("aUtHoRiZaTiOn".into(), private.into())]),
                secret_header_keys: vec![],
            },
            "aUtHoRiZaTiOn",
        ),
        (
            "events",
            McpTransport::Sse {
                url: "https://example.invalid/sse".into(),
                headers: BTreeMap::from([("Cookie".into(), private.into())]),
                secret_header_keys: vec![],
            },
            "Cookie",
        ),
    ] {
        let saved = m
            .upsert(McpUpsertParams {
                transport,
                ..request(name)
            })
            .unwrap();
        assert!(!serde_json::to_string(&saved).unwrap().contains(private));
        assert_eq!(compiled_values(&m, &saved.id)[field], private);
        assert!(
            !fs::read_to_string(dir.path().join("settings.json"))
                .unwrap()
                .contains(private)
        );
    }
    let list = serde_json::to_string(&m.list(None, None, false).unwrap()).unwrap();
    assert!(!list.contains(private));
    assert!(list.contains("LOG_LEVEL") && list.contains("debug"));
}

#[test]
fn legacy_credentials_are_not_returned_and_migrate_on_the_next_write() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let saved = m.upsert(request("legacy")).unwrap();
    let mut state = m.load_state().unwrap();
    let McpTransport::Http { headers, .. } = &mut state.servers[0].transport else {
        unreachable!()
    };
    headers.insert("Authorization".into(), "legacy-fixture".into());
    m.inner
        .settings_store
        .try_update(|d| d.set_typed(KEY_CAPABILITIES_MCP, &state))
        .unwrap();
    let visible = m.list(None, None, false).unwrap();
    assert!(
        !serde_json::to_string(&visible)
            .unwrap()
            .contains("legacy-fixture")
    );
    let toggled = m
        .toggle(
            McpToggleParams {
                id: saved.id.clone(),
                enabled: false,
                project_id: None,
            },
            None,
        )
        .unwrap();
    assert!(
        !serde_json::to_string(&toggled)
            .unwrap()
            .contains("legacy-fixture")
    );
    assert!(
        !fs::read_to_string(dir.path().join("settings.json"))
            .unwrap()
            .contains("legacy-fixture")
    );
    assert_eq!(
        compiled_values(&m, &saved.id)["Authorization"],
        "legacy-fixture"
    );
    let mut update = request("legacy");
    update.id = Some(saved.id.clone());
    update
        .secret_headers
        .insert("authorization".into(), String::new());
    m.upsert(update).unwrap();
    assert!(compiled_values(&m, &saved.id).is_empty());
}

#[test]
fn malformed_managed_section_is_not_overwritten_by_a_new_server() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let original = json!({"servers":"unexpected format"});
    m.inner
        .settings_store
        .update(|doc| doc.set_raw(KEY_CAPABILITIES_MCP, original.clone()))
        .unwrap();
    assert!(m.upsert(request("keep")).is_err());
    assert_eq!(
        m.inner
            .settings_store
            .load()
            .unwrap()
            .document
            .get_raw(KEY_CAPABILITIES_MCP),
        Some(&original)
    );
}

#[cfg(unix)]
#[test]
fn failed_settings_commit_preserves_the_secret_on_edit_and_delete() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let mut initial = request("rollback");
    initial
        .secret_headers
        .insert("Authorization".into(), "first".into());
    let saved = m.upsert(initial).unwrap();
    // The original file fits NAME_MAX, the adjacent atomic-save temp file does not.
    let long = dir.path().join("x".repeat(246));
    fs::copy(dir.path().join("settings.json"), &long).unwrap();
    let failing = McpManager::with_scan_roots(
        dir.path(),
        SettingsStore::from_path(long),
        MasterKey::from_bytes([13; 32]),
        None,
        McpScanRoots::default(),
    );
    let mut edit = request("rollback");
    edit.id = Some(saved.id.clone());
    edit.secret_headers
        .insert("Authorization".into(), "second".into());
    assert!(failing.upsert(edit).is_err());
    assert_eq!(compiled_values(&m, &saved.id)["Authorization"], "first");
    assert!(failing.delete(&saved.id).is_err());
    assert_eq!(compiled_values(&m, &saved.id)["Authorization"], "first");
    assert_eq!(
        fs::read_dir(m.inner.secret_store.secrets_dir())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn allowlist_survives_edits_and_requires_a_matching_agent_until_explicitly_cleared() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let mut add = request("restricted");
    add.agent_allowlist = Some(vec!["owner".to_owned()]);
    let id = m.upsert(add).unwrap().id;
    let mut edit = request("renamed");
    edit.id = Some(id.clone());
    let server = m.upsert(edit.clone()).unwrap();
    assert_eq!(server.agent_allowlist, ["owner"]);
    let enabled = |agent: Option<&str>| {
        m.compile_for_session(None, None, agent)
            .unwrap()
            .0
            .iter()
            .any(|s| s.id == id)
    };
    assert!(enabled(Some("owner")));
    assert!(!enabled(Some("other")));
    assert!(!enabled(None));
    edit.agent_allowlist = Some(Vec::new());
    m.upsert(edit).unwrap();
    assert!(enabled(Some("other")));
}

#[test]
fn case_variants_of_a_protected_http_header_resolve_to_one_sealed_value() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let mut add = request("headers");
    let McpTransport::Http {
        headers,
        secret_header_keys,
        ..
    } = &mut add.transport
    else {
        unreachable!()
    };
    headers.insert("x-session".into(), "plain-fixture".into());
    secret_header_keys.push("X-Session".into());
    let saved = m.upsert(add).unwrap();
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("plain-fixture")
    );
    let mut edit = request("headers");
    edit.id = Some(saved.id.clone());
    edit.secret_headers
        .insert("X-Session".into(), "sealed-fixture".into());
    m.upsert(edit).unwrap();

    // Older files can contain both spellings; prefer the sealed value.
    let mut state = m.load_state().unwrap();
    let McpTransport::Http { headers, .. } = &mut state.servers[0].transport else {
        unreachable!()
    };
    headers.insert("x-session".into(), "old-fixture".into());
    m.inner
        .settings_store
        .try_update(|d| d.set_typed(KEY_CAPABILITIES_MCP, &state))
        .unwrap();
    assert!(
        !serde_json::to_string(&m.list(None, None, false).unwrap())
            .unwrap()
            .contains("old-fixture")
    );
    let expected = BTreeMap::from([("X-Session".to_string(), "sealed-fixture".to_string())]);
    assert_eq!(compiled_values(&m, &saved.id), expected);
    m.toggle(
        McpToggleParams {
            id: saved.id.clone(),
            project_id: None,
            enabled: false,
        },
        None,
    )
    .unwrap();
    assert_eq!(compiled_values(&m, &saved.id), expected);
}

#[test]
fn migrating_an_unedited_server_preserves_missing_key_declarations() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let mut add = request("legacy");
    add.secret_headers
        .insert("X-Session".into(), "sealed".into());
    let legacy = m.upsert(add).unwrap();
    let other = m.upsert(request("other")).unwrap();
    let mut state = m.load_state().unwrap();
    let old = &mut state.servers[0];
    m.inner
        .secret_store
        .delete_slot(old.secret_slot_id.as_ref().unwrap())
        .unwrap();
    let McpTransport::Http { headers, .. } = &mut old.transport else {
        unreachable!()
    };
    headers.insert("Authorization".into(), "legacy-fixture".into());
    m.inner
        .settings_store
        .try_update(|d| d.set_typed(KEY_CAPABILITIES_MCP, &state))
        .unwrap();

    // Unrelated settings remain editable, even if more than one server has
    // lost its credential file. A later direct edit must still request repair.
    m.toggle(
        McpToggleParams {
            id: other.id,
            enabled: false,
            project_id: None,
        },
        None,
    )
    .unwrap();
    let migrated = m.load_state().unwrap();
    let McpTransport::Http {
        headers,
        secret_header_keys,
        ..
    } = &migrated.servers[0].transport
    else {
        unreachable!()
    };
    assert!(headers.is_empty());
    assert!(secret_header_keys.iter().any(|k| k == "X-Session"));
    assert!(secret_header_keys.iter().any(|k| k == "Authorization"));
    assert!(
        !fs::read_to_string(dir.path().join("settings.json"))
            .unwrap()
            .contains("legacy-fixture")
    );
    let mut edit = request("legacy");
    edit.id = Some(legacy.id.clone());
    assert!(
        matches!(m.upsert(edit.clone()), Err(McpError::InvalidParams(msg)) if msg.contains("X-Session"))
    );
    edit.secret_headers
        .insert("x-session".into(), "recovered".into());
    m.upsert(edit).unwrap();
    let effective = compiled_values(&m, &legacy.id);
    assert_eq!(effective["Authorization"], "legacy-fixture");
    assert_eq!(effective["x-session"], "recovered");
}

#[test]
fn missing_credential_file_requires_replacement_or_explicit_clear() {
    let dir = TempDir::new().unwrap();
    let m = manager(&dir);
    let mut add = request("keep");
    add.secret_headers
        .insert("Authorization".into(), "demo".into());
    let saved = m.upsert(add).unwrap();
    let old = m.load_state().unwrap();
    let slot = old.servers[0].secret_slot_id.as_ref().unwrap();
    m.inner.secret_store.delete_slot(slot).unwrap();
    let mut edit = request("rename");
    edit.id = Some(saved.id.clone());
    assert!(m.upsert(edit.clone()).is_err());
    assert_eq!(m.load_state().unwrap(), old);
    edit.secret_headers
        .insert("authorization".into(), "replacement".into());
    m.upsert(edit).unwrap();
    assert_eq!(
        compiled_values(&m, &saved.id)["authorization"],
        "replacement"
    );
}
