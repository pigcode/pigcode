//! Host RPC synchronization, 500ms debounced autosave, optimistic concurrency conflict
//! resolution, real-time `HostEvent::Kb*` hot-reload, heading section reorder, asset chunk
//! caching, and `⌘O` Quick Switcher orchestration for the Desktop Knowledge Base workspace.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use pigcode_kb::{BlockKind, EmbedKind, ViewMode};
use pigcode_protocol::kb::{
    KB_DEFAULT_TRASH_RETENTION_DAYS, KB_SCHEMA_VERSION, KbAgentPolicy, KbAssetConfig,
    KbAssetStrategy, KbBookmarkItem, KbBookmarksSetParams, KbChangeKind, KbConfigureParams,
    KbCreateParams, KbDailyNotesConfig, KbDailyOpenParams, KbDataView, KbDiagnosticKind,
    KbDistillCommitParams, KbDistillPreviewParams, KbFieldDef, KbFieldKind, KbGraphCluster,
    KbGraphEdge, KbGraphGlobalParams, KbGraphLocalParams, KbGraphNode, KbGraphResult,
    KbHistoryRestoreParams, KbId, KbImportExternalParams, KbImportReport, KbImportSourceKind,
    KbInboxConfig, KbLinkKind, KbLinksConfig, KbManifest, KbMountProjectParams, KbNoteChangeKind,
    KbNoteCreateParams, KbNoteDeleteParams, KbNoteDetail, KbNoteRestoreParams, KbNoteSummary,
    KbNoteType, KbNoteUpdateParams, KbPropertyDiagnostic, KbRegisterParams, KbReindexParams,
    KbSearchParams, KbSearchQuery, KbSelectOption, KbSnapshotId, KbSnapshotReason, KbSortDirection,
    KbSortRule, KbSummary, KbTemplateApplyParams, KbTrashPurgeParams, KbTreeNode, KbTreeNodeKind,
    KbTreeParams, KbTypeDeleteParams, KbTypeUpsertParams, KbUnmountProjectParams,
    KbUnregisterParams, KbViewDeleteParams, KbViewGroup, KbViewLayout, KbViewQueryResult,
    KbViewRow, KbViewSource, KbViewUpsertParams,
};
use pigcode_protocol::{
    ApprovalDecision as ProtoApprovalDecision, HostEvent, HostId, ProjectId, RunId, ThreadId,
};
use rune::Tx;
use serde_json::Value;

use crate::composer::{KbMentionKind, KbMentionRef};
use crate::host_bridge::{
    BridgeCommand, BridgeEvent, KbFolderPickPurpose, KbReveal, KbSearchPurpose,
    open_external_https_url,
};
use crate::state::{DesktopState, PrimaryNav};
use crate::ui::kb::approval_card::encode_kb_batch_approval_reason;
use crate::ui::kb::editor::{block_row_key, strip_md_ext};
use crate::ui::kb::graph_view::{compute_force_directed_layout, fit_graph_camera};
use crate::ui::kb::state::{
    KbCachedAsset, KbDataViewTabState, KbDistillInputs, KbDistillModalState, KbEmbedPreview,
    KbGraphCanvasState, KbImportModalState, KbInlineRename, KbInspectorTab, KbManageModal,
    KbSettingsTab, KbSplitMode, KbTabKind, KbTabState, KbTemplateApplyDraft, KbTypeEditorDraft,
    KbViewCreateDraft, filename_stem_from_rel_path,
};

impl DesktopState {
    /// Returns `true` when the Knowledge Base workspace entry is visible in the primary rail
    /// (enabled by default as of Slice 7; persisted in Settings -> 通用, optionally overridden by
    /// `PIGCODE_ENABLE_KB`).
    #[must_use]
    pub fn kb_feature_enabled(&self) -> bool {
        self.kb_env_override.unwrap_or(self.settings.kb_enabled)
    }

    /// Toggles the persisted Knowledge Base sidebar visibility switch from Settings -> 通用.
    pub fn set_kb_feature_enabled(&mut self, enabled: bool) {
        self.settings.kb_enabled = enabled;
        self.persist_ui_prefs();
        if enabled {
            self.kb_refresh_all_hosts();
            self.kb_rebuild_composer_kb_mentions();
        } else {
            self.composer.available_kb_mentions.clear();
            self.kb_invalidate_mentions();
            // Staged chips remain removable. Do not silently change a draft.
            if self.nav == PrimaryNav::KnowledgeBase {
                self.nav = PrimaryNav::Home;
            }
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
        self.kb.registry_error = None;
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
        self.kb.tag_query = Default::default();
        self.kb.tag_nav = Default::default();
        self.kb_load_settings_draft(&summary);
        self.kb_refresh_kb_contents(&kb_id);
    }

    /// An explicit library switch should never leave an editor from the
    /// previous library as the typing target. Retain every tab and draft.
    pub(super) fn kb_switch_library(&mut self, id: KbId) {
        self.kb.session.cancel_restore();
        if self.kb.kb_by_id(&id).is_none() {
            return;
        }
        if let Some(tab) = self.kb.focused_tab() {
            self.kb
                .last_tab_by_library
                .insert(tab.kb_id.clone(), tab.id.clone());
        }
        let pane = self.kb.active_pane;
        let matches = |key: &str| self.kb.tab_by_id(key).is_some_and(|t| t.kb_id == id);
        let previous = self
            .kb
            .last_tab_by_library
            .get(&id)
            .filter(|key| matches(key))
            .cloned();
        let target = [pane, 1 - pane].into_iter().find_map(|i| {
            let group = &self.kb.panes[i];
            group
                .active_tab_id
                .as_ref()
                .filter(|key| matches(key))
                .or_else(|| previous.as_ref().filter(|key| group.tab_ids.contains(key)))
                .or_else(|| group.tab_ids.iter().rev().find(|key| matches(key)))
                .map(|key| (i, key.clone()))
        });
        self.kb.tab_picker = None;
        self.kb.pane_more_menu_open = None;
        self.kb.type_menu_for = None;
        self.kb.inline_rename = None;
        self.kb_select_active(id);
        if let Some((index, key)) = target {
            let settings = self.kb.settings_open;
            self.kb_select_tab(index, &key);
            self.kb.settings_open = settings;
        } else {
            self.kb.panes[pane].active_tab_id = None;
        }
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
        entry.resubscribe = false;
        entry.tree_error = None;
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
        self.kb_refresh_index(host_id.clone(), kb_id.clone());
        self.kb_load_task_overview(kb_id);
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
        self.send_bridge(BridgeCommand::KbViewList {
            host_id: host_id.clone(),
            kb_id: kb_id.clone(),
        });
        self.send_bridge(BridgeCommand::KbTrashList {
            host_id,
            kb_id: kb_id.clone(),
        });
    }

    /// A response may arrive while another field is being edited. Merge
    /// clean fields only, and never transfer a draft across libraries.
    pub fn kb_load_settings_draft(&mut self, summary: &KbSummary) {
        let d = &mut self.kb.draft;
        let same = d.loaded_kb_id.as_ref() == Some(&summary.id);
        if same
            && self
                .kb
                .caches
                .get(&summary.id)
                .is_some_and(|c| c.settings_pending != 0)
        {
            return;
        }
        let merge = |edit: &mut rune::TextEdit, base: &mut String, next: &str| {
            if edit.text != next
                && (!same
                    || (!edit.focused
                        && edit.preedit().is_none()
                        && edit.text.trim() == base.as_str()))
            {
                edit.replace_text(next.to_owned());
            }
            next.clone_into(base);
        };
        d.loaded_kb_id = Some(summary.id.clone());
        merge(&mut d.settings_name, &mut d.committed_name, &summary.name);
        merge(
            &mut d.settings_desc,
            &mut d.committed_desc,
            &summary.description,
        );
        d.settings_global_enabled = summary.global_enabled;
        d.settings_policy = summary.default_agent_policy;
        d.settings_trash_days = summary.trash_retention_days;
        let m = summary.manifest.as_deref();
        d.manifest_daily_enabled = m.is_none_or(|m| m.daily_notes.enabled);
        merge(
            &mut d.manifest_daily_dir,
            &mut d.committed_daily_dir,
            m.map_or("daily", |m| &m.daily_notes.dir),
        );
        merge(
            &mut d.manifest_daily_pattern,
            &mut d.committed_daily_pattern,
            m.map_or("{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md", |m| {
                &m.daily_notes.filename_pattern
            }),
        );
        merge(
            &mut d.manifest_daily_template,
            &mut d.committed_daily_template,
            m.and_then(|m| m.daily_notes.template.as_deref())
                .unwrap_or_default(),
        );
        d.manifest_inbox_enabled = m.is_none_or(|m| m.inbox.enabled);
        merge(
            &mut d.manifest_inbox_dir,
            &mut d.committed_inbox_dir,
            m.map_or("inbox", |m| &m.inbox.dir),
        );
        d.manifest_asset_strategy = m.map_or(KbAssetStrategy::CentralFolder, |m| m.assets.strategy);
        merge(
            &mut d.manifest_asset_dir,
            &mut d.committed_asset_dir,
            m.map_or("assets", |m| &m.assets.dir),
        );
        d.manifest_asset_dedup = m.is_some_and(|m| m.assets.dedup_by_hash);
        d.manifest_auto_update_links = m.is_none_or(|m| m.links.auto_update_on_rename);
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

    pub fn kb_open_import_modal(&mut self) {
        let host_id = self
            .kb
            .active_host_id
            .clone()
            .or_else(|| self.local_host_id.clone());
        self.kb.import_modal = KbImportModalState {
            target_host_id: host_id,
            ..KbImportModalState::default()
        };
        self.kb.kb_switcher_open = false;
        self.kb.left_more_menu_open = false;
        self.kb.manage_modal = Some(KbManageModal::ImportExternal);
    }

    pub fn kb_close_import_modal(&mut self) {
        if matches!(self.kb.manage_modal, Some(KbManageModal::ImportExternal)) {
            self.kb.manage_modal = None;
        }
        self.kb.import_modal.importing = false;
    }

    pub fn kb_import_on_source_path_changed(&mut self) {
        self.kb.import_modal.error = None;
        if self.kb.import_modal.target_name_dirty {
            return;
        }
        let raw = self
            .kb
            .import_modal
            .source_path
            .text
            .trim()
            .trim_end_matches(['/', '\\']);
        if let Some(leaf) = Path::new(raw).file_name().and_then(|s| s.to_str())
            && !leaf.trim().is_empty()
        {
            self.kb
                .import_modal
                .target_name
                .replace_text(leaf.to_owned());
        }
    }

    pub fn kb_submit_import_external(&mut self) {
        if self.kb.import_modal.importing {
            return;
        }
        let source_path = self.kb.import_modal.source_path.text.trim().to_owned();
        if source_path.is_empty() {
            self.kb.import_modal.error = Some("请选择或输入要导入的源目录路径".into());
            return;
        }
        let mut target_name = self.kb.import_modal.target_name.text.trim().to_owned();
        if target_name.is_empty() {
            let trimmed = source_path.trim_end_matches(['/', '\\']);
            if let Some(leaf) = Path::new(trimmed).file_name().and_then(|s| s.to_str()) {
                target_name = leaf.trim().to_owned();
                if !target_name.is_empty() {
                    self.kb
                        .import_modal
                        .target_name
                        .replace_text(target_name.clone());
                }
            }
        }
        if target_name.is_empty() {
            self.kb.import_modal.error = Some("请输入导入后的知识库名称".into());
            return;
        }
        let target_root_path = {
            let p = self.kb.import_modal.target_root_path.text.trim().to_owned();
            (!p.is_empty()).then_some(p)
        };
        let host_id = self
            .kb
            .import_modal
            .target_host_id
            .clone()
            .or_else(|| self.kb.active_host_id.clone())
            .or_else(|| self.local_host_id.clone())
            .unwrap_or_else(|| HostId("host_local".into()));

        let params = KbImportExternalParams {
            source_path,
            source_kind: self.kb.import_modal.source_kind,
            target_name,
            target_root_path,
            global_enabled: Some(false),
            default_agent_policy: Some(self.kb.import_modal.default_agent_policy),
        };
        self.kb.import_modal.importing = true;
        self.kb.import_modal.error = None;
        self.kb.import_modal.report = None;
        self.send_bridge(BridgeCommand::KbImportExternal { host_id, params });
    }

    pub fn kb_open_imported_kb(&mut self) {
        let kb_id = self
            .kb
            .import_modal
            .report
            .as_ref()
            .map(|r| r.kb.id.clone());
        self.kb.manage_modal = None;
        self.kb.settings_open = false;
        self.kb.import_modal.importing = false;
        if self.kb_feature_enabled() {
            self.nav = PrimaryNav::KnowledgeBase;
        }
        if let Some(id) = kb_id {
            self.kb_switch_library(id);
        }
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
        if self
            .kb
            .tabs
            .iter()
            .any(|tab| tab.kb_id == kb_id && tab.has_pending_changes())
        {
            self.kb.manage_modal = None;
            self.show_toast("此知识库还有未保存的笔记，请处理后再移除");
            return;
        }
        let delete_files = self.kb.draft.unregister_delete_files;
        let confirm_name = if delete_files {
            let typed = self.kb.draft.unregister_confirm_name.text.trim().to_owned();
            if typed != kb_name {
                self.show_toast(format!(
                    "请输入完整知识库名称「{kb_name}」以确认删除磁盘文件"
                ));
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
    fn kb_submit_configuration(&mut self, host_id: HostId, params: KbConfigureParams) {
        let cache = self.kb.caches.entry(params.kb_id.clone()).or_default();
        cache.settings_pending += 1;
        cache.settings_error = None;
        self.send_bridge(BridgeCommand::KbConfigure { host_id, params });
    }

    pub fn kb_save_registry_settings(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        let name = self.kb.draft.settings_name.text.trim().to_owned();
        let desc = self.kb.draft.settings_desc.text.trim().to_owned();
        let retention = self.kb.draft.settings_trash_days.clamp(1, 3650);
        if self.kb.draft.loaded_kb_id.as_ref() != Some(&kb.id) {
            return;
        }
        self.kb.draft.committed_name = if name.is_empty() {
            kb.name.clone()
        } else {
            name.clone()
        };
        self.kb.draft.committed_desc = desc.clone();
        if self.live_mode {
            let pending = self
                .kb
                .caches
                .get(&kb.id)
                .is_some_and(|c| c.settings_pending > 0);
            self.kb_submit_configuration(
                kb.host_id,
                KbConfigureParams {
                    kb_id: kb.id,
                    name: (!name.is_empty() && (pending || name != kb.name)).then_some(name),
                    description: (pending || desc != kb.description).then_some(desc),
                    global_enabled: (pending
                        || self.kb.draft.settings_global_enabled != kb.global_enabled)
                        .then_some(self.kb.draft.settings_global_enabled),
                    default_agent_policy: (pending
                        || self.kb.draft.settings_policy != kb.default_agent_policy)
                        .then_some(self.kb.draft.settings_policy),
                    trash_retention_days: (pending || retention != kb.trash_retention_days)
                        .then_some(retention),
                    manifest: None,
                },
            );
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
        let d = &mut self.kb.draft;
        if d.loaded_kb_id.as_ref() != Some(&kb.id)
            || d.settings_name.preedit().is_some()
            || d.settings_desc.preedit().is_some()
        {
            return;
        }
        if trimmed_name.is_empty() {
            d.settings_name.replace_text(d.committed_name.clone());
            if trimmed_desc == d.committed_desc {
                return;
            }
        } else if trimmed_name == d.committed_name && trimmed_desc == d.committed_desc {
            return;
        }
        self.kb_save_registry_settings();
    }

    /// Persists `.pigcode-kb/manifest.json` (daily notes, inbox, assets, rename auto-links).
    pub fn kb_save_manifest_settings(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        if self.live_mode && kb.manifest.is_none() {
            self.show_toast("未能读取主机上的写作设置，已保留原配置。请刷新知识库或更新主机。");
            return;
        }
        let d = &mut self.kb.draft;
        if d.loaded_kb_id.as_ref() != Some(&kb.id) {
            return;
        }
        let daily_dir = {
            let s = d.manifest_daily_dir.text.trim();
            if s.is_empty() {
                "daily".to_owned()
            } else {
                s.to_owned()
            }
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
            if s.is_empty() {
                "inbox".to_owned()
            } else {
                s.to_owned()
            }
        };
        let asset_dir = {
            let s = d.manifest_asset_dir.text.trim();
            if s.is_empty() {
                "assets".to_owned()
            } else {
                s.to_owned()
            }
        };

        d.committed_daily_dir = daily_dir.clone();
        d.committed_daily_pattern = daily_pat.clone();
        d.committed_daily_template = daily_tpl.clone();
        d.committed_inbox_dir = inbox_dir.clone();
        d.committed_asset_dir = asset_dir.clone();
        d.manifest_daily_dir.replace_text(daily_dir.clone());
        d.manifest_daily_pattern.replace_text(daily_pat.clone());
        d.manifest_inbox_dir.replace_text(inbox_dir.clone());
        d.manifest_asset_dir.replace_text(asset_dir.clone());

        let manifest = KbManifest {
            schema_version: kb
                .manifest
                .as_ref()
                .map_or(KB_SCHEMA_VERSION, |m| m.schema_version),
            format: kb
                .manifest
                .as_ref()
                .map_or_else(|| "pigcode-kb/v1".into(), |m| m.format.clone()),
            name: kb
                .manifest
                .as_ref()
                .map_or_else(|| kb.name.clone(), |m| m.name.clone()),
            description: kb
                .manifest
                .as_ref()
                .map_or_else(|| kb.description.clone(), |m| m.description.clone()),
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
            ignore_globs: kb
                .manifest
                .as_ref()
                .map_or_else(pigcode_kb::default_ignore_globs, |m| m.ignore_globs.clone()),
        };
        if self.live_mode {
            self.kb_submit_configuration(
                kb.host_id,
                KbConfigureParams {
                    kb_id: kb.id,
                    name: None,
                    description: None,
                    global_enabled: None,
                    default_agent_policy: None,
                    trash_retention_days: None,
                    manifest: Some(manifest),
                },
            );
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
            && d.manifest_daily_template.text.trim() == d.committed_daily_template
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
        let cache = self.kb.caches.entry(kb.id.clone()).or_default();
        if self.live_mode && std::mem::replace(&mut cache.reindexing, true) {
            self.show_toast("正在核对知识库文件，请稍候");
            return;
        }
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

    // Reveal a note only when the user navigates, never during routine index refreshes.
    fn kb_reveal_note_in_tree(&mut self, kb_id: &KbId, path: &str) {
        let cache = self.kb.caches.entry(kb_id.clone()).or_default();
        let before = cache.expanded_folders.len();
        cache
            .expanded_folders
            .extend(path.match_indices('/').map(|(i, _)| path[..i].to_owned()));
        if cache.expanded_folders.len() != before {
            cache.expansion_changed();
        }
    }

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
        self.kb_open_at(
            host_id,
            kb_id,
            rel_path,
            target_pane,
            open_in_new_tab,
            focus_anchor.map(KbReveal::Anchor),
        );
    }

    pub(super) fn kb_open_at(
        &mut self,
        host_id: HostId,
        kb_id: KbId,
        rel_path: String,
        target_pane: usize,
        open_in_new_tab: bool,
        reveal: Option<KbReveal>,
    ) {
        self.kb.session.cancel_restore();
        self.kb.settings_open = false;
        if self.kb.active_kb_id.as_ref() != Some(&kb_id) {
            self.kb_switch_library(kb_id.clone());
        }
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
            let same = self.kb.panes[pane_idx].active_tab_id.as_ref() == Some(&existing_tid);
            self.kb.activate(pane_idx, &existing_tid);
            self.kb_reveal_note_in_tree(&kb_id, &rel_path);
            if let Some(target) = reveal {
                self.kb_reveal(pane_idx, target, same);
            }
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
                reveal,
                is_hot_reload: false,
                is_embed_preview: false,
            });
        }
    }

    pub(super) fn kb_next_note_path(&self, kb_id: &KbId, folder: &str, stem: &str) -> String {
        let prefix = folder.trim().trim_matches('/');
        let mut existing: HashSet<String> = HashSet::new();
        if let Some(cache) = self.kb.caches.get(kb_id) {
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
            if &tb.kb_id == kb_id {
                existing.insert(tb.rel_path.to_lowercase());
            }
        }

        if let Some((kb, path)) = &self.kb.pending_new_blank_note_rel
            && kb == kb_id
        {
            existing.insert(path.to_lowercase());
        }
        let mut suffix_idx = 1usize;
        loop {
            let file_part = if suffix_idx == 1 {
                format!("{stem}.md")
            } else {
                format!("{stem} {suffix_idx}.md")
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

        let rel_path = self.kb_next_note_path(&kb.id, prefix, "未命名");

        if !prefix.is_empty() {
            let cache = self.kb.caches.entry(kb.id.clone()).or_default();
            if cache.expanded_folders.insert(prefix.to_owned()) {
                cache.expansion_changed();
            }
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
                    receipt_id: None,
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
                    content_sha256: None,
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
        if !self.kb_submit_inline_title(tab_id) {
            return;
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

    fn kb_submit_inline_title(&mut self, tab_id: &str) -> bool {
        let rename_dispatch = {
            let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
                return false;
            };
            if tb.inline_title_edit.preedit().is_some() {
                return false;
            }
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
                || tb
                    .pending_rename
                    .as_ref()
                    .is_some_and(|r| filename_stem_from_rel_path(&r.to) == cleaned)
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
                tb.inline_title_edit.replace_text(new_stem);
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
                    self.kb_request_rename(host_id, kb_id, from_rel_path, to_rel_path, Some(rev));
                }
                Err(msg) => {
                    self.show_toast(msg);
                    return false;
                }
            }
        }

        true
    }

    /// Reveals the YAML property editor below the Inline Title and opens the inline "+ 属性"
    /// input row (used from `⋯` -> `添加属性` so plain notes stay 0px clean until needed).
    pub fn kb_start_add_property(&mut self, pane_idx: usize) {
        self.kb.active_pane = pane_idx.min(1);
        if let Some(id) = self.kb.pane_active_tab(pane_idx).map(|t| t.id.clone())
            && !self.kb_finish_property_inputs(&id)
        {
            return;
        }
        self.kb.pane_more_menu_open = None;
        if let Some(tb) = self.kb.pane_active_tab_mut(pane_idx.min(1)) {
            if tb.editor.view_mode == ViewMode::Reading {
                tb.editor.view_mode = ViewMode::LivePreview;
            }
            tb.prop_draft.adding_open = true;
            tb.prop_draft.adding_key.replace_text(String::new());
            tb.prop_draft.adding_val.replace_text(String::new());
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
        if kb.manifest.as_ref().is_some_and(|m| !m.daily_notes.enabled) {
            self.show_toast("每日日记已关闭，可在知识库设置的「写作」页开启");
            return;
        }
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

    fn kb_template_destination(&self, kb_id: &KbId, slug: &str, title: &str) -> String {
        let folder = self
            .kb
            .caches
            .get(kb_id)
            .and_then(|c| {
                c.note_types
                    .iter()
                    .find(|nt| nt.default_template.as_deref() == Some(slug))
            })
            .and_then(|nt| nt.default_folder.as_deref())
            .unwrap_or_default();
        let clean = strip_md_ext(title.trim()).replace(['/', '\\', ':'], " ");
        let stem = clean.trim().trim_matches('.').trim();
        self.kb_next_note_path(kb_id, folder, if stem.is_empty() { "未命名" } else { stem })
    }

    pub fn kb_apply_template_slug(&mut self, slug: &str, pane_idx: usize) {
        let Some((host_id, kb_id)) = self
            .kb
            .pane_active_tab(pane_idx)
            .map(|t| (t.host_id.clone(), t.kb_id.clone()))
        else {
            return;
        };
        let target_rel_path = self.kb_template_destination(&kb_id, slug, "");
        self.kb.pending_new_blank_note_rel = Some((kb_id.clone(), target_rel_path.clone()));
        self.send_bridge(BridgeCommand::KbTemplateApply {
            host_id,
            params: KbTemplateApplyParams {
                kb_id,
                slug: slug.to_owned(),
                title: Some(filename_stem_from_rel_path(&target_rel_path)),
                target_rel_path,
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
        self.kb_request_rename(
            host_id,
            rename.kb_id,
            rename.from_rel_path,
            to_rel_path,
            base_revision,
        );
    }

    pub fn kb_delete_note(&mut self, kb_id: KbId, rel_path: String) {
        let Some(host_id) = self.kb.kb_by_id(&kb_id).map(|k| k.host_id.clone()) else {
            return;
        };
        let mut base_revision = None;
        for tab in self
            .kb
            .tabs
            .iter()
            .filter(|t| t.kb_id == kb_id && t.rel_path == rel_path)
        {
            if tab.has_pending_changes() {
                self.show_toast("笔记仍有未保存的内容，请保存后再移入回收站");
                return;
            }
            base_revision = Some(tab.revision);
        }
        self.send_bridge(BridgeCommand::KbNoteDelete {
            host_id,
            params: KbNoteDeleteParams {
                kb_id,
                rel_path,
                base_revision,
            },
        });
    }

    pub fn kb_restore_trash_item(
        &mut self,
        kb_id: KbId,
        trash_id: pigcode_protocol::kb::KbTrashId,
    ) {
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
        let changed_note = Some(rel_path.clone());
        if let Some(idx) = items
            .iter()
            .position(|b| b.kind == "note" && b.target == rel_path)
        {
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
            params: KbBookmarksSetParams {
                kb_id,
                items,
                changed_note,
            },
        });
    }

    /// Queue a scroll once the virtualized rows for this note are mounted.
    pub(super) fn kb_reveal(&mut self, pane: usize, target: KbReveal, same_tab: bool) {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return;
        };
        tab.editor.pending_anchor = match &target {
            KbReveal::Search(query) => super::quick_switcher::best_block(&tab.editor.doc, query),
            KbReveal::Passage {
                note_key,
                content_sha256,
                target,
            } => {
                use crate::host_bridge::KbPassageTarget;
                use sha2::{Digest, Sha256};
                let doc = &tab.editor.doc;
                let hit = if tab.dirty
                    || &tab.note_key != note_key
                    || &tab.content_sha256 != content_sha256
                {
                    None
                } else {
                    match target {
                        KbPassageTarget::Block { index, sha256 } => doc
                            .block_by_index(*index as usize)
                            .filter(|node| {
                                format!("{:x}", Sha256::digest(node.raw.as_bytes())) == *sha256
                            })
                            .map(|node| node.id),
                        KbPassageTarget::Anchor(anchor) => {
                            if let Some(position) = anchor.strip_prefix("block:") {
                                position
                                    .split_once('@')
                                    .filter(|(_, hash)| *hash == content_sha256)
                                    .and_then(|(index, _)| doc.block_by_index(index.parse().ok()?))
                                    .map(|node| node.id)
                            } else {
                                super::links::anchor_block(doc, anchor)
                            }
                        }
                    }
                };
                let Some(id) = hit else {
                    tab.editor.pending_anchor = None;
                    self.show_toast("原文已更新，请重新搜索并核对段落");
                    return;
                };
                Some(id)
            }
            KbReveal::Anchor(anchor) => super::links::anchor_block(&tab.editor.doc, anchor),
            KbReveal::Reference(link) => super::links::reference_block(&tab.editor.doc, link),
            KbReveal::Task {
                block_index,
                content_sha256,
            } => {
                if tab.content_sha256 != *content_sha256 || tab.dirty {
                    self.show_toast("笔记已更新，请在最新内容里核对待办位置");
                    return;
                }
                tab.editor
                    .doc
                    .block_by_index(*block_index as usize)
                    .filter(|node| matches!(node.kind, BlockKind::ListItem { task: Some(_), .. }))
                    .map(|node| node.id)
            }
        };
        if tab.editor.pending_anchor.is_none() {
            if let KbReveal::Anchor(anchor) = target {
                self.show_toast(format!("找不到对应的标题或段落「{anchor}」"));
            }
        } else if same_tab {
            self.kb.remember_position(pane);
        }
    }

    pub fn kb_navigate_wikilink(
        &mut self,
        kb_id: &KbId,
        raw_target: &str,
        pane_idx: usize,
        open_in_new_tab: bool,
    ) {
        self.kb_follow_note_link(
            kb_id,
            raw_target,
            pane_idx,
            pigcode_kb::LinkKind::Wikilink,
            if open_in_new_tab {
                super::links::Action::NewTab
            } else {
                super::links::Action::Follow
            },
        );
    }

    /// Returns false if an ordinary preview click should place the caret instead.
    pub(super) fn kb_follow_note_link(
        &mut self,
        kb_id: &KbId,
        raw_target: &str,
        pane_idx: usize,
        kind: pigcode_kb::LinkKind,
        action: super::links::Action,
    ) -> bool {
        use super::links::Action;
        use pigcode_kb::LinkKind;
        let explicit = action != Action::Preview;
        let beside = action == Action::Beside;
        let trimmed = raw_target.trim();
        if kind == LinkKind::Tag {
            if self.kb.active_kb_id.as_ref() != Some(kb_id) {
                self.kb_select_active(kb_id.clone());
            }
            self.kb.quick_switcher.open = true;
            self.kb.quick_switcher.scope_all_kbs = false;
            self.kb
                .quick_switcher
                .query
                .replace_text(format!("#{}", trimmed.trim_start_matches('#')));
            self.kb_trigger_quick_switcher_search();
            return true;
        }
        if !trimmed.starts_with("path:")
            && (url::Url::parse(trimmed).is_ok() || trimmed.starts_with("//"))
        {
            if !explicit {
                return false;
            }
            if !trimmed.starts_with("https://") {
                self.show_toast("仅支持直接打开 HTTPS 网页，可复制其他链接后自行打开");
            } else if open_external_https_url(trimmed).is_err() {
                self.show_toast("无法打开该链接，请检查网址及默认浏览器设置");
            }
            return true;
        }
        let Some(host_id) = self.kb.kb_by_id(kb_id).map(|k| k.host_id.clone()) else {
            return true;
        };
        let without_alias = trimmed.split('|').next().unwrap_or(trimmed).trim();
        let (path_part, anchor_opt) = match without_alias.split_once('#') {
            Some((p, a)) => (p.trim(), Some(a.trim().to_owned())),
            None => (without_alias, None),
        };
        let anchor_opt = anchor_opt.map(|anchor| {
            if kind == LinkKind::External {
                pigcode_kb::parser::percent_decode(&anchor)
            } else {
                anchor
            }
        });
        if path_part.is_empty() {
            if beside && let Some(tab) = self.kb.pane_active_tab(pane_idx) {
                let path = tab.rel_path.clone();
                let target = self.kb_other_pane(pane_idx);
                self.kb_open_note(host_id, kb_id.clone(), path, target, false, anchor_opt);
            } else if let Some(anchor) = anchor_opt {
                self.kb_reveal(pane_idx, KbReveal::Anchor(anchor), true);
            }
            return true;
        }

        use super::links::{Target, resolve};
        let from_inspector = self.kb.pane_active_tab(pane_idx).and_then(|tab| {
            let inspector = &self.kb.inspector;
            if tab.dirty
                || tab.kb_id != *kb_id
                || inspector.loaded_for_kb_id.as_ref() != Some(kb_id)
                || inspector.loaded_for_note_key.as_ref() != Some(&tab.note_key)
            {
                return None;
            }
            inspector
                .outlinks
                .iter()
                .find(|link| {
                    link.raw_target == path_part
                        && (link.kind == KbLinkKind::MarkdownLink) == (kind == LinkKind::External)
                })
                .and_then(|link| link.target_rel_path.clone())
                .map(Target::Unique)
        });
        let target = from_inspector.or_else(|| {
            self.kb.caches.get(kb_id).map(|cache| {
                if kind == LinkKind::External {
                    let source = self
                        .kb
                        .pane_active_tab(pane_idx)
                        .map_or("", |t| &t.rel_path);
                    super::links::resolve_markdown(cache, source, path_part)
                } else {
                    resolve(cache, path_part)
                }
            })
        });
        let Some(target) = target else {
            self.show_toast("正在加载目录，请稍后再打开双链");
            return true;
        };
        if target == Target::Ambiguous {
            if self.kb.active_kb_id.as_ref() != Some(kb_id) {
                self.kb_select_active(kb_id.clone());
            }
            self.kb.quick_switcher.open = true;
            self.kb.quick_switcher.scope_all_kbs = false;
            self.kb
                .quick_switcher
                .query
                .replace_text(strip_md_ext(path_part));
            self.kb_trigger_quick_switcher_search();
            self.show_toast("有多篇同名笔记，请按路径选择");
            return true;
        }
        if let Target::Unique(rel_path) = target {
            // Resolve relative paths against the source, then choose where to open.
            let dest = self.kb_destination(pane_idx, beside);
            self.kb_open_note(
                host_id,
                kb_id.clone(),
                rel_path,
                dest,
                action == Action::NewTab,
                anchor_opt,
            );
        } else {
            if beside {
                self.show_toast("未找到目标笔记，无法在另一侧打开");
                return true;
            }
            if !explicit {
                return false;
            }
            if !matches!(kind, LinkKind::Wikilink | LinkKind::Embed) {
                self.show_toast("未找到对应的 Markdown 笔记，请检查链接路径");
                return true;
            }
            // Only an explicit wiki link action may create a missing note.
            let rel_path = if path_part.ends_with(".md") {
                path_part.to_owned()
            } else {
                format!("{path_part}.md")
            };
            self.send_bridge(BridgeCommand::KbNoteCreate {
                host_id,
                params: KbNoteCreateParams {
                    receipt_id: None,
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
        true
    }

    // ------------------------------------------------------------------------
    // Tab & Split Pane Management
    // ------------------------------------------------------------------------

    pub fn kb_select_tab(&mut self, pane_idx: usize, tab_id: &str) {
        self.kb.tab_picker = None;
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
        self.kb.activate(p, tab_id);
        if let Some(tab) = self.kb.tab_by_id(tab_id) {
            let kb = tab.kb_id.clone();
            let path = (tab.kind == KbTabKind::Note).then(|| tab.rel_path.clone());
            if self.kb.active_kb_id.as_ref() != Some(&kb) {
                self.kb_select_active(kb.clone());
            }
            if let Some(path) = path {
                self.kb_reveal_note_in_tree(&kb, &path);
            }
        }
        if self.live_mode
            && self
                .kb
                .tab_by_id(tab_id)
                .and_then(|t| t.data_view.as_ref())
                .is_some_and(|dv| dv.editing_cell.is_none())
        {
            self.kb_data_view_requery(tab_id);
        }
        if self
            .kb
            .tab_by_id(tab_id)
            .is_some_and(|tab| tab.tasks.is_some())
        {
            self.kb_load_tasks(tab_id);
        }
        self.kb_refresh_inspector_for_focused();
    }

    pub fn kb_toggle_pin_tab(&mut self, pane_idx: usize, tab_id: &str) {
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            tb.pinned = !tb.pinned;
            tb.reference = None;
        }
        self.kb_sort_pinned(pane_idx.min(1));
    }

    pub(super) fn kb_sort_pinned(&mut self, p: usize) {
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
        self.kb.tab_picker = None;
        let p = pane_idx.min(1);
        if self
            .kb
            .tab_by_id(tab_id)
            .is_some_and(|t| t.upload.is_some())
        {
            self.kb_select_tab(p, tab_id);
            self.show_toast("请先完成图片插入，再关闭笔记");
            return;
        }
        if self.kb.tab_by_id(tab_id).is_some_and(|t| t.pinned) {
            self.show_toast("已钉选标签页需先取消钉选才能关闭");
            return;
        }
        if !self.kb.panes[p].tab_ids.iter().any(|id| id == tab_id) {
            return;
        }
        if self
            .kb
            .tab_by_id(tab_id)
            .is_some_and(|tab| tab.inline_title_focused)
            && !self.kb_submit_inline_title(tab_id)
        {
            return;
        }
        if let Some(tab) = self.kb.tab_by_id_mut(tab_id)
            && tab
                .tasks
                .as_ref()
                .is_some_and(|list| list.pending.is_some())
        {
            tab.close_after_ack = Some(p);
            return;
        }
        if !self.kb_commit_view_cell(tab_id) {
            self.kb_select_tab(p, tab_id);
            return;
        }
        if let Some(tab) = self.kb.tab_by_id_mut(tab_id)
            && let Some(view) = tab.data_view.as_ref()
            && (!view.patches.is_empty() || view.saving_definition)
        {
            tab.close_after_ack = Some(p);
            return;
        }
        if self
            .kb
            .tab_by_id(tab_id)
            .is_some_and(|tb| tb.kind == KbTabKind::Note)
        {
            if !self.kb_prepare_note_save(tab_id) {
                return;
            }
            let Some(tab) = self.kb.tab_by_id_mut(tab_id) else {
                return;
            };
            if tab.conflict.is_some() {
                self.kb_select_tab(p, tab_id);
                self.show_toast("请先处理笔记冲突，或将本地内容另存为副本");
                return;
            }
            if tab.dirty || tab.save_in_flight_seq.is_some() || tab.pending_rename.is_some() {
                tab.close_after_ack = Some(p);
                self.kb_dispatch_save_tab(tab_id, KbSnapshotReason::Manual);
                return;
            }
        }
        // A one-tab reference pane has no independent edit history.
        // Use the same cleanup and caret restoration as the split button.
        if self.kb.panes[p].tab_ids.len() == 1
            && self.kb.preview_pair().is_some_and(|(read, _)| read == p)
        {
            self.kb_set_split_mode(KbSplitMode::Single);
            return;
        }
        self.kb.remember_closed(p, tab_id);
        self.kb.panes[p].detach(tab_id);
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
        if p == 1
            && self.kb.panes[1].tab_ids.is_empty()
            && self.kb.split_mode != KbSplitMode::Single
        {
            self.kb.split_mode = KbSplitMode::Single;
            self.kb.split.zoomed = false;
            self.kb.active_pane = 0;
        }
        self.kb_sync_focused_library();
        self.kb_refresh_inspector_for_focused();
    }

    pub fn kb_set_split_mode(&mut self, mode: KbSplitMode) {
        self.kb.settings_open = false;
        self.kb.tab_picker = None;
        if mode == KbSplitMode::Single && self.kb.split_mode != mode {
            self.kb.finish_comparison();
        }
        self.kb.split_mode = mode;
        self.kb.split.zoomed = false;
        self.kb.split.tab_drag = None;
        if mode == KbSplitMode::Single {
            // Merge pane 1 tabs back into pane 0 without losing any open note.
            let focused = self.kb.panes[self.kb.active_pane].active_tab_id.clone();
            let moved = std::mem::take(&mut self.kb.panes[1].tab_ids);
            self.kb.panes[1].active_tab_id = None;
            let secondary = std::mem::take(&mut self.kb.panes[1].trail);
            if self.kb.active_pane == 1 {
                self.kb.panes[0].trail = secondary;
            }
            for tid in moved {
                if !self.kb.panes[0].tab_ids.contains(&tid) {
                    self.kb.panes[0].tab_ids.push(tid);
                }
            }
            self.kb.active_pane = 0;
            self.kb.panes[0].active_tab_id = focused;
            self.kb.merge_duplicate_tabs(0);
            self.kb_sort_pinned(0);
            self.kb.remap_pane_targets();
            self.kb_refresh_inspector_for_focused();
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
                    self.kb.panes[0].trail.forget(&tid);
                    self.kb.panes[1].tab_ids.push(tid.clone());
                    self.kb.panes[1].active_tab_id = Some(tid);
                    self.kb.remap_pane_targets();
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

    /// Use the same deadline as the native wake-up, even if typing never pauses.
    pub fn poll_kb_autosave(&mut self) -> bool {
        if !self.live_mode {
            return false;
        }
        let now = Instant::now();
        let due_ids: Vec<String> = self
            .kb
            .tabs
            .iter()
            .filter(|tb| tb.autosave_delay(now) == Some(Duration::ZERO))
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

    /// Synchronize the active editor before taking a snapshot. Never close or
    /// persist a tab while the platform still owns an IME composition.
    pub(super) fn kb_prepare_note_save(&mut self, tab_id: &str) -> bool {
        let Some(tb) = self.kb.tab_by_id(tab_id) else {
            return false;
        };
        if tb.kind != KbTabKind::Note {
            return false;
        }
        if tb.editor.active_edit.preedit().is_some()
            || tb
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|c| c.edit.preedit().is_some())
        {
            self.show_toast("请先完成输入法选词");
            return false;
        }
        if !self.kb_stage_property_inputs(tab_id) {
            if let Some(tab) = self.kb.tab_by_id_mut(tab_id) {
                tab.editor.frontmatter_expanded = true;
            }
            return false;
        }
        self.kb_editor_flush_table_cell(tab_id);
        if self.kb_editor_sync_active_to_doc(tab_id) {
            self.kb_mark_tab_dirty(tab_id);
        }
        true
    }

    pub fn kb_save_tab_now(&mut self, tab_id: &str) {
        if self
            .kb
            .tab_by_id(tab_id)
            .is_some_and(|t| t.data_view.is_some())
        {
            self.kb_commit_view_cell(tab_id);
            return;
        }
        if self.kb_prepare_note_save(tab_id) {
            self.kb_dispatch_save_tab(tab_id, KbSnapshotReason::Manual);
        }
    }

    fn kb_dispatch_save_tab(&mut self, tab_id: &str, reason: KbSnapshotReason) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.kind != KbTabKind::Note || tb.conflict.is_some() {
            return;
        }
        if tb.save_in_flight_seq.is_some() || tb.renaming() {
            tb.save_after_ack = true;
            return;
        }
        if !tb.dirty && tb.pending_properties.is_empty() {
            return;
        }
        let seq = tb.next_save_seq;
        tb.next_save_seq = tb.next_save_seq.saturating_add(1);
        tb.save_in_flight_seq = Some(seq);
        tb.autosave = None;
        tb.save_after_ack = false;
        tb.save_error = None;
        let body = tb.editor.current_body_markdown();
        // During the first save after a full-document paste the editor still
        // owns the header as text. A second save must not prefix it again.
        let pasted_document = tb.editor.doc.frontmatter().is_none()
            && pigcode_kb::extract_frontmatter(&body).is_some();
        let (raw_content, body) = if pasted_document {
            (Some(body), None)
        } else {
            (None, Some(body))
        };
        let cmd = BridgeCommand::KbNoteUpdate {
            host_id: tb.host_id.clone(),
            tab_id: tab_id.to_owned(),
            params: KbNoteUpdateParams {
                receipt_id: None,
                kb_id: tb.kb_id.clone(),
                rel_path: tb.rel_path.clone(),
                base_revision: tb.revision,
                raw_content,
                body,
                properties: (!tb.pending_properties.is_empty())
                    .then(|| tb.pending_properties.clone()),
                note_type: None,
                expected_sha256: Some(tb.content_sha256.clone()),
                snapshot_reason: Some(reason),
            },
            request_seq: seq,
        };
        self.send_bridge(cmd);
    }

    /// Explicitly retry against the revision actually reviewed by the user.
    pub fn kb_resolve_conflict_keep_local(&mut self, tab_id: &str) {
        if !self.kb_prepare_note_save(tab_id) {
            return;
        }
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.save_in_flight_seq.is_some() {
            return;
        }
        let Some(conflict) = tb.conflict.take() else {
            return;
        };
        tb.revision = conflict.detail.current_revision;
        tb.content_sha256 = conflict.detail.remote_note.content_sha256;
        tb.dirty = true;
        self.kb_dispatch_save_tab(tab_id, KbSnapshotReason::Manual);
    }

    pub fn kb_resolve_conflict_use_remote(&mut self, tab_id: &str) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.save_in_flight_seq.is_some() {
            return;
        }
        let Some(conflict) = tb.conflict.take() else {
            return;
        };
        tb.pending_properties.clear();
        tb.apply_saved_detail(conflict.detail.remote_note, true);
        self.kb_refresh_inspector_for_focused();
        self.show_toast("已采用远端版本");
    }

    /// Hold on to both versions until the host confirms the copy was created.
    pub fn kb_save_copy(&mut self, tab_id: &str) {
        if !self.kb.tab_by_id(tab_id).is_some_and(|tab| {
            tab.conflict.is_some() || tab.source_missing || tab.save_error.is_some()
        }) || !self.kb_prepare_note_save(tab_id)
        {
            return;
        }
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.save_in_flight_seq.is_some() || tb.renaming() {
            return;
        }
        let reason = if tb.conflict.is_some() {
            "冲突"
        } else {
            "恢复"
        };
        let stem = strip_md_ext(&tb.rel_path);
        let (path, operation) = tb
            .pending_copy
            .get_or_insert_with(|| {
                let stamp = chrono::Local::now().format("%Y-%m-%d %H-%M");
                (
                    format!("{stem} ({reason} {stamp}).md"),
                    uuid::Uuid::new_v4().to_string(),
                )
            })
            .clone();
        let seq = tb.next_save_seq;
        tb.next_save_seq = tb.next_save_seq.saturating_add(1);
        tb.save_in_flight_seq = Some(seq);
        tb.save_error = None;
        let cmd = BridgeCommand::KbNoteSaveCopy {
            host_id: tb.host_id.clone(),
            tab_id: tab_id.to_owned(),
            request_seq: seq,
            params: KbNoteCreateParams {
                receipt_id: Some(operation),
                kb_id: tb.kb_id.clone(),
                rel_path: path,
                title: None,
                note_type: None,
                body: tb.editor.current_raw_markdown(),
                properties: (!tb.pending_properties.is_empty())
                    .then(|| tb.pending_properties.clone()),
                tags: Vec::new(),
                aliases: Vec::new(),
                source: None,
            },
        };
        self.send_bridge(cmd);
    }

    /// Accumulate edits while a save is in progress. Later values win per key.
    pub fn kb_patch_note_property(&mut self, tab_id: &str, key: String, val: Value) {
        if !self.kb_prepare_note_save(tab_id) {
            return;
        }
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.conflict.is_some() {
            self.show_toast("请先解决版本冲突，再修改笔记属性");
            return;
        }
        tb.pending_properties.insert(key, val);
        tb.dirty = true;
        tb.close_after_ack = None;
        self.kb_dispatch_save_tab(tab_id, KbSnapshotReason::Manual);
    }

    /// Sets or clears the `type` schema of `tab_id` via `kb.note.update`.
    pub fn kb_set_note_type(&mut self, tab_id: &str, note_type: Option<String>) {
        self.kb.type_menu_for = None;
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
        let Some((host_id, kb_id, note_key, rel_path, revision)) = self
            .kb
            .focused_tab()
            .filter(|tb| tb.kind == KbTabKind::Note)
            .map(|tb| {
                (
                    tb.host_id.clone(),
                    tb.kb_id.clone(),
                    tb.note_key.clone(),
                    tb.rel_path.clone(),
                    tb.revision,
                )
            })
        else {
            return;
        };
        if self.kb.inspector.loaded_for_kb_id.as_ref() != Some(&kb_id)
            || self.kb.inspector.loaded_for_note_key.as_ref() != Some(&note_key)
        {
            self.kb.inspector.backlinks.clear();
            self.kb.inspector.expanded_backlinks.clear();
            self.kb.inspector.outlinks.clear();
            self.kb.inspector.history_revision = None;
            self.kb.inspector.local_graph.result = None;
            self.kb.inspector.loaded_for_kb_id = Some(kb_id.clone());
            self.kb.inspector.loaded_for_note_key = Some(note_key.clone());
        }
        // A save or a rename can keep the same note key. Old replies
        // must not be interpreted as the latest version of that note.
        let inspector = &mut self.kb.inspector;
        if inspector.history_revision != Some(revision) {
            inspector.history.clear();
            inspector.selected_snapshot_diff = None;
            inspector.pending_diff = None;
            inspector.history_revision = Some(revision);
        }
        inspector.history_loading = true;
        inspector.history_failed = false;
        self.send_bridge(BridgeCommand::KbLinksRefresh {
            host_id: host_id.clone(),
            kb_id: kb_id.clone(),
            note_key: Some(note_key.clone()),
            rel_path: Some(rel_path.clone()),
        });
        self.send_bridge(BridgeCommand::KbHistoryList {
            revision,
            host_id,
            kb_id,
            note_key: Some(note_key),
            rel_path: Some(rel_path),
        });
        if self.kb.inspector.tab == KbInspectorTab::Graph {
            self.kb_refresh_local_graph_for_focused();
        }
    }

    // ------------------------------------------------------------------------
    // Slice 5: Interactive Force-Directed Graph (Local & Global)
    // ------------------------------------------------------------------------

    /// Refreshes the 1–2 hop Local Graph (`kb.graph.local`) for the currently focused Note tab.
    pub fn kb_refresh_local_graph_for_focused(&mut self) {
        let Some((host_id, kb_id, note_key, rel_path)) = self
            .kb
            .focused_tab()
            .filter(|tb| tb.kind == KbTabKind::Note)
            .map(|tb| {
                (
                    tb.host_id.clone(),
                    tb.kb_id.clone(),
                    tb.note_key.clone(),
                    tb.rel_path.clone(),
                )
            })
        else {
            return;
        };
        let depth = self.kb.inspector.local_graph.depth.clamp(1, 2);
        let include_ghosts = self.kb.inspector.local_graph.include_ghosts;
        if self.live_mode {
            self.kb.inspector.local_graph.loading = true;
            self.send_bridge(BridgeCommand::KbGraphLocal {
                host_id,
                params: KbGraphLocalParams {
                    kb_id,
                    note_key: Some(note_key),
                    rel_path: Some(rel_path),
                    depth: Some(depth),
                    include_ghosts: Some(include_ghosts),
                    max_nodes: Some(96),
                },
            });
        }
    }

    /// Opens or focuses the interactive Global Graph (`kb.graph.global`) in `target_pane`.
    pub fn kb_open_global_graph(&mut self, target_pane: usize) {
        self.kb_open_analysis(target_pane, KbTabKind::GlobalGraph);
    }

    pub(super) fn kb_open_link_check(&mut self, target_pane: usize) {
        self.kb_open_analysis(target_pane, KbTabKind::LinkCheck);
    }

    pub(crate) fn kb_open_tasks(&mut self, pane: usize) {
        self.kb_open_analysis(pane, KbTabKind::Tasks);
    }

    fn kb_open_analysis(&mut self, target_pane: usize, kind: KbTabKind) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先创建或选择一个知识库");
            return;
        };
        self.kb.settings_open = false;
        let pane_idx = if self.kb.split_mode == KbSplitMode::Single {
            0
        } else {
            target_pane.min(1)
        };
        self.kb.active_pane = pane_idx;

        if let Some(existing_tid) = self.kb.panes[pane_idx]
            .tab_ids
            .iter()
            .find(|tid| {
                self.kb
                    .tab_by_id(tid)
                    .is_some_and(|tb| tb.kb_id == kb.id && tb.kind == kind)
            })
            .cloned()
        {
            self.kb_select_tab(pane_idx, &existing_tid);
            if kind != KbTabKind::Tasks {
                self.kb_reload_global_graph(&existing_tid);
            }
            return;
        }

        let tab_id = format!("kbtab-{}", self.kb.next_tab_seq);
        self.kb.next_tab_seq = self.kb.next_tab_seq.saturating_add(1);
        let tab = if kind == KbTabKind::Tasks {
            KbTabState::new_tasks(tab_id.clone(), kb.host_id, kb.id)
        } else if kind == KbTabKind::LinkCheck {
            KbTabState::new_link_check(tab_id.clone(), kb.host_id, kb.id)
        } else {
            KbTabState::new_global_graph(tab_id.clone(), kb.host_id, kb.id, &kb.name)
        };
        self.kb.tabs.push(tab);
        self.kb.panes[pane_idx].tab_ids.push(tab_id.clone());
        self.kb_select_tab(pane_idx, &tab_id);
        if kind != KbTabKind::Tasks {
            self.kb_reload_global_graph(&tab_id);
        }
    }

    /// Queries `kb.graph.global` with the active filter state of `tab_id`.
    pub fn kb_reload_global_graph(&mut self, tab_id: &str) {
        let query_info = self.kb.tab_by_id_mut(tab_id).and_then(|tb| {
            if let Some(check) = tb.link_check.as_mut() {
                let params = check.begin(tb.kb_id.clone(), self.live_mode)?;
                return Some((tb.host_id.clone(), params));
            }
            let gs = tb.graph.as_mut()?;
            gs.refresh_after = None;
            gs.loading = self.live_mode;
            let params = KbGraphGlobalParams {
                kb_id: tb.kb_id.clone(),
                include_ghosts: Some(gs.include_ghosts),
                note_types: gs.filter_type.clone().into_iter().collect(),
                tags: gs.filter_tag.clone().into_iter().collect(),
                folder_prefix: gs.filter_folder.clone(),
                max_nodes: Some(600),
            };
            Some((tb.host_id.clone(), params))
        });
        if let Some((host_id, params)) = query_info {
            if self.live_mode {
                self.send_bridge(BridgeCommand::KbGraphGlobal {
                    host_id,
                    params,
                    tab_id: tab_id.to_owned(),
                });
            } else if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
                && let Some(gs) = tb.graph.as_mut()
            {
                gs.loading = false;
            }
        }
    }

    // ------------------------------------------------------------------------
    // Slice 5: 3-Layout Declarative Data Views, Note Types & Templates
    // ------------------------------------------------------------------------

    pub(super) fn kb_default_all_notes_view(&self, kb_id: &KbId) -> KbDataView {
        let first_select = self
            .kb
            .caches
            .get(kb_id)
            .and_then(|c| {
                c.note_types
                    .iter()
                    .flat_map(|nt| nt.fields.iter())
                    .find(|f| f.kind == KbFieldKind::Select)
                    .map(|f| f.key.clone())
            })
            .unwrap_or_else(|| "$folder".into());
        KbDataView {
            schema_version: KB_SCHEMA_VERSION,
            slug: "__all__".into(),
            name: "全部笔记".into(),
            layout: KbViewLayout::Table,
            source: KbViewSource::default(),
            filter: None,
            sort: vec![KbSortRule {
                field: "$updated_at".into(),
                dir: KbSortDirection::Desc,
            }],
            group_by: Some(first_select),
            columns: vec![
                "$title".into(),
                "type".into(),
                "status".into(),
                "owner".into(),
                "tags".into(),
                "$folder".into(),
                "$updated_at".into(),
            ],
        }
    }

    /// Opens or focuses a 3-layout Data View tab (`slug == None` opens the built-in "全部笔记" view).
    pub fn kb_open_data_view(&mut self, slug: Option<String>, target_pane: usize) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先创建或选择一个知识库");
            return;
        };
        self.kb.settings_open = false;
        let pane_idx = if self.kb.split_mode == KbSplitMode::Single {
            0
        } else {
            target_pane.min(1)
        };
        self.kb.active_pane = pane_idx;

        if let Some(existing_tid) = self.kb.panes[pane_idx]
            .tab_ids
            .iter()
            .find(|tid| {
                self.kb.tab_by_id(tid).is_some_and(|tb| {
                    tb.kb_id == kb.id
                        && matches!(&tb.kind, KbTabKind::DataView { slug: s } if s == &slug)
                })
            })
            .cloned()
        {
            self.kb.activate(pane_idx, &existing_tid);
            self.kb_data_view_requery(&existing_tid);
            return;
        }

        let view = match slug.as_deref() {
            Some(slug) => {
                let Some(view) = self
                    .kb
                    .caches
                    .get(&kb.id)
                    .and_then(|c| c.views.iter().find(|v| v.slug == slug))
                    .cloned()
                else {
                    self.show_toast("找不到该视图，请刷新知识库后重试");
                    return;
                };
                view
            }
            None => self.kb_default_all_notes_view(&kb.id),
        };

        let tab_id = format!("kbtab-{}", self.kb.next_tab_seq);
        self.kb.next_tab_seq = self.kb.next_tab_seq.saturating_add(1);
        let tab = KbTabState::new_data_view(tab_id.clone(), kb.host_id, kb.id, slug, view);
        self.kb.tabs.push(tab);
        self.kb.panes[pane_idx].tab_ids.push(tab_id.clone());
        self.kb.activate(pane_idx, &tab_id);
        self.kb_data_view_requery(&tab_id);
    }

    pub fn kb_data_view_set_layout(&mut self, tab_id: &str, layout: KbViewLayout) {
        if !self.kb_commit_view_cell(tab_id) {
            return;
        }
        let kb_id_opt = self.kb.tab_by_id(tab_id).map(|tb| tb.kb_id.clone());
        let fallback_group = kb_id_opt
            .as_ref()
            .and_then(|kid| self.kb.caches.get(kid))
            .and_then(|c| {
                c.note_types
                    .iter()
                    .flat_map(|nt| nt.fields.iter())
                    .find(|f| f.kind == KbFieldKind::Select)
                    .map(|f| f.key.clone())
            })
            .unwrap_or_else(|| "$folder".into());
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
            && let Some(dv) = tb.data_view.as_mut()
        {
            dv.view.layout = layout;
            if layout == KbViewLayout::Board && dv.view.group_by.is_none() {
                dv.view.group_by = Some(fallback_group);
            }
            dv.dismiss_menus();
        }
        self.kb_data_view_requery(tab_id);
    }

    pub fn kb_data_view_toggle_sort(&mut self, tab_id: &str, col_key: &str) {
        if !self.kb_commit_view_cell(tab_id) {
            return;
        }
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
            && let Some(dv) = tb.data_view.as_mut()
        {
            let cur = dv.view.sort.first().cloned();
            dv.view.sort = match cur {
                Some(rule) if rule.field == col_key && rule.dir == KbSortDirection::Asc => {
                    vec![KbSortRule {
                        field: col_key.to_owned(),
                        dir: KbSortDirection::Desc,
                    }]
                }
                Some(rule) if rule.field == col_key && rule.dir == KbSortDirection::Desc => {
                    Vec::new()
                }
                _ => vec![KbSortRule {
                    field: col_key.to_owned(),
                    dir: KbSortDirection::Asc,
                }],
            };
        }
        self.kb_data_view_requery(tab_id);
    }

    pub fn kb_data_view_set_type_filter(&mut self, tab_id: &str, note_type: Option<String>) {
        if !self.kb_commit_view_cell(tab_id) {
            return;
        }
        let inferred_cols: Option<(Vec<String>, Option<String>)> =
            note_type.as_deref().and_then(|slug| {
                let kid = self.kb.tab_by_id(tab_id)?.kb_id.clone();
                let nt = self
                    .kb
                    .caches
                    .get(&kid)?
                    .note_types
                    .iter()
                    .find(|t| t.slug == slug)?;
                let mut cols = vec!["$title".to_owned()];
                let mut grp = None;
                for f in &nt.fields {
                    cols.push(f.key.clone());
                    if grp.is_none() && f.kind == KbFieldKind::Select {
                        grp = Some(f.key.clone());
                    }
                }
                cols.push("tags".to_owned());
                cols.push("$updated_at".to_owned());
                Some((cols, grp))
            });
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
            && let Some(dv) = tb.data_view.as_mut()
        {
            dv.view.source.note_types = note_type.into_iter().collect();
            if let Some((cols, grp)) = inferred_cols {
                dv.view.columns = cols;
                if grp.is_some() {
                    dv.view.group_by = grp;
                }
            }
        }
        self.kb_data_view_requery(tab_id);
    }

    pub(super) fn kb_refresh_visible_views(&mut self, kb_id: &KbId) {
        for tab in &mut self.kb.tabs {
            if tab.kb_id != *kb_id {
                continue;
            }
            if let Some(check) = tab.link_check.as_mut() {
                check.invalidate();
            }
            if let Some(g) = tab.graph.as_mut() {
                g.refresh_after = Some(Instant::now() + Duration::from_millis(400));
            }
        }
        self.kb_refresh_visible_tasks(kb_id);
        let ids: Vec<_> = (0..self.kb.panes.len())
            .filter_map(|p| self.kb.pane_active_tab(p))
            .filter(|t| &t.kb_id == kb_id && t.data_view.is_some())
            .map(|t| t.id.clone())
            .collect();
        for id in ids {
            self.kb_data_view_requery(&id);
        }
    }

    /// Executes `kb.view.query` authoritatively against the Host (or re-projects offline fixture data).
    pub fn kb_data_view_requery(&mut self, tab_id: &str) {
        let Some(dv) = self
            .kb
            .tab_by_id_mut(tab_id)
            .and_then(|t| t.data_view.as_mut())
        else {
            return;
        };
        if !dv.patches.is_empty() || dv.editing_cell.is_some() || dv.board_drag.is_some() {
            dv.refresh_after_edit = true;
            return;
        }
        dv.refresh_after_edit = false;
        dv.query_generation = dv.query_generation.wrapping_add(1);
        dv.query_error = None;
        dv.select_popover = None;
        dv.board_move_menu = None;
        if self.live_mode {
            dv.loading = true;
            dv.board.reset(dv.filter_text.text.trim());
            if dv.view.layout == KbViewLayout::Board && !dv.board.legacy {
                dv.result = None;
                self.kb_request_board(tab_id, None);
            } else {
                self.kb_request_view_page(tab_id, None);
            }
        } else {
            self.kb_data_view_recompute_offline_groups(tab_id);
        }
    }

    /// Local in-memory sort/filter/group helper used ONLY in offline `--scene` showcase mode.
    pub(super) fn kb_data_view_recompute_offline_groups(&mut self, tab_id: &str) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let Some(dv) = tb.data_view.as_mut() else {
            return;
        };
        let Some(res) = dv.result.as_mut() else {
            return;
        };
        dv.loading = false;
        let types_filter = &dv.view.source.note_types;
        let mut filtered: Vec<KbViewRow> = res
            .rows
            .iter()
            .filter(|r| {
                types_filter.is_empty()
                    || r.note
                        .note_type
                        .as_deref()
                        .is_some_and(|nt| types_filter.iter().any(|f| f == nt))
            })
            .cloned()
            .collect();
        if let Some(sort) = dv.view.sort.first() {
            let field = sort.field.as_str();
            let asc = sort.dir == KbSortDirection::Asc;
            filtered.sort_by(|a, b| {
                let av = a
                    .values
                    .get(field)
                    .and_then(Value::as_str)
                    .unwrap_or(a.note.title.as_str());
                let bv = b
                    .values
                    .get(field)
                    .and_then(Value::as_str)
                    .unwrap_or(b.note.title.as_str());
                if asc { av.cmp(bv) } else { bv.cmp(av) }
            });
        }
        if dv.view.layout == KbViewLayout::Board {
            let gfield = dv.view.group_by.as_deref().unwrap_or("status");
            let mut buckets: BTreeMap<Option<String>, Vec<KbViewRow>> = BTreeMap::new();
            for row in &filtered {
                let key = if gfield == "$folder" {
                    (!row.note.folder.is_empty()).then(|| row.note.folder.clone())
                } else {
                    row.values
                        .get(gfield)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                buckets.entry(key).or_default().push(row.clone());
            }
            res.groups = buckets
                .into_iter()
                .map(|(k, rows)| KbViewGroup {
                    label: k.clone().unwrap_or_else(|| "未分组".into()),
                    total_count: rows.len() as u64,
                    key: k,
                    rows,
                })
                .collect();
        }
    }

    /// Creates a new note pre-configured to satisfy the current Data View's `note_type`, `folder`,
    /// and default field values, opening it immediately.
    pub fn kb_data_view_create_matching_note(&mut self, tab_id: &str, pane_idx: usize) {
        let Some((host_id, kb_id, note_type, folder_prefix, tags)) =
            self.kb.tab_by_id(tab_id).and_then(|tb| {
                let dv = tb.data_view.as_ref()?;
                Some((
                    tb.host_id.clone(),
                    tb.kb_id.clone(),
                    dv.view.source.note_types.first().cloned(),
                    dv.view.source.folder_prefix.clone(),
                    dv.view.source.tags.clone(),
                ))
            })
        else {
            return;
        };

        let default_folder = note_type.as_deref().and_then(|slug| {
            self.kb
                .caches
                .get(&kb_id)?
                .note_types
                .iter()
                .find(|nt| nt.slug == slug)?
                .default_folder
                .as_deref()
        });
        let folder = folder_prefix
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .or(default_folder)
            .unwrap_or("");
        let rel_path = self.kb_next_note_path(&kb_id, folder, "未命名");
        if self.live_mode {
            self.kb.pending_new_blank_note_rel = Some((kb_id.clone(), rel_path.clone()));
            self.send_bridge(BridgeCommand::KbNoteCreate {
                host_id,
                params: KbNoteCreateParams {
                    receipt_id: None,
                    kb_id,
                    rel_path,
                    title: None,
                    note_type,
                    body: String::new(),
                    properties: None,
                    tags,
                    aliases: Vec::new(),
                    source: None,
                },
                target_pane: pane_idx.min(1),
            });
        } else {
            self.show_toast(format!("已创建匹配视图的笔记：{rel_path}"));
        }
    }

    /// Moves a Board card to `target_group` (`kb.note.update` for property fields, or `kb.note.rename` for `$folder`).
    pub fn kb_data_view_move_board_card(
        &mut self,
        tab_id: &str,
        kb_id: &KbId,
        rel_path: String,
        base_revision: u64,
        group_field: String,
        target_group: Option<String>,
    ) {
        if group_field == "$folder" {
            let Some(host_id) = self.kb.kb_by_id(kb_id).map(|k| k.host_id.clone()) else {
                return;
            };
            let file_name = rel_path.rsplit('/').next().unwrap_or(&rel_path);
            let to_rel_path = match target_group.as_deref().map(str::trim) {
                Some(dir) if !dir.is_empty() => format!("{}/{file_name}", dir.trim_matches('/')),
                _ => file_name.to_owned(),
            };
            if to_rel_path == rel_path {
                return;
            }
            if self.live_mode {
                self.kb_request_rename(
                    host_id,
                    kb_id.clone(),
                    rel_path,
                    to_rel_path,
                    Some(base_revision),
                );
            }
        } else {
            let val = target_group.map(Value::String).unwrap_or(Value::Null);
            self.kb_data_view_patch_property(
                tab_id,
                kb_id,
                rel_path,
                base_revision,
                group_field,
                val,
            );
        }
    }

    pub fn kb_open_create_view_modal(&mut self) {
        self.kb.view_create_draft = KbViewCreateDraft::default();
        self.kb.manage_modal = Some(KbManageModal::CreateView);
    }

    pub fn kb_submit_create_view(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先选择一个知识库");
            return;
        };
        let name = self.kb.view_create_draft.name.text.trim().to_owned();
        if name.is_empty() {
            self.show_toast("请输入数据视图名称");
            return;
        }
        let slug = slugify_kb_ascii_slug(&name, "view");
        if self
            .kb
            .caches
            .get(&kb.id)
            .is_some_and(|c| c.views.iter().any(|v| v.slug == slug || v.name == name))
        {
            self.show_toast("已存在同名视图，请换一个名称");
            return;
        }
        let layout = self.kb.view_create_draft.layout;
        let note_type = self.kb.view_create_draft.note_type.clone();
        let group_by_raw = self.kb.view_create_draft.group_by.text.trim().to_owned();
        let group_by = (!group_by_raw.is_empty()).then_some(group_by_raw);
        let mut columns = vec!["$title".to_owned()];
        if let Some(nt_slug) = &note_type
            && let Some(cache) = self.kb.caches.get(&kb.id)
            && let Some(nt) = cache.note_types.iter().find(|t| &t.slug == nt_slug)
        {
            for f in &nt.fields {
                columns.push(f.key.clone());
            }
        } else {
            columns.push("status".into());
            columns.push("owner".into());
        }
        columns.push("tags".into());
        columns.push("$updated_at".into());

        let view = KbDataView {
            schema_version: KB_SCHEMA_VERSION,
            slug: slug.clone(),
            name,
            layout,
            source: KbViewSource {
                note_types: note_type.into_iter().collect(),
                folder_prefix: None,
                tags: Vec::new(),
            },
            filter: None,
            sort: vec![KbSortRule {
                field: "$updated_at".into(),
                dir: KbSortDirection::Desc,
            }],
            group_by,
            columns,
        };
        self.kb.manage_modal = None;
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbViewUpsert {
                editing_tab: None,
                host_id: kb.host_id,
                params: KbViewUpsertParams {
                    kb_id: kb.id,
                    view,
                    expected_view: None,
                    create_only: Some(true),
                },
            });
        } else {
            self.kb.caches.entry(kb.id).or_default().views.push(view);
            self.kb.sidebar_views_open = true;
            let pane = self.kb.active_pane;
            self.kb_open_data_view(Some(slug), pane);
        }
    }

    pub fn kb_delete_data_view(&mut self, slug: &str, close_tab_id: Option<&str>) {
        let owner = match close_tab_id {
            Some(id) => self
                .kb
                .tab_by_id(id)
                .filter(|t| matches!(&t.kind,KbTabKind::DataView{slug:Some(s)} if s==slug))
                .map(|t| (t.host_id.clone(), t.kb_id.clone())),
            None => self
                .kb
                .active_kb()
                .map(|kb| (kb.host_id.clone(), kb.id.clone())),
        };
        let Some((host_id, kb_id)) = owner else {
            return;
        };
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbViewDelete {
                host_id,
                params: KbViewDeleteParams {
                    kb_id,
                    slug: slug.to_owned(),
                },
            });
        } else {
            self.kb_forget_view(&kb_id, slug);
        }
    }

    fn kb_forget_view(&mut self, kb_id: &KbId, slug: &str) {
        let name = self.kb.caches.get_mut(kb_id).and_then(|cache| {
            let index = cache.views.iter().position(|view| view.slug == slug)?;
            Some(cache.views.remove(index).name)
        });
        let ids: Vec<_> = self
            .kb
            .tabs
            .iter()
            .filter(|t| {
                &t.kb_id == kb_id && matches!(&t.kind, KbTabKind::DataView{slug:Some(s)} if s==slug)
            })
            .map(|t| t.id.clone())
            .collect();
        let name = name.or_else(|| {
            let tab = self.kb.tab_by_id(ids.first()?)?;
            Some(tab.title.clone())
        });
        for id in ids {
            if let Some(t) = self.kb.tab_by_id_mut(&id) {
                t.pinned = false;
            }
            for pane in 0..=1 {
                self.kb_close_tab(pane, &id);
            }
        }
        self.kb.session.forget_view(kb_id, slug);
        let name = name.map(|n| format!("「{n}」")).unwrap_or_default();
        self.show_toast(format!("已删除视图{name}，笔记已保留"));
    }

    // ------------------------------------------------------------------------
    // Slice 5: Note Type Schema Manager (`kb.type.{upsert,delete}`)
    // ------------------------------------------------------------------------

    pub fn kb_open_manage_types_modal(&mut self) {
        self.kb_reset_type_editor_draft();
        if let Some(kb_id) = self.kb.active_kb_id.clone()
            && let Some(first) = self
                .kb
                .caches
                .get(&kb_id)
                .and_then(|c| c.note_types.first())
                .cloned()
        {
            self.kb_load_type_editor_draft(&first);
        }
        self.kb.manage_modal = Some(KbManageModal::ManageTypes);
    }

    pub fn kb_reset_type_editor_draft(&mut self) {
        self.kb.type_editor_draft = KbTypeEditorDraft::default();
    }

    pub fn kb_load_type_editor_draft(&mut self, nt: &KbNoteType) {
        let mut d = KbTypeEditorDraft {
            editing_slug: Some(nt.slug.clone()),
            ..KbTypeEditorDraft::default()
        };
        d.slug.replace_text(nt.slug.clone());
        d.name.replace_text(nt.name.clone());
        d.default_folder
            .replace_text(nt.default_folder.clone().unwrap_or_default());
        d.fields.clone_from(&nt.fields);
        d.default_template.clone_from(&nt.default_template);
        d.icon.clone_from(&nt.icon);
        d.color.clone_from(&nt.color);
        self.kb.type_editor_draft = d;
    }

    pub fn kb_type_editor_add_field(&mut self) {
        let d = &mut self.kb.type_editor_draft;
        let key = d.new_field_key.text.trim().to_owned();
        if key.is_empty() {
            self.show_toast("请先输入字段键（例如 status）");
            return;
        }
        let label = {
            let l = d.new_field_label.text.trim();
            if l.is_empty() {
                key.clone()
            } else {
                l.to_owned()
            }
        };
        if d.fields.iter().any(|f| f.key == key)
            || pigcode_kb::is_internal_frontmatter_key(&key)
            || key == "type"
        {
            self.show_toast("此字段已存在或由系统管理，请使用其他名称");
            return;
        }
        let kind = d.new_field_kind;
        let mut seen = HashSet::new();
        let options = if matches!(kind, KbFieldKind::Select | KbFieldKind::MultiSelect) {
            d.new_field_options
                .text
                .split([',', '，'])
                .map(str::trim)
                .filter(|s| !s.is_empty() && seen.insert(*s))
                .map(|v| KbSelectOption {
                    label: v.into(),
                    value: v.into(),
                    color: None,
                })
                .collect()
        } else {
            Vec::new()
        };
        d.fields.push(KbFieldDef {
            key,
            label,
            kind,
            required: false,
            default_value: None,
            multiple: kind == KbFieldKind::MultiSelect,
            options,
            target_types: Vec::new(),
            description: None,
        });
        d.new_field_key.replace_text(String::new());
        d.new_field_label.replace_text(String::new());
        d.new_field_options.replace_text(String::new());
    }

    pub fn kb_submit_note_type(&mut self) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先选择一个知识库");
            return;
        };
        let d = &self.kb.type_editor_draft;
        let name = d.name.text.trim().to_owned();
        let slug_raw = d.slug.text.trim().to_owned();
        let slug = if slug_raw.is_empty() {
            slugify_kb_ascii_slug(&name, "type")
        } else {
            slugify_kb_ascii_slug(&slug_raw, "type")
        };
        if name.is_empty() {
            self.show_toast("请输入笔记类型显示名称");
            return;
        }
        let default_folder = {
            let f = d.default_folder.text.trim().trim_matches('/');
            (!f.is_empty()).then(|| f.to_owned())
        };
        if d.editing_slug.is_none()
            && self
                .kb
                .caches
                .get(&kb.id)
                .is_some_and(|c| c.note_types.iter().any(|nt| nt.slug == slug))
        {
            self.show_toast("此类型标识已存在，请使用其他标识");
            return;
        }
        let note_type = KbNoteType {
            schema_version: KB_SCHEMA_VERSION,
            slug: d.editing_slug.clone().unwrap_or(slug),
            name,
            icon: d.icon.clone(),
            color: d.color.clone(),
            default_folder,
            default_template: d.default_template.clone(),
            fields: d.fields.clone(),
        };
        self.kb.manage_modal = None;
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbTypeUpsert {
                host_id: kb.host_id,
                params: KbTypeUpsertParams {
                    kb_id: kb.id,
                    note_type,
                },
            });
        } else {
            let cache = self.kb.caches.entry(kb.id).or_default();
            cache.note_types.retain(|t| t.slug != note_type.slug);
            cache.note_types.push(note_type);
            self.show_toast("已保存笔记类型");
        }
    }

    pub fn kb_delete_note_type(&mut self, slug: &str) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbTypeDelete {
                host_id: kb.host_id,
                params: KbTypeDeleteParams {
                    kb_id: kb.id,
                    slug: slug.to_owned(),
                },
            });
        } else {
            if let Some(cache) = self.kb.caches.get_mut(&kb.id) {
                cache.note_types.retain(|t| t.slug != slug);
            }
            self.kb_reset_type_editor_draft();
            self.show_toast(format!("已删除笔记类型「{slug}」"));
        }
    }

    // ------------------------------------------------------------------------
    // Slice 5: Templates Modal (`kb.template.{list,apply}`)
    // ------------------------------------------------------------------------

    pub fn kb_open_apply_template_modal(&mut self) {
        self.kb.template_apply_draft = KbTemplateApplyDraft::default();
        if let Some(kb_id) = self.kb.active_kb_id.clone()
            && let Some(first_slug) = self
                .kb
                .caches
                .get(&kb_id)
                .and_then(|c| c.templates.first())
                .map(|tpl| tpl.slug.clone())
        {
            self.kb_select_template_for_apply(&first_slug);
        }
        self.kb.manage_modal = Some(KbManageModal::ApplyTemplate);
    }

    pub fn kb_select_template_for_apply(&mut self, slug: &str) {
        let tpl_opt = self
            .kb
            .active_kb_id
            .as_ref()
            .and_then(|kid| self.kb.caches.get(kid))
            .and_then(|c| c.templates.iter().find(|t| t.slug == slug))
            .cloned();
        let d = &mut self.kb.template_apply_draft;
        d.selected_slug = Some(slug.to_owned());
        d.extra_vars.clear();
        if let Some(tpl) = tpl_opt {
            for var in &tpl.variables {
                if !matches!(
                    var.as_str(),
                    "title" | "date" | "YYYY" | "MM" | "DD" | "time"
                ) {
                    d.extra_vars.insert(var.clone(), rune::TextEdit::default());
                }
            }
        }
        self.kb_preview_template_path();
    }

    pub(super) fn kb_preview_template_path(&mut self) {
        let draft = &self.kb.template_apply_draft;
        if let (Some(id), Some(slug)) = (&self.kb.active_kb_id, &draft.selected_slug) {
            self.kb.template_apply_draft.suggested =
                self.kb_template_destination(id, slug, &draft.title.text);
            self.kb.template_apply_draft.error = None;
        }
    }

    pub fn kb_submit_apply_template(&mut self) {
        let draft = &self.kb.template_apply_draft;
        if draft.pending.is_some()
            || draft.title.preedit().is_some()
            || draft.target_rel_path.preedit().is_some()
            || draft.extra_vars.values().any(|var| var.preedit().is_some())
        {
            return;
        }
        let Some(kb) = self.kb.active_kb().cloned() else {
            self.show_toast("请先选择一个知识库");
            return;
        };
        let Some(slug) = self.kb.template_apply_draft.selected_slug.clone() else {
            self.show_toast("请先选择一个模板");
            return;
        };
        let mut target_rel_path = self
            .kb
            .template_apply_draft
            .target_rel_path
            .text
            .trim()
            .to_owned();
        let requested_title = self.kb.template_apply_draft.title.text.trim();
        let auto_title = target_rel_path.is_empty() && requested_title.is_empty();
        if target_rel_path.is_empty() {
            target_rel_path = self.kb_template_destination(&kb.id, &slug, requested_title);
        } else if !target_rel_path.to_ascii_lowercase().ends_with(".md") {
            target_rel_path.push_str(".md");
        }
        if pigcode_kb::normalize_user_rel_path(&target_rel_path).is_err()
            || filename_stem_from_rel_path(&target_rel_path)
                .trim()
                .is_empty()
        {
            self.kb.template_apply_draft.error =
                Some("请填写库内的相对文件路径，例如 会议/周报.md".into());
            return;
        }
        let title = if requested_title.is_empty() {
            Some(filename_stem_from_rel_path(&target_rel_path))
        } else {
            Some(requested_title.to_owned())
        };
        let mut vars = BTreeMap::new();
        for (k, ed) in &self.kb.template_apply_draft.extra_vars {
            let v = ed.text.trim();
            if !v.is_empty() {
                vars.insert(k.clone(), v.to_owned());
            }
        }
        let pane_idx = self.kb.active_pane.min(1);
        if self.live_mode {
            if matches!(self.kb.manage_modal, Some(KbManageModal::ApplyTemplate)) {
                self.kb.template_apply_draft.error = None;
                self.kb.template_apply_draft.pending =
                    Some((kb.id.clone(), target_rel_path.clone()));
            }
            if auto_title {
                self.kb.pending_new_blank_note_rel = Some((kb.id.clone(), target_rel_path.clone()));
            }
            self.send_bridge(BridgeCommand::KbTemplateApply {
                host_id: kb.host_id,
                params: KbTemplateApplyParams {
                    kb_id: kb.id,
                    slug,
                    target_rel_path,
                    title,
                    variables: (!vars.is_empty()).then_some(vars),
                    create_note: Some(true),
                },
                target_pane: pane_idx,
            });
        } else {
            self.kb.manage_modal = None;
            self.show_toast(format!("已套用模板并创建 {target_rel_path}"));
        }
    }

    // ------------------------------------------------------------------------
    // Slice 6: Composer `@` KB Mentions, Thread <-> KB Distill & Batch Approval
    // ------------------------------------------------------------------------

    pub(super) fn kb_visible_to_composer(&self, kb: &KbSummary) -> bool {
        let host = self.active_composer_host_id();
        let same_host = if host.is_empty() {
            self.local_host_id.as_ref() == Some(&kb.host_id)
        } else {
            kb.host_id.0 == host
        };
        same_host
            && (kb.global_enabled
                || self.active_composer_project_id().is_some_and(|project| {
                    !project.is_empty()
                        && kb
                            .mounted_projects
                            .iter()
                            .any(|m| m.project_id.0 == project)
                }))
    }

    /// Revalidate restored and already staged chips before the composer is
    /// consumed. A changed target must leave the draft intact.
    pub(crate) fn kb_block_unavailable_mentions(&mut self) -> bool {
        let pending = self
            .pending_capability_enable
            .as_ref()
            .map(|p| &p.draft_snapshot.pending_kb_mentions)
            .into_iter()
            .flatten();
        if let Some(mention) = self
            .composer
            .pending_kb_mentions
            .iter()
            .chain(pending)
            .find(|mention| {
                !self.kb_feature_enabled()
                    || !self.kb.kbs.iter().any(|kb| {
                        kb.host_id.0 == mention.host_id
                            && kb.id.0 == mention.kb_id
                            && self.kb_visible_to_composer(kb)
                    })
            })
        {
            self.show_toast(format!(
                "当前会话无法读取「{}」，请切回原主机和项目，或移除引用后再发送",
                mention.kb_name
            ));
            return true;
        }
        false
    }

    /// Synchronizes `composer.available_kb_mentions` from same-host visible KBs when KB is enabled.
    pub fn kb_rebuild_composer_kb_mentions(&mut self) {
        if !self.kb_feature_enabled() {
            self.composer.available_kb_mentions.clear();
            self.kb_invalidate_mentions();
            return;
        }
        let mut out: Vec<KbMentionRef> = Vec::new();
        for kb in &self.kb.kbs {
            if !self.kb_visible_to_composer(kb) {
                continue;
            }
            let kid_str = kb.id.0.clone();
            let host = self
                .host_meta(&kb.host_id.0)
                .map(|h| h.name.as_str())
                .unwrap_or(&kb.host_id.0);
            let location = format!("{host} · {}", kb.name);
            out.push(KbMentionRef {
                anchor: None,
                host_id: kb.host_id.0.clone(),
                note_key: None,
                content_sha256: None,
                id: format!("kb:{kid_str}"),
                kind: KbMentionKind::Kb,
                kb_id: kid_str.clone(),
                kb_name: kb.name.clone(),
                target: kb.name.clone(),
                display_label: kb.name.clone(),
                description: if kb.description.is_empty() {
                    format!("知识库 · {} 篇笔记", kb.note_count)
                } else {
                    kb.description.clone()
                },
            });

            if let Some(cache) = self.kb.caches.get(&kb.id) {
                let mut seen_folders: HashSet<String> = HashSet::new();
                let mut seen_tags: HashSet<String> = HashSet::new();

                for (index, note) in cache.note_summaries.iter().enumerate() {
                    // Empty-input suggestions only. Typed note lookups use
                    // paged host search, folder/tag names span the full cache.
                    if index < 48 {
                        let stem = filename_stem_from_rel_path(&note.rel_path);
                        out.push(KbMentionRef {
                            anchor: None,
                            host_id: kb.host_id.0.clone(),
                            note_key: Some(note.note_key.clone()),
                            content_sha256: note.content_sha256.clone(),
                            id: format!("note:{kid_str}:{}", note.rel_path),
                            kind: KbMentionKind::Note,
                            kb_id: kid_str.clone(),
                            kb_name: kb.name.clone(),
                            target: note.rel_path.clone(),
                            display_label: stem,
                            description: format!("{location} · {}", note.rel_path),
                        });
                    }
                    if !note.folder.is_empty() && seen_folders.insert(note.folder.clone()) {
                        out.push(KbMentionRef {
                            anchor: None,
                            host_id: kb.host_id.0.clone(),
                            note_key: None,
                            content_sha256: None,
                            id: format!("folder:{kid_str}:{}", note.folder),
                            kind: KbMentionKind::Folder,
                            kb_id: kid_str.clone(),
                            kb_name: kb.name.clone(),
                            target: note.folder.clone(),
                            display_label: note.folder.clone(),
                            description: format!("{location} · 目录"),
                        });
                    }
                    for raw_tag in &note.tags {
                        let clean = raw_tag.trim().trim_start_matches('#');
                        if !clean.is_empty() && seen_tags.insert(clean.to_owned()) {
                            let tag_display = format!("#{clean}");
                            out.push(KbMentionRef {
                                anchor: None,
                                host_id: kb.host_id.0.clone(),
                                note_key: None,
                                content_sha256: None,
                                id: format!("tag:{kid_str}:{clean}"),
                                kind: KbMentionKind::Tag,
                                kb_id: kid_str.clone(),
                                kb_name: kb.name.clone(),
                                target: clean.to_owned(),
                                display_label: tag_display,
                                description: format!("{location} · 标签"),
                            });
                        }
                    }
                }
                for nt in &cache.note_types {
                    out.push(KbMentionRef {
                        anchor: None,
                        host_id: kb.host_id.0.clone(),
                        note_key: None,
                        content_sha256: None,
                        id: format!("type:{kid_str}:{}", nt.slug),
                        kind: KbMentionKind::Type,
                        kb_id: kid_str.clone(),
                        kb_name: kb.name.clone(),
                        target: nt.slug.clone(),
                        display_label: nt.slug.clone(),
                        description: format!("{location} · 笔记类型「{}」", nt.name),
                    });
                }
            }
        }
        self.composer.available_kb_mentions = out;
        self.kb_recheck_mention_scope();
    }

    /// KB -> Thread: switches to Home with a pre-attached `@note:<title>` chip in the Composer.
    pub fn kb_send_tab_to_thread(&mut self, tab_id: &str, tx: &mut Tx) {
        let Some((kb_id, rel_path, note_key, hash)) = self
            .kb
            .tab_by_id(tab_id)
            .filter(|tb| tb.kind == KbTabKind::Note)
            .map(|tb| {
                (
                    tb.kb_id.clone(),
                    tb.rel_path.clone(),
                    tb.note_key.clone(),
                    tb.content_sha256.clone(),
                )
            })
        else {
            return;
        };
        let Some(kb) = self.kb.kb_by_id(&kb_id) else {
            return;
        };
        if !self.kb_visible_to_composer(kb) {
            self.show_toast("请切换到同一主机上已挂载此知识库的项目，或在知识库设置中全局启用");
            return;
        }
        let kb_name = kb.name.clone();
        let stem = filename_stem_from_rel_path(&rel_path);
        let host = self
            .host_meta(&kb.host_id.0)
            .map(|h| h.name.as_str())
            .unwrap_or(&kb.host_id.0);
        self.composer.push_pending_kb_mention(KbMentionRef {
            anchor: None,
            host_id: kb.host_id.0.clone(),
            note_key: Some(note_key),
            content_sha256: Some(hash),
            id: format!("note:{}:{rel_path}", kb_id.0),
            kind: KbMentionKind::Note,
            kb_id: kb_id.0,
            kb_name: kb_name.clone(),
            target: rel_path.clone(),
            display_label: stem.clone(),
            description: format!("{host} · {kb_name} · {rel_path}"),
        });
        self.nav = PrimaryNav::Home;
        tx.focus("composer_input", false);
        self.show_toast(format!("已将笔记「{stem}」附加到会话输入框"));
    }

    /// Thread -> KB: opens the 「沉淀到知识库」 modal for an assistant turn / thread and fires `kb.distill.preview`.
    pub fn kb_open_distill_modal(
        &mut self,
        thread_id: ThreadId,
        run_id: Option<RunId>,
        fallback_markdown: String,
    ) {
        self.kb_open_distill_replies(thread_id, run_id, fallback_markdown, Vec::new());
    }

    pub fn kb_open_distill_replies(
        &mut self,
        thread_id: ThreadId,
        run_id: Option<RunId>,
        fallback_markdown: String,
        replies: Vec<(u64, String)>,
    ) {
        if !self.kb_feature_enabled() {
            return;
        }
        // A thread and its source metadata belong to one host.
        let thread_host = self
            .threads
            .iter()
            .find(|t| t.id == thread_id.0)
            .map(|t| t.host_id.clone())
            .unwrap_or_else(|| self.selected_host_id.clone());

        let chosen_kb = self
            .kb
            .active_kb()
            .filter(|k| thread_host.is_empty() || k.host_id.0 == thread_host)
            .or_else(|| self.kb.kbs.iter().find(|k| k.host_id.0 == thread_host))
            .or_else(|| {
                (!self.live_mode || thread_host.is_empty())
                    .then(|| self.kb.kbs.first())
                    .flatten()
            })
            .cloned();

        let Some(kb) = chosen_kb else {
            self.show_toast("请先在会话所在的主机上新建或挂载知识库");
            return;
        };

        let thread_title = self
            .threads
            .iter()
            .find(|t| t.id == thread_id.0)
            .map(|t| t.title.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "会话沉淀笔记".to_owned());

        let mut d = KbDistillModalState {
            open: true,
            loading: self.live_mode,
            committing: false,
            thread_id: Some(thread_id),
            run_id,
            host_id: Some(kb.host_id.clone()),
            kb_id: Some(kb.id.clone()),
            note_type: None,
            template_slug: None,
            draft: None,
            selected_seq: replies.last().map(|(seq, _)| *seq),
            replies,
            ..KbDistillModalState::default()
        };
        d.title_edit.replace_text(thread_title.clone());
        let stamp = chrono::Local::now().format("%Y%m%d");
        d.rel_path_edit.replace_text(format!(
            "inbox/{stamp}-{}.md",
            sanitize_kb_filename_stem(&thread_title, "distill")
        ));
        d.body_edit.replace_text(fallback_markdown);
        d.preview_baseline = Some(Box::new(KbDistillInputs {
            title: d.title_edit.text.clone(),
            path: d.rel_path_edit.text.clone(),
            tags: d.tags_edit.text.clone(),
            body: d.body_edit.text.clone(),
        }));
        self.kb.distill = d;
        self.kb_ensure_types_loaded_for(&kb.host_id, &kb.id);
        self.kb_refresh_distill_preview();
    }

    /// Fetches `kb.type.list` for a specific KB without mutating `active_kb_id` (used when
    /// switching target KBs inside the multi-KB Distill modal).
    pub fn kb_ensure_types_loaded_for(&mut self, host_id: &HostId, kb_id: &KbId) {
        if self.live_mode {
            self.send_bridge(BridgeCommand::KbTemplateList {
                host_id: host_id.clone(),
                kb_id: kb_id.clone(),
            });
            self.send_bridge(BridgeCommand::KbTypeList {
                host_id: host_id.clone(),
                kb_id: kb_id.clone(),
            });
        }
    }

    pub fn kb_close_distill_modal(&mut self) {
        if self.kb.distill.manual.open {
            self.kb_manual_back();
            return;
        }
        if !self.kb.distill.committing {
            self.kb.distill = KbDistillModalState::default();
        }
    }

    pub fn kb_refresh_distill_preview(&mut self) {
        if !self.live_mode {
            self.kb.distill.loading = false;
            return;
        }
        let Some(host_id) = self.kb.distill.host_id.clone() else {
            return;
        };
        let Some(kb_id) = self.kb.distill.kb_id.clone() else {
            return;
        };
        let Some(thread_id) = self.kb.distill.thread_id.clone() else {
            return;
        };
        if self.kb.distill.committing {
            return;
        }
        let request_id = uuid::Uuid::new_v4();
        self.kb.distill.request_id = Some(request_id);
        self.kb.distill.draft = None;
        self.kb.distill.confirmed = false;
        self.kb.distill.reviewing = false;
        self.kb.distill.error = None;
        self.kb.distill.picker = None;
        self.kb.distill.loading = true;
        self.send_bridge(BridgeCommand::KbDistillPreview {
            request_id,
            host_id,
            params: KbDistillPreviewParams {
                selected_seq: self.kb.distill.selected_seq,
                plain: self.kb.distill.plain,
                full_text: self.kb.distill.full_text,
                kb_id,
                thread_id,
                run_id: self.kb.distill.run_id.clone(),
                note_type: self.kb.distill.note_type.clone(),
                template_slug: self.kb.distill.template_slug.clone(),
                title: Some(self.kb.distill.title_edit.text.clone()),
                instructions: None,
            },
        });
    }

    pub fn kb_submit_distill_commit(&mut self) {
        let modal = &self.kb.distill;
        if modal.manual.open || modal.committing || modal.loading || modal.reviewing {
            return;
        }
        if modal.has_preedit() {
            self.show_toast("请先完成输入法选词");
            return;
        }
        if self.live_mode && modal.draft.is_none() {
            self.kb_refresh_distill_preview();
            return;
        }
        if let Some(draft) = &modal.draft
            && !modal.title_edit.text.trim().is_empty()
            && modal.title_edit.text.trim() != draft.title
            && modal.rel_path_edit.text == draft.suggested_rel_path
        {
            self.kb_refresh_distill_preview();
            self.show_toast("已按新标题更新建议路径，请核对后保存");
            return;
        }
        if modal.needs_review() && !modal.confirmed {
            self.show_toast("请先核对来源与摘录范围");
            return;
        }
        if modal.body_edit.text.trim().is_empty() {
            self.show_toast("请先填写摘录内容");
            return;
        }
        let Some(host_id) = self.kb.distill.host_id.clone() else {
            self.show_toast("请先选择目标知识库");
            return;
        };
        let Some(kb_id) = self.kb.distill.kb_id.clone() else {
            self.show_toast("请先选择目标知识库");
            return;
        };
        let title = self.kb.distill.title_edit.text.trim().to_owned();
        if title.is_empty() {
            self.show_toast("请输入沉淀笔记标题");
            return;
        }
        let mut rel_path = self.kb.distill.rel_path_edit.text.trim().to_owned();
        if rel_path.is_empty() {
            rel_path = self
                .kb
                .distill
                .draft
                .as_ref()
                .map(|d| d.suggested_rel_path.clone())
                .unwrap_or_else(|| format!("inbox/{title}.md"));
        }
        if !rel_path.ends_with(".md") {
            rel_path.push_str(".md");
        }
        let tags: Vec<String> = self
            .kb
            .distill
            .tags_edit
            .text
            .split([',', '，', ' '])
            .map(|s| s.trim().trim_start_matches('#'))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let body = self.kb.distill.body_edit.text.clone();
        if self.live_mode {
            let Some(draft) = self
                .kb
                .distill
                .draft
                .as_ref()
                .filter(|dr| dr.kb_id == kb_id && dr.source.host_id.as_ref() == Some(&host_id))
            else {
                self.show_toast("请重新核对目标知识库");
                return;
            };
            let source = draft.source.clone();
            let note_type = draft.note_type.clone();
            let properties = (!draft.properties.is_empty()).then(|| draft.properties.clone());
            let request_id = uuid::Uuid::new_v4();
            self.kb.distill.request_id = Some(request_id);
            self.kb.distill.loading = false;
            self.kb.distill.committing = true;
            self.kb.distill.error = None;
            self.kb.distill.picker = None;
            self.send_bridge(BridgeCommand::KbDistillCommit {
                request_id,
                host_id,
                params: KbDistillCommitParams {
                    confirm_partial: self.kb.distill.confirmed,
                    kb_id,
                    rel_path,
                    title,
                    note_type,
                    tags,
                    properties,
                    body,
                    source,
                },
            });
        } else {
            self.kb_close_distill_modal();
            self.show_toast(format!("已沉淀到知识库：{rel_path}"));
        }
    }

    /// Toggles per-item exclusion checkbox on a live `kb_propose_batch` approval card.
    pub fn kb_approval_toggle_item_excluded(
        &mut self,
        req_id: &str,
        idx: usize,
        initial_expanded: Option<usize>,
        _all_indices: &[usize],
    ) {
        if self.kb.approval_ui.request_id.as_deref() != Some(req_id) {
            self.kb.approval_ui.request_id = Some(req_id.to_owned());
            self.kb.approval_ui.excluded_indices.clear();
            self.kb.approval_ui.expanded_indices.clear();
            if let Some(first) = initial_expanded {
                self.kb.approval_ui.expanded_indices.insert(first);
            }
        }
        if !self.kb.approval_ui.excluded_indices.remove(&idx) {
            self.kb.approval_ui.excluded_indices.insert(idx);
        }
    }

    /// Toggles expanded unified diff preview for item `idx` inside the Batch KB Approval Card.
    pub fn kb_approval_toggle_item_expanded(
        &mut self,
        req_id: &str,
        idx: usize,
        initial_expanded: Option<usize>,
    ) {
        if self.kb.approval_ui.request_id.as_deref() != Some(req_id) {
            self.kb.approval_ui.request_id = Some(req_id.to_owned());
            self.kb.approval_ui.excluded_indices.clear();
            self.kb.approval_ui.expanded_indices.clear();
            if let Some(first) = initial_expanded {
                self.kb.approval_ui.expanded_indices.insert(first);
            }
        }
        if !self.kb.approval_ui.expanded_indices.remove(&idx) {
            self.kb.approval_ui.expanded_indices.insert(idx);
        }
    }

    /// Submits approval for a Batch KB Diff Approval Card, encoding any unchecked item indices into `reason`.
    pub fn kb_submit_batch_approval(&mut self, req_id: &str, is_batch: bool, total_count: usize) {
        let excluded: Vec<usize> =
            if is_batch && self.kb.approval_ui.request_id.as_deref() == Some(req_id) {
                self.kb
                    .approval_ui
                    .excluded_indices
                    .iter()
                    .copied()
                    .collect()
            } else {
                Vec::new()
            };
        if is_batch && total_count > 0 && excluded.len() >= total_count {
            self.show_toast("请至少勾选 1 项变更，或点击「拒绝」");
            return;
        }
        let reason = encode_kb_batch_approval_reason(&excluded);
        self.kb.approval_ui = Default::default();
        self.respond_pending_approval_with_reason(ProtoApprovalDecision::AllowOnce, reason);
    }

    pub fn kb_load_history_diff(&mut self, kb_id: KbId, snapshot_id: KbSnapshotId) {
        let Some(tab) = self.kb.focused_tab().filter(|t| t.kb_id == kb_id) else {
            return;
        };
        let host_id = tab.host_id.clone();
        let revision = tab.revision;
        let inspector = &mut self.kb.inspector;
        let closing = inspector.pending_diff.as_ref() == Some(&snapshot_id)
            || inspector
                .selected_snapshot_diff
                .as_ref()
                .is_some_and(|d| d.snapshot.id == snapshot_id);
        inspector.selected_snapshot_diff = None;
        inspector.pending_diff = None;
        if closing || !inspector.history.iter().any(|s| s.id == snapshot_id) {
            return;
        }
        inspector.pending_diff = Some(snapshot_id.clone());
        self.send_bridge(BridgeCommand::KbHistoryDiff {
            revision,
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
        let open_paths = self
            .kb
            .tabs
            .iter()
            .filter(|tab| {
                tab.kind == KbTabKind::Note && tab.host_id == host_id && tab.kb_id == kb_id
            })
            .map(|t| t.rel_path.clone())
            .collect();
        self.send_bridge(BridgeCommand::KbHistoryRestore {
            open_paths,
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
        let target = self
            .kb
            .focused_tab()
            .and_then(|tb| Some((tb.id.clone(), tb.editor.doc.heading_caret(heading_ordinal)?)));
        if let Some((tab_id, pos)) = target {
            let bid = pos.block_id;
            self.kb.remember_position(pane_idx);
            tx.scroll_key_to(block_row_key(pane_idx, &tab_id, bid), 16.0);
            if self
                .kb
                .focused_tab()
                .is_some_and(|t| t.editor.view_mode == ViewMode::Reading)
            {
                tx.focus("kb-workspace-root", false);
            } else {
                self.kb_editor_activate_block_at(pane_idx, &tab_id, bid, pos.utf8_offset, tx);
                tx.focus_when_shown(
                    super::editor::active_input_key(pane_idx, &tab_id, bid),
                    false,
                );
            }
        }
    }

    /// Keep the destination visible and make undo a single local operation.
    pub fn kb_reorder_heading(&mut self, ordinal: usize, up: bool, tx: &mut Tx) {
        let pane = self.kb.active_pane;
        let Some(tab) = self.kb.focused_tab().filter(|tab| {
            tab.editor.view_mode != ViewMode::Reading
                && tab.editor.outline_query.text.trim().is_empty()
                && tab.editor.active_edit.preedit().is_none()
                && tab
                    .editor
                    .active_table_cell
                    .as_ref()
                    .is_none_or(|c| c.edit.preedit().is_none())
        }) else {
            return;
        };
        let Some(&index) = tab.editor.doc.heading_indices().get(ordinal) else {
            return;
        };
        let origin = tab.editor.doc.blocks()[index].id;
        let id = tab.id.clone();
        self.kb_editor_flush_table_cell(&id);
        if self.kb_editor_sync_active_to_doc(&id) {
            self.kb_mark_tab_dirty(&id);
        }
        let Some(tab) = self.kb.tab_by_id_mut(&id) else {
            return;
        };
        let ed = &mut tab.editor;
        if ed
            .doc
            .heading_indices()
            .get(ordinal)
            .is_none_or(|&i| ed.doc.blocks()[i].id != origin)
        {
            return;
        }
        let Some(pos) = ed.doc.move_heading_section(ordinal, up) else {
            self.show_toast("无法移动，请检查同级章节和代码块的结束标记");
            return;
        };
        // A reparse may reuse the first block ID. Do not silently retarget
        // a scoped replacement. Dirty tracking trims affected folds.
        ed.outline_choice = None;
        ed.bump_structure();
        ed.load_active_block_internal(pos.block_id, pos.utf8_offset, pos.utf8_offset);
        ed.find.reset_targets();
        self.kb_mark_tab_dirty(&id);
        tx.scroll_key_to(block_row_key(pane, &id, pos.block_id), 16.);
        tx.focus_when_shown(
            super::editor::active_input_key(pane, &id, pos.block_id),
            false,
        );
        tx.instant();
    }

    // ------------------------------------------------------------------------
    // Search, Tag Filtering, Asset Chunk Loading & `⌘O` Quick Switcher
    // ------------------------------------------------------------------------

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
            let doc = &tb.editor.doc;
            let list: Vec<(EmbedKind, String)> = doc
                .embed_indices()
                .iter()
                .filter_map(|&i| match &doc.blocks()[i].kind {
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
                            reveal: None,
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
        let cached_sha256 = self
            .kb
            .asset_cache
            .get(&key)
            .filter(|a| a.image.as_ref().is_some_and(|img| img.error().is_none()))
            .map(|a| a.sha256.clone());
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
        self.kb.quick_switcher.trigger = tx.focused().map(str::to_owned);
        self.kb.quick_switcher.open = true;
        self.kb.quick_switcher.filter = Default::default();
        self.kb.quick_switcher.query.replace_text(String::new());
        self.kb.quick_switcher.query.focused = true;
        self.kb.quick_switcher.selected_idx = 0;
        tx.focus("kb_quick_switcher_input", false);
        self.kb_choose_search_scope(self.kb.quick_switcher.scope_all_kbs);
    }

    pub(super) fn kb_choose_search_scope(&mut self, all: bool) {
        self.kb.quick_switcher.scope_all_kbs = all;
        if all && self.live_mode {
            for kb in &self.kb.kbs {
                if self.kb.active_kb_id.as_ref() == Some(&kb.id) {
                    continue;
                }
                self.send_bridge(BridgeCommand::KbTypeList {
                    host_id: kb.host_id.clone(),
                    kb_id: kb.id.clone(),
                });
                self.send_bridge(BridgeCommand::KbViewList {
                    host_id: kb.host_id.clone(),
                    kb_id: kb.id.clone(),
                });
            }
        }
        self.kb_trigger_quick_switcher_search();
    }

    pub fn kb_close_quick_switcher(&mut self) {
        let qs = &mut self.kb.quick_switcher;
        qs.open = false;
        qs.filter = Default::default();
        qs.trigger = None;
        qs.due = None;
        qs.queued_open = None;
        qs.query.focused = false;
        qs.generation = qs.generation.wrapping_add(1);
        qs.pending_hosts.clear();
        qs.next_pages.clear();
        qs.results.clear();
    }

    pub(super) fn kb_schedule_search(&mut self, tx: &mut Tx) {
        if !self.live_mode
            || (self.kb.quick_switcher.query.text.trim().is_empty()
                && self.kb.quick_switcher.filter.field.is_none())
        {
            self.kb_trigger_quick_switcher_search();
            return;
        }
        self.kb_reset_search_results();
        let delay = Duration::from_millis(95);
        self.kb.quick_switcher.due = Some(Instant::now() + delay);
        tx.wake_after(delay);
    }

    fn kb_reset_search_results(&mut self) {
        let qs = &mut self.kb.quick_switcher;
        qs.due = None;
        qs.queued_open = None;
        qs.generation = qs.generation.wrapping_add(1);
        qs.selected_idx = 0;
        qs.results.clear();
        qs.next_pages.clear();
        qs.pending_hosts.clear();
        qs.failed_hosts.clear();
        qs.totals.clear();
    }

    pub fn kb_trigger_quick_switcher_search(&mut self) {
        self.kb_reset_search_results();
        let qs = &mut self.kb.quick_switcher;
        if !self.live_mode || !qs.open {
            return;
        }
        let text = qs.query.text.trim();
        let filter = qs.filter.condition();
        if qs.filter.field.is_some() && filter.is_none() {
            return;
        }
        let mut by_host: BTreeMap<HostId, Vec<KbId>> = BTreeMap::new();
        for kb in &self.kb.kbs {
            if qs.scope_all_kbs || self.kb.active_kb_id.as_ref().is_none_or(|id| id == &kb.id) {
                by_host
                    .entry(kb.host_id.clone())
                    .or_default()
                    .push(kb.id.clone());
            }
        }
        for (host_id, kb_ids) in by_host {
            qs.next_pages.insert(
                host_id,
                KbSearchParams {
                    kb_id: None,
                    kb_ids,
                    query: KbSearchQuery {
                        text: (!text.is_empty()).then(|| text.to_owned()),
                        match_all: Some(!qs.related),
                        filter: filter.clone(),
                        include_snippets: (text.is_empty() && filter.is_none()).then_some(false),
                        limit: Some(30),
                        ..KbSearchQuery::default()
                    },
                },
            );
        }
        self.kb_search_next_page();
    }

    /// Each host owns a separate cursor. Never replace the other hosts' pages
    /// or repeat their requests when only one of them still has results.
    pub fn kb_search_next_page(&mut self) {
        let qs = &mut self.kb.quick_switcher;
        if !qs.open || !qs.pending_hosts.is_empty() {
            return;
        }
        let generation = qs.generation;
        qs.failed_hosts.clear();
        qs.pending_hosts.extend(qs.next_pages.keys().cloned());
        for (host_id, params) in qs.next_pages.clone() {
            self.send_bridge(BridgeCommand::KbSearch {
                host_id,
                params,
                purpose: KbSearchPurpose::QuickSwitcher { generation },
            });
        }
    }

    // ------------------------------------------------------------------------
    // BridgeEvent & HostEvent Reducers
    // ------------------------------------------------------------------------

    /// Handles KB-specific `BridgeEvent`s pushed from `HostBridge`. Returns `true` if handled.
    pub fn kb_apply_bridge_event(&mut self, event: BridgeEvent) -> Option<BridgeEvent> {
        match event {
            BridgeEvent::KbLocalReady(local) => {
                self.kb.local = local;
                None
            }
            BridgeEvent::KbLocalWritten {
                seq,
                success,
                autosave,
            } => {
                let warned = self.kb.local.error.is_some();
                self.kb.local.acknowledge(seq, success, autosave);
                if !warned
                    && !self.kb.capture.open
                    && let Some(error) = self.kb.local.error
                {
                    self.show_toast(error);
                }
                self.kb_dispatch_capture();
                None
            }
            BridgeEvent::KbWorkspaceLoaded(prefs) => {
                self.kb.session.load(*prefs);
                None
            }
            BridgeEvent::KbWorkspaceSaved { seq, saved } => {
                self.kb_workspace_saved(seq, saved);
                None
            }
            BridgeEvent::KbPageLoaded { ticket, content } => {
                self.kb_page_loaded(ticket, content);
                None
            }
            BridgeEvent::KbListFailed { host_id, error } => {
                if self.local_host_id.as_ref() == Some(&host_id) {
                    self.kb.registry_error = Some(error.clone());
                }
                self.show_toast(format!("加载知识库失败：{error}"));
                None
            }
            BridgeEvent::KbListLoaded { host_id, kbs } => {
                if self.local_host_id.as_ref() == Some(&host_id) {
                    self.kb.registry_loaded = true;
                    self.kb.registry_error = None;
                }
                let resubscribe: Vec<_> = kbs
                    .iter()
                    .filter(|kb| {
                        self.kb
                            .caches
                            .get(&kb.id)
                            .is_some_and(|cache| cache.resubscribe)
                    })
                    .map(|kb| kb.id.clone())
                    .collect();
                self.store.set_host_kbs(&host_id, kbs.clone());
                self.kb.kbs.retain(|k| k.host_id != host_id);
                self.kb.kbs.extend(kbs);
                self.kb_check_receipts(&host_id);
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
                for kb_id in resubscribe {
                    self.kb_refresh_kb_contents(&kb_id);
                    for tab in &self.kb.tabs {
                        if tab.host_id == host_id
                            && tab.kb_id == kb_id
                            && tab.kind == KbTabKind::Note
                            && !tab.dirty
                            && tab.save_in_flight_seq.is_none()
                        {
                            self.send_bridge(BridgeCommand::KbNoteRead {
                                host_id: host_id.clone(),
                                kb_id: kb_id.clone(),
                                rel_path: Some(tab.rel_path.clone()),
                                note_key: None,
                                target_pane: 0,
                                open_in_new_tab: false,
                                reveal: None,
                                is_hot_reload: true,
                                is_embed_preview: false,
                            });
                        }
                    }
                }
                self.kb_rebuild_composer_kb_mentions();
                None
            }
            BridgeEvent::KbFolderPicked { purpose, path } => {
                match purpose {
                    KbFolderPickPurpose::ImportSource => {
                        self.kb.import_modal.source_path.replace_text(path);
                        self.kb_import_on_source_path_changed();
                    }
                    KbFolderPickPurpose::ImportTarget => {
                        self.kb.import_modal.target_root_path.replace_text(path);
                        self.kb.import_modal.error = None;
                    }
                    KbFolderPickPurpose::CreateLocation | KbFolderPickPurpose::RegisterExisting => {
                        self.kb.draft.create_path.replace_text(path.clone());
                        if purpose == KbFolderPickPurpose::RegisterExisting
                            && self.kb.draft.create_name.text.trim().is_empty()
                            && let Some(leaf) =
                                Path::new(&path).file_name().and_then(|s| s.to_str())
                        {
                            self.kb.draft.create_name.replace_text(leaf.to_owned());
                        }
                    }
                }
                None
            }
            BridgeEvent::KbImportCompleted { host_id, report } => {
                let kb = report.kb.clone();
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
                self.kb.import_modal.importing = false;
                self.kb.import_modal.error = None;
                self.kb.import_modal.imported_host_id = Some(host_id);
                self.kb.import_modal.report = Some(report);
                self.kb_rebuild_composer_kb_mentions();
                None
            }
            BridgeEvent::KbImportFailed { error } => {
                self.kb.import_modal.importing = false;
                self.kb.import_modal.error = Some(error);
                None
            }
            BridgeEvent::KbConfigured {
                host_id,
                kb_id,
                result,
            } => {
                let cache = self.kb.caches.get_mut(&kb_id)?;
                cache.settings_pending = cache.settings_pending.saturating_sub(1);
                match result {
                    Ok(summary) => {
                        if self
                            .kb
                            .kbs
                            .iter()
                            .any(|k| k.id == kb_id && k.host_id == host_id)
                        {
                            let _ = self.kb_apply_bridge_event(BridgeEvent::KbMutated {
                                host_id,
                                kb: *summary,
                                select_kb: false,
                                toast: String::new(),
                            });
                        }
                    }
                    Err(error) => {
                        let message = format!("设置未保存，{error}");
                        cache.settings_error = Some(message.clone());
                        self.kb.pending_exit = None;
                        if self.kb.active_kb_id.as_ref() == Some(&kb_id)
                            && let Some(kb) = self.kb.active_kb().cloned()
                        {
                            // Revert switches to what is actually in force on the host.
                            // Text remains editable and will retry on the next commit.
                            self.kb.draft.committed_name = kb.name.clone();
                            self.kb.draft.committed_desc = kb.description.clone();
                            if let Some(m) = kb.manifest.as_ref() {
                                let d = &mut self.kb.draft;
                                d.committed_daily_dir = m.daily_notes.dir.clone();
                                d.committed_daily_pattern = m.daily_notes.filename_pattern.clone();
                                d.committed_daily_template =
                                    m.daily_notes.template.clone().unwrap_or_default();
                                d.committed_inbox_dir = m.inbox.dir.clone();
                                d.committed_asset_dir = m.assets.dir.clone();
                            }
                            self.kb_load_settings_draft(&kb);
                        }
                        self.show_toast(message);
                    }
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
                    self.kb_switch_library(kb.id.clone());
                    self.kb.settings_open = false;
                } else if self.kb.active_kb_id.as_ref() == Some(&kb.id) {
                    self.kb_load_settings_draft(&kb);
                }
                if !toast.is_empty() {
                    self.show_toast(toast);
                }
                None
            }
            BridgeEvent::KbUnregistered {
                host_id,
                kb_id,
                deleted_files,
            } => {
                self.kb.session.forget_library(&kb_id);
                self.kb.kbs.retain(|k| k.id != kb_id);
                self.kb
                    .quick_switcher
                    .recent
                    .retain(|(_, id, _, _)| *id != kb_id);
                self.kb.last_tab_by_library.remove(&kb_id);
                self.kb.caches.remove(&kb_id);
                self.kb.evict_cached_assets_for_kb(&kb_id);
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
                    .filter(|t| t.kb_id == kb_id && !t.has_pending_changes())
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
                        self.kb_switch_library(next.id);
                    }
                }
                self.show_toast(if deleted_files {
                    "已移除知识库并删除本地文件"
                } else {
                    "已取消注册知识库（本地目录文件已完整保留）"
                });
                None
            }
            BridgeEvent::KbReindexed { kb_id, result } => {
                let cache = self.kb.caches.get_mut(&kb_id)?;
                cache.reindexing = false;
                match result {
                    Ok(result) => {
                        self.kb_refresh_kb_contents(&kb_id);
                        self.kb_refresh_visible_views(&kb_id);
                        self.show_toast(format!(
                            "已刷新知识库索引 · 用时 {} ms",
                            result.duration_ms
                        ));
                    }
                    Err(error) => self.show_toast(format!("刷新知识库索引失败：{error}")),
                }
                None
            }
            BridgeEvent::KbTreeFailed { kb_id, error } => {
                let cache = self.kb.caches.get_mut(&kb_id)?;
                cache.tree_error = Some(error.clone());
                self.show_toast(format!("无法读取笔记目录：{error}"));
                None
            }
            BridgeEvent::KbTreeLoaded {
                kb_id,
                root,
                total_notes,
            } => {
                let cache = self.kb.caches.entry(kb_id.clone()).or_default();
                let first_load = !cache.tree_loaded
                    && !cache.explicit_folders
                    && cache.expanded_folders.is_empty();
                cache.tree = root;
                if first_load {
                    cache.expansion_changed();
                } else {
                    cache.invalidate_tree_rows();
                }
                cache.total_notes = total_notes;
                cache.tree_loaded = true;
                cache.tree_error = None;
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
                reveal,
                is_hot_reload,
                is_embed_preview,
            } => {
                let detail = *note;
                if let Some(KbReveal::Passage {
                    note_key,
                    content_sha256,
                    ..
                }) = &reveal
                    && (detail.summary.note_key != *note_key
                        || detail.content_sha256 != *content_sha256
                        || !self
                            .kb
                            .kbs
                            .iter()
                            .any(|kb| kb.host_id == host_id && kb.id == kb_id))
                {
                    self.show_toast("原文已更新，请重新搜索并核对段落");
                    return None;
                }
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
                    // A dirty tab keeps its local buffer. Refresh only the
                    // remote side of an unresolved comparison.
                    for tab in &mut self.kb.tabs {
                        if tab.host_id == host_id
                            && tab.kb_id == kb_id
                            && tab.rel_path == detail.summary.rel_path
                            && let Some(conflict) = &mut tab.conflict
                            && detail.summary.revision >= conflict.notified_revision
                            && detail.summary.revision > conflict.detail.current_revision
                        {
                            conflict.detail.remote_note = detail.clone();
                            conflict.detail.current_revision = detail.summary.revision;
                            conflict.notified_revision = detail.summary.revision;
                        }
                    }
                    let matching_ids: Vec<String> = self
                        .kb
                        .tabs
                        .iter()
                        .filter(|tb| {
                            tb.host_id == host_id
                                && tb.kb_id == kb_id
                                && (tb.rel_path == detail.summary.rel_path
                                    || tb.note_key == detail.summary.note_key)
                                && !tb.has_pending_changes()
                                && tb.revision <= detail.summary.revision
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

                // Late reads from a previously selected library must not
                // move the keyboard focus back into that library.
                if self.kb.active_kb_id.as_ref() != Some(&kb_id) {
                    return None;
                }
                self.kb_mount_note_in_pane(host_id, kb_id, detail, target_pane, open_in_new_tab);
                if let Some(target) = reveal {
                    self.kb_reveal(self.kb.active_pane, target, false);
                }
                None
            }
            BridgeEvent::KbNoteCreateFailed {
                kb_id,
                rel_path,
                error,
            } => {
                if self
                    .kb
                    .template_apply_draft
                    .pending
                    .as_ref()
                    .is_some_and(|(kb, path)| *kb == kb_id && *path == rel_path)
                {
                    self.kb.template_apply_draft.pending = None;
                    self.kb.template_apply_draft.error = Some(error.clone());
                }
                if self
                    .kb
                    .pending_new_blank_note_rel
                    .as_ref()
                    .is_some_and(|(kb, path)| *kb == kb_id && *path == rel_path)
                {
                    self.kb.pending_new_blank_note_rel = None;
                }
                self.show_toast(error);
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
                if self
                    .kb
                    .template_apply_draft
                    .pending
                    .as_ref()
                    .is_some_and(|(kb, path)| *kb == kb_id && *path == created_rel)
                {
                    self.kb.template_apply_draft = Default::default();
                    if matches!(self.kb.manage_modal, Some(KbManageModal::ApplyTemplate)) {
                        self.kb.manage_modal = None;
                    }
                }
                let should_focus_title = self
                    .kb
                    .pending_new_blank_note_rel
                    .as_ref()
                    .is_some_and(|(k, r)| *k == kb_id && *r == created_rel);
                if should_focus_title {
                    self.kb.pending_new_blank_note_rel = None;
                }
                if self.kb.active_kb_id.as_ref() != Some(&kb_id) {
                    self.kb_refresh_kb_contents(&kb_id);
                    self.show_toast(format!("已在原知识库创建「{created_rel}」"));
                    return None;
                }
                self.kb_mount_note_in_pane(host_id, kb_id.clone(), detail, target_pane, true);
                if should_focus_title {
                    let p = self.kb.active_pane;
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
            BridgeEvent::KbCaptured {
                host_id,
                kb_id,
                token,
                probe,
                result,
            } => {
                self.kb_capture_finished(&host_id, &kb_id, &token, probe, result);
                None
            }
            BridgeEvent::KbNoteCopySaved {
                tab_id,
                request_seq,
                sent_raw,
                sent_properties,
                note,
            } => {
                let tab = self
                    .kb
                    .tab_by_id_mut(&tab_id)
                    .filter(|tab| tab.save_in_flight_seq == Some(request_seq))?;
                tab.save_in_flight_seq = None;
                tab.pending_copy = None;
                let host = tab.host_id.clone();
                let kb_id = tab.kb_id.clone();
                let copied_props = tab.pending_properties.iter().all(|(key, val)| {
                    sent_properties.as_ref().and_then(|p| p.get(key)) == Some(val)
                });
                let untouched = tab.editor.current_raw_markdown() == sent_raw
                    && tab.editor.active_edit.preedit().is_none()
                    && tab.editor.active_table_cell.is_none()
                    && copied_props
                    && !tab.has_property_draft();
                if tab.source_missing || tab.conflict.as_ref().is_some_and(|c| !c.current()) {
                    // The original moved or changed again. Never replace
                    // the editor with an outdated copy of the remote file.
                    tab.conflict = None;
                }
                if tab.conflict.is_none() {
                    // Rebind the failing tab only after the new file exists. A
                    // keystroke while creating the copy must update the copy.
                    let path = note.summary.rel_path.clone();
                    let close = tab.close_after_ack.take();
                    if let Some(patch) = sent_properties {
                        tab.pending_properties
                            .retain(|key, val| patch.get(key) != Some(val));
                    }
                    let newer = !untouched;
                    tab.editor.doc.sync_frontmatter(&note.raw_content);
                    tab.apply_saved_detail(*note, false);
                    tab.inline_title_edit.replace_text(tab.title.clone());
                    tab.dirty = newer;
                    tab.reconcile_autosave();
                    tab.save_after_ack = false;
                    self.kb_reveal_note_in_tree(&kb_id, &path);
                    self.kb_refresh_inspector_for_focused();
                    if newer {
                        self.kb_save_tab_now(&tab_id);
                    } else if let Some(pane) = close {
                        self.kb_close_tab(pane, &tab_id);
                    }
                    self.show_toast(format!("已另存为「{path}」，后续编辑保存在副本中"));
                } else if untouched && let Some(conflict) = tab.conflict.take() {
                    tab.pending_properties.clear();
                    tab.apply_saved_detail(conflict.detail.remote_note, true);
                    self.kb_mount_note_in_pane(
                        host,
                        kb_id.clone(),
                        *note,
                        self.kb.active_pane,
                        true,
                    );
                    self.show_toast("已另存冲突副本，原笔记保留远端内容");
                } else {
                    self.show_toast(format!(
                        "已另存为「{}」，后续输入仍在原标签页",
                        note.summary.title
                    ));
                }
                self.kb_refresh_kb_contents(&kb_id);
                None
            }
            BridgeEvent::KbNoteUpdated {
                kb_id,
                tab_id,
                note,
                sent_body,
                sent_properties,
                request_seq,
            } => {
                let tb = self
                    .kb
                    .tab_by_id_mut(&tab_id)
                    .filter(|t| t.kb_id == kb_id && t.save_in_flight_seq == Some(request_seq))?;
                tb.save_in_flight_seq = None;
                if let Some(sent) = sent_properties {
                    tb.pending_properties
                        .retain(|key, value| sent.get(key) != Some(value));
                }
                // Compare against what was sent, byte-for-byte. A trailing
                // Markdown hard break or a blank line is a real edit.
                let newer_body = !tb.editor.doc.body_matches(&sent_body)
                    || tb.editor.active_edit.preedit().is_some();
                let body_changed = note.body != sent_body;
                if !body_changed {
                    tb.editor.doc.sync_frontmatter(&note.raw_content);
                }
                let resave = std::mem::take(&mut tb.save_after_ack);
                let closing = tb.close_after_ack.take();
                tb.apply_saved_detail(*note, body_changed && !newer_body);
                tb.dirty = newer_body || !tb.pending_properties.is_empty();
                tb.reconcile_autosave();
                if tb.pending_rename.is_some() {
                    tb.close_after_ack = closing;
                    self.kb_continue_rename(&tab_id);
                } else if tb.dirty {
                    tb.close_after_ack = closing;
                    if resave {
                        self.kb_save_tab_now(&tab_id);
                    }
                } else if let Some(pane) = closing {
                    self.kb_close_tab(pane, &tab_id);
                }
                self.kb_comparison_save_finished(&tab_id, request_seq, true);
                self.kb_refresh_inspector_for_focused();
                None
            }
            BridgeEvent::KbNoteConflict {
                tab_id,
                conflict,
                request_seq,
            } => {
                let tb = self
                    .kb
                    .tab_by_id_mut(&tab_id)
                    .filter(|t| t.save_in_flight_seq == Some(request_seq))?;
                tb.save_in_flight_seq = None;
                tb.keep_conflict(*conflict);
                self.kb_comparison_save_finished(&tab_id, request_seq, false);
                self.show_toast("笔记有新版本，已保留本地修改");
                None
            }
            BridgeEvent::KbNoteSaveFailed {
                tab_id,
                request_seq,
                error,
            } => {
                let tb = self
                    .kb
                    .tab_by_id_mut(&tab_id)
                    .filter(|t| t.save_in_flight_seq == Some(request_seq))?;
                tb.save_in_flight_seq = None;
                tb.close_after_ack = None;
                tb.save_after_ack = false;
                tb.dirty = true;
                tb.autosave = None;
                tb.save_error = Some(error.clone());
                tb.cancel_pending_rename();
                self.kb_comparison_save_finished(&tab_id, request_seq, false);
                self.show_toast(format!("笔记未保存：{error}"));
                None
            }
            BridgeEvent::KbNoteRenameFailed {
                host_id,
                params,
                error,
            } => {
                for t in &mut self.kb.tabs {
                    if t.host_id == host_id
                        && t.kb_id == params.kb_id
                        && t.rel_path == params.from_rel_path
                        && t.pending_rename
                            .as_ref()
                            .is_some_and(|p| p.to == params.to_rel_path)
                    {
                        t.cancel_pending_rename();
                    }
                }
                self.kb.pending_exit = None;
                self.show_toast(if error.contains("already exists") {
                    format!(
                        "已有同名笔记「{}」，请换一个名称",
                        filename_stem_from_rel_path(&params.to_rel_path)
                    )
                } else {
                    format!("重命名失败：{error}")
                });
                None
            }
            BridgeEvent::KbNoteRenamed {
                host_id,
                kb_id,
                from_rel_path,
                result,
            } => {
                let res = *result;
                for (_, kid, path, title) in &mut self.kb.quick_switcher.recent {
                    if *kid == kb_id && *path == from_rel_path {
                        path.clone_from(&res.note.summary.rel_path);
                        title.clone_from(&res.note.summary.title);
                    }
                }
                // Update any open tabs pointing to the renamed note (match old path, new path,
                // or note_key in case `HostEvent::KbNoteChanged` arrived just before the RPC reply).
                let mut finish = Vec::new();
                for tb in &mut self.kb.tabs {
                    if tb.host_id == host_id
                        && tb.kb_id == kb_id
                        && (tb.rel_path == from_rel_path
                            || tb.rel_path == res.note.summary.rel_path
                            || tb.note_key == res.note.summary.note_key)
                    {
                        let content_changed = tb.content_sha256 != res.note.content_sha256;
                        let original_revision = tb.revision;
                        tb.pending_rename = None;
                        tb.apply_saved_detail(res.note.clone(), !tb.dirty && content_changed);
                        if tb.dirty && content_changed {
                            tb.keep_conflict(pigcode_protocol::kb::KbConflictDetail {
                                kb_id: kb_id.clone(),
                                note_key: tb.note_key.clone(),
                                rel_path: tb.rel_path.clone(),
                                expected_revision: original_revision,
                                current_revision: tb.revision,
                                remote_note: res.note.clone(),
                            });
                        } else if tb.dirty || tb.close_after_ack.is_some() {
                            finish.push((tb.id.clone(), tb.close_after_ack.take()));
                        }
                    }
                }
                for (id, close) in finish {
                    if let Some(pane) = close {
                        self.kb_close_tab(pane, &id);
                    } else {
                        self.kb_save_tab_now(&id);
                    }
                }
                if self
                    .kb
                    .focused_tab()
                    .is_some_and(|t| t.kb_id == kb_id && t.rel_path == res.note.summary.rel_path)
                {
                    self.kb_reveal_note_in_tree(&kb_id, &res.note.summary.rel_path);
                }
                // Hot-reload any clean open tabs whose backlinks were auto-refactored!
                for affected_path in &res.affected_paths {
                    let has_clean_tab =
                        self.kb.tabs.iter().any(|tb| {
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
                            reveal: None,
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
                self.kb.session.forget_note(&kb_id, &rel_path);
                self.kb
                    .quick_switcher
                    .recent
                    .retain(|(_, kid, path, _)| *kid != kb_id || *path != rel_path);
                self.kb.detach_deleted(&kb_id, &rel_path);
                self.kb_sync_focused_library();
                self.kb_refresh_inspector_for_focused();
                let cache = self.kb.caches.entry(kb_id.clone()).or_default();
                // Tag postings are offsets, so a deletion also changes
                // the meaning of every later index, even before refresh.
                let before = cache.note_summaries.len();
                cache
                    .note_summaries
                    .retain(|note| note.rel_path != rel_path);
                if cache.note_summaries.len() != before {
                    cache.tag_counts = super::left_pane::count_tags(&cache.note_summaries);
                }
                if !cache.trash.iter().any(|entry| entry.id == trash_item.id) {
                    cache.trash.insert(0, trash_item.clone());
                }
                self.kb_refresh_kb_contents(&kb_id);
                self.kb_deleted_notice(kb_id, &trash_item);
                None
            }
            BridgeEvent::KbNoteRestored {
                host_id,
                kb_id,
                result,
            } => {
                let res = *result;
                if let Some(note) = res.note {
                    self.kb.reconnect_restored(&host_id, &kb_id, &note);
                    if self.kb.active_kb_id.as_ref() == Some(&kb_id)
                        && self.kb.active_host_id.as_ref() == Some(&host_id)
                    {
                        let pane = self.kb.active_pane;
                        self.kb_mount_note_in_pane(host_id, kb_id.clone(), note, pane, true);
                    }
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
            BridgeEvent::KbHistoryLoaded {
                revision,
                kb_id,
                note_key,
                snapshots,
            } => {
                if self.kb.focused_tab().is_some_and(|tab| {
                    tab.kb_id == kb_id
                        && note_key.as_ref() == Some(&tab.note_key)
                        && tab.revision == revision
                }) {
                    let inspector = &mut self.kb.inspector;
                    inspector.history_loading = false;
                    inspector.history_failed = snapshots.is_err();
                    if let Ok(rows) = snapshots {
                        inspector.history = rows;
                    }
                }
                None
            }
            BridgeEvent::KbHistoryDiffLoaded {
                kb_id,
                revision,
                snapshot_id,
                diff,
            } => {
                if self
                    .kb
                    .focused_tab()
                    .is_some_and(|tab| tab.kb_id == kb_id && tab.revision == revision)
                    && self.kb.inspector.pending_diff.as_ref() == Some(&snapshot_id)
                {
                    let inspector = &mut self.kb.inspector;
                    inspector.pending_diff = None;
                    match diff {
                        Ok(data)
                            if data.snapshot.id == snapshot_id
                                && inspector.history.iter().any(|snap| snap.id == snapshot_id) =>
                        {
                            inspector.selected_snapshot_diff = Some(*data);
                        }
                        Err(err) => self.show_toast(format!("读取版本差异失败，{err}")),
                        _ => {}
                    }
                }
                None
            }
            BridgeEvent::KbHistoryRestored {
                host_id,
                kb_id,
                result,
            } => {
                if self
                    .kb
                    .kb_by_id(&kb_id)
                    .is_none_or(|kb| kb.host_id != host_id)
                {
                    return None;
                }
                // A restore can also move the file. The notification for
                // the new path may arrive after the restore response.
                if self.kb.focused_tab().is_some_and(|t| {
                    t.kb_id == kb_id
                        && (result.restored_paths.contains(&t.rel_path)
                            || self
                                .kb
                                .inspector
                                .selected_snapshot_diff
                                .as_ref()
                                .is_some_and(|d| {
                                    result.restored_paths.contains(&d.snapshot.rel_path)
                                }))
                }) {
                    self.kb.inspector.selected_snapshot_diff = None;
                    self.kb.inspector.pending_diff = None;
                }
                self.kb_refresh_kb_contents(&kb_id);
                self.kb_refresh_inspector_for_focused();
                let backup = if result.backup_batch_group_id.is_some() {
                    "，已备份回滚前的内容"
                } else {
                    ""
                };
                self.show_toast(format!("已恢复 {} 项{backup}", result.restored_count));
                None
            }
            BridgeEvent::KbAskReturned {
                host_id,
                ticket,
                result,
            } => {
                self.kb_ask_receive(host_id, ticket, result);
                None
            }
            BridgeEvent::KbSetupReturned {
                host_id,
                id,
                result,
            } => {
                self.kb_setup_receive(host_id, id, result);
                None
            }
            BridgeEvent::KbReviewReturned {
                host_id,
                ticket,
                result,
            } => {
                self.kb_review_receive(host_id, ticket, result);
                None
            }
            BridgeEvent::KbManualReturned {
                host_id,
                ticket,
                result,
            } => {
                self.kb_manual_receive(host_id, ticket, result);
                None
            }
            BridgeEvent::KbSearchLoaded {
                host_id,
                purpose,
                result,
            } => {
                match purpose {
                    KbSearchPurpose::KbIndexHydrate {
                        kb_id,
                        generation,
                        cursor,
                    } => {
                        self.kb_receive_index_page(host_id, kb_id, generation, cursor, result);
                    }
                    KbSearchPurpose::Mention { generation } => {
                        self.kb_receive_mentions(host_id, generation, result);
                    }
                    KbSearchPurpose::QuickSwitcher { generation } => {
                        let qs = &mut self.kb.quick_switcher;
                        if !qs.open
                            || qs.generation != generation
                            || !qs.pending_hosts.remove(&host_id)
                        {
                            return None;
                        }
                        let Ok(page) = result else {
                            qs.failed_hosts.insert(host_id);
                            super::quick_switcher::finish_queued_open(self);
                            return None;
                        };
                        qs.totals.insert(host_id.clone(), page.total_count);
                        if let Some(params) = qs.next_pages.get_mut(&host_id) {
                            if page.next_cursor.is_some() && page.next_cursor != params.query.cursor
                            {
                                params.query.cursor = page.next_cursor;
                            } else {
                                qs.next_pages.remove(&host_id);
                            }
                        }
                        let mut seen: HashSet<_> = qs
                            .results
                            .iter()
                            .map(|(host, h)| {
                                (host.clone(), h.kb_id.clone(), h.note.note_key.clone())
                            })
                            .collect();
                        for hit in page.hits {
                            if seen.insert((
                                host_id.clone(),
                                hit.kb_id.clone(),
                                hit.note.note_key.clone(),
                            )) {
                                qs.results.push((host_id.clone(), hit));
                            }
                        }
                        qs.results.sort_by(|a, b| {
                            a.1.via_graph()
                                .cmp(&b.1.via_graph())
                                .then_with(|| b.1.score.total_cmp(&a.1.score))
                                .then_with(|| b.1.note.updated_at.cmp(&a.1.note.updated_at))
                                .then_with(|| a.1.note.rel_path.cmp(&b.1.note.rel_path))
                                .then_with(|| a.0.cmp(&b.0))
                                .then_with(|| a.1.kb_id.cmp(&b.1.kb_id))
                        });
                        super::quick_switcher::finish_queued_open(self);
                    }
                    KbSearchPurpose::WikilinkCompletion {
                        pane_index,
                        generation,
                    } => {
                        if let Some(tb) = self.kb.pane_active_tab_mut(pane_index)
                            && tb.host_id == host_id
                            && tb.editor.wiki_search_gen == generation
                        {
                            tb.editor.live_wiki_hits = result.map(|r| r.hits).unwrap_or_default();
                        }
                    }
                }
                None
            }
            BridgeEvent::KbLinksLoaded {
                kb_id,
                note_key,
                backlinks,
                outlinks,
            } => {
                if !self
                    .kb
                    .focused_tab()
                    .is_some_and(|tab| tab.kb_id == kb_id && tab.note_key == note_key)
                {
                    return None;
                }
                self.kb.inspector.loaded_for_kb_id = Some(kb_id);
                self.kb.inspector.loaded_for_note_key = Some(note_key);
                self.kb.inspector.backlinks = backlinks;
                self.kb.inspector.outlinks = outlinks;
                None
            }
            BridgeEvent::KbTypesLoaded { kb_id, types } => {
                self.kb.caches.entry(kb_id).or_default().note_types = types;
                self.kb_rebuild_composer_kb_mentions();
                None
            }
            BridgeEvent::KbTypeMutated { kb_id, toast } => {
                self.kb_refresh_kb_contents(&kb_id);
                self.show_toast(toast);
                None
            }
            BridgeEvent::KbGraphLocalLoaded {
                kb_id,
                note_key,
                result,
            } => {
                if !self.kb.focused_tab().is_some_and(|tab| {
                    tab.kb_id == kb_id && note_key.as_ref() == Some(&tab.note_key)
                }) {
                    return None;
                }
                let res = match result {
                    Ok(res) => *res,
                    Err(err) => {
                        self.kb.inspector.local_graph.loading = false;
                        self.show_toast(format!("加载局部图谱失败：{err}"));
                        return None;
                    }
                };
                let size = self.kb.inspector.local_graph.canvas_size;
                let positions = compute_force_directed_layout(&res, size);
                self.kb.inspector.local_graph.result = Some(res);
                self.kb.inspector.local_graph.positions = positions;
                fit_graph_camera(&mut self.kb.inspector.local_graph);
                self.kb.inspector.local_graph.hovered_idx = None;
                self.kb.inspector.local_graph.dragged_idx = None;
                self.kb.inspector.local_graph.loading = false;
                None
            }
            BridgeEvent::KbTasksLoaded {
                tab_id,
                kb_id,
                generation,
                result,
            } => {
                self.kb_tasks_loaded(tab_id.as_deref(), &kb_id, generation, result);
                None
            }
            BridgeEvent::KbTaskSaved {
                tab_id,
                params,
                result,
            } => {
                self.kb_task_saved(&tab_id, params, result);
                None
            }
            BridgeEvent::KbGraphGlobalLoaded { tab_id, result } => {
                if let Some(tb) = self.kb.tab_by_id_mut(&tab_id)
                    && let Some(check) = tb.link_check.as_mut()
                {
                    check.finish(&tb.kb_id, result);
                    return None;
                }
                if let Some(tb) = self.kb.tab_by_id_mut(&tab_id)
                    && let Some(gs) = tb.graph.as_mut()
                {
                    let res = match result {
                        Ok(res) => *res,
                        Err(err) => {
                            gs.loading = false;
                            self.show_toast(format!("加载全局图谱失败：{err}"));
                            return None;
                        }
                    };
                    if gs.result.as_ref() == Some(&res) {
                        gs.loading = false;
                        return None;
                    }
                    let positions = compute_force_directed_layout(&res, gs.canvas_size);
                    gs.result = Some(res);
                    gs.positions = positions;
                    fit_graph_camera(gs);
                    gs.search_origin = None;
                    gs.update_matches();
                    gs.hovered_idx = None;
                    gs.dragged_idx = None;
                    gs.loading = false;
                }
                None
            }
            BridgeEvent::KbViewsLoaded { kb_id, views } => {
                self.kb.caches.entry(kb_id).or_default().views = views;
                None
            }
            BridgeEvent::KbBoardReturned(reply) => {
                self.kb_board_receive(*reply);
                None
            }
            BridgeEvent::KbViewQueried {
                tab_id,
                result,
                generation,
                cursor,
            } => {
                self.kb_receive_view_page(&tab_id, generation, cursor, result);
                None
            }
            BridgeEvent::KbViewSettingsSaved { tab_id, result } => {
                self.kb_view_settings_result(&tab_id, result);
                None
            }
            BridgeEvent::KbViewMutated {
                kb_id,
                slug,
                view,
                toast,
            } => {
                if let Some(view) = view {
                    let cache = self.kb.caches.entry(kb_id.clone()).or_default();
                    cache.views.retain(|v| v.slug != slug);
                    cache.views.push(*view);
                    if self.kb.active_kb_id.as_ref() == Some(&kb_id) {
                        self.kb.sidebar_views_open = true;
                        self.kb_open_data_view(Some(slug), self.kb.active_pane);
                    }
                    self.show_toast(toast);
                } else {
                    self.kb_forget_view(&kb_id, &slug);
                }
                self.kb_refresh_kb_contents(&kb_id);
                None
            }
            BridgeEvent::KbNotePropertiesPatched {
                tab_id,
                seq,
                result,
            } => {
                self.kb_view_patch_result(&tab_id, seq, result);
                None
            }
            BridgeEvent::KbDistillPreviewLoaded { request_id, draft } => {
                let modal = &mut self.kb.distill;
                if !modal.open || modal.request_id != Some(request_id) {
                    return None;
                }
                modal.request_id = None;
                modal.loading = false;
                match draft {
                    Ok(draft) => modal.apply_preview(*draft),
                    Err(err) => modal.error = Some(err),
                }
                None
            }
            BridgeEvent::KbDistillCommitted {
                request_id,
                host_id,
                kb_id,
                note,
            } => {
                let modal = &mut self.kb.distill;
                if !modal.open || modal.request_id != Some(request_id) {
                    if note.is_ok() {
                        self.kb_refresh_kb_contents(&kb_id);
                    }
                    return None;
                }
                modal.request_id = None;
                modal.committing = false;
                let detail = match note {
                    Ok(note) => *note,
                    Err(err) => {
                        modal.error = Some(err.clone());
                        self.show_toast(format!("沉淀到知识库失败：{err}"));
                        return None;
                    }
                };
                let title = detail.summary.title.clone();
                self.kb_close_distill_modal();
                self.kb.active_kb_id = Some(kb_id.clone());
                self.kb.active_host_id = Some(host_id.clone());
                self.nav = PrimaryNav::KnowledgeBase;
                let pane = self.kb.active_pane;
                self.kb_mount_note_in_pane(host_id, kb_id.clone(), detail, pane, true);
                self.kb_refresh_kb_contents(&kb_id);
                self.show_toast(format!("已沉淀到知识库并打开「{title}」"));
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
            BridgeEvent::KbImagesUploaded {
                kb_id,
                tab_id,
                paths,
                error,
            } => {
                self.kb_images_uploaded(&tab_id, &kb_id, paths, error);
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
                if !not_modified && let Some(raw_bytes) = bytes {
                    let img = self.attachment_image_cache.load(raw_bytes.to_vec());
                    self.kb.insert_cached_asset(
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
                if *kind == KbChangeKind::Updated
                    && kb.is_none()
                    && self
                        .kb
                        .kb_by_id(kb_id)
                        .is_some_and(|owner| &owner.host_id == host_id)
                {
                    self.send_bridge(BridgeCommand::KbBookmarksList {
                        host_id: host_id.clone(),
                        kb_id: kb_id.clone(),
                    });
                    return;
                }
                if *kind == KbChangeKind::Unregistered {
                    self.kb.kbs.retain(|k| &k.id != kb_id);
                    self.kb.caches.remove(kb_id);
                    self.kb.evict_cached_assets_for_kb(kb_id);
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
                if *kind == KbChangeKind::Updated && kb.is_some() {
                    self.kb_refresh_review_queue(host_id, kb_id);
                }
                self.kb_rebuild_composer_kb_mentions();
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
                self.kb_note_index_changed(kb_id, *kind != KbNoteChangeKind::Updated);
                // Both a rename and a history rollback can change the note path.
                if let Some(previous) = previous_rel_path {
                    for (host, id, path, title) in &mut self.kb.quick_switcher.recent {
                        if host == host_id && id == kb_id && path == previous {
                            path.clone_from(rel_path);
                            *title = filename_stem_from_rel_path(rel_path);
                        }
                    }
                }
                let mut need_hot_reload = false;
                for tb in &mut self.kb.tabs {
                    if tb.kb_id == *kb_id
                        && &tb.host_id == host_id
                        && let Some(list) = tb.tasks.as_deref_mut()
                    {
                        list.invalidate_undo(
                            rel_path,
                            previous_rel_path.as_deref(),
                            *revision,
                            *kind == KbNoteChangeKind::Deleted,
                        );
                    }
                    let matches_tab = tb.kb_id == *kb_id
                        && (tb.rel_path == *rel_path
                            || tb.note_key == *note_key
                            || previous_rel_path
                                .as_deref()
                                .is_some_and(|prev| tb.rel_path == prev));
                    if !matches_tab || tb.host_id != *host_id {
                        continue;
                    }
                    if tb
                        .pending_rename
                        .as_ref()
                        .is_some_and(|p| p.sent && p.to == *rel_path)
                    {
                        continue;
                    }
                    if *kind == KbNoteChangeKind::Deleted {
                        tb.source_missing = true;
                        tb.save_error = Some("原文件已被移走或删除，可以另存当前内容".into());
                        continue;
                    }
                    let moved = previous_rel_path.as_ref() == Some(&tb.rel_path)
                        && tb.rel_path != *rel_path;
                    if *revision > tb.revision || moved {
                        if !tb.dirty && !tb.has_property_draft() && tb.save_in_flight_seq.is_none()
                        {
                            tb.rel_path = rel_path.clone();
                            need_hot_reload = true;
                        } else if moved {
                            tb.source_missing = true;
                            tb.save_error = Some("原文件已改名，另存副本可保留当前修改".into());
                        } else if let Some(c) = &mut tb.conflict {
                            if *revision > c.notified_revision {
                                c.notified_revision = *revision;
                                need_hot_reload = true;
                            }
                        } else {
                            tb.save_error =
                                Some(format!("远端已更新到版本 {revision}，保存时可以查看差异"));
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
                        reveal: None,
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
                self.send_bridge(BridgeCommand::KbViewList {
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

    pub(super) fn kb_mount_note_in_pane(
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
        self.kb_reveal_note_in_tree(&kb_id, &rel_path);

        // Record in recent notes for `⌘O` Quick Switcher.
        self.kb
            .quick_switcher
            .recent
            .retain(|(_, kid, p, _)| !(kid == &kb_id && p == &rel_path));
        self.kb
            .quick_switcher
            .recent
            .insert(0, (host_id.clone(), kb_id.clone(), rel_path.clone(), title));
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
                && !tb.has_pending_changes()
                && (tb.source_missing || tb.revision <= detail.summary.revision)
            {
                let changed = tb.content_sha256 != detail.content_sha256;
                tb.apply_saved_detail(detail, changed);
            }
            self.kb.activate(pane_idx, &existing_tid);
            self.kb.active_pane = pane_idx;
            self.kb_ensure_tab_embeds_loaded(&existing_tid);
            self.kb_refresh_inspector_for_focused();
            return;
        }

        // Create new tab (or replace unpinned clean active tab when `!open_in_new_tab`? Keeping multi-tab opens clean tabs so users build tab bars effortlessly!).
        let _ = open_in_new_tab;
        let tab_id = format!("kbtab-{}", self.kb.next_tab_seq);
        self.kb.next_tab_seq = self.kb.next_tab_seq.saturating_add(1);
        let tab = KbTabState::from_detail(tab_id.clone(), host_id, kb_id, detail);
        self.kb.tabs.push(tab);
        self.kb.panes[pane_idx].tab_ids.push(tab_id.clone());
        self.kb.activate(pane_idx, &tab_id);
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
            KbNoteSummary, KbNoteType, KbOutlinkItem, KbProjectMount, KbSelectOption, KbSnapshotId,
            KbSnapshotSummary, KbTrashId, KbTrashItem, KbTrashItemKind,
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
            inbox_dir: None,
            manifest: None,
            note_count: 5,
            review_counts: Vec::new(),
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
            inbox_dir: None,
            manifest: None,
            note_count: 3,
            review_counts: Vec::new(),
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
Pigcode 知识库以本地可读 Markdown 目录为唯一事实源，采用 **Rust + Rune GPU** 原生行内 Live Preview 渲染引擎。正文远离多余的工具栏噪音，文件名即是唯一的笔记标题，支持 *斜体*、==关键高亮==、行内代码 `El::conceal` 以及无闪烁双链跳转。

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
                content_sha256: None,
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
                content_sha256: None,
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
                content_sha256: None,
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
                content_sha256: None,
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
                    content_sha256: None,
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
                content_sha256: None,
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
                    content_sha256: None,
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
                content_sha256: None,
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
                    content_sha256: None,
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
                content_sha256: None,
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
        cache.tag_counts = super::left_pane::count_tags(&cache.note_summaries);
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

        let mut tab1 = KbTabState::from_detail("kbtab-1".into(), local_hid, kb1_id, detail1);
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
                context_snippet: Some(
                    "由 [[adr/ADR-0001 知识库架构总览]] 引用；重命名笔记时自动重构全部引用路径。"
                        .into(),
                ),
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
        self.kb_rebuild_composer_kb_mentions();
    }

    /// Populates a deterministic showcase Global + Local Force-Directed Graph scene for GPU `--snap`.
    pub fn load_kb_graph_scene_fixture(&mut self) {
        self.load_kb_workspace_scene_fixture(false);
        let kb_id = self
            .kb
            .active_kb_id
            .clone()
            .unwrap_or_else(|| KbId("kb_01ARCH000000000000000001".into()));
        let host_id = self
            .kb
            .active_host_id
            .clone()
            .unwrap_or_else(|| HostId("host_local".into()));

        type GraphFixtureSpec = (
            &'static str,
            &'static str,
            Option<&'static str>,
            Option<&'static str>,
            &'static [&'static str],
            bool,
        );
        let specs: &[GraphFixtureSpec] = &[
            (
                "n0",
                "ADR-0001 知识库架构总览",
                Some("adr"),
                Some("adr"),
                &["架构/知识库"],
                false,
            ),
            (
                "n1",
                "并发与同步指南",
                Some("guide"),
                Some("guides"),
                &["架构/同步"],
                false,
            ),
            (
                "n2",
                "Rune Live Preview 引擎",
                Some("adr"),
                Some("adr"),
                &["渲染引擎"],
                false,
            ),
            (
                "n3",
                "SQLite 索引与检索架构",
                Some("adr"),
                Some("adr"),
                &["架构/知识库"],
                false,
            ),
            (
                "n4",
                "Noise E2E 盲转传输",
                Some("guide"),
                Some("guides"),
                &["安全"],
                false,
            ),
            (
                "n5",
                "Agent MCP 权限审批",
                Some("adr"),
                Some("adr"),
                &["Agent"],
                false,
            ),
            (
                "n6",
                "批量变更集 Diff 规范",
                Some("adr"),
                Some("adr"),
                &["Agent"],
                false,
            ),
            (
                "n7",
                "YAML 强类型笔记类型",
                Some("guide"),
                Some("guides"),
                &["数据结构"],
                false,
            ),
            (
                "n8",
                "声明式三态数据视图",
                Some("guide"),
                Some("guides"),
                &["数据结构"],
                false,
            ),
            (
                "n9",
                "力导向关系图谱设计",
                Some("adr"),
                Some("adr"),
                &["渲染引擎"],
                false,
            ),
            (
                "n10",
                "版本快照 zstd 压缩",
                Some("guide"),
                Some("guides"),
                &["存储"],
                false,
            ),
            (
                "n11",
                "回收站与软删除契约",
                Some("guide"),
                Some("guides"),
                &["存储"],
                false,
            ),
            ("n12", "临时收件箱草稿", None, Some("inbox"), &[], false),
            (
                "n13",
                "每日日记模板规范",
                Some("guide"),
                Some("daily"),
                &["模板"],
                false,
            ),
            (
                "n14",
                "手机端离线草稿队列",
                Some("guide"),
                Some("guides"),
                &["移动端"],
                false,
            ),
            (
                "n15",
                "资源文件分块缓存",
                Some("adr"),
                Some("adr"),
                &["存储"],
                false,
            ),
            (
                "n16",
                "会话一键沉淀溯源",
                Some("adr"),
                Some("adr"),
                &["Agent"],
                false,
            ),
            (
                "n17",
                "双链重命名自动重构",
                Some("guide"),
                Some("guides"),
                &["架构/同步"],
                false,
            ),
            (
                "n18",
                "大纲标题章节重排",
                Some("guide"),
                Some("guides"),
                &["渲染引擎"],
                false,
            ),
            (
                "n19",
                "快捷键与命令面板",
                Some("guide"),
                Some("guides"),
                &["体验"],
                false,
            ),
            (
                "n20",
                "Obsidian 单向迁移器",
                Some("adr"),
                Some("adr"),
                &["迁移"],
                false,
            ),
            ("n21", "关系图谱规划", None, Some("roadmap"), &[], true),
            ("n22", "语义向量检索扩展", None, Some("roadmap"), &[], true),
            (
                "n23",
                "多主机远程同步排障",
                Some("guide"),
                Some("ops"),
                &["运维"],
                false,
            ),
            (
                "n24",
                "性能压测 10k 笔记基线",
                Some("adr"),
                Some("adr"),
                &["性能"],
                false,
            ),
            (
                "n25",
                "中文 IME 预编辑防护",
                Some("guide"),
                Some("guides"),
                &["渲染引擎"],
                false,
            ),
            (
                "n26",
                "桌面端无框发丝线规范",
                Some("guide"),
                Some("guides"),
                &["体验"],
                false,
            ),
            (
                "n27",
                "跨知识库多标签协作",
                Some("guide"),
                Some("guides"),
                &["体验"],
                false,
            ),
        ];

        let raw_edges: &[(usize, usize)] = &[
            (0, 1),
            (0, 2),
            (0, 3),
            (0, 5),
            (0, 7),
            (0, 9),
            (0, 12),
            (0, 21),
            (1, 3),
            (1, 4),
            (1, 10),
            (1, 11),
            (1, 14),
            (1, 17),
            (2, 9),
            (2, 18),
            (2, 19),
            (2, 24),
            (2, 25),
            (2, 26),
            (3, 7),
            (3, 8),
            (3, 15),
            (3, 22),
            (3, 24),
            (5, 6),
            (5, 10),
            (5, 16),
            (5, 17),
            (6, 10),
            (6, 11),
            (6, 16),
            (7, 8),
            (7, 13),
            (7, 20),
            (8, 9),
            (8, 24),
            (9, 21),
            (9, 24),
            (10, 11),
            (10, 17),
            (12, 13),
            (12, 16),
            (14, 4),
            (14, 15),
            (15, 20),
            (16, 19),
            (18, 25),
            (19, 26),
            (19, 27),
            (20, 3),
            (23, 4),
            (23, 1),
            (26, 27),
        ];

        let mut degrees = vec![0u32; specs.len()];
        let edges: Vec<KbGraphEdge> = raw_edges
            .iter()
            .map(|&(a, b)| {
                degrees[a] += 1;
                degrees[b] += 1;
                KbGraphEdge {
                    source: specs[a].0.into(),
                    target: specs[b].0.into(),
                    kind: KbLinkKind::Wikilink,
                    weight: 1,
                }
            })
            .collect();

        let nodes: Vec<KbGraphNode> = specs
            .iter()
            .enumerate()
            .map(|(i, &(id, lbl, nt, folder, tags, ghost))| KbGraphNode {
                id: id.into(),
                note_key: (!ghost).then(|| format!("nt_graph_{i}")),
                rel_path: (!ghost).then(|| {
                    if let Some(f) = folder {
                        format!("{f}/{lbl}.md")
                    } else {
                        format!("{lbl}.md")
                    }
                }),
                label: lbl.into(),
                note_type: nt.map(str::to_owned),
                folder: folder.map(str::to_owned),
                tags: tags.iter().map(|s| (*s).to_owned()).collect(),
                is_ghost: ghost,
                degree: degrees[i],
                cluster_id: folder.map(str::to_owned),
            })
            .collect();

        let global_res = KbGraphResult {
            kb_id: kb_id.clone(),
            center_node_id: Some("n0".into()),
            nodes: nodes.clone(),
            edges: edges.clone(),
            clusters: vec![
                KbGraphCluster {
                    id: "adr".into(),
                    label: "ADR".into(),
                    node_count: 10,
                    color: None,
                },
                KbGraphCluster {
                    id: "guides".into(),
                    label: "指南".into(),
                    node_count: 13,
                    color: None,
                },
            ],
            truncated: false,
        };

        let canvas_size = [1044.0, 741.0];
        let positions = compute_force_directed_layout(&global_res, canvas_size);

        let mut gtab =
            KbTabState::new_global_graph("kbtab-graph".into(), host_id, kb_id, "工程架构知识库");
        let mut graph_state = KbGraphCanvasState {
            result: Some(global_res),
            positions,
            canvas_size,
            hovered_idx: Some(0),
            filter_popover_open: std::env::var("PIGCODE_KB_GRAPH_FILTER").as_deref() == Ok("1"),
            loading: false,
            ..KbGraphCanvasState::default()
        };
        fit_graph_camera(&mut graph_state);
        gtab.graph = Some(graph_state);
        self.kb.tabs.push(gtab);
        self.kb.panes[0].tab_ids.push("kbtab-graph".into());
        self.kb.panes[0].active_tab_id = Some("kbtab-graph".into());
        self.kb.inspector.open = false;
    }

    /// Populates a deterministic showcase 3-Layout Data View scene (`Table` / `Card` / `Board`) for GPU `--snap`.
    pub fn load_kb_dataview_scene_fixture(&mut self, layout: KbViewLayout) {
        let layout = match std::env::var("PIGCODE_KB_DATAVIEW_LAYOUT").as_deref() {
            Ok("card") => KbViewLayout::Card,
            Ok("board") => KbViewLayout::Board,
            Ok("table") => KbViewLayout::Table,
            _ => layout,
        };
        self.load_kb_workspace_scene_fixture(false);
        let kb_id = self
            .kb
            .active_kb_id
            .clone()
            .unwrap_or_else(|| KbId("kb_01ARCH000000000000000001".into()));
        let host_id = self
            .kb
            .active_host_id
            .clone()
            .unwrap_or_else(|| HostId("host_local".into()));

        let view = KbDataView {
            schema_version: KB_SCHEMA_VERSION,
            slug: "arch-decisions".into(),
            name: "架构决策与指南视图".into(),
            layout,
            source: KbViewSource {
                note_types: vec!["adr".into()],
                folder_prefix: None,
                tags: Vec::new(),
            },
            filter: None,
            sort: vec![KbSortRule {
                field: "$updated_at".into(),
                dir: KbSortDirection::Desc,
            }],
            group_by: Some("status".into()),
            columns: vec![
                "$title".into(),
                "status".into(),
                "owner".into(),
                "tags".into(),
                "$updated_at".into(),
            ],
        };

        if let Some(cache) = self.kb.caches.get_mut(&kb_id) {
            cache.views = vec![view.clone()];
        }
        self.kb.sidebar_views_open = true;

        type DvFixtureRow = (
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            &'static str,
            &'static [&'static str],
            &'static str,
        );
        let sample_rows_spec: &[DvFixtureRow] = &[
            (
                "adr/ADR-0001 知识库架构总览.md",
                "ADR-0001 知识库架构总览",
                "accepted",
                "核心架构组",
                "adr",
                &["架构/知识库", "渲染引擎"],
                "2026-12-08T09:15:00Z",
            ),
            (
                "adr/ADR-0002 原生行内 Live Preview 渲染策略.md",
                "ADR-0002 原生行内 Live Preview 渲染策略",
                "accepted",
                "Rune 引擎组",
                "adr",
                &["渲染引擎", "性能"],
                "2026-12-07T21:40:00Z",
            ),
            (
                "adr/ADR-0003 乐观并发冲突检测与三路合并.md",
                "ADR-0003 乐观并发冲突检测与三路合并",
                "accepted",
                "同步内核组",
                "adr",
                &["架构/同步"],
                "2026-12-07T18:20:00Z",
            ),
            (
                "adr/ADR-0004 力导向图谱空间网格加速方案.md",
                "ADR-0004 力导向图谱空间网格加速方案",
                "proposed",
                "图形渲染组",
                "adr",
                &["图谱", "性能"],
                "2026-12-08T10:05:00Z",
            ),
            (
                "adr/ADR-0005 Agent 批量 Diff 审批与整组回滚.md",
                "ADR-0005 Agent 批量 Diff 审批与整组回滚",
                "proposed",
                "Agent 平台组",
                "adr",
                &["Agent", "安全"],
                "2026-12-08T10:12:00Z",
            ),
            (
                "adr/ADR-0006 声明式三态数据视图查询引擎.md",
                "ADR-0006 声明式三态数据视图查询引擎",
                "accepted",
                "核心架构组",
                "adr",
                &["数据结构"],
                "2026-12-07T22:10:00Z",
            ),
            (
                "adr/ADR-0007 语义向量混合检索接口预留.md",
                "ADR-0007 语义向量混合检索接口预留",
                "proposed",
                "检索引擎组",
                "adr",
                &["检索"],
                "2026-12-06T16:30:00Z",
            ),
            (
                "adr/ADR-0000 旧版 Electron 知识库原型归档.md",
                "ADR-0000 旧版 Electron 知识库原型归档",
                "deprecated",
                "核心架构组",
                "adr",
                &["历史归档"],
                "2026-11-18T11:00:00Z",
            ),
        ];

        let rows: Vec<KbViewRow> = sample_rows_spec
            .iter()
            .enumerate()
            .map(|(i, &(rel, title, status, owner, nt, tags, updated))| {
                let mut values = BTreeMap::new();
                values.insert("$title".into(), Value::String(title.into()));
                values.insert("status".into(), Value::String(status.into()));
                values.insert("owner".into(), Value::String(owner.into()));
                values.insert(
                    "tags".into(),
                    Value::Array(tags.iter().map(|s| Value::String((*s).into())).collect()),
                );
                values.insert("$updated_at".into(), Value::String(updated.into()));
                KbViewRow {
                    note: KbNoteSummary {
                        content_sha256: None,
                        note_key: format!("nt_dv_{i}"),
                        note_id: Some(format!("nt_dv_{i}")),
                        rel_path: rel.into(),
                        folder: "adr".into(),
                        title: title.into(),
                        note_type: Some(nt.into()),
                        aliases: Vec::new(),
                        tags: tags.iter().map(|s| (*s).to_owned()).collect(),
                        revision: (i as u64) + 1,
                        byte_size: 1240,
                        word_count: 260,
                        backlink_count: 2,
                        outlink_count: 3,
                        has_frontmatter: true,
                        created_at: "2026-12-01T09:00:00Z".into(),
                        updated_at: updated.into(),
                    },
                    values,
                    diagnostics: Vec::new(),
                }
            })
            .collect();

        let group_defs = [
            ("proposed", "提议中"),
            ("accepted", "已采纳"),
            ("deprecated", "已废弃"),
        ];
        let groups: Vec<KbViewGroup> = group_defs
            .iter()
            .map(|&(k, lbl)| {
                let g_rows: Vec<KbViewRow> = rows
                    .iter()
                    .filter(|r| r.values.get("status").and_then(Value::as_str) == Some(k))
                    .cloned()
                    .collect();
                KbViewGroup {
                    key: Some(k.into()),
                    label: lbl.into(),
                    total_count: g_rows.len() as u64,
                    rows: g_rows,
                }
            })
            .collect();

        let result = KbViewQueryResult {
            view: Some(view.clone()),
            columns: view.columns.clone(),
            total_count: rows.len() as u64,
            rows,
            groups,
            next_cursor: None,
        };

        let mut dv_tab = KbTabState::new_data_view(
            "kbtab-dataview".into(),
            host_id,
            kb_id,
            Some(view.slug.clone()),
            view.clone(),
        );
        dv_tab.data_view = Some(KbDataViewTabState {
            board: Default::default(),
            query_generation: 0,
            query_error: None,
            saved_definition: view.clone(),
            saving_definition: false,
            definition_error: None,
            view,
            result: Some(result),
            loading: false,
            filter_popover_open: false,
            confirming_deletion: false,
            sort_popover_open: false,
            filter_text: rune::TextEdit::default(),
            editing_cell: None,
            patches: Default::default(),
            refresh_after_edit: false,
            select_popover: None,
            board_move_menu: None,
            board_drag: None,
        });
        self.kb.tabs.push(dv_tab);
        self.kb.panes[0].tab_ids.push("kbtab-dataview".into());
        self.kb.panes[0].active_tab_id = Some("kbtab-dataview".into());
        self.kb.inspector.open = false;
    }

    /// Populates a deterministic Home thread with a live Batch KB Diff Approval Card (`kb_propose_batch`)
    /// + staged Composer `@note:` chip for `kb_approval_diff_light.png`.
    pub fn load_kb_approval_diff_scene_fixture(&mut self) {
        use pigcode_protocol::{
            ApprovalPayload, HostEvent, HostId, RequestId, RunId, ThreadEvent, ThreadEventPayload,
            ThreadId, ThreadStatus,
        };
        use serde_json::json;

        self.settings.kb_enabled = true;
        self.nav = PrimaryNav::Home;
        self.workbench.open = false;
        self.terminal_drawer_open = false;
        self.sidebar_open = true;

        let scope = "th_kb_approval";
        let tid = ThreadId(scope.into());
        let rid = RunId("run_kb_batch_1".into());
        let host_id_str = if self.selected_host_id.is_empty() {
            "host_local".to_owned()
        } else {
            self.selected_host_id.clone()
        };
        let host_id = HostId(host_id_str.clone());
        let mut seq = 0u64;
        let mut push = |ts: &str, payload: ThreadEventPayload| {
            seq += 1;
            self.store.apply_event_for_host(
                &host_id,
                HostEvent::ThreadEvent {
                    event: ThreadEvent {
                        seq,
                        thread_id: tid.clone(),
                        run_id: Some(rid.clone()),
                        created_at: ts.into(),
                        payload,
                    },
                },
            );
        };

        push(
            "2026-12-08T10:15:00Z",
            ThreadEventPayload::MessageUser {
                text: "[知识库引用: @note:ADR-0001 知识库架构总览 (kbId=kb_01ARCH, relPath=adr/ADR-0001 知识库架构总览.md)] 请整理本次 Slice 5/6 图谱与审批设计并更新知识库。".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        );
        push(
            "2026-12-08T10:15:01Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: Some("claude".into()),
                model_id: Some("claude-sonnet-4-5".into()),
            },
        );
        push(
            "2026-12-08T10:15:05Z",
            ThreadEventPayload::MessageAssistant {
                text: "我已检索「工程架构知识库」中的现有 ADR 与同步指南，并准备了一个包含 3 项操作的原子变更集（新建图谱架构 ADR、补充同步指南双链、归档过时草稿）。请审阅下方逐篇差异，可勾选剔除任意单项后再批准写入。".into(),
                parent_tool_use_id: None,
            },
        );

        let batch_input = json!({
            "kind": "kb_batch_diff",
            "tool": "kb_propose_batch",
            "kbId": "kb_01ARCH000000000000000001",
            "kbName": "工程架构知识库",
            "effectivePolicy": "approval_write",
            "summary": "批量更新「工程架构知识库」（3 项变更）",
            "highRisk": true,
            "highRiskReasons": ["delete_note"],
            "allowPartialExclusion": true,
            "items": [
                {
                    "index": 0,
                    "op": "create_note",
                    "relPath": "adr/ADR-0005 关系图谱与数据视图渲染规范.md",
                    "diff": "--- /dev/null\n+++ adr/ADR-0005 关系图谱与数据视图渲染规范.md\n@@ -0,0 +1,8 @@\n+---\n+type: adr\n+status: accepted\n+owner: 核心架构组\n+---\n+全局关系图谱采用空间哈希网格加速 Fruchterman-Reingold 力导向布局，支持 500+ 节点 60fps 交互。\n+\n+关联参考：[[adr/ADR-0001 知识库架构总览]] 与 [[guides/并发与同步指南]]。",
                    "addedLines": 8,
                    "removedLines": 0,
                    "highRisk": false
                },
                {
                    "index": 1,
                    "op": "update_note",
                    "relPath": "guides/并发与同步指南.md",
                    "diff": "--- guides/并发与同步指南.md (rev.2)\n+++ guides/并发与同步指南.md\n@@ -4,3 +4,5 @@\n ## 乐观并发与自动重构\n \n 由 [[adr/ADR-0001 知识库架构总览|ADR-0001 知识库架构总览]] 引用；重命名笔记时，主机事务先打批组快照再重写全部引用路径。\n+\n+批量 Agent 变更集详见 [[adr/ADR-0005 关系图谱与数据视图渲染规范]]，写入前均自动创建 batchGroupId 快照。",
                    "addedLines": 2,
                    "removedLines": 0,
                    "highRisk": false
                },
                {
                    "index": 2,
                    "op": "delete_note",
                    "relPath": "inbox/旧版图谱草稿备忘.md",
                    "diff": "--- inbox/旧版图谱草稿备忘.md (rev.1)\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-临时图谱调研草稿（已由 ADR-0005 替代）。\n-待清理。",
                    "addedLines": 0,
                    "removedLines": 2,
                    "highRisk": true,
                    "diagnostics": [
                        {
                            "fieldKey": "trash",
                            "kind": "info",
                            "message": "移入回收站（30 天内可随时恢复，不会物理硬删）"
                        }
                    ]
                }
            ]
        });

        push(
            "2026-12-08T10:15:06Z",
            ThreadEventPayload::ApprovalRequested {
                request_id: RequestId("req_kb_batch_01".into()),
                approval: ApprovalPayload {
                    tool_name: "kb_propose_batch".into(),
                    summary: Some("批量更新「工程架构知识库」（3 项变更）".into()),
                    command: None,
                    input: Some(batch_input),
                    risk_level: Some("high".into()),
                    allows_session_grant: false,
                },
            },
        );

        self.live_mode = true;
        self.threads.retain(|t| t.id != scope);
        self.threads.insert(
            0,
            crate::state::ThreadDisplay {
                id: scope.into(),
                project_id: "proj_pigcode".into(),
                host_id: host_id_str,
                title: "整理 Slice 5/6 知识库 ADR 与审批流".into(),
                subtitle: "等待审批知识库批量变更（3 项）".into(),
                time_label: "刚刚".into(),
                agent_id: "claude".into(),
                instance_id: Some("claude".into()),
                agent_name: "Claude Code".into(),
                worktree_id: None,
                worktree_branch: Some("feat/knowledge-base".into()),
                status: ThreadStatus::WaitingApproval,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 0,
            },
        );
        self.home_view = crate::state::HomeView::Thread(scope.into());
        self.composer.pending_kb_mentions = vec![KbMentionRef {
            anchor: None,
            host_id: self.selected_host_id.clone(),
            note_key: None,
            content_sha256: None,
            id: "note:kb_01ARCH:adr/ADR-0001 知识库架构总览.md".into(),
            kind: KbMentionKind::Note,
            kb_id: "kb_01ARCH000000000000000001".into(),
            kb_name: "工程架构知识库".into(),
            target: "adr/ADR-0001 知识库架构总览.md".into(),
            display_label: "ADR-0001 知识库架构总览".into(),
            description: "工程架构知识库 · adr/ADR-0001 知识库架构总览.md".into(),
        }];
        self.composer.wrapped = true;
        self.transcript_stick_bottom = true;
        if std::env::var("PIGCODE_KB_OPEN_DISTILL").as_deref() == Ok("1") {
            let kb_id = KbId("kb_01ARCH000000000000000001".into());
            self.kb.kbs.push(KbSummary {
                id: kb_id.clone(),
                host_id: host_id.clone(),
                name: "工程架构知识库".into(),
                root_path: None,
                description: String::new(),
                global_enabled: true,
                default_agent_policy: KbAgentPolicy::ApprovalWrite,
                trash_retention_days: 30,
                has_meta_layer: true,
                inbox_dir: None,
                manifest: None,
                note_count: 8,
                review_counts: Vec::new(),
                mounted_projects: Vec::new(),
                created_at: "2026-12-01T00:00:00Z".into(),
                updated_at: "2026-12-08T00:00:00Z".into(),
            });
            self.kb.active_kb_id = Some(kb_id.clone());
            let long_body = (1..=26)
                .map(|i| format!("{i}. 第 {i} 条沉淀验证要点：空间哈希力导向图谱、三态数据视图与单卡批量 Diff 审批闭环。"))
                .collect::<Vec<_>>()
                .join("\n");
            self.kb_open_distill_modal(tid, Some(rid), long_body);
        }
    }

    /// Populates a deterministic showcase 「导入外部知识库」 modal scene (Form or Completion Report)
    /// for headless Light/Dark GPU `--snap` inspection.
    pub fn load_kb_import_scene_fixture(&mut self, report_mode: bool) {
        let report_mode =
            report_mode || std::env::var("PIGCODE_KB_IMPORT_REPORT").as_deref() == Ok("1");
        self.load_kb_workspace_scene_fixture(false);
        self.kb_open_import_modal();
        self.kb.import_modal.source_kind = KbImportSourceKind::ObsidianVault;
        self.kb
            .import_modal
            .source_path
            .replace_text("/Users/demo/Documents/Obsidian-Arch-Vault");
        self.kb
            .import_modal
            .target_name
            .replace_text("Obsidian 架构迁移库");
        self.kb.import_modal.target_name_dirty = true;
        self.kb.import_modal.default_agent_policy = KbAgentPolicy::ReadOnly;
        if report_mode {
            let host_id = self
                .kb
                .active_host_id
                .clone()
                .unwrap_or_else(|| HostId("host_local".into()));
            let imported_kb = KbSummary {
                id: KbId("kb_01IMPORT000000000000001".into()),
                host_id: host_id.clone(),
                name: "Obsidian 架构迁移库".into(),
                root_path: Some("/Users/demo/.pigcode/kbs/obsidian-arch-vault".into()),
                description: String::new(),
                global_enabled: false,
                default_agent_policy: KbAgentPolicy::ReadOnly,
                trash_retention_days: KB_DEFAULT_TRASH_RETENTION_DAYS,
                has_meta_layer: true,
                inbox_dir: None,
                manifest: None,
                note_count: 128,
                review_counts: Vec::new(),
                mounted_projects: Vec::new(),
                created_at: "2026-12-08T13:20:00Z".into(),
                updated_at: "2026-12-08T13:20:00Z".into(),
            };
            self.kb.import_modal.imported_host_id = Some(host_id);
            self.kb.import_modal.report = Some(KbImportReport {
                kb: imported_kb,
                notes_imported: 128,
                assets_imported: 24,
                links_rewritten: 37,
                warnings: vec![
                    "已跳过 Obsidian 私有配置目录 .obsidian/（仅只读解析附件路径配置）".into(),
                    "已跳过暂不支持的私有白板文件：architecture/overview.canvas".into(),
                    "已跳过符号链接以防目录逃逸：external/linked-docs".into(),
                ],
            });
        }
    }
}

/// Produces a strict ASCII slug guaranteed to satisfy `pigcode_kb::validate_slug`
/// (`[a-z0-9_-]{1,128}`, starting with ASCII alphanumeric or `_`). Pure-Chinese or
/// symbol-only inputs safely fall back to `<fallback>-<timestamp>-<hash>`.
pub(crate) fn slugify_kb_ascii_slug(raw: &str, fallback: &str) -> String {
    use std::hash::{Hash, Hasher};

    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' {
            out.push('_');
            prev_dash = false;
        } else if (ch == '-' || ch.is_whitespace()) && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let cleaned = out.trim_matches('-');
    let valid_lead = cleaned
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !cleaned.is_empty() && valid_lead {
        let end = cleaned.len().min(64);
        return cleaned[..end].trim_end_matches('-').to_owned();
    }
    let safe_fb: String = fallback
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let prefix = if safe_fb.is_empty() {
        "item".to_owned()
    } else {
        safe_fb
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut hasher);
    let h = hasher.finish() & 0xFFFF;
    format!("{prefix}-{}-{h:04x}", chrono::Utc::now().timestamp_millis())
}

/// Sanitizes a human note title into a Chinese-friendly POSIX filename stem (no `/`, `\`, or control chars).
fn sanitize_kb_filename_stem(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '-' || ch == '_' || ch.is_whitespace() {
            if !prev_dash && !out.is_empty() {
                out.push('-');
                prev_dash = true;
            }
        } else if !ch.is_control() && ch != '/' && ch != '\\' && ch != ':' {
            out.push(ch);
            prev_dash = false;
        }
    }
    let cleaned = out.trim_matches(['-', '.']).to_owned();
    if cleaned.is_empty() {
        format!("{fallback}-{}", chrono::Local::now().format("%H%M%S"))
    } else {
        cleaned
    }
}
