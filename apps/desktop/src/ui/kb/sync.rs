//! Host RPC synchronization, 500ms debounced autosave, optimistic concurrency conflict
//! resolution, real-time `HostEvent::Kb*` hot-reload, heading section reorder, asset chunk
//! caching, and `⌘O` Quick Switcher orchestration for the Desktop Knowledge Base workspace.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use pigcode_kb::{BlockKind, DocSelection, EmbedKind, ViewMode};
use pigcode_protocol::kb::{
    KB_DEFAULT_TRASH_RETENTION_DAYS, KB_SCHEMA_VERSION, KbAgentPolicy, KbAssetConfig,
    KbAssetStrategy, KbBookmarkItem, KbBookmarksSetParams, KbChangeKind, KbConfigureParams,
    KbCreateParams, KbDailyNotesConfig, KbDailyOpenParams, KbDiagnosticKind, KbHistoryRestoreParams,
    KbId, KbInboxConfig, KbLinksConfig, KbManifest, KbMountProjectParams, KbNoteChangeKind,
    KbNoteCreateParams, KbNoteDeleteParams, KbNoteDetail, KbNoteRenameParams, KbNoteRestoreParams,
    KbNoteUpdateParams, KbPropertyDiagnostic, KbRegisterParams, KbReindexParams, KbSearchParams,
    KbSearchQuery, KbSnapshotId, KbSnapshotReason, KbSummary, KbTemplateApplyParams,
    KbTrashPurgeParams, KbTreeNode, KbTreeNodeKind, KbTreeParams, KbUnmountProjectParams,
    KbUnregisterParams,
};
use pigcode_protocol::{HostEvent, HostId, ProjectId};
use rune::Tx;
use serde_json::Value;

use crate::host_bridge::{BridgeCommand, BridgeEvent, KbFolderPickPurpose, KbSearchPurpose, open_external_https_url};
use crate::state::{DesktopState, PrimaryNav};
use crate::ui::kb::editor::{block_row_key, extract_anchors_from_doc, strip_md_ext};
use crate::ui::kb::state::{
    KB_AUTOSAVE_DEBOUNCE_MS, KbCachedAsset, KbConflictState, KbEmbedPreview, KbInlineRename,
    KbInspectorTab, KbManageModal, KbSettingsTab, KbSplitMode, KbTabState,
    filename_stem_from_rel_path,
};

impl DesktopState {
    /// Returns `true` when the Knowledge Base workspace feature flag is enabled (via persisted
    /// lab toggle in Settings -> 通用, `PIGCODE_ENABLE_KB=1` env var, or `--scene kb-workspace*`).
    #[must_use]
    pub fn kb_feature_enabled(&self) -> bool {
        self.settings.kb_enabled || self.kb_env_forced
    }

    /// Toggles the persisted Knowledge Base lab flag from Settings -> 通用.
    pub fn set_kb_feature_enabled(&mut self, enabled: bool) {
        self.settings.kb_enabled = enabled;
        self.persist_ui_prefs();
        if enabled {
            self.kb_refresh_all_hosts();
        } else if self.nav == PrimaryNav::KnowledgeBase {
            self.nav = PrimaryNav::Home;
        }
    }

    /// Switches primary navigation to the first-class 「知识库」 workspace and hydrates KBs.
    pub fn open_kb_workspace(&mut self) {
        if !self.kb_feature_enabled() {
            return;
        }
        self.nav = PrimaryNav::KnowledgeBase;
        self.kb_refresh_all_hosts();
        if let Some(kb_id) = self.kb.active_kb_id.clone() {
            self.kb_refresh_kb_contents(&kb_id);
        }
    }

    /// Fetches `kb.list` across local host + all currently connected online remote hosts.
    pub fn kb_refresh_all_hosts(&mut self) {
        if !self.live_mode {
            return;
        }
        let host_ids: Vec<HostId> = self
            .store
            .host_slots()
            .filter(|slot| slot.online)
            .map(|slot| slot.summary.id.clone())
            .collect();
        if host_ids.is_empty()
            && let Some(local) = self.local_host_id.clone()
        {
            self.send_bridge(BridgeCommand::KbList { host_id: local });
            return;
        }
        for host_id in host_ids {
            self.send_bridge(BridgeCommand::KbList { host_id });
        }
    }

    /// Selects `kb_id` as the active KB in the left pane and hydrates its tree, index, bookmarks,
    /// templates, types, and trash from its owning Host.
    pub fn kb_select_active(&mut self, kb_id: KbId) {
        let Some(summary) = self.kb.kb_by_id(&kb_id).cloned() else {
            return;
        };
        self.kb.active_kb_id = Some(kb_id.clone());
        self.kb.active_host_id = Some(summary.host_id.clone());
        self.kb.kb_switcher_open = false;
        self.kb.selected_tag = None;
        self.kb.tag_filter_hits.clear();
        self.kb_load_settings_draft(&summary);
        self.kb_refresh_kb_contents(&kb_id);
    }

    /// Subscribes and refreshes tree, note index, bookmarks, templates, types, and trash for `kb_id`.
    pub fn kb_refresh_kb_contents(&mut self, kb_id: &KbId) {
        if !self.live_mode {
            return;
        }
        let Some(host_id) = self.kb.kb_by_id(kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let entry = self.kb.caches.entry(kb_id.clone()).or_default();
        if !entry.subscribed {
            entry.subscribed = true;
            self.send_bridge(BridgeCommand::KbSubscribe {
                host_id: host_id.clone(),
                kb_id: kb_id.clone(),
            });
        }
        self.send_bridge(BridgeCommand::KbTree {
            host_id: host_id.clone(),
            params: KbTreeParams {
                kb_id: kb_id.clone(),
                folder_prefix: None,
                include_assets: Some(true),
            },
        });
        self.send_bridge(BridgeCommand::KbSearch {
            host_id: host_id.clone(),
            params: KbSearchParams {
                kb_id: Some(kb_id.clone()),
                kb_ids: Vec::new(),
                query: KbSearchQuery {
                    limit: Some(500),
                    ..KbSearchQuery::default()
                },
            },
            purpose: KbSearchPurpose::KbIndexHydrate {
                kb_id: kb_id.clone(),
            },
        });
        self.send_bridge(BridgeCommand::KbBookmarksList {
            host_id: host_id.clone(),
            kb_id: kb_id.clone(),
        });
        self.send_bridge(BridgeCommand::KbTemplateList {
            host_id: host_id.clone(),
            kb_id: kb_id.clone(),
        });
        self.send_bridge(BridgeCommand::KbTypeList {
            host_id: host_id.clone(),
            kb_id: kb_id.clone(),
        });
        self.send_bridge(BridgeCommand::KbTrashList {
            host_id,
            kb_id: kb_id.clone(),
        });
    }

    /// Populates `self.kb.draft` settings fields from `summary` and (read-only on local disk)
    /// `.pigcode-kb/manifest.json` if it already exists.
    pub fn kb_load_settings_draft(&mut self, summary: &KbSummary) {
        let d = &mut self.kb.draft;
        d.loaded_kb_id = Some(summary.id.clone());
        d.settings_name.replace_text(summary.name.clone());
        d.settings_desc.replace_text(summary.description.clone());
        d.settings_global_enabled = summary.global_enabled;
        d.settings_policy = summary.default_agent_policy;
        d.settings_trash_days = summary.trash_retention_days;

        // Read-only zero-intrusion inspect of existing `.pigcode-kb/manifest.json` on local host.
        let mut loaded_manifest: Option<KbManifest> = None;
        if let Some(root) = &summary.root_path {
            let manifest_file = Path::new(root).join(".pigcode-kb").join("manifest.json");
            if let Ok(raw) = std::fs::read_to_string(&manifest_file)
                && let Ok(parsed) = serde_json::from_str::<KbManifest>(&raw)
            {
                loaded_manifest = Some(parsed);
            }
        }
        if let Some(m) = loaded_manifest {
            d.manifest_daily_enabled = m.daily_notes.enabled;
            d.committed_daily_dir = m.daily_notes.dir.clone();
            d.manifest_daily_dir.replace_text(m.daily_notes.dir);
            d.committed_daily_pattern = m.daily_notes.filename_pattern.clone();
            d.manifest_daily_pattern
                .replace_text(m.daily_notes.filename_pattern);
            d.manifest_daily_template
                .replace_text(m.daily_notes.template.unwrap_or_default());
            d.manifest_inbox_enabled = m.inbox.enabled;
            d.committed_inbox_dir = m.inbox.dir.clone();
            d.manifest_inbox_dir.replace_text(m.inbox.dir);
            d.manifest_asset_strategy = m.assets.strategy;
            d.committed_asset_dir = m.assets.dir.clone();
            d.manifest_asset_dir.replace_text(m.assets.dir);
            d.manifest_asset_dedup = m.assets.dedup_by_hash;
            d.manifest_auto_update_links = m.links.auto_update_on_rename;
        } else {
            d.manifest_daily_enabled = true;
            d.committed_daily_dir = "daily".into();
            d.manifest_daily_dir.replace_text("daily");
            d.committed_daily_pattern = "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md".into();
            d.manifest_daily_pattern
                .replace_text("{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md");
            d.manifest_daily_template.replace_text("");
            d.manifest_inbox_enabled = true;
            d.committed_inbox_dir = "inbox".into();
            d.manifest_inbox_dir.replace_text("inbox");
            d.manifest_asset_strategy = KbAssetStrategy::CentralFolder;
            d.committed_asset_dir = "assets".into();
            d.manifest_asset_dir.replace_text("assets");
            d.manifest_asset_dedup = false;
            d.manifest_auto_update_links = true;
        }
    }

    // ------------------------------------------------------------------------
    // KB Management Actions (Create / Register / Configure / Mount / Reindex / Unregister)
    // ------------------------------------------------------------------------

    pub fn kb_open_create_modal(&mut self) {
        self.kb.draft.target_host_id = self
            .kb
            .active_host_id
            .clone()
            .or_else(|| self.local_host_id.clone());
        self.kb.draft.create_name.replace_text(String::new());
        self.kb.draft.create_path.replace_text(String::new());
        self.kb.draft.create_desc.replace_text(String::new());
        self.kb.draft.create_global_enabled = true;
        self.kb.draft.create_policy = KbAgentPolicy::ApprovalWrite;
        self.kb.kb_switcher_open = false;
        self.kb.manage_modal = Some(KbManageModal::CreateKb);
    }

    pub fn kb_open_register_modal(&mut self) {
        self.kb.draft.target_host_id = self
            .kb
            .active_host_id
            .clone()
            .or_else(|| self.local_host_id.clone());
        self.kb.draft.create_name.replace_text(String::new());
        self.kb.draft.create_path.replace_text(String::new());
        self.kb.draft.create_desc.replace_text(String::new());
        self.kb.draft.create_global_enabled = false;
        self.kb.draft.create_policy = KbAgentPolicy::ReadOnly;
        self.kb.kb_switcher_open = false;
        self.kb.manage_modal = Some(KbManageModal::RegisterFolder);
    }

    pub fn kb_open_unregister_modal(&mut self, kb_id: KbId) {
        let Some(kb) = self.kb.kb_by_id(&kb_id).cloned() else {
            return;
        };
        self.kb.draft.unregister_delete_files = false;
        self.kb
            .draft
            .unregister_confirm_name
            .replace_text(String::new());
        self.kb.manage_modal = Some(KbManageModal::UnregisterConfirm {
            kb_id,
            kb_name: kb.name,
        });
    }

    pub fn kb_open_new_folder_modal(&mut self) {
        self.kb_open_new_folder_modal_in(String::new());
    }

    pub fn kb_open_new_folder_modal_in(&mut self, parent_prefix: String) {
        self.kb.draft.new_folder_name.replace_text(String::new());
        self.kb.manage_modal = Some(KbManageModal::NewFolder { parent_prefix });
    }

    pub fn kb_pick_folder(&mut self, purpose: KbFolderPickPurpose) {
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbPickFolder { purpose });
        }
    }

    pub fn kb_submit_create(&mut self) {
        let name = self.kb.draft.create_name.text.trim().to_owned();
        if name.is_empty() {
            self.show_toast("请先输入知识库名称");
            return;
        }
        let host_id = self
            .kb
            .draft
            .target_host_id
            .clone()
            .or_else(|| self.local_host_id.clone())
            .unwrap_or_else(|| HostId("host_local".into()));
        let root_path = {
            let p = self.kb.draft.create_path.text.trim().to_owned();
            (!p.is_empty()).then_some(p)
        };
        let description = {
            let s = self.kb.draft.create_desc.text.trim().to_owned();
            (!s.is_empty()).then_some(s)
        };
        let params = KbCreateParams {
            name,
            root_path,
            description,
            global_enabled: Some(self.kb.draft.create_global_enabled),
            default_agent_policy: Some(self.kb.draft.create_policy),
            trash_retention_days: Some(KB_DEFAULT_TRASH_RETENTION_DAYS),
        };
        self.kb.manage_modal = None;
        self.send_bridge(BridgeCommand::KbCreate { host_id, params });
    }

    pub fn kb_submit_register(&mut self) {
        let root_path = self.kb.draft.create_path.text.trim().to_owned();
        if root_path.is_empty() {
            self.show_toast("请选择或输入要挂载的本地目录路径");
            return;
        }
        let host_id = self
            .kb
            .draft
            .target_host_id
            .clone()
            .or_else(|| self.local_host_id.clone())
            .unwrap_or_else(|| HostId("host_local".into()));
        let name = {
            let s = self.kb.draft.create_name.text.trim().to_owned();
            (!s.is_empty()).then_some(s)
        };
        let description = {
            let s = self.kb.draft.create_desc.text.trim().to_owned();
            (!s.is_empty()).then_some(s)
        };
        let params = KbRegisterParams {
            root_path,
            name,
            description,
            global_enabled: Some(self.kb.draft.create_global_enabled),
            default_agent_policy: Some(self.kb.draft.create_policy),
            trash_retention_days: Some(KB_DEFAULT_TRASH_RETENTION_DAYS),
        };
        self.kb.manage_modal = None;
        self.send_bridge(BridgeCommand::KbRegister { host_id, params });
    }

    pub fn kb_submit_unregister(&mut self) {
        let Some(KbManageModal::UnregisterConfirm { kb_id, kb_name }) =
            self.kb.manage_modal.clone()
        else {
            return;
        };
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            self.kb.manage_modal = None;
            return;
        };
        let delete_files = self.kb.draft.unregister_delete_files;
        let confirm_name = if delete_files {
            let typed = self.kb.draft.unregister_confirm_name.text.trim().to_owned();
            if typed != kb_name {
                self.show_toast(format!("请输入完整知识库名称「{kb_name}」以确认删除磁盘文件"));
                return;
            }
            Some(typed)
        } else {
            None
        };
        self.kb.manage_modal = None;
        self.send_bridge(BridgeCommand::KbUnregister {
            host_id,
            params: KbUnregisterParams {
                kb_id,
                delete_files,
                confirm_name,
            },
        });
    }

    /// Saves registry-level KB settings (`name`, `description`, `global_enabled`, `default_agent_policy`,
    /// `trash_retention_days`) WITHOUT touching `.pigcode-kb/manifest.json` (zero-intrusion!).
    pub fn kb_save_registry_settings(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        let name = self.kb.draft.settings_name.text.trim().to_owned();
        let desc = self.kb.draft.settings_desc.text.trim().to_owned();
        let retention = self.kb.draft.settings_trash_days.clamp(1, 3650);
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbConfigure {
                host_id: kb.host_id,
                params: KbConfigureParams {
                    kb_id: kb.id,
                    name: (!name.is_empty()).then_some(name),
                    description: Some(desc),
                    global_enabled: Some(self.kb.draft.settings_global_enabled),
                    default_agent_policy: Some(self.kb.draft.settings_policy),
                    trash_retention_days: Some(retention),
                    manifest: None,
                },
            });
        } else {
            if let Some(slot) = self.kb.kbs.iter_mut().find(|k| k.id == kb.id) {
                if !name.is_empty() {
                    slot.name = name;
                }
                slot.description = desc;
                slot.global_enabled = self.kb.draft.settings_global_enabled;
                slot.default_agent_policy = self.kb.draft.settings_policy;
                slot.trash_retention_days = retention;
            }
            self.show_toast("已保存设置");
        }
    }

    /// Commits `名称` / `简介` on Enter or blur ONLY if actually changed.
    pub fn kb_commit_registry_text_if_changed(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        let trimmed_name = self.kb.draft.settings_name.text.trim().to_owned();
        let trimmed_desc = self.kb.draft.settings_desc.text.trim().to_owned();
        if trimmed_name.is_empty() {
            self.kb.draft.settings_name.replace_text(kb.name.clone());
            if trimmed_desc == kb.description {
                return;
            }
        } else if trimmed_name == kb.name && trimmed_desc == kb.description {
            return;
        }
        self.kb_save_registry_settings();
    }

    /// Persists `.pigcode-kb/manifest.json` (daily notes, inbox, assets, rename auto-links).
    pub fn kb_save_manifest_settings(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        let d = &mut self.kb.draft;
        let name = if d.settings_name.text.trim().is_empty() {
            kb.name.clone()
        } else {
            d.settings_name.text.trim().to_owned()
        };
        let daily_dir = {
            let s = d.manifest_daily_dir.text.trim();
            if s.is_empty() { "daily".to_owned() } else { s.to_owned() }
        };
        let daily_pat = {
            let s = d.manifest_daily_pattern.text.trim();
            if s.is_empty() {
                "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md".to_owned()
            } else {
                s.to_owned()
            }
        };
        let daily_tpl = d.manifest_daily_template.text.trim().to_owned();
        let inbox_dir = {
            let s = d.manifest_inbox_dir.text.trim();
            if s.is_empty() { "inbox".to_owned() } else { s.to_owned() }
        };
        let asset_dir = {
            let s = d.manifest_asset_dir.text.trim();
            if s.is_empty() { "assets".to_owned() } else { s.to_owned() }
        };

        d.committed_daily_dir = daily_dir.clone();
        d.committed_daily_pattern = daily_pat.clone();
        d.committed_inbox_dir = inbox_dir.clone();
        d.committed_asset_dir = asset_dir.clone();
        d.manifest_daily_dir.replace_text(daily_dir.clone());
        d.manifest_daily_pattern.replace_text(daily_pat.clone());
        d.manifest_inbox_dir.replace_text(inbox_dir.clone());
        d.manifest_asset_dir.replace_text(asset_dir.clone());

        let manifest = KbManifest {
            schema_version: KB_SCHEMA_VERSION,
            format: "pigcode-kb/v1".into(),
            name,
            description: d.settings_desc.text.trim().to_owned(),
            assets: KbAssetConfig {
                strategy: d.manifest_asset_strategy,
                dir: asset_dir,
                dedup_by_hash: d.manifest_asset_dedup,
            },
            daily_notes: KbDailyNotesConfig {
                enabled: d.manifest_daily_enabled,
                dir: daily_dir,
                filename_pattern: daily_pat,
                template: (!daily_tpl.is_empty()).then_some(daily_tpl),
            },
            inbox: KbInboxConfig {
                enabled: d.manifest_inbox_enabled,
                dir: inbox_dir,
            },
            links: KbLinksConfig {
                auto_update_on_rename: d.manifest_auto_update_links,
            },
            ignore_globs: pigcode_kb::default_ignore_globs(),
        };
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbConfigure {
                host_id: kb.host_id,
                params: KbConfigureParams {
                    kb_id: kb.id,
                    name: None,
                    description: None,
                    global_enabled: None,
                    default_agent_policy: None,
                    trash_retention_days: None,
                    manifest: Some(manifest),
                },
            });
        } else {
            self.show_toast("已保存写作设置");
        }
    }

    /// Commits writing-tab text fields (`daily`, `inbox`, `assets`) on Enter or blur ONLY if
    /// changed (preserves zero-intrusion when user focuses & leaves without editing).
    pub fn kb_commit_manifest_text_if_changed(&mut self) {
        let d = &self.kb.draft;
        let cur_daily_dir = {
            let s = d.manifest_daily_dir.text.trim();
            if s.is_empty() { "daily" } else { s }
        };
        let cur_daily_pat = {
            let s = d.manifest_daily_pattern.text.trim();
            if s.is_empty() {
                "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md"
            } else {
                s
            }
        };
        let cur_inbox_dir = {
            let s = d.manifest_inbox_dir.text.trim();
            if s.is_empty() { "inbox" } else { s }
        };
        let cur_asset_dir = {
            let s = d.manifest_asset_dir.text.trim();
            if s.is_empty() { "assets" } else { s }
        };
        if cur_daily_dir == d.committed_daily_dir
            && cur_daily_pat == d.committed_daily_pattern
            && cur_inbox_dir == d.committed_inbox_dir
            && cur_asset_dir == d.committed_asset_dir
        {
            return;
        }
        self.kb_save_manifest_settings();
    }

    pub fn kb_mount_project(
        &mut self,
        project_id: ProjectId,
        policy_override: Option<KbAgentPolicy>,
    ) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        self.send_bridge(BridgeCommand::KbMountProject {
            host_id: kb.host_id,
            params: KbMountProjectParams {
                kb_id: kb.id,
                project_id,
                agent_policy_override: policy_override,
            },
        });
    }

    pub fn kb_unmount_project(&mut self, project_id: ProjectId) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        self.send_bridge(BridgeCommand::KbUnmountProject {
            host_id: kb.host_id,
            params: KbUnmountProjectParams {
                kb_id: kb.id,
                project_id,
            },
        });
    }

    pub fn kb_reindex_active(&mut self, full_rebuild: bool) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        self.send_bridge(BridgeCommand::KbReindex {
            host_id: kb.host_id,
            params: KbReindexParams {
                kb_id: kb.id,
                full_rebuild,
            },
        });
    }

    // ------------------------------------------------------------------------
    // Notes, Tabs, Split Panes, Daily Notes, Templates, Bookmarks, Trash
    // ------------------------------------------------------------------------

    /// Opens a note by `(host_id, kb_id, rel_path)` in `target_pane`.
    pub fn kb_open_note(
        &mut self,
        host_id: HostId,
        kb_id: KbId,
        rel_path: String,
        target_pane: usize,
        open_in_new_tab: bool,
        focus_anchor: Option<String>,
    ) {
        self.kb.settings_open = false;
        let pane_idx = if self.kb.split_mode == KbSplitMode::Single {
            0
        } else {
            target_pane.min(1)
        };
        self.kb.active_pane = pane_idx;

        // If already open in `pane_idx` (and not forcing duplicate), focus it immediately.
        if !open_in_new_tab
            && let Some(existing_tid) = self.kb.panes[pane_idx]
                .tab_ids
                .iter()
                .find(|tid| {
                    self.kb
                        .tab_by_id(tid)
                        .is_some_and(|tb| tb.kb_id == kb_id && tb.rel_path == rel_path)
                })
                .cloned()
        {
            self.kb.panes[pane_idx].active_tab_id = Some(existing_tid.clone());
            self.kb_refresh_inspector_for_focused();
            return;
        }

        if self.live_mode {
            self.send_bridge(BridgeCommand::KbNoteRead {
                host_id,
                kb_id,
                rel_path: Some(rel_path),
                note_key: None,
                target_pane: pane_idx,
                open_in_new_tab,
                focus_anchor,
                is_hot_reload: false,
                is_embed_preview: false,
            });
        }
    }

    /// Immediately creates a blank Obsidian-style note (`未命名.md`, deduplicating `未命名 2.md`,
    /// `未命名 3.md`, ...) with completely empty body (zero YAML boilerplate, zero `# Title`, zero
    /// blocking modal) and schedules automatic focus onto its Editable Inline Title.
    pub fn kb_create_blank_note(&mut self, folder_prefix: String) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先创建或选择一个知识库");
            return;
        };
        let pane_idx = self.kb.active_pane.min(1);
        let prefix = folder_prefix.trim().trim_matches('/');

        let mut existing: HashSet<String> = HashSet::new();
        if let Some(cache) = self.kb.caches.get(&kb.id) {
            fn collect_tree_paths(nodes: &[KbTreeNode], out: &mut HashSet<String>) {
                for n in nodes {
                    if n.kind == KbTreeNodeKind::Note {
                        out.insert(n.rel_path.to_lowercase());
                    }
                    collect_tree_paths(&n.children, out);
                }
            }
            collect_tree_paths(&cache.tree, &mut existing);
            for note in &cache.note_summaries {
                existing.insert(note.rel_path.to_lowercase());
            }
        }
        for tb in &self.kb.tabs {
            if tb.kb_id == kb.id {
                existing.insert(tb.rel_path.to_lowercase());
            }
        }

        let mut suffix_idx = 1usize;
        let rel_path = loop {
            let file_part = if suffix_idx == 1 {
                "未命名.md".to_owned()
            } else {
                format!("未命名 {suffix_idx}.md")
            };
            let candidate = if prefix.is_empty() {
                file_part
            } else {
                format!("{prefix}/{file_part}")
            };
            if !existing.contains(&candidate.to_lowercase()) {
                break candidate;
            }
            suffix_idx += 1;
        };

        if !prefix.is_empty() {
            self.kb
                .caches
                .entry(kb.id.clone())
                .or_default()
                .expanded_folders
                .insert(prefix.to_owned());
        }
        self.kb.settings_open = false;
        self.kb.manage_modal = None;
        self.kb.left_more_menu_open = false;
        self.kb.tree_context_menu = None;
        self.kb.pending_new_blank_note_rel = Some((kb.id.clone(), rel_path.clone()));

        if self.live_mode {
            self.send_bridge(BridgeCommand::KbNoteCreate {
                host_id: kb.host_id,
                params: KbNoteCreateParams {
                    kb_id: kb.id,
                    rel_path,
                    title: None,
                    note_type: None,
                    body: String::new(),
                    properties: None,
                    tags: Vec::new(),
                    aliases: Vec::new(),
                    source: None,
                },
                target_pane: pane_idx,
            });
        } else {
            let stem = filename_stem_from_rel_path(&rel_path);
            let detail = KbNoteDetail {
                summary: pigcode_protocol::kb::KbNoteSummary {
                    note_key: format!("nt_offline_{}", self.kb.next_tab_seq),
                    note_id: None,
                    rel_path: rel_path.clone(),
                    folder: prefix.to_owned(),
                    title: stem,
                    note_type: None,
                    aliases: Vec::new(),
                    tags: Vec::new(),
                    revision: 1,
                    byte_size: 0,
                    word_count: 0,
                    backlink_count: 0,
                    outlink_count: 0,
                    has_frontmatter: false,
                    created_at: chrono::Utc::now().to_rfc3339(),
                    updated_at: chrono::Utc::now().to_rfc3339(),
                },
                raw_content: String::new(),
                body: String::new(),
                content_sha256: String::new(),
                properties: BTreeMap::new(),
                source: None,
                diagnostics: Vec::new(),
                anchors: Vec::new(),
            };
            self.kb_mount_note_in_pane(kb.host_id, kb.id, detail, pane_idx, true);
            if let Some(tid) = self.kb.panes[pane_idx].active_tab_id.clone() {
                if let Some(tb) = self.kb.tab_by_id_mut(&tid) {
                    let len = tb.inline_title_edit.text.len();
                    tb.inline_title_edit.anchor = 0;
                    tb.inline_title_edit.focus = len;
                    tb.inline_title_edit.focused = true;
                }
                self.kb.pending_focus_inline_title = Some((pane_idx, tid));
            }
            self.kb.pending_new_blank_note_rel = None;
        }
    }

    /// Commits an in-place edit of the Obsidian Inline Title (`kb-inline-title-p{pane}`),
    /// dispatching `kb.note.rename` (same folder + `.md`, auto-refactoring all `[[双链]]`),
    /// and optionally moves focus straight into line 1 of the note body (`Enter` / `ArrowDown`).
    pub fn kb_commit_inline_title(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        focus_body: bool,
        tx: &mut Tx,
    ) {
        let rename_dispatch = {
            let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
                return;
            };
            let current_stem = filename_stem_from_rel_path(&tb.rel_path);
            let raw_trimmed = tb.inline_title_edit.text.trim();
            let cleaned = raw_trimmed
                .strip_suffix(".md")
                .or_else(|| raw_trimmed.strip_suffix(".MD"))
                .unwrap_or(raw_trimmed)
                .trim();

            if cleaned.is_empty() {
                tb.inline_title_edit.replace_text(current_stem);
                None
            } else if cleaned.contains('/') || cleaned.contains('\\') {
                tb.inline_title_edit.replace_text(current_stem);
                Some(Err("标题不能包含路径分隔符 / 或 \\"))
            } else if cleaned == current_stem
                || tb.pending_rename_stem.as_deref() == Some(cleaned)
            {
                if tb.inline_title_edit.text != cleaned {
                    tb.inline_title_edit.replace_text(cleaned.to_owned());
                }
                None
            } else {
                let to_rel_path = match tb.rel_path.rsplit_once('/') {
                    Some((dir, _)) if !dir.is_empty() => format!("{dir}/{cleaned}.md"),
                    _ => format!("{cleaned}.md"),
                };
                let new_stem = cleaned.to_owned();
                tb.inline_title_edit.replace_text(new_stem.clone());
                tb.title = new_stem.clone();
                tb.pending_rename_stem = Some(new_stem);
                Some(Ok((
                    tb.host_id.clone(),
                    tb.kb_id.clone(),
                    tb.rel_path.clone(),
                    to_rel_path,
                    tb.revision,
                )))
            }
        };

        if let Some(res) = rename_dispatch {
            match res {
                Ok((host_id, kb_id, from_rel_path, to_rel_path, rev)) => {
                    if self.live_mode {
                        self.send_bridge(BridgeCommand::KbNoteRename {
                            host_id,
                            params: KbNoteRenameParams {
                                kb_id,
                                from_rel_path,
                                to_rel_path,
                                base_revision: Some(rev),
                                update_links: Some(true),
                            },
                        });
                    } else if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                        tb.rel_path = to_rel_path;
                        tb.pending_rename_stem = None;
                    }
                }
                Err(msg) => {
                    self.show_toast(msg);
                }
            }
        }

        if focus_body {
            let first_bid = self
                .kb
                .tab_by_id(tab_id)
                .and_then(|tb| tb.editor.doc.blocks().first().map(|b| b.id));
            if let Some(bid) = first_bid {
                self.kb_editor_focus_block_from_doc(pane_idx, tab_id, bid, 0, 0, tx);
            }
        }
    }

    /// Reveals the YAML property editor below the Inline Title and opens the inline "+ 属性"
    /// input row (used from `⋯` -> `添加属性` so plain notes stay 0px clean until needed).
    pub fn kb_start_add_property(&mut self, pane_idx: usize) {
        self.kb.active_pane = pane_idx.min(1);
        self.kb.pane_more_menu_open = None;
        self.kb.prop_draft.adding_open = true;
        self.kb.prop_draft.adding_key.replace_text(String::new());
        self.kb.prop_draft.adding_val.replace_text(String::new());
        if let Some(tb) = self.kb.pane_active_tab_mut(pane_idx.min(1)) {
            tb.editor.frontmatter_expanded = true;
        }
    }

    pub fn kb_submit_new_folder_modal(&mut self) {
        let parent_prefix = match &self.kb.manage_modal {
            Some(KbManageModal::NewFolder { parent_prefix }) => parent_prefix.clone(),
            _ => String::new(),
        };
        let raw = self
            .kb
            .draft
            .new_folder_name
            .text
            .trim()
            .trim_matches('/')
            .to_owned();
        if raw.is_empty() {
            self.show_toast("请输入文件夹名称");
            return;
        }
        let target_folder = if parent_prefix.is_empty() {
            raw
        } else {
            format!("{parent_prefix}/{raw}")
        };
        self.kb_create_blank_note(target_folder);
    }

    pub fn kb_open_daily_note(&mut self, pane_idx: usize) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先创建或选择一个知识库");
            return;
        };
        self.kb.settings_open = false;
        self.send_bridge(BridgeCommand::KbDailyOpen {
            host_id: kb.host_id,
            params: KbDailyOpenParams {
                kb_id: kb.id,
                date: None,
                create_if_missing: Some(true),
            },
            target_pane: pane_idx,
        });
    }

    pub fn kb_apply_template_slug(&mut self, slug: &str, pane_idx: usize) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let target_rel_path = format!("{slug}-{stamp}.md");
        self.send_bridge(BridgeCommand::KbTemplateApply {
            host_id: kb.host_id,
            params: KbTemplateApplyParams {
                kb_id: kb.id,
                slug: slug.to_owned(),
                target_rel_path,
                title: None,
                variables: None,
                create_note: Some(true),
            },
            target_pane: pane_idx,
        });
    }

    /// Starts inline rename for `(kb_id, rel_path)` in the file tree or header.
    pub fn kb_begin_rename(&mut self, kb_id: KbId, rel_path: String, tab_id: Option<String>) {
        let mut edit = rune::TextEdit::default();
        edit.replace_text(rel_path.clone());
        edit.set_caret(edit.text.len());
        edit.focused = true;
        self.kb.inline_rename = Some(KbInlineRename {
            kb_id,
            from_rel_path: rel_path,
            edit,
            tab_id,
        });
    }

    pub fn kb_commit_rename(&mut self) {
        let Some(rename) = self.kb.inline_rename.take() else {
            return;
        };
        let mut to_rel_path = rename.edit.text.trim().trim_matches('/').to_owned();
        if to_rel_path.is_empty() || to_rel_path == rename.from_rel_path {
            return;
        }
        if !to_rel_path.ends_with(".md") && rename.from_rel_path.ends_with(".md") {
            to_rel_path.push_str(".md");
        }
        let Some(host_id) = self.kb.kb_by_id(&rename.kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let base_revision = rename
            .tab_id
            .as_deref()
            .and_then(|tid| self.kb.tab_by_id(tid))
            .map(|tb| tb.revision);
        self.send_bridge(BridgeCommand::KbNoteRename {
            host_id,
            params: KbNoteRenameParams {
                kb_id: rename.kb_id,
                from_rel_path: rename.from_rel_path,
                to_rel_path,
                base_revision,
                update_links: Some(true),
            },
        });
    }

    pub fn kb_delete_note(&mut self, kb_id: KbId, rel_path: String) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        self.send_bridge(BridgeCommand::KbNoteDelete {
            host_id,
            params: KbNoteDeleteParams {
                kb_id,
                rel_path,
                base_revision: None,
            },
        });
    }

    pub fn kb_restore_trash_item(&mut self, kb_id: KbId, trash_id: pigcode_protocol::kb::KbTrashId) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        self.send_bridge(BridgeCommand::KbNoteRestore {
            host_id,
            params: KbNoteRestoreParams {
                kb_id,
                trash_id,
                target_rel_path: None,
            },
        });
    }

    pub fn kb_purge_trash(
        &mut self,
        kb_id: KbId,
        trash_id: Option<pigcode_protocol::kb::KbTrashId>,
    ) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        self.send_bridge(BridgeCommand::KbTrashPurge {
            host_id,
            params: KbTrashPurgeParams {
                kb_id,
                trash_id,
                purge_expired_only: false,
            },
        });
    }

    pub fn kb_toggle_bookmark(&mut self, kb_id: KbId, rel_path: String, title: String) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let mut items = self
            .kb
            .caches
            .get(&kb_id)
            .map(|c| c.bookmarks.clone())
            .unwrap_or_default();
        if let Some(idx) = items.iter().position(|b| b.target == rel_path) {
            items.remove(idx);
        } else {
            items.push(KbBookmarkItem {
                target: rel_path,
                kind: "note".into(),
                title: Some(title),
                group: None,
            });
        }
        self.send_bridge(BridgeCommand::KbBookmarksSet {
            host_id,
            params: KbBookmarksSetParams { kb_id, items },
        });
    }

    /// Resolves a wikilink target in `kb_id`: opens existing note OR creates ghost note on click!
    pub fn kb_navigate_wikilink(
        &mut self,
        kb_id: &KbId,
        raw_target: &str,
        pane_idx: usize,
        open_in_new_tab: bool,
    ) {
        let trimmed = raw_target.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            if let Err(err) = open_external_https_url(trimmed) {
                self.show_toast(err);
            }
            return;
        }
        let Some(host_id) = self.kb.kb_by_id(kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let without_alias = trimmed.split('|').next().unwrap_or(trimmed).trim();
        let (path_part, anchor_opt) = match without_alias.split_once('#') {
            Some((p, a)) => (p.trim(), Some(a.trim().to_owned())),
            None => (without_alias, None),
        };
        if path_part.is_empty() {
            return;
        }
        let target_no_md = strip_md_ext(path_part);
        let lower = target_no_md.to_lowercase();

        // Search existing note summaries in `kb_id` by exact path > unique filename > title/alias.
        let found_rel: Option<String> = self.kb.caches.get(kb_id).and_then(|cache| {
            cache
                .note_summaries
                .iter()
                .find(|n| strip_md_ext(&n.rel_path).eq_ignore_ascii_case(target_no_md))
                .or_else(|| {
                    cache.note_summaries.iter().find(|n| {
                        strip_md_ext(&n.rel_path)
                            .rsplit('/')
                            .next()
                            .is_some_and(|leaf| leaf.eq_ignore_ascii_case(target_no_md))
                    })
                })
                .or_else(|| {
                    cache.note_summaries.iter().find(|n| {
                        n.title.to_lowercase() == lower
                            || n.aliases.iter().any(|a| a.to_lowercase() == lower)
                    })
                })
                .map(|n| n.rel_path.clone())
        });

        if let Some(rel_path) = found_rel {
            self.kb_open_note(
                host_id,
                kb_id.clone(),
                rel_path,
                pane_idx,
                open_in_new_tab,
                anchor_opt,
            );
        } else {
            // Ghost note -> create blank note immediately via `kb.note.create` (filename = title) and open!
            let rel_path = if path_part.ends_with(".md") {
                path_part.to_owned()
            } else {
                format!("{path_part}.md")
            };
            self.send_bridge(BridgeCommand::KbNoteCreate {
                host_id,
                params: KbNoteCreateParams {
                    kb_id: kb_id.clone(),
                    rel_path,
                    title: None,
                    note_type: None,
                    body: String::new(),
                    properties: None,
                    tags: Vec::new(),
                    aliases: Vec::new(),
                    source: None,
                },
                target_pane: pane_idx,
            });
        }
    }

    // ------------------------------------------------------------------------
    // Tab & Split Pane Management
    // ------------------------------------------------------------------------

    pub fn kb_select_tab(&mut self, pane_idx: usize, tab_id: &str) {
        let mut p = pane_idx.min(1);
        if !self.kb.panes[p].tab_ids.iter().any(|id| id == tab_id) {
            if let Some(other) = self
                .kb
                .panes
                .iter()
                .position(|pn| pn.tab_ids.iter().any(|id| id == tab_id))
            {
                p = other;
            } else {
                return;
            }
        }
        self.kb.active_pane = p;
        self.kb.settings_open = false;
        self.kb.panes[p].active_tab_id = Some(tab_id.to_owned());
        self.kb_refresh_inspector_for_focused();
    }

    pub fn kb_toggle_pin_tab(&mut self, pane_idx: usize, tab_id: &str) {
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            tb.pinned = !tb.pinned;
        }
        let p = pane_idx.min(1);
        let pinned_set: HashSet<String> = self
            .kb
            .tabs
            .iter()
            .filter(|t| t.pinned)
            .map(|t| t.id.clone())
            .collect();
        self.kb.panes[p]
            .tab_ids
            .sort_by_key(|id| !pinned_set.contains(id));
    }

    pub fn kb_close_tab(&mut self, pane_idx: usize, tab_id: &str) {
        let p = pane_idx.min(1);
        if self.kb.tab_by_id(tab_id).is_some_and(|t| t.pinned) {
            self.show_toast("已钉选标签页需先取消钉选才能关闭");
            return;
        }
        // Save any pending dirty edits before closing cleanly.
        if self.kb.tab_by_id(tab_id).is_some_and(|t| t.dirty && t.conflict.is_none()) {
            self.kb_save_tab_now(tab_id);
        }
        if let Some(pos) = self.kb.panes[p].tab_ids.iter().position(|id| id == tab_id) {
            self.kb.panes[p].tab_ids.remove(pos);
            if self.kb.panes[p].active_tab_id.as_deref() == Some(tab_id) {
                let next_idx = pos.min(self.kb.panes[p].tab_ids.len().saturating_sub(1));
                self.kb.panes[p].active_tab_id = self.kb.panes[p].tab_ids.get(next_idx).cloned();
            }
        }
        // Remove tab struct if no pane references it anymore.
        let still_referenced = self
            .kb
            .panes
            .iter()
            .any(|pn| pn.tab_ids.iter().any(|id| id == tab_id));
        if !still_referenced {
            self.kb.tabs.retain(|t| t.id != tab_id);
        }
        // Collapse secondary pane automatically if it became empty.
        if p == 1 && self.kb.panes[1].tab_ids.is_empty() && self.kb.split_mode != KbSplitMode::Single {
            self.kb.split_mode = KbSplitMode::Single;
            self.kb.active_pane = 0;
        }
        self.kb_refresh_inspector_for_focused();
    }

    pub fn kb_set_split_mode(&mut self, mode: KbSplitMode) {
        self.kb.settings_open = false;
        self.kb.split_mode = mode;
        if mode == KbSplitMode::Single {
            // Merge pane 1 tabs back into pane 0 without losing any open note.
            let moved = std::mem::take(&mut self.kb.panes[1].tab_ids);
            self.kb.panes[1].active_tab_id = None;
            for tid in moved {
                if !self.kb.panes[0].tab_ids.contains(&tid) {
                    self.kb.panes[0].tab_ids.push(tid);
                }
            }
            self.kb.active_pane = 0;
            return;
        }
        // Entering split mode: if pane 1 is empty, seed it with another open tab or a second note!
        if self.kb.panes[1].tab_ids.is_empty() {
            if self.kb.panes[0].tab_ids.len() >= 2 {
                let active0 = self.kb.panes[0].active_tab_id.clone();
                if let Some(other_idx) = self.kb.panes[0]
                    .tab_ids
                    .iter()
                    .position(|id| Some(id.as_str()) != active0.as_deref())
                {
                    let tid = self.kb.panes[0].tab_ids.remove(other_idx);
                    self.kb.panes[1].tab_ids.push(tid.clone());
                    self.kb.panes[1].active_tab_id = Some(tid);
                    return;
                }
            }
            // Otherwise open the next available note in active KB into pane 1.
            if let Some(kb_id) = self.kb.active_kb_id.clone()
                && let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone())
            {
                let cur_path = self.kb.pane_active_tab(0).map(|t| t.rel_path.clone());
                let candidate = self.kb.caches.get(&kb_id).and_then(|c| {
                    c.note_summaries
                        .iter()
                        .find(|n| Some(n.rel_path.as_str()) != cur_path.as_deref())
                        .or_else(|| c.note_summaries.first())
                        .map(|n| n.rel_path.clone())
                });
                if let Some(rel) = candidate {
                    self.kb_open_note(host_id, kb_id, rel, 1, true, None);
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // 500ms Debounced Autosave, `⌘S` Immediate Save & Optimistic Conflict Resolution
    // ------------------------------------------------------------------------

    /// Polled every frame in `DesktopState::poll_runtime()`: triggers 500ms debounced autosave
    /// for any dirty tab whose last edit occurred >= 500ms ago.
    pub fn poll_kb_autosave(&mut self) -> bool {
        if !self.live_mode {
            return false;
        }
        let threshold = Duration::from_millis(KB_AUTOSAVE_DEBOUNCE_MS);
        let due_ids: Vec<String> = self
            .kb
            .tabs
            .iter()
            .filter(|tb| {
                tb.dirty
                    && tb.conflict.is_none()
                    && tb.save_in_flight_seq.is_none()
                    && tb.editor.active_edit.preedit().is_none()
                    && tb
                        .dirty_since
                        .is_some_and(|ts| ts.elapsed() >= threshold)
            })
            .map(|tb| tb.id.clone())
            .collect();
        if due_ids.is_empty() {
            return false;
        }
        for tid in due_ids {
            self.kb_dispatch_save_tab(&tid, KbSnapshotReason::Periodic);
        }
        true
    }

    /// Immediately saves `tab_id` (`⌘S` or toolbar Save button).
    pub fn kb_save_tab_now(&mut self, tab_id: &str) {
        self.kb_editor_flush_table_cell(tab_id);
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        self.kb_dispatch_save_tab(tab_id, KbSnapshotReason::Manual);
    }

    fn kb_dispatch_save_tab(&mut self, tab_id: &str, reason: KbSnapshotReason) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.conflict.is_some() {
            return;
        }
        let host_id = tb.host_id.clone();
        let kb_id = tb.kb_id.clone();
        let rel_path = tb.rel_path.clone();
        let base_revision = tb.revision;
        let local_raw = tb.editor.current_raw_markdown();
        let local_body = tb.editor.current_body_markdown();
        let seq = tb.next_save_seq;
        tb.next_save_seq = tb.next_save_seq.saturating_add(1);
        tb.save_in_flight_seq = Some(seq);
        tb.save_error = None;

        if self.live_mode {
            self.send_bridge(BridgeCommand::KbNoteUpdate {
                host_id,
                tab_id: tab_id.to_owned(),
                params: KbNoteUpdateParams {
                    kb_id,
                    rel_path,
                    base_revision,
                    raw_content: None,
                    body: Some(local_body.clone()),
                    properties: None,
                    note_type: None,
                    expected_sha256: None,
                    snapshot_reason: Some(reason),
                },
                local_raw,
                local_body,
                request_seq: seq,
            });
        }
    }

    /// Conflict Action 1: 保留本地 — force-saves local content on top of the latest remote revision.
    pub fn kb_resolve_conflict_keep_local(&mut self, tab_id: &str) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let Some(conflict) = tb.conflict.take() else {
            return;
        };
        let host_id = tb.host_id.clone();
        let kb_id = tb.kb_id.clone();
        let rel_path = tb.rel_path.clone();
        let new_base = conflict.detail.current_revision;
        let local_raw = conflict.local_raw;
        let local_body = conflict.local_body;
        let seq = tb.next_save_seq;
        tb.next_save_seq = tb.next_save_seq.saturating_add(1);
        tb.save_in_flight_seq = Some(seq);
        tb.revision = new_base;
        self.send_bridge(BridgeCommand::KbNoteUpdate {
            host_id,
            tab_id: tab_id.to_owned(),
            params: KbNoteUpdateParams {
                kb_id,
                rel_path,
                base_revision: new_base,
                raw_content: None,
                body: Some(local_body.clone()),
                properties: None,
                note_type: None,
                expected_sha256: None,
                snapshot_reason: Some(KbSnapshotReason::Manual),
            },
            local_raw,
            local_body,
            request_seq: seq,
        });
        self.show_toast("已按本地内容覆盖保存（旧版本已保留快照）");
    }

    /// Conflict Action 2: 采用远端 — discards conflicting local edits and loads remote revision.
    pub fn kb_resolve_conflict_use_remote(&mut self, tab_id: &str) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let Some(conflict) = tb.conflict.take() else {
            return;
        };
        tb.apply_saved_detail(conflict.detail.remote_note, true);
        tb.save_in_flight_seq = None;
        self.show_toast("已采用远端最新版本");
    }

    /// Conflict Action 3: 另存为冲突副本 — writes local content to a conflict copy file AND
    /// reloads the original tab with the remote revision so zero edits are lost!
    pub fn kb_resolve_conflict_save_copy(&mut self, tab_id: &str) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let Some(conflict) = tb.conflict.take() else {
            return;
        };
        let host_id = tb.host_id.clone();
        let kb_id = tb.kb_id.clone();
        let stem = strip_md_ext(&tb.rel_path);
        let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M");
        let copy_rel_path = format!("{stem} (冲突 {stamp}).md");
        let copy_title = format!("{} (冲突 {stamp})", tb.title);
        let local_body = conflict.local_body;
        tb.apply_saved_detail(conflict.detail.remote_note, true);
        tb.save_in_flight_seq = None;

        let target_pane = self.kb.active_pane;
        self.send_bridge(BridgeCommand::KbNoteCreate {
            host_id,
            params: KbNoteCreateParams {
                kb_id,
                rel_path: copy_rel_path,
                title: Some(copy_title),
                note_type: None,
                body: local_body,
                properties: None,
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
            target_pane,
        });
        self.show_toast("已另存本地修改为冲突副本，原笔记已同步远端版本");
    }

    // ------------------------------------------------------------------------
    // Frontmatter Property Bar Patch & Soft Diagnostic Quick-Fix
    // ------------------------------------------------------------------------

    /// Sends a typed `properties` patch via `kb.note.update` (with optimistic `base_revision`).
    pub fn kb_patch_note_property(&mut self, tab_id: &str, key: String, val: Value) {
        self.kb_editor_flush_table_cell(tab_id);
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let host_id = tb.host_id.clone();
        let kb_id = tb.kb_id.clone();
        let rel_path = tb.rel_path.clone();
        let base_revision = tb.revision;
        let local_raw = tb.editor.current_raw_markdown();
        let local_body = tb.editor.current_body_markdown();
        let is_dirty = tb.dirty;
        let seq = tb.next_save_seq;
        tb.next_save_seq = tb.next_save_seq.saturating_add(1);
        tb.save_in_flight_seq = Some(seq);

        let mut props = BTreeMap::new();
        props.insert(key, val);

        self.send_bridge(BridgeCommand::KbNoteUpdate {
            host_id,
            tab_id: tab_id.to_owned(),
            params: KbNoteUpdateParams {
                kb_id,
                rel_path,
                base_revision,
                raw_content: None,
                body: if is_dirty {
                    Some(local_body.clone())
                } else {
                    None
                },
                properties: Some(props),
                note_type: None,
                expected_sha256: None,
                snapshot_reason: Some(KbSnapshotReason::Manual),
            },
            local_raw,
            local_body,
            request_seq: seq,
        });
    }

    /// Sets or clears the `type` schema of `tab_id` via `kb.note.update`.
    pub fn kb_set_note_type(&mut self, tab_id: &str, note_type: Option<String>) {
        self.kb.prop_draft.type_menu_open = false;
        let val = match note_type {
            Some(slug) if !slug.is_empty() => Value::String(slug),
            _ => Value::Null,
        };
        self.kb_patch_note_property(tab_id, "type".into(), val);
    }

    /// Applies a 1-click quick fix for a soft `KbPropertyDiagnostic` warning.
    pub fn kb_quick_fix_diagnostic(&mut self, tab_id: &str, diag: KbPropertyDiagnostic) {
        let schema_field = self.kb.tab_by_id(tab_id).and_then(|tb| {
            let nt_slug = tb.note_type.as_deref()?;
            let cache = self.kb.caches.get(&tb.kb_id)?;
            let nt = cache.note_types.iter().find(|t| t.slug == nt_slug)?;
            nt.fields.iter().find(|f| f.key == diag.field_key).cloned()
        });

        let replacement = match diag.kind {
            KbDiagnosticKind::MissingRequired => schema_field
                .as_ref()
                .and_then(|f| {
                    f.default_value.clone().or_else(|| {
                        f.options.first().map(|o| {
                            if f.kind == pigcode_protocol::kb::KbFieldKind::MultiSelect {
                                Value::Array(vec![Value::String(o.value.clone())])
                            } else {
                                Value::String(o.value.clone())
                            }
                        })
                    })
                })
                .unwrap_or_else(|| Value::String(String::new())),
            KbDiagnosticKind::UnknownOption => schema_field
                .as_ref()
                .and_then(|f| {
                    f.options.first().map(|o| {
                        if f.kind == pigcode_protocol::kb::KbFieldKind::MultiSelect {
                            Value::Array(vec![Value::String(o.value.clone())])
                        } else {
                            Value::String(o.value.clone())
                        }
                    })
                })
                .unwrap_or(Value::Null),
            KbDiagnosticKind::TypeMismatch => {
                if let Some(f) = schema_field {
                    match f.kind {
                        pigcode_protocol::kb::KbFieldKind::Boolean => Value::Bool(false),
                        pigcode_protocol::kb::KbFieldKind::Number => Value::from(0),
                        pigcode_protocol::kb::KbFieldKind::Date => {
                            Value::String(chrono::Local::now().format("%Y-%m-%d").to_string())
                        }
                        _ => Value::String(
                            diag.raw_value
                                .as_ref()
                                .map(|v| v.to_string().trim_matches('"').to_owned())
                                .unwrap_or_default(),
                        ),
                    }
                } else {
                    Value::Null
                }
            }
            KbDiagnosticKind::BrokenRelation => Value::Null,
        };
        self.kb_patch_note_property(tab_id, diag.field_key, replacement);
    }

    // ------------------------------------------------------------------------
    // Right Inspector: Backlinks, Outlinks, Outline Jump/Reorder, History Diff & Rollback
    // ------------------------------------------------------------------------

    pub fn kb_refresh_inspector_for_focused(&mut self) {
        if !self.live_mode {
            return;
        }
        let Some((host_id, kb_id, note_key, rel_path)) = self.kb.focused_tab().map(|tb| {
            (
                tb.host_id.clone(),
                tb.kb_id.clone(),
                tb.note_key.clone(),
                tb.rel_path.clone(),
            )
        }) else {
            return;
        };
        self.kb.inspector.loaded_for_note_key = Some(note_key.clone());
        self.kb.inspector.history_loading = true;
        self.send_bridge(BridgeCommand::KbLinksRefresh {
            host_id: host_id.clone(),
            kb_id: kb_id.clone(),
            note_key: Some(note_key.clone()),
            rel_path: Some(rel_path.clone()),
        });
        self.send_bridge(BridgeCommand::KbHistoryList {
            host_id,
            kb_id,
            note_key: Some(note_key),
            rel_path: Some(rel_path),
        });
    }

    pub fn kb_load_history_diff(&mut self, kb_id: KbId, snapshot_id: KbSnapshotId) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        self.send_bridge(BridgeCommand::KbHistoryDiff {
            host_id,
            kb_id,
            snapshot_id,
        });
    }

    pub fn kb_restore_history_snapshot(
        &mut self,
        kb_id: KbId,
        snapshot_id: Option<KbSnapshotId>,
        batch_group_id: Option<String>,
    ) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        self.send_bridge(BridgeCommand::KbHistoryRestore {
            host_id,
            params: KbHistoryRestoreParams {
                kb_id,
                snapshot_id,
                batch_group_id,
            },
        });
    }

    /// Jumps the active editor viewport directly to the `heading_ordinal`-th heading block.
    pub fn kb_jump_to_heading(&mut self, heading_ordinal: usize, tx: &mut Tx) {
        let pane_idx = self.kb.active_pane;
        let target = self.kb.focused_tab().and_then(|tb| {
            let block = tb
                .editor
                .doc
                .blocks()
                .iter()
                .filter(|b| matches!(b.kind, BlockKind::Heading { .. }))
                .nth(heading_ordinal)?;
            Some((tb.id.clone(), block.id))
        });
        if let Some((tab_id, bid)) = target {
            tx.scroll_key_to(block_row_key(pane_idx, &tab_id, bid), 16.0);
            self.kb_editor_activate_block_at(pane_idx, &tab_id, bid, 0, tx);
        }
    }

    /// Moves heading section `heading_ordinal` (all blocks from that heading up to the next heading
    /// of equal or higher level) up or down by one sibling heading section cleanly as an Undoable edit!
    pub fn kb_reorder_heading(&mut self, heading_ordinal: usize, move_up: bool) {
        let Some(tab_id) = self.kb.focused_tab().map(|tb| tb.id.clone()) else {
            return;
        };
        let _ = self.kb_editor_sync_active_to_doc(&tab_id);
        let reordered = self.kb.tab_by_id(&tab_id).and_then(|tb| {
            let blocks = tb.editor.doc.blocks();
            let headings: Vec<(usize, u8)> = blocks
                .iter()
                .enumerate()
                .filter_map(|(idx, b)| match b.kind {
                    BlockKind::Heading { level, .. } => Some((idx, level)),
                    _ => None,
                })
                .collect();
            let &(start_idx, level) = headings.get(heading_ordinal)?;
            let end_idx = headings
                .iter()
                .skip(heading_ordinal + 1)
                .find(|&&(_, lv)| lv <= level)
                .map_or(blocks.len(), |&(idx, _)| idx);

            let (first_start, second_start, second_end) = if move_up {
                // Only swap with an earlier sibling at the SAME heading level; stop at any
                // higher-level parent heading (`lv < level`) so a child never jumps above its parent!
                let mut prev_sibling_start = None;
                for &(h_idx, lv) in headings[..heading_ordinal].iter().rev() {
                    if lv < level {
                        break;
                    }
                    if lv == level {
                        prev_sibling_start = Some(h_idx);
                        break;
                    }
                }
                let prev_start = prev_sibling_start?;
                (prev_start, start_idx, end_idx)
            } else {
                // Only swap with the immediately following sibling at the SAME heading level;
                // stop if `end_idx` is EOF or a higher-level heading (`next_level < level`).
                if end_idx >= blocks.len() {
                    return None;
                }
                let next_h_pos = headings.iter().position(|&(idx, _)| idx == end_idx)?;
                let next_level = headings[next_h_pos].1;
                if next_level != level {
                    return None;
                }
                let next_end = headings
                    .iter()
                    .skip(next_h_pos + 1)
                    .find(|&&(_, lv)| lv <= next_level)
                    .map_or(blocks.len(), |&(idx, _)| idx);
                (start_idx, end_idx, next_end)
            };

            let mut raws: Vec<String> = blocks.iter().map(|b| b.raw.clone()).collect();
            let first_slice: Vec<String> = raws[first_start..second_start].to_vec();
            let second_slice: Vec<String> = raws[second_start..second_end].to_vec();
            let sep_len = first_slice
                .iter()
                .rev()
                .take_while(|line| line.is_empty())
                .count();
            let tail_len = second_slice
                .iter()
                .rev()
                .take_while(|line| line.is_empty())
                .count();
            let first_core_end = first_slice.len().saturating_sub(sep_len);
            let second_core_end = second_slice.len().saturating_sub(tail_len);

            let mut swapped = Vec::with_capacity(second_end - first_start);
            swapped.extend_from_slice(&second_slice[..second_core_end]);
            swapped.extend_from_slice(&first_slice[first_core_end..]);
            swapped.extend_from_slice(&first_slice[..first_core_end]);
            swapped.extend_from_slice(&second_slice[second_core_end..]);
            raws.splice(first_start..second_end, swapped);

            // `DocumentBuffer` stores blank lines as empty `Paragraph` blocks and joins by `\n`.
            Some(raws.join("\n"))
        });

        if let Some(new_body) = reordered {
            if let Some(tb) = self.kb.tab_by_id_mut(&tab_id) {
                let all: DocSelection = tb.editor.doc.select_all();
                drop(tb.editor.doc.replace_selection(all, &new_body));
                tb.editor.active_block = None;
                tb.editor.bump_structure();
            }
            self.kb_mark_tab_dirty(&tab_id);
        }
    }

    // ------------------------------------------------------------------------
    // Search, Tag Filtering, Asset Chunk Loading & `⌘O` Quick Switcher
    // ------------------------------------------------------------------------

    pub fn kb_select_tag_filter(&mut self, tag: Option<String>) {
        self.kb.selected_tag = tag.clone();
        self.kb.tag_filter_hits.clear();
        let Some(tag_str) = tag else {
            return;
        };
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbSearch {
                host_id: kb.host_id,
                params: KbSearchParams {
                    kb_id: Some(kb.id.clone()),
                    kb_ids: Vec::new(),
                    query: KbSearchQuery {
                        tags: vec![tag_str.clone()],
                        limit: Some(100),
                        ..KbSearchQuery::default()
                    },
                },
                purpose: KbSearchPurpose::TagFilter {
                    kb_id: kb.id,
                    tag: tag_str,
                },
            });
        }
    }

    pub fn kb_dispatch_wikilink_search(
        &mut self,
        host_id: HostId,
        kb_id: KbId,
        query_text: String,
        pane_index: usize,
        generation: u64,
    ) {
        if !self.live_mode {
            return;
        }
        self.send_bridge(BridgeCommand::KbSearch {
            host_id,
            params: KbSearchParams {
                kb_id: Some(kb_id),
                kb_ids: Vec::new(),
                query: KbSearchQuery {
                    text: (!query_text.trim().is_empty()).then_some(query_text),
                    limit: Some(12),
                    ..KbSearchQuery::default()
                },
            },
            purpose: KbSearchPurpose::WikilinkCompletion {
                pane_index,
                generation,
            },
        });
    }

    /// Scans all `EmbedBlock` entries in `tab_id` and automatically queues `kb.asset.readChunk`
    /// or `kb.note.read` for any uncached image/note embed.
    pub fn kb_ensure_tab_embeds_loaded(&mut self, tab_id: &str) {
        if !self.live_mode {
            return;
        }
        let embeds = self.kb.tab_by_id(tab_id).map(|tb| {
            let list: Vec<(EmbedKind, String)> = tb
                .editor
                .doc
                .blocks()
                .iter()
                .filter_map(|b| match &b.kind {
                    BlockKind::EmbedBlock {
                        target, embed_kind, ..
                    } => Some((*embed_kind, target.clone())),
                    _ => None,
                })
                .collect();
            (tb.host_id.clone(), tb.kb_id.clone(), list)
        });
        let Some((host_id, kb_id, list)) = embeds else {
            return;
        };
        for (kind, target) in list {
            match kind {
                EmbedKind::Image => {
                    let clean = target.trim().trim_start_matches("./").to_owned();
                    let key = (kb_id.clone(), clean.clone());
                    if !self.kb.asset_cache.contains_key(&key)
                        && !self.kb.loading_assets.contains(&key)
                        && !self.kb.failed_assets.contains_key(&key)
                    {
                        self.kb_request_asset_load(&kb_id, &clean);
                    }
                }
                EmbedKind::Note => {
                    let base = target
                        .split('|')
                        .next()
                        .unwrap_or(&target)
                        .split('#')
                        .next()
                        .unwrap_or(&target)
                        .trim()
                        .to_owned();
                    let key = (kb_id.clone(), base.clone());
                    if !self.kb.embed_previews.contains_key(&key)
                        && !self.kb.loading_embeds.contains(&key)
                    {
                        let rel = if base.ends_with(".md") {
                            base.clone()
                        } else {
                            format!("{base}.md")
                        };
                        self.kb.loading_embeds.insert(key);
                        self.send_bridge(BridgeCommand::KbNoteRead {
                            host_id: host_id.clone(),
                            kb_id: kb_id.clone(),
                            rel_path: Some(rel),
                            note_key: None,
                            target_pane: 0,
                            open_in_new_tab: false,
                            focus_anchor: None,
                            is_hot_reload: false,
                            is_embed_preview: true,
                        });
                    }
                }
            }
        }
    }

    /// Triggers chunked `kb.asset.readChunk` loading for `(kb_id, rel_path)`.
    pub fn kb_request_asset_load(&mut self, kb_id: &KbId, rel_path: &str) {
        if !self.live_mode {
            return;
        }
        let Some(host_id) = self.kb.kb_by_id(kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let key = (kb_id.clone(), rel_path.to_owned());
        if self.kb.loading_assets.contains(&key) {
            return;
        }
        let cached_sha256 = self.kb.asset_cache.get(&key).map(|a| a.sha256.clone());
        self.kb.failed_assets.remove(&key);
        self.kb.loading_assets.insert(key);
        self.send_bridge(BridgeCommand::KbAssetLoad {
            host_id,
            kb_id: kb_id.clone(),
            rel_path: rel_path.to_owned(),
            cached_sha256,
        });
    }

    /// Opens `⌘O` Quick Switcher modal and fires initial live `kb.search`.
    pub fn kb_open_quick_switcher(&mut self, tx: &mut Tx) {
        if !self.kb_feature_enabled() {
            return;
        }
        self.kb.quick_switcher.open = true;
        self.kb.quick_switcher.query.replace_text(String::new());
        self.kb.quick_switcher.query.focused = true;
        self.kb.quick_switcher.selected_idx = 0;
        tx.focus("kb_quick_switcher_input", false);
        self.kb_trigger_quick_switcher_search();
    }

    pub fn kb_close_quick_switcher(&mut self) {
        self.kb.quick_switcher.open = false;
        self.kb.quick_switcher.query.focused = false;
    }

    pub fn kb_trigger_quick_switcher_search(&mut self) {
        self.kb.quick_switcher.generation = self.kb.quick_switcher.generation.saturating_add(1);
        let search_gen = self.kb.quick_switcher.generation;
        self.kb.quick_switcher.selected_idx = 0;
        self.kb.quick_switcher.results.clear();

        if !self.live_mode {
            return;
        }
        let q = self.kb.quick_switcher.query.text.trim().to_owned();
        let text_opt = (!q.is_empty()).then_some(q);

        if !self.kb.quick_switcher.scope_all_kbs
            && let Some(kb) = self.kb.active_kb().cloned()
        {
            self.send_bridge(BridgeCommand::KbSearch {
                host_id: kb.host_id,
                params: KbSearchParams {
                    kb_id: Some(kb.id),
                    kb_ids: Vec::new(),
                    query: KbSearchQuery {
                        text: text_opt,
                        limit: Some(30),
                        ..KbSearchQuery::default()
                    },
                },
                purpose: KbSearchPurpose::QuickSwitcher {
                    generation: search_gen,
                },
            });
            return;
        }

        // Search across ALL KBs grouped by host!
        let mut by_host: BTreeMap<HostId, Vec<KbId>> = BTreeMap::new();
        for kb in &self.kb.kbs {
            by_host
                .entry(kb.host_id.clone())
                .or_default()
                .push(kb.id.clone());
        }
        for (host_id, kb_ids) in by_host {
            self.send_bridge(BridgeCommand::KbSearch {
                host_id,
                params: KbSearchParams {
                    kb_id: None,
                    kb_ids,
                    query: KbSearchQuery {
                        text: text_opt.clone(),
                        limit: Some(30),
                        ..KbSearchQuery::default()
                    },
                },
                purpose: KbSearchPurpose::QuickSwitcher {
                    generation: search_gen,
                },
            });
        }
    }

    // ------------------------------------------------------------------------
    // BridgeEvent & HostEvent Reducers
    // ------------------------------------------------------------------------

    /// Handles KB-specific `BridgeEvent`s pushed from `HostBridge`. Returns `true` if handled.
    pub fn kb_apply_bridge_event(&mut self, event: BridgeEvent) -> Option<BridgeEvent> {
        match event {
            BridgeEvent::KbListLoaded { host_id, kbs } => {
                self.store.set_host_kbs(&host_id, kbs.clone());
                self.kb.kbs.retain(|k| k.host_id != host_id);
                self.kb.kbs.extend(kbs);
                self.kb.kbs.sort_by(|a, b| {
                    let a_local = self.store.host(&a.host_id).is_some_and(|h| h.is_local);
                    let b_local = self.store.host(&b.host_id).is_some_and(|h| h.is_local);
                    b_local
                        .cmp(&a_local)
                        .then_with(|| a.host_id.0.cmp(&b.host_id.0))
                        .then_with(|| a.name.cmp(&b.name))
                });
                if self.kb.active_kb_id.is_none()
                    && let Some(first) = self.kb.kbs.first().cloned()
                {
                    self.kb_select_active(first.id);
                } else if let Some(active_id) = self.kb.active_kb_id.clone()
                    && let Some(active_kb) = self.kb.kb_by_id(&active_id).cloned()
                    && self.kb.draft.loaded_kb_id.as_ref() != Some(&active_id)
                {
                    self.kb_load_settings_draft(&active_kb);
                }
                None
            }
            BridgeEvent::KbFolderPicked { purpose, path } => {
                self.kb.draft.create_path.replace_text(path.clone());
                if purpose == KbFolderPickPurpose::RegisterExisting
                    && self.kb.draft.create_name.text.trim().is_empty()
                    && let Some(leaf) = Path::new(&path).file_name().and_then(|s| s.to_str())
                {
                    self.kb.draft.create_name.replace_text(leaf.to_owned());
                }
                None
            }
            BridgeEvent::KbMutated {
                host_id,
                kb,
                toast,
                select_kb,
            } => {
                if let Some(slot) = self.kb.kbs.iter_mut().find(|k| k.id == kb.id) {
                    *slot = kb.clone();
                } else {
                    self.kb.kbs.push(kb.clone());
                }
                let host_kbs: Vec<KbSummary> = self
                    .kb
                    .kbs
                    .iter()
                    .filter(|k| k.host_id == host_id)
                    .cloned()
                    .collect();
                self.store.set_host_kbs(&host_id, host_kbs);
                if select_kb || self.kb.active_kb_id.is_none() {
                    self.kb_select_active(kb.id.clone());
                    self.kb.settings_open = false;
                } else if self.kb.active_kb_id.as_ref() == Some(&kb.id) {
                    self.kb_load_settings_draft(&kb);
                }
                self.show_toast(toast);
                None
            }
            BridgeEvent::KbUnregistered {
                host_id,
                kb_id,
                deleted_files,
            } => {
                self.kb.kbs.retain(|k| k.id != kb_id);
                self.kb.caches.remove(&kb_id);
                let host_kbs: Vec<KbSummary> = self
                    .kb
                    .kbs
                    .iter()
                    .filter(|k| k.host_id == host_id)
                    .cloned()
                    .collect();
                self.store.set_host_kbs(&host_id, host_kbs);

                // Close tabs belonging to the removed KB.
                let dead_tabs: HashSet<String> = self
                    .kb
                    .tabs
                    .iter()
                    .filter(|t| t.kb_id == kb_id)
                    .map(|t| t.id.clone())
                    .collect();
                self.kb.tabs.retain(|t| !dead_tabs.contains(&t.id));
                for pane in &mut self.kb.panes {
                    pane.tab_ids.retain(|id| !dead_tabs.contains(id));
                    if pane
                        .active_tab_id
                        .as_ref()
                        .is_some_and(|id| dead_tabs.contains(id))
                    {
                        pane.active_tab_id = pane.tab_ids.first().cloned();
                    }
                }
                if self.kb.active_kb_id.as_ref() == Some(&kb_id) {
                    self.kb.active_kb_id = None;
                    self.kb.active_host_id = None;
                    if let Some(next) = self.kb.kbs.first().cloned() {
                        self.kb_select_active(next.id);
                    }
                }
                self.show_toast(if deleted_files {
                    "已移除知识库并删除本地文件"
                } else {
                    "已取消注册知识库（本地目录文件已完整保留）"
                });
                None
            }
            BridgeEvent::KbReindexed { result } => {
                let kb_id = result.kb_id.clone();
                self.kb_refresh_kb_contents(&kb_id);
                self.show_toast(format!(
                    "索引重建完成：{} 篇笔记 · {} 个资源（{}ms）",
                    result.indexed_notes, result.indexed_assets, result.duration_ms
                ));
                None
            }
            BridgeEvent::KbTreeLoaded {
                kb_id,
                root,
                total_notes,
            } => {
                let cache = self.kb.caches.entry(kb_id.clone()).or_default();
                let first_load = cache.tree.is_empty() && cache.expanded_folders.is_empty();
                cache.tree = root;
                cache.total_notes = total_notes;
                if first_load {
                    for node in &cache.tree {
                        if node.kind == KbTreeNodeKind::Folder {
                            cache.expanded_folders.insert(node.rel_path.clone());
                        }
                    }
                }
                if let Some(kb) = self.kb.kbs.iter_mut().find(|k| k.id == kb_id) {
                    kb.note_count = total_notes;
                }
                None
            }
            BridgeEvent::KbNoteLoaded {
                host_id,
                kb_id,
                note,
                target_pane,
                open_in_new_tab,
                focus_anchor,
                is_hot_reload,
                is_embed_preview,
            } => {
                let detail = *note;
                if is_embed_preview {
                    let key = (kb_id.clone(), detail.summary.rel_path.clone());
                    let key_no_md = (
                        kb_id.clone(),
                        strip_md_ext(&detail.summary.rel_path).to_owned(),
                    );
                    self.kb.loading_embeds.remove(&key);
                    self.kb.loading_embeds.remove(&key_no_md);
                    let excerpt: String = detail
                        .body
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty() && !l.starts_with('#'))
                        .take(3)
                        .collect::<Vec<_>>()
                        .join(" ");
                    let ep = KbEmbedPreview {
                        rel_path: detail.summary.rel_path.clone(),
                        title: detail.summary.title.clone(),
                        tags: detail.summary.tags.clone(),
                        excerpt: if excerpt.is_empty() {
                            "（空笔记）".into()
                        } else {
                            excerpt
                        },
                    };
                    self.kb.embed_previews.insert(key, ep.clone());
                    self.kb.embed_previews.insert(key_no_md, ep);
                    return None;
                }

                if is_hot_reload {
                    let matching_ids: Vec<String> = self
                        .kb
                        .tabs
                        .iter()
                        .filter(|tb| {
                            tb.kb_id == kb_id
                                && (tb.rel_path == detail.summary.rel_path
                                    || tb.note_key == detail.summary.note_key)
                                && !tb.dirty
                                && tb.save_in_flight_seq.is_none()
                        })
                        .map(|tb| tb.id.clone())
                        .collect();
                    for tid in matching_ids {
                        if let Some(tb) = self.kb.tab_by_id_mut(&tid) {
                            let content_changed = tb.content_sha256 != detail.content_sha256;
                            tb.apply_saved_detail(detail.clone(), content_changed);
                        }
                        self.kb_ensure_tab_embeds_loaded(&tid);
                    }
                    self.kb_refresh_inspector_for_focused();
                    return None;
                }

                self.kb_mount_note_in_pane(host_id, kb_id, detail, target_pane, open_in_new_tab);
                if let Some(anchor) = focus_anchor
                    && let Some(tb) = self.kb.pane_active_tab_mut(target_pane)
                {
                    let needle = anchor.trim().trim_start_matches('#').to_lowercase();
                    if let Some(block) = tb.editor.doc.blocks().iter().find(|b| {
                        matches!(b.kind, BlockKind::Heading { .. })
                            && b.raw.to_lowercase().contains(&needle)
                    }) {
                        tb.editor.active_block = Some(block.id);
                    }
                }
                None
            }
            BridgeEvent::KbNoteCreated {
                host_id,
                kb_id,
                note,
                target_pane,
                toast,
            } => {
                let detail = *note;
                let created_rel = detail.summary.rel_path.clone();
                let should_focus_title = self
                    .kb
                    .pending_new_blank_note_rel
                    .as_ref()
                    .is_some_and(|(k, r)| *k == kb_id && *r == created_rel);
                if should_focus_title {
                    self.kb.pending_new_blank_note_rel = None;
                }
                self.kb_mount_note_in_pane(host_id, kb_id.clone(), detail, target_pane, true);
                if should_focus_title {
                    let p = target_pane.min(1);
                    if let Some(tid) = self.kb.panes[p].active_tab_id.clone() {
                        if let Some(tb) = self.kb.tab_by_id_mut(&tid) {
                            let len = tb.inline_title_edit.text.len();
                            tb.inline_title_edit.anchor = 0;
                            tb.inline_title_edit.focus = len;
                            tb.inline_title_edit.focused = true;
                        }
                        self.kb.pending_focus_inline_title = Some((p, tid));
                    }
                }
                self.kb_refresh_kb_contents(&kb_id);
                if let Some(msg) = toast {
                    self.show_toast(msg);
                }
                None
            }
            BridgeEvent::KbNoteUpdated {
                kb_id,
                tab_id,
                note,
                request_seq,
            } => {
                let detail = *note;
                let mut need_resave = false;
                if let Some(tb) = self.kb.tab_by_id_mut(&tab_id) {
                    let is_latest = tb.save_in_flight_seq == Some(request_seq);
                    if is_latest {
                        tb.save_in_flight_seq = None;
                    }
                    // Check if user kept typing after this save was dispatched.
                    let local_body_now = tb.editor.current_body_markdown();
                    let body_matches_saved =
                        local_body_now.trim_end() == detail.body.trim_end();
                    // Reload editor only if properties/frontmatter changed while body wasn't edited further.
                    let fm_changed = tb.properties != detail.properties
                        || tb.note_type != detail.summary.note_type;
                    if body_matches_saved {
                        tb.apply_saved_detail(detail.clone(), fm_changed);
                        tb.dirty = false;
                        tb.dirty_since = None;
                    } else {
                        // Keep newer local edits, advance revision so next debounced save succeeds!
                        tb.revision = detail.summary.revision;
                        tb.content_sha256 = detail.content_sha256;
                        tb.properties = detail.properties;
                        tb.diagnostics = detail.diagnostics;
                        tb.dirty = true;
                        tb.dirty_since = Some(Instant::now());
                        need_resave = false;
                    }
                }
                let _ = need_resave;
                self.kb_refresh_inspector_for_focused();
                let _ = kb_id;
                None
            }
            BridgeEvent::KbNoteConflict {
                tab_id,
                conflict,
                local_raw,
                local_body,
                request_seq,
            } => {
                let detail = *conflict;
                let (diff, _, _) = pigcode_kb::unified_diff(
                    &format!("远端 rev.{}", detail.current_revision),
                    &detail.remote_note.raw_content,
                    &format!("本地修改 (基于 rev.{})", detail.expected_revision),
                    &local_raw,
                    3,
                );
                if let Some(tb) = self.kb.tab_by_id_mut(&tab_id) {
                    if tb.save_in_flight_seq == Some(request_seq) {
                        tb.save_in_flight_seq = None;
                    }
                    tb.conflict = Some(KbConflictState {
                        detail,
                        local_raw,
                        local_body,
                        unified_diff: diff,
                    });
                    tb.save_error = Some("检测到并发写入冲突，请选择合并方案".into());
                }
                self.show_toast("检测到版本冲突：已暂停覆盖，请在顶部选择保留本地 / 采用远端 / 另存副本");
                None
            }
            BridgeEvent::KbNoteSaveFailed {
                tab_id,
                request_seq,
                error,
            } => {
                if let Some(tb) = self.kb.tab_by_id_mut(&tab_id) {
                    if tb.save_in_flight_seq == Some(request_seq) {
                        tb.save_in_flight_seq = None;
                    }
                    tb.save_error = Some(error.clone());
                }
                self.show_toast(format!("保存笔记失败: {error}"));
                None
            }
            BridgeEvent::KbNoteRenamed {
                host_id,
                kb_id,
                from_rel_path,
                result,
            } => {
                let res = *result;
                // Update any open tabs pointing to the renamed note (match old path, new path,
                // or note_key in case `HostEvent::KbNoteChanged` arrived just before the RPC reply).
                for tb in &mut self.kb.tabs {
                    if tb.kb_id == kb_id
                        && (tb.rel_path == from_rel_path
                            || tb.rel_path == res.note.summary.rel_path
                            || tb.note_key == res.note.summary.note_key)
                    {
                        let content_changed = tb.content_sha256 != res.note.content_sha256;
                        tb.apply_saved_detail(res.note.clone(), !tb.dirty && content_changed);
                    }
                }
                // Hot-reload any clean open tabs whose backlinks were auto-refactored!
                for affected_path in &res.affected_paths {
                    let has_clean_tab = self.kb.tabs.iter().any(|tb| {
                        tb.kb_id == kb_id && tb.rel_path == *affected_path && !tb.dirty
                    });
                    if has_clean_tab {
                        self.send_bridge(BridgeCommand::KbNoteRead {
                            host_id: host_id.clone(),
                            kb_id: kb_id.clone(),
                            rel_path: Some(affected_path.clone()),
                            note_key: None,
                            target_pane: 0,
                            open_in_new_tab: false,
                            focus_anchor: None,
                            is_hot_reload: true,
                            is_embed_preview: false,
                        });
                    }
                }
                self.kb_refresh_kb_contents(&kb_id);
                self.kb_refresh_inspector_for_focused();
                if res.updated_backlinks > 0 {
                    self.show_toast(format!(
                        "已重命名为「{}」并自动重构 {} 处双链引用",
                        res.note.summary.rel_path, res.updated_backlinks
                    ));
                } else {
                    self.show_toast(format!("已重命名为「{}」", res.note.summary.rel_path));
                }
                None
            }
            BridgeEvent::KbNoteDeleted {
                kb_id,
                rel_path,
                trash_item,
            } => {
                let dead_tabs: HashSet<String> = self
                    .kb
                    .tabs
                    .iter()
                    .filter(|t| t.kb_id == kb_id && t.rel_path == rel_path)
                    .map(|t| t.id.clone())
                    .collect();
                self.kb.tabs.retain(|t| !dead_tabs.contains(&t.id));
                for pane in &mut self.kb.panes {
                    pane.tab_ids.retain(|id| !dead_tabs.contains(id));
                    if pane
                        .active_tab_id
                        .as_ref()
                        .is_some_and(|id| dead_tabs.contains(id))
                    {
                        pane.active_tab_id = pane.tab_ids.first().cloned();
                    }
                }
                self.kb_refresh_kb_contents(&kb_id);
                self.show_toast(format!("已移入回收站「{}」", trash_item.title));
                None
            }
            BridgeEvent::KbNoteRestored {
                host_id,
                kb_id,
                result,
            } => {
                let res = *result;
                if let Some(note) = res.note {
                    let pane = self.kb.active_pane;
                    self.kb_mount_note_in_pane(host_id, kb_id.clone(), note, pane, true);
                }
                self.kb_refresh_kb_contents(&kb_id);
                self.show_toast(format!("已从回收站恢复「{}」", res.rel_path));
                None
            }
            BridgeEvent::KbTrashLoaded { kb_id, items } => {
                self.kb.caches.entry(kb_id).or_default().trash = items;
                None
            }
            BridgeEvent::KbTrashPurged {
                kb_id,
                purged_count,
            } => {
                self.kb_refresh_kb_contents(&kb_id);
                self.show_toast(format!("已永久清理 {purged_count} 项回收站条目"));
                None
            }
            BridgeEvent::KbHistoryLoaded { snapshots } => {
                self.kb.inspector.history = snapshots;
                self.kb.inspector.history_loading = false;
                None
            }
            BridgeEvent::KbHistoryDiffLoaded { diff } => {
                self.kb.inspector.selected_snapshot_diff = Some(*diff);
                None
            }
            BridgeEvent::KbHistoryRestored {
                host_id,
                kb_id,
                result,
            } => {
                self.kb.inspector.selected_snapshot_diff = None;
                for rel in &result.restored_paths {
                    self.send_bridge(BridgeCommand::KbNoteRead {
                        host_id: host_id.clone(),
                        kb_id: kb_id.clone(),
                        rel_path: Some(rel.clone()),
                        note_key: None,
                        target_pane: 0,
                        open_in_new_tab: false,
                        focus_anchor: None,
                        is_hot_reload: true,
                        is_embed_preview: false,
                    });
                }
                self.kb_refresh_kb_contents(&kb_id);
                self.kb_refresh_inspector_for_focused();
                self.show_toast(format!(
                    "已回滚 {} 篇笔记（回滚前已自动备份）",
                    result.restored_count
                ));
                None
            }
            BridgeEvent::KbSearchLoaded {
                host_id,
                purpose,
                hits,
            } => {
                match purpose {
                    KbSearchPurpose::KbIndexHydrate { kb_id } => {
                        let summaries = hits.into_iter().map(|h| h.note).collect();
                        self.kb.caches.entry(kb_id).or_default().note_summaries = summaries;
                    }
                    KbSearchPurpose::QuickSwitcher { generation } => {
                        if generation == self.kb.quick_switcher.generation {
                            for h in hits {
                                self.kb.quick_switcher.results.push((host_id.clone(), h));
                            }
                            self.kb.quick_switcher.results.sort_by(|a, b| {
                                b.1.score
                                    .partial_cmp(&a.1.score)
                                    .unwrap_or(std::cmp::Ordering::Equal)
                                    .then_with(|| b.1.note.updated_at.cmp(&a.1.note.updated_at))
                            });
                        }
                    }
                    KbSearchPurpose::WikilinkCompletion {
                        pane_index,
                        generation,
                    } => {
                        if let Some(tb) = self.kb.pane_active_tab_mut(pane_index)
                            && tb.editor.wiki_search_gen == generation
                        {
                            tb.editor.live_wiki_hits = hits;
                        }
                    }
                    KbSearchPurpose::TagFilter { tag, .. } => {
                        if self.kb.selected_tag.as_deref() == Some(tag.as_str()) {
                            self.kb.tag_filter_hits = hits;
                        }
                    }
                }
                None
            }
            BridgeEvent::KbLinksLoaded {
                note_key,
                backlinks,
                outlinks,
            } => {
                self.kb.inspector.loaded_for_note_key = Some(note_key);
                self.kb.inspector.backlinks = backlinks;
                self.kb.inspector.outlinks = outlinks;
                None
            }
            BridgeEvent::KbTypesLoaded { kb_id, types } => {
                self.kb.caches.entry(kb_id).or_default().note_types = types;
                None
            }
            BridgeEvent::KbTemplatesLoaded { kb_id, templates } => {
                self.kb.caches.entry(kb_id).or_default().templates = templates;
                None
            }
            BridgeEvent::KbBookmarksLoaded { kb_id, items } => {
                self.kb.caches.entry(kb_id).or_default().bookmarks = items;
                None
            }
            BridgeEvent::KbAssetLoaded {
                kb_id,
                asset,
                bytes,
                not_modified,
            } => {
                let key = (kb_id, asset.rel_path.clone());
                self.kb.loading_assets.remove(&key);
                self.kb.failed_assets.remove(&key);
                if !not_modified
                    && let Some(raw_bytes) = bytes
                {
                    let img = self.attachment_image_cache.load(raw_bytes.to_vec());
                    self.kb.asset_cache.insert(
                        key,
                        KbCachedAsset {
                            sha256: asset.sha256,
                            byte_size: asset.byte_size,
                            image: Some(img),
                        },
                    );
                }
                None
            }
            BridgeEvent::KbAssetFailed {
                kb_id,
                rel_path,
                error,
            } => {
                let key = (kb_id, rel_path);
                self.kb.loading_assets.remove(&key);
                self.kb.failed_assets.insert(key, error);
                None
            }
            other => Some(other),
        }
    }

    /// Handles live push `HostEvent::KbChanged` / `KbNoteChanged` / `KbSchemaChanged` from Host.
    pub fn kb_handle_host_event(&mut self, host_id: &HostId, event: &HostEvent) {
        match event {
            HostEvent::KbChanged {
                kb_id, kind, kb, ..
            } => {
                if *kind == KbChangeKind::Unregistered {
                    self.kb.kbs.retain(|k| &k.id != kb_id);
                    self.kb.caches.remove(kb_id);
                } else if let Some(summary) = kb {
                    if let Some(slot) = self.kb.kbs.iter_mut().find(|k| k.id == summary.id) {
                        *slot = summary.clone();
                    } else {
                        self.kb.kbs.push(summary.clone());
                    }
                    if self.kb.active_kb_id.as_ref() == Some(kb_id) {
                        self.kb_load_settings_draft(summary);
                    }
                }
                if *kind == KbChangeKind::ReindexCompleted
                    && self.kb.active_kb_id.as_ref() == Some(kb_id)
                {
                    self.kb_refresh_kb_contents(kb_id);
                }
            }
            HostEvent::KbNoteChanged {
                kb_id,
                note_key,
                rel_path,
                previous_rel_path,
                revision,
                kind,
                ..
            } => {
                if self.kb.active_kb_id.as_ref() == Some(kb_id) {
                    self.kb_refresh_kb_contents(kb_id);
                }
                // Hot-reload any clean open tab whose revision is behind the incoming change!
                let mut need_hot_reload = false;
                for tb in &mut self.kb.tabs {
                    let matches_tab = tb.kb_id == *kb_id
                        && (tb.rel_path == *rel_path
                            || tb.note_key == *note_key
                            || previous_rel_path
                                .as_deref()
                                .is_some_and(|prev| tb.rel_path == prev));
                    if !matches_tab {
                        continue;
                    }
                    if *kind == KbNoteChangeKind::Deleted {
                        tb.save_error = Some("该笔记已在外部被删除或移入回收站".into());
                        continue;
                    }
                    if *revision > tb.revision {
                        if !tb.dirty && tb.save_in_flight_seq.is_none() {
                            tb.rel_path = rel_path.clone();
                            need_hot_reload = true;
                        } else {
                            tb.save_error =
                                Some(format!("远端已更新至 rev.{revision}（保存时将提示合并）"));
                        }
                    }
                }
                if need_hot_reload && self.live_mode {
                    self.send_bridge(BridgeCommand::KbNoteRead {
                        host_id: host_id.clone(),
                        kb_id: kb_id.clone(),
                        rel_path: Some(rel_path.clone()),
                        note_key: None,
                        target_pane: 0,
                        open_in_new_tab: false,
                        focus_anchor: None,
                        is_hot_reload: true,
                        is_embed_preview: false,
                    });
                }
                if self
                    .kb
                    .focused_tab()
                    .is_some_and(|tb| tb.kb_id == *kb_id && tb.rel_path == *rel_path)
                {
                    self.kb_refresh_inspector_for_focused();
                }
            }
            HostEvent::KbSchemaChanged { kb_id, .. } if self.live_mode => {
                self.send_bridge(BridgeCommand::KbTypeList {
                    host_id: host_id.clone(),
                    kb_id: kb_id.clone(),
                });
                self.send_bridge(BridgeCommand::KbTemplateList {
                    host_id: host_id.clone(),
                    kb_id: kb_id.clone(),
                });
            }
            _ => {}
        }
    }

    fn kb_mount_note_in_pane(
        &mut self,
        host_id: HostId,
        kb_id: KbId,
        detail: KbNoteDetail,
        target_pane: usize,
        open_in_new_tab: bool,
    ) {
        let pane_idx = if self.kb.split_mode == KbSplitMode::Single {
            0
        } else {
            target_pane.min(1)
        };
        let rel_path = detail.summary.rel_path.clone();
        let title = detail.summary.title.clone();

        // Record in recent notes for `⌘O` Quick Switcher.
        self.kb
            .quick_switcher
            .recent
            .retain(|(_, kid, p, _)| !(kid == &kb_id && p == &rel_path));
        self.kb.quick_switcher.recent.insert(
            0,
            (host_id.clone(), kb_id.clone(), rel_path.clone(), title),
        );
        self.kb.quick_switcher.recent.truncate(20);

        // Reuse existing tab in `pane_idx` if already open for the same note.
        if let Some(existing_tid) = self.kb.panes[pane_idx]
            .tab_ids
            .iter()
            .find(|tid| {
                self.kb
                    .tab_by_id(tid)
                    .is_some_and(|tb| tb.kb_id == kb_id && tb.rel_path == rel_path)
            })
            .cloned()
        {
            if let Some(tb) = self.kb.tab_by_id_mut(&existing_tid)
                && !tb.dirty
            {
                tb.apply_saved_detail(detail, true);
            }
            self.kb.panes[pane_idx].active_tab_id = Some(existing_tid.clone());
            self.kb.active_pane = pane_idx;
            self.kb_ensure_tab_embeds_loaded(&existing_tid);
            self.kb_refresh_inspector_for_focused();
            return;
        }

        // Create new tab (or replace unpinned clean active tab when `!open_in_new_tab`? Keeping multi-tab opens clean tabs so users build tab bars effortlessly!).
        let _ = open_in_new_tab;
        let tab_id = format!("kbtab-{}", self.kb.next_tab_seq);
        self.kb.next_tab_seq = self.kb.next_tab_seq.saturating_add(1);
        let mut tab = KbTabState::from_detail(tab_id.clone(), host_id, kb_id, detail);
        if tab.anchors.is_empty() {
            tab.anchors = extract_anchors_from_doc(&tab.editor.doc);
        }
        self.kb.tabs.push(tab);
        self.kb.panes[pane_idx].tab_ids.push(tab_id.clone());
        self.kb.panes[pane_idx].active_tab_id = Some(tab_id.clone());
        self.kb.active_pane = pane_idx;
        self.kb.settings_open = false;
        self.kb_ensure_tab_embeds_loaded(&tab_id);
        self.kb_refresh_inspector_for_focused();
    }

    /// Populates a deterministic showcase KB workspace for `--scene kb-workspace-*` visual regression
    /// screenshots (used ONLY in headless `--snap`/`--scene` mode; live app uses real Host RPCs!).
    pub fn load_kb_workspace_scene_fixture(&mut self, open_settings: bool) {
        use pigcode_protocol::kb::{
            KbAnchor, KbAnchorKind, KbBacklinkItem, KbFieldDef, KbFieldKind, KbLinkKind,
            KbNoteSummary, KbNoteType, KbOutlinkItem, KbProjectMount, KbSelectOption,
            KbSnapshotId, KbSnapshotSummary, KbTrashId, KbTrashItem, KbTrashItemKind,
        };

        self.settings.kb_enabled = true;
        self.nav = PrimaryNav::KnowledgeBase;
        self.kb.clear_for_live_boot();

        let local_hid = HostId("host_local".into());
        let remote_hid = HostId("host_nas".into());
        self.local_host_id = Some(local_hid.clone());
        self.hosts = vec![
            crate::state::HostUiMeta {
                id: local_hid.0.clone(),
                name: "MacBook Pro · 本机".into(),
                is_local: true,
                online: true,
                channel_label: "本机直连".into(),
                dot: crate::ui::theme::HostDotColor::Teal,
            },
            crate::state::HostUiMeta {
                id: remote_hid.0.clone(),
                name: "Studio NAS · 远程".into(),
                is_local: false,
                online: true,
                channel_label: "局域网直连".into(),
                dot: crate::ui::theme::HostDotColor::Blue,
            },
        ];
        self.projects = vec![
            crate::state::ProjectUiItem {
                id: "proj_pigcode".into(),
                name: "pigcode".into(),
                host_id: local_hid.0.clone(),
                root_path: Some("/Users/dev/code/pigcode".into()),
                is_git: true,
                default_branch: Some("main".into()),
            },
            crate::state::ProjectUiItem {
                id: "proj_relay".into(),
                name: "pigcode-relay".into(),
                host_id: local_hid.0.clone(),
                root_path: Some("/Users/dev/code/pigcode-relay".into()),
                is_git: true,
                default_branch: Some("main".into()),
            },
        ];
        let kb1_id = KbId("kb_01ARCH000000000000000001".into());
        let kb2_id = KbId("kb_01OPS0000000000000000002".into());

        let kb1 = KbSummary {
            id: kb1_id.clone(),
            host_id: local_hid.clone(),
            name: "工程架构知识库".into(),
            root_path: Some("/Users/dev/Documents/pigcode-kb".into()),
            description: "系统架构 ADR、排障复盘与核心规范".into(),
            global_enabled: true,
            default_agent_policy: KbAgentPolicy::ApprovalWrite,
            trash_retention_days: 30,
            has_meta_layer: true,
            note_count: 5,
            mounted_projects: vec![KbProjectMount {
                project_id: ProjectId("proj_pigcode".into()),
                agent_policy_override: Some(KbAgentPolicy::AutoWrite),
                mounted_at: "2026-12-07T09:00:00Z".into(),
            }],
            created_at: "2026-12-01T10:00:00Z".into(),
            updated_at: "2026-12-07T18:20:00Z".into(),
        };
        let kb2 = KbSummary {
            id: kb2_id.clone(),
            host_id: remote_hid.clone(),
            name: "运维手册 · NAS".into(),
            root_path: Some("/srv/kb/ops-handbook".into()),
            description: "远程生产主机部署、监控告警与值班 SOP".into(),
            global_enabled: false,
            default_agent_policy: KbAgentPolicy::ReadOnly,
            trash_retention_days: 14,
            has_meta_layer: false,
            note_count: 3,
            mounted_projects: Vec::new(),
            created_at: "2026-12-03T10:00:00Z".into(),
            updated_at: "2026-12-07T17:00:00Z".into(),
        };

        self.kb.kbs = vec![kb1.clone(), kb2];
        self.kb.active_kb_id = Some(kb1_id.clone());
        self.kb.active_host_id = Some(local_hid.clone());
        self.kb_load_settings_draft(&kb1);

        let md_note1 = r#"---
id: nt_01ARCH000000000000000001
type: adr
status: accepted
owner: 核心架构组
tags:
  - 架构/知识库
  - 渲染引擎
---
Pigcode 知识库以本地可读 Markdown 目录为唯一事实源，采用 **Rust + Rune GPU** 原生行内 Live Preview 渲染引擎。正文远离多余的工具栏噪音，文件名即是唯一的文档标题，支持 *斜体*、==关键高亮==、行内代码 `El::conceal` 以及无闪烁双链跳转。

## 核心架构原则

日常写作遵循「空白纸面优先」原则：普通笔记不展示任何属性栏 chrome，需要结构化元数据时再按需添加。参考 [[guides/并发与同步指南|并发与同步指南]] 与 [[inbox/临时收件箱草稿|临时收件箱草稿]]，以及尚未创建的 [[roadmap/关系图谱规划|关系图谱规划]]。

- [x] 文件名即唯一标题，支持页首行内编辑并自动重构全部双链
- [x] 500ms 防抖自动保存，遇到乐观并发冲突时严禁静默覆盖
- [ ] 在下一阶段接入交互式全局关系图谱与三态数据视图

> [!note]+ 零侵入懒注入保障
> 挂载已有普通 Markdown 目录时，绝不改写旧文件或生成 .pigcode-kb/ 元层目录，仅在首次主动编辑结构化属性或元层配置时惰性落盘。

## 性能与质量基线

| 维度 | 桌面端指标 | 状态 |
| --- | --- | --- |
| 首帧渲染 | < 50 ms | 已达标 |
| 键入延迟 p99 | < 2.5 ms | 已达标 |
| 冲突防护 | 严禁静默覆盖 | 已启用 |
"#;

        let md_note2 = r#"---
id: nt_01ARCH000000000000000002
type: guide
status: accepted
tags:
  - 架构/同步
---

所有笔记均以纯本地 Markdown 落盘，元层 `.pigcode-kb/` 与索引 `index.sqlite` 严格隔离。

## 乐观并发与自动重构

由 [[adr/ADR-0001 知识库架构总览|ADR-0001 知识库架构总览]] 引用；重命名笔记时，主机事务先打批组快照再重写全部引用路径，支持一键整组回滚。
"#;

        let md_plain = "这是一篇不带任何 YAML Frontmatter 的普通笔记，页面顶部直接从标题与正文开始，属性栏完全隐形。\n\n关联参考：[[adr/ADR-0001 知识库架构总览]]。\n";

        let mut props1 = BTreeMap::new();
        props1.insert("status".into(), Value::String("accepted".into()));
        props1.insert("owner".into(), Value::String("核心架构组".into()));
        props1.insert(
            "tags".into(),
            Value::Array(vec![
                Value::String("架构/知识库".into()),
                Value::String("渲染引擎".into()),
            ]),
        );

        let detail1 = KbNoteDetail {
            summary: KbNoteSummary {
                note_key: "nt_01ARCH000000000000000001".into(),
                note_id: Some("nt_01ARCH000000000000000001".into()),
                rel_path: "adr/ADR-0001 知识库架构总览.md".into(),
                folder: "adr".into(),
                title: "ADR-0001 知识库架构总览".into(),
                note_type: Some("adr".into()),
                aliases: vec!["知识库总览".into()],
                tags: vec!["架构/知识库".into(), "渲染引擎".into()],
                revision: 4,
                byte_size: md_note1.len() as u64,
                word_count: 268,
                backlink_count: 2,
                outlink_count: 3,
                has_frontmatter: true,
                created_at: "2026-12-05T09:00:00Z".into(),
                updated_at: "2026-12-07T18:15:00Z".into(),
            },
            raw_content: md_note1.into(),
            body: pigcode_kb::extract_frontmatter(md_note1)
                .map_or(md_note1, |ef| &md_note1[ef.body_start..])
                .to_owned(),
            content_sha256: "sha256_demo_1".into(),
            properties: props1,
            source: None,
            diagnostics: Vec::new(),
            anchors: vec![
                KbAnchor {
                    kind: KbAnchorKind::Heading,
                    anchor_id: "core-principles".into(),
                    label: "核心架构原则".into(),
                    level: Some(2),
                    line_no: 3,
                },
                KbAnchor {
                    kind: KbAnchorKind::Heading,
                    anchor_id: "perf-baseline".into(),
                    label: "性能与质量基线".into(),
                    level: Some(2),
                    line_no: 15,
                },
            ],
        };

        let mut props2 = BTreeMap::new();
        props2.insert("status".into(), Value::String("accepted".into()));

        let detail2 = KbNoteDetail {
            summary: KbNoteSummary {
                note_key: "nt_01ARCH000000000000000002".into(),
                note_id: Some("nt_01ARCH000000000000000002".into()),
                rel_path: "guides/并发与同步指南.md".into(),
                folder: "guides".into(),
                title: "并发与同步指南".into(),
                note_type: Some("guide".into()),
                aliases: Vec::new(),
                tags: vec!["架构/同步".into()],
                revision: 2,
                byte_size: md_note2.len() as u64,
                word_count: 118,
                backlink_count: 1,
                outlink_count: 1,
                has_frontmatter: true,
                created_at: "2026-12-06T09:00:00Z".into(),
                updated_at: "2026-12-07T17:40:00Z".into(),
            },
            raw_content: md_note2.into(),
            body: pigcode_kb::extract_frontmatter(md_note2)
                .map_or(md_note2, |ef| &md_note2[ef.body_start..])
                .to_owned(),
            content_sha256: "sha256_demo_2".into(),
            properties: props2,
            source: None,
            diagnostics: Vec::new(),
            anchors: Vec::new(),
        };

        let detail_plain = KbNoteDetail {
            summary: KbNoteSummary {
                note_key: "nt_01ARCH000000000000000003".into(),
                note_id: None,
                rel_path: "inbox/临时收件箱草稿.md".into(),
                folder: "inbox".into(),
                title: "临时收件箱草稿".into(),
                note_type: None,
                aliases: Vec::new(),
                tags: Vec::new(),
                revision: 1,
                byte_size: md_plain.len() as u64,
                word_count: 42,
                backlink_count: 1,
                outlink_count: 1,
                has_frontmatter: false,
                created_at: "2026-12-07T16:10:00Z".into(),
                updated_at: "2026-12-07T16:10:00Z".into(),
            },
            raw_content: md_plain.into(),
            body: md_plain.into(),
            content_sha256: "sha256_demo_3".into(),
            properties: BTreeMap::new(),
            source: None,
            diagnostics: Vec::new(),
            anchors: Vec::new(),
        };

        let cache = self.kb.caches.entry(kb1_id.clone()).or_default();
        cache.total_notes = 4;
        cache.expanded_folders.insert("adr".into());
        cache.expanded_folders.insert("guides".into());
        cache.expanded_folders.insert("inbox".into());
        cache.tree = vec![
            KbTreeNode {
                kind: KbTreeNodeKind::Folder,
                name: "adr".into(),
                rel_path: "adr".into(),
                note_key: None,
                note_id: None,
                title: None,
                note_type: None,
                mime_type: None,
                byte_size: None,
                updated_at: None,
                children: vec![KbTreeNode {
                    kind: KbTreeNodeKind::Note,
                    name: "ADR-0001 知识库架构总览.md".into(),
                    rel_path: "adr/ADR-0001 知识库架构总览.md".into(),
                    note_key: Some(detail1.summary.note_key.clone()),
                    note_id: detail1.summary.note_id.clone(),
                    title: Some(detail1.summary.title.clone()),
                    note_type: Some("adr".into()),
                    mime_type: None,
                    byte_size: Some(detail1.summary.byte_size),
                    updated_at: Some(detail1.summary.updated_at.clone()),
                    children: Vec::new(),
                }],
            },
            KbTreeNode {
                kind: KbTreeNodeKind::Folder,
                name: "guides".into(),
                rel_path: "guides".into(),
                note_key: None,
                note_id: None,
                title: None,
                note_type: None,
                mime_type: None,
                byte_size: None,
                updated_at: None,
                children: vec![KbTreeNode {
                    kind: KbTreeNodeKind::Note,
                    name: "并发与同步指南.md".into(),
                    rel_path: "guides/并发与同步指南.md".into(),
                    note_key: Some(detail2.summary.note_key.clone()),
                    note_id: detail2.summary.note_id.clone(),
                    title: Some(detail2.summary.title.clone()),
                    note_type: Some("guide".into()),
                    mime_type: None,
                    byte_size: Some(detail2.summary.byte_size),
                    updated_at: Some(detail2.summary.updated_at.clone()),
                    children: Vec::new(),
                }],
            },
            KbTreeNode {
                kind: KbTreeNodeKind::Folder,
                name: "inbox".into(),
                rel_path: "inbox".into(),
                note_key: None,
                note_id: None,
                title: None,
                note_type: None,
                mime_type: None,
                byte_size: None,
                updated_at: None,
                children: vec![KbTreeNode {
                    kind: KbTreeNodeKind::Note,
                    name: "临时收件箱草稿.md".into(),
                    rel_path: "inbox/临时收件箱草稿.md".into(),
                    note_key: Some(detail_plain.summary.note_key.clone()),
                    note_id: None,
                    title: Some(detail_plain.summary.title.clone()),
                    note_type: None,
                    mime_type: None,
                    byte_size: Some(detail_plain.summary.byte_size),
                    updated_at: Some(detail_plain.summary.updated_at.clone()),
                    children: Vec::new(),
                }],
            },
            KbTreeNode {
                kind: KbTreeNodeKind::Note,
                name: "2026-12-07.md".into(),
                rel_path: "daily/2026-12-07.md".into(),
                note_key: Some("nt_01ARCH000000000000000004".into()),
                note_id: Some("nt_01ARCH000000000000000004".into()),
                title: Some("2026-12-07".into()),
                note_type: None,
                mime_type: None,
                byte_size: Some(460),
                updated_at: Some("2026-12-07T18:00:00Z".into()),
                children: Vec::new(),
            },
        ];
        cache.note_summaries = vec![
            detail1.summary.clone(),
            detail2.summary.clone(),
            detail_plain.summary.clone(),
        ];
        cache.bookmarks = vec![KbBookmarkItem {
            target: "adr/ADR-0001 知识库架构总览.md".into(),
            kind: "note".into(),
            title: Some("ADR-0001 知识库架构总览".into()),
            group: None,
        }];
        cache.note_types = vec![KbNoteType {
            schema_version: 1,
            slug: "adr".into(),
            name: "架构决策 (ADR)".into(),
            icon: None,
            color: None,
            default_folder: Some("adr".into()),
            default_template: None,
            fields: vec![
                KbFieldDef {
                    key: "status".into(),
                    label: "状态".into(),
                    kind: KbFieldKind::Select,
                    required: true,
                    multiple: false,
                    default_value: Some(Value::String("proposed".into())),
                    options: vec![
                        KbSelectOption {
                            value: "proposed".into(),
                            label: "提议中".into(),
                            color: None,
                        },
                        KbSelectOption {
                            value: "accepted".into(),
                            label: "已采纳".into(),
                            color: None,
                        },
                        KbSelectOption {
                            value: "deprecated".into(),
                            label: "已废弃".into(),
                            color: None,
                        },
                    ],
                    target_types: Vec::new(),
                    description: None,
                },
                KbFieldDef {
                    key: "owner".into(),
                    label: "负责人".into(),
                    kind: KbFieldKind::Text,
                    required: true,
                    multiple: false,
                    default_value: Some(Value::String("核心架构组".into())),
                    options: Vec::new(),
                    target_types: Vec::new(),
                    description: None,
                },
            ],
        }];
        cache.trash = vec![KbTrashItem {
            id: KbTrashId("tr_01DEMO000000000000000001".into()),
            item_kind: KbTrashItemKind::Note,
            original_path: "drafts/旧版草稿备忘.md".into(),
            note_id: None,
            title: "旧版草稿备忘".into(),
            byte_size: 320,
            deleted_by: "user_desktop".into(),
            deleted_at: "2026-12-07T12:00:00Z".into(),
            expires_at: "2027-01-06T12:00:00Z".into(),
        }];

        let mut tab1 = KbTabState::from_detail(
            "kbtab-1".into(),
            local_hid,
            kb1_id,
            detail1,
        );
        tab1.editor.view_mode = ViewMode::LivePreview;
        self.kb.tabs = vec![tab1];
        self.kb.panes[0].tab_ids = vec!["kbtab-1".into()];
        self.kb.panes[0].active_tab_id = Some("kbtab-1".into());
        self.kb.next_tab_seq = 2;

        self.kb.inspector.open = false;
        self.kb.inspector.tab = KbInspectorTab::Backlinks;
        self.kb.inspector.backlinks = vec![
            KbBacklinkItem {
                source_note_key: "nt_01ARCH000000000000000002".into(),
                source_rel_path: "guides/并发与同步指南.md".into(),
                source_title: "并发与同步指南".into(),
                raw_target: "adr/ADR-0001 知识库架构总览".into(),
                subpath: None,
                alias: None,
                kind: KbLinkKind::Wikilink,
                context_snippet: Some("由 [[adr/ADR-0001 知识库架构总览]] 引用；重命名笔记时自动重构全部引用路径。".into()),
                line_no: Some(5),
            },
            KbBacklinkItem {
                source_note_key: "nt_01ARCH000000000000000003".into(),
                source_rel_path: "inbox/临时收件箱草稿.md".into(),
                source_title: "临时收件箱草稿".into(),
                raw_target: "adr/ADR-0001 知识库架构总览".into(),
                subpath: None,
                alias: None,
                kind: KbLinkKind::Wikilink,
                context_snippet: Some("关联参考：[[adr/ADR-0001 知识库架构总览]]。".into()),
                line_no: Some(3),
            },
        ];
        self.kb.inspector.outlinks = vec![
            KbOutlinkItem {
                raw_target: "guides/并发与同步指南".into(),
                normalized_key: "guides/并发与同步指南".into(),
                target_note_key: Some("nt_01ARCH000000000000000002".into()),
                target_rel_path: Some("guides/并发与同步指南.md".into()),
                target_title: Some("并发与同步指南".into()),
                subpath: None,
                alias: None,
                kind: KbLinkKind::Wikilink,
                is_ghost: false,
                byte_start: None,
                byte_end: None,
            },
            KbOutlinkItem {
                raw_target: "roadmap/关系图谱规划".into(),
                normalized_key: "roadmap/关系图谱规划".into(),
                target_note_key: None,
                target_rel_path: None,
                target_title: None,
                subpath: None,
                alias: Some("关系图谱规划".into()),
                kind: KbLinkKind::Wikilink,
                is_ghost: true,
                byte_start: None,
                byte_end: None,
            },
        ];
        self.kb.inspector.history = vec![
            KbSnapshotSummary {
                id: KbSnapshotId("snap_01DEMO000000000000000002".into()),
                batch_group_id: Some("bg_01RENAME001".into()),
                note_key: "nt_01ARCH000000000000000001".into(),
                rel_path: "adr/ADR-0001 知识库架构总览.md".into(),
                revision: 3,
                reason: KbSnapshotReason::RenameRefactor,
                actor: "user_desktop".into(),
                byte_size: 810,
                created_at: "2026-12-07T17:50:00Z".into(),
            },
            KbSnapshotSummary {
                id: KbSnapshotId("snap_01DEMO000000000000000001".into()),
                batch_group_id: None,
                note_key: "nt_01ARCH000000000000000001".into(),
                rel_path: "adr/ADR-0001 知识库架构总览.md".into(),
                revision: 2,
                reason: KbSnapshotReason::Periodic,
                actor: "user_desktop".into(),
                byte_size: 740,
                created_at: "2026-12-07T16:30:00Z".into(),
            },
        ];
        self.kb.settings_open = open_settings;
        self.kb.settings_tab = match std::env::var("PIGCODE_KB_SETTINGS_TAB").as_deref() {
            Ok("agent") => KbSettingsTab::Agent,
            Ok("writing") => KbSettingsTab::Writing,
            _ => KbSettingsTab::General,
        };
    }
}
