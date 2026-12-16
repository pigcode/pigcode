//! Headless integration test suite exercising REAL in-process `pigcode-host` <-> `HostBridge`
//! <-> Desktop Knowledge Base (`ui/kb`) workspace state sync, optimistic concurrency conflict
//! handling, external disk hot-reload, rename backlink auto-refactor, history diff & restore,
//! trash & restore, `⌘O` Quick Switcher, `⌘K` Command Palette, and Light/Dark a11y audit.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pigcode_host::{HostConfig, HostStartOptions};
use pigcode_kb::ViewMode;
use pigcode_protocol::kb::{KbAgentPolicy, KbCreateParams, KbNoteCreateParams, KbRegisterParams};
use rune::{Env, Key, KeyEvent, Mods, Runtime};
use serde_json::Value;

use crate::host_bridge::{BridgeCommand, HostBridge};
use crate::state::{DesktopState, PrimaryNav, SettingsSection};
use crate::ui::kb::state::{
    KB_AUTOSAVE_DEBOUNCE_MS, KbInspectorTab, KbSettingsTab, KbSplitMode, KbTreeContextMenu,
};
use crate::ui::theme::ThemeMode;
use crate::ui::view;

fn poll_until(
    rt: &mut Runtime<DesktopState>,
    timeout: Duration,
    mut pred: impl FnMut(&DesktopState) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        rt.update(|s, _| {
            let _ = s.poll_runtime();
        });
        rt.frame(0.0);
        if pred(&rt.state) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    rt.update(|s, _| {
        let _ = s.poll_runtime();
    });
    rt.frame(0.0);
    pred(&rt.state)
}

fn start_live_kb_runtime() -> (tempfile::TempDir, Runtime<DesktopState>) {
    let profile_dir = tempfile::tempdir().expect("temp profile dir");
    let rt = live_kb_runtime_at(profile_dir.path());
    (profile_dir, rt)
}

fn live_kb_runtime_at(path: &std::path::Path) -> Runtime<DesktopState> {
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = path.to_path_buf();
    cfg.runtime = "desktop".into();
    cfg.display_name = "KB Test Host".into();
    cfg.lan_port = None;

    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(None);

    let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));
    let mut rt = Runtime::new(
        DesktopState::default(),
        view,
        (1360.0, 860.0),
        Env::new(true, 2.0),
    );
    rt.update(|s, _| {
        s.attach_host_bridge(bridge);
        s.settings.kb_enabled = true;
    });
    rt.frame(0.0);

    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.local_host_id.is_some()
        }),
        "local host should start and hydrate"
    );
    rt
}

fn collect_nameless_controls(node: &serde_json::Value, out: &mut Vec<String>) {
    let role = node.get("role").and_then(|v| v.as_str()).unwrap_or("");
    let name = node.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let must_have_name = matches!(
        role,
        "Button"
            | "DefaultButton"
            | "CheckBox"
            | "Tab"
            | "ListBoxOption"
            | "Switch"
            | "RadioButton"
            | "TextInput"
            | "MultilineTextInput"
            | "MenuItem"
    );
    if must_have_name && name.trim().is_empty() {
        out.push(format!("{role}: {node}"));
    }
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for ch in children {
            collect_nameless_controls(ch, out);
        }
    }
}

#[test]
fn kb_feature_defaults_on_and_respects_explicit_opt_out_in_settings() {
    use crate::host_bridge::DesktopUiPrefs;

    let mut rt = Runtime::new(
        DesktopState::default(),
        view,
        (1360.0, 860.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Slice 7 GA: `PrimaryNav::KnowledgeBase` is enabled by default in rail & ⌘K palette.
    assert!(rt.state.kb_feature_enabled());
    assert!(
        rt.find("rail-nav-kb").is_some(),
        "KB nav entry must be visible under default GA config"
    );
    let palette_default = crate::ui::command_palette::filtered_entries(&rt.state);
    assert!(
        palette_default.iter().any(|e| e.title == "打开知识库"),
        "KB open command should appear in ⌘K by default"
    );
    assert!(
        palette_default
            .iter()
            .any(|e| e.title == "导入外部知识库（Obsidian / Markdown）"),
        "KB import command should appear in ⌘K by default"
    );

    // Settings -> 通用 renders a clean first-class switch without any 「实验室 / 实验功能」 wording.
    rt.update(|s, _| {
        s.open_settings(SettingsSection::General);
    });
    rt.frame(0.0);
    assert!(rt.find("general-kb-nav-row").is_some());
    assert!(rt.find("general-labs-group").is_none());
    let ax_general = serde_json::to_string(&rt.accessibility_json()).expect("general ax");
    assert!(
        ax_general.contains("左侧栏显示知识库"),
        "General settings must render 左侧栏显示知识库 switch"
    );
    assert!(
        !ax_general.contains("实验室") && !ax_general.contains("实验功能"),
        "General settings must no longer display experimental/labs labels for KB"
    );

    // Legacy user prefs with `kb_enabled: None` preserve default ON.
    rt.update(|s, _| {
        s.apply_ui_prefs(DesktopUiPrefs::default());
    });
    assert!(
        rt.state.kb_feature_enabled(),
        "legacy prefs omitting kb_enabled must default to enabled"
    );

    // Explicit opt-out (`kb_enabled: Some(false)` or Settings toggle OFF) hides rail & ⌘K entries.
    rt.update(|s, _| {
        s.apply_ui_prefs(DesktopUiPrefs {
            kb_enabled: Some(false),
            ..DesktopUiPrefs::default()
        });
    });
    rt.frame(0.0);
    assert!(!rt.state.kb_feature_enabled());
    assert!(
        rt.find("rail-nav-kb").is_none(),
        "explicit kb_enabled=false must hide rail entry"
    );
    let palette_off = crate::ui::command_palette::filtered_entries(&rt.state);
    assert!(
        !palette_off.iter().any(|e| e.title.contains("知识库")),
        "KB commands must stay hidden in ⌘K when user explicitly turns it OFF"
    );

    // Env override `PIGCODE_ENABLE_KB` still takes precedence over persisted setting.
    rt.update(|s, _| {
        s.kb_env_override = Some(true);
    });
    rt.frame(0.0);
    assert!(rt.state.kb_feature_enabled());
    assert!(rt.find("rail-nav-kb").is_some());

    // Toggling back on via Settings restores visibility when env override is absent.
    rt.update(|s, _| {
        s.kb_env_override = None;
        s.set_kb_feature_enabled(true);
    });
    rt.frame(0.0);
    assert!(rt.state.kb_feature_enabled());
    assert!(rt.find("rail-nav-kb").is_some());
}

#[test]
fn kb_live_host_full_e2e_crud_autosave_hot_reload_conflict_rename_history_trash_and_search() {
    let (_profile_dir, mut rt) = start_live_kb_runtime();
    let kb_root_dir = tempfile::tempdir().expect("temp kb root");
    let legacy_dir = tempfile::tempdir().expect("temp legacy folder");
    std::fs::write(
        legacy_dir.path().join("legacy.md"),
        "# Legacy Doc\n\nPlain markdown without frontmatter.\n",
    )
    .expect("write legacy md");

    let host_id = rt.state.local_host_id.clone().expect("local host id");

    // 1. Create a real on-disk KB via live `kb.create` RPC & verify workspace opens it.
    let kb_path = kb_root_dir.path().join("arch-kb");
    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbCreate {
            host_id: host_id.clone(),
            params: KbCreateParams {
                name: "实时测试知识库".into(),
                root_path: Some(kb_path.to_string_lossy().into_owned()),
                description: Some("Host-wired Desktop Slice 3 E2E".into()),
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
                trash_retention_days: Some(30),
            },
        });
    });

    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.kbs.iter().any(|k| k.name == "实时测试知识库") && s.kb.active_kb_id.is_some()
        }),
        "newly created KB should sync into DesktopState"
    );
    let kb_id = rt.state.kb.active_kb_id.clone().expect("active kb id");

    // 2. Register an existing local folder -> verify ZERO intrusion (no `.pigcode-kb/` created!).
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: host_id.clone(),
            params: KbRegisterParams {
                root_path: legacy_dir.path().to_string_lossy().into_owned(),
                name: Some("零侵入旧目录".into()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: Some(30),
            },
        });
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.kbs.iter().any(|k| k.name == "零侵入旧目录")
        }),
        "registered folder should appear in multi-host KB list"
    );
    assert!(
        !legacy_dir.path().join(".pigcode-kb").exists(),
        "registering an existing folder MUST NOT create .pigcode-kb/ on browse!"
    );

    // Switch back to our primary test KB.
    rt.update(|s, _| s.kb_select_active(kb_id.clone()));
    rt.frame(0.0);

    // 3. Create two linked notes (`alpha.md` and `beta.md` linking `[[alpha]]`).
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbNoteCreate {
            host_id: host_id.clone(),
            params: KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: "alpha.md".into(),
                title: Some("Alpha 架构笔记".into()),
                note_type: None,
                body: "# Alpha 架构笔记\n\n## 第一节\n\n初版内容。\n\n## 第二节\n\n详细说明。\n"
                    .into(),
                properties: None,
                tags: vec!["架构/核心".into()],
                aliases: Vec::new(),
                source: None,
            },
            target_pane: 0,
        });
        s.send_bridge(BridgeCommand::KbNoteCreate {
            host_id: host_id.clone(),
            params: KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: "beta.md".into(),
                title: Some("Beta 引用笔记".into()),
                note_type: None,
                body: "# Beta 引用笔记\n\n参见 [[alpha|Alpha 笔记]] 的核心结论。\n".into(),
                properties: None,
                tags: vec!["架构/子项".into()],
                aliases: Vec::new(),
                source: None,
            },
            target_pane: 0,
        });
    });

    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tabs.iter().any(|t| t.rel_path == "alpha.md")
                && s.kb.tabs.iter().any(|t| t.rel_path == "beta.md")
        }),
        "both notes should be created and mounted as tabs"
    );
    let alpha_tab_id = rt
        .state
        .kb
        .tabs
        .iter()
        .find(|t| t.rel_path == "alpha.md")
        .expect("alpha tab")
        .id
        .clone();
    let beta_tab_id = rt
        .state
        .kb
        .tabs
        .iter()
        .find(|t| t.rel_path == "beta.md")
        .expect("beta tab")
        .id
        .clone();

    // Verify split panes & pinned tab behavior.
    rt.update(|s, _| {
        s.kb_toggle_pin_tab(0, &alpha_tab_id);
        s.kb_set_split_mode(KbSplitMode::Horizontal);
    });
    rt.frame(0.0);
    assert!(rt.state.kb.tab_by_id(&alpha_tab_id).unwrap().pinned);
    assert_eq!(rt.state.kb.split_mode, KbSplitMode::Horizontal);
    assert!(
        !rt.state.kb.panes[1].tab_ids.is_empty(),
        "entering split mode should populate secondary pane"
    );

    // 4. Edit `alpha.md` in Live Preview and verify 500ms debounced autosave persists to disk!
    let alpha_rev_before = rt.state.kb.tab_by_id(&alpha_tab_id).unwrap().revision;
    rt.update(|s, _| {
        if let Some(tb) = s.kb.tab_by_id_mut(&alpha_tab_id) {
            let last_bid = tb.editor.doc.blocks().last().unwrap().id;
            tb.editor
                .doc
                .replace_block_raw(last_bid, "自动保存新增段落 ✅", None)
                .expect("replace last block for autosave");
            tb.dirty = true;
            tb.schedule_autosave(
                Instant::now() - Duration::from_millis(KB_AUTOSAVE_DEBOUNCE_MS + 100),
            );
        }
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id)
                .is_some_and(|t| !t.dirty && t.revision > alpha_rev_before)
        }),
        "500ms debounced autosave must flush edit to host and advance revision"
    );
    let alpha_disk = std::fs::read_to_string(kb_path.join("alpha.md")).expect("read alpha.md");
    assert!(
        alpha_disk.contains("自动保存新增段落 ✅"),
        "autosaved edit must persist directly to disk .md (got: {alpha_disk})"
    );

    // 5. Property bar patch via `kb.note.update` with `properties`!
    rt.update(|s, _| {
        s.kb_patch_note_property(
            &alpha_tab_id,
            "status".into(),
            Value::String("accepted".into()),
        );
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id).is_some_and(|t| {
                t.properties.get("status") == Some(&Value::String("accepted".into()))
            })
        }),
        "property patch must update frontmatter and sync back"
    );

    // 6. External filesystem edit on disk -> clean pane hot-reloads seamlessly!
    let alpha_rev_before_ext = rt.state.kb.tab_by_id(&alpha_tab_id).unwrap().revision;
    let ext_content = format!(
        "{}\n外部编辑器写入段落。\n",
        std::fs::read_to_string(kb_path.join("alpha.md")).unwrap()
    );
    std::fs::write(kb_path.join("alpha.md"), &ext_content).expect("write external edit");
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id).is_some_and(|t| {
                t.revision > alpha_rev_before_ext
                    && t.editor
                        .current_raw_markdown()
                        .contains("外部编辑器写入段落")
            })
        }),
        "clean pane must seamlessly hot-reload on external disk edits"
    );

    // 7. Optimistic concurrency `CONFLICT` (`ErrorCode::Conflict` + `KbConflictDetail`):
    //    Dirty local tab with stale `baseRevision` -> NEVER silently overwrites!
    rt.update(|s, _| {
        if let Some(tb) = s.kb.tab_by_id_mut(&alpha_tab_id) {
            // Simulate stale revision (1 behind current) + unsaved local edit.
            tb.revision = tb.revision.saturating_sub(1);
            let last_bid = tb.editor.doc.blocks().last().unwrap().id;
            tb.editor
                .doc
                .replace_block_raw(last_bid, "本地冲突修改内容", None)
                .expect("replace last block for conflict test");
            tb.dirty = true;
        }
        s.kb_save_tab_now(&alpha_tab_id);
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id)
                .is_some_and(|t| t.conflict.is_some())
        }),
        "stale baseRevision save MUST trigger Conflict Resolution banner instead of overwriting!"
    );
    rt.frame(0.0);
    assert!(
        rt.find(&format!("kb-conflict-banner-{alpha_tab_id}"))
            .is_some(),
        "inline conflict resolution banner must render in UI"
    );

    // Closing a conflict is not a discard operation. Do not adopt the
    // remote version before a copy has actually been acknowledged.
    rt.update(|s, _| {
        s.kb_close_tab(0, &alpha_tab_id);
        let tb = s.kb.tab_by_id(&alpha_tab_id).unwrap();
        assert!(tb.conflict.is_some() && tb.dirty);
    });
    // Verify 另存为冲突副本 creates conflict copy on disk AND preserves remote in original!
    rt.update(|s, _| {
        s.kb_save_copy(&alpha_tab_id);
        let tb = s.kb.tab_by_id(&alpha_tab_id).unwrap();
        assert!(tb.conflict.is_some() && tb.dirty);
        assert!(
            tb.editor
                .current_body_markdown()
                .contains("本地冲突修改内容")
        );
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id)
                .is_some_and(|t| t.conflict.is_none() && !t.dirty)
                && s.kb.tabs.iter().any(|t| t.rel_path.contains("(冲突"))
        }),
        "save conflict copy must create a new conflict copy note and reload remote in original"
    );

    // 8. Inline Rename (`kb.note.rename`) -> backlink auto-refactor in `beta.md`!
    rt.update(|s, _| {
        s.kb_toggle_bookmark(kb_id.clone(), "alpha.md".into(), "Alpha".into());
    });
    let has_bookmark = |s: &DesktopState, path: &str| {
        s.kb.caches
            .get(&kb_id)
            .is_some_and(|cache| cache.bookmarks.iter().any(|item| item.target == path))
    };
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        has_bookmark(s, "alpha.md")
    }));
    let alpha_rev_pre_rename = rt.state.kb.tab_by_id(&alpha_tab_id).unwrap().revision;
    rt.update(|s, _| {
        s.kb_begin_rename(kb_id.clone(), "alpha.md".into(), Some(alpha_tab_id.clone()));
        if let Some(r) = s.kb.inline_rename.as_mut() {
            r.edit.replace_text("adr/alpha-renamed.md");
        }
        s.kb_commit_rename();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id).is_some_and(|t| {
                t.rel_path == "adr/alpha-renamed.md" && t.revision > alpha_rev_pre_rename
            }) && has_bookmark(s, "adr/alpha-renamed.md")
                && !has_bookmark(s, "alpha.md")
        }),
        "inline rename must update open tab path and revision"
    );
    let beta_disk = std::fs::read_to_string(kb_path.join("beta.md")).expect("read beta.md");
    assert!(
        beta_disk.contains("alpha-renamed"),
        "renaming alpha.md must auto-refactor wikilink in beta.md (got: {beta_disk})"
    );

    // 9. History list, unified diff & 1-click rollback (both Manual snapshot + RenameRefactor batch group)!
    // First trigger a `⌘S` Manual save on `adr/alpha-renamed.md` so it captures a guaranteed snapshot,
    // and also verify `beta.md` holds the `RenameRefactor` batch-group snapshot from Step 8.
    let alpha_rev_pre_snap = rt.state.kb.tab_by_id(&alpha_tab_id).unwrap().revision;
    rt.update(|s, _| {
        s.kb_select_tab(0, &alpha_tab_id);
        if let Some(tb) = s.kb.tab_by_id_mut(&alpha_tab_id) {
            let last_bid = tb.editor.doc.blocks().last().unwrap().id;
            tb.editor
                .doc
                .replace_block_raw(last_bid, "历史回滚前手动保存版本 v2", None)
                .expect("replace last block for manual snapshot");
            tb.dirty = true;
        }
        s.kb_save_tab_now(&alpha_tab_id);
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id)
                .is_some_and(|t| !t.dirty && t.revision > alpha_rev_pre_snap)
        }),
        "manual ⌘S save must succeed and record a Manual snapshot (pre={alpha_rev_pre_snap}, tab={:?})",
        rt.state.kb.tab_by_id(&alpha_tab_id).map(|t| (
            t.rel_path.clone(),
            t.revision,
            t.dirty,
            t.save_in_flight_seq,
            t.save_error.clone(),
            t.conflict
                .as_ref()
                .map(|c| (c.detail.expected_revision, c.detail.current_revision)),
            t.editor.current_body_markdown(),
        )),
    );
    rt.update(|s, _| {
        s.kb_select_tab(0, &alpha_tab_id);
        s.kb.inspector.tab = KbInspectorTab::History;
        s.kb_refresh_inspector_for_focused();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            !s.kb.inspector.history_loading
                && s.kb.inspector.history.iter().any(|snap| {
                    snap.reason == pigcode_protocol::kb::KbSnapshotReason::Manual
                        && snap.rel_path == "adr/alpha-renamed.md"
                        && snap.revision == alpha_rev_pre_snap
                })
        }),
        "history timeline must populate with real snapshots (focused={:?}, active_pane={}, loading={})",
        rt.state
            .kb
            .focused_tab()
            .map(|t| (t.id.clone(), t.rel_path.clone(), t.note_key.clone())),
        rt.state.kb.active_pane,
        rt.state.kb.inspector.history_loading,
    );
    let first_snap = rt.state.kb.inspector.history[0].clone();
    assert_eq!(
        first_snap.reason,
        pigcode_protocol::kb::KbSnapshotReason::Manual
    );
    assert_eq!(first_snap.revision, alpha_rev_pre_snap);
    assert_eq!(first_snap.rel_path, "adr/alpha-renamed.md");
    rt.update(|s, _| {
        s.kb_load_history_diff(kb_id.clone(), first_snap.id.clone());
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.inspector.selected_snapshot_diff.is_some()
        }),
        "history diff must load unified diff payload"
    );
    let restored = rt
        .state
        .kb
        .inspector
        .selected_snapshot_diff
        .as_ref()
        .unwrap()
        .snapshot_content
        .clone();
    assert!(!restored.contains("历史回滚前手动保存版本 v2"));
    rt.update(|s, _| {
        s.kb_restore_history_snapshot(kb_id.clone(), Some(first_snap.id.clone()), None);
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.inspector.selected_snapshot_diff.is_none()
                && s.kb.tab_by_id(&alpha_tab_id).is_some_and(|t| {
                    t.rel_path == first_snap.rel_path && t.editor.current_raw_markdown() == restored
                })
        }),
        "history rollback must restore the selected snapshot in the original tab"
    );
    assert_eq!(
        std::fs::read_to_string(kb_path.join(&first_snap.rel_path)).unwrap(),
        restored
    );

    // Also verify `beta.md` exposes the atomic `RenameRefactor` batch snapshot from Step 8!
    rt.update(|s, _| {
        s.kb.inspector.history.clear();
        s.kb_select_tab(0, &beta_tab_id);
        s.kb_refresh_inspector_for_focused();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.inspector
                .history
                .iter()
                .any(|snap| snap.batch_group_id.is_some())
        }),
        "beta.md history timeline must expose RenameRefactor batch snapshot"
    );

    let beta_before_restore = rt.state.kb.tab_by_id(&beta_tab_id).unwrap().revision;
    let rename_batch = rt
        .state
        .kb
        .inspector
        .history
        .iter()
        .find_map(|snap| snap.batch_group_id.clone())
        .expect("rename batch");
    rt.update(|s, _| {
        s.kb_restore_history_snapshot(kb_id.clone(), None, Some(rename_batch));
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            has_bookmark(s, "alpha.md")
                && !has_bookmark(s, "adr/alpha-renamed.md")
                && s.kb.tab_by_id(&beta_tab_id).is_some_and(|t| {
                    t.revision > beta_before_restore
                        && !t.editor.current_body_markdown().contains("alpha-renamed")
                })
                && s.kb
                    .tab_by_id(&alpha_tab_id)
                    .is_some_and(|t| t.rel_path == "alpha.md")
                && s.kb
                    .quick_switcher
                    .recent
                    .iter()
                    .any(|(_, id, path, _)| id == &kb_id && path == "alpha.md")
        }),
        "rollback must restore the bookmark, open tab and recent entry"
    );

    // 10. Soft-delete to Trash (`kb.note.delete`), Trash list & Restore (`kb.note.restore`)!
    rt.update(|s, _| {
        s.kb_delete_note(kb_id.clone(), "beta.md".into());
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| c.trash.iter().any(|item| item.original_path == "beta.md"))
        }),
        "soft-deleted note must appear in trash list, last notification: {:?}",
        rt.state.toast_message
    );
    let trash_id = rt.state.kb.caches[&kb_id]
        .trash
        .iter()
        .find(|item| item.original_path == "beta.md")
        .unwrap()
        .id
        .clone();
    rt.update(|s, _| {
        s.kb_restore_trash_item(kb_id.clone(), trash_id.clone());
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            kb_path.join("beta.md").is_file()
                && s.kb.caches.get(&kb_id).is_some_and(|c| c.trash.is_empty())
        }),
        "restoring from trash must recreate beta.md on disk and clear trash entry"
    );

    // 11. `⌘O` Quick Switcher live `kb.search`!
    rt.update(|s, tx| {
        s.kb_open_quick_switcher(tx);
        s.kb.quick_switcher.query.replace_text("Beta");
        s.kb_trigger_quick_switcher_search();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.quick_switcher
                .results
                .iter()
                .any(|(_, hit)| hit.note.rel_path == "beta.md")
        }),
        "⌘O quick switcher must return live kb.search hits"
    );
    rt.update(|s, _| s.kb_close_quick_switcher());

    // 12. Real PNG asset chunked read (`kb.asset.readChunk`)!
    let assets_dir = kb_path.join("assets");
    std::fs::create_dir_all(&assets_dir).expect("create assets dir");
    let png_bytes = rune::ClipboardImage::from_rgba(2, 2, &[255; 16])
        .expect("encode 2x2 png")
        .png()
        .to_vec();
    std::fs::write(assets_dir.join("diagram.png"), &png_bytes).expect("write png");
    rt.update(|s, _| {
        s.kb_request_asset_load(&kb_id, "assets/diagram.png");
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.asset_cache
                .contains_key(&(kb_id.clone(), "assets/diagram.png".into()))
        }),
        "chunked kb.asset.readChunk must load and cache PNG bytes in memory"
    );

    // 13. Outline heading reorder (`kb_reorder_heading`) & 3-mode switch!
    // Load a deterministic multi-heading body with contiguous list items and verify:
    // - `## 第一节` cannot jump above parent `# 标题`
    // - `## 第二节` swaps cleanly above `## 第一节` with ZERO newline doubling or split lists
    // - moving `## 第二节` back down restores the exact byte-for-byte original body!
    let structured_body = "\
# 标题

## 第一节

- 列表项 1
- 列表项 2

## 第二节

详细说明。";
    rt.update(|s, tx| {
        s.kb_select_tab(0, &alpha_tab_id);
        if let Some(tb) = s.kb.tab_by_id_mut(&alpha_tab_id) {
            let all = tb.editor.doc.select_all();
            tb.editor
                .doc
                .replace_selection(all, structured_body)
                .expect("seed structured body for outline reorder test");
            tb.editor.bump_structure();
        }
        // Attempting to move child `## 第一节` (ordinal 1) above parent `# 标题` (ordinal 0) must be a no-op!
        s.kb_reorder_heading(1, true, tx);
    });
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&alpha_tab_id)
            .unwrap()
            .editor
            .doc
            .body_markdown(),
        structured_body,
        "child H2 must never jump above parent H1"
    );

    // Move sibling `## 第二节` (ordinal 2) up above `## 第一节` (ordinal 1) -> lossless, zero blank-line doubling!
    rt.update(|s, tx| {
        s.kb_reorder_heading(2, true, tx);
    });
    let reordered_body = rt
        .state
        .kb
        .tab_by_id(&alpha_tab_id)
        .unwrap()
        .editor
        .doc
        .body_markdown();
    let expected_swapped = "\
# 标题

## 第二节

详细说明。

## 第一节

- 列表项 1
- 列表项 2";
    assert_eq!(
        reordered_body, expected_swapped,
        "reordering sibling H2 up must preserve contiguous list items with zero blank-line doubling"
    );
    assert!(
        !reordered_body.contains("\n\n\n"),
        "reorder must never produce doubled blank lines"
    );

    // Move `## 第二节` (now ordinal 1) back down -> exact byte-for-byte round-trip!
    rt.update(|s, tx| {
        s.kb_reorder_heading(1, false, tx);
        s.kb_editor_set_view_mode(0, &alpha_tab_id, ViewMode::Source, tx);
        s.kb_editor_set_view_mode(0, &alpha_tab_id, ViewMode::Reading, tx);
        s.kb_editor_set_view_mode(0, &alpha_tab_id, ViewMode::LivePreview, tx);
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&alpha_tab_id)
            .unwrap()
            .editor
            .doc
            .body_markdown(),
        structured_body,
        "moving sibling H2 back down must restore exact byte-for-byte body"
    );
    assert_eq!(
        rt.state
            .kb
            .tab_by_id(&alpha_tab_id)
            .unwrap()
            .editor
            .view_mode,
        ViewMode::LivePreview
    );
}

#[test]
fn kb_workspace_a11y_zero_nameless_controls_light_and_dark() {
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        // Workspace default view
        let mut ws_state = DesktopState {
            theme_mode: mode,
            ..DesktopState::default()
        };
        ws_state.load_kb_workspace_scene_fixture(false);
        let mut ws_rt = Runtime::new(ws_state, view, (1360.0, 860.0), Env::new(true, 2.0));
        ws_rt.frame(0.0);
        let mut ws_nameless = Vec::new();
        collect_nameless_controls(&ws_rt.accessibility_json(), &mut ws_nameless);
        assert!(
            ws_nameless.is_empty(),
            "Found nameless interactive a11y controls in workspace (mode={mode:?}): {ws_nameless:?}"
        );
    }
}

#[test]
fn kb_settings_a11y_zero_nameless_controls_light_and_dark() {
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let mut st_state = DesktopState {
            theme_mode: mode,
            ..DesktopState::default()
        };
        st_state.load_kb_workspace_scene_fixture(true);
        let mut st_rt = Runtime::new(st_state, view, (1360.0, 860.0), Env::new(true, 2.0));
        for &settings_tab in KbSettingsTab::ALL {
            st_rt.update(|s, _| s.kb.settings_tab = settings_tab);
            st_rt.frame(0.0);

            assert!(
                st_rt.find("kb-settings-close-btn").is_some(),
                "compact × close icon button must replace 返回工作区 button"
            );
            assert!(
                st_rt.find("kb-settings-back-btn").is_none(),
                "legacy 返回工作区 button must be removed"
            );
            assert!(
                st_rt.find("kb-settings-save-basic").is_none(),
                "manual 保存基础配置 button must be removed"
            );
            assert!(
                st_rt.find("kb-settings-save-manifest").is_none(),
                "manual 保存写作约定 button must be removed"
            );

            let mut nameless = Vec::new();
            collect_nameless_controls(&st_rt.accessibility_json(), &mut nameless);
            assert!(
                nameless.is_empty(),
                "Found nameless interactive a11y controls in settings (mode={mode:?}, tab={settings_tab:?}): {nameless:?}"
            );
        }

        // Progressive disclosure on Writing tab: Daily & Inbox detail rows hide cleanly when OFF!
        st_rt.update(|s, _| {
            s.kb.settings_tab = KbSettingsTab::Writing;
            s.kb.draft.manifest_daily_enabled = true;
            s.kb.draft.manifest_inbox_enabled = true;
        });
        st_rt.frame(0.0);
        assert!(st_rt.find("kb-settings-daily-fields").is_some());
        assert!(st_rt.find("kb-settings-inbox-fields").is_some());

        st_rt.update(|s, _| {
            s.kb.draft.manifest_daily_enabled = false;
            s.kb.draft.manifest_inbox_enabled = false;
        });
        st_rt.frame(0.0);
        assert!(
            st_rt.find("kb-settings-daily-fields").is_none(),
            "Daily Notes directory/pattern row must hide when Daily Notes is OFF"
        );
        assert!(
            st_rt.find("kb-settings-inbox-fields").is_none(),
            "Inbox directory row must hide when Inbox is OFF"
        );
    }
}

#[test]
fn kb_workspace_navigation_and_inspector_accessibility() {
    // Quiet defaults: inspector starts collapsed & YAML frontmatter starts collapsed.
    let mut state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    state.load_kb_workspace_scene_fixture(false);
    assert!(
        !state.kb.inspector.open,
        "right inspector must default to collapsed for calm reading space"
    );
    assert!(
        !state
            .kb
            .focused_tab()
            .expect("focused tab")
            .editor
            .frontmatter_expanded,
        "YAML frontmatter properties must default to collapsed"
    );
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Pure Obsidian left sidebar invariants: ZERO 2nd top bar, ZERO permanent per-row buttons,
    // and collapsible Bookmarks/Tags/Trash sections all start collapsed!
    assert!(
        rt.find("kb-left-tabs").is_none(),
        "sidebar must NOT render a 2nd top icon tab bar"
    );
    assert!(
        rt.find("kb-tree-dir-add-adr").is_none(),
        "folder rows must NOT render permanent + buttons"
    );
    assert!(
        rt.find("kb-tree-rename-btn-adr/ADR-0001 知识库架构总览.md")
            .is_none(),
        "selected note row must NOT render permanent pencil button"
    );
    assert!(
        rt.find("kb-tree-del-btn-adr/ADR-0001 知识库架构总览.md")
            .is_none(),
        "selected note row must NOT render permanent trash button"
    );
    assert!(
        rt.find("kb-inline-title-p0").is_some(),
        "editable inline title must render at top of centered reading canvas"
    );
    assert!(!rt.state.kb.sidebar_bookmarks_open);
    assert!(!rt.state.kb.sidebar_tags_open);
    assert!(!rt.state.kb.sidebar_trash_open);

    // Audit collapsible sidebar sections (Bookmarks / Tags / Trash) & right-click context menus!
    rt.update(|s, _| {
        s.kb.sidebar_bookmarks_open = true;
        s.kb.sidebar_tags_open = true;
        s.kb.sidebar_trash_open = true;
    });
    rt.frame(0.0);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(
        nameless.is_empty(),
        "expanded sidebar sections a11y: {nameless:?}"
    );

    let kb_id_fixture = rt.state.kb.active_kb_id.clone().expect("fixture kb_id");
    rt.update(|s, _| {
        s.kb.tree_context_menu = Some(KbTreeContextMenu::Folder {
            rel_path: "adr".into(),
            point: rune::PointerPress { x: 120.0, y: 120.0 },
        });
    });
    rt.frame(0.0);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(
        nameless.is_empty(),
        "folder context menu a11y: {nameless:?}"
    );

    rt.update(|s, _| {
        s.kb.tree_context_menu = Some(KbTreeContextMenu::Note {
            kb_id: kb_id_fixture.clone(),
            rel_path: "adr/ADR-0001 知识库架构总览.md".into(),
            title: "ADR-0001 知识库架构总览".into(),
            point: rune::PointerPress { x: 120.0, y: 160.0 },
        });
    });
    rt.frame(0.0);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(nameless.is_empty(), "note context menu a11y: {nameless:?}");

    // Audit left `⋯` popover, pane `⋯` popover, and expanded YAML frontmatter bar!
    rt.update(|s, _| {
        s.kb.tree_context_menu = None;
        s.kb.sidebar_bookmarks_open = false;
        s.kb.sidebar_tags_open = false;
        s.kb.sidebar_trash_open = false;
        s.kb.left_more_menu_open = true;
    });
    rt.frame(0.0);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(nameless.is_empty(), "left more menu a11y: {nameless:?}");

    rt.update(|s, _| {
        s.kb.left_more_menu_open = false;
        s.kb.pane_more_menu_open = Some(0);
        if let Some(tb) = s.kb.pane_active_tab_mut(0) {
            tb.editor.frontmatter_expanded = true;
        }
    });
    rt.frame(0.0);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(
        nameless.is_empty(),
        "pane more menu & expanded props a11y: {nameless:?}"
    );

    rt.update(|s, _| {
        s.kb.pane_more_menu_open = None;
        s.kb.inspector.open = true;
    });
    for insp_tab in KbInspectorTab::ALL {
        rt.update(|s, _| s.kb.inspector.tab = *insp_tab);
        rt.frame(0.0);
        let mut nameless = Vec::new();
        collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
        assert!(
            nameless.is_empty(),
            "inspector tab {insp_tab:?} a11y: {nameless:?}"
        );
    }

    // ⌘O shortcut opens Quick Switcher cleanly with 0 nameless controls.
    rt.update(|s, tx| {
        assert!(crate::ui::handle_global_shortcut(
            s,
            &KeyEvent {
                key: Key::Command('o'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            tx,
        ));
    });
    rt.frame(0.0);
    assert!(rt.state.kb.quick_switcher.open);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(nameless.is_empty(), "quick switcher a11y: {nameless:?}");
    assert_eq!(rt.state.nav, PrimaryNav::KnowledgeBase);
}

#[test]
fn kb_hot_reload_invalidates_memo_cache_and_updates_rendered_ax_tree() {
    // Regression test for P0 stale `memo(...)` cache bug:
    // `reload_markdown()` rebuilds `DocumentBuffer` (resetting every `BlockId` to `1..N` and
    // `block.revision` to `0`) while bumping `structure_version`. Rune's `memo_rev` MUST invalidate
    // so external FS hot-reload, rename backlink auto-refactor, conflict "采用远端", and history
    // restore immediately paint fresh blocks into the rendered tree & accessibility tree.
    let mut state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    state.load_kb_workspace_scene_fixture(false);
    let tab_id = state.kb.focused_tab().expect("focused tab").id.clone();

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
    // Seed initial document with a known empty-line slot + wikilink, then render to warm `memo`.
    rt.update(|s, _| {
        let tb = s.kb.tab_by_id_mut(&tab_id).expect("tab");
        tb.editor
            .reload_markdown("# 热刷新测试\n\n参考 [[guides/old-target|热刷新旧目标文本]]。\n\n\n");
        tb.revision = 6;
    });
    rt.frame(0.0);
    let ax_before = serde_json::to_string(&rt.accessibility_json()).expect("ax before json");
    assert!(
        ax_before.contains("热刷新旧目标文本"),
        "initial rendered AX tree must contain initial wikilink"
    );

    // Simulate external hot-reload + rename backlink auto-refactor where `BlockId`s and
    // `block.revision` reset to `0`, replacing the old wikilink AND filling the prior empty block.
    rt.update(|s, _| {
        let tb = s.kb.tab_by_id_mut(&tab_id).expect("tab");
        tb.editor.reload_markdown(
            "# 热刷新测试\n\n参考 [[guides/live-sync|实时同步新目标]]。\n\n热刷新新增段落内容\n",
        );
        tb.revision = 7;
    });
    rt.frame(0.0);
    let ax_after = serde_json::to_string(&rt.accessibility_json()).expect("ax after json");
    assert!(
        ax_after.contains("实时同步新目标"),
        "reloaded AX tree must render updated wikilink label after reload_markdown (no stale memo)"
    );
    assert!(
        ax_after.contains("热刷新新增段落内容"),
        "reloaded AX tree must render newly populated block at reused BlockId (no stale empty memo)"
    );
    assert!(
        !ax_after.contains("热刷新旧目标文本"),
        "stale pre-reload text must be completely evicted from rendered AX tree"
    );
}

#[test]
fn kb_obsidian_simplicity_blank_note_inline_title_and_zero_px_properties() {
    let (_profile_dir, mut rt) = start_live_kb_runtime();
    let host_id = rt.state.local_host_id.clone().expect("local host id");
    let kb_dir = tempfile::tempdir().expect("temp kb dir");
    let kb_path = kb_dir.path().join("obsidian-kb");

    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbCreate {
            host_id: host_id.clone(),
            params: KbCreateParams {
                name: "极简笔记库".into(),
                root_path: Some(kb_path.to_string_lossy().into_owned()),
                description: None,
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::AutoWrite),
                trash_retention_days: None,
            },
        });
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.active_kb().is_some()
        }),
        "KB must be created and selected"
    );
    let kb_id = rt.state.kb.active_kb_id.clone().expect("active kb id");

    // 1. `⌘N` inside KB workspace immediately creates blank `未命名.md` with empty body (NO modal!).
    rt.update(|s, tx| {
        assert!(crate::ui::handle_global_shortcut(
            s,
            &KeyEvent {
                key: Key::Command('n'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            tx,
        ));
    });
    assert!(
        rt.state.kb.manage_modal.is_none(),
        "creating a new note must NEVER open a blocking modal dialog"
    );
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tabs.iter().any(|t| t.rel_path == "未命名.md")
        }),
        "⌘N must immediately create and mount 未命名.md"
    );
    let disk_blank = std::fs::read_to_string(kb_path.join("未命名.md")).expect("read 未命名.md");
    assert!(
        disk_blank.is_empty(),
        "new blank note on disk must have completely empty body (zero YAML/H1), got: {disk_blank:?}"
    );
    rt.frame(0.0);

    // Plain note renders editable Inline Title AND completely invisible (0px) properties chrome!
    assert!(
        rt.find("kb-inline-title-p0").is_some(),
        "editable inline title must render for 未命名.md"
    );
    assert!(
        rt.find("kb-prop-bar-p0").is_none(),
        "plain note with zero user properties must render ZERO properties chrome (0px)!"
    );

    // 2. Creating a 2nd blank note deduplicates cleanly to `未命名 2.md`!
    rt.update(|s, _| s.kb_create_blank_note(String::new()));
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tabs.iter().any(|t| t.rel_path == "未命名 2.md")
        }),
        "second blank note must deduplicate to 未命名 2.md"
    );

    // 3. Create a note referencing `[[未命名]]`, then edit Inline Title of `未命名.md` -> `架构速记`
    //    and press Enter -> triggers real `kb.note.rename` backlink auto-refactor & focuses body!
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbNoteCreate {
            host_id: host_id.clone(),
            params: KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: "ref.md".into(),
                title: None,
                note_type: None,
                body: "引用测试 [[未命名]]。\n".into(),
                properties: None,
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
            target_pane: 0,
        });
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tabs.iter().any(|t| t.rel_path == "ref.md")
        }),
        "ref.md must be created"
    );

    let untitled_tab_id = rt
        .state
        .kb
        .tabs
        .iter()
        .find(|t| t.rel_path == "未命名.md")
        .expect("未命名 tab")
        .id
        .clone();
    rt.update(|s, tx| {
        s.kb_select_tab(0, &untitled_tab_id);
        if let Some(tb) = s.kb.tab_by_id_mut(&untitled_tab_id) {
            tb.inline_title_edit.replace_text("架构速记");
        }
        s.kb_commit_inline_title(0, &untitled_tab_id, true, tx);
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&untitled_tab_id)
                .is_some_and(|t| t.rel_path == "架构速记.md" && t.title == "架构速记")
        }),
        "editing inline title and pressing Enter must rename file to 架构速记.md"
    );
    assert!(
        rt.state
            .kb
            .tab_by_id(&untitled_tab_id)
            .is_some_and(|t| t.editor.active_block.is_some()),
        "pressing Enter in inline title must move focus directly into line 1 of the body"
    );
    let ref_disk = std::fs::read_to_string(kb_path.join("ref.md")).expect("read ref.md");
    assert!(
        ref_disk.contains("[[架构速记]]"),
        "inline title rename must auto-refactor backlinks in ref.md (got: {ref_disk:?})"
    );

    // 4. Adding a real user property via `kb_start_add_property` + `kb_patch_note_property`
    //    makes the collapsed disclosure appear below the Inline Title!
    rt.update(|s, _| {
        s.kb_start_add_property(0);
        s.kb_patch_note_property(
            &untitled_tab_id,
            "status".into(),
            Value::String("active".into()),
        );
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&untitled_tab_id).is_some_and(|t| {
                t.properties.get("status") == Some(&Value::String("active".into()))
            })
        }),
        "adding user property must persist and sync back"
    );
    rt.update(|s, _| {
        if let Some(tb) = s.kb.tab_by_id_mut(&untitled_tab_id) {
            tb.editor.frontmatter_expanded = false;
        }
    });
    rt.frame(0.0);
    assert!(
        rt.find("kb-prop-bar-p0").is_some(),
        "note with real user properties must show collapsed disclosure below Inline Title"
    );

    // Queue close before the first reply. The second edit changes only a
    // Markdown hard break and must be persisted along with the property patch.
    rt.update(|s, _| {
        let tb = s.kb.tab_by_id_mut(&untitled_tab_id).unwrap();
        tb.editor.reload_markdown("笔记最后一行");
        s.kb_mark_tab_dirty(&untitled_tab_id);
        s.kb_save_tab_now(&untitled_tab_id);
        let tb = s.kb.tab_by_id_mut(&untitled_tab_id).unwrap();
        tb.editor.reload_markdown("笔记最后一行  ");
        s.kb_mark_tab_dirty(&untitled_tab_id);
        s.kb_patch_note_property(&untitled_tab_id, "status".into(), Value::from("done"));
        s.kb_close_tab(0, &untitled_tab_id);
        assert!(s.kb.tab_by_id(&untitled_tab_id).is_some());
    });
    assert!(poll_until(&mut rt, Duration::from_secs(5), |s| {
        s.kb.tab_by_id(&untitled_tab_id).is_none()
    }));
    let saved = std::fs::read_to_string(kb_path.join("架构速记.md")).unwrap();
    assert!(saved.ends_with("笔记最后一行  "), "{saved:?}");
    assert!(saved.contains("status: done"), "{saved:?}");
}

#[test]
fn kb_settings_three_tabs_instant_autosave_and_zero_intrusion() {
    let (_profile_dir, mut rt) = start_live_kb_runtime();
    let host_id = rt.state.local_host_id.clone().expect("local host id");
    let kb_dir = tempfile::tempdir().expect("temp kb dir");
    let kb_path = kb_dir.path().join("settings-auto-kb");
    std::fs::create_dir_all(&kb_path).expect("create local folder");

    // Register existing local folder (zero-intrusion: `.pigcode-kb/` does NOT exist yet).
    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbRegister {
            host_id: host_id.clone(),
            params: KbRegisterParams {
                name: Some("原始知识库".into()),
                root_path: kb_path.to_string_lossy().into_owned(),
                description: Some("初始简介".into()),
                global_enabled: Some(false),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: Some(30),
            },
        });
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.active_kb().is_some()
        }),
        "KB must be registered and active"
    );

    // 1. General tab: instant trash retention pill + auto-commit on blur/Enter for Name & Description.
    rt.update(|s, _| {
        s.kb.settings_open = true;
        s.kb.settings_tab = KbSettingsTab::General;
        s.kb.draft.settings_trash_days = 90;
        s.kb_save_registry_settings();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.active_kb()
                .is_some_and(|kb| kb.trash_retention_days == 90)
        }),
        "inline trash retention pill must auto-save 90 days immediately"
    );

    rt.update(|s, _| {
        s.kb.draft.settings_name.replace_text("研发知识库");
        s.kb.draft.settings_desc.replace_text("系统架构与排障记录");
        s.kb_commit_registry_text_if_changed();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.active_kb()
                .is_some_and(|kb| kb.name == "研发知识库" && kb.description == "系统架构与排障记录")
        }),
        "blur/Enter commit on Name & Description must auto-save to host"
    );

    // 2. Agent tab: instant save for Write Policy & Global Enable without touching `.pigcode-kb/`.
    rt.update(|s, _| {
        s.kb.settings_tab = KbSettingsTab::Agent;
        s.kb.draft.settings_policy = KbAgentPolicy::ApprovalWrite;
        s.kb.draft.settings_global_enabled = true;
        s.kb_save_registry_settings();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.active_kb().is_some_and(|kb| {
                kb.global_enabled && kb.default_agent_policy == KbAgentPolicy::ApprovalWrite
            })
        }),
        "Agent policy & global toggle must auto-save immediately"
    );
    assert!(
        !kb_path.join(".pigcode-kb").exists(),
        "registry-only settings edits must preserve zero-intrusion (no .pigcode-kb/)"
    );

    // 3. Writing tab: untouched blur MUST NOT write `.pigcode-kb/manifest.json`;
    //    actual change (e.g. asset dir -> `media`) lazily persists `.pigcode-kb/manifest.json`!
    rt.update(|s, _| {
        s.kb.settings_tab = KbSettingsTab::Writing;
        s.kb_commit_manifest_text_if_changed();
    });
    rt.frame(0.0);
    assert!(
        !kb_path.join(".pigcode-kb").exists(),
        "unchanged blur on Writing tab must NOT create .pigcode-kb/manifest.json"
    );

    rt.update(|s, _| {
        s.kb.draft.manifest_asset_dir.replace_text("media");
        s.kb_commit_manifest_text_if_changed();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |_| {
            kb_path.join(".pigcode-kb").join("manifest.json").is_file()
        }),
        "changing asset directory on Writing tab must lazily auto-save .pigcode-kb/manifest.json"
    );
    let manifest_raw = std::fs::read_to_string(kb_path.join(".pigcode-kb").join("manifest.json"))
        .expect("read manifest.json");
    assert!(
        manifest_raw.contains("\"media\""),
        "saved manifest.json must reflect updated assets dir (got: {manifest_raw})"
    );
}

#[test]
fn kb_slice5_graph_500_nodes_layout_render_and_a11y() {
    use pigcode_protocol::kb::{KbGraphEdge, KbGraphNode, KbGraphResult, KbId, KbLinkKind};

    use crate::ui::kb::graph_view::{compute_force_directed_layout, fit_graph_camera};
    use crate::ui::kb::state::{KbGraphCanvasState, KbTabState};

    // 1. Build a 520-node, ~1,040-edge multi-cluster graph and verify O(N) spatial-hashed layout.
    let node_count = 520usize;
    let mut edges = Vec::with_capacity(node_count * 2);
    let mut degrees = vec![0u32; node_count];
    for i in 0..node_count {
        let cluster_hub = (i / 26) * 26;
        if i != cluster_hub {
            edges.push(KbGraphEdge {
                source: format!("n{i}"),
                target: format!("n{cluster_hub}"),
                kind: KbLinkKind::Wikilink,
                weight: 1,
            });
            degrees[i] += 1;
            degrees[cluster_hub] += 1;
        }
        let next = (i + 7) % node_count;
        edges.push(KbGraphEdge {
            source: format!("n{i}"),
            target: format!("n{next}"),
            kind: KbLinkKind::Wikilink,
            weight: 1,
        });
        degrees[i] += 1;
        degrees[next] += 1;
    }
    let nodes: Vec<KbGraphNode> = (0..node_count)
        .map(|i| KbGraphNode {
            id: format!("n{i}"),
            note_key: (i % 19 != 0).then(|| format!("nk_{i}")),
            rel_path: (i % 19 != 0).then(|| format!("cluster-{}/note-{i}.md", i / 26)),
            label: format!("节点 {i}"),
            note_type: Some(if i % 3 == 0 { "adr" } else { "guide" }.into()),
            folder: Some(format!("cluster-{}", i / 26)),
            tags: vec![format!("c{}", i / 52)],
            is_ghost: i % 19 == 0,
            degree: degrees[i],
            cluster_id: Some(format!("cluster-{}", i / 26)),
        })
        .collect();
    let res = KbGraphResult {
        kb_id: KbId("kb_bench500".into()),
        center_node_id: Some("n0".into()),
        nodes,
        edges,
        clusters: Vec::new(),
        truncated: false,
    };

    let t0 = Instant::now();
    let positions = compute_force_directed_layout(&res, [920.0, 620.0]);
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(positions.len(), node_count);
    assert!(
        positions
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite()),
        "all 520 graph positions must be finite"
    );
    assert!(
        elapsed_ms < 2500,
        "520-node force-directed layout must stay fast even in debug mode (took {elapsed_ms}ms)"
    );

    // 2. Render Global Graph (520 nodes) + Local Graph (5th inspector tab) in Light & Dark modes with 0 nameless controls.
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let mut state = DesktopState {
            theme_mode: mode,
            ..DesktopState::default()
        };
        state.load_kb_graph_scene_fixture();
        // Inject the 520-node graph into the active Global Graph tab to stress-test full canvas rendering!
        let kb_id = state.kb.active_kb_id.clone().expect("kb id");
        let host_id = state.kb.active_host_id.clone().expect("host id");
        let mut gtab =
            KbTabState::new_global_graph("kbtab-520".into(), host_id, kb_id, "大规模知识库");
        let mut gs = KbGraphCanvasState {
            result: Some(res.clone()),
            positions: positions.clone(),
            canvas_size: [920.0, 620.0],
            loading: false,
            ..KbGraphCanvasState::default()
        };
        fit_graph_camera(&mut gs);
        gtab.graph = Some(gs);
        state.kb.tabs.push(gtab);
        state.kb.panes[0].tab_ids.push("kbtab-520".into());
        state.kb.panes[0].active_tab_id = Some("kbtab-520".into());

        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(
            rt.find("kb-global-graph-canvas-p0").is_some(),
            "global graph canvas must render cleanly in {mode:?}"
        );
        let mut nameless = Vec::new();
        collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
        assert!(
            nameless.is_empty(),
            "520-node global graph ({mode:?}) must have 0 nameless a11y controls: {nameless:?}"
        );

        // Switch back to Note tab and open 5th Right Inspector tab (Local Graph).
        rt.update(|s, _| {
            s.kb.panes[0].active_tab_id = Some("kbtab-1".into());
            s.kb.inspector.open = true;
            s.kb.inspector.tab = KbInspectorTab::Graph;
            let local_res = KbGraphResult {
                kb_id: s.kb.active_kb_id.clone().expect("kb"),
                center_node_id: Some("n0".into()),
                nodes: res.nodes[..8].to_vec(),
                edges: res.edges[..7].to_vec(),
                clusters: Vec::new(),
                truncated: false,
            };
            let pos = compute_force_directed_layout(&local_res, [280.0, 320.0]);
            s.kb.inspector.local_graph.result = Some(local_res);
            s.kb.inspector.local_graph.positions = pos;
            s.kb.inspector.local_graph.canvas_size = [280.0, 320.0];
            s.kb.inspector.local_graph.loading = false;
            fit_graph_camera(&mut s.kb.inspector.local_graph);
        });
        rt.frame(0.0);
        assert!(rt.find("kb-insp-tab-Graph").is_some());
        assert!(rt.find("kb-local-graph-canvas").is_some());
        let mut nameless = Vec::new();
        collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
        assert!(
            nameless.is_empty(),
            "local graph inspector ({mode:?}) must have 0 nameless a11y controls: {nameless:?}"
        );
    }
}

#[test]
fn kb_slice5_data_view_1000_notes_table_card_board_and_live_mutations() {
    use std::collections::BTreeMap;

    use pigcode_protocol::kb::{
        KbFieldKind, KbNoteSummary, KbViewGroup, KbViewLayout, KbViewQueryResult, KbViewRow,
    };

    // 1. Stress-test 1,000-note virtualized Table + Card + Board render and 0 nameless a11y controls!
    let mut state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    let statuses = ["proposed", "accepted", "deprecated"];
    let big_rows: Vec<KbViewRow> = (0..1000usize)
        .map(|i| {
            let st = statuses[i % statuses.len()];
            let mut values = BTreeMap::new();
            values.insert(
                "$title".into(),
                Value::String(format!("ADR-{i:04} 架构条目")),
            );
            values.insert("status".into(), Value::String(st.into()));
            values.insert("owner".into(), Value::String(format!("架构组 {}", i % 5)));
            values.insert(
                "tags".into(),
                Value::Array(vec![Value::String("架构".into())]),
            );
            values.insert(
                "$updated_at".into(),
                Value::String("2026-12-08T10:00:00Z".into()),
            );
            KbViewRow {
                note: KbNoteSummary {
                    content_sha256: None,
                    note_key: format!("nt_1k_{i}"),
                    note_id: Some(format!("nt_1k_{i}")),
                    rel_path: format!("adr/ADR-{i:04}.md"),
                    folder: "adr".into(),
                    title: format!("ADR-{i:04} 架构条目"),
                    note_type: Some("adr".into()),
                    aliases: Vec::new(),
                    tags: vec!["架构".into()],
                    revision: 1,
                    byte_size: 400,
                    word_count: 80,
                    backlink_count: 1,
                    outlink_count: 1,
                    has_frontmatter: true,
                    created_at: "2026-12-01T00:00:00Z".into(),
                    updated_at: "2026-12-08T10:00:00Z".into(),
                },
                values,
                diagnostics: Vec::new(),
            }
        })
        .collect();
    let big_groups: Vec<KbViewGroup> = statuses
        .iter()
        .map(|&st| {
            let rows: Vec<KbViewRow> = big_rows
                .iter()
                .filter(|r| r.values.get("status").and_then(Value::as_str) == Some(st))
                .take(15)
                .cloned()
                .collect();
            KbViewGroup {
                key: Some(st.into()),
                label: st.into(),
                total_count: rows.len() as u64,
                rows,
            }
        })
        .collect();
    if let Some(tb) = state.kb.tab_by_id_mut("kbtab-dataview")
        && let Some(dv) = tb.data_view.as_mut()
    {
        dv.result = Some(KbViewQueryResult {
            view: Some(dv.view.clone()),
            columns: dv.view.columns.clone(),
            total_count: big_rows.len() as u64,
            rows: big_rows,
            groups: big_groups,
            next_cursor: None,
        });
    }

    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
    for layout in [KbViewLayout::Table, KbViewLayout::Card, KbViewLayout::Board] {
        rt.update(|s, _| {
            if let Some(tb) = s.kb.tab_by_id_mut("kbtab-dataview")
                && let Some(dv) = tb.data_view.as_mut()
            {
                dv.view.layout = layout;
            }
        });
        rt.frame(0.0);
        let mut nameless = Vec::new();
        collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
        assert!(
            nameless.is_empty(),
            "1,000-note Data View ({layout:?}) must have 0 nameless a11y controls: {nameless:?}"
        );
    }

    // 2. Real live pigcode-host roundtrip: upsert NoteType -> create note -> Data View query ->
    //    inline property patch + Board column move persisting directly to disk YAML!
    let (_profile_dir, mut live_rt) = start_live_kb_runtime();
    let host_id = live_rt.state.local_host_id.clone().expect("local host id");
    let kb_dir = tempfile::tempdir().expect("temp kb dir");
    let kb_path = kb_dir.path().join("dv-live-kb");

    live_rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbCreate {
            host_id: host_id.clone(),
            params: KbCreateParams {
                name: "视图实测库".into(),
                root_path: Some(kb_path.to_string_lossy().into_owned()),
                description: None,
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut live_rt, Duration::from_secs(10), |s| {
        s.kb.active_kb().is_some()
    }));
    let kb_id = live_rt.state.kb.active_kb_id.clone().expect("active kb id");

    // Upsert `adr` NoteType via Desktop modal flow (`kb.type.upsert`).
    live_rt.update(|s, _| {
        s.kb_open_manage_types_modal();
        s.kb_reset_type_editor_draft();
        s.kb.type_editor_draft.slug.replace_text("adr");
        s.kb.type_editor_draft.name.replace_text("架构决策");
        s.kb.type_editor_draft.default_folder.replace_text("adr");
        s.kb.type_editor_draft.new_field_key.replace_text("status");
        s.kb.type_editor_draft.new_field_label.replace_text("状态");
        s.kb.type_editor_draft.new_field_kind = KbFieldKind::Select;
        s.kb.type_editor_draft
            .new_field_options
            .replace_text("proposed, accepted, deprecated");
        s.kb_type_editor_add_field();
        s.kb_submit_note_type();
    });
    assert!(
        poll_until(&mut live_rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| c.note_types.iter().any(|nt| nt.slug == "adr"))
        }),
        "upserted NoteType `adr` must reload from live host"
    );

    // Create a structured note with `status: proposed`.
    let mut init_props = BTreeMap::new();
    init_props.insert("status".into(), Value::String("proposed".into()));
    live_rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbNoteCreate {
            host_id: host_id.clone(),
            params: KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: "adr/adr-01.md".into(),
                title: Some("ADR-01 数据视图".into()),
                note_type: Some("adr".into()),
                body: "测试正文\n".into(),
                properties: Some(init_props),
                tags: vec!["架构".into()],
                aliases: Vec::new(),
                source: None,
            },
            target_pane: 0,
        });
    });
    assert!(poll_until(&mut live_rt, Duration::from_secs(10), |s| {
        s.kb.tabs.iter().any(|t| t.rel_path == "adr/adr-01.md")
    }));

    // Open Data View tab and wait for authoritative `kb.view.query` result!
    live_rt.update(|s, _| {
        s.kb_open_data_view(None, 0);
    });
    assert!(
        poll_until(&mut live_rt, Duration::from_secs(10), |s| {
            s.kb.focused_tab().is_some_and(|tb| {
                tb.data_view
                    .as_ref()
                    .and_then(|dv| dv.result.as_ref())
                    .is_some_and(|r| {
                        r.rows
                            .iter()
                            .any(|row| row.note.rel_path == "adr/adr-01.md")
                    })
            })
        }),
        "Data View query must return adr/adr-01.md from live host"
    );
    let view_tab_id = live_rt.state.kb.focused_tab().expect("dv tab").id.clone();
    let rev1 = live_rt
        .state
        .kb
        .focused_tab()
        .and_then(|tb| tb.data_view.as_ref())
        .and_then(|dv| dv.result.as_ref())
        .and_then(|r| {
            r.rows
                .iter()
                .find(|row| row.note.rel_path == "adr/adr-01.md")
        })
        .expect("adr row")
        .note
        .revision;

    // Move Board card from `proposed` -> `accepted` via live `kb.note.update`!
    live_rt.update(|s, _| {
        s.kb_data_view_set_layout(&view_tab_id, KbViewLayout::Board);
        s.kb_data_view_move_board_card(
            &view_tab_id,
            &kb_id,
            "adr/adr-01.md".into(),
            rev1,
            "status".into(),
            Some("accepted".into()),
        );
    });
    assert!(
        poll_until(&mut live_rt, Duration::from_secs(10), |_| {
            std::fs::read_to_string(kb_path.join("adr/adr-01.md"))
                .is_ok_and(|raw| raw.contains("status: accepted"))
        }),
        "Board column move must persist `status: accepted` directly to disk YAML!"
    );

    // Template apply (`kb.template.list` + `kb.template.apply`) live roundtrip!
    std::fs::create_dir_all(kb_path.join(".pigcode-kb").join("templates"))
        .expect("create templates dir");
    std::fs::write(
        kb_path.join(".pigcode-kb").join("templates").join("rfc.md"),
        "---\ntitle: \"{{title}}\"\n---\n# {{title}}\n\nOwner: {{owner}}\n",
    )
    .expect("write template");
    live_rt.update(|s, _| {
        s.kb_refresh_kb_contents(&kb_id);
    });
    assert!(
        poll_until(&mut live_rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| c.templates.iter().any(|tpl| tpl.slug == "rfc"))
        }),
        "kb.template.list must pick up .pigcode-kb/templates/rfc.md"
    );
    live_rt.update(|s, _| {
        s.kb_open_apply_template_modal();
        s.kb_select_template_for_apply("rfc");
        s.kb.template_apply_draft
            .target_rel_path
            .replace_text("rfcs/rfc-applied.md");
        s.kb.template_apply_draft.title.replace_text("RFC 模板实测");
        if let Some(ed) = s.kb.template_apply_draft.extra_vars.get_mut("owner") {
            ed.replace_text("核心架构组");
        }
        s.kb_submit_apply_template();
    });
    assert!(
        poll_until(&mut live_rt, Duration::from_secs(10), |_| {
            kb_path.join("rfcs/rfc-applied.md").is_file()
        }),
        "kb.template.apply must create rfcs/rfc-applied.md on disk"
    );
    let tpl_disk =
        std::fs::read_to_string(kb_path.join("rfcs/rfc-applied.md")).expect("read applied tpl");
    assert!(
        tpl_disk.contains("RFC 模板实测") && tpl_disk.contains("核心架构组"),
        "applied template must substitute title & custom variables (got:\n{tpl_disk})"
    );

    // Delete NoteType cleanup roundtrip.
    live_rt.update(|s, _| s.kb_delete_note_type("adr"));
    assert!(
        poll_until(&mut live_rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| !c.note_types.iter().any(|nt| nt.slug == "adr"))
        }),
        "deleting NoteType must sync cleanly"
    );
}

#[test]
fn kb_slice6_composer_kb_mentions_send_to_thread_and_live_distill() {
    use pigcode_protocol::{ProjectId, ThreadId};

    let (_profile_dir, mut rt) = start_live_kb_runtime();
    let host_id = rt.state.local_host_id.clone().expect("local host id");
    let kb_dir = tempfile::tempdir().expect("temp kb dir");
    let kb_path = kb_dir.path().join("s6-kb");

    // 1. Explicit opt-out discipline: Composer has ZERO KB mention candidates when disabled!
    rt.update(|s, _| {
        s.settings.kb_enabled = false;
        s.kb_env_override = None;
        s.kb_rebuild_composer_kb_mentions();
    });
    assert!(rt.state.composer.available_kb_mentions.is_empty());

    // 2. Enable KB, create KB + note with folder/tags, verify `@` KB mention completion & structured submit prefix!
    rt.update(|s, _| {
        s.settings.kb_enabled = true;
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbCreate {
            host_id: host_id.clone(),
            params: KbCreateParams {
                name: "架构研发库".into(),
                root_path: Some(kb_path.to_string_lossy().into_owned()),
                description: Some("核心设计规范".into()),
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.active_kb().is_some()
    }));
    let kb_id = rt.state.kb.active_kb_id.clone().expect("active kb id");

    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::KbNoteCreate {
            host_id: host_id.clone(),
            params: KbNoteCreateParams {
                receipt_id: None,
                kb_id: kb_id.clone(),
                rel_path: "adr/sync-design.md".into(),
                title: Some("sync-design".into()),
                note_type: None,
                body: "同步架构说明\n".into(),
                properties: None,
                tags: vec!["架构/同步".into()],
                aliases: Vec::new(),
                source: None,
            },
            target_pane: 0,
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.composer
            .available_kb_mentions
            .iter()
            .any(|m| m.target == "adr/sync-design.md")
    }));
    // All 4 hydrated kinds (KB, Note, Folder, Tag) must be available!
    assert!(
        rt.state
            .composer
            .available_kb_mentions
            .iter()
            .any(|m| m.kind == crate::composer::KbMentionKind::Kb)
    );
    assert!(
        rt.state
            .composer
            .available_kb_mentions
            .iter()
            .any(|m| m.kind == crate::composer::KbMentionKind::Note)
    );
    assert!(
        rt.state
            .composer
            .available_kb_mentions
            .iter()
            .any(|m| m.kind == crate::composer::KbMentionKind::Folder)
    );
    assert!(
        rt.state
            .composer
            .available_kb_mentions
            .iter()
            .any(|m| m.kind == crate::composer::KbMentionKind::Tag)
    );

    // Type `@note:sync` in Composer -> candidate matches -> select -> removable chip -> submit formats prefix!
    rt.update(|s, _| {
        s.composer.edit.replace_text("@note:sync");
        s.composer.edit.set_caret(s.composer.edit.text.len());
        let cands = s.composer.filtered_candidates();
        let chosen = cands
            .iter()
            .find(|c| c.id.starts_with("kbref:note:"))
            .expect("@note candidate must appear")
            .id
            .clone();
        assert!(s.composer.apply_candidate(&chosen));
        assert_eq!(s.composer.pending_kb_mentions.len(), 1);
        s.composer.edit.insert("请帮我评审这篇同步规范");
        assert!(s.composer.submit());
    });
    let sent = rt.state.composer.messages.last().expect("sent msg");
    assert!(
        sent.text.contains("[知识库引用:") && sent.text.contains("adr/sync-design.md"),
        "submitted message must include structured KB reference hint, got: {}",
        sent.text
    );
    // Verify whitespace-containing paths are quoted to match `pigcode-host/src/kb/prompt.rs`.
    let spaced_prefix =
        crate::composer::format_kb_mentions_instruction_prefix(&[crate::composer::KbMentionRef {
            anchor: None,
            host_id: "local".into(),
            note_key: None,
            content_sha256: None,
            id: "note:kb_1:notes/My Spec.md".into(),
            kind: crate::composer::KbMentionKind::Note,
            kb_id: "kb_1".into(),
            kb_name: "工程库".into(),
            target: "notes/My Spec.md".into(),
            display_label: "My Spec".into(),
            description: "工程库 · notes/My Spec.md".into(),
        }]);
    assert!(
        spaced_prefix.contains("@note:\"notes/My Spec.md\""),
        "paths with spaces must be quoted for Host parse_kb_prompt_mentions (got: {spaced_prefix})"
    );

    // 3. `发送到会话` (`kb_send_tab_to_thread`) switches to Home with pre-attached `@note:` chip!
    let note_tab_id = rt
        .state
        .kb
        .tabs
        .iter()
        .find(|t| t.rel_path == "adr/sync-design.md")
        .expect("note tab")
        .id
        .clone();
    rt.update(|s, tx| {
        s.kb_send_tab_to_thread(&note_tab_id, tx);
    });
    assert_eq!(rt.state.nav, PrimaryNav::Home);
    assert_eq!(rt.state.composer.pending_kb_mentions.len(), 1);
    assert_eq!(
        rt.state.composer.pending_kb_mentions[0].target,
        "adr/sync-design.md"
    );

    // 4. Live Thread -> KB Distill (`kb.distill.preview` + `kb.distill.commit`) roundtrip!
    let proj_dir = tempfile::tempdir().expect("temp proj dir");
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::ProjectAdd {
            host_id: host_id.clone(),
            root_path: proj_dir.path().to_string_lossy().into_owned(),
            name: Some("DistillTestProj".into()),
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.projects.iter().any(|p| p.name == "DistillTestProj")
    }));
    let proj_id = rt
        .state
        .projects
        .iter()
        .find(|p| p.name == "DistillTestProj")
        .expect("proj")
        .id
        .clone();
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::ThreadCreate {
            kb_refs: Vec::new(),
            local_send_id: 9001,
            host_id: host_id.clone(),
            project_id: ProjectId(proj_id.clone()),
            worktree_id: None,
            instance_id: "claude".into(),
            model_id: None,
            effort: None,
            permission_mode: pigcode_protocol::PermissionMode::default(),
            plan_mode: false,
            text: "请总结本次知识库图谱与审批流设计".into(),
            images: Vec::new(),
            skill_refs: Vec::new(),
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        !s.threads.is_empty()
    }));
    let th_id = rt.state.threads[0].id.clone();

    rt.update(|s, _| {
        s.kb_open_distill_modal(
            ThreadId(th_id.clone()),
            None,
            "## 沉淀结论\n\n采用空间哈希力导向布局与单卡审批。".into(),
        );
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.distill.open && !s.kb.distill.loading
    }));
    rt.frame(0.0);
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(
        nameless.is_empty(),
        "Distill modal must have 0 nameless a11y controls: {nameless:?}"
    );

    rt.update(|s, _| {
        s.kb.distill.title_edit.replace_text("会话沉淀测试笔记");
        s.kb.distill
            .rel_path_edit
            .replace_text("inbox/distilled-verify.md");
        s.kb.distill.tags_edit.replace_text("架构, 沉淀");
        s.kb.distill.body_edit.replace_text("验证沉淀落盘内容。\n");
        s.kb_submit_distill_commit();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            !s.kb.distill.open
                && s.nav == PrimaryNav::KnowledgeBase
                && s.kb
                    .tabs
                    .iter()
                    .any(|t| t.rel_path == "inbox/distilled-verify.md")
        }),
        "kb.distill.commit must persist note on disk and open it in KB workspace"
    );
    let distilled_disk =
        std::fs::read_to_string(kb_path.join("inbox/distilled-verify.md")).expect("read distilled");
    assert!(
        distilled_disk.contains(&th_id),
        "distilled note YAML frontmatter must carry source thread provenance ({th_id}), got:\n{distilled_disk}"
    );
    rt.frame(0.1);
    let pane = rt.state.kb.active_pane;
    rt.click(&format!("kb-btn-more-p{pane}"));
    rt.frame(0.2);
    let key = format!("kb-menu-origin-p{pane}");
    assert!(
        rt.find(&key).is_some(),
        "saved source must be reachable from the note"
    );
    rt.click(&key);
    rt.frame(0.3);
    assert_eq!(rt.state.nav, PrimaryNav::Home);
    assert!(matches!(&rt.state.home_view,crate::state::HomeView::Thread(id) if id==&th_id));
}

#[test]
fn kb_slice6_batch_approval_card_partial_exclusion_and_a11y() {
    use pigcode_protocol::{
        ApprovalPayload, PendingRequestKind, PendingRequestView, RequestId, RunId, ThreadId,
    };
    use serde_json::json;

    use crate::ui::kb::approval_card::{
        encode_kb_batch_approval_reason, is_kb_write_approval, parse_kb_approval_data,
    };

    // 1. Verify exact #117 contract parsing across single-op rename & schema delete as well as batch.
    let rename_req = PendingRequestView {
        id: RequestId("req_rename_1".into()),
        thread_id: ThreadId("th_rename_1".into()),
        run_id: RunId("run_rename_1".into()),
        kind: PendingRequestKind::Approval,
        approval: Some(ApprovalPayload {
            tool_name: "kb_rename_note".into(),
            summary: Some("重命名 ADR 并更新 7 处引用".into()),
            command: None,
            input: Some(json!({
                "kind": "kb_batch_diff",
                "tool": "kb_rename_note",
                "kbId": "kb_1",
                "kbName": "工程库",
                "highRisk": true,
                "allowPartialExclusion": false,
                "items": [{
                    "index": 0,
                    "op": "rename_note",
                    "relPath": "adr/0003.md",
                    "targetRelPath": "decisions/0003.md",
                    "highRisk": true,
                    "affectedBacklinks": 7,
                    "addedLines": 0,
                    "removedLines": 0,
                    "diff": "--- adr/0003.md\n+++ decisions/0003.md"
                }]
            })),
            risk_level: Some("high".into()),
            allows_session_grant: false,
        }),
        questions: None,
        created_at: "2026-12-08T10:00:00Z".into(),
    };
    assert!(is_kb_write_approval(&rename_req));
    let parsed = parse_kb_approval_data(&rename_req).expect("parsed rename");
    assert!(!parsed.is_batch);
    assert!(parsed.high_risk);
    assert_eq!(parsed.items.len(), 1);
    assert_eq!(
        parsed.items[0].path_label,
        "adr/0003.md → decisions/0003.md"
    );
    assert_eq!(parsed.items[0].op_label, "重命名");

    let schema_del_req = PendingRequestView {
        id: RequestId("req_schema_del".into()),
        thread_id: ThreadId("th_schema_del".into()),
        run_id: RunId("run_schema_del".into()),
        kind: PendingRequestKind::Approval,
        approval: Some(ApprovalPayload {
            tool_name: "kb_upsert_schema".into(),
            summary: None,
            command: None,
            input: Some(json!({
                "kind": "kb_batch_diff",
                "tool": "kb_upsert_schema",
                "kbId": "kb_1",
                "kbName": "工程库",
                "highRisk": true,
                "allowPartialExclusion": false,
                "items": [{
                    "index": 0,
                    "op": "delete_type",
                    "schemaKind": "note_type",
                    "schemaSlug": "legacy-doc",
                    "highRisk": true,
                    "diff": "--- .pigcode-kb/types/legacy-doc.json\n+++ /dev/null"
                }]
            })),
            risk_level: Some("high".into()),
            allows_session_grant: false,
        }),
        questions: None,
        created_at: "2026-12-08T10:00:00Z".into(),
    };
    let parsed_del = parse_kb_approval_data(&schema_del_req).expect("parsed delete_type");
    assert!(parsed_del.high_risk);
    assert_eq!(parsed_del.items[0].op_label, "删类型");
    assert_eq!(parsed_del.items[0].path_label, "笔记类型：legacy-doc");

    // 2. Verify partial exclusion JSON wire encoding matches `pigcode-host` #117 spec 1:1.
    assert_eq!(encode_kb_batch_approval_reason(&[]), None);
    assert_eq!(
        encode_kb_batch_approval_reason(&[2, 0, 2]).as_deref(),
        Some("{\"excludedIndices\":[0,2]}")
    );

    // 3. Render Batch KB Diff Approval Card in Light & Dark modes, toggle item exclusion & diff expand, verify 0 nameless controls!
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        let mut state = DesktopState {
            theme_mode: mode,
            ..DesktopState::default()
        };
        state.load_kb_approval_diff_scene_fixture();
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
        rt.frame(0.0);
        assert!(
            rt.find("kb-batch-approval-card-req_kb_batch_01").is_some(),
            "Batch KB approval card must render in {mode:?}"
        );
        assert!(rt.find("kb-approval-item-check-0").is_some());
        assert!(rt.find("kb-approval-item-check-2").is_some());
        assert!(rt.find("kb-approval-approve-btn").is_some());
        assert!(rt.find("kb-approval-deny-btn").is_some());

        let mut nameless = Vec::new();
        collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
        assert!(
            nameless.is_empty(),
            "Batch KB Diff Approval Card ({mode:?}) must have 0 nameless a11y controls: {nameless:?}"
        );

        // Uncheck item 2 (delete) & expand item 1 diff.
        rt.update(|s, _| {
            s.kb_approval_toggle_item_excluded("req_kb_batch_01", 2, Some(0), &[0, 1, 2]);
            s.kb_approval_toggle_item_expanded("req_kb_batch_01", 1, Some(0));
        });
        rt.frame(0.0);
        assert!(rt.state.kb.approval_ui.excluded_indices.contains(&2));
        assert!(rt.state.kb.approval_ui.expanded_indices.contains(&1));
    }
}

#[test]
fn kb_slice56_verifier_regressions_ascii_slug_distill_error_and_template_vars() {
    use std::collections::BTreeMap;

    use pigcode_protocol::kb::{KbDistillDraft, KbId, KbNoteSource};
    use pigcode_protocol::{ProjectId, ThreadId};

    use crate::host_bridge::BridgeEvent;
    use crate::ui::kb::sync::slugify_kb_ascii_slug;

    // 1. P1 Regression: pure-Chinese / symbol-only view & type names ALWAYS produce ASCII slugs
    //    passing `pigcode_kb::validate_slug`!
    for (raw, fb) in [
        ("架构决策看板", "view"),
        ("会议纪要", "type"),
        ("---架构---", "view"),
        ("..bad..", "type"),
        ("ADR 决策-v2", "type"),
    ] {
        let slug = slugify_kb_ascii_slug(raw, fb);
        assert!(
            pigcode_kb::validate_slug(&slug).is_ok(),
            "slugified `{raw}` -> `{slug}` must pass pigcode_kb::validate_slug"
        );
    }

    // 2. Live host roundtrip: pure-Chinese NoteType ("会议纪要") & pure-Chinese Data View ("架构决策看板"),
    //    plus Apply Template modal rendering custom `{{owner}}` & `{{team}}` inputs with 0 nameless a11y,
    //    plus Distill commit conflict error recovery & stale preview guard!
    let (_profile_dir, mut rt) = start_live_kb_runtime();
    let host_id = rt.state.local_host_id.clone().expect("local host id");
    let kb_dir = tempfile::tempdir().expect("temp kb dir");
    let kb_path = kb_dir.path().join("reg-kb");

    rt.update(|s, _| {
        s.open_kb_workspace();
        s.send_bridge(BridgeCommand::KbCreate {
            host_id: host_id.clone(),
            params: KbCreateParams {
                name: "回归校验库".into(),
                root_path: Some(kb_path.to_string_lossy().into_owned()),
                description: None,
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ApprovalWrite),
                trash_retention_days: None,
            },
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.active_kb().is_some()
    }));
    let kb_id = rt.state.kb.active_kb_id.clone().expect("active kb id");

    // 2a. Pure-Chinese NoteType (`会议纪要`, blank slug) persists cleanly via `kb.type.upsert`.
    rt.update(|s, _| {
        s.kb_open_manage_types_modal();
        s.kb_reset_type_editor_draft();
        s.kb.type_editor_draft.name.replace_text("会议纪要");
        s.kb_submit_note_type();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| c.note_types.iter().any(|nt| nt.name == "会议纪要"))
        }),
        "pure-Chinese NoteType must succeed via ASCII slug on live pigcode-host"
    );

    // 2b. Pure-Chinese Data View (`架构决策看板`) persists cleanly via `kb.view.upsert`.
    rt.update(|s, _| {
        s.kb_open_create_view_modal();
        s.kb.view_create_draft.name.replace_text("架构决策看板");
        s.kb_submit_create_view();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| c.views.iter().any(|v| v.name == "架构决策看板"))
        }),
        "pure-Chinese Data View must succeed via ASCII slug on live pigcode-host"
    );

    // 3. P2 Regression: Apply Template modal renders explicit inputs for custom `{{var}}` fields!
    std::fs::create_dir_all(kb_path.join(".pigcode-kb").join("templates"))
        .expect("create templates dir");
    std::fs::write(
        kb_path
            .join(".pigcode-kb")
            .join("templates")
            .join("design.md"),
        "# {{title}}\n\nOwner: {{owner}}\nTeam: {{team}}\n",
    )
    .expect("write template");
    rt.update(|s, _| s.kb_refresh_kb_contents(&kb_id));
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.caches
            .get(&kb_id)
            .is_some_and(|c| c.templates.iter().any(|tpl| tpl.slug == "design"))
    }));
    rt.update(|s, _| {
        s.kb_open_apply_template_modal();
        s.kb_select_template_for_apply("design");
    });
    rt.frame(0.0);
    assert!(
        rt.find("kb-tpl-var-owner").is_some(),
        "Apply Template modal must render input for custom {{owner}} variable"
    );
    assert!(
        rt.find("kb-tpl-var-team").is_some(),
        "Apply Template modal must render input for custom {{team}} variable"
    );
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
    assert!(
        nameless.is_empty(),
        "Apply Template modal with custom vars must have 0 nameless controls: {nameless:?}"
    );
    rt.update(|s, _| s.kb.manage_modal = None);

    // 4. P1 Regression: Distill error recovery + stale multi-KB preview guard!
    let proj_dir = tempfile::tempdir().expect("proj dir");
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::ProjectAdd {
            host_id: host_id.clone(),
            root_path: proj_dir.path().to_string_lossy().into_owned(),
            name: Some("DistillErrProj".into()),
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.projects.iter().any(|p| p.name == "DistillErrProj")
    }));
    let proj_id = rt
        .state
        .projects
        .iter()
        .find(|p| p.name == "DistillErrProj")
        .expect("proj")
        .id
        .clone();
    rt.update(|s, _| {
        s.send_bridge(BridgeCommand::ThreadCreate {
            kb_refs: Vec::new(),
            local_send_id: 9002,
            host_id: host_id.clone(),
            project_id: ProjectId(proj_id.clone()),
            worktree_id: None,
            instance_id: "claude".into(),
            model_id: None,
            effort: None,
            permission_mode: pigcode_protocol::PermissionMode::default(),
            plan_mode: false,
            text: "测试沉淀重名错误恢复".into(),
            images: Vec::new(),
            skill_refs: Vec::new(),
        });
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        !s.threads.is_empty()
    }));
    let th_id = rt.state.threads[0].id.clone();

    // Seed an existing note at `inbox/existing.md` so the first commit triggers a real Host Conflict error!
    std::fs::create_dir_all(kb_path.join("inbox")).expect("inbox dir");
    std::fs::write(kb_path.join("inbox/existing.md"), "existing content\n").expect("seed existing");

    rt.update(|s, _| {
        s.kb_open_distill_modal(ThreadId(th_id.clone()), None, "初版正文".into());
    });
    assert!(poll_until(&mut rt, Duration::from_secs(10), |s| {
        s.kb.distill.open && !s.kb.distill.loading
    }));

    // 4a. Stale preview from another KB MUST be ignored without overwriting edited title/body!
    rt.update(|s, _| {
        s.kb.distill.title_edit.replace_text("保留的用户标题");
        s.kb.distill.body_edit.replace_text("保留的用户正文");
        let _ = s.kb_apply_bridge_event(BridgeEvent::KbDistillPreviewLoaded {
            request_id: uuid::Uuid::new_v4(),
            draft: Ok(Box::new(KbDistillDraft {
                extraction: None,
                kb_id: KbId("kb_stale_other".into()),
                suggested_rel_path: "inbox/stale.md".into(),
                title: "过期标题".into(),
                note_type: None,
                tags: Vec::new(),
                properties: BTreeMap::new(),
                body: "过期正文".into(),
                source: KbNoteSource::default(),
                diagnostics: Vec::new(),
            })),
        });
    });
    assert_eq!(rt.state.kb.distill.title_edit.text, "保留的用户标题");
    assert_eq!(rt.state.kb.distill.body_edit.text, "保留的用户正文");

    // 4b. Submitting duplicate `inbox/existing.md` returns Host error -> MUST reset `committing = false`!
    rt.update(|s, _| {
        s.kb.distill.rel_path_edit.replace_text("inbox/existing.md");
        s.kb_submit_distill_commit();
    });
    assert!(rt.state.kb.distill.committing);
    // Neither a background failure nor the previous modal's response may end this commit.
    rt.update(|s, _| {
        s.apply_bridge_event(BridgeEvent::Error("后台刷新失败".into()));
        let _ = s.kb_apply_bridge_event(BridgeEvent::KbDistillCommitted {
            request_id: uuid::Uuid::new_v4(),
            host_id: s.kb.distill.host_id.clone().unwrap(),
            kb_id: s.kb.distill.kb_id.clone().unwrap(),
            note: Err("上一份草稿".into()),
        });
    });
    assert!(rt.state.kb.distill.committing);
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.distill.open && !s.kb.distill.committing
        }),
        "duplicate rel_path RPC error must reset distill.committing = false (no deadlock!)"
    );

    // 4c. Changing path to `inbox/recovered.md` and retrying commit MUST succeed cleanly!
    rt.update(|s, _| {
        s.kb.distill
            .rel_path_edit
            .replace_text("inbox/recovered.md");
        s.kb_submit_distill_commit();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            !s.kb.distill.open && kb_path.join("inbox/recovered.md").is_file()
        }),
        "retrying distill commit after fixing conflicting rel_path must persist inbox/recovered.md"
    );
}

fn element_rect(rt: &Runtime<DesktopState>, key: &str) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key))
        .map(|el| el.rect)
}

#[test]
fn kb_graph_filter_tags_wrap_in_popover() {
    // 1. Global Graph filter popover with 10 tags MUST flex-wrap inside popover bounds (zero right overflow!).
    let mut g_state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    g_state.load_kb_graph_scene_fixture();
    if let Some(tb) = g_state.kb.tab_by_id_mut("kbtab-graph")
        && let Some(g) = tb.graph.as_mut()
    {
        g.filter_popover_open = true;
    }
    let mut rt_g = Runtime::new(g_state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt_g.frame(0.0);
    let pop_rect = element_rect(&rt_g, "kb-graph-filter-popover").expect("graph filter popover");
    let mut checked_tags = 0usize;
    for el in rt_g.elements() {
        if let Some(key) = el.key.as_deref()
            && key.starts_with("kb-gf-tag-")
        {
            checked_tags += 1;
            assert!(
                el.rect[0] + el.rect[2] <= pop_rect[0] + pop_rect[2] + 1.0,
                "tag chip `{key}` rect {:?} overflowed popover rect {pop_rect:?}",
                el.rect
            );
        }
    }
    assert!(
        checked_tags >= 4,
        "expected >=4 tag chips in graph filter popover, found {checked_tags}"
    );
}

#[test]
fn kb_data_view_card_clips_properties_and_localizes_counts() {
    use pigcode_protocol::kb::KbViewLayout;
    // 2. Data View Card mode with 5+ properties + tags MUST stay inside card bounds & map `$backlink_count` -> `反链`!
    let mut dv_state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    dv_state.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    if let Some(tb) = dv_state.kb.tab_by_id_mut("kbtab-dataview")
        && let Some(dv) = tb.data_view.as_mut()
    {
        dv.view.columns.push("$backlink_count".into());
        if let Some(res) = dv.result.as_mut() {
            res.columns.push("$backlink_count".into());
            for row in &mut res.rows {
                row.values.insert("$backlink_count".into(), Value::from(3));
                row.values
                    .insert("priority".into(), Value::String("P0-紧急核心架构".into()));
                row.values.insert("reviewed".into(), Value::Bool(true));
                row.values
                    .insert("quarter".into(), Value::String("2026-Q4".into()));
            }
        }
    }
    let mut rt_dv = Runtime::new(dv_state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt_dv.frame(0.0);
    let table_els = rt_dv.elements();
    let backlinks_th = table_els
        .iter()
        .find(|el| el.key.as_deref() == Some("kb-dv-th-p0-$backlink_count"))
        .expect("$backlink_count column header");
    assert_eq!(
        backlinks_th.label.as_deref(),
        Some("按 反链 排序"),
        "table header must map $backlink_count to 反链"
    );
    for el in &table_els {
        if let Some(txt) = el.text.as_deref() {
            assert!(
                !txt.contains("$backlink_count"),
                "raw $backlink_count leaked into visible text: {txt}"
            );
        }
        if let Some(lbl) = el.label.as_deref() {
            assert!(
                !lbl.contains("$backlink_count"),
                "raw $backlink_count leaked into visible label: {lbl}"
            );
        }
    }

    rt_dv.update(|s, _| {
        if let Some(tb) = s.kb.tab_by_id_mut("kbtab-dataview")
            && let Some(dv) = tb.data_view.as_mut()
        {
            dv.view.layout = KbViewLayout::Card;
        }
    });
    rt_dv.frame(0.0);
    let dv_els = rt_dv.elements();
    let card_a_el = dv_els
        .iter()
        .find(|el| el.key.as_deref() == Some("kb-dv-card-p0-adr/ADR-0001 知识库架构总览.md"))
        .expect("card 1");
    let card_a = card_a_el.rect;
    let card_b = element_rect(
        &rt_dv,
        "kb-dv-card-p0-adr/ADR-0002 原生行内 Live Preview 渲染策略.md",
    )
    .expect("card 2");
    assert!(
        card_a[0] + card_a[2] <= card_b[0] + 0.5,
        "adjacent cards must never overlap: card_a={card_a:?}, card_b={card_b:?}"
    );
    let card_a_prefix = format!("{}/", card_a_el.path);
    for child in dv_els
        .iter()
        .filter(|el| el.path.starts_with(&card_a_prefix))
    {
        assert!(
            child.rect[0] + child.rect[2] <= card_a[0] + card_a[2] + 1.0,
            "card child `{}` ({:?}) overflowed card bounds {card_a:?}",
            child.path,
            child.rect
        );
    }
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt_dv.accessibility_json(), &mut nameless);
    assert!(nameless.is_empty(), "Card view a11y: {nameless:?}");
}

#[test]
fn kb_distill_long_body_leaves_actions_visible() {
    // 3. Distill modal with 30-line body MUST clip inside `kb-distill-body-wrap` above footer buttons!
    let mut d_state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    d_state.load_kb_workspace_scene_fixture(false);
    let long_body = (1..=30)
        .map(|i| {
            format!("第 {i} 行长沉淀内容：验证多行正文严格裁切并可内部滚动，绝不遮挡底部操作栏。")
        })
        .collect::<Vec<_>>()
        .join("\n");
    d_state.kb_open_distill_modal(
        pigcode_protocol::ThreadId("th_long_distill".into()),
        Some(pigcode_protocol::RunId(
            "run_9a40bb1f-7ae9-46c6-9f46-8093694b6de9".into(),
        )),
        long_body,
    );
    let mut rt_d = Runtime::new(d_state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt_d.frame(0.0);
    let wrap_rect = element_rect(&rt_d, "kb-distill-body-wrap").expect("body wrap");
    let commit_rect = element_rect(&rt_d, "kb-distill-commit-btn").expect("commit btn");
    assert!(
        wrap_rect[1] + wrap_rect[3] < commit_rect[1],
        "Distill body wrap ({wrap_rect:?}) must end strictly above footer commit button ({commit_rect:?})"
    );
    let mut nameless = Vec::new();
    collect_nameless_controls(&rt_d.accessibility_json(), &mut nameless);
    assert!(
        nameless.is_empty(),
        "Distill modal TextArea a11y: {nameless:?}"
    );
}

#[test]
fn kb_history_shortens_agent_identifiers() {
    use pigcode_protocol::kb::{KbSnapshotId, KbSnapshotReason, KbSnapshotSummary};
    // 4. History inspector formats long `agent:run_<uuid>` actors concisely!
    let mut h_state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    h_state.load_kb_workspace_scene_fixture(false);
    h_state.kb.inspector.open = true;
    h_state.kb.inspector.tab = KbInspectorTab::History;
    h_state.kb.inspector.history = vec![KbSnapshotSummary {
        id: KbSnapshotId("snap_agent_long".into()),
        batch_group_id: Some("bg_1".into()),
        note_key: "nk_1".into(),
        rel_path: "adr/ADR-0001 知识库架构总览.md".into(),
        revision: 2,
        reason: KbSnapshotReason::AgentWrite,
        actor: "agent:run_9a40bb1f-7ae9-46c6-9f46-8093694b6de9".into(),
        byte_size: 705,
        created_at: "2026-12-08T10:00:00Z".into(),
    }];
    let mut rt_h = Runtime::new(h_state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt_h.frame(0.0);
    let ax_hist = serde_json::to_string(&rt_h.accessibility_json()).expect("hist ax");
    assert!(
        ax_hist.contains("Agent · 9a40bb1f") && !ax_hist.contains("8093694b6de9"),
        "long agent:run_<uuid> actor must be shortened cleanly in History inspector"
    );
}

#[test]
fn kb_slice7_import_external_wizard_ui_a11y_and_entry_points() {
    use pigcode_protocol::kb::{KbAgentPolicy, KbImportSourceKind};

    // 1. Verify all 3 entry points exist: left switcher menu, KB settings General bottom row, and ⌘K palette.
    let mut state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    state.load_kb_workspace_scene_fixture(false);
    state.kb.kb_switcher_open = true;
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(
        rt.find("kb-switch-import").is_some(),
        "left header KB switcher must expose 导入外部知识库…"
    );

    rt.update(|s, _| {
        s.kb.kb_switcher_open = false;
        s.kb.settings_open = true;
        s.kb.settings_tab = KbSettingsTab::General;
    });
    rt.frame(0.0);
    assert!(
        rt.find("kb-settings-import-btn").is_some(),
        "KB Settings -> 常规 bottom row must expose 导入外部目录…"
    );

    // 2. Open modal & verify defaults (ObsidianVault + ReadOnly) + auto-fill leaf dir name + dirty lock.
    rt.update(|s, _| {
        s.kb_open_import_modal();
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state.kb.import_modal.source_kind,
        KbImportSourceKind::ObsidianVault
    );
    assert_eq!(
        rt.state.kb.import_modal.default_agent_policy,
        KbAgentPolicy::ReadOnly
    );
    assert!(rt.find("kb-import-form-body").is_some());
    assert!(rt.find("kb-import-source-path").is_some());
    assert!(rt.find("kb-import-target-name").is_some());
    assert!(rt.find("kb-import-target-root").is_some());

    // Empty submit produces inline error without sticking `importing = true`.
    rt.update(|s, _| {
        s.kb_submit_import_external();
    });
    rt.frame(0.0);
    assert!(!rt.state.kb.import_modal.importing);
    assert!(rt.state.kb.import_modal.error.is_some());
    assert!(rt.find("kb-import-error").is_some());

    // Typing source_path derives leaf folder name until user manually edits target_name.
    rt.update(|s, _| {
        s.kb.import_modal
            .source_path
            .replace_text("/tmp/demo/My-Obsidian-Vault/");
        s.kb_import_on_source_path_changed();
    });
    assert_eq!(
        rt.state.kb.import_modal.target_name.text,
        "My-Obsidian-Vault"
    );
    rt.update(|s, _| {
        s.kb.import_modal.target_name.replace_text("自定义库名");
        s.kb.import_modal.target_name_dirty = true;
        s.kb.import_modal
            .source_path
            .replace_text("/tmp/demo/Other-Vault");
        s.kb_import_on_source_path_changed();
    });
    assert_eq!(
        rt.state.kb.import_modal.target_name.text, "自定义库名",
        "manual target_name edit must not be overwritten when source_path changes"
    );

    // 3. Light + Dark Form & Completion Report scenes render with ZERO nameless a11y controls.
    for (dark, report_mode) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut s = DesktopState {
            theme_mode: if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            ..DesktopState::default()
        };
        s.load_kb_import_scene_fixture(report_mode);
        let mut rt_s = Runtime::new(s, view, (1360.0, 860.0), Env::new(true, 2.0));
        rt_s.frame(0.0);
        if report_mode {
            assert!(rt_s.find("kb-import-report-body").is_some());
            assert!(rt_s.find("kb-import-stat-notes").is_some());
            assert!(rt_s.find("kb-import-stat-assets").is_some());
            assert!(rt_s.find("kb-import-stat-links").is_some());
            assert!(rt_s.find("kb-import-warnings-list").is_some());
            assert!(rt_s.find("kb-import-report-open").is_some());
        } else {
            assert!(rt_s.find("kb-import-form-body").is_some());
            assert!(rt_s.find("kb-import-submit").is_some());
        }
        let mut nameless = Vec::new();
        collect_nameless_controls(&rt_s.accessibility_json(), &mut nameless);
        assert!(
            nameless.is_empty(),
            "Import modal (dark={dark}, report={report_mode}) had nameless controls: {nameless:?}"
        );
    }
}

#[test]
fn kb_slice7_import_external_live_host_roundtrip() {
    use pigcode_protocol::kb::{KbAgentPolicy, KbImportSourceKind};

    let (_profile_dir, mut rt) = start_live_kb_runtime();

    // Prepare a real read-only external Obsidian vault on disk with notes, relative links, asset, .obsidian, .canvas.
    let src_dir = tempfile::tempdir().expect("temp source vault");
    let dst_parent = tempfile::tempdir().expect("temp target parent");
    let dst_path = dst_parent.path().join("imported-obsidian-kb");

    std::fs::create_dir_all(src_dir.path().join(".obsidian")).expect("mkdir .obsidian");
    std::fs::create_dir_all(src_dir.path().join("adr")).expect("mkdir adr");
    std::fs::create_dir_all(src_dir.path().join("guides")).expect("mkdir guides");
    std::fs::create_dir_all(src_dir.path().join("assets")).expect("mkdir assets");

    let app_json_bytes = br#"{"attachmentFolderPath":"assets"}"#;
    let design_md_bytes = "# 架构设计\n\n核心同步模块说明。\n".as_bytes();
    let intro_md_bytes =
        "# 入门指南\n\n参见 [架构设计](../adr/design.md) 与图片 ![[diagram.png]]。\n".as_bytes();
    let canvas_bytes = br#"{"nodes":[],"edges":[]}"#;
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52,
    ];

    std::fs::write(src_dir.path().join(".obsidian/app.json"), app_json_bytes).expect("app.json");
    std::fs::write(src_dir.path().join("adr/design.md"), design_md_bytes).expect("design.md");
    std::fs::write(src_dir.path().join("guides/intro.md"), intro_md_bytes).expect("intro.md");
    std::fs::write(src_dir.path().join("overview.canvas"), canvas_bytes).expect("canvas");
    std::fs::write(src_dir.path().join("assets/diagram.png"), png_bytes).expect("diagram.png");

    // 1. Trigger import with an invalid non-existent path -> inline error, NOT stuck in importing state.
    rt.update(|s, _| {
        s.open_kb_workspace();
        s.kb_open_import_modal();
        s.kb.import_modal
            .source_path
            .replace_text("/nonexistent/pigcode-import-missing-dir");
        s.kb.import_modal.target_name.replace_text("不存在目录");
        s.kb_submit_import_external();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            !s.kb.import_modal.importing && s.kb.import_modal.error.is_some()
        }),
        "invalid source_path must clear importing flag and show inline error"
    );

    // 2. Submit real one-way import via live Host `kb.importExternal` RPC.
    rt.update(|s, _| {
        s.kb.import_modal.source_kind = KbImportSourceKind::ObsidianVault;
        s.kb.import_modal
            .source_path
            .replace_text(src_dir.path().to_string_lossy().into_owned());
        s.kb.import_modal.target_name.replace_text("实测外部迁移库");
        s.kb.import_modal.target_name_dirty = true;
        s.kb.import_modal
            .target_root_path
            .replace_text(dst_path.to_string_lossy().into_owned());
        s.kb.import_modal.default_agent_policy = KbAgentPolicy::ReadOnly;
        s.kb_submit_import_external();
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(15), |s| {
            !s.kb.import_modal.importing && s.kb.import_modal.report.is_some()
        }),
        "live host kb.importExternal must complete and populate report; error={:?}",
        rt.state.kb.import_modal.error
    );

    let report = rt
        .state
        .kb
        .import_modal
        .report
        .clone()
        .expect("import report");
    assert_eq!(report.kb.name, "实测外部迁移库");
    assert_eq!(report.kb.default_agent_policy, KbAgentPolicy::ReadOnly);
    assert_eq!(report.notes_imported, 2);
    assert_eq!(report.assets_imported, 1);
    assert!(
        report.links_rewritten >= 1,
        "relative markdown link must be rewritten: {report:?}"
    );
    assert!(
        !report.warnings.is_empty(),
        "skipped .obsidian/.canvas should produce report warnings"
    );

    // Verify source folder remained 100% read-only (zero `.pigcode-kb/`, identical bytes).
    assert!(
        !src_dir.path().join(".pigcode-kb").exists(),
        "source vault MUST NOT be modified during one-way import"
    );
    assert_eq!(
        std::fs::read(src_dir.path().join("guides/intro.md")).expect("read src intro"),
        intro_md_bytes
    );
    assert_eq!(
        std::fs::read(src_dir.path().join("adr/design.md")).expect("read src design"),
        design_md_bytes
    );

    // 3. Click 「打开知识库」 -> modal closes, imported KB selected, tree hydrates with imported notes!
    rt.update(|s, _| {
        s.kb_open_imported_kb();
    });
    rt.frame(0.0);
    assert!(rt.state.kb.manage_modal.is_none());
    assert_eq!(rt.state.kb.active_kb_id.as_ref(), Some(&report.kb.id));
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&report.kb.id)
                .is_some_and(|c| !c.tree.is_empty())
        }),
        "opening imported KB must hydrate file tree from live host"
    );
}

#[test]
fn kb_premerge_review_standards_and_edge_case_regressions() {
    use crate::host_bridge::BridgeEvent;
    use crate::state::ProjectUiItem;
    use crate::ui::kb::approval_card::parse_kb_approval_data;
    use crate::ui::kb::state::{
        KB_ASSET_CACHE_MAX_BYTES, KB_ASSET_CACHE_MAX_ENTRIES, KbCachedAsset, KbManageModal,
    };
    use pigcode_protocol::kb::{KbAgentPolicy, KbId, KbProjectMount};
    use pigcode_protocol::{
        ApprovalPayload, HostId, PendingRequestKind, PendingRequestView, ProjectId, RequestId,
        RunId, ThreadId,
    };

    // 1. Multiple mounted same-host projects in Settings -> Agent MUST emit distinct Rune keys.
    let mut state = DesktopState {
        theme_mode: ThemeMode::Light,
        ..DesktopState::default()
    };
    state.load_kb_workspace_scene_fixture(true);
    state.kb.settings_tab = KbSettingsTab::Agent;
    let host_id = state
        .kb
        .active_host_id
        .clone()
        .unwrap_or_else(|| HostId("host_local".into()));
    state.projects = vec![
        ProjectUiItem {
            id: "proj_alpha".into(),
            host_id: host_id.0.clone(),
            name: "Alpha".into(),
            root_path: Some("/tmp/alpha".into()),
            is_git: true,
            default_branch: Some("main".into()),
        },
        ProjectUiItem {
            id: "proj_beta".into(),
            host_id: host_id.0.clone(),
            name: "Beta".into(),
            root_path: Some("/tmp/beta".into()),
            is_git: true,
            default_branch: Some("main".into()),
        },
    ];
    if let Some(active_id) = state.kb.active_kb_id.clone()
        && let Some(kb) = state.kb.kbs.iter_mut().find(|k| k.id == active_id)
    {
        kb.mounted_projects = vec![
            KbProjectMount {
                project_id: ProjectId("proj_alpha".into()),
                agent_policy_override: Some(KbAgentPolicy::ReadOnly),
                mounted_at: "2026-12-08T00:00:00Z".into(),
            },
            KbProjectMount {
                project_id: ProjectId("proj_beta".into()),
                agent_policy_override: Some(KbAgentPolicy::ApprovalWrite),
                mounted_at: "2026-12-08T00:00:00Z".into(),
            },
        ];
    }
    let mut rt = Runtime::new(state, view, (1360.0, 860.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(rt.find("kb-mount-policy-proj_alpha").is_some());
    assert!(rt.find("kb-mount-policy-proj_beta").is_some());

    // 2. Global Esc must NOT close ImportExternal while `importing == true`, and unrelated
    //    `BridgeEvent::Error` must NOT abort `importing`; `KbImportFailed` cleanly recovers.
    rt.update(|s, tx| {
        s.kb.settings_open = false;
        s.kb_open_import_modal();
        s.kb.import_modal.importing = true;
        let esc = rune::KeyEvent {
            key: rune::Key::Escape,
            mods: Mods::default(),
        };
        assert!(crate::ui::handle_global_shortcut(s, &esc, tx));
        assert!(
            matches!(s.kb.manage_modal, Some(KbManageModal::ImportExternal)),
            "global Esc must not dismiss ImportExternal while importing"
        );
        s.apply_bridge_event(BridgeEvent::Error("无关远端主机超时".into()));
        assert!(
            s.kb.import_modal.importing && s.kb.import_modal.error.is_none(),
            "unrelated BridgeEvent::Error must not interrupt in-flight import"
        );
        s.apply_bridge_event(BridgeEvent::KbImportFailed {
            error: "导入外部知识库失败: 目录不存在".into(),
        });
        assert!(!s.kb.import_modal.importing);
        assert!(s.kb.import_modal.error.is_some());
        assert!(crate::ui::handle_global_shortcut(s, &esc, tx));
        assert!(
            s.kb.manage_modal.is_none(),
            "global Esc must close ImportExternal once importing is false"
        );
    });

    // 3. `asset_cache` enforces both max-entries (64) and max-bytes (64 MiB) + per-KB eviction.
    let kb1 = KbId("kb_cap_1".into());
    let kb2 = KbId("kb_cap_2".into());
    rt.update(|s, _| {
        for i in 0..(KB_ASSET_CACHE_MAX_ENTRIES + 12) {
            s.kb.insert_cached_asset(
                (kb1.clone(), format!("assets/img_{i}.png")),
                KbCachedAsset {
                    sha256: format!("sha_{i}"),
                    byte_size: 1024,
                    image: None,
                },
            );
        }
        assert_eq!(s.kb.asset_cache.len(), KB_ASSET_CACHE_MAX_ENTRIES);
        assert!(
            !s.kb
                .asset_cache
                .contains_key(&(kb1.clone(), "assets/img_0.png".into()))
        );

        // Inserting large 40 MiB assets evicts older ones to stay under 64 MiB.
        s.kb.insert_cached_asset(
            (kb2.clone(), "assets/huge_1.png".into()),
            KbCachedAsset {
                sha256: "h1".into(),
                byte_size: 40 * 1024 * 1024,
                image: None,
            },
        );
        s.kb.insert_cached_asset(
            (kb2.clone(), "assets/huge_2.png".into()),
            KbCachedAsset {
                sha256: "h2".into(),
                byte_size: 40 * 1024 * 1024,
                image: None,
            },
        );
        assert!(
            s.kb.asset_cache_bytes <= KB_ASSET_CACHE_MAX_BYTES || s.kb.asset_cache.len() == 1,
            "byte cap must evict stale assets"
        );
        s.kb.evict_cached_assets_for_kb(&kb2);
        assert!(!s.kb.asset_cache.keys().any(|(kid, _)| kid == &kb2));
    });

    // 4. Glossary compliance: `kb_upsert_schema` approval card uses `笔记类型` (no `Schema`),
    //    and center workspace labels use `笔记` (no `文档`).
    let schema_approval = PendingRequestView {
        id: RequestId("req_schema_gloss".into()),
        thread_id: ThreadId("th_1".into()),
        run_id: RunId("run_1".into()),
        kind: PendingRequestKind::Approval,
        approval: Some(ApprovalPayload {
            tool_name: "kb_upsert_schema".into(),
            summary: None,
            command: None,
            input: Some(serde_json::json!({"kbId": "kb_1", "op": "upsert_type", "slug": "adr"})),
            risk_level: None,
            allows_session_grant: false,
        }),
        questions: None,
        created_at: "2026-12-08T10:00:00Z".into(),
    };
    let parsed = parse_kb_approval_data(&schema_approval).expect("kb approval card");
    assert!(
        parsed.summary.contains("笔记类型") && !parsed.summary.contains("Schema"),
        "approval summary must use 笔记类型 instead of Schema: {}",
        parsed.summary
    );

    rt.frame(0.0);
    let ax = serde_json::to_string(&rt.accessibility_json()).expect("ax json");
    assert!(
        !ax.contains("文档标题") && !ax.contains("文档属性") && !ax.contains("文档路径"),
        "KB workspace a11y labels must use 笔记 instead of 文档"
    );
}

fn dirty_note_scene() -> (DesktopState, String) {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    let tab_id = state.kb.focused_tab().unwrap().id.clone();
    let tab = state.kb.tab_by_id_mut(&tab_id).unwrap();
    tab.pinned = false;
    tab.editor.reload_markdown("本地输入");
    state.kb_mark_tab_dirty(&tab_id);
    (state, tab_id)
}

#[test]
fn kb_close_waits_for_ack_and_preserves_edits_after_a_failure() {
    use crate::host_bridge::BridgeEvent;
    let (mut state, id) = dirty_note_scene();
    let pane = state.kb.active_pane;
    state.kb_close_tab(pane, &id);
    let tab = state
        .kb
        .tab_by_id(&id)
        .expect("retain draft until acknowledged");
    let seq = tab.save_in_flight_seq.expect("send final save");
    state.apply_bridge_event(BridgeEvent::KbNoteSaveFailed {
        tab_id: id.clone(),
        request_seq: seq,
        error: "连接已关闭".into(),
    });
    let tab = state.kb.tab_by_id(&id).unwrap();
    assert!(tab.dirty);
    assert!(tab.save_in_flight_seq.is_none());
    assert!(
        tab.autosave.is_none(),
        "do not retry a failed save every frame"
    );
    assert!(tab.editor.current_body_markdown().contains("本地输入"));
    assert!(tab.save_error.is_some());
    let mut rt = Runtime::new(state, view, (960.0, 620.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.find(&format!("kb-retry-save-{id}")).is_some());
}

#[test]
fn kb_manual_save_and_properties_wait_for_previous_ack_and_ignore_stale_errors() {
    use crate::host_bridge::BridgeEvent;
    let (mut state, id) = dirty_note_scene();
    state.kb_save_tab_now(&id);
    let seq = state.kb.tab_by_id(&id).unwrap().save_in_flight_seq.unwrap();
    state.kb_patch_note_property(&id, "status".into(), Value::from("done"));
    state.kb_save_tab_now(&id);
    assert_eq!(
        state.kb.tab_by_id(&id).unwrap().save_in_flight_seq,
        Some(seq)
    );
    state.apply_bridge_event(BridgeEvent::KbNoteSaveFailed {
        tab_id: id.clone(),
        request_seq: seq - 1,
        error: "旧请求".into(),
    });
    assert!(state.kb.tab_by_id(&id).unwrap().save_error.is_none());
}

#[test]
fn kb_find_in_note_keyboard_is_scoped_to_pane_and_never_changes_the_buffer() {
    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    state.kb_set_split_mode(KbSplitMode::Horizontal);
    state.kb.active_pane = 0;
    let id = state.kb.focused_tab().unwrap().id.clone();
    let markdown = "🍃 核心概念 Rust\n\n正文出现 ruST 两次 RUST\n\n第三段";
    state
        .kb
        .tab_by_id_mut(&id)
        .unwrap()
        .editor
        .reload_markdown(markdown);
    let mut rt = Runtime::new(state, view, (1200.0, 720.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        assert!(crate::ui::handle_global_shortcut(
            s,
            &KeyEvent {
                key: Key::Command('f'),
                mods: Mods {
                    cmd: true,
                    ctrl: true,
                    ..Default::default()
                },
            },
            tx
        ));
    });
    rt.frame(0.0);
    assert!(rt.find("kb-find-bar-0").is_some());
    assert!(rt.find("kb-find-bar-1").is_none());
    rt.key(KeyEvent {
        key: Key::Text("rust".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    let first = serde_json::to_string(&rt.accessibility_json()).unwrap();
    assert!(first.contains("1 / 3"), "missing first highlight");
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(
        serde_json::to_string(&rt.accessibility_json())
            .unwrap()
            .contains("2 / 3")
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            shift: true,
            ..Default::default()
        },
    });
    rt.frame(0.0);
    assert!(
        serde_json::to_string(&rt.accessibility_json())
            .unwrap()
            .contains("1 / 3")
    );
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(rt.find("kb-find-bar-0").is_none());
    let tab = rt.state.kb.tab_by_id(&id).unwrap();
    assert_eq!(tab.editor.current_raw_markdown(), markdown);
    assert!(!tab.dirty);
}

#[test]
fn kb_quick_switcher_scopes_pages_and_ignores_late_results() {
    use crate::host_bridge::{BridgeEvent, KbSearchPurpose};
    use pigcode_protocol::kb::{KbSearchHit, KbSearchResult};

    let mut state = DesktopState::default();
    state.load_kb_workspace_scene_fixture(false);
    let local = state.kb.kbs[0].clone();
    let other = state.kb.kbs[1].clone();
    let source = state.kb.caches[&local.id].note_summaries[0].clone();
    let page = |first: usize, last: usize, more: bool| {
        let hits = (first..=last)
            .map(|i| {
                let mut note = source.clone();
                note.note_key = format!("note-{i}");
                note.title = format!("示例 {i:02}");
                note.rel_path = format!("文档/示例 {i:02}.md");
                KbSearchHit {
                    kb_id: local.id.clone(),
                    note,
                    score: 1.,
                    snippet: None,
                    matched_fields: vec![],
                    matched_anchor: None,
                    matched_terms: vec![],
                    passage: None,
                }
            })
            .collect();
        KbSearchResult {
            hits,
            total_count: 34,
            next_cursor: more.then(|| "off:30".into()),
        }
    };
    state.live_mode = true;
    state.kb.quick_switcher.open = true;
    state.kb.quick_switcher.scope_all_kbs = true;
    state.kb.quick_switcher.query.replace_text("示例");
    state.kb_trigger_quick_switcher_search();
    let generation = state.kb.quick_switcher.generation;
    assert_eq!(state.kb.quick_switcher.pending_hosts.len(), 2);
    let reply = |host_id, generation, result| BridgeEvent::KbSearchLoaded {
        host_id,
        purpose: KbSearchPurpose::QuickSwitcher { generation },
        result,
    };
    state.apply_bridge_event(reply(
        local.host_id.clone(),
        generation - 1,
        Ok(page(2, 3, false)),
    ));
    assert!(state.kb.quick_switcher.results.is_empty());
    state.apply_bridge_event(reply(
        local.host_id.clone(),
        generation,
        Ok(page(1, 30, true)),
    ));
    state.apply_bridge_event(reply(
        other.host_id.clone(),
        generation,
        Err("主机离线".into()),
    ));
    assert_eq!(state.kb.quick_switcher.results.len(), 30);
    assert!(
        state
            .kb
            .quick_switcher
            .failed_hosts
            .contains(&other.host_id)
    );
    state.kb_search_next_page();
    assert_eq!(
        state.kb.quick_switcher.next_pages[&local.host_id]
            .query
            .cursor
            .as_deref(),
        Some("off:30")
    );
    state.apply_bridge_event(reply(
        local.host_id.clone(),
        generation,
        Ok(page(30, 34, false)),
    ));
    state.apply_bridge_event(reply(
        other.host_id,
        generation,
        Ok(KbSearchResult {
            hits: vec![],
            total_count: 0,
            next_cursor: None,
        }),
    ));
    assert!(state.kb.quick_switcher.failed_hosts.is_empty());
    assert!(state.kb.quick_switcher.next_pages.is_empty());
    assert_eq!(state.kb.quick_switcher.results.len(), 34);

    let mut rt = Runtime::new(state, view, (960.0, 620.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        super::quick_switcher::handle_quick_switcher_key(
            s,
            &KeyEvent {
                key: Key::Up,
                mods: Mods::default(),
            },
            tx,
        );
    });
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.kb.quick_switcher.selected_idx, 33);
    let list = element_rect(&rt, "kb-qs-results").unwrap();
    let last = element_rect(&rt, "kb-qs-item-33").unwrap();
    assert!(
        last[1] >= list[1] && last[1] + last[3] <= list[1] + list[3] + 1.,
        "{list:?} {last:?}"
    );
}

#[test]
fn kb_mention_scope_follows_destination_and_preserves_a_stale_draft() {
    use crate::state::HomeView;
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    s.home_view = HomeView::NewThread;
    s.selected_project_id = None;
    let tab = s.kb.focused_tab().unwrap();
    let (id, kb_id, host_id) = (tab.id.clone(), tab.kb_id.clone(), tab.host_id.clone());
    s.selected_host_id = host_id.0.clone();
    let kb = s.kb.kbs.iter_mut().find(|k| k.id == kb_id).unwrap();
    kb.global_enabled = false;
    kb.mounted_projects.clear();
    s.kb_rebuild_composer_kb_mentions();
    assert!(
        s.composer
            .available_kb_mentions
            .iter()
            .all(|m| m.kb_id != kb_id.0)
    );
    s.kb_send_tab_to_thread(&id, &mut rune::Tx::default());
    assert!(s.composer.pending_kb_mentions.is_empty());

    s.kb.kbs
        .iter_mut()
        .find(|k| k.id == kb_id)
        .unwrap()
        .global_enabled = true;
    s.kb_send_tab_to_thread(&id, &mut rune::Tx::default());
    s.composer.edit.replace_text("保留我输入的内容");
    assert_eq!(s.composer.pending_kb_mentions.len(), 1);
    s.live_mode = true;
    s.selected_host_id = "other-host".to_owned();
    s.refresh_composer_mcps();
    assert!(
        s.composer
            .available_kb_mentions
            .iter()
            .all(|m| m.kb_id != kb_id.0)
    );
    assert!(s.kb_block_unavailable_mentions());
    assert!(s.block_unavailable_draft());
    assert_eq!(s.composer.pending_kb_mentions.len(), 1);
    assert_eq!(s.composer.edit.text, "保留我输入的内容");
}

#[test]
fn kb_same_name_link_asks_to_disambiguate_instead_of_creating_a_third_note() {
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    let kb = s.kb.active_kb_id.clone().unwrap();
    let cache = s.kb.caches.get_mut(&kb).unwrap();
    let mut a = cache.tree[0].children[0].clone();
    a.name = "指南.md".into();
    a.title = Some("指南".into());
    a.rel_path = "adr/指南.md".into();
    let mut b = a.clone();
    b.rel_path = "guides/指南.md".into();
    b.note_key = Some("path:guides/指南.md".into());
    cache.tree[0].children.push(a);
    cache.tree[1].children.push(b);
    // Both notes are outside the first cached search page.
    cache.note_summaries.clear();
    s.kb_navigate_wikilink(&kb, "指南|指导", 0, false);
    assert!(s.kb.quick_switcher.open);
    assert_eq!(s.kb.quick_switcher.query.text, "指南");
    assert!(!s.kb.quick_switcher.scope_all_kbs);
}

#[test]
fn kb_reconnect_replaces_only_the_disconnected_hosts_subscriptions() {
    use crate::host_bridge::BridgeEvent;
    let mut s = DesktopState::default();
    s.load_kb_workspace_scene_fixture(false);
    let first = s.kb.kbs[0].clone();
    let second = s.kb.kbs[1].clone();
    for id in [&first.id, &second.id] {
        s.kb.caches.entry(id.clone()).or_default().subscribed = true;
    }
    s.live_mode = true;
    s.apply_bridge_event(BridgeEvent::HostDisconnected {
        host_id: second.host_id.clone(),
        reason: "断开连接".into(),
    });
    assert!(s.kb.caches[&first.id].subscribed);
    assert!(!s.kb.caches[&second.id].subscribed);
    s.apply_bridge_event(BridgeEvent::KbListLoaded {
        host_id: second.host_id.clone(),
        kbs: vec![second.clone()],
    });
    assert!(s.kb.caches[&second.id].subscribed);
    assert!(s.kb.caches[&first.id].subscribed);
}

mod acknowledgements;
mod ask;
mod board_pages;
mod capture;
mod chrome;
mod images;
mod input_bench;
mod input_panels;
mod link_check;
mod manual;
mod navigation;
mod panels;
mod recovery;
mod retrieval;
mod review;
mod safety;
mod session;
mod setup;
mod split;
mod tasks;
mod turns;
mod views;
mod within_note;
mod writing;
