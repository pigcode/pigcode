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
