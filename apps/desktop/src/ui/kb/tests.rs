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
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = profile_dir.path().to_path_buf();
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
    (profile_dir, rt)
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
fn kb_feature_flag_defaults_off_and_toggles_cleanly_in_settings() {
    let mut rt = Runtime::new(
        DesktopState::default(),
        view,
        (1360.0, 860.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Default config hides `PrimaryNav::KnowledgeBase` from primary rail & ⌘K palette.
    assert!(!rt.state.kb_feature_enabled());
    assert!(
        rt.find("rail-nav-kb").is_none(),
        "KB nav entry must stay hidden under default config"
    );
    let palette_before = crate::ui::command_palette::filtered_entries(&rt.state);
    assert!(
        !palette_before.iter().any(|e| e.title.contains("知识库")),
        "KB commands must stay hidden in ⌘K when flag is OFF"
    );

    // Enabling in Settings -> 通用 reveals rail entry & ⌘K commands immediately.
    rt.update(|s, _| {
        s.open_settings(SettingsSection::General);
        s.set_kb_feature_enabled(true);
    });
    rt.frame(0.0);
    assert!(rt.state.kb_feature_enabled());
    assert!(rt.find("rail-nav-kb").is_some());
    assert!(rt.find("general-labs-group").is_some());
    let palette_after = crate::ui::command_palette::filtered_entries(&rt.state);
    assert!(
        palette_after.iter().any(|e| e.title == "打开知识库"),
        "KB commands should appear in ⌘K when enabled"
    );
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
            // Backdate dirty_since past 500ms debounce so poll triggers immediately.
            tb.dirty_since = Some(Instant::now() - Duration::from_millis(KB_AUTOSAVE_DEBOUNCE_MS + 100));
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
        s.kb_patch_note_property(&alpha_tab_id, "status".into(), Value::String("accepted".into()));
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
                    && t.editor.current_raw_markdown().contains("外部编辑器写入段落")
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
        rt.find(&format!("kb-conflict-banner-{alpha_tab_id}")).is_some(),
        "inline conflict resolution banner must render in UI"
    );

    // Verify 另存为冲突副本 creates conflict copy on disk AND preserves remote in original!
    rt.update(|s, _| s.kb_resolve_conflict_save_copy(&alpha_tab_id));
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.tab_by_id(&alpha_tab_id)
                .is_some_and(|t| t.conflict.is_none() && !t.dirty)
                && s.kb.tabs.iter().any(|t| t.rel_path.contains("(冲突"))
        }),
        "save conflict copy must create a new conflict copy note and reload remote in original"
    );

    // 8. Inline Rename (`kb.note.rename`) -> backlink auto-refactor in `beta.md`!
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
            })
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
            t.conflict.as_ref().map(|c| (c.detail.expected_revision, c.detail.current_revision)),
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
            !s.kb.inspector.history.is_empty()
        }),
        "history timeline must populate with real snapshots (focused={:?}, active_pane={}, loading={})",
        rt.state.kb.focused_tab().map(|t| (t.id.clone(), t.rel_path.clone(), t.note_key.clone())),
        rt.state.kb.active_pane,
        rt.state.kb.inspector.history_loading,
    );
    let first_snap = rt.state.kb.inspector.history[0].clone();
    rt.update(|s, _| {
        s.kb_load_history_diff(kb_id.clone(), first_snap.id.clone());
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.inspector.selected_snapshot_diff.is_some()
        }),
        "history diff must load unified diff payload"
    );
    rt.update(|s, _| {
        s.kb_restore_history_snapshot(kb_id.clone(), Some(first_snap.id.clone()), None);
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.inspector.selected_snapshot_diff.is_none()
        }),
        "1-click history rollback should complete cleanly"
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

    // 10. Soft-delete to Trash (`kb.note.delete`), Trash list & Restore (`kb.note.restore`)!
    let _ = beta_tab_id;
    rt.update(|s, _| {
        s.kb_delete_note(kb_id.clone(), "beta.md".into());
    });
    assert!(
        poll_until(&mut rt, Duration::from_secs(10), |s| {
            s.kb.caches
                .get(&kb_id)
                .is_some_and(|c| c.trash.iter().any(|item| item.original_path == "beta.md"))
        }),
        "soft-deleted note must appear in trash list"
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
    rt.update(|s, _| {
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
        s.kb_reorder_heading(1, true);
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
    rt.update(|s, _| {
        s.kb_reorder_heading(2, true);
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
        s.kb_reorder_heading(1, false);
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
        rt.state.kb.tab_by_id(&alpha_tab_id).unwrap().editor.view_mode,
        ViewMode::LivePreview
    );
}

#[test]
fn kb_workspace_and_settings_a11y_zero_nameless_controls_light_and_dark() {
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

        // Settings view across all 3 flat hairline tabs (`常规` | `Agent` | `写作`)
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
    assert!(nameless.is_empty(), "expanded sidebar sections a11y: {nameless:?}");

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
    assert!(nameless.is_empty(), "folder context menu a11y: {nameless:?}");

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
    assert!(nameless.is_empty(), "pane more menu & expanded props a11y: {nameless:?}");

    rt.update(|s, _| {
        s.kb.pane_more_menu_open = None;
        s.kb.inspector.open = true;
    });
    for insp_tab in KbInspectorTab::ALL {
        rt.update(|s, _| s.kb.inspector.tab = *insp_tab);
        rt.frame(0.0);
        let mut nameless = Vec::new();
        collect_nameless_controls(&rt.accessibility_json(), &mut nameless);
        assert!(nameless.is_empty(), "inspector tab {insp_tab:?} a11y: {nameless:?}");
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
            s.kb.active_kb().is_some_and(|kb| {
                kb.name == "研发知识库" && kb.description == "系统架构与排障记录"
            })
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
    let manifest_raw =
        std::fs::read_to_string(kb_path.join(".pigcode-kb").join("manifest.json"))
            .expect("read manifest.json");
    assert!(
        manifest_raw.contains("\"media\""),
        "saved manifest.json must reflect updated assets dir (got: {manifest_raw})"
    );
}
