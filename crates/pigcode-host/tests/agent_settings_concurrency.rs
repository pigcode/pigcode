//! The desktop bridge and capabilities open independent handles to the
//! same profile. An atomic rename does not by itself serialize read/modify/write.
use pigcode_host::settings::SettingsStore;
use std::sync::{Arc, Barrier};

#[test]
fn independently_opened_profile_stores_do_not_undo_an_agent_change() {
    let dir = tempfile::tempdir().unwrap();
    let start = Arc::new(Barrier::new(4));
    let writers = [
        "agents.instances",
        "capabilities.mcp",
        "desktop.ui",
        "agents.defaults",
    ];
    std::thread::scope(|scope| {
        for key in writers {
            let store = SettingsStore::in_profile_dir(dir.path());
            let barrier = Arc::clone(&start);
            scope.spawn(move || {
                for version in 1..=10 {
                    barrier.wait();
                    let (result, _) = store
                        .update(|doc| {
                            std::thread::yield_now();
                            doc.set_typed(key, &version)
                        })
                        .unwrap();
                    result.unwrap();
                }
            });
        }
    });
    let loaded = SettingsStore::in_profile_dir(dir.path()).load().unwrap();
    for key in writers {
        assert_eq!(
            loaded.document.get_typed::<u32>(key).unwrap(),
            Some(10),
            "lost update for {key}"
        );
    }
}

#[test]
fn rejected_conditional_edit_preserves_the_exact_settings_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = SettingsStore::in_profile_dir(dir.path());
    let raw = br#"{"revision":2, "extension":true}"#;
    std::fs::write(store.path(), raw).unwrap();
    let applied = store
        .update_if(
            |doc| doc.get_raw("revision") == Some(&1.into()),
            |_| panic!("stale update must not run"),
        )
        .unwrap();
    assert!(!applied);
    assert_eq!(std::fs::read(store.path()).unwrap(), raw);
    assert!(
        store
            .update_if(
                |doc| doc.get_raw("revision") == Some(&2.into()),
                |doc| doc.set_raw("revision", 3.into()),
            )
            .unwrap()
    );
    let doc = store.load().unwrap().document;
    assert_eq!(doc.get_raw("revision"), Some(&3.into()));
    assert_eq!(doc.get_raw("extension"), Some(&true.into()));
}

#[test]
fn a_failed_patch_cannot_publish_a_partial_configuration_or_command_marker() {
    let dir = tempfile::tempdir().unwrap();
    let store = SettingsStore::in_profile_dir(dir.path());
    store
        .try_update(|doc| doc.set_typed("agents.instances", &vec!["before"]))
        .unwrap();
    let raw = std::fs::read(store.path()).unwrap();
    let result = store.try_update(|doc| {
        doc.set_typed("agents.instances", &vec!["after"])?;
        doc.set_typed("agents.recentCommands", &"broken")?;
        doc.get_typed::<Vec<u32>>("agents.recentCommands")
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(store.path()).unwrap(), raw);
}
