//! Live synchronization and RPC dispatch methods bridging `DesktopState`, `pigcode_client::ClientStore`,
//! and the embedded/remote `HostBridge`.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pigcode_client::{HostChannel, ThreadTimeline};
use pigcode_protocol::domain::DefaultAgentSlot;
use pigcode_protocol::methods::{
    AcpRegistryInstallParams, AcpRegistryUninstallParams, AgentDefaultsSetParams, AgentProbeParams,
    McpImportParams, McpToggleParams, McpUpsertParams, SkillDeleteParams, SkillImportParams,
    SkillToggleParams, SkillUpsertParams, SubagentDeleteParams, SubagentUpsertParams,
    UsageSummaryParams,
};
use pigcode_protocol::pairing::DesktopPairPayload;
use pigcode_protocol::{
    AcpAuthMethodSummary, AcpProbeCapabilities, AcpProbeResult, AgentAuthPhase, AgentAuthState,
    AgentConfigSummary, AgentDefaultsConfig, AgentFallbackNotice, AgentInstallMethod,
    AgentInstanceOption, AgentInstanceOrigin, AgentModelOption, AgentModelSelection,
    AgentVersionStatus, ApprovalDecision as ProtoApprovalDecision, BotChannelId, BotId, BotItemId,
    BotItemStatus, CapabilityChangeKind, CheckpointId, CheckpointPhase as ProtoCheckpointPhase,
    CheckpointSummary, DESKTOP_MAX_IMAGE_BYTES, HostEvent, HostId, McpProbeSummary, McpServerEntry,
    McpServerScope, McpServerSource, McpToolSummary, McpTransport, PendingRequestKind,
    PermissionMode, ProjectId, QuestionAnswer, RunId, SkillDetail, SkillRef, SkillScope,
    SkillSource, SkillSummary, SubagentProfile, ThreadEventPayload, ThreadId, ThreadStatus,
    UsageLogSortBy, UsageRange, WorktreeId, WorktreeStatus,
};
use rune::{ClipboardContent, FileHandle, Image, ImageCache, Key, KeyEvent, Tx};

use crate::app_update::{self, AppUpdateCheckOutcome};
use crate::composer::{
    ComposerDraftSnapshot, ComposerImageDraft, McpChipRef, SentMessage, SubagentMentionCandidate,
    ThreadMentionRef, TriggerKind, format_mcp_instruction_prefix, parse_slash_command,
    path_looks_like_image, required_builtin_mcp_for_skill,
};
use crate::host_bridge::{
    BridgeCommand, BridgeEvent, DesktopUiPrefs, HostBridge, HostM3Status, UploadImagePayload,
    format_relative_timestamp, open_external_https_url,
};
use crate::state::{
    AGENT_ACCENT_PALETTE, AddAgentMoreSourceTab, AddAgentWizardState, AddAgentWizardStep,
    AgentAuthFlowUiState, AgentConfigItem, AgentDetailDraft, AgentModelItem, AntigravityAuthMode,
    AppUpdatePhase, AppearanceFontSizeField, AppearanceHexField, CLAUDE_GATEWAY_PRESETS,
    CheckpointItem, CheckpointPhase, ClaudeAuthMode, CodexAuthMode, CodexCreateAuthMode,
    CustomAcpDraft, DesktopState, HomeView, HostUiMeta, ImageLightboxState,
    LocalPreviewProbeStatus, McpEditorDraft, McpImportDraft, McpModal, McpTransportChoice,
    MultiInstanceProvider, NewInstanceDraft, OnboardingStep, OptimisticUserMessage,
    PendingCapabilityEnablePrompt, PrimaryNav, ProjectUiItem, QueuedFollowUp, RemoteHostDialog,
    RemotePairingBanner, RunningSendMode, SAMPLE_DIFF_PATCH, SecretKvRow, SettingsSection,
    SkillEditorDraft, SkillImportDraft, ThreadDisplay, TurnCheckpointDiff, UsageAggSortBy,
    UsageDateField, UsageDropdownKind, UsageRingDisplay, UsageTopTab, WorkbenchDiffScope,
    WorkbenchTab, WorkbenchTabKind, detect_claude_gateway_preset, sample_usage_summary,
};
use crate::ui::theme::{
    AccentPreset, AppearanceConfig, CodeFontChoice, ContentFontChoice, DiffMarkerStyle,
    FontWeightChoice, HostDotColor, MotionPref, ThemeMode, ThemeSlotConfig, UiFontChoice,
    find_theme_preset, normalize_hex,
};

impl DesktopState {
    /// Attaches a live `HostBridge`, clearing sample showcase placeholders and entering real Host mode.
    pub fn attach_host_bridge(&mut self, bridge: HostBridge) {
        self.live_mode = true;
        self.host_bridge = Some(bridge);
        self.store = pigcode_client::ClientStore::new();
        self.hosts.clear();
        self.projects.clear();
        self.threads.clear();
        self.expanded_projects.clear();
        self.collapsed_worktrees.clear();
        self.project_git_info.clear();
        self.workbench.clear_for_live_boot();
        self.composer.messages.clear();
        self.composer.submit_count = 0;
        self.composer.pending_skills.clear();
        self.composer.inline_skill_meta.clear();
        self.composer.inline_mcp_meta.clear();
        self.composer.available_skills.clear();
        self.pending_capability_enable = None;
        self.project_agents = Default::default();
        self.selected_project_id = None;
        self.selected_project_name = "未选择项目".into();
        self.selected_host_name = "本机".into();
        self.selected_worktree_id = None;
        self.selected_branch.clear();
        self.selected_instance_id = None;
        self.selected_model_id = None;
        self.selected_agent_label = "Agent".into();
        self.transcript_block_expanded.clear();
        self.wrapped_code_blocks.clear();
        self.turn_checkpoint_diffs.clear();
        self.turn_checkpoint_diffs_in_flight.clear();
        self.reset_turn_navigator_transient();
        self.reset_transcript_follow_bottom();
        self.pending_scroll_transcript_bottom = false;
        self.pending_live_sends.clear();
        self.clear_home_drafts();
        self.user_message_menu = None;
        self.delegated_tasks_by_thread.clear();
        self.workbench_subagent_drafts.clear();
        self.copied_feedback_key = None;
        self.copied_feedback_expires_at = None;
        self.home_view = HomeView::NewThread;
        self.settings.agents.clear();
        self.settings.agent_auth_flow = None;
        self.settings.agent_auth_busy_id = None;
        self.settings.pending_auto_auth_instance_id = None;
        self.settings.agent_detail = AgentDetailDraft::default();
        self.settings.selected_agent_id = Some("claude".into());
        self.settings.new_instance_draft = NewInstanceDraft::default();
        self.settings.pending_select_agent_id = None;
        self.settings.pending_probe_agent_id = None;
        self.settings.pending_confirm_delete_agent_id = None;
        self.settings.agent_probes.clear();
        self.settings.agent_probing_ids.clear();
        self.settings.acp_registry_entries.clear();
        self.settings.acp_registry_installing_ids.clear();
        self.settings.acp_registry_host_platform = None;
        self.settings.acp_registry_warning = None;
        self.settings.mcp_servers.clear();
        self.settings.mcp_discovered_files.clear();
        self.settings.mcp_expanded_ids.clear();
        self.settings.mcp_pending_probes.clear();
        self.settings.mcp_project_id = None;
        self.settings.mcp_modal = None;
        self.settings.skills.clear();
        self.settings.skills_project_id = None;
        self.settings.skill_editor = SkillEditorDraft::default();
        self.settings.skill_import = SkillImportDraft::default();
        self.settings.custom_acp = CustomAcpDraft::default();
        self.settings.devices.clear();
        self.settings.active_pairing = None;
        self.settings.remote_pairing_banner = None;
        self.restored_initial_thread = false;
        self.pending_read_receipts.clear();
        self.kb.clear_for_live_boot();
    }

    /// Pushes Rune's runtime `(sans, mono)` slot families whenever `appearance.code_font` changes
    /// so inline code (`Family::Mono`) and the embedded PTY follow user monospace overrides while
    /// defaulting to bundled `("Inter", "OpenMono")`.
    pub fn sync_runtime_font_families(&mut self, tx: &mut rune::Tx) -> bool {
        let desired_mono = self.appearance.code_font.slot_family();
        if self.applied_mono_slot == desired_mono {
            return false;
        }
        self.applied_mono_slot = desired_mono;
        tx.set_font_families(crate::ui::theme::BUNDLED_FONT_FAMILIES.0, desired_mono);
        true
    }

    /// Synchronizes Rune's native window `ColorScheme` (`NSAppearance` on macOS, dark titlebar /
    /// Mica tint on Windows) whenever `theme_mode` changes (including async startup restoration
    /// via `UiPrefsLoaded`) so frosted outer chrome always matches the active light/dark theme.
    pub fn sync_runtime_color_scheme(&mut self, tx: &mut rune::Tx) -> bool {
        let desired = self.theme_mode.color_scheme();
        if self.applied_color_scheme == desired {
            return false;
        }
        self.applied_color_scheme = desired;
        tx.set_color_scheme(desired);
        true
    }

    fn poll_visible_file_tree(&mut self) -> bool {
        let panel = self.current_workbench();
        if !self.show_workbench()
            || !panel.files.explorer_open
            || panel.files.root.as_os_str().is_empty()
            || !panel
                .active_tab()
                .is_some_and(|tab| tab.kind == WorkbenchTabKind::Files)
            || (panel.maximized
                && panel.full_view_chat.surface == crate::state::FullViewSurface::Conversation)
        {
            self.visible_tree_watch = None;
            return false;
        }
        if !self
            .visible_tree_watch
            .as_ref()
            .is_some_and(|watch| watch.matches(&panel.files))
        {
            let Some(wake) = self.wake_cb.clone() else {
                return false;
            };
            self.visible_tree_watch = Some(crate::workspace_fs::VisibleTreeWatch::start(
                &panel.files,
                wake,
            ));
        }
        if !self
            .visible_tree_watch
            .as_ref()
            .is_some_and(|watch| watch.take_change())
        {
            return false;
        }
        self.current_workbench_mut().files.refresh_tree();
        true
    }

    /// Unified Rune `spec.poll` hook draining both live PTY terminals and async HostBridge events.
    pub fn poll_runtime(&mut self) -> bool {
        let mut changed = self.poll_terminals();
        changed |= self.poll_visible_file_tree();
        if self.poll_host_bridge() {
            changed = true;
        }
        changed |= self.flush_visible_read_receipts();
        if self.expire_toast_if_needed() {
            changed = true;
        }
        let bg_toasts: Vec<String> = {
            let mut guard = self
                .pending_background_toasts
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.drain(..).collect()
        };
        for msg in bg_toasts {
            self.show_toast(msg);
            changed = true;
        }
        let import_results: Vec<Result<pigcode_browser_engine::ChromeImportReport, String>> = {
            let mut guard = self
                .pending_chrome_import_results
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.drain(..).collect()
        };
        for result in import_results {
            self.settings.browser_chrome_import_in_progress = false;
            match result {
                Ok(report) => {
                    let summary = report.format_zh_summary();
                    self.settings.browser_chrome_import_status = Some(summary.clone());
                    if !self.workbench.browser_pane.shared_profile {
                        self.workbench.browser_pane.shared_profile = true;
                        drop(self.save_browser_settings_to_disk());
                    }
                    self.show_toast(summary);
                }
                Err(err) => {
                    self.settings.browser_chrome_import_status = Some(err.clone());
                    self.show_toast(err);
                }
            }
            changed = true;
        }
        if self.sync_turn_nav_active_from_scroll() {
            changed = true;
        }
        if self.expire_turn_nav_preview_if_needed() {
            changed = true;
        }
        if self.poll_browser_probe() {
            changed = true;
        }
        for panel in std::iter::once(&mut self.workbench)
            .chain(self.bot_workbench.iter_mut().map(|pane| &mut pane.panel))
            .chain(
                self.bot_workbenches
                    .values_mut()
                    .map(|pane| &mut pane.panel),
            )
        {
            changed |= panel.browser_pane.poll_updates();
            if !panel.browser_url_edit.focused
                && let Some(synced_url) = panel.browser_pane.url_sync_pending.take()
            {
                panel.browser_url_edit.replace_text(&synced_url);
                changed = true;
            }
        }
        changed |= self.sync_browser_workbench_tabs();
        changed |= self.sync_full_view_chat_turn_state();
        if self.workbench.computer_use_pane.poll_updates() {
            if let Some(msg) = self.workbench.computer_use_pane.newly_granted_toast.take() {
                self.show_toast(msg);
            }
            changed = true;
        }
        self.sync_cua_pip_overlays();
        let on_cu_settings = self.nav == PrimaryNav::Settings
            && self.settings.section == SettingsSection::ComputerUse;
        self.workbench
            .computer_use_pane
            .poll_permissions_if_needed(on_cu_settings);
        if self.settings.add_agent_wizard.open {
            changed |= self.poll_registry_search(Instant::now());
        }
        changed |= self.poll_kb_autosave();
        changed |= self.kb_poll_workspace();
        self.kb_flush_library_refresh();
        if self.poll_usage_dashboard() {
            changed = true;
        }
        // Gentle background quota refresh every 3 minutes so the rail ring stays current.
        if self.live_mode
            && let Some(last_at) = self.last_usage_warmup_at
            && last_at.elapsed() >= Duration::from_secs(180)
            && self.local_host_id.is_some()
        {
            self.last_usage_warmup_at = Some(Instant::now());
            self.request_host_quotas(self.usage_host_id(), false);
        }
        changed
    }

    /// Drains pending `BridgeEvent`s from `HostBridge` and applies them to `DesktopState`.
    pub fn poll_host_bridge(&mut self) -> bool {
        let events = match &self.host_bridge {
            Some(bridge) => bridge.drain_events(),
            None => return false,
        };
        if events.is_empty() {
            return false;
        }
        for ev in events {
            self.apply_bridge_event(ev);
        }
        true
    }

    /// Applies one `BridgeEvent` cleanly into `ClientStore` and derived UI state.
    pub fn apply_bridge_event(&mut self, event: BridgeEvent) {
        let Some(event) = self.kb_apply_bridge_event(event) else {
            return;
        };
        match event {
            BridgeEvent::UiPrefsLoaded(prefs) => self.apply_ui_prefs(prefs),
            BridgeEvent::OfflineSnapshotLoaded(snap) => {
                self.store.load_offline_snapshot(snap);
                self.sync_from_store();
            }
            BridgeEvent::LocalHostReady {
                host_id,
                lan_addr,
                profile_dir,
            } => {
                self.local_host_id = Some(host_id.clone());
                self.local_lan_addr = lan_addr;
                self.local_profile_dir = Some(profile_dir);
                self.refresh_migrated_home_schedule_bot_cache();
                self.load_computer_use_settings_from_disk();
                self.local_host_error = None;
                self.switch_draft_host(&host_id.0);
                if self.settings.active_host_id.is_empty()
                    || self.settings.active_host_id == "local"
                    || self.settings.active_host_id == "host_local"
                {
                    self.settings.active_host_id = host_id.0;
                }
            }
            BridgeEvent::LocalHostError(msg) => {
                self.local_host_error = Some(msg.clone());
                self.show_toast(msg);
            }
            BridgeEvent::LocalDesktopLeases(leases) => {
                self.desktop_leases = Some(leases);
            }
            BridgeEvent::HostHydrated(payload) => {
                let host_id = payload.slot.summary.id.clone();
                let is_remote = !payload.slot.summary.is_local;
                if self.kb_feature_enabled() && payload.slot.online {
                    self.send_bridge(BridgeCommand::KbList {
                        host_id: host_id.clone(),
                    });
                }
                if !is_remote && self.bots.migrated_home_schedule_bot_id.is_none() {
                    self.refresh_migrated_home_schedule_bot_cache();
                }
                let host_name = payload.slot.summary.name.clone();
                self.project_agents.forget_host(&host_id.0);
                self.store.upsert_host_slot(payload.slot);
                for p in &payload.projects {
                    self.expanded_projects.insert(p.id.0.clone());
                }
                self.store.set_host_projects(&host_id, payload.projects);
                self.store.set_host_threads(&host_id, payload.threads);
                for (pid, wts) in payload.worktrees {
                    if !wts.is_empty() {
                        self.project_git_info
                            .entry(pid.0.clone())
                            .and_modify(|info| info.0 = true)
                            .or_insert((true, None));
                    }
                    self.store.set_project_worktrees(&pid, wts);
                }
                for (pid, (is_git, branch)) in payload.project_git_info {
                    self.project_git_info
                        .entry(pid.0)
                        .and_modify(|entry| {
                            entry.0 = entry.0 || is_git;
                            if branch.is_some() {
                                entry.1 = branch.clone();
                            }
                        })
                        .or_insert((is_git, branch));
                }
                self.store
                    .set_host_agents(&host_id, payload.agents, payload.default_instance_id);
                if let Some(bots) = payload.bots {
                    let detail_floor = self.alloc_bot_update_gen();
                    self.bots
                        .host_bot_detail_floor_gen
                        .insert(host_id.clone(), detail_floor);
                    let hydrated_bot_ids: Vec<BotId> =
                        bots.bots.iter().map(|b| b.id.clone()).collect();
                    let retained_ids: std::collections::HashSet<&BotId> =
                        hydrated_bot_ids.iter().collect();
                    self.bots
                        .identity_last_applied_gen
                        .retain(|(hid, bid), _| hid != &host_id || retained_ids.contains(bid));
                    self.bots
                        .bot_update_last_applied_gen
                        .retain(|(hid, bid), _| hid != &host_id || retained_ids.contains(bid));
                    self.bots
                        .bot_detail_last_applied_gen
                        .retain(|(hid, bid), _| hid != &host_id || retained_ids.contains(bid));
                    let prev_draft_key = self
                        .bots
                        .active_draft_key
                        .clone()
                        .or_else(|| self.current_bot_draft_key());
                    self.store.bots_mut().set_host_bots(&host_id, bots);
                    self.reconcile_bot_active_draft_binding(prev_draft_key);
                    self.reconcile_home_schedules_after_bot_list(&host_id);
                    for bot_id in hydrated_bot_ids {
                        self.send_bridge(BridgeCommand::BotLearningList {
                            host_id: host_id.clone(),
                            bot_id,
                            include_decided: false,
                            silent: true,
                        });
                    }
                }
                if let Some(bot_items) = payload.bot_items {
                    self.prune_item_list_fetch_seqs_for_host(&host_id);
                    self.bump_bot_item_list_gen_for_host(&host_id);
                    self.store
                        .bots_mut()
                        .merge_hydrated_host_items(&host_id, bot_items);
                    self.prune_missing_bot_item_ui_state(&host_id);
                }
                if let Some(bot_channels) = payload.bot_channels {
                    self.bump_bot_channel_list_gen(&host_id);
                    self.store
                        .bots_mut()
                        .merge_hydrated_host_channels(&host_id, bot_channels);
                    if let Some((sel_h, sel_c)) = self.bots.selected_channel.clone()
                        && sel_h == host_id
                        && self.store.bots().channel(&sel_h, &sel_c).is_none()
                    {
                        self.bots.selected_channel = None;
                        self.channel_workbench.open = false;
                        self.channel_workbench.maximized = false;
                        self.bots.channel_delete_confirm_open = false;
                    }
                }
                if let Some(bot_pairings) = payload.bot_pairings {
                    self.store
                        .bots_mut()
                        .set_host_pairings(&host_id, None, bot_pairings);
                }
                self.agent_defaults_by_host
                    .insert(host_id.0.clone(), payload.agent_defaults);
                self.draft_default_model_by_host
                    .insert(host_id.0.clone(), payload.default_model_id);
                if host_id.0 == self.selected_host_id
                    && matches!(self.home_view, HomeView::NewThread)
                {
                    self.draft_fallback_notice = payload.fallback_notice;
                }
                self.last_usage_warmup_at = Some(Instant::now());
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    slot.relay_view = payload.relay_view;
                    slot.pairing_view = payload.pairing_view;
                    slot.devices = payload.devices;
                }
                self.settings
                    .host_m3_status
                    .insert(host_id.0.clone(), payload.host_status);
                if self.settings.active_host_id == host_id.0 {
                    self.settings.host_name_edit.replace_text(&host_name);
                }
                self.bots.skills_by_host.remove(&host_id);
                self.sync_from_store();
                self.ensure_initial_selections();
                self.refresh_composer_skills();
                self.refresh_composer_mcps();
                self.refresh_subagent_profiles();
                self.sync_composer_subagents();
                if self.nav == PrimaryNav::Settings && self.settings.active_host_id == host_id.0 {
                    let sec = self.settings.section;
                    self.refresh_settings_section_data(sec);
                }
                if self.nav == PrimaryNav::Home
                    && matches!(self.home_view, HomeView::Schedules)
                    && self.host_bridge.is_some()
                {
                    let bot_ids: Vec<BotId> = self
                        .store
                        .bots()
                        .bots_for_host(&host_id)
                        .into_iter()
                        .map(|b| b.id.clone())
                        .collect();
                    for bot_id in bot_ids {
                        self.send_bridge(BridgeCommand::BotRoutineList {
                            host_id: host_id.clone(),
                            bot_id,
                        });
                    }
                }
                if self.nav == PrimaryNav::Bots
                    && self.bots.selected_bot.is_none()
                    && self.bots.selected_channel.is_none()
                {
                    self.auto_select_first_bot();
                } else if let Some((sel_host, sel_bot)) = self.bots.selected_bot.clone()
                    && sel_host == host_id
                {
                    if self.store.bots().bot(&sel_host, &sel_bot).is_some() {
                        self.sync_bot_identity_edits_from_store(false);
                        self.ensure_host_skills_loaded(&host_id);
                        // R9-P1-13: `HostHydrated` raised `host_bot_detail_floor_gen` and only
                        // hydrated `BotSummary` rows; dispatch a fresh `BotGet` above the new
                        // floor so `BotDetail`-only fields refresh cleanly across reconnects.
                        if self.host_bridge.is_some() {
                            let request_gen = self.alloc_bot_update_gen();
                            self.send_bridge(BridgeCommand::BotGet {
                                host_id: sel_host,
                                bot_id: sel_bot,
                                request_gen,
                            });
                        }
                    } else {
                        self.handle_selected_bot_removed();
                    }
                }

                if is_remote {
                    // A sidebar snapshot does not establish a live subscription.
                    // Catch up the existing conversation without changing focus,
                    // the composer, or the user's scroll position.
                    self.resume_visible_host_threads(&host_id);
                }

                // Restore last active thread once after local host hydrates if enabled.
                if !self.restored_initial_thread
                    && self.settings.restore_last_thread
                    && let Some(target_tid) = self.pending_restore_thread_id.clone()
                    && self.store.thread(&ThreadId(target_tid.clone())).is_some()
                {
                    self.restored_initial_thread = true;
                    self.open_thread(&target_tid);
                }

                if !is_remote {
                    self.evaluate_startup_onboarding_and_updates();
                }

                if is_remote {
                    self.show_toast(format!("已连接远程主机「{host_name}」"));
                    let snap = self.store.export_remote_snapshot();
                    self.send_bridge(BridgeCommand::SaveOfflineSnapshot(snap));
                }
            }
            BridgeEvent::HostDisconnected { host_id, reason } => {
                for kb in self.kb.kbs.iter().filter(|kb| kb.host_id == host_id) {
                    if let Some(cache) = self.kb.caches.get_mut(&kb.id) {
                        cache.resubscribe |= cache.subscribed;
                        cache.subscribed = false;
                    }
                }
                self.forget_remote_terminals(&host_id);
                let detail_floor = self.alloc_bot_update_gen();
                self.bots
                    .host_bot_detail_floor_gen
                    .insert(host_id.clone(), detail_floor);
                self.prune_item_list_fetch_seqs_for_host(&host_id);
                self.bump_bot_item_list_gen_for_host(&host_id);
                self.bump_bot_channel_list_gen(&host_id);
                self.bots
                    .channel_pending_bots
                    .retain(|(hid, _), _| hid != &host_id);
                self.bots.channel_sending.retain(|(hid, _)| hid != &host_id);
                if self
                    .bots
                    .selected_bot
                    .as_ref()
                    .is_some_and(|(hid, _)| hid == &host_id)
                {
                    self.bots.soul_load_gen = self.bots.soul_load_gen.wrapping_add(1);
                    self.bots.soul_loading = false;
                    self.bots.memory_load_gen = self.bots.memory_load_gen.wrapping_add(1);
                    self.bots.memory_loading = false;
                }
                self.store.set_host_offline(&host_id, Some(reason));
                self.sync_from_store();
                let snap = self.store.export_remote_snapshot();
                self.send_bridge(BridgeCommand::SaveOfflineSnapshot(snap));
            }
            BridgeEvent::HostEvent { host_id, event } => {
                // Stream deltas and context gauges only mutate the timeline.
                // Avoid rebuilding every project, thread, agent and setting per token.
                if let HostEvent::ThreadDelta { thread_id, .. }
                | HostEvent::ThreadContextUsageUpdated { thread_id, .. } = &event
                {
                    if self
                        .store
                        .thread(thread_id)
                        .is_none_or(|thread| thread.host_id == host_id)
                    {
                        self.store.apply_event_for_host(&host_id, event);
                    }
                    return;
                }
                if let HostEvent::ThreadEvent { event } = &event
                    && let Some(timeline) = self.store.timeline(&event.thread_id)
                {
                    // Subscriptions can deliver both a snapshot and the same live event.
                    if timeline.contains_event(event) {
                        return;
                    }
                    // Record a follow-up without ending the executing run or dispatching
                    // local follow-ups. The host sends the authoritative summary next.
                    if matches!(
                        event.payload,
                        ThreadEventPayload::RunQueued { .. }
                            | ThreadEventPayload::RunInterrupted { .. }
                            | ThreadEventPayload::RunFailed { .. }
                            | ThreadEventPayload::RunCompleted { .. }
                    ) && let (Some(active), Some(id)) = (&timeline.active_run, &event.run_id)
                        && active.id != *id
                    {
                        self.store
                            .timeline_mut(&event.thread_id)
                            .apply_event(event.clone());
                        return;
                    }
                }
                let mut should_refresh_thread_artifacts = None;
                let mut should_mark_read = None;
                let mut should_fetch_attachments = None;
                let mut newly_added_project = None;
                let mut cap_changed = None;
                let mut terminal_run_thread: Option<(String, bool)> = None;
                let mut bot_removed_key: Option<(HostId, BotId)> = None;
                let mut bot_updated_key: Option<(HostId, BotId)> = None;
                let mut bot_removed_item_keys: Vec<(HostId, BotItemId)> = Vec::new();
                let mut bot_item_resolved_key: Option<(HostId, BotItemId)> = None;
                let mut bot_connector_changed_bot: Option<(HostId, BotId)> = None;
                let mut bot_channel_purged: Option<(HostId, BotChannelId, bool, Vec<BotId>)> = None;
                let mut bot_channel_updated_prev: Option<(HostId, BotChannelId, String, String)> =
                    None;
                let prev_bot_draft_key = self
                    .bots
                    .active_draft_key
                    .clone()
                    .or_else(|| self.current_bot_draft_key());
                let mut missing_worktree_ref: Option<(HostId, ProjectId, WorktreeId)> = None;
                let mut refresh_subagents_parent: Option<(HostId, ThreadId)> = None;
                match &event {
                    HostEvent::ProjectChanged { project, removed } if !removed => {
                        self.expanded_projects.insert(project.id.0.clone());
                        newly_added_project = Some(project.id.0.clone());
                    }
                    HostEvent::ThreadChanged { thread } => {
                        if self.nav == PrimaryNav::Bots
                            && self.bots.filter == crate::state::BotListFilter::NeedsYou
                            && self.host_bridge.is_some()
                            && self
                                .store
                                .thread(&thread.id)
                                .and_then(|prior| prior.pending_kind)
                                != thread.pending_kind
                        {
                            self.request_bot_channel_list(host_id.clone());
                        }
                        if !matches!(
                            thread.status,
                            pigcode_protocol::ThreadStatus::Running
                                | pigcode_protocol::ThreadStatus::WaitingApproval
                        ) && thread.title.starts_with('#')
                        {
                            self.clear_pending_channel_bot_for_thread(&host_id, thread);
                        }
                        if let Some(wid) = &thread.worktree_id {
                            let known = self
                                .store
                                .worktrees_for_project(&thread.project_id)
                                .iter()
                                .any(|w| &w.id == wid);
                            if !known {
                                missing_worktree_ref =
                                    Some((host_id.clone(), thread.project_id.clone(), wid.clone()));
                            }
                        }
                        if let Some(root_parent) = self
                            .root_delegation_parent_for_thread(&thread.id)
                            .or_else(|| thread.parent_thread_id.clone())
                        {
                            refresh_subagents_parent = Some((host_id.clone(), root_parent));
                        }
                    }
                    HostEvent::RequestPending { request } => {
                        if let Some(root_parent) =
                            self.root_delegation_parent_for_thread(&request.thread_id)
                        {
                            refresh_subagents_parent = Some((host_id.clone(), root_parent));
                        }
                    }
                    HostEvent::RequestResolved {
                        request_id,
                        thread_id,
                        ..
                    } => {
                        self.bots.expanded_approval_ids.remove(request_id);
                        if let Some(root_parent) = self.root_delegation_parent_for_thread(thread_id)
                        {
                            refresh_subagents_parent = Some((host_id.clone(), root_parent));
                        }
                    }
                    HostEvent::CapabilitiesChanged { kind, .. } => {
                        cap_changed = Some(*kind);
                    }
                    HostEvent::BotTaskChanged { task }
                        if task.state == pigcode_protocol::BotTaskState::Archived =>
                    {
                        self.retire_bot_topic_tools(&host_id, &task.bot_id, &task.thread_id);
                    }
                    HostEvent::BotTaskChanged { task }
                        if task.needs_history_probe()
                            && self.bots.selected_bot.as_ref()
                                == Some(&(host_id.clone(), task.bot_id.clone()))
                            && !self
                                .store
                                .bots()
                                .tasks_for_bot(&host_id, &task.bot_id)
                                .iter()
                                .any(|known| {
                                    known.thread_id == task.thread_id
                                        && known.has_conversation == Some(true)
                                }) =>
                    {
                        self.request_bot_topics(host_id.clone(), task.bot_id.clone());
                    }
                    HostEvent::BotChanged { bot, removed } => {
                        if *removed {
                            self.remove_bot_workbench_resources(&host_id, &bot.id);
                            bot_removed_item_keys = self
                                .store
                                .bots()
                                .items_for_bot(&host_id, &bot.id)
                                .into_iter()
                                .map(|item| (host_id.clone(), item.id.clone()))
                                .collect();
                            bot_removed_key = Some((host_id.clone(), bot.id.clone()));
                        } else {
                            bot_updated_key = Some((host_id.clone(), bot.id.clone()));
                        }
                    }
                    HostEvent::BotItemChanged { item } => {
                        if item.status != BotItemStatus::NeedsYou {
                            bot_item_resolved_key = Some((host_id.clone(), item.id.clone()));
                        }
                    }
                    HostEvent::BotConnectorChanged { connector, removed } => {
                        if *removed
                            && let Some((ref ch, ref cb, ref cid, _)) =
                                self.bots.confirm_delete_connector
                            && ch == &host_id
                            && cb == &connector.bot_id
                            && cid == &connector.id
                        {
                            self.bots.confirm_delete_connector = None;
                        }
                        bot_connector_changed_bot =
                            Some((host_id.clone(), connector.bot_id.clone()));
                    }
                    HostEvent::BotChannelChanged { channel, removed } => {
                        self.bump_bot_channel_list_gen(&host_id);
                        if *removed {
                            self.bots
                                .channel_read_at
                                .remove(&(host_id.clone(), channel.id.clone()));
                            self.bots
                                .channel_pending_bots
                                .remove(&(host_id.clone(), channel.id.clone()));
                            bot_channel_purged = Some((
                                host_id.clone(),
                                channel.id.clone(),
                                true,
                                channel.member_bot_ids.clone(),
                            ));
                        } else if let Some(prev) = self.store.bots().channel(&host_id, &channel.id)
                        {
                            if self.bots.selected_channel.as_ref()
                                == Some(&(host_id.clone(), channel.id.clone()))
                            {
                                bot_channel_updated_prev = Some((
                                    host_id.clone(),
                                    channel.id.clone(),
                                    prev.name.clone(),
                                    prev.topic.clone(),
                                ));
                            }
                            let removed_members: Vec<BotId> = prev
                                .member_bot_ids
                                .iter()
                                .filter(|bid| !channel.member_bot_ids.contains(bid))
                                .cloned()
                                .collect();
                            if !removed_members.is_empty() {
                                if let Some(pending) = self
                                    .bots
                                    .channel_pending_bots
                                    .get_mut(&(host_id.clone(), channel.id.clone()))
                                {
                                    pending.retain(|bid| !removed_members.contains(bid));
                                }
                                bot_channel_purged = Some((
                                    host_id.clone(),
                                    channel.id.clone(),
                                    false,
                                    removed_members,
                                ));
                            }
                        }
                    }
                    HostEvent::BotChannelMessageAppended { message } => {
                        let key = (host_id.clone(), message.channel_id.clone());
                        if self.nav == PrimaryNav::Bots
                            && self.window_focused
                            && !self.bots.create_draft.open
                            && self.bots.selected_channel.as_ref() == Some(&key)
                        {
                            let seen = self.bots.channel_read_at.entry(key).or_default();
                            if message.created_at > *seen {
                                seen.clone_from(&message.created_at);
                                self.persist_ui_prefs();
                            }
                        }
                        if let Some(ref author_bid) = message.author_bot_id
                            && let Some(pending) = self
                                .bots
                                .channel_pending_bots
                                .get_mut(&(host_id.clone(), message.channel_id.clone()))
                        {
                            pending.retain(|bid| bid != author_bid);
                            if pending.is_empty() {
                                self.bots
                                    .channel_pending_bots
                                    .remove(&(host_id.clone(), message.channel_id.clone()));
                            }
                        }
                    }
                    HostEvent::BotChannelDispatchChanged { dispatch } => {
                        if self.nav == PrimaryNav::Bots && self.host_bridge.is_some() {
                            self.request_bot_channel_list(host_id.clone());
                        }
                        let key = (host_id.clone(), dispatch.channel_id.clone());
                        if dispatch.status.is_terminal() {
                            if let Some(pending) = self.bots.channel_pending_bots.get_mut(&key) {
                                pending.retain(|bid| bid != &dispatch.bot_id);
                                if pending.is_empty() {
                                    self.bots.channel_pending_bots.remove(&key);
                                }
                            }
                        } else {
                            let entry = self.bots.channel_pending_bots.entry(key).or_default();
                            if !entry.contains(&dispatch.bot_id) {
                                entry.push(dispatch.bot_id.clone());
                            }
                        }
                    }
                    HostEvent::BotEstopChanged { estop } => {
                        if estop.engaged {
                            self.bots
                                .channel_pending_bots
                                .retain(|(hid, _), _| hid != &host_id);
                        }
                    }
                    HostEvent::ThreadEvent { event: tev } => {
                        self.observe_automation_thread_event_for_host(&host_id, tev);
                        if matches!(
                            tev.payload,
                            ThreadEventPayload::SubagentStarted { .. }
                                | ThreadEventPayload::SubagentCompleted { .. }
                        ) {
                            let target_parent = self
                                .root_delegation_parent_for_thread(&tev.thread_id)
                                .unwrap_or_else(|| tev.thread_id.clone());
                            refresh_subagents_parent = Some((host_id.clone(), target_parent));
                        }
                        if let Some(root_parent) =
                            self.root_delegation_parent_for_thread(&tev.thread_id)
                            && matches!(
                                tev.payload,
                                ThreadEventPayload::RunStarted { .. }
                                    | ThreadEventPayload::RunCompleted { .. }
                                    | ThreadEventPayload::RunFailed { .. }
                                    | ThreadEventPayload::RunInterrupted { .. }
                                    | ThreadEventPayload::ToolStarted { .. }
                                    | ThreadEventPayload::ToolCompleted { .. }
                            )
                        {
                            refresh_subagents_parent = Some((host_id.clone(), root_parent));
                        }
                        match &tev.payload {
                            ThreadEventPayload::RunCompleted { .. } => {
                                terminal_run_thread = Some((tev.thread_id.0.clone(), true));
                            }
                            ThreadEventPayload::RunInterrupted { .. }
                            | ThreadEventPayload::RunFailed { .. } => {
                                terminal_run_thread = Some((tev.thread_id.0.clone(), false));
                            }
                            _ => {}
                        }
                        if matches!(
                            tev.payload,
                            ThreadEventPayload::RunCompleted { .. }
                                | ThreadEventPayload::RunInterrupted { .. }
                                | ThreadEventPayload::RunFailed { .. }
                        ) && let Some(th) = self.store.thread(&tev.thread_id).cloned()
                            && th.host_id == host_id
                            && th.title.starts_with('#')
                        {
                            self.clear_pending_channel_bot_for_thread(&host_id, &th);
                        }
                        let is_active_home_thread = matches!(
                            &self.home_view,
                            HomeView::Thread(tid) if tid == &tev.thread_id.0
                        ) && self
                            .store
                            .thread(&tev.thread_id)
                            .is_some_and(|thread| thread.host_id == host_id);
                        let is_active_bot_thread = self.nav == PrimaryNav::Bots
                            && self
                                .active_bot_thread_id()
                                .is_some_and(|(hid, tid)| hid == host_id && tid == tev.thread_id);
                        let is_active_thread = is_active_home_thread || is_active_bot_thread;
                        if is_active_thread {
                            if let ThreadEventPayload::MessageUser { attachments, .. } =
                                &tev.payload
                                && !attachments.is_empty()
                            {
                                should_fetch_attachments = Some(tev.thread_id.clone());
                            }
                            if let ThreadEventPayload::ToolCompleted {
                                output: Some(raw), ..
                            } = &tev.payload
                                && raw.contains("\"attachmentId\"")
                            {
                                should_fetch_attachments = Some(tev.thread_id.clone());
                            }
                            if (is_active_home_thread
                                || self.bot_workbench_git_target()
                                    == Some((&host_id, &tev.thread_id)))
                                && matches!(
                                    tev.payload,
                                    ThreadEventPayload::RunCompleted { .. }
                                        | ThreadEventPayload::RunFailed { .. }
                                        | ThreadEventPayload::RunInterrupted { .. }
                                        | ThreadEventPayload::CheckpointCreated { .. }
                                )
                            {
                                should_refresh_thread_artifacts =
                                    Some((host_id.clone(), tev.thread_id.clone()));
                            }
                            if tev.seq > 0
                                && matches!(
                                    tev.payload,
                                    ThreadEventPayload::RunCompleted { .. }
                                        | ThreadEventPayload::RunFailed { .. }
                                        | ThreadEventPayload::RunInterrupted { .. }
                                        | ThreadEventPayload::MessageAssistant { .. }
                                )
                            {
                                should_mark_read =
                                    Some((host_id.clone(), tev.thread_id.clone(), tev.seq));
                            }
                        }
                    }
                    HostEvent::ThreadRewound {
                        thread_id,
                        before_seq,
                        ..
                    } => {
                        self.pending_live_sends.retain(|opt| {
                            if opt.thread_id.as_deref() != Some(thread_id.0.as_str()) {
                                return true;
                            }
                            opt.matched_seq.is_some_and(|seq| seq < *before_seq)
                        });
                        self.user_message_menu = None;
                        let is_active_thread = matches!(
                            &self.home_view,
                            HomeView::Thread(tid) if tid == &thread_id.0
                        );
                        if is_active_thread {
                            self.question_draft_selected.clear();
                            self.question_draft_custom.clear();
                            self.approval_deny_feedback_open = false;
                            self.approval_deny_feedback_req_id = None;
                            should_refresh_thread_artifacts =
                                Some((host_id.clone(), thread_id.clone()));
                        }
                    }
                    _ => {}
                }

                self.kb_handle_host_event(&host_id, &event);
                self.store.apply_event_for_host(&host_id, event);
                for key in bot_removed_item_keys {
                    self.prune_bot_item_state(&key);
                }
                if let Some(key) = bot_item_resolved_key {
                    self.prune_bot_item_state(&key);
                }
                if let Some((hid, bid)) = bot_connector_changed_bot {
                    self.on_bot_connector_host_event(&hid, &bid);
                }
                if let Some((hid, cid, removed, affected)) = bot_channel_purged {
                    self.on_bot_channel_host_purged(&hid, &cid, removed, &affected);
                }
                if let Some((hid, cid, prev_name, prev_topic)) = bot_channel_updated_prev
                    && self.bots.selected_channel.as_ref() == Some(&(hid.clone(), cid.clone()))
                    && let Some(committed) = self.store.bots().channel(&hid, &cid).cloned()
                {
                    if self.bots.channel_name_edit.text == prev_name {
                        self.bots.channel_name_edit.replace_text(&committed.name);
                    }
                    if self.bots.channel_topic_edit.text == prev_topic {
                        self.bots.channel_topic_edit.replace_text(&committed.topic);
                    }
                }
                if let Some(ref removed_key) = bot_removed_key {
                    self.bots.identity_last_applied_gen.remove(removed_key);
                    self.bots.bot_update_last_applied_gen.remove(removed_key);
                    self.bots.bot_detail_last_applied_gen.remove(removed_key);
                    self.bots.channel_pending_bots.retain(|(hid, _), pending| {
                        if hid == &removed_key.0 {
                            pending.retain(|bid| bid != &removed_key.1);
                            !pending.is_empty()
                        } else {
                            true
                        }
                    });
                    self.cleanup_home_schedules_for_bot(&removed_key.0, &removed_key.1);
                }
                if let Some((ref uh, ref ub)) = bot_updated_key
                    && self.nav == PrimaryNav::Home
                    && matches!(self.home_view, HomeView::Schedules)
                    && self.host_bridge.is_some()
                {
                    self.send_bridge(BridgeCommand::BotRoutineList {
                        host_id: uh.clone(),
                        bot_id: ub.clone(),
                    });
                }
                if bot_removed_key.is_some() && self.bots.selected_bot == bot_removed_key {
                    self.handle_selected_bot_removed();
                } else if bot_updated_key.is_some() && self.bots.selected_bot == bot_updated_key {
                    self.reconcile_bot_active_draft_binding(prev_bot_draft_key);
                    self.sync_bot_identity_edits_from_store(false);
                }
                if let Some((hid, pid, wid)) = missing_worktree_ref
                    && self.live_mode
                    && self
                        .worktree_refresh_inflight
                        .insert((hid.clone(), pid.clone(), wid))
                {
                    self.send_bridge(BridgeCommand::WorktreeList {
                        host_id: hid,
                        project_id: pid,
                    });
                }
                if let Some(tid) = should_fetch_attachments {
                    self.ensure_thread_attachments_loaded(&tid);
                }
                if let Some((hid, tid, seq)) = should_mark_read {
                    self.queue_read_receipt(hid, tid, seq);
                }
                self.sync_from_store();
                if let Some((hid, parent_tid)) = refresh_subagents_parent {
                    self.refresh_thread_subagents(hid, parent_tid);
                }

                if let Some(kind) = cap_changed {
                    match kind {
                        CapabilityChangeKind::Mcp => {
                            self.refresh_composer_mcps();
                            if self.settings.active_host_id == host_id.0 {
                                self.refresh_settings_mcp();
                            }
                        }
                        CapabilityChangeKind::Skills => {
                            self.bots.skills_by_host.remove(&host_id);
                            self.refresh_composer_skills();
                            if self.settings.active_host_id == host_id.0 {
                                self.refresh_settings_skills();
                            }
                            if self
                                .bots
                                .selected_bot
                                .as_ref()
                                .is_some_and(|(hid, _)| hid == &host_id)
                            {
                                self.send_bridge(BridgeCommand::SkillList {
                                    host_id: host_id.clone(),
                                    project_id: None,
                                    for_composer: false,
                                });
                            }
                        }
                        CapabilityChangeKind::Agents => {
                            self.send_bridge(BridgeCommand::AgentDefaultsGet {
                                host_id: host_id.clone(),
                            });
                            self.send_bridge(BridgeCommand::AgentRefresh {
                                host_id: host_id.clone(),
                            });
                            self.send_bridge(BridgeCommand::SubagentList {
                                host_id: host_id.clone(),
                            });
                            if self.settings.active_host_id == host_id.0 {
                                self.refresh_acp_registry(false);
                            }
                        }
                    }
                }

                if let Some(pid) = newly_added_project {
                    if self.live_mode {
                        self.send_bridge(BridgeCommand::WorktreeList {
                            host_id: host_id.clone(),
                            project_id: ProjectId(pid.clone()),
                        });
                    }
                    if self.selected_project_id.is_none() {
                        self.select_project(&pid);
                    }
                }

                if let Some((hid, tid)) = should_refresh_thread_artifacts {
                    let refresh_bot = self.bot_workbench_git_target() == Some((&hid, &tid));
                    let refresh_home = matches!(&self.home_view, HomeView::Thread(id) if id == &tid.0)
                        && self.store.thread(&tid).is_some_and(|th| th.host_id == hid);
                    self.send_bridge(BridgeCommand::CheckpointList {
                        host_id: hid,
                        thread_id: tid.clone(),
                    });
                    if refresh_home {
                        self.refresh_home_diff();
                        self.fetch_missing_turn_checkpoint_diffs(&tid);
                        self.workbench.files.refresh();
                    }
                    if refresh_bot {
                        self.refresh_bot_workbench_diff();
                    }
                }

                if let Some((tid, completed_cleanly)) = terminal_run_thread {
                    self.handle_thread_run_terminal(&host_id, &tid, completed_cleanly);
                }
            }
            BridgeEvent::ProjectAdded { host_id, project } => {
                let pid = project.id.0.clone();
                let name = project.name.clone();
                self.expanded_projects.insert(pid.clone());
                self.store.apply_event_for_host(
                    &host_id,
                    HostEvent::ProjectChanged {
                        project,
                        removed: false,
                    },
                );
                self.sync_from_store();
                self.select_project(&pid);
                self.show_toast(format!("已添加项目「{name}」"));
            }
            BridgeEvent::ProjectGitProbed {
                project_id,
                is_git,
                branch,
            } => {
                self.project_git_info
                    .entry(project_id.0)
                    .and_modify(|entry| {
                        entry.0 = entry.0 || is_git;
                        if branch.is_some() {
                            entry.1 = branch.clone();
                        }
                    })
                    .or_insert((is_git, branch));
                self.sync_from_store();
            }
            BridgeEvent::WorktreesLoaded {
                project_id,
                worktrees,
            } => {
                if !worktrees.is_empty() {
                    self.project_git_info
                        .entry(project_id.0.clone())
                        .and_modify(|entry| entry.0 = true)
                        .or_insert((true, None));
                }
                self.worktree_refresh_inflight
                    .retain(|(_, pid, _)| pid != &project_id);
                self.store.set_project_worktrees(&project_id, worktrees);
                self.sync_from_store();
                if self.selected_project_id.as_ref() == Some(&project_id.0)
                    && self.selected_worktree_id.is_some()
                    && !self.is_active_workspace_remote()
                {
                    self.select_draft_worktree(self.selected_worktree_id.clone());
                }
            }
            BridgeEvent::WorktreeCreated {
                project_id,
                worktree,
            } => {
                let wt_id = worktree.id.0.clone();
                let label = worktree
                    .branch
                    .clone()
                    .unwrap_or_else(|| worktree.path.clone());
                self.project_git_info
                    .entry(project_id.0.clone())
                    .and_modify(|entry| entry.0 = true)
                    .or_insert((true, None));
                let mut list = self.store.worktrees_for_project(&project_id).to_vec();
                list.retain(|w| w.id != worktree.id);
                list.push(worktree);
                self.store.set_project_worktrees(&project_id, list);
                self.sync_from_store();
                if self.selected_project_id.as_deref() == Some(project_id.0.as_str()) {
                    self.select_draft_worktree(Some(wt_id));
                }
                self.show_toast(format!("已创建并切换到 Worktree「{label}」"));
            }
            BridgeEvent::ThreadSubscribed {
                host_id,
                thread_id,
                snapshot,
            } => {
                let latest = snapshot.latest_seq;
                self.store.apply_thread_subscribe(&thread_id, snapshot);
                self.queue_read_receipt(host_id, thread_id.clone(), latest);
                self.sync_from_store();
                self.fetch_missing_turn_checkpoint_diffs(&thread_id);
                self.ensure_thread_attachments_loaded(&thread_id);
            }
            BridgeEvent::ThreadSubagentsLoaded { thread_id, tasks } => {
                // Ensure any delegated child awaiting human approval/question has its timeline
                // hydrated immediately so the ZCode-style main-chat subagent approval card can
                // appear above the parent composer without requiring the user to open the tab.
                let need_sub_children: Vec<(HostId, ThreadId)> = if self.live_mode {
                    let fallback_host = self
                        .store
                        .thread(&thread_id)
                        .map(|th| th.host_id.clone())
                        .or_else(|| self.local_host_id.clone())
                        .unwrap_or_else(|| HostId("local".to_owned()));
                    tasks
                        .iter()
                        .filter(|task| task.pending_kind.is_some())
                        .filter(|task| {
                            self.store
                                .timeline(&task.child_thread_id)
                                .is_none_or(|tl| tl.pending_requests.is_empty())
                        })
                        .map(|task| {
                            let hid = self
                                .store
                                .thread(&task.child_thread_id)
                                .map(|th| th.host_id.clone())
                                .unwrap_or_else(|| fallback_host.clone());
                            (hid, task.child_thread_id.clone())
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                self.delegated_tasks_by_thread.insert(thread_id.0, tasks);
                for (hid, child_tid) in need_sub_children {
                    self.send_bridge(BridgeCommand::SubagentSubscribe {
                        host_id: hid,
                        thread_id: child_tid,
                    });
                }
            }
            BridgeEvent::SubagentsLoaded { host_id, profiles } => {
                if self.active_thread_host_id() == host_id
                    || self.settings_target_host_id() == host_id
                    || self.subagent_profiles.is_empty()
                {
                    self.subagent_profiles = profiles;
                    self.sync_composer_subagents();
                }
            }
            BridgeEvent::SubagentSaved { profile } => {
                self.subagent_editor.editing_id = None;
                self.show_toast(format!("已保存子代理「{}」", profile.name));
            }
            BridgeEvent::SubagentDeleted { reset_to_default } => {
                self.subagent_editor.editing_id = None;
                self.show_toast(if reset_to_default {
                    "已恢复内置子代理默认配置"
                } else {
                    "已删除自定义子代理"
                });
            }
            BridgeEvent::ThreadEventsLoaded { thread_id, page } => {
                self.store.apply_thread_events(&thread_id, page);
                self.sync_from_store();
                self.fetch_missing_turn_checkpoint_diffs(&thread_id);
                self.ensure_thread_attachments_loaded(&thread_id);
            }
            BridgeEvent::ThreadCreated {
                local_send_id,
                host_id,
                result,
            } => {
                let tid = result.thread.id.0.clone();
                let tid_typed = result.thread.id.clone();
                self.store.apply_event_for_host(
                    &host_id,
                    HostEvent::ThreadChanged {
                        thread: result.thread,
                    },
                );
                // A second creation can start before the first reply arrives.
                // Keep the old thread in the sidebar without stealing the new view.
                if let Some(opt) = self
                    .pending_live_sends
                    .iter_mut()
                    .find(|o| o.id == local_send_id && o.thread_id.is_none())
                {
                    opt.thread_id = Some(tid.clone());
                    opt.run_id = Some(result.run_id);
                }
                self.bind_created_conversation(local_send_id, &tid);
                self.sync_from_store();
                if self.home_view != HomeView::PendingThread(local_send_id) {
                    return;
                }
                self.home_view = HomeView::Thread(tid.clone());
                self.active_thread_tab = "main".into();
                self.sidebar_group_user_folded.clear();
                self.thread_details_popover_open = false;
                self.composer_context_popover_open = false;
                self.composer_subagent_popover_open = false;
                self.sync_workspace_for_thread(&tid);
                self.ensure_thread_attachments_loaded(&tid_typed);
                self.persist_ui_prefs();
            }
            BridgeEvent::ThreadRewoundResult { thread_id, result } => {
                if result.code_restored
                    && matches!(&self.home_view, HomeView::Thread(tid) if tid == &thread_id.0)
                {
                    self.workbench.files.refresh();
                    self.refresh_home_diff();
                    if let Some(th) = self.store.thread(&thread_id).cloned() {
                        self.send_bridge(BridgeCommand::CheckpointList {
                            host_id: th.host_id,
                            thread_id: th.id,
                        });
                    }
                }
                if result.code_restored {
                    self.show_toast("已撤销到该消息并还原代码，可直接修改重发");
                } else if result.rewound {
                    self.show_toast("已撤销到该消息，可直接修改重发");
                } else {
                    self.show_toast("已将消息恢复至输入框");
                }
            }
            BridgeEvent::ThreadForked { host_id, thread } => {
                let forked_id = thread.id.0.clone();
                self.store
                    .apply_event_for_host(&host_id, HostEvent::ThreadChanged { thread });
                self.sync_from_store();
                self.open_thread(&forked_id);
                self.persist_ui_prefs();
                self.show_toast("已从此消息创建分支会话");
            }
            BridgeEvent::ThreadCompacted { thread_id, result } => {
                if matches!(&self.home_view, HomeView::Thread(tid) if tid == &thread_id.0) {
                    self.composer_context_popover_open = false;
                }
                if self.active_bot_thread_id().as_ref().map(|(_, tid)| tid) == Some(&thread_id) {
                    self.bots.composer_context_popover_open = false;
                }
                let toast_msg = if result.compacted {
                    result.message
                } else if result.message.trim().is_empty() {
                    "当前上下文暂无需压缩或该 Agent 暂不支持原生压缩，历史记录未改动".to_owned()
                } else {
                    format!("{}（历史记录未改动）", result.message)
                };
                self.show_toast(toast_msg);
            }
            BridgeEvent::AttachmentsUploaded { uploaded } => {
                for (att_id, payload) in uploaded {
                    if let Some(existing) =
                        self.composer_image_handles.get(&payload.local_id).cloned()
                    {
                        self.attachment_bytes
                            .insert(att_id.0.clone(), Arc::clone(&payload.bytes));
                        self.attachment_images.insert(att_id.0.clone(), existing);
                        self.attachment_read_inflight.remove(&att_id.0);
                    } else {
                        let _ = self.cache_canonical_attachment_bytes(&att_id.0, payload.bytes);
                    }
                }
            }
            BridgeEvent::AttachmentLoaded {
                attachment_id,
                mime_type,
                bytes,
            } => {
                tracing::debug!(
                    attachment_id = %attachment_id.0,
                    %mime_type,
                    bytes = bytes.len(),
                    "loaded image attachment"
                );
                let _ = self.cache_canonical_attachment_bytes(&attachment_id.0, Arc::clone(&bytes));
                let active_tid = match &self.home_view {
                    HomeView::Thread(tid) => Some(tid.as_str()),
                    _ => None,
                };
                let targets: Vec<(String, String, String, bool)> = self
                    .cua_pip
                    .windows
                    .iter()
                    .filter(|w| {
                        w.kind == crate::state::AutomationPreviewKind::ComputerUse
                            && w.latest_attachment_id.as_deref() == Some(attachment_id.0.as_str())
                    })
                    .map(|w| {
                        let update_global = w.active && active_tid == Some(w.thread_id.as_str());
                        (
                            w.thread_id.clone(),
                            w.preview_cache_key(),
                            w.target_app.clone(),
                            update_global,
                        )
                    })
                    .collect();
                for (tid, cache_key, label, update_global) in targets {
                    self.workbench
                        .computer_use_pane
                        .load_agent_preview_png_bytes_for_window(
                            &tid,
                            &cache_key,
                            Arc::clone(&bytes),
                            &label,
                            update_global,
                        );
                }
            }
            BridgeEvent::AttachmentReadFailed { attachment_id } => {
                self.attachment_read_inflight.remove(&attachment_id.0);
            }
            BridgeEvent::CheckpointsLoaded {
                host_id,
                thread_id,
                checkpoints,
            } => {
                if self.bot_workbench_git_target() == Some((&host_id, &thread_id))
                    && let Some(workbench) = &mut self.bot_workbench
                {
                    let panel = &mut workbench.panel;
                    panel.checkpoints = checkpoints
                        .iter()
                        .rev()
                        .map(Self::checkpoint_item)
                        .collect();
                    panel.diff_has_session_checkpoints = panel
                        .checkpoints
                        .iter()
                        .any(|cp| cp.phase == CheckpointPhase::Baseline);
                    if panel.diff_scope == WorkbenchDiffScope::Session
                        && panel.diff_base_checkpoint_id.is_none()
                    {
                        self.refresh_bot_workbench_diff();
                    }
                }
                let owner = self.store.thread(&thread_id).map(|th| &th.host_id);
                let is_active_home = owner == Some(&host_id)
                    && matches!(&self.home_view, HomeView::Thread(tid) if tid == &thread_id.0);
                if owner.is_none_or(|owner| owner == &host_id) {
                    self.store.set_thread_checkpoints(&thread_id, checkpoints);
                }
                if is_active_home {
                    self.sync_active_thread_checkpoints(&thread_id);
                    self.refresh_home_diff();
                    self.fetch_missing_turn_checkpoint_diffs(&thread_id);
                }
            }
            BridgeEvent::CheckpointDiffLoaded {
                host_id,
                thread_id,
                request_id,
                result,
            } => {
                if let Some(request_id) = request_id {
                    if self.bot_workbench_git_target() == Some((&host_id, &thread_id))
                        && let Some(workbench) = &mut self.bot_workbench
                        && workbench.diff_request_id == Some(request_id)
                    {
                        workbench.diff_request_id = None;
                        workbench.panel.pending_diff_scroll_awaiting_load = false;
                        match result {
                            Ok(diff) => workbench.panel.apply_patch_text(&diff.patch, true),
                            Err(error) => {
                                workbench.panel.pending_diff_scroll_path = None;
                                workbench.panel.apply_patch_text("", true);
                                workbench.diff_error = Some(error);
                            }
                        }
                    }
                } else if matches!(&self.home_view, HomeView::Thread(tid) if tid == &thread_id.0)
                    && self
                        .store
                        .thread(&thread_id)
                        .is_some_and(|th| th.host_id == host_id)
                    && let Ok(diff) = result
                {
                    self.workbench.apply_patch_text(&diff.patch, true);
                    self.workbench.pending_diff_scroll_awaiting_load = false;
                }
            }
            BridgeEvent::TurnCheckpointDiffLoaded {
                from_checkpoint_id,
                to_checkpoint_id,
                diff,
            } => {
                let key = (from_checkpoint_id.0, to_checkpoint_id.0);
                self.turn_checkpoint_diffs_in_flight.remove(&key);
                if let Some(res) = diff {
                    self.turn_checkpoint_diffs
                        .insert(key, TurnCheckpointDiff::from_patch(&res.patch));
                }
            }
            BridgeEvent::CheckpointRestored {
                host_id,
                thread_id,
                checkpoint_id,
            } => {
                self.show_toast(format!("已恢复检查点 {}", short_id(&checkpoint_id.0)));
                if matches!(&self.home_view, HomeView::Thread(tid) if tid == &thread_id.0)
                    && self
                        .store
                        .thread(&thread_id)
                        .is_some_and(|th| th.host_id == host_id)
                {
                    self.workbench.confirming_checkpoint_id = None;
                    self.workbench.files.refresh();
                    self.refresh_home_diff();
                }
                if self.bot_workbench_git_target() == Some((&host_id, &thread_id)) {
                    self.refresh_bot_workbench_diff();
                }
            }
            BridgeEvent::AgentCatalogLoaded {
                host_id,
                request_id,
                result,
            } => self.receive_agent_catalog(&host_id, request_id, result),
            BridgeEvent::AcpRegistryPrepared {
                host_id,
                request_id,
                result,
            } => self.receive_registry_prepared(host_id, request_id, result),
            BridgeEvent::AgentCreated {
                host_id,
                command_id,
                result,
            } => self.receive_agent_created(host_id, command_id, result),
            BridgeEvent::AgentReset { host_id, result } => {
                if self.settings_target_host_id() == host_id {
                    match result {
                        Ok(r) => {
                            if !r.visible {
                                self.apply_bridge_event(BridgeEvent::AgentDeleted {
                                    host_id,
                                    instance_id: r.instance_id,
                                });
                            }
                            self.show_toast("已恢复默认设置");
                        }
                        Err(e) => self.show_toast(format!("重置失败 · {e}")),
                    }
                }
            }
            BridgeEvent::AgentsUpdated { host_id, instances } => {
                self.store.set_host_agents(&host_id, instances, None);
                self.invalidate_project_agents(&host_id);
                self.sync_from_store();
                self.sync_composer_subagents();
                self.ensure_selected_agent_valid();
                if self.settings.active_host_id == host_id.0
                    && let Some(probe_id) = self.settings.pending_probe_agent_id.take()
                    && self.settings.agents.iter().any(|a| a.id == probe_id)
                {
                    self.probe_agent_instance(&probe_id);
                }
            }
            BridgeEvent::AgentConfigureFailed {
                host_id,
                instance_id,
                error,
            } => {
                if self.settings_target_host_id() == host_id
                    && instance_id.is_some()
                    && self.settings.pending_auto_auth_instance_id == instance_id
                {
                    self.settings.pending_auto_auth_instance_id = None;
                    let wizard = &mut self.settings.add_agent_wizard;
                    if self.settings.agent_setup.legacy
                        && wizard.open
                        && wizard.awaiting_creation
                        && wizard.created_instance_id == instance_id
                    {
                        wizard.awaiting_creation = false;
                        wizard.created_instance_id = None;
                        wizard.step = AddAgentWizardStep::AuthConfig;
                        self.settings.new_instance_draft.error = Some(error.clone());
                    }
                }
                self.show_toast(error);
            }
            BridgeEvent::AgentConfigured {
                host_id,
                instance,
                select_after_save,
            } => {
                let inst = *instance;
                let inst_id = inst.id.clone();
                self.project_agents.forget_host(&host_id.0);
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    if let Some(existing) = slot.agents.iter_mut().find(|a| a.id == inst_id) {
                        *existing = inst;
                    } else {
                        slot.agents.push(inst);
                    }
                }
                if self.settings.active_host_id == host_id.0 && select_after_save {
                    self.settings.pending_select_agent_id = Some(inst_id.clone());
                }
                self.sync_from_store();
                self.ensure_selected_agent_valid();
                if self.settings.active_host_id == host_id.0
                    && self.settings.pending_auto_auth_instance_id.as_deref()
                        == Some(inst_id.as_str())
                {
                    self.settings.pending_auto_auth_instance_id = None;
                    if self.settings.add_agent_wizard.open
                        && self.settings.add_agent_wizard.step == AddAgentWizardStep::Authenticate
                    {
                        self.settings.add_agent_wizard.awaiting_creation = false;
                        self.settings.add_agent_wizard.created_instance_id = Some(inst_id.clone());
                        self.settings.new_instance_draft = NewInstanceDraft::default();
                    }
                    self.start_agent_auth(&inst_id);
                }
            }
            BridgeEvent::AgentDeleted {
                host_id,
                instance_id,
            } => {
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    slot.agents.retain(|a| a.id != instance_id);
                    self.project_agents.forget_host(&host_id.0);
                }
                if self.settings.active_host_id == host_id.0 {
                    self.settings.agent_probes.remove(&instance_id);
                    if self
                        .settings
                        .agent_auth_flow
                        .as_ref()
                        .is_some_and(|f| f.instance_id == instance_id)
                    {
                        self.settings.agent_auth_flow = None;
                    }
                    if self.settings.pending_select_agent_id.as_deref()
                        == Some(instance_id.as_str())
                    {
                        self.settings.pending_select_agent_id = None;
                    }
                }
                self.sync_from_store();
                self.ensure_selected_agent_valid();
            }
            BridgeEvent::AgentAuthUpdated {
                host_id,
                instance_id,
                login_session_id,
                from_respond,
                result,
            } => {
                if self.settings.active_host_id == host_id.0 {
                    if let Some(ref iid) = instance_id
                        && self.settings.agent_auth_busy_id.as_deref() == Some(iid.as_str())
                    {
                        self.settings.agent_auth_busy_id = None;
                    }
                    match result {
                        Ok(status) => {
                            let status = *status;
                            if self.settings.agent_auth_busy_id.as_deref()
                                == Some(status.instance_id.as_str())
                            {
                                self.settings.agent_auth_busy_id = None;
                            }

                            // Check whether this instance was cancelled while `agent.authStart` was
                            // still in-flight (even if the user also dismissed the panel).
                            let active_matches_instance = self
                                .settings
                                .agent_auth_flow
                                .as_ref()
                                .is_some_and(|f| f.instance_id == status.instance_id);
                            let active_matches_session =
                                self.settings.agent_auth_flow.as_ref().is_some_and(|f| {
                                    f.instance_id == status.instance_id
                                        && (f.login_session_id.is_empty()
                                            || status.login_session_id.is_empty()
                                            || f.login_session_id == status.login_session_id)
                                });
                            let active_cancel_requested = active_matches_session
                                && self.settings.agent_auth_flow.as_ref().is_some_and(|f| {
                                    f.cancel_requested || f.phase == AgentAuthPhase::Cancelled
                                });
                            let pending_cancel = self
                                .settings
                                .pending_cancel_auth_instances
                                .remove(&status.instance_id);

                            let still_running_on_host = matches!(
                                status.phase,
                                AgentAuthPhase::Starting
                                    | AgentAuthPhase::AwaitingBrowser
                                    | AgentAuthPhase::AwaitingCode
                                    | AgentAuthPhase::Verifying
                            );
                            if active_cancel_requested
                                || (pending_cancel && !active_matches_instance)
                            {
                                if still_running_on_host && !status.login_session_id.is_empty() {
                                    self.send_bridge(BridgeCommand::AgentAuthCancel {
                                        host_id: host_id.clone(),
                                        login_session_id: status.login_session_id.clone(),
                                    });
                                }
                                if active_cancel_requested
                                    && let Some(flow) = self.settings.agent_auth_flow.as_mut()
                                {
                                    if !status.login_session_id.is_empty() {
                                        flow.login_session_id = status.login_session_id;
                                    }
                                    flow.phase = AgentAuthPhase::Cancelled;
                                    flow.submitting = false;
                                    flow.cancel_requested = false;
                                    flow.error = None;
                                    flow.message = Some("已取消登录".into());
                                }
                                return;
                            }

                            if let Some(agent) = self
                                .settings
                                .agents
                                .iter_mut()
                                .find(|a| a.id == status.instance_id)
                            {
                                if let Some(st) = status.auth_state {
                                    agent.auth_state = Some(st);
                                }
                                if status.auth_summary.is_some() {
                                    agent.auth_summary.clone_from(&status.auth_summary);
                                }
                                if status.phase == AgentAuthPhase::Succeeded {
                                    agent.can_sign_in = true;
                                    agent.can_sign_out = !agent.config_dir.trim().is_empty()
                                        || agent.shadow_home.is_some();
                                }
                            }

                            // Correlate with any existing active flow so late updates from a
                            // superseded session/instance never clobber the current flow.
                            if let Some(flow) = self.settings.agent_auth_flow.as_mut() {
                                if flow.instance_id != status.instance_id {
                                    if still_running_on_host && !status.login_session_id.is_empty()
                                    {
                                        self.send_bridge(BridgeCommand::AgentAuthCancel {
                                            host_id: host_id.clone(),
                                            login_session_id: status.login_session_id,
                                        });
                                    }
                                    return;
                                }
                                if !flow.login_session_id.is_empty()
                                    && !status.login_session_id.is_empty()
                                    && flow.login_session_id != status.login_session_id
                                {
                                    return;
                                }
                                flow.apply_status(&status);
                            } else {
                                let mut flow =
                                    AgentAuthFlowUiState::starting(status.instance_id.clone());
                                flow.apply_status(&status);
                                self.settings.agent_auth_flow = Some(flow);
                            }
                            match status.phase {
                                AgentAuthPhase::Succeeded => {
                                    self.show_toast("已完成登录，模型列表已刷新");
                                }
                                AgentAuthPhase::Failed => {
                                    self.show_toast(format!(
                                        "登录失败：{}",
                                        status
                                            .message
                                            .as_deref()
                                            .unwrap_or("请检查 CLI 与网络连接")
                                    ));
                                }
                                _ => {}
                            }
                        }
                        Err(err) => {
                            if let Some(flow) = self.settings.agent_auth_flow.as_mut() {
                                let matches_active = match (&login_session_id, &instance_id) {
                                    (Some(sid), _) if !sid.is_empty() => {
                                        flow.login_session_id == *sid
                                    }
                                    (_, Some(iid)) => flow.instance_id == *iid,
                                    _ => false,
                                };
                                if !matches_active {
                                    return;
                                }
                                if flow.cancel_requested || flow.phase == AgentAuthPhase::Cancelled
                                {
                                    self.settings
                                        .pending_cancel_auth_instances
                                        .remove(&flow.instance_id);
                                    flow.cancel_requested = false;
                                    flow.submitting = false;
                                    return;
                                }
                                if self.settings.agent_auth_busy_id.as_deref()
                                    == Some(flow.instance_id.as_str())
                                {
                                    self.settings.agent_auth_busy_id = None;
                                }
                                let err_lower = err.to_ascii_lowercase();
                                let session_gone = err_lower.contains("not found")
                                    || err.contains("不存在")
                                    || err.contains("已结束")
                                    || err.contains("已过期");
                                if from_respond && flow.auth_url.is_some() && !session_gone {
                                    flow.submitting = false;
                                    flow.phase = AgentAuthPhase::AwaitingCode;
                                    flow.error = Some(err);
                                } else {
                                    flow.submitting = false;
                                    flow.phase = AgentAuthPhase::Failed;
                                    flow.error = Some(err.clone());
                                    flow.message = Some(err.clone());
                                    self.show_toast(format!("登录失败：{err}"));
                                }
                            } else if let Some(iid) = instance_id {
                                if self.settings.pending_cancel_auth_instances.remove(&iid) {
                                    return;
                                }
                                if !from_respond && login_session_id.is_none() {
                                    let mut flow = AgentAuthFlowUiState::starting(iid);
                                    flow.phase = AgentAuthPhase::Failed;
                                    flow.error = Some(err.clone());
                                    flow.message = Some(err.clone());
                                    self.settings.agent_auth_flow = Some(flow);
                                    self.show_toast(format!("登录失败：{err}"));
                                }
                            }
                        }
                    }
                }
            }
            BridgeEvent::AgentAuthCancelled {
                host_id,
                login_session_id,
                cancelled,
            } => {
                if cancelled
                    && self.settings.active_host_id == host_id.0
                    && let Some(flow) = self
                        .settings
                        .agent_auth_flow
                        .as_mut()
                        .filter(|f| f.login_session_id == login_session_id)
                {
                    flow.phase = AgentAuthPhase::Cancelled;
                    flow.submitting = false;
                    flow.error = None;
                    flow.message = Some("已取消登录".into());
                }
            }
            BridgeEvent::AgentAuthLoggedOut {
                host_id,
                instance_id,
                result,
            } => {
                if self.settings.active_host_id == host_id.0 {
                    if self.settings.agent_auth_busy_id.as_deref() == Some(instance_id.as_str()) {
                        self.settings.agent_auth_busy_id = None;
                    }
                    match result {
                        Ok(res) => {
                            if let Some(agent) = self
                                .settings
                                .agents
                                .iter_mut()
                                .find(|a| a.id == res.instance_id)
                            {
                                agent.auth_state = Some(res.auth_state);
                                agent.auth_summary = res.auth_summary;
                                agent.can_sign_in = true;
                                agent.can_sign_out = false;
                            }
                            if self
                                .settings
                                .agent_auth_flow
                                .as_ref()
                                .is_some_and(|f| f.instance_id == res.instance_id)
                            {
                                self.settings.agent_auth_flow = None;
                            }
                            self.show_toast("已退出登录");
                        }
                        Err(err) => {
                            self.show_toast(format!("退出登录失败：{err}"));
                        }
                    }
                }
            }
            BridgeEvent::AgentProbed {
                host_id,
                instance_id,
                is_draft,
                result,
            } => {
                if self.settings.active_host_id == host_id.0 {
                    if is_draft {
                        self.settings.custom_acp.probing = false;
                        match result {
                            Ok(probe) => {
                                self.settings.custom_acp.error = None;
                                self.settings.custom_acp.probe_result = Some(probe);
                            }
                            Err(err) => {
                                self.settings.custom_acp.error = Some(err);
                            }
                        }
                    } else if let Some(iid) = instance_id {
                        self.settings.agent_probing_ids.remove(&iid);
                        match result {
                            Ok(probe) => {
                                let msg = if probe.ok {
                                    format!("探测通过（{}ms）", probe.latency_ms)
                                } else {
                                    format!(
                                        "探测失败：{}",
                                        probe.error.as_deref().unwrap_or("连接异常")
                                    )
                                };
                                self.settings.agent_probes.insert(iid, probe);
                                self.show_toast(msg);
                            }
                            Err(err) => self.show_toast(format!("探测 Agent 失败：{err}")),
                        }
                    }
                }
            }
            BridgeEvent::AgentVersionsChecked {
                force_refresh,
                host_id,
                instance_id,
                result,
            } => {
                match &result {
                    Ok(res) => {
                        if let Some(slot) = self.store.host_slot_mut(&host_id) {
                            for (id, info) in &res.versions {
                                if let Some(opt) = slot.agents.iter_mut().find(|a| a.id == *id) {
                                    if let Some(cur) = info
                                        .current_version
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        opt.version = Some(cur.to_owned());
                                    }
                                    opt.version_info = Some(info.clone());
                                }
                            }
                        }
                    }
                    Err(_) if instance_id.is_none() => {
                        self.settings.agent_version_checked_hosts.remove(&host_id.0);
                    }
                    Err(_) => {}
                }
                if self.settings.active_host_id == host_id.0 {
                    if let Some(iid) = &instance_id {
                        self.settings.agent_version_checking_ids.remove(iid);
                    } else {
                        self.settings.agent_version_checking = false;
                    }
                    match result {
                        Ok(res) => {
                            let mut updatable = 0usize;
                            for (id, info) in res.versions {
                                if info.status == AgentVersionStatus::UpdateAvailable
                                    && info.can_update
                                {
                                    updatable += 1;
                                }
                                if let Some(agent) =
                                    self.settings.agents.iter_mut().find(|a| a.id == id)
                                {
                                    if let Some(cur) = info
                                        .current_version
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        agent.version = Some(cur.to_owned());
                                    }
                                    agent.version_info = Some(info);
                                }
                            }
                            if let Some(iid) = instance_id {
                                let msg = self
                                    .settings
                                    .agents
                                    .iter()
                                    .find(|a| a.id == iid)
                                    .and_then(|a| a.version_info.as_ref())
                                    .map(|vi| match vi.status {
                                        AgentVersionStatus::UpdateAvailable => {
                                            if let Some(latest) = vi.latest_version.as_deref() {
                                                format!(
                                                    "发现新版本 v{}",
                                                    latest.trim_start_matches(['v', 'V'])
                                                )
                                            } else {
                                                "发现可用更新".into()
                                            }
                                        }
                                        AgentVersionStatus::Current => "当前已是最新版本".into(),
                                        AgentVersionStatus::Unknown => vi
                                            .message
                                            .clone()
                                            .unwrap_or_else(|| "未能获取远程版本信息".into()),
                                    })
                                    .unwrap_or_else(|| "已完成版本检查".into());
                                self.settings
                                    .agent_version_notices
                                    .insert(iid, (false, msg.clone()));
                                self.show_toast(msg);
                            } else if updatable > 0 {
                                let dedup_count = self.dedup_updatable_agent_ids().len();
                                if dedup_count > 0 {
                                    self.show_toast(format!(
                                        "发现 {dedup_count} 个可更新的 Agent 运行时"
                                    ));
                                }
                            }
                        }
                        Err(err) => {
                            if let Some(iid) = instance_id {
                                self.settings
                                    .agent_version_notices
                                    .insert(iid, (true, err.clone()));
                            }
                            if force_refresh {
                                self.show_toast(format!("检查版本失败：{err}"));
                            }
                        }
                    }
                }
            }
            BridgeEvent::AgentVersionUpdated {
                host_id,
                instance_id,
                target_version,
                result,
            } => {
                if let Ok(res) = &result
                    && let Some(slot) = self.store.host_slot_mut(&host_id)
                {
                    let store_shared_key = slot
                        .agents
                        .iter()
                        .find(|a| a.id == instance_id)
                        .map(agent_option_runtime_key);
                    let next_ver = res
                        .current_version
                        .as_deref()
                        .or(res.version_info.current_version.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    for opt in &mut slot.agents {
                        let same_runtime = opt.id == instance_id
                            || store_shared_key
                                .as_deref()
                                .is_some_and(|k| agent_option_runtime_key(opt) == k);
                        if same_runtime {
                            if let Some(ver) = next_ver {
                                opt.version = Some(ver.to_owned());
                            }
                            opt.version_info = Some(res.version_info.clone());
                        }
                    }
                }
                if self.settings.active_host_id == host_id.0 {
                    self.settings
                        .agent_version_updating_ids
                        .remove(&instance_id);
                    if self.settings.agent_version_updating_ids.is_empty() {
                        self.settings.agent_version_batch_updating = false;
                    }
                    match result {
                        Ok(res) => {
                            let res = *res;
                            let shared_key = self
                                .settings
                                .agents
                                .iter()
                                .find(|a| a.id == instance_id)
                                .map(agent_version_runtime_key);
                            let next_ver = res
                                .current_version
                                .clone()
                                .or_else(|| res.version_info.current_version.clone());
                            for agent in &mut self.settings.agents {
                                let same_runtime = agent.id == instance_id
                                    || shared_key
                                        .as_deref()
                                        .is_some_and(|k| agent_version_runtime_key(agent) == k);
                                if same_runtime {
                                    if let Some(ver) =
                                        next_ver.as_deref().map(str::trim).filter(|s| !s.is_empty())
                                    {
                                        agent.version = Some(ver.to_owned());
                                    }
                                    agent.version_info = Some(res.version_info.clone());
                                }
                            }
                            if target_version.is_some()
                                && self.settings.selected_agent_id.as_deref()
                                    == Some(instance_id.as_str())
                            {
                                self.settings.agent_version_target_input.replace_text("");
                            }
                            self.settings
                                .agent_version_notices
                                .insert(instance_id, (false, res.message.clone()));
                            self.show_toast(res.message);
                            self.refresh_settings_agents();
                        }
                        Err(err) => {
                            self.settings
                                .agent_version_notices
                                .insert(instance_id, (true, err.clone()));
                            self.show_toast(format!("更新版本失败：{err}"));
                        }
                    }
                }
            }
            BridgeEvent::AgentUsageChecked {
                force_refresh,
                host_id,
                instance_id,
                result,
            } => {
                let on_dashboard = self.nav == PrimaryNav::Usage && self.usage_host_id() == host_id;
                let current_settings = self.settings.active_host_id == host_id.0;
                if force_refresh
                    && (current_settings || on_dashboard)
                    && let Err(err) = &result
                {
                    self.show_toast(format!("查询额度失败：{err}"));
                }
                let is_empty_probe_failure = |limits: &pigcode_protocol::AgentUsageLimits| {
                    limits.unavailable_reason
                        == Some(pigcode_protocol::AgentUsageUnavailableReason::ProbeFailed)
                        && limits.windows.is_empty()
                };
                match &result {
                    Ok(res) => {
                        if let Some(slot) = self.store.host_slot_mut(&host_id) {
                            for (id, snap) in &res.usage {
                                if let Some(opt) = slot.agents.iter_mut().find(|a| a.id == *id) {
                                    let keep_existing = is_empty_probe_failure(&snap.limits)
                                        && opt
                                            .usage_limits
                                            .as_ref()
                                            .is_some_and(|prev| !prev.windows.is_empty());
                                    if !keep_existing {
                                        opt.usage_limits = Some(snap.limits.clone());
                                    }
                                }
                            }
                        }
                        for (id, snap) in &res.usage {
                            self.settings
                                .agent_local_usage_cache
                                .insert((host_id.0.clone(), id.clone()), snap.local_usage.clone());
                        }
                    }
                    Err(_) if instance_id.is_none() => {
                        self.settings.agent_usage_checked_hosts.remove(&host_id.0);
                    }
                    Err(_) => {}
                }
                if instance_id.is_none() {
                    self.usage.pending_quota_hosts.remove(&host_id);
                }
                if current_settings {
                    if let Some(iid) = &instance_id {
                        self.settings.agent_usage_checking_ids.remove(iid);
                    } else {
                        self.settings.agent_usage_checking = false;
                    }
                    match result {
                        Ok(res) => {
                            let mut single_probe_error: Option<String> = None;
                            for (id, snap) in res.usage {
                                let probe_failed = is_empty_probe_failure(&snap.limits);
                                if probe_failed {
                                    let err_msg = snap
                                        .limits
                                        .message
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("暂时无法获取订阅配额")
                                        .to_owned();
                                    self.settings
                                        .agent_usage_errors
                                        .insert(id.clone(), err_msg.clone());
                                    if instance_id.as_deref() == Some(id.as_str()) {
                                        single_probe_error = Some(err_msg);
                                    }
                                } else {
                                    self.settings.agent_usage_errors.remove(&id);
                                }
                                if let Some(agent) =
                                    self.settings.agents.iter_mut().find(|a| a.id == id)
                                {
                                    let keep_existing = probe_failed
                                        && agent
                                            .usage_limits
                                            .as_ref()
                                            .is_some_and(|prev| !prev.windows.is_empty());
                                    if !keep_existing {
                                        agent.usage_limits = Some(snap.limits);
                                    }
                                    agent.local_usage = Some(snap.local_usage);
                                }
                            }
                            if force_refresh && instance_id.is_some() {
                                if let Some(err_msg) = single_probe_error {
                                    self.show_toast(format!("查询额度失败：{err_msg}"));
                                } else {
                                    self.show_toast("已刷新 Agent 额度与用量");
                                }
                            }
                        }
                        Err(err) => {
                            if let Some(iid) = instance_id {
                                self.settings.agent_usage_errors.insert(iid, err);
                            }
                        }
                    }
                }
            }
            BridgeEvent::UsageSummaryLoaded {
                host_id,
                request_id,
                result,
            } => {
                if self.usage.request_id == request_id && self.usage_host_id() == host_id {
                    self.usage.loading = false;
                    self.usage.last_auto_refresh_at = Instant::now();
                    match result {
                        Ok(summary) => {
                            self.usage.page = summary.page;
                            if let Some(query) = &mut self.usage.query {
                                query.page = summary.page;
                                query.sort_by = self.usage.sort_by;
                            }
                            if let Some(ref sel) = self.usage.selected_log_id
                                && !summary.recent_logs.iter().any(|l| l.id == *sel)
                            {
                                self.usage.selected_log_id = None;
                            }
                            self.usage.summary = Some(summary);
                            self.usage.error = None;
                        }
                        Err(err) => {
                            // Keep controls aligned with the last page still
                            // shown. The failed action must be retryable.
                            if self.usage.summary.is_some()
                                && let Some(query) = &self.usage.query
                            {
                                self.usage.page = query.page;
                                self.usage.sort_by = query.sort_by;
                            }
                            self.usage.error = Some(err);
                        }
                    }
                }
            }
            BridgeEvent::AgentDefaultsLoaded { host_id, result } => {
                if let Ok(defaults) = result
                    && self.agent_defaults_by_host.get(&host_id.0) != Some(&defaults)
                {
                    self.agent_defaults_by_host
                        .insert(host_id.0.clone(), defaults);
                    self.invalidate_project_agents(&host_id);
                }
            }
            BridgeEvent::AgentDefaultsUpdated { host_id, result } => match result {
                Ok(defaults) => {
                    self.agent_defaults_by_host
                        .insert(host_id.0.clone(), defaults);
                    self.invalidate_project_agents(&host_id);
                    if self.settings_target_host_id() == host_id {
                        self.show_toast("已保存 Agent 设置");
                    }
                    if host_id.0 == self.selected_host_id && self.selected_project_id.is_none() {
                        self.request_draft_options_for_active_project();
                    }
                }
                Err(err) => {
                    self.show_toast(format!("保存 Agent 设置失败 · {err}"));
                }
            },
            BridgeEvent::DraftOptionsLoaded {
                host_id,
                project_id,
                result,
            } => {
                if let Ok(draft) = result {
                    self.receive_agent_draft(host_id, project_id, draft);
                }
            }
            BridgeEvent::AcpRegistryLoaded { host_id, result } => {
                if self.settings.active_host_id == host_id.0 {
                    self.settings.acp_registry_loading = false;
                    match result {
                        Ok(res) => {
                            self.settings.acp_registry_entries = res.entries;
                            self.settings.acp_registry_host_platform = Some(res.host_platform);
                            self.settings.acp_registry_from_cache = res.from_cache;
                            self.settings.acp_registry_warning = res.warning;
                        }
                        Err(err) => {
                            self.settings.acp_registry_warning =
                                Some(format!("加载 ACP 官方目录失败：{err}"));
                        }
                    }
                }
            }
            BridgeEvent::AcpRegistryInstalled {
                host_id,
                registry_id,
                result,
            } => {
                self.settings
                    .acp_registry_installing_ids
                    .remove(&registry_id);
                if self.settings.active_host_id == host_id.0 {
                    match result {
                        Ok(installed) => {
                            let installed = *installed;
                            let new_id = installed.instance.id.clone();
                            let name = installed.instance.display_name.clone();
                            self.settings
                                .agent_probes
                                .insert(new_id.clone(), installed.probe);
                            self.settings.pending_select_agent_id = Some(new_id.clone());
                            self.settings.pending_probe_agent_id = Some(new_id);
                            if self.settings.add_agent_wizard.open
                                && self.settings.add_agent_wizard.step
                                    == AddAgentWizardStep::SelectType
                            {
                                self.settings.add_agent_wizard.open = false;
                            }
                            self.show_toast(format!("已安装「{name}」，正在刷新探测…"));
                        }
                        Err(err) => {
                            self.show_toast(format!("安装「{registry_id}」失败：{err}"));
                        }
                    }
                }
            }
            BridgeEvent::AcpRegistryUninstalled {
                host_id,
                instance_id,
                result,
            } => {
                self.settings
                    .acp_registry_installing_ids
                    .remove(&instance_id);
                if self.settings.active_host_id == host_id.0 {
                    match result {
                        Ok(()) => {
                            self.settings.agent_probes.remove(&instance_id);
                            self.show_toast("已卸载 ACP 目录 Agent");
                        }
                        Err(err) => self.show_toast(format!("卸载失败：{err}")),
                    }
                }
            }
            BridgeEvent::McpListLoaded {
                host_id,
                project_id,
                for_composer,
                result,
            } => match result {
                Ok(res) => {
                    if for_composer {
                        let active_host = self.active_composer_host_id();
                        let active_proj = self.active_composer_project_id();
                        let proj_matches =
                            project_id.as_ref().map(|p| p.0.as_str()) == active_proj.as_deref();
                        if active_host == host_id.0 && proj_matches {
                            self.composer.available_mcps = res.servers;
                        }
                    } else {
                        let proj_matches = project_id.as_ref().map(|p| p.0.as_str())
                            == self.settings.mcp_project_id.as_deref();
                        if self.settings.active_host_id == host_id.0 && proj_matches {
                            self.settings.mcp_loading = false;
                            self.settings.mcp_error = None;
                            let active_host = self.active_composer_host_id();
                            let active_proj = self.active_composer_project_id();
                            if active_host == host_id.0
                                && project_id.as_ref().map(|p| p.0.as_str())
                                    == active_proj.as_deref()
                            {
                                self.composer.available_mcps = res.servers.clone();
                            }
                            self.settings.mcp_servers = res.servers;
                            self.settings.mcp_discovered_files = res.discovered_files;
                        }
                    }
                }
                Err(err) => {
                    if !for_composer
                        && self.settings.active_host_id == host_id.0
                        && project_id.as_ref().map(|p| p.0.as_str())
                            == self.settings.mcp_project_id.as_deref()
                    {
                        self.settings.mcp_loading = false;
                        self.settings.mcp_error = Some(err);
                    }
                }
            },
            BridgeEvent::McpSaveFailed {
                host_id,
                request_id,
                probe_id,
                error,
            } => {
                if self.settings.active_host_id == host_id.0 {
                    if let Some(id) = probe_id
                        && self.settings.mcp_pending_probes.get(&id) == Some(&request_id)
                    {
                        self.settings.mcp_pending_probes.remove(&id);
                    }
                    if self.settings.mcp_editor.pending_request == Some(request_id) {
                        self.settings.mcp_editor.pending_request = None;
                        self.settings.mcp_editor.error = Some(error);
                    } else if self.settings.mcp_import.pending_request == Some(request_id) {
                        self.settings.mcp_import.pending_request = None;
                        self.settings.mcp_import.error = Some(error);
                    } else {
                        self.show_toast(error);
                    }
                }
            }
            BridgeEvent::McpUpserted {
                host_id,
                server,
                request_id,
                probe_after_save,
                list_project_id,
            } => {
                if self.settings.active_host_id == host_id.0 {
                    let owns_editor = self.settings.mcp_editor.pending_request == Some(request_id);
                    let pending = self.settings.mcp_pending_probes.get(&server.id).copied();
                    // Editing invalidates old probes when submitted. A newer manual
                    // probe (possibly for a different project) now owns its row.
                    if list_project_id.as_ref().map(|p| p.0.as_str())
                        == self.settings.mcp_project_id.as_deref()
                        && (pending == Some(request_id) || (pending.is_none() && owns_editor))
                    {
                        if probe_after_save {
                            self.settings
                                .mcp_pending_probes
                                .insert(server.id.clone(), request_id);
                        }
                        if let Some(entry) = self
                            .settings
                            .mcp_servers
                            .iter_mut()
                            .find(|s| s.id == server.id)
                        {
                            entry.last_probe = None;
                        }
                    }
                    if owns_editor {
                        self.close_mcp_modal();
                    }
                    self.settings.mcp_expanded_ids.insert(server.id.clone());
                    self.show_toast(format!("已保存 MCP 服务器「{}」", server.name));
                }
            }
            BridgeEvent::McpProbed {
                host_id,
                id,
                request_id,
                result,
            } => {
                if self.settings.active_host_id == host_id.0
                    && self.settings.mcp_pending_probes.get(&id) == Some(&request_id)
                {
                    self.settings.mcp_pending_probes.remove(&id);
                    match result {
                        Ok(probe) => {
                            let ok = probe.ok;
                            let tools_len = probe.tools.len();
                            let latency = probe.latency_ms;
                            let err_text = probe.error.clone();
                            if let Some(entry) =
                                self.settings.mcp_servers.iter_mut().find(|s| s.id == id)
                            {
                                entry.last_probe = Some(probe);
                            }
                            self.settings.mcp_expanded_ids.insert(id);
                            if ok {
                                self.show_toast(format!(
                                    "探测通过：{tools_len} 个工具 · {latency}ms"
                                ));
                            } else {
                                self.show_toast(format!(
                                    "探测失败：{}",
                                    err_text.as_deref().unwrap_or("连接异常")
                                ));
                            }
                        }
                        Err(err) => self.show_toast(format!("MCP 探测失败：{err}")),
                    }
                }
            }
            BridgeEvent::McpImported {
                host_id,
                request_id,
                imported_ids,
                skipped,
            } => {
                if self.settings.active_host_id == host_id.0 {
                    let imported = imported_ids.len();
                    for id in imported_ids {
                        self.settings.mcp_pending_probes.remove(&id);
                    }
                    if request_id.is_some()
                        && self.settings.mcp_import.pending_request == request_id
                    {
                        self.close_mcp_modal();
                    }
                    if skipped > 0 {
                        self.show_toast(format!("已导入 {imported} 个服务器（跳过 {skipped} 个）"));
                    } else {
                        self.show_toast(format!("已导入 {imported} 个 MCP 服务器"));
                    }
                }
            }
            BridgeEvent::SkillListLoaded {
                host_id,
                project_id,
                for_composer,
                result,
            } => match result {
                Ok(res) => {
                    if project_id.is_none() {
                        self.bots
                            .skills_by_host
                            .insert(host_id.clone(), res.skills.clone());
                    }
                    if for_composer {
                        let active_host = self.active_composer_host_id();
                        let active_proj = self.active_composer_project_id();
                        let proj_matches =
                            project_id.as_ref().map(|p| p.0.as_str()) == active_proj.as_deref();
                        if active_host == host_id.0 && proj_matches {
                            self.composer.available_skills = res.skills.clone();
                        }
                    }
                    let settings_proj_matches = project_id.as_ref().map(|p| p.0.as_str())
                        == self.settings.skills_project_id.as_deref();
                    if !for_composer
                        && self.settings.active_host_id == host_id.0
                        && settings_proj_matches
                    {
                        self.settings.skills_loading = false;
                        self.settings.skills_error = None;
                        self.settings.skills = res.skills.clone();
                    }
                    if !for_composer && self.settings.active_host_id == host_id.0 {
                        // Also keep composer candidates fresh when looking at the same host/project.
                        let active_host = self.active_composer_host_id();
                        let active_proj = self.active_composer_project_id();
                        let proj_matches =
                            project_id.as_ref().map(|p| p.0.as_str()) == active_proj.as_deref();
                        if active_host == host_id.0 && proj_matches {
                            self.composer.available_skills = res.skills;
                        }
                    }
                }
                Err(err) => {
                    let settings_proj_matches = project_id.as_ref().map(|p| p.0.as_str())
                        == self.settings.skills_project_id.as_deref();
                    if !for_composer
                        && self.settings.active_host_id == host_id.0
                        && settings_proj_matches
                    {
                        self.settings.skills_loading = false;
                        self.settings.skills_error = Some(err);
                    }
                }
            },
            BridgeEvent::SkillReadLoaded { host_id, result } => {
                if self.settings.active_host_id == host_id.0 {
                    match result {
                        Ok(detail) => self.populate_skill_editor_from_detail(detail),
                        Err(err) => self.show_toast(format!("读取 Skill 失败：{err}")),
                    }
                }
            }
            BridgeEvent::SkillSaved { host_id, skill } => {
                if self.settings.active_host_id == host_id.0 {
                    self.settings.skill_editor.open = false;
                    self.settings.skill_editor.error = None;
                    self.show_toast(format!("已保存 Skill「{}」", skill.name));
                }
                self.refresh_composer_skills();
            }
            BridgeEvent::SkillImportFolderPicked(path) => {
                self.settings
                    .skill_import
                    .source_path_edit
                    .replace_text(&path);
                self.settings.skill_import.error = None;
            }
            BridgeEvent::HostNameUpdated { host_id, host_name } => {
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    slot.summary.name = host_name.clone();
                }
                if self.settings.active_host_id == host_id.0 {
                    self.settings.host_name_edit.replace_text(&host_name);
                }
                self.sync_from_store();
            }
            BridgeEvent::RelayUpdated {
                host_id,
                view,
                toast,
            } => {
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    slot.relay_view = Some(view);
                }
                self.sync_from_store();
                if let Some(msg) = toast {
                    self.show_toast(msg);
                }
            }
            BridgeEvent::PairingStarted {
                host_id,
                request_id,
                started,
                view,
            } => {
                self.pairing_started(host_id, request_id, started, view);
            }
            BridgeEvent::PairingStartFailed { request_id, error } => {
                if self.settings.pairing_pending == Some(request_id) {
                    self.settings.pairing_pending = None;
                    self.show_toast(format!("无法生成配对邀请：{error}"));
                }
            }
            BridgeEvent::PairingViewUpdated {
                host_id,
                session_id,
                view,
            } => {
                self.update_pairing_view(&host_id, &session_id, view);
            }
            BridgeEvent::PairingConfirmed {
                host_id,
                session_id,
                result,
                devices,
            } => {
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    if let Some(devices) = devices {
                        slot.devices = devices;
                    } else if let Some(device) = &result.device {
                        slot.devices.retain(|d| d.device_id != device.device_id);
                        slot.devices.push(device.clone());
                    }
                    if slot
                        .pairing_view
                        .as_ref()
                        .and_then(|v| v.session_id.as_ref())
                        == Some(&session_id)
                    {
                        slot.pairing_view = None;
                    }
                }
                if self
                    .settings
                    .active_pairing
                    .as_ref()
                    .is_some_and(|a| a.host_id == host_id && a.started.session_id == session_id)
                {
                    self.settings.active_pairing = None;
                }
                self.sync_from_store();
                if result.approved {
                    let dev_name = result.device.as_ref().map_or("新设备", |d| d.name.as_str());
                    self.show_toast(format!("已配对设备「{dev_name}」"));
                }
            }
            BridgeEvent::DevicesUpdated { host_id, devices } => {
                if let Some(slot) = self.store.host_slot_mut(&host_id) {
                    slot.devices = devices;
                }
                self.sync_from_store();
            }
            BridgeEvent::RemotePairingAwaitingApproval {
                request_id,
                host_name,
                verification_code,
            } => {
                if self
                    .settings
                    .remote_pairing_request
                    .as_ref()
                    .is_some_and(|(id, _)| *id == request_id)
                {
                    self.settings.remote_pairing_banner =
                        Some(RemotePairingBanner::AwaitingApproval {
                            host_name,
                            verification_code,
                        });
                }
            }
            BridgeEvent::RemotePairingFinished { request_id, result } => {
                if self
                    .settings
                    .remote_pairing_request
                    .as_ref()
                    .is_none_or(|(id, _)| *id != request_id)
                {
                    return;
                }
                self.settings.remote_pairing_request = None;
                match result {
                    Ok(()) => self.close_remote_host_dialog(true),
                    Err(err) => {
                        self.settings.remote_pairing_banner =
                            Some(RemotePairingBanner::Failed(err.clone()));
                        self.show_toast(format!("远程主机配对失败：{err}"));
                    }
                }
            }
            BridgeEvent::RemoteHostRemoved(host_id) => {
                self.forget_remote_terminals(&host_id);
                self.project_agents.forget_host(&host_id.0);
                self.agent_defaults_by_host.remove(&host_id.0);
                self.store.remove_host(&host_id);
                self.cleanup_removed_host_bots_state(&host_id);
                let fallback = self.selected_host_id == host_id.0;
                if fallback && let Some(local) = &self.local_host_id {
                    self.switch_draft_host(&local.0.clone());
                }
                self.sync_from_store();
                if fallback {
                    self.bind_local_workspace();
                    if self.selected_project_id.is_none() {
                        self.clear_local_workspace();
                        self.selected_host_name = self
                            .host_meta(&self.selected_host_id)
                            .map_or_else(|| "本机".to_owned(), |h| h.name.clone());
                    }
                }
                self.send_bridge(BridgeCommand::SaveOfflineSnapshot(
                    self.store.export_remote_snapshot(),
                ));
                self.show_toast("已移除远程主机");
            }
            BridgeEvent::ProjectTerminalOpened { request_id, result } => {
                self.finish_project_terminal(request_id, result);
            }
            BridgeEvent::RemoteTerminalOutput {
                host_id,
                session_id,
                data,
            } => {
                self.remote_terminal_output(&host_id, &session_id, data.as_deref());
            }
            BridgeEvent::WorkspaceGitFailed { request_id, error } => {
                if self.workbench.workspace_git_request == Some(request_id) {
                    self.workbench.workspace_git_request = None;
                    self.show_toast(error);
                }
            }
            BridgeEvent::WorkspaceGitLoaded {
                root,
                request_id,
                is_git_repo,
                branch,
                branches,
                diff,
                checkout_notice,
            } => {
                if self.workbench.workspace_git_request != Some(request_id)
                    || self.workbench.files.root != root
                {
                    return;
                }
                self.workbench.workspace_git_request = None;
                if let Some(notice) = checkout_notice {
                    self.show_toast(notice);
                }
                let root_str = root.to_string_lossy().into_owned();
                let mut touched_project = false;
                for proj in &self.projects {
                    if proj.root_path.as_deref() == Some(root_str.as_str()) {
                        self.project_git_info
                            .entry(proj.id.clone())
                            .and_modify(|entry| {
                                entry.0 = entry.0 || is_git_repo;
                                if branch.is_some() {
                                    entry.1 = branch.clone();
                                }
                            })
                            .or_insert((is_git_repo, branch.clone()));
                        touched_project = true;
                    }
                }
                self.workspace_is_git = is_git_repo;
                self.selected_branch = branch.unwrap_or_default();
                self.workspace_branches = branches;
                // Branch metadata is useful everywhere. A draft refresh must
                // never replace an explicit checkpoint or a thread-scoped diff.
                if self.workbench.diff_base_checkpoint_id.is_none()
                    && (!matches!(self.home_view, HomeView::Thread(_))
                        || self.workbench.diff_scope == WorkbenchDiffScope::Workspace)
                {
                    self.workbench.refresh_diff(diff);
                }
                if touched_project {
                    self.sync_from_store();
                }
            }
            BridgeEvent::SendAccepted { local_id, run_id } => {
                if let Some(opt) = self
                    .pending_live_sends
                    .iter_mut()
                    .find(|item| item.id == local_id)
                {
                    opt.run_id = Some(run_id);
                    // An echo or the same text from a second device can precede
                    // this receipt. Resolve the authoritative run before reuse.
                    opt.matched_seq = None;
                    self.reconcile_live_sends();
                }
                if let Some(sent) = self.bots.pending_bot_sends.remove(&local_id)
                    && let Some(mut task) = self
                        .store
                        .bots()
                        .tasks_for_bot(&sent.host_id, &sent.bot_id)
                        .iter()
                        .find(|task| {
                            task.thread_id == sent.thread_id && task.has_conversation != Some(true)
                        })
                        .cloned()
                {
                    task.has_conversation = Some(true);
                    self.store
                        .bots_mut()
                        .apply_event(&sent.host_id, &HostEvent::BotTaskChanged { task });
                }
            }
            BridgeEvent::SendFailed { local_id, error } => {
                if let Some(mut snap) = self.bots.pending_bot_sends.remove(&local_id) {
                    snap.error = Some(error.clone());
                    self.restore_failed_bot_send(snap);
                }
                let removed = self
                    .pending_live_sends
                    .iter()
                    .position(|o| o.id == local_id)
                    .map(|idx| self.pending_live_sends.remove(idx));
                if let Some(opt) = removed {
                    self.restore_unsent(opt);
                }
                self.show_toast(error);
            }
            BridgeEvent::RunSteerOutcome {
                local_steer_id,
                thread_id,
                steered,
                error,
            } => {
                self.handle_run_steer_outcome(local_steer_id, thread_id, steered, error);
            }
            BridgeEvent::HostStatusLoaded { host_id, status } => {
                self.settings.host_m3_status.insert(host_id.0, status);
            }
            BridgeEvent::AppUpdateChecked { silent, result } => match result {
                Ok(AppUpdateCheckOutcome::UpToDate { latest_version, .. }) => {
                    self.settings.app_update.phase = AppUpdatePhase::UpToDate { latest_version };
                    if !silent {
                        self.show_toast("当前已是最新版本");
                    }
                }
                Ok(AppUpdateCheckOutcome::UpdateAvailable(release)) => {
                    let ver = release.version.clone();
                    self.settings.app_update.phase = AppUpdatePhase::Available(release);
                    if !silent {
                        self.show_toast(format!("发现新版本 v{ver}"));
                    }
                }
                Err(err) => {
                    if silent {
                        if matches!(self.settings.app_update.phase, AppUpdatePhase::Checking) {
                            self.settings.app_update.phase = AppUpdatePhase::Idle;
                        }
                    } else {
                        self.settings.app_update.phase = AppUpdatePhase::Error(err);
                    }
                }
            },
            BridgeEvent::AppUpdateDownloadProgress {
                downloaded_bytes,
                total_bytes,
            } => {
                if let AppUpdatePhase::Downloading {
                    downloaded_bytes: ref mut done,
                    total_bytes: ref mut total,
                    ..
                } = self.settings.app_update.phase
                {
                    *done = downloaded_bytes;
                    if total_bytes.is_some() {
                        *total = total_bytes;
                    }
                }
            }
            BridgeEvent::AppUpdateDownloaded { result } => match result {
                Ok(download) => {
                    let release = self.settings.app_update.available_release().cloned();
                    let name = download.file_name.clone();
                    let verified = download.verified_checksum;
                    if let Some(release) = release {
                        self.settings.app_update.phase =
                            AppUpdatePhase::Downloaded { release, download };
                    } else {
                        self.settings.app_update.phase = AppUpdatePhase::Idle;
                    }
                    self.show_toast(if verified {
                        format!("已下载并完成 SHA-256 校验：{name}")
                    } else {
                        format!("更新包已下载：{name}")
                    });
                }
                Err(err) => {
                    self.settings.app_update.phase = AppUpdatePhase::Error(err.clone());
                    self.show_toast(err);
                }
            },
            event @ (BridgeEvent::BotListLoaded { .. }
            | BridgeEvent::BotDetailLoaded { .. }
            | BridgeEvent::BotCreated { .. }
            | BridgeEvent::BotUpdated { .. }
            | BridgeEvent::BotDeleted { .. }
            | BridgeEvent::BotSoulLoaded { .. }
            | BridgeEvent::BotSoulSaved { .. }
            | BridgeEvent::BotMemoryLoaded { .. }
            | BridgeEvent::BotMemorySaved { .. }
            | BridgeEvent::BotTasksLoaded { .. }
            | BridgeEvent::BotTaskCreated { .. }
            | BridgeEvent::BotTerminalOpened { .. }
            | BridgeEvent::BotWorkspaceLoaded { .. }
            | BridgeEvent::BotTaskArchived { .. }
            | BridgeEvent::BotItemsLoaded { .. }
            | BridgeEvent::BotItemsLoadFailed { .. }
            | BridgeEvent::BotItemAnswered { .. }
            | BridgeEvent::BotItemSnoozed { .. }
            | BridgeEvent::BotRoutinesLoaded { .. }
            | BridgeEvent::HomeScheduleSaved { .. }
            | BridgeEvent::BotRoutineUpserted { .. }
            | BridgeEvent::BotRoutineToggled { .. }
            | BridgeEvent::BotRoutineRunNowDone { .. }
            | BridgeEvent::BotRoutineDeleted { .. }
            | BridgeEvent::BotEstopUpdated { .. }
            | BridgeEvent::BotLearningsLoaded { .. }
            | BridgeEvent::BotLearningReviewed { .. }
            | BridgeEvent::BotLearningDecided { .. }
            | BridgeEvent::BotLearningGuardsCleared { .. }
            | BridgeEvent::BotSkillsLoaded { .. }
            | BridgeEvent::BotSkillDeleted { .. }
            | BridgeEvent::BotConnectorsLoaded { .. }
            | BridgeEvent::BotConnectorUpserted { .. }
            | BridgeEvent::BotConnectorDeleted { .. }
            | BridgeEvent::BotConnectorTested { .. }
            | BridgeEvent::BotConnectorEventsLoaded { .. }
            | BridgeEvent::BotConnectorPairingsLoaded { .. }
            | BridgeEvent::BotConnectorPairingResolved { .. }
            | BridgeEvent::BotChannelsLoaded { .. }
            | BridgeEvent::BotChannelCreated { .. }
            | BridgeEvent::BotChannelUpdated { .. }
            | BridgeEvent::BotChannelDeleted { .. }
            | BridgeEvent::BotChannelMessagesLoaded { .. }
            | BridgeEvent::BotChannelSent { .. }
            | BridgeEvent::BotChannelRetried { .. }) => {
                self.apply_bot_bridge_event(event);
            }
            BridgeEvent::Toast(msg) | BridgeEvent::Error(msg) => self.show_toast(msg),
            // All `BridgeEvent::Kb*` variants are intercepted earlier by `kb_apply_bridge_event`.
            BridgeEvent::KbListLoaded { .. }
            | BridgeEvent::KbAskReturned { .. }
            | BridgeEvent::KbManualReturned { .. }
            | BridgeEvent::KbReviewReturned { .. }
            | BridgeEvent::KbSetupReturned { .. }
            | BridgeEvent::KbListFailed { .. }
            | BridgeEvent::KbTreeFailed { .. }
            | BridgeEvent::KbFolderPicked { .. }
            | BridgeEvent::KbMutated { .. }
            | BridgeEvent::KbConfigured { .. }
            | BridgeEvent::KbImportCompleted { .. }
            | BridgeEvent::KbImportFailed { .. }
            | BridgeEvent::KbUnregistered { .. }
            | BridgeEvent::KbReindexed { .. }
            | BridgeEvent::KbTreeLoaded { .. }
            | BridgeEvent::KbNoteLoaded { .. }
            | BridgeEvent::KbWorkspaceLoaded(_)
            | BridgeEvent::KbLocalReady(_)
            | BridgeEvent::KbLocalWritten { .. }
            | BridgeEvent::KbWorkspaceSaved { .. }
            | BridgeEvent::KbPageLoaded { .. }
            | BridgeEvent::KbNoteCreated { .. }
            | BridgeEvent::KbNoteCreateFailed { .. }
            | BridgeEvent::KbNoteCopySaved { .. }
            | BridgeEvent::KbCaptured { .. }
            | BridgeEvent::KbNoteUpdated { .. }
            | BridgeEvent::KbNoteConflict { .. }
            | BridgeEvent::KbNoteSaveFailed { .. }
            | BridgeEvent::KbNoteRenamed { .. }
            | BridgeEvent::KbNoteRenameFailed { .. }
            | BridgeEvent::KbNoteDeleted { .. }
            | BridgeEvent::KbNoteRestored { .. }
            | BridgeEvent::KbTrashLoaded { .. }
            | BridgeEvent::KbTrashPurged { .. }
            | BridgeEvent::KbHistoryLoaded { .. }
            | BridgeEvent::KbHistoryDiffLoaded { .. }
            | BridgeEvent::KbHistoryRestored { .. }
            | BridgeEvent::KbSearchLoaded { .. }
            | BridgeEvent::KbLinksLoaded { .. }
            | BridgeEvent::KbTypesLoaded { .. }
            | BridgeEvent::KbTypeMutated { .. }
            | BridgeEvent::KbGraphLocalLoaded { .. }
            | BridgeEvent::KbGraphGlobalLoaded { .. }
            | BridgeEvent::KbTasksLoaded { .. }
            | BridgeEvent::KbTaskSaved { .. }
            | BridgeEvent::KbViewsLoaded { .. }
            | BridgeEvent::KbBoardReturned(_)
            | BridgeEvent::KbViewQueried { .. }
            | BridgeEvent::KbViewMutated { .. }
            | BridgeEvent::KbViewSettingsSaved { .. }
            | BridgeEvent::KbNotePropertiesPatched { .. }
            | BridgeEvent::KbDistillPreviewLoaded { .. }
            | BridgeEvent::KbDistillCommitted { .. }
            | BridgeEvent::KbTemplatesLoaded { .. }
            | BridgeEvent::KbBookmarksLoaded { .. }
            | BridgeEvent::KbAssetLoaded { .. }
            | BridgeEvent::KbImagesUploaded { .. }
            | BridgeEvent::KbAssetFailed { .. } => {}
        }
    }

    /// Rebuilds derived UI collections (`hosts`, `projects`, `threads`, `settings`, `checkpoints`)
    /// directly from the authoritative `ClientStore`.
    pub fn sync_from_store(&mut self) {
        if !self.live_mode {
            return;
        }
        self.reconcile_live_sends();
        self.sync_approval_deny_feedback_target();

        // 1. Hosts (local first, then remotes alphabetically).
        let mut slots: Vec<_> = self.store.host_slots().collect();
        slots.sort_by(|a, b| {
            b.summary
                .is_local
                .cmp(&a.summary.is_local)
                .then_with(|| a.summary.name.cmp(&b.summary.name))
        });

        self.hosts = slots
            .iter()
            .enumerate()
            .map(|(idx, slot)| {
                let default_dot = if slot.summary.is_local {
                    HostDotColor::Blue
                } else {
                    HostDotColor::ALL[(idx % (HostDotColor::ALL.len() - 1)) + 1]
                };
                let dot = self
                    .host_colors
                    .get(&slot.summary.id.0)
                    .copied()
                    .unwrap_or(default_dot);
                let channel_label = if slot.online {
                    slot.channel.label().to_owned()
                } else {
                    slot.last_error
                        .clone()
                        .unwrap_or_else(|| HostChannel::OfflineCache.label().to_owned())
                };
                HostUiMeta {
                    id: slot.summary.id.0.clone(),
                    name: slot.summary.name.clone(),
                    is_local: slot.summary.is_local,
                    online: slot.online,
                    channel_label,
                    dot,
                }
            })
            .collect();

        if !self.hosts.is_empty()
            && !self
                .hosts
                .iter()
                .any(|h| h.id == self.settings.active_host_id)
        {
            self.reset_settings_host(self.hosts[0].id.clone(), self.hosts[0].name.clone());
        }

        // 2. Projects (local host projects first, then remote projects by name).
        let projects_with_worktree_threads: HashSet<_> = self
            .store
            .threads()
            .filter(|thread| thread.worktree_id.is_some())
            .map(|thread| &thread.project_id)
            .collect();
        let mut projects: Vec<ProjectUiItem> = self
            .store
            .projects()
            .map(|p| {
                let hid = self
                    .store
                    .project_host(&p.id)
                    .map(|h| h.0.clone())
                    .or_else(|| self.local_host_id.as_ref().map(|h| h.0.clone()))
                    .unwrap_or_default();
                let probed = self.project_git_info.get(&p.id.0);
                let has_worktrees = !self.store.worktrees_for_project(&p.id).is_empty();
                let has_wt_thread = projects_with_worktree_threads.contains(&p.id);
                let is_git = probed.is_some_and(|(g, _)| *g)
                    || p.is_git.unwrap_or(false)
                    || has_worktrees
                    || has_wt_thread;
                let default_branch = probed.and_then(|(_, b)| b.clone());
                ProjectUiItem {
                    id: p.id.0.clone(),
                    name: p.name.clone(),
                    host_id: hid,
                    root_path: p.root_path.clone(),
                    is_git,
                    default_branch,
                }
            })
            .collect();
        projects.sort_by(|a, b| {
            let a_local = self.host_meta(&a.host_id).is_some_and(|h| h.is_local);
            let b_local = self.host_meta(&b.host_id).is_some_and(|h| h.is_local);
            b_local
                .cmp(&a_local)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let selected_project_removed = self.selected_project_id.as_ref().is_some_and(|id| {
            self.projects.iter().any(|p| &p.id == id) && !projects.iter().any(|p| &p.id == id)
        });
        self.projects = projects;
        if selected_project_removed {
            self.selected_project_id = None;
            self.selected_worktree_id = None;
            self.selected_project_name = "未选择项目".into();
            self.home_view = HomeView::NewThread;
            if let Some(next) = self
                .projects
                .iter()
                .find(|p| p.host_id == self.selected_host_id)
                .map(|p| p.id.clone())
            {
                self.select_project(&next);
            } else if self.is_active_workspace_remote() {
                self.bind_remote_workspace(HostId(self.selected_host_id.clone()), None, None);
                self.workbench.open = false;
                self.workbench.maximized = false;
            } else if self.workbench.open || self.terminal_drawer_open {
                if self.prepare_home_tool_workspace() {
                    if self.terminal_drawer_open {
                        self.show_bottom_terminal_for_workspace();
                    }
                } else {
                    self.workbench.open = false;
                    self.terminal_drawer_open = false;
                }
            } else {
                self.bind_local_workspace();
                self.clear_local_workspace();
            }
        }

        // 3. Threads sorted by updated_at descending -> assign monotonic `updated_rank`.
        let mut raw_threads: Vec<_> = self.store.threads().cloned().collect();
        raw_threads.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
        self.threads = raw_threads
            .into_iter()
            .enumerate()
            .map(|(idx, th)| {
                let eff_agent_id = th
                    .last_agent_id
                    .as_deref()
                    .unwrap_or(&th.default_agent_id)
                    .to_owned();
                let agent_name = self.resolve_agent_display_name(
                    &th.host_id,
                    &eff_agent_id,
                    th.default_instance_id.as_deref(),
                );
                let worktree_id = th.worktree_id.as_ref().map(|w| w.0.clone());
                let worktree_branch = th.worktree_id.as_ref().and_then(|wid| {
                    self.store
                        .worktrees_for_project(&th.project_id)
                        .iter()
                        .find(|w| &w.id == wid)
                        .map(|w| {
                            w.branch.clone().unwrap_or_else(|| {
                                w.path
                                    .rsplit('/')
                                    .next()
                                    .unwrap_or(w.path.as_str())
                                    .to_owned()
                            })
                        })
                });
                let unread = th.unread || th.latest_seq > th.read_seq;
                ThreadDisplay {
                    id: th.id.0,
                    project_id: th.project_id.0,
                    host_id: th.host_id.0,
                    title: th.title,
                    subtitle: String::new(),
                    time_label: format_relative_timestamp(&th.updated_at),
                    agent_id: eff_agent_id,
                    instance_id: th.default_instance_id,
                    agent_name,
                    worktree_id,
                    worktree_branch,
                    status: th.status,
                    pinned: th.pinned,
                    archived: th.archived,
                    unread,
                    updated_rank: (idx + 1) as u32,
                }
            })
            .collect();

        // 4. Sync Settings (agents, devices, relay view) for `settings.active_host_id`.
        let settings_hid = HostId(self.settings.active_host_id.clone());
        if let Some(slot) = self.store.host_slot(&settings_hid).cloned() {
            let prev_selected_id = self.settings.selected_agent_id.clone().or_else(|| {
                self.settings
                    .agents
                    .get(self.settings.selected_agent_idx)
                    .map(|a| a.id.clone())
            });
            self.settings.agents = slot
                .agents
                .iter()
                .map(|opt| {
                    let mut item = agent_option_to_config_item(opt);
                    item.local_usage = self
                        .settings
                        .agent_local_usage_cache
                        .get(&(settings_hid.0.clone(), item.id.clone()))
                        .cloned();
                    item
                })
                .collect();

            let pending_id = self
                .settings
                .pending_select_agent_id
                .as_deref()
                .filter(|id| self.settings.agents.iter().any(|a| a.id == *id))
                .map(ToOwned::to_owned);
            if let Some(target_id) = pending_id {
                self.settings.pending_select_agent_id = None;
                self.settings.selected_agent_id = Some(target_id.clone());
                if let Some(pos) = self.settings.agents.iter().position(|a| a.id == target_id) {
                    self.settings.selected_agent_idx = pos;
                }
                self.sync_agent_detail_from_item(&target_id, true);
            } else {
                let chosen_idx = prev_selected_id
                    .as_deref()
                    .and_then(|id| self.settings.agents.iter().position(|a| a.id == id))
                    .or_else(|| {
                        slot.default_instance_id
                            .as_deref()
                            .and_then(|id| self.settings.agents.iter().position(|a| a.id == id))
                    })
                    .or_else(|| self.settings.agents.iter().position(|a| a.installed))
                    .unwrap_or(0);
                self.settings.selected_agent_idx =
                    chosen_idx.min(self.settings.agents.len().saturating_sub(1));

                let cur_valid = self
                    .settings
                    .selected_agent_id
                    .as_deref()
                    .filter(|cid| self.settings.agents.iter().any(|a| a.id == *cid))
                    .map(ToOwned::to_owned);
                if let Some(cid) = cur_valid {
                    self.sync_agent_detail_from_item(&cid, false);
                } else if let Some(first) =
                    self.settings.agents.get(self.settings.selected_agent_idx)
                {
                    let fid = first.id.clone();
                    self.settings.selected_agent_id = Some(fid.clone());
                    self.sync_agent_detail_from_item(&fid, true);
                } else {
                    self.settings.selected_agent_id = None;
                }
            }

            if let Some(sel) = self.settings.agents.get(self.settings.selected_agent_idx)
                && self.settings.agent_binary_edit.text.is_empty()
            {
                self.settings
                    .agent_binary_edit
                    .replace_text(&sel.binary_path);
            }
            self.settings.devices = slot.devices;
            // Only update the field if it still mirrors the last server value.
            // An intentionally emptied draft is also an edit.
            let previous_url = self
                .settings
                .relay_view
                .as_ref()
                .and_then(|view| view.relay_url.as_deref())
                .unwrap_or_default();
            let next_url = slot
                .relay_view
                .as_ref()
                .and_then(|view| view.relay_url.as_deref())
                .unwrap_or_default();
            if self.settings.relay_url_edit.text == previous_url && previous_url != next_url {
                self.settings.relay_url_edit.replace_text(next_url);
            }
            self.settings.relay_enabled = slot.relay_view.as_ref().is_some_and(|r| r.configured);
            self.settings.relay_view = slot.relay_view;
        }

        // 5. Sync active thread checkpoints if a thread is open.
        if let HomeView::Thread(tid) = &self.home_view {
            let tid = ThreadId(tid.clone());
            self.sync_active_thread_checkpoints(&tid);
        }
        self.sync_composer_thread_mentions();
    }

    fn sync_active_thread_checkpoints(&mut self, thread_id: &ThreadId) {
        let Some(tl) = self.store.timeline(thread_id) else {
            self.workbench.checkpoints.clear();
            return;
        };
        let mut cps: Vec<CheckpointItem> = tl
            .checkpoints
            .iter()
            .rev()
            .map(Self::checkpoint_item)
            .collect();
        if cps.is_empty() {
            // Also reflect inline CheckpointCreated events if checkpoint.list hasn't returned yet.
            for ev in tl.events.iter().rev() {
                if let ThreadEventPayload::CheckpointCreated {
                    checkpoint_id,
                    phase,
                    label,
                } = &ev.payload
                {
                    let cp_phase = match phase {
                        ProtoCheckpointPhase::Baseline => CheckpointPhase::Baseline,
                        ProtoCheckpointPhase::Final => CheckpointPhase::Final,
                        ProtoCheckpointPhase::Manual => CheckpointPhase::Manual,
                    };
                    cps.push(CheckpointItem {
                        id: checkpoint_id.0.clone(),
                        phase: cp_phase,
                        label: crate::state::normalize_checkpoint_label(cp_phase, label.as_deref()),
                        created_at: format_relative_timestamp(&ev.created_at),
                    });
                }
            }
        }
        self.workbench.checkpoints = cps;
    }

    fn checkpoint_item(cp: &CheckpointSummary) -> CheckpointItem {
        let phase = match cp.phase {
            ProtoCheckpointPhase::Baseline => CheckpointPhase::Baseline,
            ProtoCheckpointPhase::Final => CheckpointPhase::Final,
            ProtoCheckpointPhase::Manual => CheckpointPhase::Manual,
        };
        CheckpointItem {
            id: cp.id.0.clone(),
            phase,
            label: crate::state::normalize_checkpoint_label(phase, cp.label.as_deref()),
            created_at: format_relative_timestamp(&cp.created_at),
        }
    }

    fn ensure_initial_selections(&mut self) {
        if self.selected_project_id.is_none()
            && let Some(first_proj) = self.projects.first().cloned()
        {
            self.select_project(&first_proj.id);
        } else if let Some(pid) = self.selected_project_id.clone()
            && let Some(proj) = self.project_by_id(&pid).cloned()
        {
            self.selected_project_name = proj.name;
            if let Some(h) = self.host_meta(&proj.host_id) {
                self.selected_host_name = h.name.clone();
            }
        } else if let Some(h) = self.hosts.first().cloned() {
            self.switch_draft_host(&h.id);
            self.selected_host_name = h.name;
        }
        self.ensure_selected_agent_valid();
    }

    pub(crate) fn ensure_selected_agent_valid(&mut self) {
        let host_id = HostId(self.selected_host_id.clone());
        let Some(slot) = self.store.host_slot(&host_id) else {
            return;
        };
        let scoped = self
            .project_agents
            .get(&host_id.0, self.selected_project_id.as_deref());
        let agents = self.composer_agent_options();
        let default_id = scoped.map_or(slot.default_instance_id.as_deref(), |draft| {
            draft.default_instance_id.as_deref()
        });
        let selected = self
            .selected_instance_id
            .as_deref()
            .and_then(|id| agents.iter().find(|agent| agent.id == id));
        let bound = self.keep_draft_account();
        if bound
            && scoped.is_none()
            && self.live_mode
            && self.selected_project_id.is_some()
            && let Some(id) = self.selected_instance_id.as_deref()
            && self
                .agent_defaults_by_host
                .get(&host_id.0)
                .is_some_and(|d| d.instance_enabled(self.selected_project_id.as_deref(), id, false))
        {
            // The host list can temporarily omit project-only accounts.
            // Only the project reply can invalidate this selection.
            return;
        }
        let chosen = if matches!(self.home_view, HomeView::Thread(_)) {
            selected
        } else if bound {
            selected.filter(|a| a.is_selectable())
        } else {
            selected
                .filter(|agent| agent.is_selectable())
                .or_else(|| {
                    default_id.and_then(|id| {
                        agents
                            .iter()
                            .find(|agent| agent.id == id && agent.is_selectable())
                    })
                })
                .or_else(|| agents.iter().find(|agent| agent.is_selectable()))
        }
        .cloned();

        if let Some(inst) = chosen {
            let is_visible_model = |mid: &str| {
                !mid.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == mid)
            };
            let host_default_model = if default_id == Some(inst.id.as_str()) {
                scoped.map_or_else(
                    || {
                        self.draft_default_model_by_host
                            .get(&self.selected_host_id)
                            .and_then(|m| m.as_deref())
                    },
                    |draft| draft.default_model_id.as_deref(),
                )
            } else {
                None
            };
            let mut normalized_effort: Option<String> = None;
            let model_id = self
                .selected_model_id
                .as_deref()
                .and_then(|mid| {
                    if is_visible_model(mid) && inst.models.iter().any(|m| m.id == mid) {
                        return Some(mid.to_owned());
                    }
                    if let Some((base_id, eff_val)) =
                        resolve_legacy_leveled_model(&inst, mid, &is_visible_model)
                    {
                        normalized_effort = Some(eff_val);
                        return Some(base_id);
                    }
                    None
                })
                .or_else(|| {
                    host_default_model
                        .filter(|mid| is_visible_model(mid))
                        .map(ToOwned::to_owned)
                })
                .or_else(|| {
                    inst.default_model_id
                        .as_deref()
                        .filter(|mid| is_visible_model(mid))
                        .map(ToOwned::to_owned)
                })
                .or_else(|| {
                    inst.models
                        .iter()
                        .find(|m| is_visible_model(&m.id))
                        .map(|m| m.id.clone())
                });
            self.selected_instance_id = Some(inst.id.clone());
            self.selected_model_id = model_id.clone();
            self.selected_agent_label = format_agent_chip_label(&inst, model_id.as_deref());
            if let (Some(mid), Some(eff)) = (model_id.as_ref(), normalized_effort) {
                self.selected_effort = Some(eff.clone());
                self.model_effort_prefs.insert(
                    (self.selected_host_id.clone(), inst.id.clone(), mid.clone()),
                    Some(eff),
                );
            } else {
                self.reconcile_selected_effort_for_current_model(true);
            }
        } else if matches!(self.home_view, HomeView::NewThread) {
            self.selected_instance_id = None;
            self.selected_model_id = None;
            self.selected_effort = None;
            self.project_agents.needs_choice = bound;
            self.selected_agent_label = if bound {
                "请重新选择 Agent".into()
            } else {
                "暂无可用 Agent".into()
            };
        }
    }

    /// Selects a project for New Thread creation, switching local workbench files, git branch,
    /// `@` mention candidates, and fetching managed Git worktrees.
    pub fn select_project(&mut self, project_id: &str) {
        let Some(proj) = self.project_by_id(project_id).cloned() else {
            return;
        };
        self.switch_draft_host(&proj.host_id);
        self.pending_capability_enable = None;
        self.selected_project_id = Some(proj.id.clone());
        self.selected_project_name = proj.name;
        self.selected_worktree_id = None;
        if let Some(host) = self.host_meta(&proj.host_id) {
            self.selected_host_name = host.name.clone();
        }
        let is_local = self.host_meta(&proj.host_id).is_some_and(|h| h.is_local);
        if is_local && let Some(root) = &proj.root_path {
            self.sync_local_workspace(Path::new(root));
        } else if !is_local && self.live_mode {
            self.bind_remote_workspace(
                HostId(proj.host_id.clone()),
                Some(ProjectId(proj.id.clone())),
                None,
            );
        } else {
            if self.live_mode {
                self.bind_local_workspace();
                self.clear_local_workspace();
            }
            self.workspace_is_git = false;
            self.workspace_branches.clear();
            self.selected_branch.clear();
        }
        self.ensure_selected_agent_valid();
        self.sync_composer_thread_mentions();
        self.refresh_composer_skills();
        self.refresh_composer_mcps();
        if self.live_mode {
            self.send_bridge(BridgeCommand::WorktreeList {
                host_id: HostId(proj.host_id.clone()),
                project_id: ProjectId(proj.id.clone()),
            });
            if matches!(self.home_view, HomeView::NewThread) {
                self.send_bridge(BridgeCommand::FetchDraftOptions {
                    host_id: HostId(proj.host_id),
                    project_id: Some(ProjectId(proj.id)),
                });
            }
        }
    }

    /// Switches the target Host in the New Thread menu bar, selecting a matching project on that
    /// host when available (matching legacy `NewThreadPage.handleSelectHost`).
    pub fn select_draft_host(&mut self, host_id: &str) {
        let Some(host) = self.host_meta(host_id).cloned() else {
            return;
        };
        if !host.online {
            self.show_toast(format!("主机「{}」当前离线", host.name));
            return;
        }
        self.switch_draft_host(&host.id);
        self.pending_capability_enable = None;
        self.selected_host_name = host.name;
        self.host_picker_open = false;

        let current_name = self.selected_project_name.clone();
        let matching_project = self
            .projects
            .iter()
            .find(|p| p.host_id == host.id && p.name == current_name)
            .or_else(|| self.projects.iter().find(|p| p.host_id == host.id))
            .map(|p| p.id.clone());

        if let Some(pid) = matching_project {
            self.select_project(&pid);
        } else {
            self.selected_project_id = None;
            self.kb_rebuild_composer_kb_mentions();
            self.selected_project_name = "未选择项目".into();
            self.selected_worktree_id = None;
            if self.live_mode {
                if host.is_local {
                    self.bind_local_workspace();
                    self.clear_local_workspace();
                } else {
                    self.bind_remote_workspace(HostId(host.id), None, None);
                }
            }
            self.selected_branch.clear();
            self.workspace_is_git = false;
            self.workspace_branches.clear();
            self.ensure_selected_agent_valid();
        }
    }

    /// Selects either the project root directory (`None`) or a specific Git worktree (`Some(id)`).
    pub fn select_draft_worktree(&mut self, worktree_id: Option<String>) {
        self.selected_worktree_id = worktree_id.clone();
        self.workdir_picker_open = false;
        let Some(pid) = self.selected_project_id.clone() else {
            return;
        };
        let Some(proj) = self.project_by_id(&pid).cloned() else {
            return;
        };
        let is_local = self.host_meta(&proj.host_id).is_some_and(|h| h.is_local);
        if !is_local {
            self.bind_remote_workspace(
                HostId(proj.host_id),
                Some(ProjectId(pid)),
                worktree_id.map(WorktreeId),
            );
            return;
        }
        let target_path = if let Some(wid) = worktree_id {
            self.store
                .worktrees_for_project(&ProjectId(pid))
                .iter()
                .find(|w| w.id.0 == wid && w.status == WorktreeStatus::Active)
                .map(|w| w.cwd.clone().unwrap_or_else(|| w.path.clone()))
        } else {
            proj.root_path
        };
        if let Some(path) = target_path {
            self.sync_local_workspace(Path::new(&path));
        } else if self.live_mode {
            self.clear_local_workspace();
        }
    }

    /// Creates a new isolated Git worktree for the currently selected draft project.
    pub fn create_draft_worktree(&mut self, branch: &str) {
        let trimmed = branch.trim().to_owned();
        if trimmed.is_empty() {
            self.show_toast("请先输入新建 Worktree 的分支名");
            return;
        }
        let Some(pid) = self.selected_project_id.clone() else {
            self.show_toast("请先选择一个项目");
            return;
        };
        let host_id = self
            .project_by_id(&pid)
            .map(|p| HostId(p.host_id.clone()))
            .unwrap_or_else(|| HostId(self.selected_host_id.clone()));
        self.new_worktree_edit.replace_text("");
        self.workdir_picker_open = false;
        if !self.live_mode {
            self.show_toast(format!("已创建 Worktree「{trimmed}」"));
            return;
        }
        let base_ref = (!self.selected_branch.is_empty()
            && !self.selected_branch.starts_with("游离"))
        .then(|| self.selected_branch.clone());
        self.send_bridge(BridgeCommand::WorktreeCreate {
            host_id,
            project_id: ProjectId(pid),
            branch: trimmed,
            base_ref,
        });
    }

    /// Refreshes local Git branches and status for the currently active workspace root.
    pub fn refresh_draft_git(&mut self) {
        // All in-flight reads and checkouts already return branch and diff.
        // A menu refresh must not supersede a checkout or start another scan.
        if !self.live_mode || self.workbench.workspace_git_request.is_some() {
            return;
        }
        let root = self.workbench.files.root.clone();
        if !root.as_os_str().is_empty() && root.is_dir() {
            let request_id = uuid::Uuid::new_v4();
            self.workbench.workspace_git_request = Some(request_id);
            self.send_bridge(BridgeCommand::RefreshWorkspaceGit { root, request_id });
        }
    }

    /// Switches to an existing branch or creates a new branch (`create = true`) in the active workspace.
    pub fn switch_or_create_draft_branch(&mut self, branch: &str, create: bool) {
        let trimmed = branch.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.branch_picker_open = false;
        self.branch_search_edit.replace_text("");
        if create {
            self.new_branch_edit.replace_text("");
        }
        if !self.live_mode {
            self.selected_branch = trimmed.clone();
            if !self.workspace_branches.contains(&trimmed) {
                self.workspace_branches.push(trimmed.clone());
            }
            self.show_toast(format!("已切换到分支「{trimmed}」"));
            return;
        }
        let root = self.workbench.files.root.clone();
        if root.as_os_str().is_empty() || !root.is_dir() {
            self.show_toast("当前项目不在本机，暂不支持切换分支");
            return;
        }
        let request_id = uuid::Uuid::new_v4();
        self.workbench.workspace_git_request = Some(request_id);
        self.send_bridge(BridgeCommand::GitSwitchBranch {
            root,
            request_id,
            branch: trimmed,
            create,
        });
    }

    pub(crate) fn on_thread_opened_live(&mut self, thread_id: &str) {
        if !self.live_mode {
            return;
        }
        let Some(th) = self.store.thread(&ThreadId(thread_id.to_owned())).cloned() else {
            return;
        };
        self.switch_draft_host(&th.host_id.0);
        self.project_agents.needs_choice = false;
        self.selected_project_id = Some(th.project_id.0.clone());
        self.selected_permission_mode = th.permission_mode;
        self.selected_plan_mode = th.plan_mode;
        if let Some(inst_id) = th.default_instance_id.clone() {
            self.selected_instance_id = Some(inst_id);
        } else {
            self.selected_instance_id = Some(th.default_agent_id.clone());
        }
        if let Some(mid) = th.last_model_id.clone() {
            self.selected_model_id = Some(mid);
        }
        self.ensure_selected_agent_valid();
        if self
            .agent_defaults_by_host
            .get(&th.host_id.0)
            .is_some_and(|defaults| defaults.project_availability.contains_key(&th.project_id.0))
        {
            self.request_agent_options_for_project(&th.host_id.0, &th.project_id.0);
        }
        self.sync_workspace_for_thread(thread_id);
        self.sync_active_thread_checkpoints(&th.id);
        self.ensure_thread_attachments_loaded(&th.id);
        self.refresh_composer_skills();
        self.refresh_composer_mcps();
        if self
            .store
            .host_slot(&th.host_id)
            .is_none_or(|host| host.online)
        {
            self.send_bridge(BridgeCommand::ThreadOpen {
                host_id: th.host_id,
                thread_id: th.id,
                after_seq: None,
            });
        }
        self.persist_ui_prefs();
    }

    fn sync_workspace_for_thread(&mut self, thread_id: &str) {
        let Some(th) = self.store.thread(&ThreadId(thread_id.to_owned())).cloned() else {
            self.clear_local_workspace();
            return;
        };
        self.selected_worktree_id = th.worktree_id.as_ref().map(|id| id.0.clone());
        let project = self
            .project_by_id(&th.project_id.0)
            .cloned()
            .filter(|p| p.host_id == th.host_id.0);
        self.selected_project_name = project
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "未选择项目".into());
        let host = self.host_meta(&th.host_id.0);
        let local = host.is_some_and(|h| h.is_local);
        if let Some(host) = host {
            self.selected_host_name = host.name.clone();
        }
        if !local {
            self.bind_remote_workspace(th.host_id, Some(th.project_id), th.worktree_id);
            return;
        }
        self.bind_local_workspace();
        let path = match th.worktree_id {
            Some(id) => self
                .store
                .worktrees_for_project(&th.project_id)
                .iter()
                .find(|w| w.id == id && w.status == WorktreeStatus::Active)
                .map(|w| w.cwd.clone().unwrap_or_else(|| w.path.clone())),
            None => project.and_then(|p| p.root_path),
        };
        if let Some(path) = path {
            self.sync_local_workspace(Path::new(&path));
        } else {
            self.clear_local_workspace();
        }
    }

    fn sync_local_workspace(&mut self, root: &Path) {
        self.bind_local_workspace();
        if !root.is_dir() {
            self.clear_local_workspace();
            return;
        }
        let changed = self
            .workbench
            .switch_workspace_root_deferred_diff(root.to_path_buf());
        if changed {
            self.file_tree_context_menu = None;
            self.workspace_is_git = false;
            self.workspace_branches.clear();
            if self.terminal_drawer_open {
                self.show_bottom_terminal_for_workspace();
            }
        }
        let files = self.workbench.files.file_index_paths().to_vec();
        self.composer.workspace_files = files;
        if changed || self.selected_branch.is_empty() {
            self.selected_branch = self
                .selected_project_id
                .as_deref()
                .and_then(|id| self.project_by_id(id))
                .and_then(|p| p.default_branch.clone())
                .unwrap_or_default();
            if self.live_mode {
                self.refresh_draft_git();
            } else {
                self.workbench.apply_patch_text(SAMPLE_DIFF_PATCH, false);
            }
        }
    }

    /// Returns the active thread's `ThreadTimeline` from `ClientStore` when in live mode.
    #[must_use]
    pub fn active_timeline(&self) -> Option<&ThreadTimeline> {
        if !self.live_mode {
            return None;
        }
        let HomeView::Thread(tid) = &self.home_view else {
            return None;
        };
        self.store.timeline(&ThreadId(tid.clone()))
    }

    /// Returns whether `thread_id` currently has an active queued/running Agent turn.
    #[must_use]
    pub fn is_thread_running(&self, thread_id: &str) -> bool {
        if !self.live_mode {
            return false;
        }
        let tid = ThreadId(thread_id.to_owned());
        let th_running = self.store.thread(&tid).is_some_and(|t| {
            matches!(
                t.status,
                ThreadStatus::Queued | ThreadStatus::Running | ThreadStatus::WaitingApproval
            )
        });
        let tl_running = self
            .store
            .timeline(&tid)
            .is_some_and(ThreadTimeline::is_active);
        th_running || tl_running
    }

    /// Returns whether `thread_id` currently has an unresolved approval or question request.
    #[must_use]
    pub fn thread_has_pending_request(&self, thread_id: &str) -> bool {
        self.store
            .timeline(&ThreadId(thread_id.to_owned()))
            .and_then(ThreadTimeline::first_pending_request)
            .is_some()
    }

    /// Returns whether the currently viewed thread has an active queued/running Agent turn.
    #[must_use]
    pub fn is_active_thread_running(&self) -> bool {
        let HomeView::Thread(tid) = &self.home_view else {
            return false;
        };
        self.is_thread_running(tid)
    }

    /// Returns the locally queued follow-up messages for `thread_id`.
    #[must_use]
    pub fn queued_follow_ups(&self, thread_id: &str) -> &[QueuedFollowUp] {
        self.thread_follow_up_queues
            .get(thread_id)
            .map_or(&[], Vec::as_slice)
    }

    /// Returns the locally queued follow-up messages for the currently viewed thread.
    #[must_use]
    pub fn active_thread_queued_follow_ups(&self) -> &[QueuedFollowUp] {
        let HomeView::Thread(tid) = &self.home_view else {
            return &[];
        };
        self.queued_follow_ups(tid)
    }

    /// Returns the effective running send behavior (`Queue` vs `Steer`), optionally inverted
    /// when the user invokes the opposite shortcut (`⌘↩` / `Ctrl+↩`).
    #[must_use]
    pub fn effective_running_send_mode(&self, invert: bool) -> RunningSendMode {
        match (self.settings.running_send_mode, invert) {
            (RunningSendMode::Queue, false) | (RunningSendMode::Steer, true) => {
                RunningSendMode::Queue
            }
            (RunningSendMode::Steer, false) | (RunningSendMode::Queue, true) => {
                RunningSendMode::Steer
            }
        }
    }

    /// Updates the global `运行中发送方式` preference (`默认排队` / `立即插话`) and persists it.
    pub fn set_running_send_mode(&mut self, mode: RunningSendMode) {
        if self.settings.running_send_mode == mode {
            return;
        }
        self.settings.running_send_mode = mode;
        self.persist_ui_prefs();
    }

    /// Returns whether the idle Codex/ACP "按此计划执行" convenience action bar should appear.
    #[must_use]
    pub fn should_show_plan_execute_bar(&self) -> bool {
        if !self.selected_plan_mode || self.is_active_thread_running() {
            return false;
        }
        let Some(tl) = self.active_timeline() else {
            return false;
        };
        if tl.first_pending_request().is_some() {
            return false;
        }
        !tl.plan_steps.is_empty()
            || tl.events.iter().any(|ev| {
                matches!(
                    ev.payload,
                    ThreadEventPayload::MessageAssistant { .. }
                        | ThreadEventPayload::PlanUpdated { .. }
                )
            })
    }

    pub(crate) fn allocate_follow_up_id(&mut self) -> u64 {
        let id = self.next_follow_up_id;
        self.next_follow_up_id = self.next_follow_up_id.saturating_add(1);
        id
    }

    fn sync_approval_deny_feedback_target(&mut self) {
        let current_id = self
            .active_timeline()
            .and_then(ThreadTimeline::first_pending_request)
            .map(|r| r.id.0.clone());
        if current_id != self.approval_deny_feedback_req_id {
            self.approval_deny_feedback_req_id = current_id;
            self.approval_deny_feedback_open = false;
            self.approval_deny_feedback_edit.replace_text("");
        }
    }

    /// Returns available Agent instances for the currently selected Host in the Composer.
    #[must_use]
    pub fn composer_agent_options(&self) -> &[AgentInstanceOption] {
        self.project_agent_options(&self.selected_host_id, self.selected_project_id.as_deref())
    }

    /// Returns only enabled AND installed (`enabled && available`) Agent instances for the Model
    /// Picker and Composer selection rail (RFC 06 §4.2 + RFC 07 Layer 1).
    #[must_use]
    pub fn enabled_composer_agent_options(&self) -> Vec<AgentInstanceOption> {
        self.scoped_picker_agents(&self.selected_host_id, self.selected_project_id.as_deref())
    }

    /// Resolves a concise per-instance auth/status badge label for `inst` shown in Model Picker
    /// headers and Favorites rows (omits generic system-default labels to keep the chrome quiet).
    #[must_use]
    pub fn resolve_effective_account_label(&self, inst: &AgentInstanceOption) -> Option<String> {
        if matches!(
            inst.auth_state,
            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
        ) {
            return Some("未登录".into());
        }
        let summary = inst.auth_summary.as_deref()?.trim();
        if summary.is_empty() || summary.contains("沿用本机") || summary.contains("系统默认")
        {
            return None;
        }
        if let Some((_, rhs)) = summary.split_once(" · ") {
            let trimmed = rhs.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        Some(summary.to_owned())
    }

    /// Selects an Agent instance (and optional model) in the Composer and closes the picker.
    #[allow(dead_code)]
    pub fn select_composer_agent(&mut self, instance_id: &str, model_id: Option<String>) {
        self.select_composer_agent_keep_open(instance_id, model_id);
        self.agent_picker_open = false;
        self.model_picker_permission_open = false;
    }

    /// Selects an Agent instance (and optional model) in the Composer without closing the picker,
    /// matching `pigcode/pigcode-electron` `ModelPicker` (so effort/Plan/permission can be tuned
    /// right in the footer before dismissing with Esc or clicking outside).
    pub fn select_composer_agent_keep_open(&mut self, instance_id: &str, model_id: Option<String>) {
        // Save the outgoing model's effort preference before switching (only if it supported efforts).
        if let (Some(old_inst), Some(old_model)) = (
            self.selected_composer_agent(),
            self.selected_composer_model(),
        ) && !old_model.efforts.is_empty()
        {
            let old_key = (
                self.selected_host_id.clone(),
                old_inst.id.clone(),
                old_model.id.clone(),
            );
            let old_eff = self.effective_selected_effort();
            self.model_effort_prefs.insert(old_key, old_eff);
        }

        self.project_agents.needs_choice = false;
        self.draft_model_explicitly_chosen = true;
        self.selected_instance_id = Some(instance_id.to_owned());
        self.selected_model_id = model_id.clone();
        let mut normalized_effort: Option<String> = None;
        if let Some(inst) = self
            .composer_agent_options()
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        {
            let is_visible_model = |mid: &str| {
                !mid.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == mid)
            };
            let eff_model = model_id
                .map(|mid| {
                    if inst.models.iter().any(|m| m.id == mid) {
                        return mid;
                    }
                    if let Some((base_id, eff_val)) =
                        resolve_legacy_leveled_model(&inst, &mid, &is_visible_model)
                    {
                        normalized_effort = Some(eff_val);
                        return base_id;
                    }
                    mid
                })
                .or_else(|| inst.default_model_id.clone())
                .or_else(|| inst.models.first().map(|m| m.id.clone()));
            self.selected_model_id = eff_model.clone();
            self.selected_agent_label = format_agent_chip_label(&inst, eff_model.as_deref());
            if let (Some(mid), Some(eff)) = (eff_model.as_ref(), normalized_effort) {
                self.selected_effort = Some(eff.clone());
                self.model_effort_prefs.insert(
                    (self.selected_host_id.clone(), inst.id.clone(), mid.clone()),
                    Some(eff),
                );
                return;
            }
        }
        self.reconcile_selected_effort_for_current_model(true);
    }

    /// Resolves the currently selected Agent instance metadata for rendering brand icons & controls.
    #[must_use]
    pub fn selected_composer_agent(&self) -> Option<&AgentInstanceOption> {
        let options = self.composer_agent_options();
        let selected = self
            .selected_instance_id
            .as_deref()
            .and_then(|id| options.iter().find(|agent| agent.id == id));
        if matches!(self.home_view, HomeView::Thread(_)) {
            selected
        } else if self.keep_draft_account() {
            selected.filter(|a| a.is_selectable())
        } else {
            selected
                .filter(|agent| agent.is_selectable())
                .or_else(|| options.iter().find(|agent| agent.is_selectable()))
        }
    }

    /// Resolves the active `AgentModelOption` for `(selected_instance_id, selected_model_id)`,
    /// falling back to the instance's default model or first visible model.
    #[must_use]
    pub fn selected_composer_model(&self) -> Option<&AgentModelOption> {
        let inst = self.selected_composer_agent()?;
        let is_visible = |mid: &str| {
            !mid.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == mid)
        };
        self.selected_model_id
            .as_deref()
            .and_then(|mid| {
                inst.models
                    .iter()
                    .find(|m| m.id == mid && is_visible(&m.id))
            })
            .or_else(|| {
                inst.default_model_id.as_deref().and_then(|mid| {
                    inst.models
                        .iter()
                        .find(|m| m.id == mid && is_visible(&m.id))
                })
            })
            .or_else(|| inst.models.iter().find(|m| is_visible(&m.id)))
    }

    /// Returns the effective canonical reasoning effort value for the current Composer model
    /// (`None` when the model does not support efforts, when set to `默认`, or if the current value
    /// is unsupported by this model).
    #[must_use]
    pub fn effective_selected_effort(&self) -> Option<String> {
        let model = self.selected_composer_model()?;
        if model.efforts.is_empty() {
            return None;
        }
        let raw = self.selected_effort.as_deref()?.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("default") {
            return None;
        }
        model
            .efforts
            .iter()
            .find(|opt| opt.value.eq_ignore_ascii_case(raw))
            .map(|opt| opt.value.clone())
    }

    /// Updates the active reasoning effort and records the preference for the current model.
    pub fn set_composer_effort(&mut self, next: Option<String>) {
        let Some((iid, mid, efforts)) = self.selected_composer_agent().and_then(|inst| {
            self.selected_composer_model()
                .map(|m| (inst.id.clone(), m.id.clone(), m.efforts.clone()))
        }) else {
            self.selected_effort = None;
            return;
        };
        if efforts.is_empty() {
            self.selected_effort = None;
            return;
        }
        let canonical = next.and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                return None;
            }
            efforts
                .iter()
                .find(|opt| opt.value.eq_ignore_ascii_case(trimmed))
                .map(|opt| opt.value.clone())
        });
        self.selected_effort = canonical.clone();
        self.model_effort_prefs
            .insert((self.selected_host_id.clone(), iid, mid), canonical);
    }

    /// Reconciles `selected_effort` against the currently selected model's `efforts`:
    /// - Empty `efforts` -> `None`.
    /// - Valid saved per-model preference in `model_effort_prefs` -> restore it.
    /// - Else if `preserve_if_valid` and current `selected_effort` is valid for this model -> keep.
    /// - Else -> `None` (`默认`).
    pub fn reconcile_selected_effort_for_current_model(&mut self, preserve_if_valid: bool) {
        let Some((iid, mid, efforts)) = self.selected_composer_agent().and_then(|inst| {
            self.selected_composer_model()
                .map(|m| (inst.id.clone(), m.id.clone(), m.efforts.clone()))
        }) else {
            self.selected_effort = None;
            return;
        };
        if efforts.is_empty() {
            self.selected_effort = None;
            return;
        }
        if let Some(saved) = self
            .model_effort_prefs
            .get(&(self.selected_host_id.clone(), iid, mid))
        {
            match saved {
                None => {
                    self.selected_effort = None;
                    return;
                }
                Some(v) => {
                    if let Some(matched) =
                        efforts.iter().find(|opt| opt.value.eq_ignore_ascii_case(v))
                    {
                        self.selected_effort = Some(matched.value.clone());
                        return;
                    }
                }
            }
        }
        if preserve_if_valid
            && let Some(cur) = self.selected_effort.as_deref()
            && let Some(matched) = efforts
                .iter()
                .find(|opt| opt.value.eq_ignore_ascii_case(cur.trim()))
        {
            self.selected_effort = Some(matched.value.clone());
            return;
        }
        self.selected_effort = None;
    }

    /// Returns the owning host metadata when viewing a thread whose Host is currently offline.
    #[must_use]
    pub fn active_thread_offline_host(&self) -> Option<HostUiMeta> {
        let active = self.active_thread()?;
        let host = self.host_meta(&active.host_id)?;
        (!host.online).then(|| host.clone())
    }

    /// Inserts `@` at the caret to trigger the live workspace file mention popup from the `+` button.
    pub fn trigger_composer_mention(&mut self, tx: &mut rune::Tx) {
        if self.active_thread_offline_host().is_some() {
            return;
        }
        let caret = self.composer.edit.focus.min(self.composer.edit.text.len());
        let needs_space = caret > 0
            && self.composer.edit.text.is_char_boundary(caret)
            && self.composer.edit.text[..caret]
                .chars()
                .next_back()
                .is_some_and(|ch| {
                    !ch.is_whitespace() && !matches!(ch, '，' | '。' | '：' | '（' | '(')
                });
        if needs_space {
            self.composer.edit.insert(" @");
        } else {
            self.composer.edit.insert("@");
        }
        self.composer.popup_dismissed_at = None;
        self.sync_composer_thread_mentions();
        self.sync_composer_after_change();
        tx.focus("composer_input", false);
    }

    /// Inserts `/` at the start of an empty composer to trigger the slash command popup from `+`.
    pub fn trigger_composer_command(&mut self, tx: &mut rune::Tx) {
        if self.active_thread_offline_host().is_some() || !self.composer.edit.text.trim().is_empty()
        {
            return;
        }
        self.composer.edit.replace_text("/");
        self.composer.edit.set_caret(1);
        self.composer.popup_dismissed_at = None;
        self.sync_composer_after_change();
        tx.focus("composer_input", false);
    }

    pub fn sync_composer_after_change(&mut self) {
        self.composer.sync_after_change();
        if self.composer.has_content() {
            self.pending_capability_enable = None;
        }
        if self.live_mode
            && self.composer.active_trigger().is_some_and(|t| {
                matches!(t.kind, TriggerKind::Skill | TriggerKind::Command) && t.query.is_empty()
            })
        {
            if self.composer.available_skills.is_empty() {
                self.refresh_composer_skills();
            }
            if self.composer.available_mcps.is_empty() {
                self.refresh_composer_mcps();
            }
        }
    }

    pub fn trigger_composer_skill(&mut self, tx: &mut rune::Tx) {
        if self.active_thread_offline_host().is_some() {
            return;
        }
        let caret = self.composer.edit.focus.min(self.composer.edit.text.len());
        let needs_space = caret > 0
            && self.composer.edit.text.is_char_boundary(caret)
            && self.composer.edit.text[..caret]
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_whitespace());
        if needs_space {
            self.composer.edit.insert(" $");
        } else {
            self.composer.edit.insert("$");
        }
        self.composer.popup_dismissed_at = None;
        self.sync_composer_after_change();
        tx.focus("composer_input", false);
    }

    /// Syncs recent non-archived threads for the currently selected project into `@` mention candidates.
    pub fn sync_composer_thread_mentions(&mut self) {
        let active_project = self
            .active_thread()
            .map(|t| t.project_id.clone())
            .or_else(|| self.selected_project_id.clone());
        let active_tid = match &self.home_view {
            HomeView::Thread(id) => Some(id.as_str()),
            _ => None,
        };
        let mut refs: Vec<ThreadMentionRef> = self
            .threads
            .iter()
            .filter(|th| {
                !th.archived
                    && active_tid != Some(th.id.as_str())
                    && active_project
                        .as_deref()
                        .is_none_or(|pid| th.project_id == pid)
            })
            .map(|th| ThreadMentionRef {
                id: th.id.clone(),
                title: th.title.clone(),
                project_id: th.project_id.clone(),
            })
            .collect();
        if refs.is_empty() {
            refs = self
                .threads
                .iter()
                .filter(|th| !th.archived && active_tid != Some(th.id.as_str()))
                .map(|th| ThreadMentionRef {
                    id: th.id.clone(),
                    title: th.title.clone(),
                    project_id: th.project_id.clone(),
                })
                .collect();
        }
        self.composer.project_threads = refs;
    }

    /// Executes built-in `/` slash commands locally or rewrites them into a prompt to send:
    /// - `None`: input is not a built-in slash command (send normally).
    /// - `Some(None)`: command executed locally & composer cleared (do not dispatch message).
    /// - `Some(Some(prompt))`: command executed side-effects and rewrote into `prompt` to send.
    pub fn try_execute_slash_command(&mut self, raw: &str, tx: &mut Tx) -> Option<Option<String>> {
        let (cmd, args) = parse_slash_command(raw)?;
        let clear_composer = |s: &mut Self| {
            s.pending_capability_enable = None;
            s.composer.edit.clear();
            s.composer.wrapped = false;
            s.composer.popup_active = 0;
            s.composer.popup_dismissed_at = None;
        };

        match cmd.as_str() {
            "/plan" => {
                clear_composer(self);
                if args.is_empty() {
                    self.selected_plan_mode = !self.selected_plan_mode;
                    self.show_toast(if self.selected_plan_mode {
                        "已开启计划模式"
                    } else {
                        "已关闭计划模式"
                    });
                    Some(None)
                } else {
                    self.selected_plan_mode = true;
                    Some(Some(args))
                }
            }
            "/checkpoint" => {
                clear_composer(self);
                let label = (!args.is_empty()).then_some(args);
                self.create_manual_checkpoint_with_label(label);
                Some(None)
            }
            "/compact" => {
                clear_composer(self);
                let instructions = (!args.is_empty()).then_some(args);
                self.compact_active_thread(instructions);
                Some(None)
            }
            "/diff" => {
                clear_composer(self);
                self.open_diff_for_turn_or_session(None);
                Some(None)
            }
            "/files" => {
                clear_composer(self);
                self.workbench.open_or_replace_new_tab(WorkbenchTab {
                    id: "tab:files".into(),
                    kind: WorkbenchTabKind::Files,
                    title: "文件".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
                Some(None)
            }
            "/terminal" => {
                clear_composer(self);
                let _ = self.open_new_workbench_terminal();
                Some(None)
            }
            "/computer" | "/computer-use" | "/cu" => {
                let draft_snapshot = self.snapshot_slash_draft(raw);
                clear_composer(self);
                if args.is_empty() {
                    self.open_settings(SettingsSection::ComputerUse);
                    return Some(None);
                }
                let target_host = self.active_thread_host_id();
                let skill_ref = self.find_enabled_builtin_skill_on_host(
                    &target_host,
                    "computer-use",
                    "pigcode-computer-use",
                );
                let prompt = format!(
                    "请使用内置 `computer-use` MCP 工具完成以下桌面操作，并在关键步骤遵守安全策略与人工审批：{args}"
                );
                if !self.is_builtin_mcp_enabled_on_host(&target_host, "builtin:computer-use") {
                    self.pending_capability_enable = Some(PendingCapabilityEnablePrompt {
                        missing_mcps: vec![("builtin:computer-use", "桌面控制（computer-use）")],
                        host_id: target_host,
                        text: prompt,
                        text_only_text: args,
                        mention_pills: Vec::new(),
                        attachments: Vec::new(),
                        skill_refs: skill_ref.into_iter().collect(),
                        override_running_mode: None,
                        draft_snapshot,
                    });
                    return Some(None);
                }
                if let Some(skill_ref) = skill_ref {
                    self.composer.push_pending_skill(skill_ref);
                }
                Some(Some(prompt))
            }
            "/browser" | "/browser-use" => {
                let draft_snapshot = self.snapshot_slash_draft(raw);
                clear_composer(self);
                if args.is_empty() {
                    self.open_workbench_browser(None);
                    return Some(None);
                }
                if crate::ui::workbench::looks_like_url(&args) {
                    let normalized = crate::ui::workbench::normalize_browser_url(&args);
                    self.open_workbench_browser(Some(&normalized));
                    return Some(None);
                }
                // Do not pre-open an empty localhost:3000 placeholder tab before the Agent calls
                // `browser_open`; `observe_automation_thread_event` opens the live Agent Browser
                // tab directly at 45% width + 1280×720 Fit once navigation begins.
                let target_host = self.active_thread_host_id();
                let skill_ref = self.find_enabled_builtin_skill_on_host(
                    &target_host,
                    "browser-use",
                    "pigcode-browser-use",
                );
                let routing_hint = if self.settings.browser_route_agent_to_builtin {
                    "当前已开启「优先使用内置浏览器」，除非用户明确指定使用本机 Chrome，请优先调用 `browser_open` 在内置 CEF 浏览器中执行"
                } else {
                    "可根据上下文选择 `browser_open`（内置 CEF 浏览器）或 `browser_attach_chrome`（用户授权附着本机 Chrome 144+ 标签页）"
                };
                let prompt = format!(
                    "请使用内置 `browser-use` MCP 工具（{routing_hint}）完成以下网页操作：{args}"
                );
                if !self.is_builtin_mcp_enabled_on_host(&target_host, "builtin:browser-use") {
                    self.pending_capability_enable = Some(PendingCapabilityEnablePrompt {
                        missing_mcps: vec![("builtin:browser-use", "浏览器控制（browser-use）")],
                        host_id: target_host,
                        text: prompt,
                        text_only_text: args,
                        mention_pills: Vec::new(),
                        attachments: Vec::new(),
                        skill_refs: skill_ref.into_iter().collect(),
                        override_running_mode: None,
                        draft_snapshot,
                    });
                    return Some(None);
                }
                if let Some(skill_ref) = skill_ref {
                    self.composer.push_pending_skill(skill_ref);
                }
                Some(Some(prompt))
            }
            "/chrome" => {
                let draft_snapshot = self.snapshot_slash_draft(raw);
                clear_composer(self);
                if args.is_empty() {
                    self.open_settings(SettingsSection::BrowserUse);
                    self.show_toast("已打开浏览器控制设置");
                    return Some(None);
                }
                let target_host = self.active_thread_host_id();
                let skill_ref = self.find_enabled_builtin_skill_on_host(
                    &target_host,
                    "browser-use",
                    "pigcode-browser-use",
                );
                let prompt = format!(
                    "请使用内置 `browser-use` MCP 工具中的 `browser_attach_chrome` 连接用户本机已打开远程调试的 Chrome 144+ 标签页完成以下操作：{args}"
                );
                if !self.is_builtin_mcp_enabled_on_host(&target_host, "builtin:browser-use") {
                    self.pending_capability_enable = Some(PendingCapabilityEnablePrompt {
                        missing_mcps: vec![("builtin:browser-use", "浏览器控制（browser-use）")],
                        host_id: target_host,
                        text: prompt,
                        text_only_text: args,
                        mention_pills: Vec::new(),
                        attachments: Vec::new(),
                        skill_refs: skill_ref.into_iter().collect(),
                        override_running_mode: None,
                        draft_snapshot,
                    });
                    return Some(None);
                }
                if let Some(skill_ref) = skill_ref {
                    self.composer.push_pending_skill(skill_ref);
                }
                Some(Some(prompt))
            }
            "/review" => {
                clear_composer(self);
                if self.workbench.diff_file_count > 0 {
                    self.open_diff_for_turn_or_session(None);
                }
                let prompt = if args.is_empty() {
                    "请审阅当前工作区与会话中的代码改动，重点指出潜在缺陷、边界问题与测试缺口。"
                        .to_owned()
                } else {
                    format!(
                        "请审阅当前代码改动（重点关注：{args}），指出潜在缺陷、边界问题与测试缺口。"
                    )
                };
                Some(Some(prompt))
            }
            "/clear" => {
                clear_composer(self);
                if self.live_mode {
                    self.open_new_thread(tx);
                    self.show_toast("已开启新会话");
                } else {
                    self.composer.messages.clear();
                    self.show_toast("已清空当前演示消息");
                }
                Some(None)
            }
            _ => None,
        }
    }

    /// Applies a popup candidate (`@` mention or `/` slash command) and immediately executes
    /// zero-arg slash commands (those inserted without a trailing space) so keyboard Enter and
    /// mouse click never leave a completed slash command trapped in an open popup.
    pub fn choose_composer_candidate_tx(&mut self, id: &str, tx: &mut Tx) -> bool {
        let Some(item) = self.composer.apply_candidate_detail(id) else {
            return false;
        };
        if item.kind == TriggerKind::Command && !item.insert_text.ends_with(' ') {
            let raw = self.composer.edit.text.trim().to_owned();
            if let Some(rewritten) = self.try_execute_slash_command(&raw, tx) {
                if let Some(prompt) = rewritten {
                    self.submit_plain_prompt_tx(prompt, tx);
                }
                return true;
            }
        }
        self.pending_capability_enable = None;
        self.composer.edit.focused = true;
        tx.focus_when_shown("composer_input", false);
        true
    }

    /// Handles a key event inside the Composer `TextArea`, automatically routing Enter submission
    /// to real slash commands or `thread.create` / `run.start` / queue-or-steer RPCs in live mode
    /// and triggering Rune `Tx::launch` composer-to-transcript bubble flights while preserving M0 Gate 1 behavior.
    pub fn handle_composer_key_tx(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.active_thread_offline_host().is_some() {
            return true;
        }
        let is_mod_enter = !self.composer.is_composing()
            && ev.key == Key::Enter
            && !ev.mods.shift
            && (ev.mods.cmd || ev.mods.ctrl);
        if is_mod_enter
            && !self.composer.has_content()
            && !self.approval_deny_feedback_open
            && self.try_quick_confirm_pending_request()
        {
            return true;
        }
        if !self.composer.is_composing()
            && ev.key == Key::Escape
            && self.composer.active_trigger().is_none()
            && self.pending_capability_enable.is_some()
            && !self.composer.has_content()
        {
            self.cancel_pending_capability_enable(tx);
            return true;
        }
        let is_plain_or_mod_enter = !self.composer.is_composing()
            && ev.key == Key::Enter
            && !ev.mods.shift
            && (ev.mods.cmd || ev.mods.ctrl || !ev.mods.alt);
        if is_plain_or_mod_enter {
            let candidates = self.composer.filtered_candidates();
            let popup_open = self.composer.active_trigger().is_some() && !candidates.is_empty();
            let raw = self.composer.edit.text.trim().to_owned();
            if self.composer.pending_images.is_empty()
                && self.composer.pending_skills.is_empty()
                && self.composer.pending_mcps.is_empty()
                && self.composer.edit.pills().next().is_none()
                && self.composer.pending_kb_mentions.is_empty()
                && let Some(rewritten) = self.try_execute_slash_command(&raw, tx)
            {
                if let Some(prompt) = rewritten {
                    self.submit_plain_prompt_tx(prompt, tx);
                } else if self.live_mode {
                    let mode = self.effective_running_send_mode(is_mod_enter);
                    if let Some(pending) = self.pending_capability_enable.as_mut() {
                        pending.override_running_mode = Some(mode);
                    }
                }
                return true;
            }
            if popup_open && !ev.mods.cmd && !ev.mods.ctrl {
                let chosen = candidates[self.composer.popup_active.min(candidates.len() - 1)]
                    .id
                    .clone();
                self.choose_composer_candidate_tx(&chosen, tx);
                return true;
            }
            let override_mode = self
                .live_mode
                .then(|| self.effective_running_send_mode(is_mod_enter));
            if (self.composer.has_content() && self.block_unavailable_draft())
                || self.intercept_disabled_capability_for_composer_submit(override_mode)
            {
                return true;
            }
            self.pending_capability_enable = None;
        }
        let prev_active = self.composer.popup_active;
        let was_new_thread = matches!(self.home_view, HomeView::NewThread);
        let before = self.composer.submit_count;
        let handled = self.composer.handle_key(ev);
        if handled
            && matches!(ev.key, Key::Down | Key::Up)
            && self.composer.popup_active != prev_active
        {
            let candidates = self.composer.filtered_candidates();
            let active = self.composer.popup_active;
            let is_section_first = candidates.get(active).is_some_and(|item| {
                candidates.iter().any(|c| c.section_id != item.section_id)
                    && (active == 0
                        || candidates
                            .get(active - 1)
                            .is_some_and(|prev| prev.section_id != item.section_id))
            });
            if is_section_first && let Some(item) = candidates.get(active) {
                let header_key = format!("composer-popup-section-{}", item.section_id);
                let row_key = format!("composer-popup-row-{active}");
                if active == 0 || ev.key == Key::Up {
                    tx.scroll_into_view_in("composer_popup_list", row_key);
                    tx.scroll_into_view_in("composer_popup_list", header_key);
                } else {
                    tx.scroll_into_view_in("composer_popup_list", header_key);
                    tx.scroll_into_view_in("composer_popup_list", row_key);
                }
            } else {
                tx.scroll_into_view_in(
                    "composer_popup_list",
                    format!("composer-popup-row-{active}"),
                );
            }
        }
        if self.composer.submit_count > before {
            if self.live_mode {
                let running_mode = self.effective_running_send_mode(is_mod_enter);
                if let Some(msg) = self.composer.messages.last().cloned() {
                    self.dispatch_submitted_message_with_mode(
                        msg.text,
                        msg.attachments,
                        msg.skill_refs,
                        msg.kb_mentions,
                        Some(running_mode),
                        tx,
                    );
                }
            } else {
                if was_new_thread {
                    self.home_view = HomeView::Thread("th_showcase".into());
                }
                if let Some(msg) = self.composer.messages.last().cloned() {
                    for img in &msg.attachments {
                        self.cache_local_image_for_bubble(img);
                    }
                    let row_key = format!("u-local-{}", msg.id);
                    self.launch_sent_bubble(&row_key, was_new_thread, tx);
                }
            }
        }
        handled
    }

    pub(crate) fn submit_plain_prompt_tx(&mut self, prompt: String, tx: &mut Tx) {
        let was_new_thread = matches!(self.home_view, HomeView::NewThread);
        self.composer.edit.replace_text(&prompt);
        if self.block_unavailable_draft() {
            return;
        }
        if self.composer.submit() {
            let skill_refs = self
                .composer
                .messages
                .last()
                .map(|m| m.skill_refs.clone())
                .unwrap_or_default();
            if self.live_mode {
                self.dispatch_submitted_message(prompt, Vec::new(), skill_refs, tx);
            } else {
                if was_new_thread {
                    self.home_view = HomeView::Thread("th_showcase".into());
                }
                if let Some(msg) = self.composer.messages.last() {
                    let row_key = format!("u-local-{}", msg.id);
                    self.launch_sent_bubble(&row_key, was_new_thread, tx);
                }
            }
        }
    }

    pub(crate) fn submit_composer_live_tx(&mut self, tx: &mut Tx) {
        self.submit_composer_with_running_mode_tx(None, tx);
    }

    /// Submits the composer in live mode, optionally overriding the running send mode
    /// (`Queue` vs `Steer`) when the active thread is already running.
    pub fn submit_composer_with_running_mode_tx(
        &mut self,
        override_mode: Option<RunningSendMode>,
        tx: &mut Tx,
    ) {
        if !self.live_mode {
            self.submit_composer_tx(tx);
            return;
        }
        if let Some(host) = self.active_thread_offline_host() {
            self.show_toast(format!("主机「{}」当前离线，重连后可继续发送", host.name));
            return;
        }
        if self.composer.is_composing() {
            self.composer.blocked_during_preedit += 1;
            return;
        }
        if !self.composer.has_content() {
            return;
        }
        let body = self.composer.edit.text.trim().to_owned();
        if self.composer.pending_images.is_empty()
            && self.composer.pending_skills.is_empty()
            && self.composer.pending_mcps.is_empty()
            && self.composer.edit.pills().next().is_none()
            && self.composer.pending_kb_mentions.is_empty()
            && let Some(rewritten) = self.try_execute_slash_command(&body, tx)
        {
            if let Some(prompt) = rewritten {
                self.submit_plain_prompt_tx(prompt, tx);
            } else if let Some(pending) = self.pending_capability_enable.as_mut() {
                pending.override_running_mode = override_mode;
            }
            return;
        }
        if self.block_unavailable_draft()
            || self.intercept_disabled_capability_for_composer_submit(override_mode)
        {
            return;
        }
        self.pending_capability_enable = None;
        if self.composer.submit()
            && let Some(msg) = self.composer.messages.last().cloned()
        {
            self.dispatch_submitted_message_with_mode(
                msg.text,
                msg.attachments,
                msg.skill_refs,
                msg.kb_mentions,
                override_mode,
                tx,
            );
        }
    }

    fn snapshot_slash_draft(&self, raw: &str) -> ComposerDraftSnapshot {
        if !self.composer.edit.text.is_empty() {
            return self.composer.snapshot_draft();
        }
        let mut snap = self.composer.snapshot_draft();
        snap.edit.replace_text(raw);
        snap.edit.set_caret(snap.edit.text.len());
        snap
    }

    fn required_builtin_mcp_for_skill_ref(
        &self,
        skill: &SkillRef,
    ) -> Option<(&'static str, &'static str)> {
        required_builtin_mcp_for_skill(&skill.name)
            .or_else(|| {
                skill
                    .id
                    .rsplit(':')
                    .next()
                    .and_then(required_builtin_mcp_for_skill)
            })
            .or_else(|| {
                self.composer
                    .available_skills
                    .iter()
                    .find(|s| s.id == skill.id)
                    .and_then(|s| required_builtin_mcp_for_skill(&s.slug))
            })
    }

    fn detect_disabled_required_capabilities(
        &self,
        host_id: &HostId,
        skill_refs: &[SkillRef],
        mcp_refs: &[McpChipRef],
    ) -> Vec<(&'static str, &'static str)> {
        let mut missing: Vec<(&'static str, &'static str)> = Vec::new();
        let mut push_missing = |mcp_id: &'static str, display_name: &'static str| {
            if !self.is_builtin_mcp_enabled_on_host(host_id, mcp_id)
                && !missing.iter().any(|(existing, _)| *existing == mcp_id)
            {
                missing.push((mcp_id, display_name));
            }
        };
        for skill in skill_refs {
            if let Some((mcp_id, display_name)) = self.required_builtin_mcp_for_skill_ref(skill) {
                push_missing(mcp_id, display_name);
            }
        }
        for mcp in mcp_refs {
            let required = match mcp.id.as_str() {
                "builtin:computer-use" => {
                    Some(("builtin:computer-use", "桌面控制（computer-use）"))
                }
                "builtin:browser-use" => Some(("builtin:browser-use", "浏览器控制（browser-use）")),
                _ => None,
            };
            if let Some((mcp_id, display_name)) = required {
                push_missing(mcp_id, display_name);
            }
        }
        missing
    }

    /// Checks whether the current composer draft references any disabled built-in capability MCP
    /// (`builtin:computer-use` / `builtin:browser-use`). If so, stashes the submission and draft
    /// snapshot into `self.pending_capability_enable` without sending, returning `true`.
    pub(crate) fn intercept_disabled_capability_for_composer_submit(
        &mut self,
        override_running_mode: Option<RunningSendMode>,
    ) -> bool {
        if self.composer.is_composing() {
            return false;
        }
        let Some(payload) = self.composer.build_submission_payload() else {
            return false;
        };
        let target_host = self.active_thread_host_id();
        let missing_mcps = self.detect_disabled_required_capabilities(
            &target_host,
            &payload.skill_refs,
            &payload.mcp_refs,
        );
        if missing_mcps.is_empty() {
            return false;
        }
        let remaining_mcps: Vec<McpChipRef> = payload
            .mcp_refs
            .iter()
            .filter(|m| !missing_mcps.iter().any(|(id, _)| *id == m.id))
            .cloned()
            .collect();
        let mut text_only_prefix = crate::composer::format_kb_mentions_instruction_prefix(
            &self.composer.pending_kb_mentions,
        );
        text_only_prefix.push_str(&format_mcp_instruction_prefix(&remaining_mcps));
        let text_only_text = if text_only_prefix.is_empty() {
            payload.raw_body.clone()
        } else if payload.raw_body.is_empty() {
            text_only_prefix.trim_end().to_owned()
        } else {
            format!("{text_only_prefix}{}", payload.raw_body)
        };
        let draft_snapshot = self.composer.snapshot_draft();
        let attachments = self.composer.pending_images.clone();
        self.composer.clear_draft();
        self.pending_capability_enable = Some(PendingCapabilityEnablePrompt {
            missing_mcps,
            host_id: target_host,
            text: payload.body,
            text_only_text,
            mention_pills: payload.mention_pills,
            attachments,
            skill_refs: payload.skill_refs,
            override_running_mode,
            draft_snapshot,
        });
        true
    }

    /// Confirms the non-modal capability enablement bar:
    /// - `enable_mcp = true` (`[启用并发送]`): enables all required disabled built-in MCPs on the
    ///   target host and dispatches immediately with full skill refs and instructions.
    /// - `enable_mcp = false` (`[仅发送文本]`): dispatches text-only without enabling MCPs,
    ///   stripping disabled capability `skill_refs`, disabled `[MCP: ...]` instructions, and
    ///   `/computer` / `/browser` / `/chrome` rewrites while preserving any other enabled skills.
    pub fn confirm_pending_capability_enable(&mut self, enable_mcp: bool, tx: &mut Tx) {
        if self.pending_capability_enable.is_some() && self.block_unavailable_draft() {
            return;
        }
        let Some(pending) = self.pending_capability_enable.take() else {
            return;
        };
        let (final_text, final_skill_refs) = if enable_mcp {
            for &(mcp_id, _) in &pending.missing_mcps {
                self.toggle_mcp_server_on_host(pending.host_id.clone(), mcp_id, true);
            }
            let joined = pending
                .missing_mcps
                .iter()
                .map(|(_, name)| *name)
                .collect::<Vec<_>>()
                .join("与");
            self.show_toast(format!("已启用{joined}"));
            (pending.text, pending.skill_refs)
        } else {
            let filtered_skills: Vec<SkillRef> = pending
                .skill_refs
                .into_iter()
                .filter(|sr| {
                    self.required_builtin_mcp_for_skill_ref(sr)
                        .is_none_or(|(mcp_id, _)| {
                            !pending.missing_mcps.iter().any(|(id, _)| *id == mcp_id)
                        })
                })
                .collect();
            (pending.text_only_text, filtered_skills)
        };
        let was_new_thread = matches!(self.home_view, HomeView::NewThread);
        let msg_id = self.composer.next_msg_id;
        self.composer.next_msg_id = self.composer.next_msg_id.saturating_add(1);
        self.composer.messages.push(SentMessage {
            kb_mentions: pending.draft_snapshot.pending_kb_mentions.clone(),
            id: msg_id,
            text: final_text.clone(),
            pills: pending.mention_pills.clone(),
            attachments: pending.attachments.clone(),
            skill_refs: final_skill_refs.clone(),
        });
        self.composer.submit_count += 1;
        if self.live_mode {
            self.dispatch_submitted_message_with_mode(
                final_text,
                pending.attachments,
                final_skill_refs,
                pending.draft_snapshot.pending_kb_mentions,
                pending.override_running_mode,
                tx,
            );
        } else {
            if was_new_thread {
                self.home_view = HomeView::Thread("th_showcase".into());
            }
            for img in &pending.attachments {
                self.cache_local_image_for_bubble(img);
            }
            let row_key = format!("u-local-{msg_id}");
            self.launch_sent_bubble(&row_key, was_new_thread, tx);
        }
    }

    /// Cancels the non-modal capability enablement bar (`[取消]`) and restores the stashed draft
    /// cleanly only when the user has not already started typing new content.
    pub fn cancel_pending_capability_enable(&mut self, tx: &mut Tx) {
        let Some(pending) = self.pending_capability_enable.take() else {
            return;
        };
        if !self.composer.has_content() {
            self.composer.restore_draft(pending.draft_snapshot);
        }
        self.composer.edit.focused = true;
        tx.focus_when_shown("composer_input", false);
    }

    pub(crate) fn reconcile_live_sends(&mut self) {
        if self.pending_live_sends.is_empty() {
            return;
        }
        let mut claimed = std::collections::HashMap::<String, HashSet<u64>>::new();
        for item in &self.pending_live_sends {
            if let (Some(tid), Some(seq)) = (&item.thread_id, item.matched_seq) {
                claimed.entry(tid.clone()).or_default().insert(seq);
            }
        }

        for opt in &mut self.pending_live_sends {
            if opt.matched_seq.is_some() {
                continue;
            }
            let Some(tid) = opt.thread_id.as_ref() else {
                continue;
            };
            let Some(tl) = self.store.timeline(&ThreadId(tid.clone())) else {
                continue;
            };
            let used = claimed.entry(tid.clone()).or_default();
            let start = tl.events.partition_point(|ev| ev.seq <= opt.baseline_seq);
            let matched = tl.events[start..].iter().find(|ev| {
                let ThreadEventPayload::MessageUser {
                    text,
                    attachments,
                    skill_refs,
                } = &ev.payload
                else {
                    return false;
                };
                if used.contains(&ev.seq) {
                    return false;
                }
                if let (Some(expected), Some(observed)) = (&opt.run_id, &ev.run_id) {
                    return expected == observed;
                }
                text.trim() == opt.text.trim()
                    && attachments.len() == opt.attachments.len()
                    && *skill_refs == opt.skill_refs
            });
            if let Some(ev) = matched {
                opt.matched_seq = Some(ev.seq);
                used.insert(ev.seq);
            }
        }
        // Pending requests still need their recovery data even after a burst.
        if self.pending_live_sends.len() > 64 {
            let mut excess = self
                .pending_live_sends
                .iter()
                .filter(|o| o.matched_seq.is_some())
                .count()
                .saturating_sub(64);
            self.pending_live_sends.retain(|o| {
                if excess > 0 && o.matched_seq.is_some() {
                    excess -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }

    fn dispatch_submitted_message(
        &mut self,
        text: String,
        attachments: Vec<ComposerImageDraft>,
        skill_refs: Vec<SkillRef>,
        tx: &mut Tx,
    ) {
        self.dispatch_submitted_message_with_mode(
            text,
            attachments,
            skill_refs,
            Vec::new(),
            None,
            tx,
        );
    }

    fn dispatch_submitted_message_with_mode(
        &mut self,
        text: String,
        attachments: Vec<ComposerImageDraft>,
        skill_refs: Vec<SkillRef>,
        kb_mentions: Vec<crate::composer::KbMentionRef>,
        override_running_mode: Option<RunningSendMode>,
        tx: &mut Tx,
    ) {
        self.user_message_menu = None;
        // Live history belongs to the Host timeline. Keep only the most
        // recent local submission, avoiding an unbounded second image cache.
        if self.composer.messages.len() > 1 {
            self.composer
                .messages
                .drain(..self.composer.messages.len() - 1);
        }
        let created_at_ms = chrono::Utc::now().timestamp_millis();
        if let HomeView::Thread(tid) = self.home_view.clone()
            && self.is_thread_running(&tid)
        {
            let mode = override_running_mode.unwrap_or(self.settings.running_send_mode);
            let item = QueuedFollowUp {
                kb_mentions,
                id: self.allocate_follow_up_id(),
                text,
                attachments,
                skill_refs,
                instance_id: self.selected_instance_id.clone(),
                model_id: self.selected_model_id.clone(),
                effort: self.effective_selected_effort(),
                permission_mode: self.selected_permission_mode,
                plan_mode: self.selected_plan_mode,
            };
            match mode {
                RunningSendMode::Queue => self.enqueue_follow_up(&tid, item),
                RunningSendMode::Steer => self.start_steer_follow_up(&tid, item),
            }
            return;
        }
        let upload_images: Vec<UploadImagePayload> = attachments
            .iter()
            .map(|img| UploadImagePayload {
                local_id: img.local_id,
                file_name: img.file_name.clone(),
                mime_type: img.mime_type.clone(),
                bytes: Arc::clone(&img.bytes),
            })
            .collect();
        match self.home_view.clone() {
            HomeView::NewThread => {
                let Some(project_id) = self.selected_project_id.clone() else {
                    self.show_toast("请先点击侧栏「添加项目」选择一个文件夹");
                    return;
                };
                let host_id = self
                    .project_by_id(&project_id)
                    .map(|p| p.host_id.clone())
                    .unwrap_or_else(|| self.selected_host_id.clone());
                if let Some(host) = self.host_meta(&host_id)
                    && !host.online
                {
                    self.show_toast(format!("主机「{}」当前离线，重连后可继续发送", host.name));
                    return;
                }
                let Some(instance_id) =
                    self.selected_composer_agent().map(|agent| agent.id.clone())
                else {
                    self.show_toast("当前主机没有就绪的 Agent，请先在设置中安装或登录");
                    return;
                };
                let local_id = self.allocate_local_send_id();
                self.pending_live_sends.push(OptimisticUserMessage {
                    kb_mentions: kb_mentions.clone(),
                    id: local_id,
                    thread_id: None,
                    text: text.clone(),
                    attachments,
                    skill_refs: skill_refs.clone(),
                    baseline_seq: 0,
                    matched_seq: None,
                    run_id: None,
                    created_at_ms,
                });
                // Enter optimistic thread view immediately in the same input commit so
                // `u-local-{id}/bubble` mounts NOW and `Tx::launch` flies it directly out of the
                // centered New-Thread composer (`composer_input`) before `ThreadCreated` arrives.
                self.track_new_conversation(local_id);
                self.home_view = HomeView::PendingThread(local_id);
                self.active_thread_tab = "main".into();
                self.thread_details_popover_open = false;
                self.composer_context_popover_open = false;
                self.transcript_motion.clear();
                self.reset_transcript_follow_bottom();
                let row_key = format!("u-local-{local_id}");
                self.launch_sent_bubble(&row_key, true, tx);
                let effort = self.effective_selected_effort();
                self.send_bridge(BridgeCommand::ThreadCreate {
                    local_send_id: local_id,
                    host_id: HostId(host_id),
                    project_id: ProjectId(project_id),
                    worktree_id: self.selected_worktree_id.clone().map(WorktreeId),
                    instance_id,
                    model_id: self.selected_model_id.clone(),
                    effort,
                    permission_mode: self.selected_permission_mode,
                    plan_mode: self.selected_plan_mode,
                    text,
                    images: upload_images,
                    kb_refs: kb_mentions.iter().map(|m| m.wire()).collect(),
                    skill_refs,
                });
            }
            HomeView::Schedules => {}
            HomeView::PendingThread(_) => {
                self.show_toast("正在创建会话，请稍候…");
            }
            HomeView::Thread(tid) => {
                let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() else {
                    self.show_toast("当前会话尚未就绪");
                    return;
                };
                if let Some(host) = self.host_meta(&th.host_id.0)
                    && !host.online
                {
                    self.show_toast(format!("主机「{}」当前离线，重连后可继续发送", host.name));
                    return;
                }
                self.user_interrupted_threads.remove(&tid);
                let baseline_seq = self
                    .store
                    .timeline(&th.id)
                    .and_then(|tl| tl.events.last().map(|e| e.seq))
                    .unwrap_or(0);
                let local_id = self.allocate_local_send_id();
                self.pending_live_sends.push(OptimisticUserMessage {
                    kb_mentions: kb_mentions.clone(),
                    id: local_id,
                    thread_id: Some(tid.clone()),
                    text: text.clone(),
                    attachments,
                    skill_refs: skill_refs.clone(),
                    baseline_seq,
                    matched_seq: None,
                    run_id: None,
                    created_at_ms,
                });
                let row_key = format!("u-local-{local_id}");
                self.launch_sent_bubble(&row_key, false, tx);
                let effort = self.effective_selected_effort();
                self.send_bridge(BridgeCommand::RunStart {
                    local_send_id: local_id,
                    host_id: th.host_id,
                    thread_id: th.id,
                    text,
                    instance_id: self.selected_instance_id.clone(),
                    model_id: self.selected_model_id.clone(),
                    effort,
                    permission_mode: Some(self.selected_permission_mode),
                    plan_mode: Some(self.selected_plan_mode),
                    images: upload_images,
                    kb_refs: kb_mentions.iter().map(|m| m.wire()).collect(),
                    skill_refs,
                });
            }
        }
    }

    pub fn enqueue_follow_up(&mut self, tid: &str, item: QueuedFollowUp) {
        self.thread_follow_up_queues
            .entry(tid.to_owned())
            .or_default()
            .push(item);
        self.show_toast("已加入待发队列（本轮结束后自动发送）");
    }

    pub fn start_steer_follow_up(&mut self, tid: &str, item: QueuedFollowUp) {
        let Some(th) = self.store.thread(&ThreadId(tid.to_owned())).cloned() else {
            self.enqueue_follow_up(tid, item);
            return;
        };
        if let Some(host_name) = self
            .host_meta(&th.host_id.0)
            .filter(|h| !h.online)
            .map(|h| h.name.clone())
        {
            self.thread_follow_up_queues
                .entry(tid.to_owned())
                .or_default()
                .insert(0, item);
            self.show_toast(format!("主机「{host_name}」当前离线，已暂存至待发队列"));
            return;
        }
        if !self.is_thread_running(tid) {
            self.dispatch_queued_follow_up_now(tid, item);
            return;
        }
        self.user_interrupted_threads.remove(tid);
        let local_steer_id = self.allocate_follow_up_id();
        let upload_images: Vec<UploadImagePayload> = item
            .attachments
            .iter()
            .map(|img| UploadImagePayload {
                local_id: img.local_id,
                file_name: img.file_name.clone(),
                mime_type: img.mime_type.clone(),
                bytes: Arc::clone(&img.bytes),
            })
            .collect();
        let run_id = self
            .store
            .timeline(&th.id)
            .and_then(|tl| tl.active_run.as_ref().map(|r| r.id.clone()))
            .or(th.last_run_id);
        let text = item.text.clone();
        let skill_refs = item.skill_refs.clone();
        let kb_refs = item.kb_mentions.iter().map(|m| m.wire()).collect();
        self.pending_steer_inflight
            .insert(local_steer_id, (tid.to_owned(), item));
        self.send_bridge(BridgeCommand::RunSteer {
            kb_refs,
            local_steer_id,
            host_id: th.host_id,
            thread_id: th.id,
            run_id,
            text,
            images: upload_images,
            skill_refs,
        });
    }

    /// Removes `item_id` from the active thread's follow-up queue and either steers the live run
    /// (if running) or immediately dispatches it (if idle).
    pub fn steer_queued_follow_up(&mut self, item_id: u64) {
        let HomeView::Thread(tid) = self.home_view.clone() else {
            return;
        };
        let Some(item) = self.take_queued_follow_up(&tid, item_id) else {
            return;
        };
        if self.is_thread_running(&tid) {
            self.start_steer_follow_up(&tid, item);
        } else {
            self.dispatch_queued_follow_up_now(&tid, item);
        }
    }

    /// Pops `item_id` from the active thread's queue into the composer for editing (preserving any
    /// non-empty composer draft by pushing it to the queue first so nothing is lost).
    pub fn edit_queued_follow_up(&mut self, item_id: u64) {
        let HomeView::Thread(tid) = self.home_view.clone() else {
            return;
        };
        let Some(item) = self.take_queued_follow_up(&tid, item_id) else {
            return;
        };
        self.pending_capability_enable = None;
        if let Some(payload) = self.composer.build_submission_payload() {
            let current_attachments = std::mem::take(&mut self.composer.pending_images);
            let kb_mentions = std::mem::take(&mut self.composer.pending_kb_mentions);
            self.composer.clear_draft();
            let saved = QueuedFollowUp {
                kb_mentions,
                id: self.allocate_follow_up_id(),
                text: payload.body,
                attachments: current_attachments,
                skill_refs: payload.skill_refs,
                instance_id: self.selected_instance_id.clone(),
                model_id: self.selected_model_id.clone(),
                effort: self.effective_selected_effort(),
                permission_mode: self.selected_permission_mode,
                plan_mode: self.selected_plan_mode,
            };
            self.thread_follow_up_queues
                .entry(tid)
                .or_default()
                .push(saved);
        }
        self.composer.pending_images.clear();
        for draft in item.attachments {
            let _ = self.cache_composer_image_handle(&draft);
            self.composer.pending_images.push(draft);
        }
        self.composer
            .restore_turn(&item.text, &item.skill_refs, item.kb_mentions);
    }

    /// Removes `item_id` from the active thread's follow-up queue.
    pub fn remove_queued_follow_up(&mut self, item_id: u64) {
        let HomeView::Thread(tid) = self.home_view.clone() else {
            return;
        };
        let _ = self.take_queued_follow_up(&tid, item_id);
    }

    fn take_queued_follow_up(&mut self, tid: &str, item_id: u64) -> Option<QueuedFollowUp> {
        let queue = self.thread_follow_up_queues.get_mut(tid)?;
        let pos = queue.iter().position(|q| q.id == item_id)?;
        let item = queue.remove(pos);
        if queue.is_empty() {
            self.thread_follow_up_queues.remove(tid);
            self.follow_up_queue_expanded = false;
        }
        Some(item)
    }

    fn pop_front_queued_follow_up(&mut self, tid: &str) -> Option<QueuedFollowUp> {
        let queue = self.thread_follow_up_queues.get_mut(tid)?;
        if queue.is_empty() {
            return None;
        }
        let item = queue.remove(0);
        if queue.is_empty() {
            self.thread_follow_up_queues.remove(tid);
            self.follow_up_queue_expanded = false;
        }
        Some(item)
    }

    pub fn dispatch_queued_follow_up_now(&mut self, tid: &str, item: QueuedFollowUp) {
        let Some(th) = self.store.thread(&ThreadId(tid.to_owned())).cloned() else {
            return;
        };
        if let Some(host_name) = self
            .host_meta(&th.host_id.0)
            .filter(|h| !h.online)
            .map(|h| h.name.clone())
        {
            self.thread_follow_up_queues
                .entry(tid.to_owned())
                .or_default()
                .insert(0, item);
            self.show_toast(format!("主机「{host_name}」当前离线，已保留待发消息"));
            return;
        }
        self.user_interrupted_threads.remove(tid);
        let upload_images: Vec<UploadImagePayload> = item
            .attachments
            .iter()
            .map(|img| UploadImagePayload {
                local_id: img.local_id,
                file_name: img.file_name.clone(),
                mime_type: img.mime_type.clone(),
                bytes: Arc::clone(&img.bytes),
            })
            .collect();
        let baseline_seq = self
            .store
            .timeline(&th.id)
            .and_then(|tl| tl.events.last().map(|e| e.seq))
            .unwrap_or(0);
        let local_id = self.allocate_local_send_id();
        self.pending_live_sends.push(OptimisticUserMessage {
            kb_mentions: item.kb_mentions.clone(),
            id: local_id,
            thread_id: Some(tid.to_owned()),
            text: item.text.clone(),
            attachments: item.attachments,
            skill_refs: item.skill_refs.clone(),
            baseline_seq,
            matched_seq: None,
            run_id: None,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        });
        if matches!(&self.home_view, HomeView::Thread(active_tid) if active_tid == tid) {
            self.pending_scroll_transcript_bottom = true;
        }
        self.send_bridge(BridgeCommand::RunStart {
            local_send_id: local_id,
            host_id: th.host_id,
            thread_id: th.id,
            text: item.text,
            instance_id: item.instance_id,
            model_id: item.model_id,
            effort: item.effort,
            permission_mode: Some(item.permission_mode),
            plan_mode: Some(item.plan_mode),
            images: upload_images,
            kb_refs: item.kb_mentions.iter().map(|m| m.wire()).collect(),
            skill_refs: item.skill_refs,
        });
    }

    pub fn handle_run_steer_outcome(
        &mut self,
        local_steer_id: u64,
        _thread_id: ThreadId,
        steered: bool,
        error: Option<String>,
    ) {
        if self.try_handle_bot_run_steer_outcome(local_steer_id, steered, error.as_deref()) {
            return;
        }
        let Some((tid, item)) = self.pending_steer_inflight.remove(&local_steer_id) else {
            return;
        };
        if !steered
            && (!item.kb_mentions.is_empty()
                || !pigcode_host::kb::parse_kb_prompt_mentions(&item.text).is_empty())
        {
            // Never auto-drain a rejected reference on the next run completion.
            self.restore_unsent(OptimisticUserMessage {
                id: item.id,
                thread_id: Some(tid),
                text: item.text,
                attachments: item.attachments,
                skill_refs: item.skill_refs,
                kb_mentions: item.kb_mentions,
                baseline_seq: 0,
                matched_seq: None,
                run_id: None,
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            });
            self.show_toast(
                error.unwrap_or_else(|| "当前 Agent 无法插话，已保留引用和草稿。".into()),
            );
            return;
        }
        if let Some(err) = error {
            self.thread_follow_up_queues
                .entry(tid)
                .or_default()
                .insert(0, item);
            self.show_toast(err);
            return;
        }
        if steered {
            self.show_toast("已实时插话到当前回合");
            return;
        }
        // Native mid-turn steering not supported or no active turn: gracefully interrupt then send
        // (or send immediately if the turn already finished in the meantime).
        if !self.is_thread_running(&tid) {
            self.dispatch_queued_follow_up_now(&tid, item);
            return;
        }
        if let Some(previous) = self.pending_steer_after_interrupt.insert(tid.clone(), item) {
            self.thread_follow_up_queues
                .entry(tid.clone())
                .or_default()
                .insert(0, previous);
        }
        if let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() {
            let run_id = self
                .store
                .timeline(&th.id)
                .and_then(|tl| tl.active_run.as_ref().map(|r| r.id.clone()))
                .or(th.last_run_id);
            self.send_bridge(BridgeCommand::RunInterrupt {
                host_id: th.host_id,
                thread_id: th.id,
                run_id,
            });
            self.show_toast("正在中断当前回合以发送插话…");
        }
    }

    fn handle_thread_run_terminal(&mut self, host_id: &HostId, tid: &str, completed_cleanly: bool) {
        self.handle_bot_thread_run_terminal(host_id, &ThreadId(tid.to_owned()), completed_cleanly);
        // 1. A steer fallback waiting for `run.interrupt` always dispatches immediately.
        if let Some(steer_item) = self.pending_steer_after_interrupt.remove(tid) {
            self.user_interrupted_threads.remove(tid);
            self.dispatch_queued_follow_up_now(tid, steer_item);
            return;
        }
        let user_stopped = self.user_interrupted_threads.remove(tid);
        if !completed_cleanly || user_stopped {
            if !self.queued_follow_ups(tid).is_empty()
                && matches!(&self.home_view, HomeView::Thread(active_tid) if active_tid == tid)
            {
                self.show_toast("已保留待发队列中的消息，可编辑或点击发送");
            }
            return;
        }
        // 2. Normal completion: auto-drain the front queued follow-up when idle with no pending prompt.
        if self.is_thread_running(tid) || self.thread_has_pending_request(tid) {
            return;
        }
        if let Some(next_item) = self.pop_front_queued_follow_up(tid) {
            self.dispatch_queued_follow_up_now(tid, next_item);
        }
    }

    /// Sends `run.interrupt` for the currently active thread (preserving any queued follow-ups).
    pub fn interrupt_active_run(&mut self) {
        let HomeView::Thread(tid) = self.home_view.clone() else {
            return;
        };
        let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() else {
            return;
        };
        self.user_interrupted_threads.insert(tid.clone());
        if let Some(pending_steer) = self.pending_steer_after_interrupt.remove(&tid) {
            self.thread_follow_up_queues
                .entry(tid)
                .or_default()
                .insert(0, pending_steer);
        }
        let run_id: Option<RunId> = self
            .store
            .timeline(&th.id)
            .and_then(|tl| tl.active_run.as_ref().map(|r| r.id.clone()))
            .or(th.last_run_id);
        self.send_bridge(BridgeCommand::RunInterrupt {
            host_id: th.host_id,
            thread_id: th.id,
            run_id,
        });
        self.show_toast("正在停止当前运行…");
    }

    /// Responds to the first pending approval request on the active thread.
    pub fn respond_pending_approval(&mut self, decision: ProtoApprovalDecision) {
        self.respond_pending_approval_with_reason(decision, None);
    }

    /// Responds to the first pending approval request on the active thread with optional feedback.
    pub fn respond_pending_approval_with_reason(
        &mut self,
        decision: ProtoApprovalDecision,
        reason: Option<String>,
    ) {
        let HomeView::Thread(tid) = &self.home_view else {
            return;
        };
        let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() else {
            return;
        };
        let Some(req) = self
            .store
            .timeline(&th.id)
            .and_then(ThreadTimeline::first_pending_request)
            .cloned()
        else {
            return;
        };
        let cleaned_reason = reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty());
        self.approval_deny_feedback_open = false;
        self.approval_deny_feedback_edit.replace_text("");
        self.send_bridge(BridgeCommand::RespondApproval {
            host_id: th.host_id,
            request_id: req.id,
            decision,
            reason: cleaned_reason,
        });
    }

    /// Submits a `Deny` response using the current inline feedback text input.
    pub fn submit_pending_approval_deny_feedback(&mut self) {
        let reason = self.approval_deny_feedback_edit.text.trim().to_owned();
        self.respond_pending_approval_with_reason(
            ProtoApprovalDecision::Deny,
            (!reason.is_empty()).then_some(reason),
        );
    }

    /// Quick-confirms the active thread's pending Approval (`AllowOnce`) or Question card on `⌘↩`.
    pub fn try_quick_confirm_pending_request(&mut self) -> bool {
        let Some(req) = self
            .active_timeline()
            .and_then(ThreadTimeline::first_pending_request)
            .cloned()
        else {
            return false;
        };
        match req.kind {
            PendingRequestKind::Approval => {
                self.respond_pending_approval(ProtoApprovalDecision::AllowOnce);
                true
            }
            PendingRequestKind::Question => {
                self.submit_pending_question();
                true
            }
        }
    }

    /// Exits Plan Mode on the active thread and dispatches an execution prompt for the produced plan.
    pub fn execute_current_plan_tx(&mut self, tx: &mut Tx) {
        self.selected_plan_mode = false;
        self.submit_plain_prompt_tx("请按照上述计划开始实施。".to_owned(), tx);
    }

    /// Toggles an option for a pending `AskUserQuestion` prompt.
    pub fn toggle_question_option(&mut self, question_id: &str, label: &str, multi_select: bool) {
        let entry = self
            .question_draft_selected
            .entry(question_id.to_owned())
            .or_default();
        if multi_select {
            if let Some(pos) = entry.iter().position(|x| x == label) {
                entry.remove(pos);
            } else {
                entry.push(label.to_owned());
            }
        } else {
            entry.clear();
            entry.push(label.to_owned());
        }
    }

    /// Submits all drafted answers for the first pending `AskUserQuestion` request.
    pub fn submit_pending_question(&mut self) {
        let HomeView::Thread(tid) = &self.home_view else {
            return;
        };
        let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() else {
            return;
        };
        let Some(req) = self
            .store
            .timeline(&th.id)
            .and_then(ThreadTimeline::first_pending_request)
            .cloned()
        else {
            return;
        };
        let questions = req.questions.unwrap_or_default();
        let answers: Vec<QuestionAnswer> = questions
            .iter()
            .map(|q| {
                let selected = self
                    .question_draft_selected
                    .get(&q.id)
                    .cloned()
                    .unwrap_or_default();
                let custom = self
                    .question_draft_custom
                    .get(&q.id)
                    .map(|e| e.text.trim().to_owned())
                    .filter(|s| !s.is_empty());
                QuestionAnswer {
                    question_id: q.id.clone(),
                    selected,
                    custom_text: custom,
                }
            })
            .collect();
        self.question_draft_selected.clear();
        self.question_draft_custom.clear();
        self.send_bridge(BridgeCommand::AnswerQuestion {
            host_id: th.host_id,
            request_id: req.id,
            answers,
        });
    }

    /// Opens native OS folder picker and registers the chosen directory via `project.add`.
    pub fn pick_and_add_project(&mut self) {
        if !self.live_mode {
            self.show_toast("请运行完整桌面端以选择本地项目文件夹");
            return;
        }
        let host_id = self
            .local_host_id
            .clone()
            .unwrap_or_else(|| HostId(self.selected_host_id.clone()));
        self.send_bridge(BridgeCommand::PickProjectFolder { host_id });
    }

    /// Adds a local project directory programmatically via `project.add` (used by tests & CLI).
    #[allow(dead_code)]
    pub fn add_project_path(&mut self, root_path: impl Into<String>, name: Option<String>) {
        let host_id = self
            .local_host_id
            .clone()
            .unwrap_or_else(|| HostId(self.selected_host_id.clone()));
        self.send_bridge(BridgeCommand::ProjectAdd {
            host_id,
            root_path: root_path.into(),
            name,
        });
    }

    pub(crate) fn remove_project_live(&mut self, project_id: &str) {
        let host_id = self
            .project_by_id(project_id)
            .map(|p| HostId(p.host_id.clone()))
            .or_else(|| self.local_host_id.clone())
            .unwrap_or_else(|| HostId(self.selected_host_id.clone()));
        self.send_bridge(BridgeCommand::ProjectRemove {
            host_id,
            project_id: ProjectId(project_id.to_owned()),
        });
    }

    pub(crate) fn update_thread_live(
        &mut self,
        thread_id: &str,
        pinned: Option<bool>,
        archived: Option<bool>,
        read_seq: Option<u64>,
    ) {
        if !self.live_mode {
            return;
        }
        let Some(th) = self.store.thread(&ThreadId(thread_id.to_owned())).cloned() else {
            return;
        };
        self.send_bridge(BridgeCommand::ThreadUpdate {
            host_id: th.host_id,
            thread_id: th.id,
            pinned,
            archived,
            read_seq,
        });
    }

    /// Loads older timeline history page (`thread.events(beforeSeq)`).
    pub fn load_older_thread_events(&mut self) {
        let HomeView::Thread(tid) = &self.home_view else {
            return;
        };
        let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() else {
            return;
        };
        let Some(oldest) = self
            .store
            .timeline(&th.id)
            .and_then(|tl| tl.events.first().map(|e| e.seq))
        else {
            return;
        };
        self.send_bridge(BridgeCommand::ThreadLoadOlder {
            host_id: th.host_id,
            thread_id: th.id,
            before_seq: oldest,
        });
    }

    /// Creates a manual zero-pollution workspace checkpoint on the active thread.
    pub fn create_manual_checkpoint(&mut self) {
        self.create_manual_checkpoint_with_label(None);
    }

    /// Creates a manual workspace checkpoint with an optional custom label (`/checkpoint [label]`).
    pub fn create_manual_checkpoint_with_label(&mut self, custom_label: Option<String>) {
        if self.nav == PrimaryNav::Bots
            && (self.bot_workbench_git_target().is_none() || self.is_active_bot_thread_archived())
        {
            return;
        }
        let label = custom_label
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "手动检查点".into());
        if !self.live_mode {
            let workbench = self.current_workbench_mut();
            let seq = workbench.checkpoints.len() + 1;
            workbench.checkpoints.insert(
                0,
                CheckpointItem {
                    id: format!("cp_manual_{seq}"),
                    phase: CheckpointPhase::Manual,
                    label: Some(label.clone()),
                    created_at: "刚刚".into(),
                },
            );
            self.show_toast(format!("已创建检查点「{label}」"));
            return;
        }
        let Some((host_id, thread_id)) = self.checkpoint_action_target() else {
            self.show_toast("请先打开一个会话再创建检查点");
            return;
        };
        self.send_bridge(BridgeCommand::CheckpointCreate {
            host_id,
            thread_id,
            label: Some(label),
        });
    }

    /// Compacts the active thread's conversation context (`/compact [instructions]` or the
    /// one-click button inside the context-usage ring popover).
    pub fn compact_active_thread(&mut self, instructions: Option<String>) {
        self.composer_context_popover_open = false;
        if !self.live_mode {
            self.show_toast("已压缩当前演示上下文");
            return;
        }
        let HomeView::Thread(tid) = &self.home_view else {
            self.show_toast("请先打开一个会话再压缩上下文");
            return;
        };
        if self.is_active_thread_running() {
            self.show_toast("请等待当前回合完成后再压缩上下文");
            return;
        }
        let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned() else {
            return;
        };
        self.send_bridge(BridgeCommand::ThreadCompact {
            host_id: th.host_id,
            thread_id: th.id,
            instructions,
        });
    }

    /// Restores the workspace to `checkpoint_id` via `checkpoint.restore`.
    pub fn restore_checkpoint(&mut self, checkpoint_id: &str, label_desc: &str) {
        if self.nav == PrimaryNav::Bots
            && (self.bot_workbench_git_target().is_none()
                || self.is_active_bot_thread_archived()
                || !self
                    .current_workbench()
                    .checkpoints
                    .iter()
                    .any(|cp| cp.id == checkpoint_id))
        {
            return;
        }
        self.current_workbench_mut().confirming_checkpoint_id = None;
        if !self.live_mode {
            self.show_toast(format!("已恢复检查点「{label_desc}」"));
            return;
        }
        let Some((host_id, thread_id)) = self.checkpoint_action_target() else {
            return;
        };
        self.send_bridge(BridgeCommand::CheckpointRestore {
            host_id,
            thread_id,
            checkpoint_id: CheckpointId(checkpoint_id.to_owned()),
        });
    }

    fn checkpoint_action_target(&self) -> Option<(HostId, ThreadId)> {
        if self.nav == PrimaryNav::Bots {
            let (host_id, thread_id) = self.bot_workbench_git_target()?;
            return Some((host_id.clone(), thread_id.clone()));
        }
        let HomeView::Thread(tid) = &self.home_view else {
            return None;
        };
        self.store
            .thread(&ThreadId(tid.clone()))
            .map(|th| (th.host_id.clone(), th.id.clone()))
    }

    /// Fetches immutable per-turn `(baseline, final)` checkpoint diffs for ended turns in
    /// `thread_id` that are neither cached nor currently in-flight.
    pub fn fetch_missing_turn_checkpoint_diffs(&mut self, thread_id: &ThreadId) {
        if !self.live_mode {
            return;
        }
        let Some(th) = self.store.thread(thread_id).cloned() else {
            return;
        };
        let Some(tl) = self.store.timeline(thread_id) else {
            return;
        };
        let mut to_fetch = Vec::new();
        for turn in tl.projected_turns() {
            if !turn.status.is_ended() {
                continue;
            }
            if let Some((from_cp, to_cp)) = turn.checkpoint_pair() {
                let key = (from_cp.0.clone(), to_cp.0.clone());
                if !self.turn_checkpoint_diffs.contains_key(&key)
                    && !self.turn_checkpoint_diffs_in_flight.contains(&key)
                {
                    to_fetch.push((from_cp.clone(), to_cp.clone()));
                }
            }
        }
        for (from_cp, to_cp) in to_fetch {
            self.turn_checkpoint_diffs_in_flight
                .insert((from_cp.0.clone(), to_cp.0.clone()));
            self.send_bridge(BridgeCommand::TurnCheckpointDiff {
                host_id: th.host_id.clone(),
                thread_id: th.id.clone(),
                from_checkpoint_id: from_cp,
                to_checkpoint_id: to_cp,
            });
        }
    }

    /// Resolves the session-scoped checkpoint range `(first_baseline, latest_final_if_idle)` for
    /// `thread_id` when checkpoints exist.
    fn session_checkpoint_range(
        &self,
        thread_id: &ThreadId,
    ) -> Option<(CheckpointId, Option<CheckpointId>)> {
        let tl = self.store.timeline(thread_id)?;
        let is_running = tl.active_run.is_some();

        let first_baseline = tl
            .checkpoints
            .iter()
            .find(|c| c.phase == pigcode_protocol::CheckpointPhase::Baseline)
            .map(|c| c.id.clone())
            .or_else(|| {
                tl.events.iter().find_map(|ev| match &ev.payload {
                    ThreadEventPayload::CheckpointCreated {
                        checkpoint_id,
                        phase: pigcode_protocol::CheckpointPhase::Baseline,
                        ..
                    } => Some(checkpoint_id.clone()),
                    _ => None,
                })
            })?;

        let latest_final = if is_running {
            None
        } else {
            tl.checkpoints
                .iter()
                .rev()
                .find(|c| c.phase == pigcode_protocol::CheckpointPhase::Final)
                .map(|c| c.id.clone())
                .or_else(|| {
                    tl.events.iter().rev().find_map(|ev| match &ev.payload {
                        ThreadEventPayload::CheckpointCreated {
                            checkpoint_id,
                            phase: pigcode_protocol::CheckpointPhase::Final,
                            ..
                        } => Some(checkpoint_id.clone()),
                        _ => None,
                    })
                })
        };

        Some((first_baseline, latest_final))
    }

    /// Switches the workbench `改动` (Diff) tab scope (`当前会话` vs `工作区`) and refreshes it.
    pub fn set_workbench_diff_scope(&mut self, scope: WorkbenchDiffScope) {
        let workbench = self.current_workbench_mut();
        if workbench.diff_scope == scope && workbench.diff_base_checkpoint_id.is_none() {
            return;
        }
        workbench.diff_scope = scope;
        workbench.diff_base_checkpoint_id = None;
        workbench.diff_to_checkpoint_id = None;
        workbench.diff_base_picker_open = false;
        self.refresh_active_diff();
    }

    /// Selects an arbitrary checkpoint baseline (or default session / workspace HEAD) in the Diff toolbar.
    pub fn select_diff_baseline_checkpoint(
        &mut self,
        cp_id: Option<String>,
        scope: WorkbenchDiffScope,
    ) {
        let workbench = self.current_workbench_mut();
        workbench.diff_base_picker_open = false;
        workbench.diff_scope = scope;
        workbench.diff_base_checkpoint_id = cp_id;
        workbench.diff_to_checkpoint_id = None;
        self.refresh_active_diff();
    }

    /// Opens the Diff tab anchored to `cp_id` as baseline (invoked from `"查看改动"` on a Checkpoint card).
    pub fn open_diff_from_checkpoint(&mut self, cp_id: &str) {
        self.select_diff_baseline_checkpoint(Some(cp_id.to_owned()), WorkbenchDiffScope::Session);
        self.activate_diff_tab();
    }

    fn activate_diff_tab(&mut self) {
        if self.nav == PrimaryNav::Bots {
            if self.bot_workbench_git_target().is_some() {
                let panel = self.current_workbench_mut();
                for (id, kind, title) in [
                    ("tab:checkpoints", WorkbenchTabKind::Checkpoints, "检查点"),
                    ("tab:diff", WorkbenchTabKind::Diff, "改动"),
                ] {
                    panel.open_or_focus(WorkbenchTab {
                        id: id.into(),
                        kind,
                        title: title.into(),
                        badge: None,
                        closable: true,
                        preview: false,
                    });
                }
            }
            return;
        }
        let badge = (self.workbench.diff_file_count > 0)
            .then(|| self.workbench.diff_file_count.to_string());
        self.workbench.open_or_replace_new_tab(WorkbenchTab {
            id: "tab:diff".into(),
            kind: WorkbenchTabKind::Diff,
            title: "改动".into(),
            badge,
            closable: true,
            preview: false,
        });
    }

    /// Opens the Diff tab scoped to `turn_pair` (if provided) and jumps straight to `path`.
    pub fn open_diff_for_file(
        &mut self,
        path: &str,
        turn_pair: Option<(String, String)>,
        tx: &mut Tx,
    ) {
        if self.nav == PrimaryNav::Bots && self.bot_workbench_git_target().is_none() {
            self.open_bot_workbench();
            if self.bot_workbench_git_target().is_none() {
                return;
            }
        }
        let workbench = self.current_workbench_mut();
        workbench.pending_diff_scroll_path = Some(path.to_owned());
        workbench.pending_diff_scroll_awaiting_load = false;
        self.open_diff_for_turn_or_session(turn_pair);
        let _ = self.try_drain_pending_diff_scroll(tx);
    }

    /// Scrolls the active `DiffView` to `pending_diff_scroll_path` once the target diff is loaded.
    /// Waits while an async `CheckpointDiff` RPC is in flight (`pending_diff_scroll_awaiting_load`)
    /// and consumes the pending target once ready so a missing path never fires unexpectedly later.
    pub fn try_drain_pending_diff_scroll(&mut self, tx: &mut Tx) -> bool {
        let workbench = self.current_workbench_mut();
        if workbench.pending_diff_scroll_awaiting_load {
            return false;
        }
        let Some(target) = workbench.pending_diff_scroll_path.take() else {
            return false;
        };
        let norm = target.trim_start_matches("./");
        let idx = workbench
            .diff_state
            .file_index(norm)
            .or_else(|| workbench.diff_state.file_index(&target))
            .or_else(|| {
                workbench.diff_state.files().iter().position(|f| {
                    let p = f
                        .new_path
                        .as_deref()
                        .or(f.old_path.as_deref())
                        .unwrap_or_default()
                        .trim_start_matches("./");
                    p == norm || p.ends_with(norm) || norm.ends_with(p)
                })
            });
        let Some(file_idx) = idx else {
            return false;
        };
        workbench.diff_state.set_collapsed(file_idx, false);
        workbench.diff_state.scroll_to_file(file_idx, tx);
        true
    }

    /// Opens the right workbench `改动` tab, optionally scoped to a specific turn's checkpoint pair.
    pub fn open_diff_for_turn_or_session(&mut self, turn_pair: Option<(String, String)>) {
        if self.nav == PrimaryNav::Bots {
            if self.bot_workbench_git_target().is_none() {
                self.open_bot_workbench();
            }
            if self.bot_workbench_git_target().is_none() {
                return;
            }
            if self.host_bridge.is_some()
                && !self
                    .current_workbench()
                    .tabs
                    .iter()
                    .any(|tab| tab.kind == WorkbenchTabKind::Checkpoints)
                && let Some((host_id, thread_id)) = self.bot_workbench_git_target()
            {
                self.send_bridge(BridgeCommand::CheckpointList {
                    host_id: host_id.clone(),
                    thread_id: thread_id.clone(),
                });
            }
            let workbench = self.current_workbench_mut();
            let (from, to) = turn_pair.unzip();
            workbench.diff_scope = if from.is_some() {
                WorkbenchDiffScope::Session
            } else {
                WorkbenchDiffScope::Workspace
            };
            workbench.diff_base_checkpoint_id = from;
            workbench.diff_to_checkpoint_id = to;
            workbench.diff_base_picker_open = false;
            self.refresh_active_diff();
            self.activate_diff_tab();
            return;
        }
        let was_custom_baseline = self.workbench.diff_base_checkpoint_id.is_some()
            || self.workbench.diff_to_checkpoint_id.is_some();
        if let Some((ref from_id, ref to_id)) = turn_pair {
            self.workbench.diff_base_checkpoint_id = Some(from_id.clone());
            self.workbench.diff_to_checkpoint_id = Some(to_id.clone());
        } else {
            self.workbench.diff_base_checkpoint_id = None;
            self.workbench.diff_to_checkpoint_id = None;
        }
        self.workbench.diff_base_picker_open = false;

        if let Some(pair) = &turn_pair
            && let Some(cached) = self.turn_checkpoint_diffs.get(pair).cloned()
            && !cached.patch.is_empty()
        {
            self.workbench.diff_scope = WorkbenchDiffScope::Session;
            self.workbench
                .apply_patch_text(&cached.patch, self.live_mode);
            self.workbench.pending_diff_scroll_awaiting_load = false;
        } else if self.live_mode
            && let HomeView::Thread(tid) = &self.home_view
            && let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned()
        {
            self.workbench.diff_scope = WorkbenchDiffScope::Session;
            if self.workbench.pending_diff_scroll_path.is_some() {
                self.workbench.pending_diff_scroll_awaiting_load = true;
            }
            if let Some((from_id, to_id)) = turn_pair {
                self.send_bridge(BridgeCommand::CheckpointDiff {
                    host_id: th.host_id,
                    thread_id: th.id,
                    from_checkpoint_id: Some(CheckpointId(from_id)),
                    to_checkpoint_id: Some(CheckpointId(to_id)),
                    request_id: None,
                });
            } else {
                self.refresh_active_diff();
            }
        } else if was_custom_baseline && turn_pair.is_none() {
            self.refresh_active_diff();
        }
        self.activate_diff_tab();
    }

    /// Refreshes the Diff tab (using Host `checkpoint.diff` scoped to an explicit checkpoint
    /// baseline, `Session` checkpoints, or `Workspace` HEAD..WORKTREE in live mode, else local/sample).
    pub fn refresh_active_diff(&mut self) {
        if self.nav == PrimaryNav::Bots {
            self.refresh_bot_workbench_diff();
        } else {
            self.refresh_home_diff();
        }
    }

    fn refresh_home_diff(&mut self) {
        if self.live_mode
            && let HomeView::Thread(tid) = &self.home_view
            && let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned()
        {
            let range = self.session_checkpoint_range(&th.id);
            self.workbench.diff_has_session_checkpoints = range.is_some();
            let (from_checkpoint_id, to_checkpoint_id) = if let Some(base_id) =
                self.workbench.diff_base_checkpoint_id.clone()
            {
                (
                    Some(CheckpointId(base_id)),
                    self.workbench
                        .diff_to_checkpoint_id
                        .clone()
                        .map(CheckpointId),
                )
            } else {
                match (self.workbench.diff_scope, range) {
                    (WorkbenchDiffScope::Session, Some((from_cp, to_cp))) => (Some(from_cp), to_cp),
                    _ => (None, None),
                }
            };
            self.send_bridge(BridgeCommand::CheckpointDiff {
                host_id: th.host_id,
                thread_id: th.id,
                from_checkpoint_id,
                to_checkpoint_id,
                request_id: None,
            });
            return;
        }
        if self.live_mode {
            self.refresh_draft_git();
            return;
        }
        if let Some(cp_id) = self.workbench.diff_base_checkpoint_id.as_deref() {
            let patch = if cp_id.contains("manual") {
                SAMPLE_DIFF_PATCH
                    .split("diff --git a/Cargo.toml")
                    .next()
                    .unwrap_or(SAMPLE_DIFF_PATCH)
            } else {
                SAMPLE_DIFF_PATCH
            };
            self.workbench.apply_patch_text(patch, false);
            return;
        }
        self.workbench.apply_patch_text(SAMPLE_DIFF_PATCH, false);
    }

    fn refresh_bot_workbench_diff(&mut self) {
        if !self.live_mode || self.bot_workbench_git_target().is_none() {
            return;
        }
        let running = self.is_active_bot_thread_running();
        let Some(workbench) = &mut self.bot_workbench else {
            return;
        };
        let panel = &mut workbench.panel;
        let (from_checkpoint_id, to_checkpoint_id) =
            if let Some(base) = &panel.diff_base_checkpoint_id {
                (
                    Some(CheckpointId(base.clone())),
                    panel.diff_to_checkpoint_id.clone().map(CheckpointId),
                )
            } else if panel.diff_scope == WorkbenchDiffScope::Session {
                let first_baseline = panel
                    .checkpoints
                    .iter()
                    .rev()
                    .find(|cp| cp.phase == CheckpointPhase::Baseline)
                    .map(|cp| CheckpointId(cp.id.clone()));
                let final_snapshot = if !running && first_baseline.is_some() {
                    panel
                        .checkpoints
                        .iter()
                        .find(|cp| cp.phase == CheckpointPhase::Final)
                        .map(|cp| CheckpointId(cp.id.clone()))
                } else {
                    None
                };
                (first_baseline, final_snapshot)
            } else {
                (None, None)
            };
        let request_id = uuid::Uuid::new_v4();
        workbench.diff_request_id = Some(request_id);
        workbench.diff_error = None;
        panel.pending_diff_scroll_awaiting_load = panel.pending_diff_scroll_path.is_some();
        let host_id = workbench.host_id.clone();
        let thread_id = workbench.thread_id.clone();
        self.send_bridge(BridgeCommand::CheckpointDiff {
            host_id,
            thread_id,
            from_checkpoint_id,
            to_checkpoint_id,
            request_id: Some(request_id),
        });
    }

    // ---- Wave 15: File Editing / Save / Dirty Tab Close Guard ----

    #[must_use]
    pub fn active_workbench_file_path(&self) -> Option<String> {
        let tab = self.current_workbench().active_tab()?;
        match &tab.kind {
            WorkbenchTabKind::FilePreview(p) => Some(p.clone()),
            WorkbenchTabKind::Files => self.current_workbench().files.selected_path.clone(),
            _ => None,
        }
    }

    pub fn save_file_draft(&mut self, rel_path: &str) -> bool {
        self.write_file_draft(rel_path, None)
    }

    pub fn write_file_draft(
        &mut self,
        rel_path: &str,
        detach: Option<crate::workspace_fs::LinkedFile>,
    ) -> bool {
        if self.nav == PrimaryNav::Bots && self.is_active_bot_thread_archived() {
            self.show_toast("归档话题只能只读查看");
            return false;
        }
        let files = &mut self.current_workbench_mut().files;
        let saved = match detach {
            Some(link) => files.write_draft(rel_path, Some(link)),
            None => files.save_draft(rel_path),
        };
        match saved {
            Ok(name) => {
                self.refresh_active_diff();
                self.show_toast(format!("已保存 {name}"));
                true
            }
            Err(err) => {
                // The active editor keeps the full conflict message visible.
                // A background tab still needs a notification.
                if self.active_workbench_file_path().as_deref() != Some(rel_path)
                    || !self
                        .current_workbench()
                        .files
                        .drafts
                        .get(rel_path)
                        .is_some_and(|draft| draft.save_error.is_some())
                {
                    self.show_toast(err);
                }
                false
            }
        }
    }

    pub fn save_active_file_draft(&mut self) -> bool {
        let Some(path) = self.active_workbench_file_path() else {
            return false;
        };
        if !self.current_workbench_mut().files.is_dirty(&path) {
            self.show_toast("当前文件无未保存修改");
            return true;
        }
        self.save_file_draft(&path)
    }

    /// Returns the dirty relative file path owned by `tab_id` (covering both standalone
    /// `FilePreview(path)` tabs and the `Files` explorer tab's currently selected file).
    #[must_use]
    pub fn dirty_path_for_workbench_tab(&self, tab_id: &str) -> Option<String> {
        let tab = self
            .current_workbench()
            .tabs
            .iter()
            .find(|t| t.id == tab_id)?;
        match &tab.kind {
            WorkbenchTabKind::FilePreview(path) => self
                .current_workbench()
                .files
                .is_dirty(path)
                .then(|| path.clone()),
            WorkbenchTabKind::Files => self
                .current_workbench()
                .files
                .selected_path
                .as_deref()
                .filter(|p| self.current_workbench().files.is_dirty(p))
                .map(ToOwned::to_owned),
            _ => None,
        }
    }

    /// Requests closing `tab_id`, pausing with a flat inline confirmation guard when closing a
    /// dirty `FilePreview(path)` or `Files` tab.
    pub fn request_close_workbench_tab(&mut self, tab_id: &str) {
        if self.dirty_path_for_workbench_tab(tab_id).is_some() {
            self.current_workbench_mut().files.pending_close_dirty_tab = Some(tab_id.to_owned());
            return;
        }
        if self
            .current_workbench_mut()
            .files
            .pending_close_dirty_tab
            .as_deref()
            == Some(tab_id)
        {
            self.current_workbench_mut().files.pending_close_dirty_tab = None;
        }
        self.current_workbench_mut().close_tab(tab_id);
    }

    pub fn confirm_save_and_close_dirty_tab(&mut self) {
        let Some(tab_id) = self
            .current_workbench_mut()
            .files
            .pending_close_dirty_tab
            .clone()
        else {
            return;
        };
        if let Some(rel) = self.dirty_path_for_workbench_tab(&tab_id)
            && !self.save_file_draft(&rel)
        {
            return;
        }
        self.current_workbench_mut().files.pending_close_dirty_tab = None;
        self.current_workbench_mut().close_tab(&tab_id);
    }

    pub fn confirm_discard_and_close_dirty_tab(&mut self) {
        let Some(tab_id) = self
            .current_workbench_mut()
            .files
            .pending_close_dirty_tab
            .take()
        else {
            return;
        };
        if let Some(rel) = self.dirty_path_for_workbench_tab(&tab_id) {
            self.current_workbench_mut().files.discard_draft(&rel);
        }
        self.current_workbench_mut().close_tab(&tab_id);
    }

    // ---- Wave 15: Non-blocking Local Dev Preview Probe ----

    pub fn probe_local_preview_url(&mut self) {
        let panel = self.current_workbench_mut();
        let raw = panel.browser_url_edit.text.trim();
        if raw.is_empty() || raw == "about:blank" {
            return;
        }
        let url = crate::ui::workbench::normalize_browser_url(raw);
        // Keep probes local to this panel and ignore stale results after a new navigation.
        let shared = Arc::new(std::sync::Mutex::new(LocalPreviewProbeStatus::Checking));
        panel.browser_probe = Arc::clone(&shared);
        panel.browser_probe_snapshot = LocalPreviewProbeStatus::Checking;
        let wake = self.wake_cb.clone();
        std::thread::spawn(move || {
            let result = probe_url_blocking(&url);
            if let Ok(mut guard) = shared.lock() {
                *guard = result;
            }
            if let Some(cb) = wake {
                cb();
            }
        });
    }

    pub fn poll_browser_probe(&mut self) -> bool {
        let panel = self.current_workbench_mut();
        let Ok(guard) = panel.browser_probe.lock() else {
            return false;
        };
        if *guard != panel.browser_probe_snapshot {
            panel.browser_probe_snapshot = guard.clone();
            return true;
        }
        false
    }

    // ---- Wave 15: Persistent Local Scheduled Tasks (`schedules.json`) ----

    // ---- Wave 16: Composer Image Attachments, Host Read/Upload Cache & Full-Window Lightbox ----

    /// Re-binds the attachment `ImageCache` to the Rune window waker so async image decodes repaint.
    pub fn attach_attachment_wake_cb(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.attachment_image_cache = ImageCache::new(wake);
        self.composer_image_handles.clear();
        let pending = self.composer.pending_images.clone();
        for draft in &pending {
            let _ = self.cache_composer_image_handle(draft);
        }
        let existing_bytes: Vec<(String, Arc<[u8]>)> = self
            .attachment_bytes
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect();
        self.attachment_images.clear();
        for (id, bytes) in existing_bytes {
            let img = self.attachment_image_cache.load(bytes.to_vec());
            self.attachment_images.insert(id, img);
        }
    }

    pub fn cache_composer_image_handle(&mut self, draft: &ComposerImageDraft) -> Image {
        let img = self.attachment_image_cache.load(draft.bytes.to_vec());
        self.composer_image_handles
            .insert(draft.local_id, img.clone());
        img
    }

    pub fn cache_local_image_for_bubble(&mut self, draft: &ComposerImageDraft) {
        let key = format!("local:{}", draft.local_id);
        let img = self
            .composer_image_handles
            .get(&draft.local_id)
            .cloned()
            .unwrap_or_else(|| self.attachment_image_cache.load(draft.bytes.to_vec()));
        self.attachment_bytes
            .insert(key.clone(), Arc::clone(&draft.bytes));
        self.attachment_images.insert(key, img);
    }

    pub fn cache_canonical_attachment_bytes(
        &mut self,
        attachment_id: &str,
        bytes: Arc<[u8]>,
    ) -> Image {
        let img = self.attachment_image_cache.load(bytes.to_vec());
        self.attachment_bytes
            .insert(attachment_id.to_owned(), bytes);
        self.attachment_images
            .insert(attachment_id.to_owned(), img.clone());
        self.attachment_read_inflight.remove(attachment_id);
        img
    }

    /// Queues `attachment.read` RPCs for any image attachments in `thread_id`'s timeline that are
    /// neither cached nor already in flight.
    pub fn ensure_thread_attachments_loaded(&mut self, thread_id: &ThreadId) {
        if !self.live_mode {
            return;
        }
        let Some(host_id) = self.store.thread(thread_id).map(|t| t.host_id.clone()) else {
            return;
        };
        let Some(tl) = self.store.timeline(thread_id) else {
            return;
        };
        let mut missing: Vec<pigcode_protocol::AttachmentId> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for turn in tl.projected_turns() {
            for att in turn.user_attachments {
                if !self.attachment_images.contains_key(&att.id.0)
                    && !self.attachment_read_inflight.contains(&att.id.0)
                    && seen.insert(att.id.0.clone())
                {
                    missing.push(att.id);
                }
            }
            for item in &turn.work {
                if let pigcode_client::TurnWorkItem::Tool { tool, .. } = item {
                    for shot in pigcode_client::extract_tool_screenshot_attachments(tool) {
                        if !self.attachment_images.contains_key(&shot.attachment_id)
                            && !self.attachment_read_inflight.contains(&shot.attachment_id)
                            && seen.insert(shot.attachment_id.clone())
                        {
                            missing.push(pigcode_protocol::AttachmentId(shot.attachment_id));
                        }
                    }
                }
            }
        }
        for att_id in missing {
            if self.attachment_read_inflight.insert(att_id.0.clone()) {
                self.send_bridge(BridgeCommand::AttachmentRead {
                    host_id: host_id.clone(),
                    thread_id: Some(thread_id.clone()),
                    attachment_id: att_id,
                });
            }
        }
    }

    /// Validates raw bytes and stages an image into the composer preview strip.
    pub fn attach_image_bytes(&mut self, file_name: String, bytes: Arc<[u8]>) -> bool {
        match self.composer.push_image_bytes(file_name, bytes) {
            Ok(draft) => {
                self.pending_capability_enable = None;
                let _ = self.cache_composer_image_handle(&draft);
                true
            }
            Err(err) => {
                self.show_toast(err);
                false
            }
        }
    }

    /// Reads local image paths (bounded to `DESKTOP_MAX_IMAGE_BYTES + 1` to avoid OOM on huge files)
    /// and attaches valid images to the composer.
    pub fn attach_image_files_from_paths(&mut self, paths: &[PathBuf]) -> usize {
        let mut added = 0usize;
        let max_read = (DESKTOP_MAX_IMAGE_BYTES + 1) as u64;
        for path in paths {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "image.png".into());
            let Ok(file) = std::fs::File::open(path) else {
                self.show_toast("无法读取选中的图片文件");
                continue;
            };
            let mut buf = Vec::new();
            if file.take(max_read).read_to_end(&mut buf).is_err() {
                self.show_toast("无法读取选中的图片文件");
                continue;
            }
            if self.attach_image_bytes(file_name, Arc::from(buf)) {
                added += 1;
            }
        }
        added
    }

    /// Reads platform-neutral `FileHandle`s returned by `tx.pick_files` (bounded to
    /// `DESKTOP_MAX_IMAGE_BYTES + 1`) and attaches valid images to the composer.
    pub fn attach_picked_file_handles(&mut self, handles: Vec<FileHandle>) -> usize {
        let mut added = 0usize;
        let max_read = (DESKTOP_MAX_IMAGE_BYTES + 1) as u64;
        for handle in handles {
            let file_name = handle.name().to_owned();
            let Ok(reader) = handle.reader() else {
                self.show_toast("无法读取选中的图片文件");
                continue;
            };
            let mut buf = Vec::new();
            if reader.take(max_read).read_to_end(&mut buf).is_err() {
                self.show_toast("无法读取选中的图片文件");
                continue;
            }
            if self.attach_image_bytes(file_name, Arc::from(buf)) {
                added += 1;
            }
        }
        added
    }

    /// Intercepts clipboard paste for images or image files on the composer/main column.
    /// Returns `true` when consumed (image or image files handled), `false` for plain text paste
    /// so normal text insertion & M0 Chinese IME stay untouched.
    pub fn handle_composer_paste(&mut self, content: &ClipboardContent) -> bool {
        if self.nav == PrimaryNav::Bots {
            if self.bots.selected_channel.is_some()
                || self.bots.selected_bot.is_none()
                || self.is_active_bot_thread_archived()
            {
                return false;
            }
            if !content.files().is_empty() {
                let image_paths: Vec<PathBuf> = content
                    .files()
                    .iter()
                    .filter(|p| path_looks_like_image(p))
                    .cloned()
                    .collect();
                if !image_paths.is_empty() {
                    let _ = self.attach_bot_image_files_from_paths(&image_paths);
                    return true;
                }
            }
            if let Some(img) = content.image() {
                let bytes: Arc<[u8]> = Arc::from(img.png());
                let _ = self.attach_bot_image_bytes("pasted-image.png".into(), bytes);
                return true;
            }
            return false;
        }
        if self.nav != PrimaryNav::Home
            || matches!(self.home_view, HomeView::Schedules)
            || self.active_thread_offline_host().is_some()
        {
            return false;
        }
        // Prefer explicit image file URLs first: on macOS Finder `⌘C` on an image file populates
        // BOTH `files()` (the real image path) AND `image()` (a low-res Finder file icon TIFF).
        if !content.files().is_empty() {
            let image_paths: Vec<PathBuf> = content
                .files()
                .iter()
                .filter(|p| path_looks_like_image(p))
                .cloned()
                .collect();
            if !image_paths.is_empty() {
                let _ = self.attach_image_files_from_paths(&image_paths);
                return true;
            }
        }
        if let Some(img) = content.image() {
            let bytes: Arc<[u8]> = Arc::from(img.png());
            let _ = self.attach_image_bytes("pasted-image.png".into(), bytes);
            return true;
        }
        false
    }

    pub fn set_composer_drop_hover(&mut self, hovering: bool) {
        self.composer.image_drop_hover = hovering
            && !matches!(self.home_view, HomeView::Schedules)
            && self.active_thread_offline_host().is_none();
    }

    pub fn attach_dropped_files(&mut self, paths: &[PathBuf]) {
        self.composer.image_drop_hover = false;
        if matches!(self.home_view, HomeView::Schedules)
            || self.active_thread_offline_host().is_some()
        {
            return;
        }
        let _ = self.attach_image_files_from_paths(paths);
    }

    pub fn remove_composer_image(&mut self, local_id: u64) {
        if self.composer.remove_pending_image(local_id) {
            let still_used_optimistic = self
                .pending_live_sends
                .iter()
                .any(|o| o.attachments.iter().any(|a| a.local_id == local_id));
            if !still_used_optimistic {
                self.composer_image_handles.remove(&local_id);
            }
        }
    }

    /// Opens the full-window zoomable `rune_kit::Preview` image lightbox.
    pub fn open_image_lightbox(&mut self, title: String, image: Image) {
        self.workbench.browser_pane.handle_focus_change(false);
        let natural_size = image
            .intrinsic_size()
            .or_else(|| image.size().map(|[w, h]| [w as f32, h as f32]))
            .unwrap_or([640.0, 480.0]);
        self.image_lightbox_zoom.reset();
        self.image_lightbox = Some(ImageLightboxState {
            title,
            image,
            natural_size,
        });
    }

    pub fn open_image_lightbox_for_draft(&mut self, local_id: u64) {
        let Some(title) = self
            .composer
            .pending_images
            .iter()
            .find(|d| d.local_id == local_id)
            .map(|d| d.file_name.clone())
        else {
            return;
        };
        if let Some(img) = self.composer_image_handles.get(&local_id).cloned() {
            self.open_image_lightbox(title, img);
        }
    }

    pub fn close_image_lightbox(&mut self) {
        self.image_lightbox = None;
        self.image_lightbox_zoom.reset();
    }

    pub fn poll_image_lightbox(&mut self, now: f64, tx: &mut Tx) -> bool {
        if self.image_lightbox.is_some() && self.image_lightbox_zoom.gliding() {
            self.image_lightbox_zoom.poll(now, tx)
        } else {
            false
        }
    }

    // ---- Settings RPC actions ----

    pub fn settings_target_host_id(&self) -> HostId {
        if !self.settings.active_host_id.is_empty() {
            HostId(self.settings.active_host_id.clone())
        } else {
            self.local_host_id
                .clone()
                .unwrap_or_else(|| HostId("local".into()))
        }
    }

    pub fn refresh_settings_agents(&mut self) {
        if !self.live_mode {
            self.show_toast("已重新扫描本机 Agent 可执行文件");
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentRefresh { host_id });
    }

    pub fn save_host_name(&mut self) {
        let name = self.settings.host_name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.show_toast("主机名不能为空");
            return;
        }
        if !self.live_mode {
            if let Some(h) = self
                .hosts
                .iter_mut()
                .find(|h| h.id == self.settings.active_host_id)
            {
                h.name = name;
            }
            self.show_toast("主机名称已更新");
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::HostSetName {
            host_id,
            host_name: name,
        });
    }

    pub fn save_relay_config(&mut self) {
        let url = self.settings.relay_url_edit.text.trim().to_owned();
        let token = self.settings.relay_token_edit.text.trim().to_owned();
        if url.is_empty() || token.is_empty() {
            self.show_toast("请填写中继地址与访问令牌");
            return;
        }
        if !self.live_mode {
            self.show_toast("中继配置已保存（演示模式）");
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::RelayTestAndSave {
            host_id,
            relay_url: url,
            relay_token: token,
        });
    }

    pub fn clear_relay_config(&mut self) {
        self.settings.relay_url_edit.replace_text("");
        self.settings.relay_token_edit.replace_text("");
        if !self.live_mode {
            self.show_toast("已清除中继配置");
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::RelayClear { host_id });
    }

    pub fn open_add_remote_host_dialog(&mut self, tx: Option<&mut rune::Tx>) {
        self.open_settings(SettingsSection::RemoteHosts);
        self.settings.default_host_menu_open = false;
        self.settings.remote_pairing_request = None;
        self.settings.remote_pair_input.replace_text("");
        self.settings.remote_pair_name_input.replace_text("");
        self.settings.remote_pair_allow_loopback = false;
        self.settings.remote_pairing_banner = None;
        self.settings.remote_host_dialog = Some(RemoteHostDialog::AddServer);
        if let Some(tx) = tx {
            tx.focus_when_shown("add-host-link-input", false);
        }
    }

    pub fn open_share_computer_dialog(&mut self, mobile_role: bool) {
        self.open_sharing_dialog_for(self.settings_target_host_id(), mobile_role);
    }

    pub fn open_local_share_dialog(&mut self, mobile_role: bool) {
        if let Some(local) = self.local_sharing_host() {
            self.open_sharing_dialog_for(local, mobile_role);
        } else {
            self.show_toast("本机尚未就绪，请稍后重试");
        }
    }

    fn open_sharing_dialog_for(&mut self, target: HostId, mobile_role: bool) {
        self.open_settings(SettingsSection::RemoteHosts);
        self.settings.default_host_menu_open = false;
        let name = self
            .host_meta(&target.0)
            .map(|h| h.name.clone())
            .unwrap_or_default();
        self.settings.share_name_edit.replace_text(name);
        self.settings.sharing_target = Some(target);
        self.select_pairing_role(mobile_role);
        self.settings.share_editing_name = false;
        self.settings.remote_host_dialog = Some(RemoteHostDialog::ShareComputer);
    }

    pub fn open_remove_remote_host_dialog(&mut self, host_id: String, host_name: String) {
        self.settings.default_host_menu_open = false;
        self.settings.remote_host_dialog =
            Some(RemoteHostDialog::ConfirmRemove { host_id, host_name });
    }

    #[must_use]
    pub fn is_add_host_form_dirty(&self) -> bool {
        !self.settings.remote_pair_input.text.trim().is_empty()
            || !self.settings.remote_pair_name_input.text.trim().is_empty()
            || matches!(
                self.settings.remote_pairing_banner,
                Some(
                    RemotePairingBanner::Connecting | RemotePairingBanner::AwaitingApproval { .. }
                )
            )
    }

    /// Closes the active Remote Host modal; obeys Orca's dirty-form guard on outside clicks (`force = false`).
    pub fn close_remote_host_dialog(&mut self, force: bool) {
        if !force
            && matches!(
                self.settings.remote_host_dialog,
                Some(RemoteHostDialog::AddServer)
            )
            && self.is_add_host_form_dirty()
        {
            return;
        }
        self.settings.remote_host_dialog = None;
        self.settings.share_editing_name = false;
        self.settings.sharing_target = None;
        self.settings.pairing_pending = None;
        self.settings.pending_revoke = None;
        self.settings.share_name_edit.clear();
        self.settings.remote_pairing_request = None;
        self.settings.remote_pair_input.replace_text("");
        self.settings.remote_pair_name_input.replace_text("");
        self.settings.remote_pair_allow_loopback = false;
        self.settings.remote_pairing_banner = None;
    }

    pub fn paste_remote_pair_link_from_clipboard(&mut self) {
        if self.settings.remote_pairing_request.is_some() {
            return;
        }
        let Some(raw) = read_system_clipboard_text() else {
            self.show_toast("无法读取系统剪贴板");
            return;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.show_toast("剪贴板为空");
            return;
        }
        self.settings.remote_pair_input.replace_text(trimmed);
        self.settings.remote_pair_allow_loopback = false;
        self.settings.remote_pairing_banner = None;
    }

    pub fn start_remote_host_pairing(&mut self) {
        if self.settings.remote_pairing_request.is_some() {
            return;
        }
        let raw = self.settings.remote_pair_input.text.trim().to_owned();
        if raw.is_empty() {
            self.show_toast("请先粘贴远程主机的 pigcode://pair 链接或 JSON");
            return;
        }
        match parse_pair_link_preview(&raw) {
            Some(Ok(info)) => {
                if info.expired {
                    self.settings.remote_pairing_banner = Some(RemotePairingBanner::Failed(
                        "此访问链接已过期，请在对端主机重新生成".into(),
                    ));
                    return;
                }
                if info.needs_loopback_opt_in && !self.settings.remote_pair_allow_loopback {
                    self.settings.remote_pairing_banner = Some(RemotePairingBanner::Failed(
                        "请确认本机回环地址的用途，或在远程主机重新生成访问链接".into(),
                    ));
                    return;
                }
            }
            Some(Err(err)) => {
                self.settings.remote_pairing_banner = Some(RemotePairingBanner::Failed(err));
                return;
            }
            None => return,
        }

        let display_name = {
            let trimmed = self.settings.remote_pair_name_input.text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let allow_loopback = self.settings.remote_pair_allow_loopback;
        self.settings.remote_pairing_banner = Some(RemotePairingBanner::Connecting);
        if !self.live_mode {
            return;
        }
        let request_id = uuid::Uuid::new_v4();
        let (stop, cancelled) = tokio::sync::oneshot::channel();
        self.settings.remote_pairing_request = Some((request_id, stop));
        self.send_bridge(BridgeCommand::PairRemoteHost {
            request_id,
            cancelled,
            payload_input: raw,
            display_name,
            allow_loopback,
        });
    }

    pub fn reconnect_remote_host(&mut self, host_id: &str) {
        if !self.live_mode {
            if let Some(h) = self.hosts.iter_mut().find(|h| h.id == host_id) {
                h.online = true;
                h.channel_label = "经中继 · 已重连".into();
            }
            return;
        }
        self.send_bridge(BridgeCommand::ReconnectRemoteHost {
            host_id: HostId(host_id.to_owned()),
        });
        self.show_toast("正在尝试重连远程主机…");
    }

    pub fn remove_remote_host(&mut self, host_id: &str) {
        self.settings.remote_host_dialog = None;
        if !self.live_mode {
            let removed_name = self
                .hosts
                .iter()
                .find(|h| h.id == host_id && !h.is_local)
                .map(|h| h.name.clone());
            self.hosts.retain(|h| h.id != host_id || h.is_local);
            if let Some(name) = removed_name {
                self.show_toast(format!("已移除远程主机「{name}」"));
            }
            return;
        }
        self.send_bridge(BridgeCommand::RemoveRemoteHost {
            host_id: HostId(host_id.to_owned()),
        });
    }

    /// Saves desktop UI preferences (`theme_mode`, `accent`, `frosted_chrome`, `appearance`,
    /// `last_thread_id`, `host_colors`) into `<profileDir>/settings.json["desktop.uiPrefs"]`.
    pub fn persist_ui_prefs(&self) {
        if !self.live_mode {
            return;
        }
        let last_thread_id = match &self.home_view {
            HomeView::Thread(tid) => Some(tid.clone()),
            _ => None,
        };
        let host_colors = self
            .host_colors
            .iter()
            .map(|(k, v)| (k.clone(), format!("{v:?}")))
            .collect();
        let mut favorite_models: Vec<String> = self.favorite_models.iter().cloned().collect();
        favorite_models.sort();
        let mut bot_chat_drafts: std::collections::HashMap<String, String> = self
            .bots
            .thread_drafts
            .iter()
            .filter_map(|((hid, bid, tid), draft)| {
                let txt = draft.text.trim();
                (!txt.is_empty()).then(|| {
                    (
                        format!("{}\x1f{}\x1f{}", hid.0, bid.0, tid.0),
                        draft.text.clone(),
                    )
                })
            })
            .collect();
        if let Some((hid, bid, tid)) = self.current_bot_draft_key() {
            let key = format!("{}\x1f{}\x1f{}", hid.0, bid.0, tid.0);
            if self.bots.chat_composer_edit.text.trim().is_empty() {
                bot_chat_drafts.remove(&key);
            } else {
                bot_chat_drafts.insert(key, self.bots.chat_composer_edit.text.clone());
            }
        }
        let mut bot_channel_drafts: std::collections::HashMap<String, String> = self
            .bots
            .channel_drafts
            .iter()
            .filter(|(_, (txt, _))| !txt.trim().is_empty())
            .map(|((hid, cid), (txt, _))| (format!("{}\x1f{}", hid.0, cid.0), txt.clone()))
            .collect();
        if let Some((hid, cid)) = self.bots.selected_channel.as_ref() {
            let key = format!("{}\x1f{}", hid.0, cid.0);
            if self.bots.channel_composer_edit.text.trim().is_empty() {
                bot_channel_drafts.remove(&key);
            } else {
                bot_channel_drafts.insert(key, self.bots.channel_composer_edit.text.clone());
            }
        }
        let bot_pinned_messages: std::collections::HashMap<
            String,
            Vec<crate::bots_types::BotPinnedMessage>,
        > = self
            .bots
            .pinned_messages
            .iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|((hid, tid), list)| (format!("{}\x1f{}", hid.0, tid.0), list.clone()))
            .collect();
        let mut bot_welcome_dismissed: Vec<String> = self
            .bots
            .welcome_dismissed_bots
            .iter()
            .map(|(hid, bid)| format!("{}\x1f{}", hid.0, bid.0))
            .collect();
        bot_welcome_dismissed.sort();

        self.send_bridge(BridgeCommand::SaveUiPrefs(Box::new(DesktopUiPrefs {
            theme_mode: Some(format!("{:?}", self.theme_mode)),
            accent: Some(format!("{:?}", self.accent)),
            frosted_chrome: Some(self.frosted_chrome),
            restore_last_thread: Some(self.settings.restore_last_thread),
            last_thread_id,
            default_permission_mode: Some(self.settings.default_permission_mode),
            running_send_mode: Some(self.settings.running_send_mode),
            host_colors,
            appearance: Some(self.appearance.clone()),
            thread_details_open: Some(self.thread_details_open),
            favorite_models,
            favorite_models_by_host: self.favorite_models_by_host.clone(),
            onboarding_completed: Some(self.settings.onboarding_completed),
            auto_check_app_updates: Some(self.settings.auto_check_app_updates),
            usage_ring_instance_id: self.usage_ring_instance_id.clone(),
            show_cua_composer_entry: Some(self.settings.show_cua_composer_entry),
            workbench_layout: None,
            bot_workbench_width: self.bot_workbench_width.map(|width| width.round() as u16),
            bot_topic_models: self
                .bots
                .topic_models
                .iter()
                .map(|((h, b, t), choice)| (h.clone(), b.clone(), t.clone(), choice.clone()))
                .collect(),
            bot_open_topics: self
                .bots
                .open_topics
                .iter()
                .filter(|(_, topics)| !topics.is_empty())
                .map(|((host, bot), ids)| (host.clone(), bot.clone(), ids.clone()))
                .collect(),
            bot_channel_read_at: self
                .bots
                .channel_read_at
                .iter()
                .map(|((host, channel), at)| (host.clone(), channel.clone(), at.clone()))
                .collect(),
            bot_chat_drafts,
            bot_channel_drafts,
            bot_pinned_messages,
            bot_welcome_dismissed,
            kb_enabled: Some(self.settings.kb_enabled),
            kb_split_ratios: self.kb.split_preferences(),
        })));
    }

    pub(crate) fn apply_ui_prefs(&mut self, prefs: DesktopUiPrefs) {
        if let Some(mode) = prefs.theme_mode.as_deref() {
            self.theme_mode = match mode {
                "System" => ThemeMode::System,
                "Dark" => ThemeMode::Dark,
                _ => ThemeMode::Light,
            };
            let light = self.theme_mode != ThemeMode::Dark;
            for tab in &mut self.bottom_terminals {
                tab.terminal.set_light_theme(light);
            }
            for term in self.workbench.terminals.values_mut() {
                term.set_light_theme(light);
            }
        }
        if let Some(accent) = prefs.accent.as_deref() {
            self.accent = match accent {
                "Cobalt" => AccentPreset::Cobalt,
                "Violet" => AccentPreset::Violet,
                "Emerald" => AccentPreset::Emerald,
                "Amber" => AccentPreset::Amber,
                "Rose" => AccentPreset::Rose,
                _ => AccentPreset::Graphite,
            };
        }
        if let Some(frosted) = prefs.frosted_chrome {
            self.frosted_chrome = frosted;
        }
        if let Some(details_open) = prefs.thread_details_open {
            self.thread_details_open = details_open;
        }
        self.favorite_models_by_host = prefs.favorite_models_by_host;
        if !prefs.favorite_models.is_empty() {
            self.favorite_models = prefs.favorite_models.into_iter().collect();
        }
        let mut migrated_defaults = false;
        if let Some(mut appearance) = prefs.appearance {
            // Migrate untouched legacy pre-Wave-7 default font sizes (`13 / 13 / 12`) to the
            // `opencode-rune`-aligned `13 / 14 / 13` defaults once, preserving user customizations.
            if appearance.defaults_version < crate::ui::theme::APPEARANCE_DEFAULTS_VERSION {
                if appearance.ui_font_size == 13
                    && appearance.content_font_size == 13
                    && appearance.code_font_size == 12
                {
                    appearance.content_font_size = 14;
                    appearance.code_font_size = 13;
                }
                appearance.defaults_version = crate::ui::theme::APPEARANCE_DEFAULTS_VERSION;
                migrated_defaults = true;
            }
            self.appearance = appearance;
        }
        if let Some(restore) = prefs.restore_last_thread {
            self.settings.restore_last_thread = restore;
        }
        if let Some(perm) = prefs.default_permission_mode {
            self.settings.default_permission_mode = perm;
            self.selected_permission_mode = perm;
        }
        if let Some(mode) = prefs.running_send_mode {
            self.settings.running_send_mode = mode;
        }
        if let Some(completed) = prefs.onboarding_completed {
            self.settings.onboarding_completed = completed;
        }
        if let Some(auto_check) = prefs.auto_check_app_updates {
            self.settings.auto_check_app_updates = auto_check;
        }
        if let Some(show_entry) = prefs.show_cua_composer_entry {
            self.settings.show_cua_composer_entry = show_entry;
        }
        if let Some(kb_on) = prefs.kb_enabled {
            self.settings.kb_enabled = kb_on;
        }
        if let Some(ratios) = prefs.kb_split_ratios {
            self.kb.restore_split_preferences(ratios);
        }
        self.usage_ring_instance_id = prefs.usage_ring_instance_id;
        self.pending_restore_thread_id = prefs.last_thread_id;
        self.bots.topic_models = prefs
            .bot_topic_models
            .into_iter()
            .map(|(h, b, t, choice)| ((h, b, t), choice))
            .collect();
        self.bots.open_topics = prefs
            .bot_open_topics
            .into_iter()
            .map(|(host, bot, ids)| ((host, bot), ids))
            .collect();
        self.bots.channel_read_at = prefs
            .bot_channel_read_at
            .into_iter()
            .map(|(host, channel, at)| ((host, channel), at))
            .collect();
        self.bot_workbench_width = prefs
            .bot_workbench_width
            .filter(|width| *width > 0)
            .map(f32::from);
        if let Some(layout) = prefs.workbench_layout {
            self.workbench.restore_persisted_layout(layout);
            let light = self.theme_mode != ThemeMode::Dark;
            for term in self.workbench.terminals.values_mut() {
                term.set_light_theme(light);
            }
        }
        for (k, v) in prefs.host_colors {
            let dot = match v.as_str() {
                "Violet" => HostDotColor::Violet,
                "Teal" => HostDotColor::Teal,
                "Amber" => HostDotColor::Amber,
                "Slate" => HostDotColor::Slate,
                _ => HostDotColor::Blue,
            };
            self.host_colors.insert(k, dot);
        }
        for (raw_key, text) in prefs.bot_chat_drafts {
            let mut parts = raw_key.splitn(3, '\x1f');
            if let (Some(hid), Some(bid), Some(tid)) = (parts.next(), parts.next(), parts.next())
                && !text.trim().is_empty()
            {
                let key = (
                    HostId(hid.to_owned()),
                    pigcode_protocol::BotId(bid.to_owned()),
                    ThreadId(tid.to_owned()),
                );
                let entry = self.bots.thread_drafts.entry(key).or_default();
                if entry.text.trim().is_empty() {
                    entry.text = text;
                }
            }
        }
        for (raw_key, text) in prefs.bot_channel_drafts {
            let mut parts = raw_key.splitn(2, '\x1f');
            if let (Some(hid), Some(cid)) = (parts.next(), parts.next())
                && !text.trim().is_empty()
            {
                let key = (
                    HostId(hid.to_owned()),
                    pigcode_protocol::BotChannelId(cid.to_owned()),
                );
                let entry = self.bots.channel_drafts.entry(key).or_default();
                if entry.0.trim().is_empty() {
                    entry.0 = text;
                }
            }
        }
        for (raw_key, list) in prefs.bot_pinned_messages {
            let mut parts = raw_key.splitn(2, '\x1f');
            if let (Some(hid), Some(tid)) = (parts.next(), parts.next())
                && !list.is_empty()
            {
                self.bots
                    .pinned_messages
                    .insert((HostId(hid.to_owned()), ThreadId(tid.to_owned())), list);
            }
        }
        for raw_key in prefs.bot_welcome_dismissed {
            let mut parts = raw_key.splitn(2, '\x1f');
            if let (Some(hid), Some(bid)) = (parts.next(), parts.next()) {
                self.bots.welcome_dismissed_bots.insert((
                    HostId(hid.to_owned()),
                    pigcode_protocol::BotId(bid.to_owned()),
                ));
            }
        }
        if let Some(active_key) = self.current_bot_draft_key()
            && self.bots.chat_composer_edit.text.is_empty()
            && self.bots.composer_images.is_empty()
            && self.bots.composer_skills.is_empty()
            && self.bots.reply_quote.is_none()
        {
            self.load_bot_thread_draft(&active_key);
        }
        if let Some(ch_key) = self.bots.selected_channel.clone()
            && self.bots.channel_composer_edit.text.is_empty()
        {
            self.load_channel_draft(&ch_key);
        }

        let dark_slot = self.theme_mode == ThemeMode::Dark;
        self.settings.appearance_editing_dark = dark_slot;
        self.sync_appearance_inputs(dark_slot);
        if migrated_defaults {
            self.persist_ui_prefs();
        }
    }

    // ---- ChatGPT-style Appearance Studio mutations, import/export & reset ----

    /// Synchronizes all hex color and pixel-size `TextEdit` inputs from the specified slot.
    pub fn sync_appearance_inputs(&mut self, dark_slot: bool) {
        let slot = self.appearance.slot(dark_slot);
        let accent_hex = slot.effective_accent_hex(dark_slot, self.accent);
        let bg_hex = slot.effective_bg_hex(dark_slot);
        let fg_hex = slot.effective_fg_hex(dark_slot);
        self.settings
            .appearance_accent_hex_edit
            .replace_text(&accent_hex);
        self.settings.appearance_bg_hex_edit.replace_text(&bg_hex);
        self.settings.appearance_fg_hex_edit.replace_text(&fg_hex);
        self.settings
            .appearance_ui_size_edit
            .replace_text(self.appearance.ui_font_size.to_string());
        self.settings
            .appearance_content_size_edit
            .replace_text(self.appearance.content_font_size.to_string());
        self.settings
            .appearance_code_size_edit
            .replace_text(self.appearance.code_font_size.to_string());
    }

    /// Applies a built-in theme preset (`Pigcode`, `ChatGPT`, `Claude`, etc.) to the active slot
    /// (or both Light & Dark slots when `separate_light_dark` is off).
    pub fn select_theme_preset(&mut self, preset_id: &str, dark_slot: bool) {
        let def = find_theme_preset(preset_id);
        let apply_slot = |slot: &mut ThemeSlotConfig| {
            slot.preset_id = def.id.to_owned();
            slot.accent_hex = None;
            slot.bg_hex = None;
            slot.fg_hex = None;
        };
        if self.appearance.separate_light_dark {
            apply_slot(self.appearance.slot_mut(dark_slot));
        } else {
            apply_slot(&mut self.appearance.light);
            apply_slot(&mut self.appearance.dark);
        }
        if def.id == "pigcode" {
            self.accent = AccentPreset::Graphite;
        }
        self.settings.appearance_open_menu = None;
        self.sync_appearance_inputs(dark_slot);
        self.persist_ui_prefs();
    }

    /// Selects one of the curated accent presets (`默认`/`蓝色`/`绿色`...).
    pub fn select_accent_preset(&mut self, preset: AccentPreset, dark_slot: bool) {
        self.accent = preset;
        if self.appearance.separate_light_dark {
            let slot = self.appearance.slot_mut(dark_slot);
            if slot.preset_id == "pigcode" {
                slot.accent_hex = None;
            } else {
                slot.accent_hex = Some(preset.hex(dark_slot).to_owned());
            }
        } else {
            if self.appearance.light.preset_id == "pigcode" {
                self.appearance.light.accent_hex = None;
            } else {
                self.appearance.light.accent_hex = Some(preset.hex(false).to_owned());
            }
            if self.appearance.dark.preset_id == "pigcode" {
                self.appearance.dark.accent_hex = None;
            } else {
                self.appearance.dark.accent_hex = Some(preset.hex(true).to_owned());
            }
        }
        self.settings.appearance_open_menu = None;
        self.sync_appearance_inputs(dark_slot);
        self.persist_ui_prefs();
    }

    /// Opens or closes the ChatGPT-style floating HSV color picker anchored to a hex capsule.
    pub fn toggle_appearance_color_picker(&mut self, field: AppearanceHexField, dark_slot: bool) {
        let target = crate::state::AppearanceMenuKind::ColorPicker(field);
        if self.settings.appearance_open_menu == Some(target) {
            self.settings.appearance_open_menu = None;
            return;
        }
        let hex = {
            let slot = self.appearance.slot(dark_slot);
            match field {
                AppearanceHexField::Accent => slot.effective_accent_hex(dark_slot, self.accent),
                AppearanceHexField::Background => slot.effective_bg_hex(dark_slot),
                AppearanceHexField::Foreground => slot.effective_fg_hex(dark_slot),
            }
        };
        let (h, s, v) = crate::ui::theme::parse_hex_rgb(&hex)
            .map(|(r, g, b)| crate::ui::theme::rgb_to_hsv(r, g, b))
            .unwrap_or((0.0, 0.0, 0.15));
        self.settings.appearance_picker_hsv = (h, s, v);
        self.settings.appearance_open_menu = Some(target);
    }

    /// Updates an Appearance color field live from the floating HSV color picker (preserving hue
    /// when dragging across achromatic black/white regions) and keeps the hex capsule in sync.
    pub fn set_appearance_color_hsv(
        &mut self,
        field: AppearanceHexField,
        dark_slot: bool,
        hue: f32,
        sat: f32,
        val: f32,
    ) {
        let h = hue.clamp(0.0, 360.0);
        let s = sat.clamp(0.0, 1.0);
        let v = val.clamp(0.0, 1.0);
        self.settings.appearance_picker_hsv = (h, s, v);
        let (r, g, b) = crate::ui::theme::hsv_to_rgb(h, s, v);
        let hex = crate::ui::theme::format_rgb_hex(r, g, b);
        match field {
            AppearanceHexField::Accent => {
                self.settings.appearance_accent_hex_edit.replace_text(&hex);
                if self.appearance.separate_light_dark {
                    self.appearance.slot_mut(dark_slot).accent_hex = Some(hex);
                } else {
                    self.appearance.light.accent_hex = Some(hex.clone());
                    self.appearance.dark.accent_hex = Some(hex);
                }
            }
            AppearanceHexField::Background => {
                self.settings.appearance_bg_hex_edit.replace_text(&hex);
                self.appearance.slot_mut(dark_slot).bg_hex = Some(hex);
            }
            AppearanceHexField::Foreground => {
                self.settings.appearance_fg_hex_edit.replace_text(&hex);
                self.appearance.slot_mut(dark_slot).fg_hex = Some(hex);
            }
        }
        self.persist_ui_prefs();
    }

    /// Parses and applies an edited `#RRGGBB` capsule value in real time when valid.
    pub fn apply_appearance_hex_input(&mut self, field: AppearanceHexField, dark_slot: bool) {
        let raw = match field {
            AppearanceHexField::Accent => self.settings.appearance_accent_hex_edit.text.clone(),
            AppearanceHexField::Background => self.settings.appearance_bg_hex_edit.text.clone(),
            AppearanceHexField::Foreground => self.settings.appearance_fg_hex_edit.text.clone(),
        };
        let Some(hex) = normalize_hex(&raw) else {
            return;
        };
        if self.settings.appearance_open_menu
            == Some(crate::state::AppearanceMenuKind::ColorPicker(field))
            && let Some((r, g, b)) = crate::ui::theme::parse_hex_rgb(&hex)
        {
            let (h, s, v) = crate::ui::theme::rgb_to_hsv(r, g, b);
            let keep_h = if s <= 1e-4 {
                self.settings.appearance_picker_hsv.0
            } else {
                h
            };
            self.settings.appearance_picker_hsv = (keep_h, s, v);
        }
        match field {
            AppearanceHexField::Accent => {
                if self.appearance.separate_light_dark {
                    self.appearance.slot_mut(dark_slot).accent_hex = Some(hex);
                } else {
                    self.appearance.light.accent_hex = Some(hex.clone());
                    self.appearance.dark.accent_hex = Some(hex);
                }
            }
            AppearanceHexField::Background => {
                self.appearance.slot_mut(dark_slot).bg_hex = Some(hex);
            }
            AppearanceHexField::Foreground => {
                self.appearance.slot_mut(dark_slot).fg_hex = Some(hex);
            }
        }
        self.persist_ui_prefs();
    }

    /// Applies an edited UI / Content / Code font-size integer, clamping to safe ranges.
    pub fn apply_appearance_font_size(&mut self, field: AppearanceFontSizeField) {
        let raw = match field {
            AppearanceFontSizeField::Ui => self.settings.appearance_ui_size_edit.text.trim(),
            AppearanceFontSizeField::Content => {
                self.settings.appearance_content_size_edit.text.trim()
            }
            AppearanceFontSizeField::Code => self.settings.appearance_code_size_edit.text.trim(),
        };
        let Ok(parsed) = raw.parse::<u8>() else {
            return;
        };
        match field {
            AppearanceFontSizeField::Ui => {
                if (11..=18).contains(&parsed) {
                    self.appearance.ui_font_size = parsed;
                    self.persist_ui_prefs();
                }
            }
            AppearanceFontSizeField::Content => {
                if (11..=20).contains(&parsed) {
                    self.appearance.content_font_size = parsed;
                    self.persist_ui_prefs();
                }
            }
            AppearanceFontSizeField::Code => {
                if (10..=18).contains(&parsed) {
                    self.appearance.code_font_size = parsed;
                    self.persist_ui_prefs();
                }
            }
        }
    }

    /// Updates UI font family on the edited slot (or both slots when `separate_light_dark` is off).
    pub fn set_appearance_ui_font(&mut self, font: UiFontChoice, dark_slot: bool) {
        if self.appearance.separate_light_dark {
            self.appearance.slot_mut(dark_slot).ui_font = font;
        } else {
            self.appearance.light.ui_font = font;
            self.appearance.dark.ui_font = font;
        }
        self.settings.appearance_open_menu = None;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_ui_weight(&mut self, weight: FontWeightChoice) {
        self.appearance.ui_font_weight = weight;
        self.settings.appearance_open_menu = None;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_content_font(&mut self, font: ContentFontChoice) {
        self.appearance.content_font = font;
        self.settings.appearance_open_menu = None;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_content_weight(&mut self, weight: FontWeightChoice) {
        self.appearance.content_font_weight = weight;
        self.settings.appearance_open_menu = None;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_code_font(&mut self, font: CodeFontChoice) {
        self.appearance.code_font = font;
        self.settings.appearance_open_menu = None;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_code_weight(&mut self, weight: FontWeightChoice) {
        self.appearance.code_font_weight = weight;
        self.settings.appearance_open_menu = None;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_reduce_motion(&mut self, pref: MotionPref) {
        self.appearance.reduce_motion = pref;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_diff_marker_style(&mut self, style: DiffMarkerStyle) {
        self.appearance.diff_marker_style = style;
        self.persist_ui_prefs();
    }

    pub fn set_appearance_separate_light_dark(&mut self, enabled: bool, current_dark: bool) {
        self.appearance.separate_light_dark = enabled;
        self.settings.appearance_editing_dark = current_dark;
        self.sync_appearance_inputs(current_dark);
        self.persist_ui_prefs();
    }

    pub fn set_appearance_editing_dark(&mut self, dark_slot: bool) {
        self.settings.appearance_editing_dark = dark_slot;
        self.settings.appearance_open_menu = None;
        self.sync_appearance_inputs(dark_slot);
    }

    pub fn set_appearance_contrast(&mut self, contrast: u8, commit: bool) {
        self.appearance.contrast = contrast.min(100);
        if commit {
            self.persist_ui_prefs();
        }
    }

    /// Serializes the active appearance theme configuration as compact shareable JSON.
    #[must_use]
    pub fn export_appearance_theme_json(&self) -> String {
        serde_json::to_string_pretty(&self.appearance).unwrap_or_else(|_| "{}".into())
    }

    /// Imports an exported `AppearanceConfig` JSON string (or single `ThemeSlotConfig` JSON).
    pub fn import_appearance_theme_json(
        &mut self,
        raw: &str,
        dark_slot: bool,
    ) -> Result<(), String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("剪贴板为空，请先复制主题 JSON".into());
        }
        if let Ok(cfg) = serde_json::from_str::<AppearanceConfig>(trimmed) {
            self.appearance = cfg;
            self.sync_appearance_inputs(dark_slot);
            self.persist_ui_prefs();
            return Ok(());
        }
        if let Ok(slot) = serde_json::from_str::<ThemeSlotConfig>(trimmed) {
            if self.appearance.separate_light_dark {
                *self.appearance.slot_mut(dark_slot) = slot;
            } else {
                self.appearance.light = slot.clone();
                self.appearance.dark = slot;
            }
            self.sync_appearance_inputs(dark_slot);
            self.persist_ui_prefs();
            return Ok(());
        }
        Err("剪贴板内容不是有效的 Pigcode 主题 JSON".into())
    }

    /// Reads the system clipboard and imports a shared theme JSON.
    pub fn import_appearance_theme_from_clipboard(&mut self, dark_slot: bool) {
        let Some(raw) = read_system_clipboard_text() else {
            self.show_toast("无法读取系统剪贴板");
            return;
        };
        match self.import_appearance_theme_json(&raw, dark_slot) {
            Ok(()) => self.show_toast("已从剪贴板导入主题配置"),
            Err(err) => self.show_toast(err),
        }
    }

    /// Resets all appearance preferences back to Pigcode's clean default values.
    pub fn reset_appearance_defaults(&mut self, tx: &mut rune::Tx) {
        self.theme_mode = ThemeMode::Light;
        self.accent = AccentPreset::Graphite;
        self.frosted_chrome = true;
        self.appearance = AppearanceConfig::default();
        self.settings.appearance_editing_dark = false;
        self.settings.appearance_open_menu = None;
        for tab in &mut self.bottom_terminals {
            tab.terminal.set_light_theme(true);
        }
        for term in self.workbench.terminals.values_mut() {
            term.set_light_theme(true);
        }
        let light_scheme = ThemeMode::Light.color_scheme();
        self.applied_color_scheme = light_scheme;
        tx.set_color_scheme(light_scheme);
        self.sync_appearance_inputs(false);
        self.persist_ui_prefs();
        self.show_toast("已重置外观为默认设置");
    }

    pub fn set_host_dot_color(&mut self, host_id: &str, dot: HostDotColor) {
        self.host_colors.insert(host_id.to_owned(), dot);
        if let Some(h) = self.hosts.iter_mut().find(|h| h.id == host_id) {
            h.dot = dot;
        }
        self.persist_ui_prefs();
    }

    fn resolve_agent_display_name(
        &self,
        host_id: &HostId,
        agent_id: &str,
        instance_id: Option<&str>,
    ) -> String {
        if let Some(slot) = self.store.host_slot(host_id) {
            if let Some(iid) = instance_id
                && let Some(found) = slot.agents.iter().find(|a| a.id == iid)
            {
                return found.display_name.clone();
            }
            if let Some(found) = slot.agents.iter().find(|a| a.agent_id == agent_id) {
                return found.display_name.clone();
            }
        }
        match agent_id {
            "claude" => "Claude Code".into(),
            "acp" => "ACP Agent".into(),
            other => other.to_owned(),
        }
    }

    pub(crate) fn send_bridge(&self, cmd: BridgeCommand) {
        if let Some(bridge) = &self.host_bridge {
            bridge.send(cmd);
        }
    }

    /// Opens a workspace file path (relative or absolute) in the right workbench Files tab.
    pub fn open_workspace_file_from_trace(&mut self, raw_path: &str) {
        let root = self.workbench.files.root.clone();
        if root.as_os_str().is_empty() || self.remote_workspace_active() {
            self.show_toast("当前工作区不支持在本机预览文件");
            return;
        }
        let rel = Path::new(raw_path)
            .strip_prefix(&root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| raw_path.trim_start_matches("./").replace('\\', "/"));
        if self.workbench.files.inside_root(&rel) && root.join(&rel).is_file() {
            self.workbench.open_file_preview(&rel, false);
        }
    }

    // -----------------------------------------------------------------------
    // M3 Capability Plugins: Settings Host Switch, MCP, Skills, Custom ACP & Registry
    // -----------------------------------------------------------------------

    /// Returns projects belonging to the currently active Settings host.
    #[must_use]
    pub fn settings_host_projects(&self) -> Vec<ProjectUiItem> {
        let host_id = &self.settings.active_host_id;
        self.projects
            .iter()
            .filter(|p| &p.host_id == host_id)
            .cloned()
            .collect()
    }

    // Shared by explicit selection and automatic fallback after a host is removed.
    // Reset before hydrating: two hosts can have identical instance IDs.
    fn reset_settings_host(&mut self, host_id: String, host_name: String) {
        self.settings.config_host_menu_open = false;
        self.settings.default_host_menu_open = false;
        self.settings.relay_url_edit.clear();
        self.settings.relay_token_edit.clear();
        self.settings.relay_view = None;
        self.settings.relay_enabled = false;
        self.settings.devices.clear();
        self.close_remote_host_dialog(true);
        self.settings.agent_binary_edit.clear();
        self.settings.mcp_loading = false;
        self.settings.mcp_error = None;
        self.settings.skills_loading = false;
        self.settings.skills_error = None;
        self.settings.skill_editor = SkillEditorDraft::default();
        self.settings.skill_import = SkillImportDraft::default();
        self.settings.agent_setup = Default::default();
        self.settings.new_instance_draft = Default::default();
        self.settings.custom_acp = Default::default();
        self.settings.active_host_id = host_id;
        self.settings.host_name_edit.replace_text(&host_name);
        self.cancel_pairing();
        self.settings.mcp_project_menu_open = false;
        self.settings.skills_project_menu_open = false;
        self.close_mcp_modal();
        self.settings.add_agent_wizard = AddAgentWizardState::default();
        self.settings.mcp_expanded_ids.clear();
        self.settings.mcp_pending_probes.clear();
        self.settings.agent_probes.clear();
        self.settings.agent_probing_ids.clear();
        self.settings.acp_registry_installing_ids.clear();
        self.settings.agent_version_checking = false;
        self.settings.agent_version_checking_ids.clear();
        self.settings.agent_version_updating_ids.clear();
        self.settings.agent_version_batch_updating = false;
        self.settings.agent_version_notices.clear();
        self.settings.agent_version_picker_open = false;
        self.settings.agent_version_target_input.replace_text("");
        self.settings.agent_usage_checking = self
            .usage
            .pending_quota_hosts
            .contains(&self.settings_target_host_id());
        self.settings.agent_usage_checking_ids.clear();
        self.settings.agent_usage_errors.clear();
        let first_proj = self.settings_host_projects().first().map(|p| p.id.clone());
        self.settings.mcp_project_id = first_proj.clone();
        self.settings.skills_project_id = first_proj;
        if self.live_mode {
            self.settings.agents.clear();
            self.settings.selected_agent_id = None;
            self.settings.selected_agent_idx = 0;
            self.settings.mcp_servers.clear();
            self.settings.mcp_discovered_files.clear();
            self.settings.skills.clear();
            self.settings.acp_registry_entries.clear();
            self.settings.agent_auth_flow = None;
            self.settings.agent_auth_busy_id = None;
            self.settings.pending_cancel_auth_instances.clear();
            self.settings.pending_auto_auth_instance_id = None;
            self.settings.pending_select_agent_id = None;
            self.settings.pending_probe_agent_id = None;
            self.settings.acp_registry_loading = false;
            self.settings.agent_detail = AgentDetailDraft::default();
            self.settings.pending_confirm_delete_agent_id = None;
        }
    }

    /// A model picker's target can differ from the last host visited in settings.
    pub(crate) fn open_agent_settings_on(&mut self, host_id: &str) {
        if let Some(host) = self.host_meta(host_id).cloned() {
            self.select_settings_host(host.id, host.name);
        }
        self.open_settings(SettingsSection::Agents);
    }

    pub fn select_settings_host(&mut self, host_id: String, host_name: String) {
        self.settings.config_host_menu_open = false;
        if self.settings.active_host_id == host_id {
            return;
        }
        self.reset_settings_host(host_id, host_name);
        self.sync_from_store();
        if self.live_mode {
            self.refresh_settings_mcp();
            self.refresh_settings_skills();
            self.request_agent_catalog();
            self.refresh_acp_registry(false);
            let target_host = self.settings_target_host_id();
            self.send_bridge(BridgeCommand::AgentRefresh {
                host_id: target_host,
            });
            if self.settings.section == SettingsSection::Agents {
                let host_key = self.settings.active_host_id.clone();
                if !self
                    .settings
                    .agent_version_checked_hosts
                    .contains(&host_key)
                {
                    self.check_agent_versions(None, false);
                }
                if !self.settings.agent_usage_checked_hosts.contains(&host_key) {
                    self.check_agent_usage(None, false);
                }
            }
        }
    }

    /// Ensures active project defaults exist and loads live data when entering a Settings section.
    pub fn refresh_settings_section_data(&mut self, section: SettingsSection) {
        self.ensure_settings_project_defaults();
        if !self.live_mode {
            return;
        }
        match section {
            SettingsSection::General => {
                let host_id = self.settings_target_host_id();
                self.send_bridge(BridgeCommand::AgentDefaultsGet { host_id });
            }
            SettingsSection::Mobile => {
                let host_id = self.settings_target_host_id();
                self.send_bridge(BridgeCommand::RefreshHostStatus { host_id });
            }
            SettingsSection::Mcp => self.refresh_settings_mcp(),
            SettingsSection::Subagents => self.refresh_subagent_profiles(),
            SettingsSection::Skills => self.refresh_settings_skills(),
            SettingsSection::BrowserUse => {
                self.load_computer_use_settings_from_disk();
                self.refresh_settings_mcp();
            }
            SettingsSection::ComputerUse => {
                self.load_computer_use_settings_from_disk();
                self.refresh_settings_mcp();
                self.workbench.computer_use_pane.refresh_environment();
            }
            SettingsSection::Agents => {
                self.request_agent_catalog();
                self.send_bridge(BridgeCommand::AgentDefaultsGet {
                    host_id: self.settings_target_host_id(),
                });
                if self.settings.acp_registry_entries.is_empty()
                    && !self.settings.acp_registry_loading
                {
                    self.refresh_acp_registry(false);
                }
                let host_key = self.settings.active_host_id.clone();
                if !self
                    .settings
                    .agent_version_checked_hosts
                    .contains(&host_key)
                {
                    self.check_agent_versions(None, false);
                }
                if !self.settings.agent_usage_checked_hosts.contains(&host_key) {
                    self.check_agent_usage(None, false);
                }
            }
            _ => {}
        }
    }

    fn ensure_settings_project_defaults(&mut self) {
        let host_projects = self.settings_host_projects();
        let first_id = host_projects.first().map(|p| p.id.clone());
        if self
            .settings
            .mcp_project_id
            .as_deref()
            .is_none_or(|pid| !host_projects.iter().any(|p| p.id == pid))
        {
            if first_id != self.settings.mcp_project_id {
                self.settings.mcp_pending_probes.clear();
            }
            self.settings.mcp_project_id = first_id.clone();
        }
        if self
            .settings
            .skills_project_id
            .as_deref()
            .is_none_or(|pid| !host_projects.iter().any(|p| p.id == pid))
        {
            self.settings.skills_project_id = first_id;
        }
    }

    pub(crate) fn active_composer_host_id(&self) -> String {
        if let Some(th) = self.active_thread() {
            return th.host_id.clone();
        }
        if let Some(pid) = &self.selected_project_id
            && let Some(p) = self.project_by_id(pid)
        {
            return p.host_id.clone();
        }
        self.selected_host_id.clone()
    }

    pub(crate) fn active_composer_project_id(&self) -> Option<String> {
        if let Some(th) = self.active_thread() {
            return Some(th.project_id.clone());
        }
        self.selected_project_id.clone()
    }

    // ---- Slice 1: MCP Settings actions ----

    pub fn refresh_settings_mcp(&mut self) {
        self.ensure_settings_project_defaults();
        if !self.live_mode {
            return;
        }
        self.settings.mcp_loading = true;
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.mcp_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::McpList {
            host_id,
            project_id,
            for_composer: false,
        });
    }

    pub fn refresh_composer_mcps(&mut self) {
        self.kb_rebuild_composer_kb_mentions();
        if !self.live_mode {
            self.composer.available_mcps = self.settings.mcp_servers.clone();
            return;
        }
        let host_id_str = self.active_composer_host_id();
        if host_id_str.is_empty() {
            return;
        }
        let project_id = self.active_composer_project_id().map(ProjectId);
        self.send_bridge(BridgeCommand::McpList {
            host_id: HostId(host_id_str),
            project_id,
            for_composer: true,
        });
    }

    pub fn select_mcp_project(&mut self, project_id: Option<String>) {
        if self.settings.mcp_project_id != project_id {
            self.settings.mcp_pending_probes.clear();
            if self.live_mode {
                self.settings.mcp_servers.clear();
                self.settings.mcp_discovered_files.clear();
                self.settings.mcp_error = None;
            }
        }
        self.settings.mcp_project_id = project_id;
        self.settings.mcp_project_menu_open = false;
        self.refresh_settings_mcp();
    }

    pub fn open_mcp_create_modal(&mut self) {
        self.ensure_settings_project_defaults();
        let mut draft = McpEditorDraft::default();
        draft.project_id = self.settings.mcp_project_id.clone();
        draft.scope_is_project = self.settings.mcp_scope_filter
            == crate::state::McpScopeFilter::Project
            && draft.project_id.is_some();
        self.settings.mcp_editor = draft;
        self.settings.mcp_modal = Some(McpModal::Editor);
    }

    pub fn open_mcp_edit_modal(&mut self, id: &str) {
        let Some(entry) = self
            .settings
            .mcp_servers
            .iter()
            .find(|s| s.id == id)
            .cloned()
        else {
            return;
        };
        let mut draft = McpEditorDraft {
            editing_id: Some(entry.id.clone()),
            name_edit: rune::TextEdit::new(&entry.name),
            enabled: entry.enabled,
            ..McpEditorDraft::default()
        };
        match entry.scope {
            McpServerScope::Global {} => {
                draft.scope_is_project = false;
                draft.project_id = self.settings.mcp_project_id.clone();
            }
            McpServerScope::Project { project_id } => {
                draft.scope_is_project = true;
                draft.project_id = Some(project_id.0);
            }
        }
        let mut next_id = 1u64;
        match entry.transport {
            McpTransport::Stdio {
                command,
                args,
                cwd,
                env,
                secret_env_keys,
            } => {
                draft.transport = McpTransportChoice::Stdio;
                draft.command_edit.replace_text(&command);
                draft.args_edit.replace_text(join_cli_args(&args));
                if let Some(c) = cwd {
                    draft.cwd_edit.replace_text(&c);
                }
                for (k, v) in env {
                    draft
                        .kv_rows
                        .push(SecretKvRow::new(next_id, &k, &v, false, false));
                    next_id += 1;
                }
                for k in secret_env_keys {
                    draft.original_secret_keys.push(k.clone());
                    draft
                        .kv_rows
                        .push(SecretKvRow::new(next_id, &k, "", true, true));
                    next_id += 1;
                }
            }
            McpTransport::Http {
                url,
                headers,
                secret_header_keys,
            } => {
                draft.transport = McpTransportChoice::Http;
                draft.url_edit.replace_text(&url);
                for (k, v) in headers {
                    draft
                        .kv_rows
                        .push(SecretKvRow::new(next_id, &k, &v, false, false));
                    next_id += 1;
                }
                for k in secret_header_keys {
                    draft.original_secret_keys.push(k.clone());
                    draft
                        .kv_rows
                        .push(SecretKvRow::new(next_id, &k, "", true, true));
                    next_id += 1;
                }
            }
            McpTransport::Sse {
                url,
                headers,
                secret_header_keys,
            } => {
                draft.transport = McpTransportChoice::Sse;
                draft.url_edit.replace_text(&url);
                for (k, v) in headers {
                    draft
                        .kv_rows
                        .push(SecretKvRow::new(next_id, &k, &v, false, false));
                    next_id += 1;
                }
                for k in secret_header_keys {
                    draft.original_secret_keys.push(k.clone());
                    draft
                        .kv_rows
                        .push(SecretKvRow::new(next_id, &k, "", true, true));
                    next_id += 1;
                }
            }
        }
        draft.next_kv_id = next_id;
        self.settings.mcp_editor = draft;
        self.settings.mcp_modal = Some(McpModal::Editor);
    }

    pub fn open_mcp_import_modal(&mut self) {
        self.ensure_settings_project_defaults();
        self.settings.mcp_import = McpImportDraft {
            scope_is_project: false,
            project_id: self.settings.mcp_project_id.clone(),
            overwrite: false,
            json_edit: rune::TextEdit::new(""),
            error: None,
            pending_request: None,
        };
        self.settings.mcp_modal = Some(McpModal::ImportJson);
    }

    pub fn close_mcp_modal(&mut self) {
        self.settings.mcp_modal = None;
        self.settings.mcp_editor = McpEditorDraft::default();
        self.settings.mcp_import = McpImportDraft::default();
    }

    pub fn add_mcp_kv_row(&mut self) {
        let id = self.settings.mcp_editor.next_kv_id;
        self.settings.mcp_editor.next_kv_id = id.saturating_add(1);
        self.settings
            .mcp_editor
            .kv_rows
            .push(SecretKvRow::new(id, "", "", false, false));
    }

    pub fn remove_mcp_kv_row(&mut self, row_id: u64) {
        self.settings.mcp_editor.kv_rows.retain(|r| r.id != row_id);
    }

    pub fn toggle_mcp_kv_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .mcp_editor
            .kv_rows
            .iter_mut()
            .find(|r| r.id == row_id && !r.agent_credential_name())
        {
            row.is_secret = !row.is_secret;
        }
    }

    pub fn toggle_mcp_kv_clear_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .mcp_editor
            .kv_rows
            .iter_mut()
            .find(|r| r.id == row_id)
        {
            row.clear_existing_secret = !row.clear_existing_secret;
            if row.clear_existing_secret {
                row.value_edit.replace_text("");
            }
        }
    }

    pub fn save_mcp_editor(&mut self, probe_after_save: bool) {
        if self.settings.mcp_editor.pending_request.is_some() {
            return;
        }
        let name = self.settings.mcp_editor.name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.settings.mcp_editor.error = Some("服务器名称不能为空".into());
            return;
        }
        if name.eq_ignore_ascii_case("pigcode") {
            self.settings.mcp_editor.error =
                Some("“pigcode” 为内置保留名称，请换用其他名称".into());
            return;
        }
        let scope = if self.settings.mcp_editor.scope_is_project {
            let Some(pid) = self
                .settings
                .mcp_editor
                .project_id
                .clone()
                .or_else(|| self.settings.mcp_project_id.clone())
            else {
                self.settings.mcp_editor.error = Some("请选择要绑定的项目".into());
                return;
            };
            McpServerScope::Project {
                project_id: ProjectId(pid),
            }
        } else {
            McpServerScope::Global {}
        };

        let mut plain_map = BTreeMap::new();
        let mut secret_map = BTreeMap::new();
        let mut secret_keys = Vec::new();
        let headers = self.settings.mcp_editor.transport != McpTransportChoice::Stdio;
        let mut seen = std::collections::HashSet::new();
        for row in &self.settings.mcp_editor.kv_rows {
            let key = row.key_edit.text.trim();
            if key.is_empty() {
                if !row.value_edit.text.is_empty() || row.has_existing_secret {
                    self.settings.mcp_editor.error = Some("请为已填写的值指定键名".into());
                    return;
                }
                continue;
            }
            let normalized = if headers {
                key.to_ascii_lowercase()
            } else {
                key.to_owned()
            };
            if !seen.insert(normalized) {
                self.settings.mcp_editor.error = Some("键名重复，请为每个值使用不同的键名".into());
                return;
            }
            let val = row.value_edit.text.trim();
            if row.has_existing_secret
                && val.is_empty()
                && !row.clear_existing_secret
                && (row.renamed_secret(headers) || !row.agent_secret())
            {
                self.settings.mcp_editor.error = Some(
                    "更改已保存密钥的键名或类型后，请重新填写值。留空保留时请使用原键名和类型。"
                        .into(),
                );
                return;
            }
            if row.agent_secret() {
                if !val.is_empty() {
                    // Typing a new non-empty value always overrides a previous "clear" toggle.
                    secret_map.insert(key.to_owned(), val.to_owned());
                    if !secret_keys.iter().any(|k| k == key) {
                        secret_keys.push(key.to_owned());
                    }
                } else if row.clear_existing_secret {
                    secret_map.insert(key.to_owned(), String::new());
                } else if row.has_existing_secret && !secret_keys.iter().any(|k| k == key) {
                    secret_keys.push(key.to_owned());
                }
            } else {
                plain_map.insert(key.to_owned(), val.to_owned());
            }
        }
        // Any previously sealed key that was removed via `×` or renamed must emit `""` so Host
        // deletes it instead of preserving the old sealed value (unless promoted to plain).
        for orig_key in &self.settings.mcp_editor.original_secret_keys {
            let normalized = if headers {
                orig_key.to_ascii_lowercase()
            } else {
                orig_key.clone()
            };
            if !seen.contains(&normalized) {
                secret_map.insert(orig_key.clone(), String::new());
            }
        }

        let (transport, secret_env, secret_headers) = match self.settings.mcp_editor.transport {
            McpTransportChoice::Stdio => {
                let command = self.settings.mcp_editor.command_edit.text.trim().to_owned();
                if command.is_empty() {
                    self.settings.mcp_editor.error = Some("请填写 Stdio 启动命令".into());
                    return;
                }
                let args = split_cli_args(&self.settings.mcp_editor.args_edit.text);
                let cwd = {
                    let c = self.settings.mcp_editor.cwd_edit.text.trim();
                    (!c.is_empty()).then(|| c.to_owned())
                };
                (
                    McpTransport::Stdio {
                        command,
                        args,
                        cwd,
                        env: plain_map,
                        secret_env_keys: secret_keys,
                    },
                    secret_map,
                    BTreeMap::new(),
                )
            }
            McpTransportChoice::Http => {
                let url = self.settings.mcp_editor.url_edit.text.trim().to_owned();
                if url.is_empty() {
                    self.settings.mcp_editor.error = Some("请填写 HTTP 服务 URL".into());
                    return;
                }
                (
                    McpTransport::Http {
                        url,
                        headers: plain_map,
                        secret_header_keys: secret_keys,
                    },
                    BTreeMap::new(),
                    secret_map,
                )
            }
            McpTransportChoice::Sse => {
                let url = self.settings.mcp_editor.url_edit.text.trim().to_owned();
                if url.is_empty() {
                    self.settings.mcp_editor.error = Some("请填写 SSE 服务 URL".into());
                    return;
                }
                (
                    McpTransport::Sse {
                        url,
                        headers: plain_map,
                        secret_header_keys: secret_keys,
                    },
                    BTreeMap::new(),
                    secret_map,
                )
            }
        };

        self.settings.mcp_editor.error = None;
        let editing_id = self.settings.mcp_editor.editing_id.clone();
        let enabled = self.settings.mcp_editor.enabled;

        if !self.live_mode {
            let id = editing_id.unwrap_or_else(|| format!("mcp_sample_{name}"));
            let entry = McpServerEntry {
                id: id.clone(),
                name: name.clone(),
                scope,
                source: McpServerSource::Managed {},
                pack: None,
                transport,
                enabled,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: probe_after_save.then(|| McpProbeSummary {
                    ok: true,
                    protocol_version: Some("2025-03-26".into()),
                    server_name: Some(name.clone()),
                    server_version: Some("1.0.0".into()),
                    tools: vec![McpToolSummary {
                        name: "ping".into(),
                        description: Some("演示探测工具".into()),
                    }],
                    latency_ms: 48,
                    error: None,
                    probed_at_ms: 1_764_750_000_000,
                }),
            };
            if let Some(slot) = self.settings.mcp_servers.iter_mut().find(|s| s.id == id) {
                *slot = entry;
            } else {
                self.settings.mcp_servers.insert(0, entry);
            }
            self.settings.mcp_expanded_ids.insert(id);
            self.settings.mcp_modal = None;
            self.show_toast(format!("已保存 MCP 服务器「{name}」"));
            return;
        }

        let host_id = self.settings_target_host_id();
        let list_project_id = self.settings.mcp_project_id.clone().map(ProjectId);
        let request_id = uuid::Uuid::new_v4();
        if let Some(ref eid) = editing_id {
            self.settings.mcp_pending_probes.remove(eid);
            if probe_after_save {
                self.settings
                    .mcp_pending_probes
                    .insert(eid.clone(), request_id);
            }
        }
        self.settings.mcp_editor.pending_request = Some(request_id);
        self.send_bridge(BridgeCommand::McpUpsert {
            host_id,
            request_id,
            params: McpUpsertParams {
                id: editing_id,
                name,
                scope,
                transport,
                secret_env,
                secret_headers,
                enabled: Some(enabled),
                agent_allowlist: None,
            },
            list_project_id,
            probe_after_save,
        });
    }

    pub fn submit_mcp_import_json(&mut self) {
        if self.settings.mcp_import.pending_request.is_some() {
            return;
        }
        let raw_json = self.settings.mcp_import.json_edit.text.trim().to_owned();
        if raw_json.is_empty() {
            self.settings.mcp_import.error =
                Some("请粘贴标准 mcpServers 或 OpenCode mcp JSON 配置".into());
            return;
        }
        let scope = if self.settings.mcp_import.scope_is_project {
            let Some(pid) = self
                .settings
                .mcp_import
                .project_id
                .clone()
                .or_else(|| self.settings.mcp_project_id.clone())
            else {
                self.settings.mcp_import.error = Some("请选择目标项目".into());
                return;
            };
            McpServerScope::Project {
                project_id: ProjectId(pid),
            }
        } else {
            McpServerScope::Global {}
        };
        self.settings.mcp_import.error = None;
        if !self.live_mode {
            self.settings.mcp_modal = None;
            self.show_toast("演示模式下已模拟解析导入 JSON");
            return;
        }
        let host_id = self.settings_target_host_id();
        let list_project_id = self.settings.mcp_project_id.clone().map(ProjectId);
        let request_id = uuid::Uuid::new_v4();
        self.settings.mcp_import.pending_request = Some(request_id);
        self.send_bridge(BridgeCommand::McpImport {
            host_id,
            request_id: Some(request_id),
            params: McpImportParams {
                source_id: None,
                raw_json: Some(raw_json),
                scope,
                overwrite: self.settings.mcp_import.overwrite,
            },
            list_project_id,
        });
    }

    pub fn import_external_mcp_to_managed(&mut self, source_id: &str) {
        let scope = self
            .settings
            .mcp_servers
            .iter()
            .find(|s| s.id == source_id)
            .map(|s| s.scope.clone())
            .unwrap_or(McpServerScope::Global {});
        if !self.live_mode {
            if let Some(mut cloned) = self
                .settings
                .mcp_servers
                .iter()
                .find(|s| s.id == source_id)
                .cloned()
            {
                cloned.id = format!("mcp_imported_{}", cloned.name);
                cloned.source = McpServerSource::Managed {};
                self.settings.mcp_servers.insert(0, cloned);
            }
            self.show_toast("已导入为托管 MCP 服务器");
            return;
        }
        let host_id = self.settings_target_host_id();
        let list_project_id = self.settings.mcp_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::McpImport {
            host_id,
            request_id: None,
            params: McpImportParams {
                source_id: Some(source_id.to_owned()),
                raw_json: None,
                scope,
                overwrite: true,
            },
            list_project_id,
        });
    }

    /// Resolves the Host owning the currently viewed thread (falling back to the selected host).
    #[must_use]
    pub fn active_thread_host_id(&self) -> HostId {
        if let HomeView::Thread(tid) = &self.home_view
            && let Some(th) = self.store.thread(&ThreadId(tid.clone()))
        {
            return th.host_id.clone();
        }
        if !self.selected_host_id.is_empty() {
            HostId(self.selected_host_id.clone())
        } else {
            self.settings_target_host_id()
        }
    }

    pub fn toggle_mcp_server(&mut self, id: &str, enabled: bool) {
        let host_id = self.settings_target_host_id();
        self.toggle_mcp_server_on_host(host_id, id, enabled);
    }

    pub fn toggle_mcp_server_on_host(&mut self, host_id: HostId, id: &str, enabled: bool) {
        if host_id == self.settings_target_host_id()
            && let Some(s) = self.settings.mcp_servers.iter_mut().find(|s| s.id == id)
        {
            s.enabled = enabled;
        }
        if host_id.0 == self.active_composer_host_id()
            && let Some(s) = self.composer.available_mcps.iter_mut().find(|s| s.id == id)
        {
            s.enabled = enabled;
        }
        if !self.live_mode {
            self.composer.available_mcps = self.settings.mcp_servers.clone();
            return;
        }
        let project_id = if host_id == self.settings_target_host_id() {
            self.settings.mcp_project_id.clone().map(ProjectId)
        } else {
            None
        };
        self.send_bridge(BridgeCommand::McpToggle {
            host_id,
            params: McpToggleParams {
                id: id.to_owned(),
                enabled,
                project_id: project_id.clone(),
            },
            list_project_id: project_id,
        });
    }

    #[must_use]
    pub fn is_configuring_remote_host(&self) -> bool {
        self.live_mode
            && self
                .local_host_id
                .as_ref()
                .is_some_and(|local| *local != self.settings_target_host_id())
    }

    #[must_use]
    pub fn is_builtin_mcp_enabled(&self, id: &str) -> bool {
        self.settings
            .mcp_servers
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|s| s.enabled)
    }

    #[must_use]
    pub fn is_builtin_mcp_enabled_on_host(&self, host_id: &HostId, id: &str) -> bool {
        if host_id.0 == self.active_composer_host_id()
            && let Some(entry) = self.composer.available_mcps.iter().find(|s| s.id == id)
        {
            return entry.enabled;
        }
        if *host_id == self.settings_target_host_id()
            && let Some(entry) = self.settings.mcp_servers.iter().find(|s| s.id == id)
        {
            return entry.enabled;
        }
        false
    }

    /// Resolves an active, unshadowed built-in skill for `host_id`, checking the live composer
    /// skill catalog first (populated before Settings → Skills is opened) and falling back to
    /// `settings.skills` only when `host_id` matches the host currently loaded into Settings.
    fn find_enabled_builtin_skill_on_host(
        &self,
        host_id: &HostId,
        primary: &str,
        legacy: &str,
    ) -> Option<SkillRef> {
        if host_id.0 == self.active_composer_host_id()
            && let Some(skill) =
                find_enabled_builtin_skill(&self.composer.available_skills, primary, legacy)
        {
            return Some(SkillRef {
                id: skill.id.clone(),
                name: skill.name.clone(),
            });
        }
        if *host_id == self.settings_target_host_id()
            && let Some(skill) = find_enabled_builtin_skill(&self.settings.skills, primary, legacy)
        {
            return Some(SkillRef {
                id: skill.id.clone(),
                name: skill.name.clone(),
            });
        }
        None
    }

    /// Opens the Workbench `Browser` tab and optionally navigates immediately to `url`.
    pub fn open_workbench_browser(&mut self, url: Option<&str>) {
        if self.nav == PrimaryNav::Bots {
            self.open_bot_workbench();
            if self.bot_workbench_target().is_none() {
                return;
            }
        } else {
            self.nav = PrimaryNav::Home;
            self.ensure_workbench_expanded_width();
        }
        self.current_workbench_mut().open = true;
        let existing_wb_tab = self
            .current_workbench_mut()
            .tabs
            .iter()
            .find(|t| t.kind == WorkbenchTabKind::Browser)
            .map(|t| t.id.clone());
        let (wb_tab_id, cef_tab_id) = if let Some(existing_id) = existing_wb_tab {
            let target_cef = existing_id
                .strip_prefix("tab:browser:")
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| self.current_workbench_mut().browser_pane.tab_id.clone());
            if target_cef != self.current_workbench_mut().browser_pane.tab_id {
                self.current_workbench_mut()
                    .browser_pane
                    .switch_webpage_tab(&target_cef);
            }
            (existing_id, target_cef)
        } else {
            let cef_id = self.current_workbench_mut().browser_pane.tab_id.clone();
            (format!("tab:browser:{cef_id}"), cef_id)
        };
        let initial_title = self.browser_tab_display_title(&cef_tab_id, url);
        self.current_workbench_mut()
            .open_or_replace_new_tab(WorkbenchTab {
                id: wb_tab_id,
                kind: WorkbenchTabKind::Browser,
                title: initial_title,
                badge: None,
                closable: true,
                preview: false,
            });
        if let Some(target) = url {
            self.current_workbench_mut()
                .browser_url_edit
                .replace_text(target);
            self.current_workbench_mut().browser_pane.navigate(target);
            self.probe_local_preview_url();
        }
    }

    /// Opens a fresh top-level webpage tab directly on the primary Workbench tab bar (zero nested
    /// second-layer tab bar).
    pub fn open_new_workbench_browser_tab(&mut self) {
        if self.nav == PrimaryNav::Bots {
            self.open_bot_workbench();
            if self.bot_workbench_target().is_none() {
                return;
            }
        } else {
            self.nav = PrimaryNav::Home;
            self.ensure_workbench_expanded_width();
        }
        let home = self
            .current_workbench_mut()
            .browser_pane
            .effective_homepage();
        self.current_workbench_mut()
            .browser_pane
            .open_new_webpage_tab(&home);
        let new_cef_id = self.current_workbench_mut().browser_pane.tab_id.clone();
        self.current_workbench_mut().open = true;
        self.ensure_workbench_expanded_width();
        self.current_workbench_mut().open_or_focus(WorkbenchTab {
            id: format!("tab:browser:{new_cef_id}"),
            kind: WorkbenchTabKind::Browser,
            title: "新标签页".into(),
            badge: None,
            closable: true,
            preview: false,
        });
        self.current_workbench_mut()
            .browser_url_edit
            .replace_text(&home);
    }

    /// Opens the Workbench `Browser` tab and attaches directly to the Agent's live CEF `tab_id`
    /// without reloading or clobbering the active page.
    pub fn open_workbench_browser_tab(
        &mut self,
        tab_id: &str,
        owner_thread: Option<&str>,
        url_hint: Option<&str>,
    ) {
        if self.nav == PrimaryNav::Bots {
            if self.active_bot_thread_id().is_none_or(|(_, thread)| {
                owner_thread != Some(&thread.0)
                    || !pigcode_protocol::bots::is_assistant_browser_tab_for(&thread.0, tab_id)
            }) {
                return;
            }
            self.open_bot_workbench();
            if self.bot_workbench_target().is_none() {
                return;
            }
        } else {
            if tab_id.starts_with(pigcode_protocol::bots::ASSISTANT_BROWSER_TAB_PREFIX) {
                return;
            }
            self.nav = PrimaryNav::Home;
            self.ensure_workbench_expanded_width();
        }
        self.current_workbench_mut().open = true;
        self.ensure_workbench_expanded_width();
        self.current_workbench_mut()
            .browser_pane
            .attach_agent_tab(tab_id, owner_thread, url_hint);
        let target_wb_id = format!("tab:browser:{tab_id}");
        let display_title = self.browser_tab_display_title(tab_id, url_hint);
        // Reuse an unused placeholder top-level browser tab in-place instead of duplicating tabs.
        if let Some(placeholder_pos) = self.current_workbench().tabs.iter().position(|t| {
            t.kind == WorkbenchTabKind::Browser
                && (t.id == "tab:browser"
                    || t.id == "tab:browser:workbench-browser"
                    || t.id == "tab:browser:workbench-browser-main")
                && !self
                    .current_workbench()
                    .browser_pane
                    .open_tabs
                    .iter()
                    .any(|e| Some(e.tab_id.as_str()) == t.id.strip_prefix("tab:browser:"))
        }) {
            self.current_workbench_mut().tabs[placeholder_pos].id = target_wb_id.clone();
            self.current_workbench_mut().tabs[placeholder_pos].title = display_title;
            self.current_workbench_mut().active_tab_id = Some(target_wb_id);
        } else {
            self.current_workbench_mut()
                .open_or_replace_new_tab(WorkbenchTab {
                    id: target_wb_id,
                    kind: WorkbenchTabKind::Browser,
                    title: display_title,
                    badge: None,
                    closable: true,
                    preview: false,
                });
        }
        let active_url = self
            .current_workbench_mut()
            .browser_pane
            .url
            .trim()
            .to_owned();
        if !active_url.is_empty() && active_url != "about:blank" {
            self.current_workbench_mut()
                .browser_url_edit
                .replace_text(&active_url);
        }
    }

    fn browser_tab_display_title(&self, cef_tab_id: &str, url_hint: Option<&str>) -> String {
        if let Some(entry) = self
            .current_workbench()
            .browser_pane
            .open_tabs
            .iter()
            .find(|e| e.tab_id == cef_tab_id)
        {
            let t = entry.title.trim();
            if !t.is_empty() && t != "内置浏览器" && t != "Agent 浏览器" && t != "about:blank"
            {
                return t.to_owned();
            }
            if let Ok(u) = url::Url::parse(entry.url.trim())
                && let Some(host) = u.host_str()
            {
                return host.to_owned();
            }
        }
        if let Some(raw) = url_hint
            && let Ok(u) = url::Url::parse(raw.trim())
            && let Some(host) = u.host_str()
        {
            return host.to_owned();
        }
        "浏览器".to_owned()
    }

    /// Synchronizes live CEF webpage titles & Agent activity badges into top-level Workbench
    /// `Browser` tabs so every webpage behaves as a first-class single-level tab.
    pub fn sync_browser_workbench_tabs(&mut self) -> bool {
        let mut changed = false;
        let panel = self.current_workbench_mut();
        let active_cef = panel.browser_pane.tab_id.clone();
        let entries = panel.browser_pane.open_tabs.clone();
        for tab in &mut panel.tabs {
            if tab.kind != WorkbenchTabKind::Browser {
                continue;
            }
            let cef_id = tab
                .id
                .strip_prefix("tab:browser:")
                .unwrap_or(active_cef.as_str());
            if let Some(entry) = entries.iter().find(|e| e.tab_id == cef_id) {
                let next_title = {
                    let t = entry.title.trim();
                    if !t.is_empty()
                        && t != "内置浏览器"
                        && t != "Agent 浏览器"
                        && t != "about:blank"
                    {
                        t.to_owned()
                    } else if let Ok(u) = url::Url::parse(entry.url.trim())
                        && let Some(host) = u.host_str()
                    {
                        host.to_owned()
                    } else {
                        "浏览器".to_owned()
                    }
                };
                if tab.title != next_title {
                    tab.title = next_title;
                    changed = true;
                }
                let next_badge = match entry.control_state {
                    pigcode_browser_engine::TabControlState::AgentControlled { .. } => {
                        Some("●".to_owned())
                    }
                    pigcode_browser_engine::TabControlState::AwaitingHumanTakeover { .. } => {
                        Some("待接管".to_owned())
                    }
                    _ => None,
                };
                if tab.badge != next_badge {
                    tab.badge = next_badge;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Host-scoped entry point: ignores automation preview events emitted by remote Hosts (or
    /// before `local_host_id` is established in live mode) so remote Agent runs never hijack the
    /// local CEF Sidecar or local Computer Use preview pane.
    pub fn observe_automation_thread_event_for_host(
        &mut self,
        host_id: &HostId,
        ev: &pigcode_protocol::ThreadEvent,
    ) {
        match self.local_host_id.as_ref() {
            Some(local_id) if local_id != host_id => return,
            None if self.live_mode => return,
            _ => {}
        }
        self.observe_automation_thread_event(ev);
    }

    fn cleanup_evicted_previews(&mut self, evicted: Vec<crate::state::EvictedPreview>) {
        for item in evicted {
            self.workbench
                .computer_use_pane
                .remove_window_preview(&item.cache_key);
            if let Some(btid) = item.browser_tab_id {
                self.workbench.browser_pane.remove_tab_pixels(&btid);
            }
        }
    }

    /// Observes live `ThreadEvent`s for Browser Use & Computer Use tools to keep the per-session
    /// cascading in-app floating preview windows, live GPU frame buffers, and right-hand Workbench
    /// synchronized.
    pub fn observe_automation_thread_event(&mut self, ev: &pigcode_protocol::ThreadEvent) {
        use crate::state::AutomationPreviewKind;

        // ZCode `pipBeginTurn` barrier: starting a new turn clears stale completed green badges
        // and prior-turn dismissals on that session's CUA previews before any new capture arrives.
        if matches!(ev.payload, ThreadEventPayload::RunStarted { .. }) {
            let run_id = ev.run_id.as_ref().map(|r| r.0.as_str());
            self.workbench
                .computer_use_pane
                .stop_live_streams_for_thread(&ev.thread_id.0);
            if self
                .cua_pip
                .begin_cua_turn_for_thread(&ev.thread_id.0, run_id)
            {
                self.sync_cua_pip_overlays();
            }
            return;
        }

        // Always process run termination for the tracked preview thread even if the user switched
        // to another thread mid-run, so `preview.active` never gets stuck in active state.
        if matches!(
            ev.payload,
            ThreadEventPayload::RunCompleted { .. }
                | ThreadEventPayload::RunFailed { .. }
                | ThreadEventPayload::RunInterrupted { .. }
        ) {
            let is_completed = matches!(ev.payload, ThreadEventPayload::RunCompleted { .. });
            self.workbench
                .computer_use_pane
                .stop_live_streams_for_thread(&ev.thread_id.0);
            let finished_cua = self
                .cua_pip
                .mark_thread_run_finished(&ev.thread_id.0, is_completed);
            let is_active_thread = matches!(
                &self.home_view,
                HomeView::Thread(tid) if tid == &ev.thread_id.0
            );
            if let Some((cache_key, label)) = finished_cua.into_iter().last()
                && !self
                    .workbench
                    .computer_use_pane
                    .has_live_stream_frames(&cache_key)
            {
                let preview_path = pigcode_host::computer_use::live_cu_preview_png_path(
                    &self.resolve_cu_profile_dir(),
                    &ev.thread_id.0,
                );
                self.workbench
                    .computer_use_pane
                    .load_agent_preview_png_for_window(
                        &ev.thread_id.0,
                        Some(&cache_key),
                        &preview_path,
                        &label,
                        is_active_thread,
                    );
            }
            self.sync_cua_pip_overlays();
            return;
        }

        let is_active_thread = matches!(
            &self.home_view,
            HomeView::Thread(tid) if tid == &ev.thread_id.0
        );

        match &ev.payload {
            ThreadEventPayload::ToolStarted {
                tool_id,
                tool_name,
                summary,
                input,
                ..
            } => {
                let Some((kind, bare_raw)) = classify_automation_tool(tool_name) else {
                    return;
                };
                let bare_lower = bare_raw.to_ascii_lowercase();
                let bare = bare_lower.as_str();
                let run_id = ev.run_id.as_ref().map(|r| r.0.clone());
                match kind {
                    AutomationPreviewKind::Browser => {
                        if matches!(
                            bare,
                            "browser_check_url"
                                | "browser_list_tabs"
                                | "browser_tabs"
                                | "browser_close"
                                | "browser_close_tab"
                                | "browser_finalize_tabs"
                        ) {
                            return;
                        }
                        let explicit_tab_id = input
                            .as_ref()
                            .and_then(|v| {
                                v.get("tabId")
                                    .or_else(|| v.get("tab_id"))
                                    .and_then(serde_json::Value::as_str)
                            })
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        let reuse_tab = input
                            .as_ref()
                            .and_then(|v| v.get("reuseTab").and_then(serde_json::Value::as_bool))
                            .unwrap_or(true);
                        let existing_agent_tab = self
                            .cua_pip
                            .active_agent_browser_tab
                            .get(&ev.thread_id.0)
                            .cloned()
                            .or_else(|| {
                                self.cua_pip
                                    .windows
                                    .iter()
                                    .rev()
                                    .find(|w| {
                                        w.thread_id == ev.thread_id.0
                                            && w.kind == AutomationPreviewKind::Browser
                                            && w.browser_tab_id
                                                .as_deref()
                                                .is_some_and(|tid| !tid.starts_with("pending:"))
                                    })
                                    .and_then(|w| w.browser_tab_id.clone())
                            });
                        let tab_id = if let Some(tid) = explicit_tab_id {
                            tid
                        } else if bare == "browser_open"
                            && !reuse_tab
                            && existing_agent_tab.is_some()
                        {
                            format!("pending:{tool_id}")
                        } else {
                            existing_agent_tab
                                .unwrap_or_else(|| format!("workbench-browser-{}", ev.thread_id.0))
                        };
                        let url_hint = input
                            .as_ref()
                            .and_then(|v| v.get("url").and_then(serde_json::Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        let action_label = browser_tool_action_label(bare).to_owned();

                        if is_active_thread
                            && !tab_id.starts_with("pending:")
                            && !is_external_chrome_grant(&tab_id)
                        {
                            if self.is_workbench_focused_on_other_browser_tab(&tab_id) {
                                self.workbench.browser_pane.observe_agent_tab(
                                    &tab_id,
                                    Some(&ev.thread_id.0),
                                    url_hint.as_deref(),
                                );
                            } else {
                                self.workbench.browser_pane.attach_agent_tab(
                                    &tab_id,
                                    Some(&ev.thread_id.0),
                                    url_hint.as_deref(),
                                );
                            }
                        }

                        let (title, resolved_url) =
                            self.resolve_browser_tab_meta(&tab_id, url_hint.as_deref());

                        let (_win_id, evicted) = self.cua_pip.upsert_browser_window(
                            &ev.thread_id.0,
                            &tab_id,
                            run_id,
                            Some(tool_id.as_str()),
                            title,
                            resolved_url,
                            action_label,
                            false,
                        );
                        self.cleanup_evicted_previews(evicted);
                        self.sync_cua_pip_overlays();
                    }
                    AutomationPreviewKind::ComputerUse => {
                        if matches!(
                            bare,
                            "computer_windows"
                                | "computer_displays"
                                | "computer_permissions"
                                | "computer_list_granted_apps"
                        ) {
                            return;
                        }
                        let action_label = computer_tool_action_label(bare).to_owned();
                        let explicit_app = input
                            .as_ref()
                            .and_then(|v| {
                                v.get("app")
                                    .or_else(|| v.get("appName"))
                                    .or_else(|| v.get("title"))
                                    .and_then(serde_json::Value::as_str)
                            })
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit()))
                            .map(ToOwned::to_owned);
                        let explicit_window_id = input
                            .as_ref()
                            .and_then(|v| v.get("windowId").and_then(serde_json::Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        let fallback_label = explicit_app
                            .clone()
                            .or_else(|| {
                                summary
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                            })
                            .unwrap_or_else(|| {
                                self.workbench.computer_use_pane.display_capture_label()
                            });

                        let res = self.cua_pip.upsert_cua_window(
                            &ev.thread_id.0,
                            run_id,
                            Some(tool_id.as_str()),
                            explicit_app.as_deref(),
                            explicit_window_id.as_deref(),
                            &fallback_label,
                            action_label,
                            false,
                        );
                        if let Some((old_key, new_key)) = res.renamed_cache_key {
                            self.workbench
                                .computer_use_pane
                                .rename_window_preview(&old_key, &new_key);
                        }
                        self.cleanup_evicted_previews(res.evicted);
                        let _ = self.ensure_active_cua_live_stream_for_window(
                            &ev.thread_id.0,
                            &res.window_id,
                        );
                        self.sync_cua_pip_overlays();
                    }
                }
            }
            ThreadEventPayload::ToolCompleted {
                tool_id,
                tool_name,
                is_error,
                output,
                ..
            } => {
                let Some((kind, bare_raw)) = classify_automation_tool(tool_name) else {
                    return;
                };
                let bare_lower = bare_raw.to_ascii_lowercase();
                let bare = bare_lower.as_str();
                match kind {
                    AutomationPreviewKind::Browser => {
                        let parsed = output
                            .as_deref()
                            .and_then(pigcode_client::parse_leading_json);
                        if matches!(bare, "browser_close" | "browser_close_tab") {
                            if !*is_error
                                && let Some(closed_id) = parsed.as_ref().and_then(|v| {
                                    v.get("closed")
                                        .or_else(|| v.get("detached"))
                                        .or_else(|| v.get("tabId"))
                                        .or_else(|| v.get("tab_id"))
                                        .and_then(serde_json::Value::as_str)
                                })
                            {
                                let closed_id = closed_id.trim();
                                if !closed_id.is_empty() {
                                    self.cua_pip.remove_browser_tab(&ev.thread_id.0, closed_id);
                                    self.workbench.browser_pane.remove_tab_pixels(closed_id);
                                    self.sync_cua_pip_overlays();
                                }
                            }
                            return;
                        }
                        if bare == "browser_finalize_tabs" {
                            if !*is_error
                                && let Some(closed_list) = parsed
                                    .as_ref()
                                    .and_then(|v| v.get("closed"))
                                    .and_then(serde_json::Value::as_array)
                            {
                                let mut removed_any = false;
                                for item in closed_list {
                                    if let Some(tid) =
                                        item.as_str().map(str::trim).filter(|s| !s.is_empty())
                                    {
                                        removed_any |=
                                            self.cua_pip.remove_browser_tab(&ev.thread_id.0, tid);
                                        self.workbench.browser_pane.remove_tab_pixels(tid);
                                    }
                                }
                                if removed_any {
                                    self.sync_cua_pip_overlays();
                                }
                            }
                            return;
                        }
                        if matches!(
                            bare,
                            "browser_check_url" | "browser_list_tabs" | "browser_tabs"
                        ) {
                            return;
                        }
                        let out_tab_id = parsed
                            .as_ref()
                            .and_then(|v| {
                                v.get("tabId")
                                    .or_else(|| v.get("tab_id"))
                                    .and_then(serde_json::Value::as_str)
                            })
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let out_url = parsed
                            .as_ref()
                            .and_then(|v| v.get("url").and_then(serde_json::Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty());

                        if *is_error {
                            let pending_tab = format!("pending:{tool_id}");
                            let removed_pending = self
                                .cua_pip
                                .remove_browser_tab(&ev.thread_id.0, &pending_tab);
                            if !removed_pending
                                && let Some(win) = self.cua_pip.windows.iter_mut().rev().find(|w| {
                                    w.thread_id == ev.thread_id.0
                                        && w.kind == AutomationPreviewKind::Browser
                                        && (w.pending_call_id.as_deref() == Some(tool_id.as_str())
                                            || out_tab_id.is_some_and(|tid| {
                                                w.browser_tab_id.as_deref() == Some(tid)
                                            }))
                                })
                            {
                                win.pending_call_id = None;
                                win.action_label = "浏览器步骤出错".to_owned();
                            }
                            self.sync_cua_pip_overlays();
                        } else {
                            let pending_match_tab = self
                                .cua_pip
                                .windows
                                .iter()
                                .rev()
                                .find(|w| {
                                    w.thread_id == ev.thread_id.0
                                        && w.kind == AutomationPreviewKind::Browser
                                        && w.pending_call_id.as_deref() == Some(tool_id.as_str())
                                })
                                .and_then(|w| w.browser_tab_id.clone())
                                .filter(|tid| !tid.starts_with("pending:"));
                            let agent_tab = self
                                .cua_pip
                                .active_agent_browser_tab
                                .get(&ev.thread_id.0)
                                .cloned();
                            let tab_id = out_tab_id
                                .map(ToOwned::to_owned)
                                .or(pending_match_tab)
                                .or(agent_tab)
                                .unwrap_or_else(|| format!("workbench-browser-{}", ev.thread_id.0));

                            if is_active_thread && !is_external_chrome_grant(&tab_id) {
                                if self.is_workbench_focused_on_other_browser_tab(&tab_id) {
                                    self.workbench.browser_pane.observe_agent_tab(
                                        &tab_id,
                                        Some(&ev.thread_id.0),
                                        out_url,
                                    );
                                } else {
                                    self.workbench.browser_pane.attach_agent_tab(
                                        &tab_id,
                                        Some(&ev.thread_id.0),
                                        out_url,
                                    );
                                }
                            }
                            let (title, resolved_url) =
                                self.resolve_browser_tab_meta(&tab_id, out_url);
                            let (_win_id, evicted) = self.cua_pip.upsert_browser_window(
                                &ev.thread_id.0,
                                &tab_id,
                                ev.run_id.as_ref().map(|r| r.0.clone()),
                                Some(tool_id.as_str()),
                                title,
                                resolved_url,
                                "页面已更新".to_owned(),
                                true,
                            );
                            self.cleanup_evicted_previews(evicted);
                            self.sync_cua_pip_overlays();
                        }
                    }
                    AutomationPreviewKind::ComputerUse => {
                        if matches!(
                            bare,
                            "computer_windows"
                                | "computer_displays"
                                | "computer_permissions"
                                | "computer_list_granted_apps"
                        ) {
                            return;
                        }
                        let parsed = output
                            .as_deref()
                            .and_then(pigcode_client::parse_leading_json);
                        if *is_error {
                            if let Some(removed_key) = self
                                .cua_pip
                                .rollback_failed_cua_call(&ev.thread_id.0, Some(tool_id.as_str()))
                            {
                                self.workbench
                                    .computer_use_pane
                                    .remove_window_preview(&removed_key);
                            }
                            self.sync_cua_pip_overlays();
                        } else {
                            let detected_app = parsed.as_ref().and_then(|v| {
                                v.get("postState")
                                    .and_then(|ps| ps.get("frontmostApp"))
                                    .and_then(serde_json::Value::as_str)
                                    .or_else(|| {
                                        v.get("window")
                                            .and_then(|w| w.get("appName"))
                                            .and_then(serde_json::Value::as_str)
                                    })
                                    .or_else(|| {
                                        v.get("appName").and_then(serde_json::Value::as_str)
                                    })
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            });
                            let detected_bundle = parsed.as_ref().and_then(|v| {
                                v.get("window")
                                    .and_then(|w| w.get("identity"))
                                    .and_then(|id| {
                                        id.get("bundleId")
                                            .or_else(|| id.get("executable"))
                                            .and_then(serde_json::Value::as_str)
                                    })
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            });
                            let detected_wid = parsed.as_ref().and_then(|v| {
                                v.get("windowId")
                                    .or_else(|| v.get("window").and_then(|w| w.get("windowId")))
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                            });
                            let last_att_id = parsed.as_ref().and_then(extract_last_attachment_id);

                            let res = self.cua_pip.upsert_cua_window(
                                &ev.thread_id.0,
                                ev.run_id.as_ref().map(|r| r.0.clone()),
                                Some(tool_id.as_str()),
                                detected_app,
                                detected_wid,
                                "桌面控制",
                                "桌面画面已更新".to_owned(),
                                true,
                            );
                            if let Some((old_key, new_key)) = res.renamed_cache_key {
                                self.workbench
                                    .computer_use_pane
                                    .rename_window_preview(&old_key, &new_key);
                            }
                            self.cleanup_evicted_previews(res.evicted);

                            let (cache_key, label) = if let Some(win) =
                                self.cua_pip.window_mut(&ev.thread_id.0, &res.window_id)
                            {
                                if let Some(bundle) = detected_bundle {
                                    win.record_alias(bundle);
                                }
                                if let Some(ref att_id) = last_att_id {
                                    win.latest_attachment_id = Some(att_id.clone());
                                }
                                (win.preview_cache_key(), win.target_app.clone())
                            } else {
                                (
                                    format!("{}::{}", ev.thread_id.0, res.window_id),
                                    detected_app.unwrap_or("Agent 桌面画面").to_owned(),
                                )
                            };

                            let _ = self.ensure_active_cua_live_stream_for_window(
                                &ev.thread_id.0,
                                &res.window_id,
                            );

                            let live_active_with_frames = self
                                .workbench
                                .computer_use_pane
                                .is_streaming_preview(&cache_key)
                                && self
                                    .workbench
                                    .computer_use_pane
                                    .has_live_stream_frames(&cache_key);
                            if !live_active_with_frames {
                                if let Some(ref att_id) = last_att_id
                                    && let Some(bytes) = self.attachment_bytes.get(att_id).cloned()
                                {
                                    self.workbench
                                        .computer_use_pane
                                        .load_agent_preview_png_bytes_for_window(
                                            &ev.thread_id.0,
                                            &cache_key,
                                            bytes,
                                            &label,
                                            is_active_thread,
                                        );
                                }
                                let preview_path =
                                    pigcode_host::computer_use::live_cu_preview_png_path(
                                        &self.resolve_cu_profile_dir(),
                                        &ev.thread_id.0,
                                    );
                                self.workbench
                                    .computer_use_pane
                                    .load_agent_preview_png_for_window(
                                        &ev.thread_id.0,
                                        Some(&cache_key),
                                        &preview_path,
                                        &label,
                                        is_active_thread,
                                    );
                            }
                            self.sync_cua_pip_overlays();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn is_workbench_focused_on_other_browser_tab(&self, tab_id: &str) -> bool {
        if !self.workbench.open {
            return false;
        }
        let Some(active) = self.workbench.active_tab() else {
            return false;
        };
        if active.kind != WorkbenchTabKind::Browser {
            return false;
        }
        if let Some(wb_cef_id) = active.id.strip_prefix("tab:browser:") {
            wb_cef_id != tab_id
        } else {
            self.workbench.browser_pane.tab_id != tab_id
        }
    }

    fn resolve_browser_tab_meta(
        &self,
        tab_id: &str,
        url_hint: Option<&str>,
    ) -> (String, Option<String>) {
        let bp = &self.workbench.browser_pane;
        let entry = bp.tab_entry(tab_id);
        let raw_title = entry
            .map(|e| e.title.trim())
            .filter(|t| !t.is_empty() && *t != "内置浏览器" && *t != "Agent 浏览器")
            .or_else(|| {
                (bp.tab_id == tab_id)
                    .then(|| bp.title.trim())
                    .filter(|t| !t.is_empty() && *t != "内置浏览器" && *t != "Agent 浏览器")
            });
        let title = raw_title.unwrap_or("内置浏览器").to_owned();
        let resolved_url = url_hint
            .map(str::trim)
            .filter(|u| !u.is_empty() && *u != "about:blank")
            .map(ToOwned::to_owned)
            .or_else(|| {
                entry
                    .map(|e| e.url.trim())
                    .filter(|u| !u.is_empty() && *u != "about:blank")
                    .map(ToOwned::to_owned)
            })
            .or_else(|| {
                (bp.tab_id == tab_id)
                    .then(|| bp.url.trim())
                    .filter(|u| !u.is_empty() && *u != "about:blank")
                    .map(ToOwned::to_owned)
            });
        (title, resolved_url)
    }

    /// Attaches the lightweight click-through top-center CUA operation indicator overlay.
    pub fn attach_cua_indicator_overlay(
        &mut self,
        indicator: rune::OverlayHandle<crate::ui::cua_pip_overlay::CuaIndicatorOverlayState>,
    ) {
        self.cua_pip.indicator_excluded_window_number = None;
        if let Some(wn) = indicator.window_number() {
            let id = u64::from(wn);
            if !self
                .workbench
                .computer_use_pane
                .excluded_windows
                .contains_overlay(id)
            {
                self.workbench
                    .computer_use_pane
                    .excluded_windows
                    .add_overlay(id);
            }
            self.cua_pip.indicator_excluded_window_number = Some(wn);
        }
        self.cua_indicator_overlay = Some(indicator);
        self.sync_cua_pip_overlays();
    }

    /// Attaches the pre-registered standalone OS Computer Use preview overlay handles.
    pub fn set_cua_pip_window_overlays(
        &mut self,
        overlays: Vec<
            rune::OverlayHandle<crate::ui::cua_pip_window_overlay::CuaPipWindowOverlayState>,
        >,
    ) {
        self.cua_pip_overlays.set_overlays(overlays);
        self.cua_pip_overlays
            .register_created_window_numbers(&self.workbench.computer_use_pane.excluded_windows);
        self.sync_cua_pip_overlays();
    }

    /// Handles an interactive command forwarded from a standalone OS Computer Use preview overlay.
    pub fn handle_cua_pip_overlay_command(
        &mut self,
        cmd: crate::ui::cua_pip_window_overlay::CuaPipOverlayCommand,
    ) {
        use crate::ui::cua_pip_window_overlay::CuaPipOverlayCommand;
        match cmd {
            CuaPipOverlayCommand::Action {
                thread_id,
                window_id,
                action,
            } => {
                self.handle_cua_pip_action(&thread_id, &window_id, action);
            }
            CuaPipOverlayCommand::ResetPosition {
                thread_id,
                window_id,
            } => {
                self.cua_pip.reset_position(&thread_id, &window_id);
                self.sync_cua_pip_overlays();
            }
            CuaPipOverlayCommand::PresentedOrigin {
                thread_id,
                window_id,
                placement_epoch,
                origin,
            } => {
                self.cua_pip_overlays.record_presented_origin(
                    &thread_id,
                    &window_id,
                    placement_epoch,
                    origin,
                );
            }
        }
    }

    /// Returns the currently focused active thread ID eligible to display standalone OS Computer
    /// Use preview overlays (100% ZCode `cuaPipFocusRouter` semantics: returns `None` whenever
    /// Pigcode's main window is blurred, on Settings/Usage/NewThread/Schedules, or no thread is
    /// selected).
    #[must_use]
    pub fn effective_cua_pip_focus_thread(&self) -> Option<&str> {
        if !self.window_focused {
            return None;
        }
        if self.nav == PrimaryNav::Bots && self.bots.selected_channel.is_none() {
            return self
                .bots
                .active_side_thread_id
                .as_ref()
                .or_else(|| self.selected_bot_summary()?.home_thread_id.as_ref())
                .map(|id| id.0.as_str());
        }
        if self.nav != PrimaryNav::Home {
            return None;
        }
        match &self.home_view {
            HomeView::Thread(tid) => Some(tid.as_str()),
            _ => None,
        }
    }

    /// Attaches the pre-registered compact click-through Ghost Cursor overlay handles.
    pub fn set_ghost_cursor_overlays(
        &mut self,
        overlays: Vec<
            rune::OverlayHandle<crate::ui::cua_ghost_cursor_overlay::GhostCursorOverlayState>,
        >,
    ) {
        self.ghost_cursors.set_overlays(overlays);
        self.ghost_cursors
            .register_created_window_numbers(&self.workbench.computer_use_pane.excluded_windows);
    }

    /// Toggles the Computer Use emergency kill-switch, immediately hiding all ghost cursors and
    /// tearing down active live preview streams when tripped.
    pub fn toggle_cua_kill_switch(&mut self) {
        self.workbench.computer_use_pane.trip_or_reset_kill_switch();
        if self.workbench.computer_use_pane.kill_switch_tripped() {
            self.ghost_cursors.hide_all();
            self.workbench.computer_use_pane.stop_all_live_streams();
        } else {
            self.resume_active_thread_cua_live_streams();
        }
        self.sync_cua_pip_overlays();
    }

    fn active_cua_stream_thread_id(&self) -> Option<&str> {
        if self.workbench.computer_use_pane.kill_switch_tripped() {
            return None;
        }
        self.effective_cua_pip_focus_thread()
    }

    fn ensure_active_cua_live_stream_for_window(
        &mut self,
        thread_id: &str,
        pip_window_id: &str,
    ) -> bool {
        if self.active_cua_stream_thread_id() != Some(thread_id) {
            return false;
        }
        let Some(win) = self.cua_pip.window(thread_id, pip_window_id) else {
            return false;
        };
        if win.kind != crate::state::AutomationPreviewKind::ComputerUse
            || !win.active
            || !win.should_show()
            || win.minimized
        {
            return false;
        }
        let Some(wid) = win
            .target_window_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        let cache_key = win.preview_cache_key();
        let label = win.target_app.clone();
        let wid_owned = wid.to_owned();

        // When switching target apps mid-turn on the same thread, stop sibling app streams first.
        self.workbench
            .computer_use_pane
            .stop_live_streams_for_thread_except(thread_id, &cache_key);

        if self
            .workbench
            .computer_use_pane
            .ensure_live_stream_for_window(thread_id, &cache_key, &wid_owned, &label)
        {
            self.last_cua_live_stream_thread = Some(thread_id.to_owned());
            true
        } else {
            false
        }
    }

    fn resume_active_thread_cua_live_streams(&mut self) {
        let Some(active_tid) = self.active_cua_stream_thread_id().map(ToOwned::to_owned) else {
            return;
        };
        let target_ids: Vec<String> = self
            .cua_pip
            .windows
            .iter()
            .filter(|w| {
                w.kind == crate::state::AutomationPreviewKind::ComputerUse
                    && w.thread_id == active_tid
                    && w.active
                    && w.should_show()
                    && !w.minimized
                    && w.target_window_id
                        .as_deref()
                        .is_some_and(|wid| !wid.trim().is_empty())
            })
            .map(|w| w.id.clone())
            .collect();
        for pip_window_id in target_ids {
            let _ = self.ensure_active_cua_live_stream_for_window(&active_tid, &pip_window_id);
        }
    }

    /// Reconciles active CUA live preview streams whenever the visible thread or top-level nav
    /// changes: stops inactive threads' streams and resumes visible active cards on the current
    /// thread without retry loops when streaming is unsupported.
    pub fn sync_cua_live_streams_for_active_view(&mut self) {
        let current = self.active_cua_stream_thread_id().map(ToOwned::to_owned);
        if current == self.last_cua_live_stream_thread {
            if current.is_none()
                && (self.workbench.computer_use_pane.active_live_stream_count() > 0
                    || self
                        .workbench
                        .computer_use_pane
                        .has_in_flight_live_stream_starts())
            {
                self.workbench.computer_use_pane.stop_all_live_streams();
            }
            return;
        }
        self.last_cua_live_stream_thread = current.clone();
        match current.as_deref() {
            Some(active_tid) => {
                self.workbench
                    .computer_use_pane
                    .stop_live_streams_except_thread(active_tid);
                self.resume_active_thread_cua_live_streams();
            }
            None => {
                self.workbench.computer_use_pane.stop_all_live_streams();
            }
        }
    }

    /// Drains transient Computer Use visual telemetry (`CuaVisualEventBus`), drives the
    /// multi-session Ghost Cursor overlay pool, and manages per-window live preview streams.
    #[allow(dead_code)]
    pub fn poll_cua_visual_telemetry(
        &mut self,
    ) -> crate::ui::cua_ghost_cursor_overlay::GhostTickStatus {
        self.poll_cua_visual_telemetry_at(Instant::now()).0
    }

    /// Same as [`Self::poll_cua_visual_telemetry`], also reporting whether main-window UI state
    /// (`cua_pip` or live preview `Pixels`) changed on this tick.
    pub fn poll_cua_visual_telemetry_with_change(
        &mut self,
    ) -> (crate::ui::cua_ghost_cursor_overlay::GhostTickStatus, bool) {
        self.poll_cua_visual_telemetry_at(Instant::now())
    }

    /// Deterministic time-parameterized telemetry tick for production and tests.
    pub fn poll_cua_visual_telemetry_at(
        &mut self,
        now: Instant,
    ) -> (crate::ui::cua_ghost_cursor_overlay::GhostTickStatus, bool) {
        use pigcode_computer_use::{CuaVisualEvent, normalize_visual_thread_id};

        let reduce_motion = matches!(
            self.appearance.reduce_motion,
            crate::ui::theme::MotionPref::On
        );
        self.ghost_cursors.set_reduce_motion(reduce_motion);

        let drained = self.cua_visual_bus.drain();
        let mut last_terminal_idx: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for (idx, ev) in drained.iter().enumerate() {
            if matches!(
                ev,
                CuaVisualEvent::TurnEnded { .. } | CuaVisualEvent::SessionClosed { .. }
            ) {
                last_terminal_idx.insert(normalize_visual_thread_id(ev.thread_id()), idx);
            }
        }

        let mut ui_changed = false;
        let mut live_stream_started = false;

        for (idx, ev) in drained.into_iter().enumerate() {
            match &ev {
                CuaVisualEvent::TargetBound {
                    thread_id,
                    window_id,
                    app_name,
                    ..
                } => {
                    let tid = normalize_visual_thread_id(thread_id);
                    let superseded_in_batch = last_terminal_idx
                        .get(&tid)
                        .is_some_and(|&term_idx| term_idx > idx);
                    let thread_known_finished_in_store =
                        self.store.thread(&ThreadId(tid.clone())).is_some_and(|th| {
                            matches!(
                                th.status,
                                pigcode_protocol::ThreadStatus::Completed
                                    | pigcode_protocol::ThreadStatus::Failed
                                    | pigcode_protocol::ThreadStatus::Interrupted
                                    | pigcode_protocol::ThreadStatus::Idle
                            )
                        });
                    let cua_pip_already_finished = {
                        let mut any_cua = false;
                        let mut any_active = false;
                        let mut any_completed = false;
                        for w in &self.cua_pip.windows {
                            if w.thread_id == tid
                                && w.kind == crate::state::AutomationPreviewKind::ComputerUse
                            {
                                any_cua = true;
                                any_active |= w.active;
                                any_completed |= w.completed;
                            }
                        }
                        any_cua && !any_active && any_completed
                    };
                    let skip_cua_pip = self.ghost_cursors.is_session_closed(&tid)
                        || superseded_in_batch
                        || (cua_pip_already_finished && thread_known_finished_in_store);

                    if !skip_cua_pip {
                        let existing_run_id = self
                            .cua_pip
                            .windows
                            .iter()
                            .rev()
                            .find(|w| {
                                w.thread_id == tid
                                    && w.kind == crate::state::AutomationPreviewKind::ComputerUse
                            })
                            .and_then(|w| w.run_id.clone());
                        let clean_app = app_name.trim();
                        let action_label = if clean_app.is_empty() {
                            "正在操控桌面".to_owned()
                        } else {
                            format!("正在操控「{clean_app}」")
                        };
                        let res = self.cua_pip.upsert_cua_window(
                            &tid,
                            existing_run_id,
                            None,
                            (!clean_app.is_empty()).then_some(clean_app),
                            window_id.as_deref(),
                            "桌面控制",
                            action_label,
                            false,
                        );
                        if let Some((old_key, new_key)) = res.renamed_cache_key {
                            self.workbench
                                .computer_use_pane
                                .rename_window_preview(&old_key, &new_key);
                        }
                        self.cleanup_evicted_previews(res.evicted);
                        ui_changed = true;

                        if self.ensure_active_cua_live_stream_for_window(&tid, &res.window_id) {
                            live_stream_started = true;
                        }
                    }
                }
                CuaVisualEvent::TurnEnded { thread_id } => {
                    let tid = normalize_visual_thread_id(thread_id);
                    self.workbench
                        .computer_use_pane
                        .stop_live_streams_for_thread(&tid);
                    if !thread_id.is_empty() && tid != *thread_id {
                        self.workbench
                            .computer_use_pane
                            .stop_live_streams_for_thread(thread_id);
                    }
                    if self.cua_pip.deactivate_cua_windows_for_thread(&tid) {
                        ui_changed = true;
                    }
                    if !thread_id.is_empty()
                        && tid != *thread_id
                        && self.cua_pip.deactivate_cua_windows_for_thread(thread_id)
                    {
                        ui_changed = true;
                    }
                }
                CuaVisualEvent::SessionClosed { thread_id } => {
                    let tid = normalize_visual_thread_id(thread_id);
                    self.workbench
                        .computer_use_pane
                        .stop_live_streams_for_thread(&tid);
                    if !thread_id.is_empty() && tid != *thread_id {
                        self.workbench
                            .computer_use_pane
                            .stop_live_streams_for_thread(thread_id);
                    }
                    for key in self.cua_pip.remove_cua_windows_for_thread(&tid) {
                        self.workbench.computer_use_pane.remove_window_preview(&key);
                        ui_changed = true;
                    }
                    if !thread_id.is_empty() && tid != *thread_id {
                        for key in self.cua_pip.remove_cua_windows_for_thread(thread_id) {
                            self.workbench.computer_use_pane.remove_window_preview(&key);
                            ui_changed = true;
                        }
                    }
                }
                _ => {}
            }
            self.ghost_cursors.handle_event(ev);
        }

        if self.workbench.computer_use_pane.kill_switch_tripped() {
            self.ghost_cursors.hide_all();
            self.workbench.computer_use_pane.stop_all_live_streams();
        }

        if live_stream_started {
            ui_changed |= self.workbench.computer_use_pane.poll_updates();
        }
        if ui_changed {
            self.sync_cua_pip_overlays();
        }

        let backend = Arc::clone(self.workbench.computer_use_pane.backend());
        let status = self.ghost_cursors.tick(now, &backend);
        self.ghost_cursors
            .register_created_window_numbers(&self.workbench.computer_use_pane.excluded_windows);
        (status, ui_changed)
    }

    /// Handles an interactive user command targeting one specific in-app floating preview window.
    pub fn handle_cua_pip_action(
        &mut self,
        thread_id: &str,
        window_id: &str,
        action: crate::ui::cua_pip_overlay::CuaPipAction,
    ) {
        use crate::state::AutomationPreviewKind;
        use crate::ui::cua_pip_overlay::CuaPipAction;

        let Some(win_snapshot) = self.cua_pip.window(thread_id, window_id).cloned() else {
            return;
        };
        match action {
            CuaPipAction::BringToFront => {
                // Only reorder floating preview z-order — never call `switch_webpage_tab` here,
                // which would mutate Workbench state and send `SetVisibility(false)` to the
                // Agent's currently active CEF tab.
                self.cua_pip.bring_to_front(thread_id, window_id);
                if win_snapshot.kind == AutomationPreviewKind::ComputerUse {
                    self.cua_pip_overlays.request_promote(thread_id, window_id);
                    self.sync_cua_pip_overlays();
                }
            }
            CuaPipAction::FocusTargetApp => {
                self.cua_pip.bring_to_front(thread_id, window_id);
                if win_snapshot.kind == AutomationPreviewKind::Browser {
                    self.open_browser_from_in_app_pip(&win_snapshot);
                } else {
                    self.cua_pip_overlays.request_promote(thread_id, window_id);
                    let is_placeholder = |s: &str| {
                        s.is_empty() || s == "桌面控制" || s == "桌面画面" || s == "Agent 桌面画面"
                    };
                    let app = {
                        let primary = win_snapshot.target_app.trim();
                        if !is_placeholder(primary) {
                            Some(primary.to_owned())
                        } else {
                            self.workbench
                                .computer_use_pane
                                .window_preview(&win_snapshot.preview_cache_key())
                                .map(|wp| wp.label.trim())
                                .filter(|lbl| !is_placeholder(lbl))
                                .map(ToOwned::to_owned)
                        }
                    };
                    if let Some(app) = app {
                        self.workbench.computer_use_pane.focus_target_app(&app);
                    } else if let Some(cb) = &self.focus_window_cb {
                        cb();
                    }
                    self.sync_cua_pip_overlays();
                }
            }
            CuaPipAction::OpenInWorkbench => {
                self.cua_pip.bring_to_front(thread_id, window_id);
                if win_snapshot.kind == AutomationPreviewKind::Browser {
                    self.open_browser_from_in_app_pip(&win_snapshot);
                }
            }
            CuaPipAction::TakeOverBrowser => {
                self.cua_pip.bring_to_front(thread_id, window_id);
                self.open_browser_from_in_app_pip(&win_snapshot);
                self.current_workbench_mut().browser_pane.take_over();
            }
            CuaPipAction::ReturnBrowser => {
                self.cua_pip.bring_to_front(thread_id, window_id);
                if let Some(ref tab_id) = win_snapshot.browser_tab_id
                    && !tab_id.starts_with("pending:")
                {
                    self.current_workbench_mut()
                        .browser_pane
                        .return_control_for(tab_id);
                } else {
                    self.current_workbench_mut().browser_pane.return_control();
                }
            }
            CuaPipAction::ToggleKillSwitch => {
                self.toggle_cua_kill_switch();
            }
            CuaPipAction::ToggleMinimized => {
                self.cua_pip.toggle_minimized(thread_id, window_id);
                if let Some(win) = self.cua_pip.window(thread_id, window_id).cloned()
                    && win.kind == AutomationPreviewKind::ComputerUse
                {
                    let cache_key = win.preview_cache_key();
                    if win.minimized {
                        self.workbench
                            .computer_use_pane
                            .stop_live_stream_for_window(&cache_key);
                    } else {
                        self.workbench
                            .computer_use_pane
                            .clear_live_stream_backoff(&cache_key);
                        let _ = self.ensure_active_cua_live_stream_for_window(thread_id, window_id);
                    }
                }
                self.sync_cua_pip_overlays();
            }
            CuaPipAction::Dismiss => {
                if win_snapshot.kind == AutomationPreviewKind::ComputerUse {
                    self.workbench
                        .computer_use_pane
                        .stop_live_stream_for_window(&win_snapshot.preview_cache_key());
                }
                self.cua_pip.dismiss_window(thread_id, window_id);
                self.sync_cua_pip_overlays();
            }
        }
    }

    fn open_browser_from_in_app_pip(&mut self, win: &crate::state::FloatingPreviewWindow) {
        let tab_id = win
            .browser_tab_id
            .clone()
            .filter(|s| !s.trim().is_empty() && !s.starts_with("pending:"));
        let url_hint = win.browser_url.clone().filter(|u| u.starts_with("http"));
        if let Some(tab_id) = tab_id
            && !is_external_chrome_grant(&tab_id)
        {
            self.open_workbench_browser_tab(&tab_id, Some(&win.thread_id), url_hint.as_deref());
        } else {
            self.open_workbench_browser(url_hint.as_deref());
        }
    }

    /// Synchronizes live Browser tab metadata across all stacked preview windows, refreshes the
    /// active Computer Use window's Host-persisted preview PNG, and updates the global top-center
    /// CUA safety indicator.
    pub fn sync_cua_pip_overlays(&mut self) {
        use crate::state::AutomationPreviewKind;

        self.sync_cua_live_streams_for_active_view();

        // 1. Keep every stacked Browser preview window's title & URL synchronized with CEF tabs.
        let bp = &self.workbench.browser_pane;
        for win in &mut self.cua_pip.windows {
            if win.kind != AutomationPreviewKind::Browser || !win.should_show() {
                continue;
            }
            let Some(tab_id) = win.browser_tab_id.as_deref() else {
                continue;
            };
            if tab_id.starts_with("pending:") {
                continue;
            }
            if let Some(entry) = bp.tab_entry(tab_id) {
                let t = entry.title.trim();
                if !t.is_empty() && t != "内置浏览器" && t != "Agent 浏览器" {
                    win.target_app = t.to_owned();
                }
                let u = entry.url.trim();
                if !u.is_empty() && u != "about:blank" {
                    win.browser_url = Some(u.to_owned());
                }
            } else if bp.tab_id == tab_id {
                let t = bp.title.trim();
                if !t.is_empty() && t != "内置浏览器" && t != "Agent 浏览器" {
                    win.target_app = t.to_owned();
                }
                let u = bp.url.trim();
                if !u.is_empty() && u != "about:blank" {
                    win.browser_url = Some(u.to_owned());
                }
            }
        }

        // 2. Keep polling Host-persisted redacted PNG into the Agent's active CUA window (never
        //    redirected by the user bringing another app's floating card to the front).
        let active_tid = match &self.home_view {
            HomeView::Thread(tid) => Some(tid.as_str()),
            _ => None,
        };
        let polling_cua = self
            .cua_pip
            .active_cua_window_for_polling(active_tid)
            .map(|w| {
                (
                    w.thread_id.clone(),
                    w.preview_cache_key(),
                    w.target_app.clone(),
                )
            });
        if let Some((ref tid, ref cache_key, ref target_app)) = polling_cua
            && !(self
                .workbench
                .computer_use_pane
                .is_streaming_preview(cache_key)
                && self
                    .workbench
                    .computer_use_pane
                    .has_live_stream_frames(cache_key))
        {
            let label = if target_app.trim().is_empty() {
                "桌面控制".to_owned()
            } else {
                target_app.clone()
            };
            let preview_path = pigcode_host::computer_use::live_cu_preview_png_path(
                &self.resolve_cu_profile_dir(),
                tid,
            );
            let _ = self
                .workbench
                .computer_use_pane
                .load_agent_preview_png_for_window(
                    tid,
                    Some(cache_key),
                    &preview_path,
                    &label,
                    true,
                );
        }

        // 3. Synchronize standalone OS Computer Use preview overlay windows strictly bound to the
        //    currently focused active session (hidden on thread switch, non-thread pages, or blur).
        let tripped = self.workbench.computer_use_pane.kill_switch.is_tripped();
        let dark = self.theme_mode == ThemeMode::Dark;
        let focused_thread_id = self.effective_cua_pip_focus_thread().map(ToOwned::to_owned);
        let sync_ctx = crate::ui::cua_pip_window_overlay::CuaPipSyncContext {
            focused_thread_id: focused_thread_id.as_deref(),
            dark,
            accent: self.accent,
            tripped,
            cu_pane: &self.workbench.computer_use_pane,
        };
        self.cua_pip_overlays
            .sync(&sync_ctx, &mut self.cua_pip.windows);

        // 4. Synchronize the lightweight OS-level click-through top-center CUA safety indicator.
        let active_cua = self
            .cua_pip
            .active_cua_indicator_window()
            .map(|w| (w.target_app.clone(), w.action_label.clone()));
        let show_ind = self.cua_pip.should_show_indicator(tripped);
        let (target_app, action_label) = match active_cua {
            Some((app, act)) => (
                if app.trim().is_empty() {
                    self.workbench.computer_use_pane.display_capture_label()
                } else {
                    app
                },
                act,
            ),
            None => (
                self.workbench.computer_use_pane.display_capture_label(),
                String::new(),
            ),
        };

        let sig = format!("{dark}|{target_app}|{action_label}");
        let state_dirty = self.cua_pip.last_pushed_sig != sig;

        if let Some(ind) = &self.cua_indicator_overlay {
            if let Some(wn) = ind.window_number()
                && self.cua_pip.indicator_excluded_window_number != Some(wn)
            {
                let id = u64::from(wn);
                if !self
                    .workbench
                    .computer_use_pane
                    .excluded_windows
                    .contains_overlay(id)
                {
                    self.workbench
                        .computer_use_pane
                        .excluded_windows
                        .add_overlay(id);
                }
                self.cua_pip.indicator_excluded_window_number = Some(wn);
            }
            if state_dirty {
                let target_clone = target_app;
                let action_clone = action_label;
                ind.update(move |st, _tx| {
                    st.dark = dark;
                    st.target_app = target_clone;
                    st.action_label = action_clone;
                });
            }
            if show_ind != self.cua_pip.last_pushed_indicator {
                if show_ind {
                    ind.show();
                } else {
                    ind.hide();
                }
                self.cua_pip.last_pushed_indicator = show_ind;
            }
        }

        if state_dirty {
            self.cua_pip.last_pushed_sig = sig;
        }
    }

    /// Loads `<profileDir>/computer-use.json` and `<profileDir>/browser-settings.json` into Settings UI state,
    /// and refreshes cached runtime probes (never polled synchronously during `view()`).
    pub fn load_computer_use_settings_from_disk(&mut self) {
        let cef_probe = pigcode_browser_engine::probe_cef_runtime();
        self.settings.cef_runtime_ready = pigcode_browser_engine::discover_cef_sidecar_executable()
            .is_some()
            && cef_probe.cef_feature_compiled;
        self.settings.local_chrome_devtools_ready =
            pigcode_host::computer_use::has_local_chrome_devtools_port();

        let dir = self.resolve_cu_profile_dir();
        let path = dir.join("computer-use.json");
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(cfg) = serde_json::from_str::<pigcode_computer_use::ComputerUseConfig>(&raw)
        {
            self.settings
                .cu_hotkey_edit
                .replace_text(&cfg.kill_switch_hotkey);
            self.workbench
                .computer_use_pane
                .kill_switch
                .set_hotkey(&cfg.kill_switch_hotkey);
            self.settings.cu_config = cfg;
        }
        let browser_path = dir.join("browser-settings.json");
        if let Ok(raw) = std::fs::read_to_string(&browser_path)
            && let Ok(prefs) = serde_json::from_str::<BrowserSettingsDisk>(&raw)
        {
            self.settings.browser_route_agent_to_builtin = prefs.route_agent_to_builtin;
            self.settings.browser_html_click_opens_browser = prefs.html_click_opens_browser;
            self.settings.browser_ignore_certificate_errors = prefs.ignore_certificate_errors;
            self.workbench.browser_pane.ignore_certificate_errors = prefs.ignore_certificate_errors;
            self.settings
                .browser_managed_binary_edit
                .replace_text(&prefs.managed_chrome_binary);
            self.settings
                .browser_remote_cdp_edit
                .replace_text(&prefs.remote_cdp_url);
            let trimmed_home = prefs.default_homepage.trim();
            if !trimmed_home.is_empty() {
                self.settings
                    .browser_homepage_edit
                    .replace_text(trimmed_home);
                self.workbench.browser_pane.default_homepage =
                    crate::ui::workbench::normalize_browser_url(trimmed_home);
            }
            if self.workbench.browser_pane.shared_profile != prefs.shared_profile {
                self.workbench.browser_pane.shared_profile = prefs.shared_profile;
            }
        }
        self.settings.browser_site_permissions =
            pigcode_browser_engine::BrowserSitePermissionsStore::load(&dir);
    }

    pub fn save_browser_settings_to_disk(&mut self) -> Result<(), String> {
        use std::io::Write as _;
        let remote = self.settings.browser_remote_cdp_edit.text.trim();
        if !remote.is_empty() {
            pigcode_browser_engine::profile::remote_cdp_endpoint(remote)?;
        }
        let binary = self.settings.browser_managed_binary_edit.text.trim();
        if !binary.is_empty()
            && !(std::path::Path::new(binary).is_absolute()
                && std::path::Path::new(binary).is_file())
        {
            return Err("请选择宿主上 Chrome 可执行文件的绝对路径".into());
        }
        let homepage_raw = self.settings.browser_homepage_edit.text.trim().to_owned();
        let next_homepage = if homepage_raw.is_empty() {
            "https://www.baidu.com".to_owned()
        } else {
            crate::ui::workbench::normalize_browser_url(&homepage_raw)
        };
        let dir = self.resolve_cu_profile_dir();
        let prefs = BrowserSettingsDisk {
            route_agent_to_builtin: self.settings.browser_route_agent_to_builtin,
            default_homepage: homepage_raw,
            shared_profile: self.workbench.browser_pane.shared_profile,
            html_click_opens_browser: self.settings.browser_html_click_opens_browser,
            ignore_certificate_errors: self.settings.browser_ignore_certificate_errors,
            managed_chrome_binary: binary.to_owned(),
            remote_cdp_url: remote.to_owned(),
        };
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(&prefs).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.persist(dir.join("browser-settings.json"))
            .map_err(|e| format!("保存浏览器连接设置失败：{e}"))?;
        self.workbench.browser_pane.default_homepage = next_homepage;
        self.workbench.browser_pane.ignore_certificate_errors =
            self.settings.browser_ignore_certificate_errors;
        Ok(())
    }

    fn resolve_cu_profile_dir(&self) -> std::path::PathBuf {
        if let Some(dir) = &self.local_profile_dir {
            return dir.clone();
        }
        pigcode_host::HostConfig::resolve(None)
            .unwrap_or_else(|_| pigcode_host::HostConfig::local_default())
            .profile_dir
    }

    /// Clears built-in CEF HTTP / Code / GPU / ServiceWorker caches while keeping Cookies and logins.
    pub fn clear_builtin_browser_cache(&mut self) {
        let cache_root = self.resolve_cu_profile_dir().join("browser-cache");
        let subdirs = [
            "Cache",
            "Code Cache",
            "GPUCache",
            "GrShaderCache",
            "GraphiteDawnCache",
            "DawnGraphiteCache",
            "DawnWebGPUCache",
            "ShaderCache",
            "Default/Cache",
            "Default/Code Cache",
            "Default/GPUCache",
            "Default/Service Worker/CacheStorage",
        ];
        let mut removed = 0usize;
        for rel in subdirs {
            let p = cache_root.join(rel);
            if p.exists() && std::fs::remove_dir_all(&p).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            self.show_toast("已清除内置浏览器缓存（已保留登录态与 Cookie）");
        } else {
            self.show_toast("内置浏览器暂无可清除的缓存");
        }
    }

    /// Imports Chrome login state (Cookies + LocalStorage) asynchronously into Pigcode's
    /// persistent built-in CEF browser profile without blocking the UI thread.
    pub fn start_chrome_login_import(&mut self) {
        if self.settings.browser_chrome_import_in_progress {
            return;
        }
        self.settings.browser_chrome_import_in_progress = true;
        self.settings.browser_chrome_import_status = None;
        let profile_dir = self.resolve_cu_profile_dir();
        let ignore_cert = self.settings.browser_ignore_certificate_errors;
        let results = Arc::clone(&self.pending_chrome_import_results);
        let wake = self.wake_cb.clone();
        let spawned = std::thread::Builder::new()
            .name("pigcode-chrome-import".to_owned())
            .spawn(move || {
                let outcome = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt
                        .block_on(pigcode_browser_engine::import_chrome_login_state(
                            &profile_dir,
                            ignore_cert,
                        ))
                        .map_err(|err| err.to_string()),
                    Err(err) => Err(format!("Chrome 浏览器数据导入失败：{err}")),
                };
                results
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push_back(outcome);
                if let Some(cb) = wake {
                    cb();
                }
            });
        if let Err(err) = spawned {
            self.settings.browser_chrome_import_in_progress = false;
            self.show_toast(format!("启动 Chrome 登录状态导入线程失败：{err}"));
        }
    }

    /// Opens a workspace-relative `.html`/`.htm` file in the built-in browser via Pigcode's
    /// token-gated loopback workspace preview server so relative assets and CEF `SitePolicy`
    /// both work seamlessly.
    pub fn open_local_html_in_builtin_browser(&mut self, rel_path: &str) {
        let root = self.current_workbench().files.root.clone();
        if root.as_os_str().is_empty() {
            return;
        }
        if !self.local_html_previews.contains_key(&root) {
            match crate::local_html_preview::LocalHtmlPreviewServer::start(&root) {
                Ok(server) => {
                    self.local_html_previews.insert(root.clone(), server);
                }
                Err(err) => {
                    self.show_toast(err);
                    self.current_workbench_mut().files.select_file(rel_path);
                    return;
                }
            }
        }
        let preview_url =
            match self.local_html_previews[&root].url_for_workspace_file(&root, rel_path) {
                Ok(url) => url,
                Err(err) => {
                    self.show_toast(err);
                    self.current_workbench_mut().files.select_file(rel_path);
                    return;
                }
            };
        self.open_workbench_browser(Some(&preview_url));
        let short_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
        if let Some(tab) = self
            .current_workbench_mut()
            .tabs
            .iter_mut()
            .find(|tab| tab.kind == WorkbenchTabKind::Browser)
        {
            tab.title = short_name.to_owned();
        }
    }

    /// Returns `true` when the currently active thread / workspace belongs to a remote host.
    #[must_use]
    pub fn is_active_workspace_remote(&self) -> bool {
        let host_id = self
            .active_thread()
            .and_then(|th| self.project_by_id(&th.project_id))
            .map(|p| p.host_id.as_str())
            .or_else(|| {
                self.selected_project_id
                    .as_deref()
                    .and_then(|pid| self.project_by_id(pid))
                    .map(|p| p.host_id.as_str())
            })
            .unwrap_or(self.selected_host_id.as_str());
        self.host_meta(host_id).is_some_and(|h| !h.is_local)
    }

    /// Gracefully disconnects the built-in CEF browser and wipes all cached profile data (Cookies,
    /// site storage, history, caches, and silent downloads) asynchronously off the UI thread so
    /// waiting for CEF file locks never freezes the UI frame loop.
    pub fn clear_all_builtin_browser_data(&mut self) {
        self.settings.browser_clear_all_confirm_open = false;
        self.settings.browser_chrome_import_status = None;
        self.workbench.browser_pane.disconnect_sidecar();
        let profile_dir = self.resolve_cu_profile_dir();
        let toasts = Arc::clone(&self.pending_background_toasts);
        let wake = self.wake_cb.clone();
        self.show_toast("正在后台清除内置浏览器数据…");
        let spawned = std::thread::Builder::new()
            .name("pigcode-browser-wipe".to_owned())
            .spawn(move || {
                let socket_path = pigcode_browser_engine::default_sidecar_socket_path(&profile_dir);
                for _ in 0..10 {
                    if !socket_path.exists() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(60));
                }
                let cache_root = profile_dir.join("browser-cache");
                let downloads_root = profile_dir
                    .join("run")
                    .join("browser-frames")
                    .join("downloads");
                let mut cleared_any = false;
                let mut errors: Vec<String> = Vec::new();
                for (label, target) in [
                    ("浏览器缓存与站点数据", cache_root),
                    ("下载目录", downloads_root),
                ] {
                    if !target.exists() {
                        continue;
                    }
                    let mut last_err = None;
                    for attempt in 0..5 {
                        match std::fs::remove_dir_all(&target) {
                            Ok(()) => {
                                cleared_any = true;
                                last_err = None;
                                break;
                            }
                            Err(err) => {
                                last_err = Some(err);
                                if attempt < 4 {
                                    std::thread::sleep(Duration::from_millis(80));
                                }
                            }
                        }
                    }
                    if let Some(err) = last_err {
                        errors.push(format!("{label}（{err}）"));
                    }
                }
                let msg = if !errors.is_empty() {
                    format!(
                        "部分浏览器数据未能清除，请关闭占用进程后重试：{}",
                        errors.join("；")
                    )
                } else if cleared_any {
                    "已清除全部内置浏览器数据（Cookie、站点数据与缓存）".to_owned()
                } else {
                    "内置浏览器暂无本地数据可清除".to_owned()
                };
                toasts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push_back(msg);
                if let Some(cb) = wake {
                    cb();
                }
            });
        if let Err(err) = spawned {
            self.show_toast(format!("启动后台清理线程失败：{err}"));
        }
    }

    /// Group-aware toggle for deduplicated MCP rows: turning OFF disables every currently enabled
    /// duplicate in the same-name group so the server never silently falls back to a secondary copy;
    /// turning ON enables the primary entry.
    pub fn toggle_mcp_group(&mut self, primary_id: &str, group_ids: &[String], enabled: bool) {
        if enabled {
            self.toggle_mcp_server(primary_id, true);
            return;
        }
        let mut to_disable: Vec<String> = self
            .settings
            .mcp_servers
            .iter()
            .filter(|s| s.enabled && group_ids.iter().any(|gid| gid == &s.id))
            .map(|s| s.id.clone())
            .collect();
        if to_disable.is_empty() {
            to_disable.push(primary_id.to_owned());
        }
        for id in to_disable {
            self.toggle_mcp_server(&id, false);
        }
    }

    pub fn request_mcp_delete(&mut self, id: &str) {
        if let Some(server) = self
            .settings
            .mcp_servers
            .iter()
            .find(|entry| entry.id == id && matches!(entry.source, McpServerSource::Managed {}))
        {
            self.settings.mcp_modal = Some(McpModal::ConfirmDelete {
                id: server.id.clone(),
                name: server.name.clone(),
                host_id: self.settings.active_host_id.clone(),
            });
        }
    }

    pub fn confirm_mcp_delete(&mut self) {
        let Some(McpModal::ConfirmDelete { id, name, host_id }) = self.settings.mcp_modal.clone()
        else {
            return;
        };
        self.close_mcp_modal();
        if host_id != self.settings.active_host_id
            || !self.settings.mcp_servers.iter().any(|entry| {
                entry.id == id
                    && entry.name == name
                    && matches!(entry.source, McpServerSource::Managed {})
            })
        {
            self.show_toast("服务器信息已变化，请刷新列表后重试");
            return;
        }
        self.delete_mcp_server(&id);
    }

    pub fn delete_mcp_server(&mut self, id: &str) {
        self.settings.mcp_pending_probes.remove(id);
        if !self.live_mode {
            self.settings.mcp_servers.retain(|s| s.id != id);
            self.settings.mcp_expanded_ids.remove(id);
            self.show_toast("已删除托管 MCP 服务器");
            return;
        }
        let host_id = self.settings_target_host_id();
        let list_project_id = self.settings.mcp_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::McpDelete {
            host_id,
            id: id.to_owned(),
            list_project_id,
        });
    }

    pub fn probe_mcp_server(&mut self, id: &str) {
        if !self.live_mode {
            self.settings.mcp_expanded_ids.insert(id.to_owned());
            self.show_toast("演示模式下探测通过");
            return;
        }
        let request_id = uuid::Uuid::new_v4();
        self.settings
            .mcp_pending_probes
            .insert(id.to_owned(), request_id);
        let host_id = self.settings_target_host_id();
        let selected = self.settings.mcp_project_id.clone().map(ProjectId);
        let project_id = match self
            .settings
            .mcp_servers
            .iter()
            .find(|entry| entry.id == id)
        {
            Some(entry) => crate::host_bridge::mcp_probe_project(&entry.scope, selected),
            None => selected,
        };
        self.send_bridge(BridgeCommand::McpProbe {
            request_id,
            host_id,
            id: id.to_owned(),
            project_id,
        });
    }

    // ---- Slice 2: Skills Settings & Composer `$` actions ----

    pub fn refresh_settings_skills(&mut self) {
        self.ensure_settings_project_defaults();
        if !self.live_mode {
            return;
        }
        self.settings.skills_loading = true;
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillList {
            host_id,
            project_id,
            for_composer: false,
        });
    }

    pub fn refresh_composer_skills(&mut self) {
        if !self.live_mode {
            self.composer.available_skills = self.settings.skills.clone();
            return;
        }
        let host_id_str = self.active_composer_host_id();
        if host_id_str.is_empty() {
            return;
        }
        let project_id = self.active_composer_project_id().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillList {
            host_id: HostId(host_id_str),
            project_id,
            for_composer: true,
        });
    }

    pub fn select_skills_project(&mut self, project_id: Option<String>) {
        self.settings.skills_project_id = project_id;
        self.settings.skills.clear();
        self.settings.skills_project_menu_open = false;
        self.refresh_settings_skills();
    }

    pub fn open_skill_create_editor(&mut self) {
        self.ensure_settings_project_defaults();
        let mut draft = SkillEditorDraft {
            open: true,
            editable: true,
            project_id: self.settings.skills_project_id.clone(),
            scope_is_project: self.settings.skills_filter
                == crate::state::SkillsFilter::ProjectSkills
                && self.settings.skills_project_id.is_some(),
            ..SkillEditorDraft::default()
        };
        draft.body_edit.replace_text(
            "## 执行步骤\n\n1. 先明确变更目标与边界条件。\n2. 优先补充或运行验证测试。\n3. 汇报关键改动与验证结果。\n",
        );
        self.settings.skill_editor = draft;
    }

    pub fn open_skill_detail(&mut self, id: &str) {
        if !self.live_mode {
            let Some(summary) = self.settings.skills.iter().find(|s| s.id == id).cloned() else {
                return;
            };
            let detail = SkillDetail {
                path: match &summary.source {
                    SkillSource::ProjectAgents { path }
                    | SkillSource::ProjectClaude { path }
                    | SkillSource::ExternalUser { path, .. }
                    | SkillSource::UniversalUser { path } => path.clone(),
                    SkillSource::ManagedGlobal {} => {
                        Some(format!("~/.pigcode/skills/{}/SKILL.md", summary.slug))
                    }
                },
                files: if summary.file_count > 1 {
                    vec![
                        "SKILL.md".into(),
                        "references/checklist.md".into(),
                        "scripts/verify.sh".into(),
                    ]
                } else {
                    vec!["SKILL.md".into()]
                },
                body: format!(
                    "# {}\n\n{}\n\n## 工作规范\n\n- 严格遵循仓库架构边界与测试门禁。\n- 交付前执行 `cargo test` 与 `cargo clippy` 验证。\n",
                    summary.name, summary.description
                ),
                compatibility: None,
                license: Some("MIT".into()),
                metadata: BTreeMap::new(),
                frontmatter: BTreeMap::new(),
                summary,
            };
            self.populate_skill_editor_from_detail(detail);
            return;
        }
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillRead {
            host_id,
            id: id.to_owned(),
            project_id,
        });
    }

    fn populate_skill_editor_from_detail(&mut self, detail: SkillDetail) {
        let mut draft = SkillEditorDraft {
            open: true,
            editing_id: Some(detail.summary.id.clone()),
            editable: detail.summary.editable,
            preview_mode: !detail.summary.editable,
            slug_touched: true,
            license: detail.license,
            compatibility: detail.compatibility,
            metadata: detail.metadata,
            files: detail.files,
            path: detail.path,
            source: Some(detail.summary.source),
            error: None,
            ..SkillEditorDraft::default()
        };
        match detail.summary.scope {
            SkillScope::Global {} => {
                draft.scope_is_project = false;
                draft.project_id = self.settings.skills_project_id.clone();
            }
            SkillScope::Project { project_id } => {
                draft.scope_is_project = true;
                draft.project_id = Some(project_id.0);
            }
        }
        draft.name_edit.replace_text(&detail.summary.name);
        draft.slug_edit.replace_text(&detail.summary.slug);
        draft.desc_edit.replace_text(&detail.summary.description);
        draft.body_edit.replace_text(&detail.body);
        self.settings.skill_editor = draft;
    }

    pub fn close_skill_editor(&mut self) {
        self.settings.skill_editor.open = false;
        self.settings.skill_editor.error = None;
    }

    pub fn save_skill_editor(&mut self) {
        if !self.settings.skill_editor.editable {
            return;
        }
        let name = self.settings.skill_editor.name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.settings.skill_editor.error = Some("Skill 名称不能为空".into());
            return;
        }
        let raw_slug = self.settings.skill_editor.slug_edit.text.trim();
        let slug = if raw_slug.is_empty() {
            derive_skill_slug(&name)
        } else {
            raw_slug.to_ascii_lowercase()
        };
        if !is_valid_skill_slug(&slug) {
            self.settings.skill_editor.error =
                Some("Slug 仅允许小写字母、数字、连字符 (-) 与下划线 (_)".into());
            return;
        }
        let scope = if self.settings.skill_editor.scope_is_project {
            let Some(pid) = self
                .settings
                .skill_editor
                .project_id
                .clone()
                .or_else(|| self.settings.skills_project_id.clone())
            else {
                self.settings.skill_editor.error = Some("请选择目标项目".into());
                return;
            };
            SkillScope::Project {
                project_id: ProjectId(pid),
            }
        } else {
            SkillScope::Global {}
        };
        let description = self.settings.skill_editor.desc_edit.text.trim().to_owned();
        let body = self.settings.skill_editor.body_edit.text.clone();
        let editing_id = self.settings.skill_editor.editing_id.clone();
        let license = self.settings.skill_editor.license.clone();
        let compatibility = self.settings.skill_editor.compatibility.clone();
        let metadata = self.settings.skill_editor.metadata.clone();
        self.settings.skill_editor.error = None;

        if !self.live_mode {
            let id = editing_id.unwrap_or_else(|| format!("managed:{slug}"));
            let source = match &scope {
                SkillScope::Global {} => SkillSource::ManagedGlobal {},
                SkillScope::Project { .. } => SkillSource::ProjectAgents {
                    path: Some(format!(".agents/skills/{slug}/SKILL.md")),
                },
            };
            let summary = SkillSummary {
                id: id.clone(),
                name: name.clone(),
                slug,
                description,
                scope,
                source,
                pack: None,
                enabled: true,
                shadowed_by: None,
                diagnostic: None,
                file_count: 1,
                editable: true,
            };
            if let Some(slot) = self.settings.skills.iter_mut().find(|s| s.id == id) {
                *slot = summary;
            } else {
                self.settings.skills.insert(0, summary);
            }
            self.composer.available_skills = self.settings.skills.clone();
            self.settings.skill_editor.open = false;
            self.show_toast(format!("已保存 Skill「{name}」"));
            return;
        }

        let host_id = self.settings_target_host_id();
        let list_project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillUpsert {
            host_id,
            params: SkillUpsertParams {
                id: editing_id,
                slug,
                scope,
                name,
                description,
                body,
                compatibility,
                license,
                metadata,
            },
            list_project_id,
        });
    }

    pub fn toggle_skill(&mut self, id: &str, enabled: bool) {
        if let Some(sk) = self.settings.skills.iter_mut().find(|s| s.id == id) {
            sk.enabled = enabled;
        }
        if !self.live_mode {
            self.composer.available_skills = self.settings.skills.clone();
            return;
        }
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillToggle {
            host_id,
            params: SkillToggleParams {
                id: id.to_owned(),
                enabled,
                project_id: project_id.clone(),
            },
            list_project_id: project_id,
        });
    }

    /// Group-aware toggle for deduplicated Skill rows: turning OFF disables every currently enabled
    /// duplicate in the same-name group so the skill never silently falls back to a secondary copy;
    /// turning ON enables the primary entry.
    pub fn toggle_skill_group(&mut self, primary_id: &str, group_ids: &[String], enabled: bool) {
        if enabled {
            self.toggle_skill(primary_id, true);
            return;
        }
        let mut to_disable: Vec<String> = self
            .settings
            .skills
            .iter()
            .filter(|s| s.enabled && group_ids.iter().any(|gid| gid == &s.id))
            .map(|s| s.id.clone())
            .collect();
        if to_disable.is_empty() {
            to_disable.push(primary_id.to_owned());
        }
        for id in to_disable {
            self.toggle_skill(&id, false);
        }
    }

    pub fn delete_skill(&mut self, id: &str) {
        if !self.live_mode {
            self.settings.skills.retain(|s| s.id != id);
            self.composer.available_skills = self.settings.skills.clone();
            if self.settings.skill_editor.editing_id.as_deref() == Some(id) {
                self.settings.skill_editor.open = false;
            }
            self.show_toast("已删除托管 Skill");
            return;
        }
        if self.settings.skill_editor.editing_id.as_deref() == Some(id) {
            self.settings.skill_editor.open = false;
        }
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillDelete {
            host_id,
            params: SkillDeleteParams {
                id: id.to_owned(),
                project_id: project_id.clone(),
            },
            list_project_id: project_id,
        });
    }

    pub fn import_external_skill_to_managed(&mut self, source_skill_id: &str) {
        if !self.live_mode {
            if let Some(mut cloned) = self
                .settings
                .skills
                .iter()
                .find(|s| s.id == source_skill_id)
                .cloned()
            {
                cloned.id = format!("managed-global:{}", cloned.slug);
                cloned.scope = SkillScope::Global {};
                cloned.source = SkillSource::ManagedGlobal {};
                cloned.editable = true;
                self.settings.skills.insert(0, cloned);
                self.composer.available_skills = self.settings.skills.clone();
            }
            self.settings.skill_editor.open = false;
            self.show_toast("已导入为全局托管 Skill");
            return;
        }
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillImport {
            host_id,
            params: SkillImportParams {
                source_path: None,
                source_skill_id: Some(source_skill_id.to_owned()),
                project_id: project_id.clone(),
                target_scope: SkillScope::Global {},
                overwrite: true,
            },
            list_project_id: project_id,
        });
    }

    pub fn open_skill_import_modal(&mut self) {
        self.ensure_settings_project_defaults();
        self.settings.skill_import = SkillImportDraft {
            open: true,
            source_path_edit: rune::TextEdit::new(""),
            scope_is_project: false,
            project_id: self.settings.skills_project_id.clone(),
            overwrite: false,
            error: None,
        };
    }

    pub fn close_skill_import_modal(&mut self) {
        self.settings.skill_import.open = false;
        self.settings.skill_import.error = None;
    }

    pub fn pick_skill_import_folder(&mut self) {
        if !self.live_mode {
            self.settings
                .skill_import
                .source_path_edit
                .replace_text("/Users/dev/skills/custom-review");
            return;
        }
        self.send_bridge(BridgeCommand::PickSkillImportFolder);
    }

    pub fn submit_skill_import_dir(&mut self) {
        let source_path = self
            .settings
            .skill_import
            .source_path_edit
            .text
            .trim()
            .to_owned();
        if source_path.is_empty() {
            self.settings.skill_import.error = Some("请选择或输入包含 SKILL.md 的目录路径".into());
            return;
        }
        let target_scope = if self.settings.skill_import.scope_is_project {
            let Some(pid) = self
                .settings
                .skill_import
                .project_id
                .clone()
                .or_else(|| self.settings.skills_project_id.clone())
            else {
                self.settings.skill_import.error = Some("请选择目标项目".into());
                return;
            };
            SkillScope::Project {
                project_id: ProjectId(pid),
            }
        } else {
            SkillScope::Global {}
        };
        self.settings.skill_import.error = None;
        self.settings.skill_import.open = false;
        if !self.live_mode {
            self.show_toast("演示模式下已导入 Skill 目录");
            return;
        }
        let host_id = self.settings_target_host_id();
        let project_id = self.settings.skills_project_id.clone().map(ProjectId);
        self.send_bridge(BridgeCommand::SkillImport {
            host_id,
            params: SkillImportParams {
                source_path: Some(source_path),
                source_skill_id: None,
                project_id: project_id.clone(),
                target_scope,
                overwrite: self.settings.skill_import.overwrite,
            },
            list_project_id: project_id,
        });
    }

    // ---- Slice 3: Custom ACP Lifecycle, Probe & Official ACP Registry actions ----

    pub fn open_custom_acp_create(&mut self) {
        // Direct command editor retained only for legacy CLI slots and older hosts.
        self.settings.agent_setup.legacy = true;
        let mut draft = CustomAcpDraft {
            open: true,
            ..CustomAcpDraft::default()
        };
        draft
            .env_rows
            .push(SecretKvRow::new(1, "", "", false, false));
        draft.next_env_id = 2;
        self.settings.custom_acp = draft;
        self.settings.add_agent_wizard = AddAgentWizardState {
            open: true,
            step: AddAgentWizardStep::SelectType,
            more_sources_open: true,
            more_sources_tab: AddAgentMoreSourceTab::CustomCommand,
            custom_dir_open: false,
            created_instance_id: None,
            awaiting_creation: false,
        };
    }

    #[cfg(test)]
    pub fn open_custom_acp_edit(&mut self, instance_id: &str) {
        let Some(agent) = self.settings.agents.iter().find(|a| a.id == instance_id) else {
            return;
        };
        let summary = agent.config_summary.clone();
        let command = summary
            .as_ref()
            .and_then(|s| s.command.clone())
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| agent.binary_path.clone());
        let args = summary
            .as_ref()
            .map(|s| join_cli_args(&s.args))
            .unwrap_or_default();
        let auth_method = summary
            .as_ref()
            .and_then(|s| s.auth_method_id.clone())
            .unwrap_or_default();
        let live_only = summary.as_ref().is_some_and(|s| s.live_only);

        let mut draft = CustomAcpDraft {
            open: true,
            editing_instance_id: Some(agent.id.clone()),
            default_model_id: agent.default_model_id.clone(),
            preset_id: agent.preset_id.clone(),
            display_name_edit: rune::TextEdit::new(&agent.name),
            command_edit: rune::TextEdit::new(&command),
            args_edit: rune::TextEdit::new(&args),
            auth_method_edit: rune::TextEdit::new(&auth_method),
            live_only,
            probe_result: self.settings.agent_probes.get(&agent.id).cloned(),
            ..CustomAcpDraft::default()
        };

        let mut next_id = 1u64;
        if let Some(summary) = summary {
            for (k, v) in summary.env {
                draft
                    .env_rows
                    .push(SecretKvRow::new(next_id, &k, &v, false, false));
                next_id += 1;
            }
            for k in summary.secret_env_keys {
                draft.original_secret_env_keys.push(k.clone());
                draft
                    .env_rows
                    .push(SecretKvRow::new(next_id, &k, "", true, true));
                next_id += 1;
            }
        }
        if draft.env_rows.is_empty() {
            draft
                .env_rows
                .push(SecretKvRow::new(next_id, "", "", false, false));
            next_id += 1;
        }
        draft.next_env_id = next_id;
        self.settings.custom_acp = draft;
    }

    pub fn close_custom_acp_editor(&mut self) {
        self.settings.custom_acp.open = false;
        self.settings.add_agent_wizard = AddAgentWizardState::default();
        self.settings.custom_acp.error = None;
    }

    pub fn add_custom_acp_env_row(&mut self) {
        let id = self.settings.custom_acp.next_env_id;
        self.settings.custom_acp.next_env_id = id.saturating_add(1);
        self.settings
            .custom_acp
            .env_rows
            .push(SecretKvRow::new(id, "", "", false, false));
    }

    pub fn remove_custom_acp_env_row(&mut self, row_id: u64) {
        self.settings.custom_acp.env_rows.retain(|r| r.id != row_id);
    }

    pub fn toggle_custom_acp_env_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .custom_acp
            .env_rows
            .iter_mut()
            .find(|r| r.id == row_id)
        {
            row.is_secret = !row.is_secret;
        }
    }

    pub fn toggle_custom_acp_env_clear_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .custom_acp
            .env_rows
            .iter_mut()
            .find(|r| r.id == row_id)
        {
            row.clear_existing_secret = !row.clear_existing_secret;
            if row.clear_existing_secret {
                row.value_edit.replace_text("");
            }
        }
    }

    pub(crate) fn build_custom_acp_config_json(&self) -> Result<serde_json::Value, String> {
        let command = self.settings.custom_acp.command_edit.text.trim();
        if command.is_empty() {
            return Err("请填写 ACP 启动命令（如 npx 或可执行文件绝对路径）".into());
        }
        SecretKvRow::validate_agent_env(&self.settings.custom_acp.env_rows)?;
        let args = split_cli_args(&self.settings.custom_acp.args_edit.text);
        let mut env = serde_json::Map::new();
        let mut secret_env = serde_json::Map::new();
        let mut kept_secret_keys = HashSet::new();
        for row in &self.settings.custom_acp.env_rows {
            let k = row.key_edit.text.trim();
            if k.is_empty() {
                continue;
            }
            let v = row.value_edit.text.as_str();
            if row.agent_secret() {
                if !v.is_empty() {
                    // Typing a new non-empty value always overrides a prior "clear" toggle.
                    secret_env.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    kept_secret_keys.insert(k.to_owned());
                } else if row.clear_existing_secret {
                    secret_env.insert(k.to_owned(), serde_json::Value::String(String::new()));
                } else if row.has_existing_secret {
                    kept_secret_keys.insert(k.to_owned());
                }
            } else {
                env.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
            }
        }
        // Any previously sealed `secretEnv` key removed via `×`, renamed, or demoted to plain env
        // must emit `""` in `secretEnv` so Host removes it from the sealed slot.
        for orig_key in &self.settings.custom_acp.original_secret_env_keys {
            if !kept_secret_keys.contains(orig_key) && !secret_env.contains_key(orig_key) {
                secret_env.insert(orig_key.clone(), serde_json::Value::String(String::new()));
            }
        }

        let mut obj = serde_json::Map::new();
        obj.insert("binaryPath".into(), serde_json::json!(command));
        if let Some(preset) = &self.settings.custom_acp.preset_id {
            obj.insert("presetId".into(), serde_json::json!(preset));
        }
        if !args.is_empty() {
            obj.insert("launchArgs".into(), serde_json::json!(args));
        }
        if !env.is_empty() {
            obj.insert("env".into(), serde_json::Value::Object(env));
        }
        if !secret_env.is_empty() {
            obj.insert("secretEnv".into(), serde_json::Value::Object(secret_env));
        }
        let config_dir = self.settings.custom_acp.config_dir_edit.text.trim();
        if !config_dir.is_empty() {
            obj.insert("configDir".into(), serde_json::json!(config_dir));
        }
        let auth_method = self.settings.custom_acp.auth_method_edit.text.trim();
        if !auth_method.is_empty() {
            obj.insert("authMethodId".into(), serde_json::json!(auth_method));
        }
        if self.settings.custom_acp.live_only {
            obj.insert("liveOnly".into(), serde_json::json!(true));
        }
        if let Some(default_model) = self
            .settings
            .custom_acp
            .default_model_id
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            obj.insert("defaultModelId".into(), serde_json::json!(default_model));
        }
        Ok(serde_json::Value::Object(obj))
    }

    pub fn probe_custom_acp_draft(&mut self) {
        let config = match self.build_custom_acp_config_json() {
            Ok(v) => v,
            Err(err) => {
                self.settings.custom_acp.error = Some(err);
                return;
            }
        };
        self.settings.custom_acp.error = None;
        if !self.live_mode {
            let cmd = self.settings.custom_acp.command_edit.text.trim().to_owned();
            self.settings.custom_acp.probe_result = Some(AcpProbeResult {
                ok: true,
                latency_ms: 118,
                protocol_version: Some("1".into()),
                agent_name: Some(cmd),
                agent_version: Some("0.1.0".into()),
                capabilities: AcpProbeCapabilities {
                    load_session: true,
                    resume_session: true,
                    mcp_http: true,
                    mcp_sse: false,
                    image_prompt: true,
                },
                auth_methods: vec![AcpAuthMethodSummary {
                    id: "api-key".into(),
                    name: "API Key".into(),
                    description: Some("使用环境变量密钥认证".into()),
                }],
                error: None,
                stderr_tail: None,
                probed_at_ms: 1_764_750_000_000,
            });
            return;
        }
        self.settings.custom_acp.probing = true;
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentProbe {
            host_id,
            params: AgentProbeParams {
                instance_id: self.settings.custom_acp.editing_instance_id.clone(),
                agent_id: Some("acp".into()),
                draft_config: Some(config),
            },
            is_draft: true,
        });
    }

    pub fn save_custom_acp_draft(&mut self) {
        let display_name = self
            .settings
            .custom_acp
            .display_name_edit
            .text
            .trim()
            .to_owned();
        if display_name.is_empty() {
            self.settings.custom_acp.error = Some("请填写 Agent 显示名称".into());
            return;
        }
        let config = match self.build_custom_acp_config_json() {
            Ok(v) => v,
            Err(err) => {
                self.settings.custom_acp.error = Some(err);
                return;
            }
        };
        self.settings.custom_acp.error = None;
        let instance_id = self.settings.custom_acp.editing_instance_id.clone();
        if !self.live_mode {
            let id =
                instance_id.unwrap_or_else(|| format!("acp-{}", derive_skill_slug(&display_name)));
            let cmd = self.settings.custom_acp.command_edit.text.trim().to_owned();
            let args = split_cli_args(&self.settings.custom_acp.args_edit.text);
            let mut env = BTreeMap::new();
            let mut secret_env_keys = Vec::new();
            for row in &self.settings.custom_acp.env_rows {
                let k = row.key_edit.text.trim();
                if k.is_empty() {
                    continue;
                }
                let v = row.value_edit.text.as_str();
                if row.agent_secret() {
                    if (!v.is_empty() || (row.has_existing_secret && !row.clear_existing_secret))
                        && !secret_env_keys.iter().any(|existing| existing == k)
                    {
                        secret_env_keys.push(k.to_owned());
                    }
                } else {
                    env.insert(k.to_owned(), v.to_owned());
                }
            }
            let auth_method_id = {
                let a = self.settings.custom_acp.auth_method_edit.text.trim();
                (!a.is_empty()).then(|| a.to_owned())
            };
            let existing = self.settings.agents.iter().find(|a| a.id == id);
            let default_model_id = self
                .settings
                .custom_acp
                .default_model_id
                .clone()
                .or_else(|| existing.and_then(|e| e.default_model_id.clone()));
            let models = existing.map(|e| e.models.clone()).unwrap_or_default();
            let item = AgentConfigItem {
                driver_kind: None,
                id: id.clone(),
                agent_id: "acp".into(),
                name: display_name.clone(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::Custom),
                version: None,
                status_message: Some("自定义 ACP".into()),
                auth_state: existing.and_then(|e| e.auth_state),
                auth_summary: existing.and_then(|e| e.auth_summary.clone()),
                can_sign_in: existing.is_some_and(|e| e.can_sign_in),
                can_sign_out: existing.is_some_and(|e| e.can_sign_out),
                accent_color: existing.and_then(|e| e.accent_color.clone()),
                preset_id: self.settings.custom_acp.preset_id.clone(),
                registry_id: existing.and_then(|e| e.registry_id.clone()),
                registry_version: existing.and_then(|e| e.registry_version.clone()),
                custom_models: existing
                    .map(|e| e.custom_models.clone())
                    .unwrap_or_default(),
                hidden_models: existing
                    .map(|e| e.hidden_models.clone())
                    .unwrap_or_default(),
                customized: true,
                resolved_binary_path: existing.and_then(|e| e.resolved_binary_path.clone()),
                has_api_key: false,
                install_hint: None,
                binary_path: cmd.clone(),
                config_dir: String::new(),
                shadow_home: existing.and_then(|e| e.shadow_home.clone()),
                gcp_project: existing.and_then(|e| e.gcp_project.clone()),
                gcp_location: existing.and_then(|e| e.gcp_location.clone()),
                default_model_id,
                models,
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: Some(cmd),
                    args,
                    config_dir: None,
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    env,
                    secret_env_keys,
                    has_api_key: false,
                    auth_method_id,
                    live_only: self.settings.custom_acp.live_only,
                    resolved_binary_path: None,
                }),
                version_info: existing.and_then(|e| e.version_info.clone()),
                usage_limits: existing.and_then(|e| e.usage_limits.clone()),
                local_usage: existing.and_then(|e| e.local_usage.clone()),
            };
            if let Some(slot) = self.settings.agents.iter_mut().find(|a| a.id == id) {
                *slot = item;
            } else {
                self.settings.agents.push(item);
            }
            if let Some(probe) = self.settings.custom_acp.probe_result.clone() {
                self.settings.agent_probes.insert(id.clone(), probe);
            }
            self.settings.custom_acp.open = false;
            self.settings.add_agent_wizard = AddAgentWizardState::default();
            self.sync_sample_agent_to_store(&id);
            self.select_agent_instance(&id);
            self.show_toast(format!("已保存自定义 ACP「{display_name}」"));
            return;
        }
        self.settings.custom_acp.open = false;
        self.settings.add_agent_wizard = AddAgentWizardState::default();
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id,
            agent_id: "acp".into(),
            display_name: Some(display_name),
            config,
            silent: false,
            select_after_save: true,
        });
    }

    pub fn probe_agent_instance(&mut self, instance_id: &str) {
        if !self.live_mode {
            let agent = self.settings.agents.iter().find(|a| a.id == instance_id);
            let is_claude = agent.is_some_and(|a| a.agent_id == "claude");
            let name = agent.map_or_else(|| instance_id.to_owned(), |a| a.name.clone());
            let version = agent.and_then(|a| a.version.clone());
            self.settings.agent_probes.insert(
                instance_id.to_owned(),
                AcpProbeResult {
                    ok: true,
                    latency_ms: if is_claude { 96 } else { 134 },
                    protocol_version: Some(if is_claude {
                        "claude-stream-json".into()
                    } else {
                        "1".into()
                    }),
                    agent_name: Some(name),
                    agent_version: version,
                    capabilities: AcpProbeCapabilities {
                        load_session: true,
                        resume_session: true,
                        mcp_http: true,
                        mcp_sse: is_claude,
                        image_prompt: true,
                    },
                    auth_methods: Vec::new(),
                    error: None,
                    stderr_tail: None,
                    probed_at_ms: 1_764_750_000_000,
                },
            );
            self.show_toast(format!("演示模式下「{instance_id}」探测通过"));
            return;
        }
        self.settings
            .agent_probing_ids
            .insert(instance_id.to_owned());
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentProbe {
            host_id,
            params: AgentProbeParams {
                instance_id: Some(instance_id.to_owned()),
                agent_id: None,
                draft_config: None,
            },
            is_draft: false,
        });
    }

    pub fn refresh_acp_registry(&mut self, force_refresh: bool) {
        if !self.live_mode {
            self.show_toast("已刷新 ACP 官方目录");
            return;
        }
        self.settings.acp_registry_loading = true;
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AcpRegistryList {
            host_id,
            force_refresh,
        });
    }

    pub fn install_acp_registry_entry(
        &mut self,
        registry_id: &str,
        display_name: Option<String>,
        existing_instance_id: Option<String>,
    ) {
        if !self.live_mode {
            if let Some(entry) = self
                .settings
                .acp_registry_entries
                .iter_mut()
                .find(|e| e.id == registry_id)
            {
                entry.installed_instance_id = Some(entry.id.clone());
                entry.installed_version = Some(entry.version.clone());
                entry.update_available = false;
            }
            self.show_toast(format!("演示模式下已安装「{registry_id}」"));
            return;
        }
        self.settings
            .acp_registry_installing_ids
            .insert(registry_id.to_owned());
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AcpRegistryInstall {
            host_id,
            params: AcpRegistryInstallParams {
                registry_id: registry_id.to_owned(),
                display_name,
                instance_id: existing_instance_id,
            },
        });
    }

    pub fn uninstall_acp_registry_entry(&mut self, instance_id: &str) {
        if !self.live_mode {
            for entry in &mut self.settings.acp_registry_entries {
                if entry.installed_instance_id.as_deref() == Some(instance_id) {
                    entry.installed_instance_id = None;
                    entry.installed_version = None;
                    entry.update_available = false;
                }
            }
            self.show_toast("演示模式下已卸载 ACP 目录 Agent");
            return;
        }
        self.settings
            .acp_registry_installing_ids
            .insert(instance_id.to_owned());
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AcpRegistryUninstall {
            host_id,
            params: AcpRegistryUninstallParams {
                instance_id: instance_id.to_owned(),
                remove_files: true,
            },
        });
    }

    // ---- T3 Code Per-Instance Agent Management actions ----

    /// Selects an Agent instance inside the Settings -> Agent Master-Detail pane.
    pub fn select_agent_instance(&mut self, instance_id: &str) {
        self.settings.agent_compact_list = false;
        self.settings.pending_confirm_delete_agent_id = None;
        self.settings.agent_version_picker_open = false;
        self.settings.agent_version_target_input.replace_text("");
        if self.settings.pending_auto_auth_instance_id.as_deref() != Some(instance_id) {
            self.settings.pending_auto_auth_instance_id = None;
        }
        if let Some(pos) = self
            .settings
            .agents
            .iter()
            .position(|a| a.id == instance_id)
        {
            self.settings.selected_agent_idx = pos;
        }
        self.settings.selected_agent_id = Some(instance_id.to_owned());
        self.sync_agent_detail_from_item(instance_id, true);
    }

    // ---- Per-Agent Version Control, Batch Update & Targeted Version Switching ----

    /// Returns deduplicated representative instance IDs for all updateable Agent runtimes
    /// (sibling multi-instances sharing a binary/package count once).
    #[must_use]
    pub fn dedup_updatable_agent_ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for agent in &self.settings.agents {
            let can_update = !agent.managed_codex()
                && agent.installed
                && agent.version_info.as_ref().is_some_and(|vi| {
                    vi.status == AgentVersionStatus::UpdateAvailable && vi.can_update
                });
            if !can_update {
                continue;
            }
            let key = agent_version_runtime_key(agent);
            if seen.insert(key) {
                out.push(agent.id.clone());
            }
        }
        out
    }

    /// Returns `true` when this instance or any sibling sharing the same binary runtime is updating.
    #[must_use]
    pub fn is_agent_version_updating(&self, agent: &AgentConfigItem) -> bool {
        if self.settings.agent_version_updating_ids.contains(&agent.id) {
            return true;
        }
        if self.settings.agent_version_updating_ids.is_empty() {
            return false;
        }
        let key = agent_version_runtime_key(agent);
        self.settings.agents.iter().any(|other| {
            self.settings.agent_version_updating_ids.contains(&other.id)
                && agent_version_runtime_key(other) == key
        })
    }

    /// Checks remote upstream versions for one Agent instance or all instances on the active Host.
    pub fn check_agent_versions(&mut self, instance_id: Option<&str>, force_refresh: bool) {
        if self.live_mode
            && self
                .store
                .host_slot(&self.settings_target_host_id())
                .is_some_and(|slot| !slot.online)
        {
            if force_refresh {
                self.show_toast("主机当前离线，重连后可检查版本");
            }
            return;
        }
        if instance_id.is_none() {
            self.settings
                .agent_version_checked_hosts
                .insert(self.settings.active_host_id.clone());
        }
        if !self.live_mode {
            if let Some(iid) = instance_id {
                let msg = self
                    .settings
                    .agents
                    .iter()
                    .find(|a| a.id == iid)
                    .and_then(|a| a.version_info.as_ref())
                    .map(|vi| match vi.status {
                        AgentVersionStatus::UpdateAvailable => {
                            if let Some(latest) = vi.latest_version.as_deref() {
                                format!("发现新版本 v{}", latest.trim_start_matches(['v', 'V']))
                            } else {
                                "发现可用更新".into()
                            }
                        }
                        AgentVersionStatus::Current => "当前已是最新版本".into(),
                        AgentVersionStatus::Unknown => "未能获取远程版本信息".into(),
                    })
                    .unwrap_or_else(|| "已完成版本检查".into());
                self.settings
                    .agent_version_notices
                    .insert(iid.to_owned(), (false, msg.clone()));
                self.show_toast(msg);
            } else {
                let count = self.dedup_updatable_agent_ids().len();
                if count > 0 {
                    self.show_toast(format!("已检查更新：发现 {count} 个可更新的 Agent 运行时"));
                } else {
                    self.show_toast("已检查更新：全部 Agent 均已是最新版本");
                }
            }
            return;
        }
        if let Some(iid) = instance_id {
            if self.settings.agent_version_checking_ids.contains(iid) {
                return;
            }
            self.settings
                .agent_version_checking_ids
                .insert(iid.to_owned());
        } else {
            if self.settings.agent_version_checking {
                return;
            }
            self.settings.agent_version_checking = true;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentVersionCheck {
            host_id,
            instance_id: instance_id.map(ToOwned::to_owned),
            force_refresh,
        });
    }

    /// Updates an Agent instance to latest (`target_version: None`) or switches/rolls back to a
    /// pinned semver release (`target_version: Some(ver)`).
    pub fn update_agent_version(&mut self, instance_id: &str, target_version: Option<String>) {
        self.settings.agent_version_picker_open = false;
        let normalized_target = target_version.and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed
                .strip_prefix(['v', 'V'])
                .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
            {
                Some(trimmed[1..].to_owned())
            } else {
                Some(trimmed.to_owned())
            }
        });

        let already_updating = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .is_some_and(|a| self.is_agent_version_updating(a));
        if already_updating {
            return;
        }
        self.settings.agent_version_notices.remove(instance_id);

        if !self.live_mode {
            let Some(agent_snapshot) = self
                .settings
                .agents
                .iter()
                .find(|a| a.id == instance_id)
                .cloned()
            else {
                return;
            };
            let shared_key = agent_version_runtime_key(&agent_snapshot);
            let target = normalized_target.clone().or_else(|| {
                agent_snapshot
                    .version_info
                    .as_ref()
                    .and_then(|vi| vi.latest_version.clone())
            });
            let Some(next_ver) = target else {
                let msg = "暂无可切换的目标版本".to_owned();
                self.settings
                    .agent_version_notices
                    .insert(instance_id.to_owned(), (true, msg.clone()));
                self.show_toast(msg);
                return;
            };
            for agent in &mut self.settings.agents {
                if agent.id == instance_id || agent_version_runtime_key(agent) == shared_key {
                    agent.version = Some(next_ver.clone());
                    if let Some(vi) = &mut agent.version_info {
                        vi.current_version = Some(next_ver.clone());
                        let is_latest = vi
                            .latest_version
                            .as_deref()
                            .is_none_or(|latest| latest == next_ver);
                        vi.status = if is_latest {
                            AgentVersionStatus::Current
                        } else {
                            AgentVersionStatus::UpdateAvailable
                        };
                    }
                }
            }
            if normalized_target.is_some() {
                self.settings.agent_version_target_input.replace_text("");
            }
            let msg = format!("已切换至 v{next_ver}");
            self.settings
                .agent_version_notices
                .insert(instance_id.to_owned(), (false, msg.clone()));
            self.show_toast(msg);
            return;
        }

        self.settings
            .agent_version_updating_ids
            .insert(instance_id.to_owned());
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentVersionUpdate {
            host_id,
            instance_id: instance_id.to_owned(),
            target_version: normalized_target,
        });
    }

    /// Submits the version typed or picked into `agent_version_target_input`.
    pub fn submit_agent_version_target(&mut self, instance_id: &str) {
        let already_updating = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .is_some_and(|a| self.is_agent_version_updating(a));
        if already_updating {
            return;
        }
        let raw = self
            .settings
            .agent_version_target_input
            .text
            .trim()
            .to_owned();
        if raw.is_empty() {
            let msg = "请输入要切换的版本号，例如 2.1.330".to_owned();
            self.settings
                .agent_version_notices
                .insert(instance_id.to_owned(), (true, msg.clone()));
            self.show_toast(msg);
            return;
        }
        self.update_agent_version(instance_id, Some(raw));
    }

    /// Fills the target version input from the `切换指定版本` dropdown menu and closes the popover.
    pub fn pick_agent_version_target(&mut self, version: &str) {
        self.settings
            .agent_version_target_input
            .replace_text(version.trim_start_matches(['v', 'V']));
        self.settings.agent_version_picker_open = false;
    }

    /// Dismisses the inline version-control notice strip for `instance_id`.
    pub fn dismiss_agent_version_notice(&mut self, instance_id: &str) {
        self.settings.agent_version_notices.remove(instance_id);
    }

    /// Updates all deduplicated outdated Agent runtimes on the active Host.
    pub fn update_all_outdated_agents(&mut self) {
        if self.settings.agent_version_batch_updating {
            return;
        }
        let targets = self.dedup_updatable_agent_ids();
        if targets.is_empty() {
            self.show_toast("当前所有 Agent 均已是最新版本");
            return;
        }
        if !self.live_mode {
            let total = targets.len();
            for id in targets {
                self.update_agent_version(&id, None);
            }
            self.show_toast(format!("已更新 {total} 个 Agent 运行时至最新版本"));
            return;
        }
        self.settings.agent_version_batch_updating = true;
        for id in targets {
            self.update_agent_version(&id, None);
        }
    }

    // ---- Per-Agent Usage & Rate Limits + Smart Composer Quota Switch ----

    /// Queries remote subscription quota windows & local token/cost telemetry for one Agent
    /// instance or all instances on the active Settings host.
    pub fn check_agent_usage(&mut self, instance_id: Option<&str>, force_refresh: bool) {
        if instance_id.is_none()
            && self
                .store
                .host_slot(&self.settings_target_host_id())
                .is_none_or(|host| host.online)
        {
            self.settings
                .agent_usage_checked_hosts
                .insert(self.settings.active_host_id.clone());
        }
        if !self.live_mode {
            let now = crate::state::now_unix_ms();
            if let Some(iid) = instance_id {
                self.settings.agent_usage_errors.remove(iid);
                if let Some(agent) = self.settings.agents.iter_mut().find(|a| a.id == iid)
                    && let Some(limits) = &mut agent.usage_limits
                {
                    limits.checked_at_ms = now;
                }
                self.show_toast("已刷新 Agent 额度与用量");
            } else {
                self.settings.agent_usage_errors.clear();
                for agent in &mut self.settings.agents {
                    if let Some(limits) = &mut agent.usage_limits {
                        limits.checked_at_ms = now;
                    }
                }
                self.show_toast("已刷新全部 Agent 额度与用量");
            }
            return;
        }
        if let Some(iid) = instance_id {
            if self.settings.agent_usage_checking_ids.contains(iid) {
                return;
            }
            self.settings
                .agent_usage_checking_ids
                .insert(iid.to_owned());
            self.send_bridge(BridgeCommand::AgentUsageCheck {
                host_id: self.settings_target_host_id(),
                instance_id: Some(iid.to_owned()),
                force_refresh,
            });
        } else {
            self.request_host_quotas(self.settings_target_host_id(), force_refresh);
        }
    }

    fn request_host_quotas(&mut self, host_id: HostId, force_refresh: bool) -> bool {
        if self
            .store
            .host_slot(&host_id)
            .is_some_and(|slot| !slot.online)
        {
            if force_refresh {
                self.show_toast("主机当前离线，重连后可刷新额度");
            }
            return false;
        }
        if self.settings.active_host_id == host_id.0 {
            self.settings.agent_usage_checking = true;
        }
        if !self.usage.pending_quota_hosts.insert(host_id.clone()) {
            return false;
        }
        self.send_bridge(BridgeCommand::AgentUsageCheck {
            host_id,
            instance_id: None,
            force_refresh,
        });
        true
    }

    pub fn usage_quotas_pending(&self) -> bool {
        self.usage
            .pending_quota_hosts
            .contains(&self.usage_host_id())
    }

    /// Computes a quiet quota-exhaustion warning banner for the active Composer's selected Agent
    /// instance whenever any subscription rate-limit window reaches `>= 95.0%` used.
    #[must_use]
    pub fn active_composer_quota_warning(&self) -> Option<ComposerQuotaWarning> {
        let selected = self.selected_composer_agent()?;
        let limits = selected.usage_limits.as_ref()?;
        let now_ms = crate::state::now_unix_ms();
        let worst = limits
            .windows
            .iter()
            .filter(|w| w.used_percent >= 95.0 && w.resets_at_ms.is_none_or(|ms| ms > now_ms))
            .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))?;

        let dismiss_key = format!(
            "{}:{}:{}:{}",
            self.selected_host_id,
            selected.id,
            worst.id,
            worst.resets_at_ms.unwrap_or(0)
        );
        if self.settings.composer_quota_banner_dismissed_key.as_deref()
            == Some(dismiss_key.as_str())
        {
            return None;
        }

        let selected_provider = MultiInstanceProvider::from_agent_option(selected);
        let switch_target = selected_provider.and_then(|provider| {
            self.enabled_composer_agent_options()
                .into_iter()
                .filter(|cand| {
                    cand.id != selected.id
                        && cand.available
                        && cand.enabled
                        && MultiInstanceProvider::from_agent_option(cand) == Some(provider)
                        && !matches!(
                            cand.auth_state,
                            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
                        )
                        && cand.usage_limits.as_ref().is_none_or(|l| {
                            l.windows.iter().all(|w| {
                                w.used_percent < 95.0
                                    || w.resets_at_ms.is_some_and(|ms| ms <= now_ms)
                            })
                        })
                })
                .min_by(|a, b| {
                    let max_a = a
                        .usage_limits
                        .as_ref()
                        .and_then(|l| {
                            l.windows
                                .iter()
                                .filter(|w| w.resets_at_ms.is_none_or(|ms| ms > now_ms))
                                .map(|w| w.used_percent)
                                .max_by(f64::total_cmp)
                        })
                        .unwrap_or(0.0);
                    let max_b = b
                        .usage_limits
                        .as_ref()
                        .and_then(|l| {
                            l.windows
                                .iter()
                                .filter(|w| w.resets_at_ms.is_none_or(|ms| ms > now_ms))
                                .map(|w| w.used_percent)
                                .max_by(f64::total_cmp)
                        })
                        .unwrap_or(0.0);
                    max_a.total_cmp(&max_b).then_with(|| a.id.cmp(&b.id))
                })
                .map(|cand| (cand.id, cand.display_name))
        });

        Some(ComposerQuotaWarning {
            dismiss_key,
            instance_id: selected.id.clone(),
            instance_name: selected.display_name.clone(),
            window_label: worst.label.clone(),
            used_percent: worst.used_percent,
            resets_at_ms: worst.resets_at_ms,
            switch_target,
        })
    }

    /// Switches the active Composer to a healthy sibling multi-instance in 1 click.
    pub fn switch_composer_to_quota_sibling(
        &mut self,
        target_instance_id: &str,
        target_name: &str,
    ) {
        self.select_composer_agent(target_instance_id, None);
        self.show_toast(format!("已切换到 {target_name}"));
    }

    /// Dismisses the current Composer quota warning banner for this `(host, instance, window, reset)`.
    pub fn dismiss_composer_quota_banner(&mut self, dismiss_key: String) {
        self.settings.composer_quota_banner_dismissed_key = Some(dismiss_key);
    }

    // ---- Dedicated Usage Dashboard, Bottom-Rail Quota Ring & Two-Layer Agent Defaults (RFC 07) ----

    /// Target host ID for the Usage dashboard and bottom-rail remaining-quota ring.
    #[must_use]
    pub fn usage_host_id(&self) -> HostId {
        if !self.selected_host_id.is_empty()
            && self
                .store
                .host_slot(&HostId(self.selected_host_id.clone()))
                .is_some()
        {
            return HostId(self.selected_host_id.clone());
        }
        if !self.settings.active_host_id.is_empty()
            && self
                .store
                .host_slot(&HostId(self.settings.active_host_id.clone()))
                .is_some()
        {
            return HostId(self.settings.active_host_id.clone());
        }
        self.local_host_id
            .clone()
            .unwrap_or_else(|| HostId(self.selected_host_id.clone()))
    }

    /// Returns all enabled Agent instances on the active usage host (for quota overview & ring menu).
    #[must_use]
    pub fn usage_host_agents(&self) -> Vec<AgentInstanceOption> {
        let hid = self.usage_host_id();
        self.store
            .host_slot(&hid)
            .map(|slot| slot.agents.iter().filter(|a| a.enabled).cloned().collect())
            .unwrap_or_default()
    }

    /// Classifies an Agent instance into one of the canonical provider buckets used by `usage.summary`.
    #[must_use]
    pub fn provider_kind_for_agent(opt: &AgentInstanceOption) -> &'static str {
        // Mirror the host's catalog classification. Only legacy hosts without a
        // driver kind need the name-based fallback below.
        if let Some(kind) = opt.driver_kind.as_deref() {
            return pigcode_host::capabilities::instance_auth::provider_for_driver(kind)
                .usage_slug();
        }
        let aid = opt.agent_id.to_ascii_lowercase();
        let iid = opt.id.to_ascii_lowercase();
        let combined = format!("{aid}:{iid}");
        if combined.contains("claude") {
            "claude"
        } else if combined.contains("codex") || combined.contains("openai") {
            "codex"
        } else if combined.contains("opencode") {
            "opencode"
        } else if combined.contains("antigravity") || combined.contains("gemini") {
            "antigravity"
        } else if aid == "cursor" {
            "cursor"
        } else {
            "other"
        }
    }

    /// Navigates to the dedicated full-width「用量」page and refreshes telemetry + limits.
    pub fn open_usage_page(&mut self) {
        self.flush_active_bot_drafts_on_leave();
        self.nav = PrimaryNav::Usage;
        self.workbench.browser_pane.handle_focus_change(false);
        self.sync_cua_pip_overlays();
        self.bots.clear_confirmations();
        self.rail_hovered = None;
        self.usage.ring_menu_open = false;
        self.usage.open_dropdown = None;
        self.usage.last_auto_refresh_at = Instant::now();
        self.sidebar_menu_open = false;
        self.sidebar_context_menu = None;
        self.user_message_menu = None;
        self.thread_details_popover_open = false;
        self.composer_context_popover_open = false;
        self.request_usage_summary(false);
        if self.live_mode {
            self.request_host_quotas(self.usage_host_id(), false);
        }
    }

    /// Switches between top-level「账号额度」and「用量分析」tabs.
    pub fn set_usage_top_tab(&mut self, tab: UsageTopTab) {
        if self.usage.top_tab == tab {
            return;
        }
        self.usage.top_tab = tab;
        self.usage.open_dropdown = None;
        self.usage.hovered_bucket = None;
        if tab == UsageTopTab::Quotas && self.live_mode {
            self.request_host_quotas(self.usage_host_id(), false);
        }
    }

    /// Selects an Agent instance inside the「账号额度」Master-Detail cockpit.
    pub fn select_quota_instance(&mut self, instance_id: String) {
        if self.usage.selected_quota_instance_id.as_deref() == Some(instance_id.as_str()) {
            return;
        }
        self.usage.selected_quota_instance_id = Some(instance_id);
        self.usage.selected_quota_window_id = None;
    }

    /// Focuses a specific quota window in the「账号额度」radial gauge.
    pub fn select_quota_window(&mut self, window_id: String) {
        self.usage.selected_quota_window_id = Some(window_id);
    }

    /// Resolves cached local token/model telemetry for an instance on the active Usage host.
    #[must_use]
    pub fn usage_instance_local_usage(
        &self,
        instance_id: &str,
    ) -> Option<&pigcode_protocol::AgentLocalUsageSummary> {
        let host_id = self.usage_host_id();
        self.settings
            .agent_local_usage_cache
            .get(&(host_id.0.clone(), instance_id.to_owned()))
            .or_else(|| {
                if self.settings.active_host_id != host_id.0 {
                    return None;
                }
                self.settings
                    .agents
                    .iter()
                    .find(|a| a.id == instance_id)
                    .and_then(|a| a.local_usage.as_ref())
            })
    }

    /// Drills down from the「账号额度」cockpit into「用量分析」pre-filtered to an instance
    /// (and optionally a specific model).
    pub fn open_usage_analytics_for_instance(
        &mut self,
        instance_id: String,
        model_id: Option<String>,
    ) {
        let provider_kind = self
            .usage_host_agents()
            .into_iter()
            .find(|a| a.id == instance_id)
            .map(|a| Self::provider_kind_for_agent(&a).to_owned());
        self.usage.top_tab = UsageTopTab::Analytics;
        self.usage.open_dropdown = None;
        self.usage.hovered_bucket = None;
        self.usage.provider_filter = provider_kind;
        self.usage.instance_filter = Some(instance_id);
        self.usage.model_filter = model_id;
        self.usage.clear_search();
        self.usage.detail_tab = crate::state::UsageDetailTab::RecentLogs;
        self.usage.selected_log_id = None;
        self.usage.page = 0;
        self.request_usage_summary(false);
    }

    /// Forces an immediate sync of local usage indexes + fresh remote subscription quota checks.
    pub fn refresh_usage_page(&mut self) {
        self.usage.open_dropdown = None;
        self.usage.last_auto_refresh_at = Instant::now();
        self.request_usage_summary(true);
        if self.live_mode {
            self.request_host_quotas(self.usage_host_id(), true);
        } else {
            self.show_toast("已刷新用量与剩余额度");
        }
    }

    /// Requests aggregated usage metrics from Host (`usage.summary`) for the active filter set.
    pub fn request_usage_summary(&mut self, force_sync: bool) {
        let host_id = self.usage_host_id();
        self.usage.bind_host(&host_id);
        let query_trimmed = self.usage.last_submitted_query.trim();
        let query_opt = (!query_trimmed.is_empty()).then(|| query_trimmed.to_owned());
        let (start_ms, end_ms) = if self.usage.range == UsageRange::Custom {
            (self.usage.custom_start_ms, self.usage.custom_end_ms)
        } else {
            (None, None)
        };

        if !self.live_mode {
            self.usage.loading = false;
            self.usage.error = None;
            let mut summary = sample_usage_summary(self.usage.range);
            if let Some(ref pf) = self.usage.provider_filter {
                summary.recent_logs.retain(|l| l.provider_kind == *pf);
                summary.by_instance.retain(|i| i.provider_kind == *pf);
            }
            if let Some(ref inf) = self.usage.instance_filter {
                summary.recent_logs.retain(|l| l.instance_id == *inf);
                summary.by_instance.retain(|i| i.instance_id == *inf);
            }
            if let Some(ref mf) = self.usage.model_filter {
                summary.recent_logs.retain(|l| l.model_id == *mf);
                summary.by_model.retain(|m| m.model_id == *mf);
            }
            if let Some(ref q) = query_opt {
                let ql = q.to_ascii_lowercase();
                summary.recent_logs.retain(|l| {
                    l.model_id.to_ascii_lowercase().contains(&ql)
                        || l.display_name.to_ascii_lowercase().contains(&ql)
                        || l.id.to_ascii_lowercase().contains(&ql)
                        || l.session_id
                            .as_deref()
                            .is_some_and(|s| s.to_ascii_lowercase().contains(&ql))
                });
            }
            match self.usage.sort_by {
                UsageLogSortBy::TimeDesc => {
                    summary
                        .recent_logs
                        .sort_by_key(|b| std::cmp::Reverse(b.created_at_ms));
                }
                UsageLogSortBy::CostDesc => {
                    summary.recent_logs.sort_by(|a, b| {
                        b.cost_usd
                            .unwrap_or(-1.0)
                            .total_cmp(&a.cost_usd.unwrap_or(-1.0))
                    });
                }
                UsageLogSortBy::TokensDesc => {
                    summary.recent_logs.sort_by(|a, b| {
                        let bt = b.input_tokens
                            + b.output_tokens
                            + b.cached_input_tokens
                            + b.cache_creation_tokens;
                        let at = a.input_tokens
                            + a.output_tokens
                            + a.cached_input_tokens
                            + a.cache_creation_tokens;
                        bt.cmp(&at)
                    });
                }
                UsageLogSortBy::LatencyDesc => {
                    summary
                        .recent_logs
                        .sort_by_key(|b| std::cmp::Reverse(b.latency_ms.unwrap_or(0)));
                }
                UsageLogSortBy::SpeedDesc => {
                    summary.recent_logs.sort_by(|a, b| {
                        b.output_tps
                            .unwrap_or(-1.0)
                            .total_cmp(&a.output_tps.unwrap_or(-1.0))
                    });
                }
            }
            if let (Some(s), Some(e)) = (start_ms, end_ms) {
                summary.range_start_ms = Some(s);
                summary.range_end_ms = Some(e);
            }
            if let Some(ref sel) = self.usage.selected_log_id
                && !summary.recent_logs.iter().any(|l| l.id == *sel)
            {
                self.usage.selected_log_id = None;
            }
            self.usage.summary = Some(summary);
            return;
        }
        let mut params = UsageSummaryParams {
            range: self.usage.range,
            start_ms,
            end_ms,
            provider_kind: self.usage.provider_filter.clone(),
            instance_id: self.usage.instance_filter.clone(),
            model_id: self.usage.model_filter.clone(),
            query: query_opt,
            sort_by: self.usage.sort_by,
            page: self.usage.page,
            page_size: self.usage.page_size,
            force_sync: false,
        };
        // Replacing the table with a placeholder during pagination collapses
        // the scroll range. Preserve it only while the filters still match.
        let same_filters = self.usage.query.as_ref().is_some_and(|previous| {
            let mut comparable = previous.clone();
            comparable.page = params.page;
            comparable.sort_by = params.sort_by;
            comparable == params
        });
        if !same_filters || self.usage.summary.is_none() {
            self.usage.summary = None;
            self.usage.query = Some(params.clone());
        }
        params.force_sync = force_sync;
        self.usage.request_id = self.usage.request_id.wrapping_add(1);
        self.usage.loading = true;
        self.usage.error = None;
        self.send_bridge(BridgeCommand::UsageSummary {
            host_id,
            request_id: self.usage.request_id,
            params,
        });
    }

    pub fn set_usage_range(&mut self, range: UsageRange) {
        self.usage.open_dropdown = None;
        self.usage.date_error = None;
        if self.usage.range == range && range != UsageRange::Custom {
            return;
        }
        self.usage.range = range;
        self.usage.page = 0;
        self.usage.hovered_bucket = None;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    /// Toggles the custom date-range & calendar popover, initializing draft inputs from the active window.
    pub fn toggle_usage_date_picker(&mut self) {
        if self.usage.open_dropdown == Some(UsageDropdownKind::DateRange) {
            self.usage.open_dropdown = None;
            self.usage.date_error = None;
            return;
        }
        use chrono::{Datelike, Duration as ChronoDuration, Local, TimeZone};
        let now_local = Local::now();
        let is_custom = self.usage.range == UsageRange::Custom;
        self.usage.custom_live_end = !is_custom || self.usage.custom_end_ms.is_none();
        let default_start_ms = self
            .usage
            .custom_start_ms
            .filter(|_| is_custom)
            .or_else(|| self.usage.summary.as_ref().and_then(|s| s.range_start_ms))
            .unwrap_or_else(|| (now_local - ChronoDuration::days(6)).timestamp_millis());
        let default_end_ms = self
            .usage
            .custom_end_ms
            .filter(|_| is_custom)
            .unwrap_or_else(|| now_local.timestamp_millis());
        let start_dt = Local
            .timestamp_millis_opt(default_start_ms)
            .single()
            .unwrap_or(now_local - ChronoDuration::days(6));
        let end_dt = Local
            .timestamp_millis_opt(default_end_ms)
            .single()
            .unwrap_or(now_local);

        self.usage.cal_year = end_dt.year();
        self.usage.cal_month = end_dt.month();
        self.usage.date_field = UsageDateField::Start;
        self.usage
            .start_date_edit
            .replace_text(start_dt.format("%Y-%m-%d").to_string());
        self.usage
            .start_time_edit
            .replace_text(start_dt.format("%H:%M").to_string());
        self.usage
            .end_date_edit
            .replace_text(end_dt.format("%Y-%m-%d").to_string());
        self.usage
            .end_time_edit
            .replace_text(end_dt.format("%H:%M").to_string());
        self.usage.date_error = None;
        self.usage.open_dropdown = Some(UsageDropdownKind::DateRange);
    }

    pub fn shift_usage_calendar_month(&mut self, delta: i32) {
        // Clamp the month as a single value, so January at the lower
        // bound cannot jump forward to December of that same year.
        let current = self.usage.cal_year * 12 + self.usage.cal_month as i32 - 1;
        let target = current
            .saturating_add(delta)
            .clamp(2020 * 12, 2099 * 12 + 11);
        self.usage.cal_year = target / 12;
        self.usage.cal_month = (target % 12 + 1) as u32;
    }

    pub fn pick_usage_calendar_day(&mut self, year: i32, month: u32, day: u32) {
        let formatted = format!("{year:04}-{month:02}-{day:02}");
        match self.usage.date_field {
            UsageDateField::Start => {
                self.usage.start_date_edit.replace_text(&formatted);
                self.usage.date_field = UsageDateField::End;
            }
            UsageDateField::End => {
                self.usage.end_date_edit.replace_text(&formatted);
                self.usage.custom_live_end = false;
                self.usage.date_field = UsageDateField::Start;
            }
        }
        self.usage.date_error = None;
    }

    pub fn apply_usage_custom_range(&mut self) {
        use chrono::{Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
        let parse_local_ms = |date_s: &str, time_s: &str, default_time: NaiveTime| -> Option<i64> {
            let d = NaiveDate::parse_from_str(date_s.trim(), "%Y-%m-%d").ok()?;
            let trimmed_t = time_s.trim();
            let t = if trimmed_t.is_empty() {
                default_time
            } else {
                NaiveTime::parse_from_str(trimmed_t, "%H:%M")
                    .or_else(|_| NaiveTime::parse_from_str(trimmed_t, "%H:%M:%S"))
                    .ok()?
            };
            let ndt = NaiveDateTime::new(d, t);
            match Local.from_local_datetime(&ndt) {
                LocalResult::Single(dt) => Some(dt.timestamp_millis()),
                LocalResult::Ambiguous(a, _) => Some(a.timestamp_millis()),
                LocalResult::None => None,
            }
        };

        let Some(start_ms) = parse_local_ms(
            &self.usage.start_date_edit.text,
            &self.usage.start_time_edit.text,
            NaiveTime::from_hms_opt(0, 0, 0).expect("valid midnight"),
        ) else {
            self.usage.date_error = Some("开始日期或时间格式无效（需 YYYY-MM-DD / HH:MM）".into());
            return;
        };

        let end_ms = if self.usage.custom_live_end {
            crate::state::now_unix_ms()
        } else {
            let Some(e) = parse_local_ms(
                &self.usage.end_date_edit.text,
                &self.usage.end_time_edit.text,
                NaiveTime::from_hms_opt(23, 59, 59).expect("valid end of day"),
            ) else {
                self.usage.date_error =
                    Some("结束日期或时间格式无效（需 YYYY-MM-DD / HH:MM）".into());
                return;
            };
            // A blank time means the whole final day. RPC ends are exclusive.
            if self.usage.end_time_edit.text.trim().is_empty() {
                e.saturating_add(1_000)
            } else {
                e
            }
        };

        if end_ms <= start_ms {
            self.usage.date_error = Some("结束时间必须晚于开始时间".into());
            return;
        }

        self.usage.custom_start_ms = Some(start_ms);
        self.usage.custom_end_ms = if self.usage.custom_live_end {
            None
        } else {
            Some(end_ms)
        };
        self.usage.range = UsageRange::Custom;
        self.usage.date_error = None;
        self.usage.open_dropdown = None;
        self.usage.page = 0;
        self.usage.hovered_bucket = None;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    pub fn set_usage_provider_filter(&mut self, provider: Option<String>) {
        self.usage.open_dropdown = None;
        if self.usage.provider_filter == provider {
            return;
        }
        self.usage.provider_filter = provider;
        self.usage.instance_filter = None;
        self.usage.model_filter = None;
        self.usage.page = 0;
        self.usage.hovered_bucket = None;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    pub fn set_usage_instance_filter(&mut self, instance_id: Option<String>) {
        self.usage.open_dropdown = None;
        if self.usage.instance_filter == instance_id {
            return;
        }
        self.usage.instance_filter = instance_id;
        self.usage.model_filter = None;
        self.usage.page = 0;
        self.usage.hovered_bucket = None;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    pub fn set_usage_model_filter(&mut self, model_id: Option<String>) {
        self.usage.open_dropdown = None;
        if self.usage.model_filter == model_id {
            return;
        }
        self.usage.model_filter = model_id;
        self.usage.page = 0;
        self.usage.hovered_bucket = None;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    pub fn set_usage_search_query_immediate(&mut self, query: impl Into<String>) {
        let q = query.into();
        let trimmed = q.trim().to_owned();
        self.usage.search_edit.replace_text(&trimmed);
        self.usage.last_submitted_query = trimmed;
        self.usage.last_search_edit_at = None;
        self.usage.page = 0;
        self.usage.selected_log_id = None;
        self.usage.open_dropdown = None;
        self.request_usage_summary(false);
    }

    pub fn submit_usage_search(&mut self) {
        let trimmed = self.usage.search_edit.text.trim().to_owned();
        if trimmed == self.usage.last_submitted_query {
            self.usage.last_search_edit_at = None;
            return;
        }
        self.usage.last_submitted_query = trimmed;
        self.usage.last_search_edit_at = None;
        self.usage.page = 0;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    #[must_use]
    pub fn has_active_usage_filters(&self) -> bool {
        self.usage.provider_filter.is_some()
            || self.usage.instance_filter.is_some()
            || self.usage.model_filter.is_some()
            || !self.usage.search_edit.text.trim().is_empty()
    }

    pub fn reset_usage_filters(&mut self) {
        self.usage.provider_filter = None;
        self.usage.instance_filter = None;
        self.usage.model_filter = None;
        self.usage.clear_search();
        self.usage.page = 0;
        self.usage.selected_log_id = None;
        self.usage.open_dropdown = None;
        self.usage.hovered_bucket = None;
        self.request_usage_summary(false);
    }

    pub fn set_usage_log_sort(&mut self, sort_by: UsageLogSortBy) {
        self.usage.open_dropdown = None;
        if self.usage.sort_by == sort_by {
            return;
        }
        self.usage.sort_by = sort_by;
        self.usage.page = 0;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    pub fn set_usage_agg_sort(&mut self, sort_by: UsageAggSortBy) {
        self.usage.open_dropdown = None;
        self.usage.agg_sort_by = sort_by;
    }

    pub fn set_usage_page(&mut self, page: u32) {
        let total_pages = self.usage_total_pages();
        let clamped = page.min(total_pages.saturating_sub(1));
        if self.usage.page == clamped {
            return;
        }
        self.usage.page = clamped;
        self.usage.selected_log_id = None;
        self.request_usage_summary(false);
    }

    #[must_use]
    pub fn usage_total_pages(&self) -> u32 {
        let Some(ref s) = self.usage.summary else {
            return 1;
        };
        let ps = u64::from(s.page_size.max(1));
        s.total_log_count.div_ceil(ps).max(1) as u32
    }

    pub fn select_usage_log(&mut self, id: Option<String>) {
        self.usage.selected_log_id = id;
    }

    pub fn select_adjacent_usage_log(&mut self, delta: isize) -> bool {
        let Some(ref summary) = self.usage.summary else {
            return false;
        };
        if summary.recent_logs.is_empty() {
            return false;
        }
        let cur_idx = self
            .usage
            .selected_log_id
            .as_deref()
            .and_then(|id| summary.recent_logs.iter().position(|l| l.id == id));
        let next_idx = match cur_idx {
            Some(i) => {
                let target = (i as isize + delta).clamp(0, summary.recent_logs.len() as isize - 1);
                target as usize
            }
            None => 0,
        };
        let next_id = summary.recent_logs[next_idx].id.clone();
        if self.usage.selected_log_id.as_deref() == Some(next_id.as_str()) {
            return false;
        }
        self.usage.selected_log_id = Some(next_id);
        true
    }

    pub fn set_usage_refresh_interval(&mut self, secs: u64) {
        self.usage.refresh_interval_secs = secs;
        self.usage.last_auto_refresh_at = Instant::now();
        self.usage.open_dropdown = None;
    }

    /// Periodic poll for Usage page search-query debounce and optional auto-refresh (active ONLY
    /// while the user is viewing `PrimaryNav::Usage`).
    pub fn poll_usage_dashboard(&mut self) -> bool {
        if self.nav != PrimaryNav::Usage {
            return false;
        }
        if self.live_mode && self.usage.host_id.as_ref() != Some(&self.usage_host_id()) {
            self.open_usage_page();
            return true;
        }
        let mut changed = false;

        // Wait for a pause after the last edit, not after the first keystroke.
        let current_q = self.usage.search_edit.text.trim();
        if current_q != self.usage.last_submitted_query.as_str() {
            if self.usage.pending_search != current_q || self.usage.last_search_edit_at.is_none() {
                current_q.clone_into(&mut self.usage.pending_search);
                self.usage.last_search_edit_at = Some(Instant::now());
            } else if self
                .usage
                .last_search_edit_at
                .is_some_and(|since| since.elapsed() >= Duration::from_millis(280))
            {
                self.submit_usage_search();
                changed = true;
            }
        } else {
            self.usage.last_search_edit_at = None;
        }

        // 2. Auto-refresh timer while on Usage page (paused while editing custom date popover).
        if self.live_mode
            && self.usage.refresh_interval_secs > 0
            && !self.usage.loading
            && self.usage.open_dropdown != Some(UsageDropdownKind::DateRange)
            && self.usage.last_auto_refresh_at.elapsed()
                >= Duration::from_secs(self.usage.refresh_interval_secs)
        {
            self.usage.last_auto_refresh_at = Instant::now();
            match self.usage.top_tab {
                UsageTopTab::Analytics => {
                    self.request_usage_summary(false);
                    changed = true;
                }
                UsageTopTab::Quotas => {
                    changed |= self.request_host_quotas(self.usage_host_id(), false);
                }
            }
        }

        changed
    }

    /// Pins a specific instance ID (or `None` for automatic mode) to the bottom-rail usage ring.
    pub fn set_usage_ring_instance(&mut self, instance_id: Option<String>) {
        self.usage_ring_instance_id = instance_id.clone();
        self.usage.ring_menu_open = false;
        self.usage.open_dropdown = None;
        self.persist_ui_prefs();
        let label = match instance_id {
            Some(ref id) => {
                let name = self
                    .usage_host_agents()
                    .into_iter()
                    .find(|a| a.id == *id)
                    .map_or_else(|| id.clone(), |a| a.display_name);
                format!("圆环已固定显示：{name}")
            }
            None => "圆环已切换为自动模式".to_owned(),
        };
        self.show_toast(label);
    }

    /// Resolves the active remaining-quota ring state (`remaining_pct = 100 - used_percent`)
    /// following T3 Code remaining-quota semantics.
    #[must_use]
    pub fn resolve_usage_ring_state(&self) -> UsageRingDisplay {
        let now_ms = crate::state::now_unix_ms();
        // The icon rail is painted on every editor frame. Borrow enabled
        // instances here rather than cloning all their nested configuration.
        let slot = self.store.host_slot(&self.usage_host_id());
        let agents = || {
            slot.into_iter()
                .flat_map(|slot| slot.agents.iter())
                .filter(|agent| agent.enabled)
        };

        fn pick_critical_window(
            inst: &AgentInstanceOption,
            now_ms: i64,
        ) -> Option<&pigcode_protocol::AgentUsageWindow> {
            let limits = inst.usage_limits.as_ref()?;
            limits
                .windows
                .iter()
                .filter(|w| w.resets_at_ms.is_none_or(|ms| ms > now_ms))
                .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
                .or_else(|| limits.windows.first())
        }

        let (chosen, is_auto): (Option<&AgentInstanceOption>, bool) =
            if let Some(pinned_id) = self.usage_ring_instance_id.as_deref() {
                let pinned = agents().find(|a| a.id == pinned_id);
                if pinned.is_some() {
                    (pinned, false)
                } else {
                    (None, true)
                }
            } else {
                (None, true)
            };

        let target = if let Some(inst) = chosen {
            Some(inst)
        } else {
            // Auto mode: prefer active thread/composer instance if it has quota windows,
            // otherwise fall back to the enabled instance with the highest used_percent (lowest remaining).
            let active_id = self.active_thread_instance_id();
            let active_with_quota = active_id.as_deref().and_then(|aid| {
                agents().find(|a| a.id == aid && pick_critical_window(a, now_ms).is_some())
            });
            active_with_quota
                .or_else(|| {
                    agents()
                        .filter_map(|a| {
                            pick_critical_window(a, now_ms).map(|w| (a, w.used_percent))
                        })
                        .max_by(|(_, ua), (_, ub)| ua.total_cmp(ub))
                        .map(|(a, _)| a)
                })
                .or_else(|| {
                    active_id
                        .as_deref()
                        .and_then(|aid| agents().find(|a| a.id == aid))
                })
                .or_else(|| agents().next())
        };

        let Some(inst) = target else {
            return UsageRingDisplay {
                remaining_pct: None,
                instance_id: None,
                instance_name: "用量".to_owned(),
                window_label: None,
                resets_at_ms: None,
                is_auto,
                accent_color: None,
            };
        };

        let win = pick_critical_window(inst, now_ms);
        let remaining_pct =
            win.map(|w| (100.0 - w.used_percent.clamp(0.0, 100.0)).clamp(0.0, 100.0) as f32);
        UsageRingDisplay {
            remaining_pct,
            instance_id: Some(inst.id.clone()),
            instance_name: inst.display_name.clone(),
            window_label: win.map(|w| w.label.clone()),
            resets_at_ms: win.and_then(|w| w.resets_at_ms),
            is_auto,
            accent_color: inst.accent_color.clone(),
        }
    }

    /// Resolves the Agent instance ID for the currently active thread or New Thread composer.
    #[must_use]
    pub fn active_thread_instance_id(&self) -> Option<String> {
        if let HomeView::Thread(tid) = &self.home_view
            && let Some(th) = self.store.thread(&ThreadId(tid.clone()))
        {
            return Some(
                th.default_instance_id
                    .clone()
                    .unwrap_or_else(|| th.default_agent_id.clone()),
            );
        }
        self.selected_instance_id.clone()
    }

    /// Resolves current context window occupancy and cumulative token/cost telemetry for the
    /// active conversation thread, enriching missing `context_window` values from the host's
    /// discovered model catalog (`AgentModelOption.context_window`).
    #[must_use]
    pub fn active_thread_context_usage(&self) -> Option<pigcode_protocol::ThreadContextUsage> {
        let HomeView::Thread(tid) = &self.home_view else {
            return None;
        };
        let mut usage = self
            .store
            .timeline(&ThreadId(tid.clone()))?
            .context_usage
            .clone()?;
        if usage.context_used_tokens == 0
            && usage.total_input_tokens == 0
            && usage.total_output_tokens == 0
        {
            return None;
        }
        if usage.context_window.is_none()
            && let Some(th) = self.store.thread(&ThreadId(tid.clone()))
        {
            let target_model = usage
                .model_id
                .as_deref()
                .or(th.last_model_id.as_deref())
                .map(|m| m.trim().to_ascii_lowercase());
            if let (Some(target), Some(slot)) = (target_model, self.store.host_slot(&th.host_id)) {
                let target_base = target.rsplit('/').next().unwrap_or(&target);
                let preferred_inst = th
                    .default_instance_id
                    .as_deref()
                    .unwrap_or(th.default_agent_id.as_str());
                let find_ctx = |inst: &AgentInstanceOption| -> Option<u64> {
                    inst.models.iter().find_map(|m| {
                        let mid = m.id.trim().to_ascii_lowercase();
                        let mbase = mid.rsplit('/').next().unwrap_or(&mid);
                        if mid == target || mbase == target_base {
                            m.context_window.filter(|&w| w > 0).map(u64::from)
                        } else {
                            None
                        }
                    })
                };
                usage.context_window = slot
                    .agents
                    .iter()
                    .find(|a| a.id == preferred_inst)
                    .and_then(find_ctx)
                    .or_else(|| slot.agents.iter().find_map(find_ctx));
            }
        }
        Some(usage)
    }

    /// Resolves the active thread's Agent instance metadata (for `ThreadDetails` remaining quota block).
    #[must_use]
    pub fn active_thread_agent_option(&self) -> Option<AgentInstanceOption> {
        let iid = self.active_thread_instance_id()?;
        let host_id = if let HomeView::Thread(tid) = &self.home_view
            && let Some(th) = self.threads.iter().find(|t| t.id == *tid)
        {
            HostId(th.host_id.clone())
        } else {
            HostId(self.selected_host_id.clone())
        };
        self.store
            .host_slot(&host_id)
            .and_then(|slot| slot.agents.iter().find(|a| a.id == iid).cloned())
    }

    /// Returns persisted Layer 2 global/project Agent defaults for `host_id`.
    #[must_use]
    pub fn active_agent_defaults(&self, host_id: &str) -> AgentDefaultsConfig {
        self.agent_defaults_by_host
            .get(host_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Updates global default Agent/model selection on the active Settings host.
    pub fn set_global_default_selection(&mut self, selection: Option<AgentModelSelection>) {
        self.general_defaults_menu = None;
        let host_id = self.settings_target_host_id();
        if !self.live_mode {
            let entry = self.agent_defaults_by_host.entry(host_id.0).or_default();
            entry.default_selection = selection;
            self.show_toast("已更新全局默认 Agent");
            return;
        }
        self.send_bridge(BridgeCommand::AgentDefaultsSet {
            host_id,
            params: AgentDefaultsSetParams {
                project_availability: None,
                default_selection: Some(selection),
                fallback_selection: None,
                project_id: None,
                project_selection: None,
            },
        });
    }

    /// Updates global quota-exhaustion fallback Agent/model selection on the active Settings host.
    pub fn set_fallback_selection(&mut self, selection: Option<AgentModelSelection>) {
        self.general_defaults_menu = None;
        let host_id = self.settings_target_host_id();
        if !self.live_mode {
            let entry = self.agent_defaults_by_host.entry(host_id.0).or_default();
            entry.fallback_selection = selection;
            self.show_toast("已更新自动回退 Agent");
            return;
        }
        self.send_bridge(BridgeCommand::AgentDefaultsSet {
            host_id,
            params: AgentDefaultsSetParams {
                project_availability: None,
                default_selection: None,
                fallback_selection: Some(selection),
                project_id: None,
                project_selection: None,
            },
        });
    }

    /// Updates or clears a per-project default Agent override (`selection = None` follows global).
    pub fn set_project_default_override(
        &mut self,
        host_id: &str,
        project_id: &str,
        selection: Option<AgentModelSelection>,
    ) {
        self.sidebar_context_menu = None;
        self.sidebar_project_defaults_submenu_open = false;
        if !self.live_mode {
            let entry = self
                .agent_defaults_by_host
                .entry(host_id.to_owned())
                .or_default();
            if let Some(sel) = selection {
                entry.project_overrides.insert(project_id.to_owned(), sel);
                self.show_toast("已设置项目默认 Agent");
            } else {
                entry.project_overrides.remove(project_id);
                self.show_toast("已恢复跟随全局默认 Agent");
            }
            return;
        }
        self.send_bridge(BridgeCommand::AgentDefaultsSet {
            host_id: HostId(host_id.to_owned()),
            params: AgentDefaultsSetParams {
                project_availability: None,
                default_selection: None,
                fallback_selection: None,
                project_id: Some(ProjectId(project_id.to_owned())),
                project_selection: selection,
            },
        });
    }

    /// Requests fresh `thread.draftOptions(projectId)` from the selected host so project overrides
    /// and quota auto-fallback evaluate cleanly for New Thread.
    pub fn request_draft_options_for_active_project(&mut self) {
        if !self.live_mode || self.selected_host_id.is_empty() {
            return;
        }
        self.send_bridge(BridgeCommand::FetchDraftOptions {
            host_id: HostId(self.selected_host_id.clone()),
            project_id: self.selected_project_id.clone().map(ProjectId),
        });
    }

    /// Returns the active quota auto-fallback notice on New Thread unless dismissed.
    #[must_use]
    pub fn active_draft_fallback_notice(&self) -> Option<&AgentFallbackNotice> {
        let notice = self.draft_fallback_notice.as_ref()?;
        let key = format!(
            "{}:{}:{}",
            notice.from_instance_id, notice.to_instance_id, notice.window_label
        );
        if self.draft_fallback_dismissed_key.as_deref() == Some(key.as_str()) {
            return None;
        }
        Some(notice)
    }

    pub fn dismiss_draft_fallback_notice(&mut self) {
        if let Some(notice) = &self.draft_fallback_notice {
            self.draft_fallback_dismissed_key = Some(format!(
                "{}:{}:{}",
                notice.from_instance_id, notice.to_instance_id, notice.window_label
            ));
        }
    }

    /// Opens the T3 Code step-by-step `添加 Agent` modal wizard at Step 1 (`选择类型`).
    pub fn open_add_agent_wizard(&mut self) {
        self.settings.pending_confirm_delete_agent_id = None;
        self.settings.agent_version_picker_open = false;
        self.settings.agent_setup.clear_drafts();
        self.settings.acp_registry_search_edit = Default::default();
        self.settings.new_instance_draft =
            NewInstanceDraft::for_provider(MultiInstanceProvider::Codex);
        self.request_agent_catalog();
        let mut custom = CustomAcpDraft::default();
        custom
            .env_rows
            .push(SecretKvRow::new(1, "", "", false, false));
        custom.next_env_id = 2;
        self.settings.custom_acp = custom;
        self.settings.add_agent_wizard = AddAgentWizardState {
            open: true,
            step: AddAgentWizardStep::SelectType,
            more_sources_open: false,
            more_sources_tab: AddAgentMoreSourceTab::OfficialRegistry,
            custom_dir_open: false,
            created_instance_id: None,
            awaiting_creation: false,
        };
    }

    pub fn adds_default_agent_slot(&self, slot: DefaultAgentSlot) -> bool {
        !slot.enabled_by_default && !self.settings.agents.iter().any(|agent| agent.id == slot.id)
    }

    /// Selects the creation path for the chosen Agent on the active Host.
    pub fn wizard_confirm_agent_type(&mut self) {
        let provider = self.settings.new_instance_draft.provider;
        if self.settings.agent_setup.legacy
            && let Some(slot) = provider
                .default_agent_slot()
                .filter(|slot| self.adds_default_agent_slot(*slot))
        {
            self.activate_default_agent(slot);
        } else {
            self.wizard_advance_from_select_type();
        }
    }

    /// Opens the existing ACP form for additional instances of an optional CLI.
    pub fn wizard_add_optional_agent(&mut self, slot: DefaultAgentSlot) {
        if self.adds_default_agent_slot(slot) {
            self.activate_default_agent(slot);
            return;
        }

        let prefix = slot.id.strip_suffix("-acp").unwrap_or(slot.id);
        let (_, name) = self.suggest_agent_identity(prefix, slot.display_name);
        self.open_custom_acp_create();
        let draft = &mut self.settings.custom_acp;
        draft.preset_id = slot.preset_id.map(ToOwned::to_owned);
        draft.display_name_edit.replace_text(&name);
        draft.command_edit.replace_text(slot.cli);
        draft.args_edit.replace_text("acp");
    }

    /// Enables the default CLI instance on the selected Host.
    fn activate_default_agent(&mut self, slot: DefaultAgentSlot) {
        self.close_add_agent_wizard();
        if self
            .settings
            .agents
            .iter()
            .any(|agent| agent.id == slot.id && agent.enabled)
        {
            self.select_agent_instance(slot.id);
            return;
        }
        if !self.live_mode {
            if let Some(agent) = self
                .settings
                .agents
                .iter_mut()
                .find(|agent| agent.id == slot.id)
            {
                agent.enabled = true;
                agent.customized = true;
            } else {
                self.settings.agents.push(AgentConfigItem {
                    driver_kind: None,
                    id: slot.id.into(),
                    agent_id: slot.agent_id.into(),
                    name: slot.display_name.into(),
                    enabled: true,
                    origin: Some(AgentInstanceOrigin::BuiltinDefault),
                    binary_path: slot.cli.into(),
                    preset_id: slot.preset_id.map(ToOwned::to_owned),
                    customized: true,
                    ..AgentConfigItem::default()
                });
            }
            self.sync_sample_agent_to_store(slot.id);
            self.select_agent_instance(slot.id);
            return;
        }
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id: self.settings_target_host_id(),
            instance_id: Some(slot.id.into()),
            agent_id: slot.agent_id.into(),
            display_name: None,
            config: serde_json::json!({ "enabled": true }),
            silent: false,
            select_after_save: true,
        });
    }

    /// Closes the `添加 Agent` modal wizard cleanly, cancelling any in-progress Step 4 login.
    pub fn close_add_agent_wizard(&mut self) {
        if self.settings.add_agent_wizard.step == AddAgentWizardStep::Authenticate {
            if let Some(flow) = &self.settings.agent_auth_flow {
                let in_progress = matches!(
                    flow.phase,
                    AgentAuthPhase::Starting
                        | AgentAuthPhase::AwaitingBrowser
                        | AgentAuthPhase::AwaitingCode
                        | AgentAuthPhase::Verifying
                );
                if in_progress {
                    self.cancel_agent_auth();
                }
            }
            self.settings.agent_auth_flow = None;
            self.settings.pending_auto_auth_instance_id = None;
        }
        self.settings.agent_setup.clear_drafts();
        self.settings.new_instance_draft = NewInstanceDraft::default();
        self.settings.custom_acp = CustomAcpDraft::default();
        self.settings.add_agent_wizard.open = false;
        self.settings.add_agent_wizard.awaiting_creation = false;
        self.settings.custom_acp.open = false;
    }

    /// Toggles the collapsible `更多来源（官方 ACP 目录 / 自定义命令）` drawer on Step 1.
    pub fn wizard_toggle_more_sources(&mut self) {
        let next = !self.settings.add_agent_wizard.more_sources_open;
        self.settings.add_agent_wizard.more_sources_open = next;
        if !next && !self.settings.agent_setup.legacy {
            self.settings.agent_setup.preparing = None;
            if matches!(
                self.settings.new_instance_draft.provider,
                MultiInstanceProvider::Kiro
                    | MultiInstanceProvider::Fx
                    | MultiInstanceProvider::Acp
            ) && let Some(first) = self
                .settings
                .agent_setup
                .catalog
                .as_ref()
                .and_then(|c| c.drivers.iter().find(|d| d.featured))
                .and_then(|d| MultiInstanceProvider::from_driver(&d.driver_kind))
            {
                self.select_new_instance_provider(first);
            }
        }
        if next
            && self.settings.add_agent_wizard.more_sources_tab
                == AddAgentMoreSourceTab::OfficialRegistry
            && self.live_mode
            && self.settings.acp_registry_entries.is_empty()
            && !self.settings.acp_registry_loading
        {
            self.refresh_acp_registry(false);
        }
    }

    /// Switches the active tab inside Step 1's `更多来源` drawer.
    pub fn wizard_select_more_sources_tab(&mut self, tab: AddAgentMoreSourceTab) {
        self.settings.agent_setup.preparing = None;
        self.settings.new_instance_draft.error = None;
        self.settings.add_agent_wizard.more_sources_tab = tab;
        self.settings.custom_acp.open = tab == AddAgentMoreSourceTab::CustomCommand;
        if tab != AddAgentMoreSourceTab::CustomCommand
            && self.live_mode
            && self.settings.acp_registry_entries.is_empty()
            && !self.settings.acp_registry_loading
        {
            self.refresh_acp_registry(false);
        }
    }

    /// Handles picking an Official ACP Registry entry inside Step 1's `更多来源` drawer:
    /// maps core multi-instance providers directly into Step 2 (`命名与标识`), or installs/opens
    /// standalone registry agents smoothly.
    pub fn wizard_pick_registry_entry(&mut self, entry_id: &str) {
        let low = entry_id.to_ascii_lowercase();
        let mapped_provider = if low.contains("claude") {
            Some(MultiInstanceProvider::Claude)
        } else if low.contains("antigravity") || low.contains("agy") {
            Some(MultiInstanceProvider::Antigravity)
        } else if low.contains("codex") {
            Some(MultiInstanceProvider::Codex)
        } else if low.contains("opencode") {
            Some(MultiInstanceProvider::OpenCode)
        } else {
            None
        };
        let entry_snapshot = self
            .settings
            .acp_registry_entries
            .iter()
            .find(|e| e.id == entry_id)
            .cloned();

        if let Some(entry) = entry_snapshot {
            let busy = self
                .settings
                .acp_registry_installing_ids
                .contains(&entry.id)
                || entry
                    .installed_instance_id
                    .as_ref()
                    .is_some_and(|iid| self.settings.acp_registry_installing_ids.contains(iid));
            if busy || entry.distribution_kind == pigcode_protocol::AcpDistributionKind::Unsupported
            {
                return;
            }
            if !self.settings.agent_setup.legacy {
                if let Some(inst) = entry.installed_instance_id {
                    self.close_add_agent_wizard();
                    self.select_agent_instance(&inst);
                } else {
                    self.prepare_registry_agent(&entry.id);
                }
                return;
            }
            if entry.installed_instance_id.is_none() {
                self.install_acp_registry_entry(&entry.id, Some(entry.name.clone()), None);
                if !self.live_mode {
                    self.settings.add_agent_wizard.open = false;
                }
                return;
            }
            if let Some(provider) = mapped_provider {
                let (suggested_id, suggested_name) = self.suggest_next_instance_identity(provider);
                let accent = self.pick_unused_accent_color();
                let mut draft = NewInstanceDraft::for_provider(provider);
                draft.display_name_edit.replace_text(&suggested_name);
                draft.instance_id_edit.replace_text(&suggested_id);
                draft.accent_color = accent;
                self.settings.new_instance_draft = draft;
                self.settings.add_agent_wizard.more_sources_open = false;
                self.settings.add_agent_wizard.step = AddAgentWizardStep::Identity;
                return;
            }
            if let Some(inst_id) = entry.installed_instance_id {
                self.settings.add_agent_wizard.open = false;
                self.select_agent_instance(&inst_id);
            }
        }
    }

    /// Advances the modal wizard from Step 1 (`选择类型`) to Step 2 (`命名与标识`).
    pub fn wizard_advance_from_select_type(&mut self) {
        let provider = self.settings.new_instance_draft.provider;
        let (suggested_id, suggested_name) = self.suggest_next_instance_identity(provider);
        if self
            .settings
            .new_instance_draft
            .display_name_edit
            .text
            .trim()
            .is_empty()
        {
            self.settings
                .new_instance_draft
                .display_name_edit
                .replace_text(&suggested_name);
        }
        if self
            .settings
            .new_instance_draft
            .instance_id_edit
            .text
            .trim()
            .is_empty()
        {
            self.settings
                .new_instance_draft
                .instance_id_edit
                .replace_text(&suggested_id);
        }
        if !self.settings.agent_setup.legacy {
            self.sync_agent_identity();
        }
        self.settings.new_instance_draft.error = None;
        self.settings.add_agent_wizard.more_sources_open = false;
        self.settings.add_agent_wizard.step = AddAgentWizardStep::Identity;
    }

    /// Validates Step 2 (`命名与标识`) and advances the modal wizard to Step 3 (`认证与配置`).
    pub fn wizard_advance_from_identity(&mut self) {
        if self.settings.add_agent_wizard.awaiting_creation {
            return;
        }
        if !self.settings.agent_setup.legacy {
            if let Some(message) = self.agent_identity_error() {
                self.settings.new_instance_draft.error = Some(message);
                return;
            }
            self.settings.new_instance_draft.error = None;
            if self.settings.new_instance_draft.provider == MultiInstanceProvider::Acp {
                self.submit_acp_identity();
                return;
            }
            self.settings.add_agent_wizard.step = AddAgentWizardStep::AuthConfig;
            return;
        }

        let provider = self.settings.new_instance_draft.provider;
        let display_name = self
            .settings
            .new_instance_draft
            .display_name_edit
            .text
            .trim()
            .to_owned();
        if display_name.is_empty() {
            self.settings.new_instance_draft.error = Some(format!(
                "请填写显示名称（例如：{} · 工作）",
                provider.short_name()
            ));
            return;
        }
        if self.settings.new_instance_draft.custom_id_edited {
            let raw_id = self
                .settings
                .new_instance_draft
                .instance_id_edit
                .text
                .trim()
                .to_ascii_lowercase();
            if !raw_id.is_empty() {
                if DefaultAgentSlot::find(&raw_id).is_some() {
                    self.settings.new_instance_draft.error = Some("此 ID 保留给默认实例".into());
                    return;
                }
                if !is_valid_instance_slug(&raw_id) {
                    self.settings.new_instance_draft.error = Some(
                        "实例 ID 仅支持小写英文字母、数字、连字符（-）与下划线（_），且需以字母或数字开头"
                            .into(),
                    );
                    return;
                }
                if self
                    .settings
                    .agents
                    .iter()
                    .any(|a| a.id.eq_ignore_ascii_case(&raw_id))
                {
                    self.settings.new_instance_draft.error =
                        Some(format!("实例 ID「{raw_id}」已存在，请更换其他 ID"));
                    return;
                }
            }
        }
        self.settings.new_instance_draft.error = None;
        self.settings.add_agent_wizard.step = AddAgentWizardStep::AuthConfig;
    }

    /// Jumps back to an earlier completed wizard step via the breadcrumb bar.
    pub fn wizard_go_to_step(&mut self, target: AddAgentWizardStep) {
        if self.settings.add_agent_wizard.awaiting_creation
            || self.settings.add_agent_wizard.step == AddAgentWizardStep::Authenticate
        {
            return;
        }
        let rank = |s: AddAgentWizardStep| match s {
            AddAgentWizardStep::SelectType => 0,
            AddAgentWizardStep::Identity => 1,
            AddAgentWizardStep::AuthConfig => 2,
            AddAgentWizardStep::Authenticate => 3,
        };
        if rank(target) < rank(self.settings.add_agent_wizard.step) {
            if target == AddAgentWizardStep::SelectType {
                self.settings.agent_setup.managed = None;
            }
            if target == AddAgentWizardStep::SelectType
                && matches!(
                    self.settings.new_instance_draft.provider,
                    MultiInstanceProvider::Acp
                        | MultiInstanceProvider::Kiro
                        | MultiInstanceProvider::Fx
                )
            {
                self.settings.add_agent_wizard.more_sources_open = true;
            }
            self.settings.new_instance_draft.error = None;
            self.settings.add_agent_wizard.step = target;
        }
    }

    /// Populates `settings.agent_detail` losslessly from the selected `AgentConfigItem`.
    /// When `force == false`, skips overwriting if the draft already belongs to `instance_id` and
    /// currently has unsaved user edits.
    pub fn sync_agent_detail_from_item(&mut self, instance_id: &str, force: bool) {
        if !force
            && self.settings.agent_detail.instance_id == instance_id
            && self.is_agent_detail_dirty()
        {
            return;
        }
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let summary = agent.config_summary.clone();
        let command = summary
            .as_ref()
            .and_then(|s| s.command.clone())
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| agent.binary_path.clone());
        let args = summary
            .as_ref()
            .map(|s| join_cli_args(&s.args))
            .unwrap_or_default();
        let config_dir = summary
            .as_ref()
            .and_then(|s| s.config_dir.clone())
            .unwrap_or_default();
        let shadow_home = summary
            .as_ref()
            .and_then(|s| s.shadow_home.clone())
            .or_else(|| agent.shadow_home.clone())
            .unwrap_or_default();
        let gcp_project = summary
            .as_ref()
            .and_then(|s| s.gcp_project.clone())
            .or_else(|| agent.gcp_project.clone())
            .unwrap_or_default();
        let gcp_location = summary
            .as_ref()
            .and_then(|s| s.gcp_location.clone())
            .or_else(|| agent.gcp_location.clone())
            .unwrap_or_default();
        let auth_method = summary
            .as_ref()
            .and_then(|s| s.auth_method_id.clone())
            .unwrap_or_default();
        let live_only = summary.as_ref().is_some_and(|s| s.live_only);

        let provider = MultiInstanceProvider::from_agent(&agent);
        let env_ref = summary.as_ref().map(|s| &s.env);
        let secret_keys_ref: &[String] = summary
            .as_ref()
            .map(|s| s.secret_env_keys.as_slice())
            .unwrap_or(&[]);

        let antigravity_auth_mode =
            AntigravityAuthMode::from_method_id(if auth_method.is_empty() {
                if secret_keys_ref
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case("GEMINI_API_KEY"))
                {
                    Some("gemini-api-key")
                } else if secret_keys_ref
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case("GOOGLE_API_KEY"))
                    || !gcp_project.is_empty()
                {
                    Some("agent-platform")
                } else {
                    None
                }
            } else {
                Some(auth_method.as_str())
            });

        let has_claude_gateway = env_ref
            .and_then(|m| m.get("ANTHROPIC_BASE_URL"))
            .is_some_and(|v| !v.trim().is_empty())
            || secret_keys_ref.iter().any(|k| {
                k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                    || k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
            })
            || agent.has_api_key;
        let claude_auth_mode = if has_claude_gateway {
            ClaudeAuthMode::ApiKeyGateway
        } else {
            ClaudeAuthMode::OAuth
        };

        let has_codex_gateway = env_ref
            .and_then(|m| m.get("OPENAI_BASE_URL"))
            .is_some_and(|v| !v.trim().is_empty())
            || secret_keys_ref
                .iter()
                .any(|k| k.eq_ignore_ascii_case("OPENAI_API_KEY"))
            || auth_method.eq_ignore_ascii_case("openai-api-key");
        let codex_auth_mode = if has_codex_gateway {
            CodexAuthMode::ApiKeyGateway
        } else {
            CodexAuthMode::ChatGpt
        };

        let auth_base_url = match provider {
            Some(MultiInstanceProvider::Claude) => env_ref
                .and_then(|m| m.get("ANTHROPIC_BASE_URL"))
                .cloned()
                .unwrap_or_default(),
            Some(MultiInstanceProvider::Codex) => env_ref
                .and_then(|m| m.get("OPENAI_BASE_URL"))
                .cloned()
                .unwrap_or_default(),
            _ => String::new(),
        };
        let claude_gateway_preset = if provider == Some(MultiInstanceProvider::Claude) {
            detect_claude_gateway_preset(&auth_base_url, secret_keys_ref).to_owned()
        } else {
            "anthropic".to_owned()
        };

        let same_agent = self.settings.agent_detail.instance_id == instance_id;
        let keep_advanced = same_agent && self.settings.agent_detail.advanced_open;
        let keep_filter = if same_agent {
            self.settings.agent_detail.model_filter_edit.text.clone()
        } else {
            String::new()
        };
        let mut draft = AgentDetailDraft {
            claude_compaction: crate::state::ClaudeCompactionDraft::from_config(summary.as_ref()),
            server_url_edit: rune::TextEdit::new(
                summary
                    .as_ref()
                    .and_then(|s| s.server_url.as_deref())
                    .unwrap_or_default(),
            ),
            literal_args: summary
                .iter()
                .flat_map(|cfg| cfg.args.iter().map(rune::TextEdit::new))
                .collect(),
            instance_id: agent.id.clone(),
            display_name_edit: rune::TextEdit::new(&agent.name),
            command_edit: rune::TextEdit::new(&command),
            args_edit: rune::TextEdit::new(&args),
            config_dir_edit: rune::TextEdit::new(&config_dir),
            shadow_home_edit: rune::TextEdit::new(&shadow_home),
            auth_method_edit: rune::TextEdit::new(&auth_method),
            antigravity_auth_mode,
            claude_auth_mode,
            codex_auth_mode,
            claude_gateway_preset,
            auth_base_url_edit: rune::TextEdit::new(&auth_base_url),
            auth_api_key_edit: rune::TextEdit::new(""),
            gcp_project_edit: rune::TextEdit::new(&gcp_project),
            gcp_location_edit: rune::TextEdit::new(&gcp_location),
            auth_error: None,
            live_only,
            advanced_open: keep_advanced || !auth_method.is_empty() || live_only,
            model_filter_edit: rune::TextEdit::new(&keep_filter),
            ..AgentDetailDraft::default()
        };
        let mut next_id = 1u64;
        if let Some(summary) = summary {
            for (k, v) in summary.env {
                draft
                    .env_rows
                    .push(SecretKvRow::new(next_id, &k, &v, false, false));
                next_id += 1;
            }
            for k in summary.secret_env_keys {
                draft.original_secret_env_keys.push(k.clone());
                draft
                    .env_rows
                    .push(SecretKvRow::new(next_id, &k, "", true, true));
                next_id += 1;
            }
        }
        if draft.env_rows.is_empty() {
            draft
                .env_rows
                .push(SecretKvRow::new(next_id, "", "", false, false));
            next_id += 1;
        }
        draft.next_env_id = next_id;
        self.settings.agent_detail = draft;
    }

    /// Returns whether `settings.agent_detail` differs from the persisted `AgentConfigItem`.
    #[must_use]
    pub fn is_agent_detail_dirty(&self) -> bool {
        let draft = &self.settings.agent_detail;
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == draft.instance_id)
        else {
            return false;
        };
        let summary = agent.config_summary.as_ref();
        let orig_cmd = summary
            .and_then(|s| s.command.as_deref())
            .filter(|c| !c.trim().is_empty())
            .unwrap_or(agent.binary_path.as_str());
        let orig_args = summary.map(|s| join_cli_args(&s.args)).unwrap_or_default();
        let orig_cfg_dir = summary.and_then(|s| s.config_dir.as_deref()).unwrap_or("");
        let orig_shadow = summary
            .and_then(|s| s.shadow_home.as_deref())
            .or(agent.shadow_home.as_deref())
            .unwrap_or("");
        let orig_auth = summary
            .and_then(|s| s.auth_method_id.as_deref())
            .unwrap_or("");
        let orig_live_only = summary.is_some_and(|s| s.live_only);

        if (agent.agent_id == "claude" && draft.claude_compaction.changed(summary))
            || draft.server_url_edit.text.trim()
                != summary
                    .and_then(|s| s.server_url.as_deref())
                    .unwrap_or_default()
            || draft.display_name_edit.text.trim() != agent.name.trim()
            || draft.command_edit.text.trim() != orig_cmd.trim()
            || draft.args_edit.text.trim() != orig_args.trim()
            || (agent.literal_argv()
                && draft
                    .literal_args
                    .iter()
                    .map(|e| &e.text)
                    .ne(summary.into_iter().flat_map(|cfg| cfg.args.iter())))
            || draft.config_dir_edit.text.trim() != orig_cfg_dir.trim()
            || draft.shadow_home_edit.text.trim() != orig_shadow.trim()
            || draft.auth_method_edit.text.trim() != orig_auth.trim()
            || draft.live_only != orig_live_only
        {
            return true;
        }

        let mut plain_env = BTreeMap::new();
        let mut kept_secrets = Vec::new();
        for row in &draft.env_rows {
            let k = row.key_edit.text.trim();
            if k.is_empty() {
                continue;
            }
            let v = row.value_edit.text.as_str();
            if row.agent_secret() {
                if !v.is_empty() || row.clear_existing_secret {
                    return true;
                }
                if row.has_existing_secret {
                    kept_secrets.push(k.to_owned());
                }
            } else {
                plain_env.insert(k.to_owned(), v.to_owned());
            }
        }
        let orig_env = summary.map(|s| &s.env);
        if orig_env.map_or(!plain_env.is_empty(), |e| *e != plain_env) {
            return true;
        }
        kept_secrets.sort();
        kept_secrets.dedup();
        let mut orig_secrets = draft.original_secret_env_keys.clone();
        orig_secrets.sort();
        orig_secrets.dedup();
        kept_secrets != orig_secrets
    }

    pub fn add_agent_detail_env_row(&mut self) {
        let id = self.settings.agent_detail.next_env_id;
        self.settings.agent_detail.next_env_id = id.saturating_add(1);
        self.settings
            .agent_detail
            .env_rows
            .push(SecretKvRow::new(id, "", "", false, false));
    }

    pub fn remove_agent_detail_env_row(&mut self, row_id: u64) {
        self.settings
            .agent_detail
            .env_rows
            .retain(|r| r.id != row_id);
    }

    pub fn toggle_agent_detail_env_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .agent_detail
            .env_rows
            .iter_mut()
            .find(|r| r.id == row_id)
        {
            row.is_secret = !row.is_secret;
        }
    }

    pub fn toggle_agent_detail_env_clear_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .agent_detail
            .env_rows
            .iter_mut()
            .find(|r| r.id == row_id)
        {
            row.clear_existing_secret = !row.clear_existing_secret;
            if row.clear_existing_secret {
                row.value_edit.replace_text("");
            }
        }
    }

    /// Saves display name + launch command/args/configDir/env/secretEnv/ACP advanced options
    /// losslessly via `agent.configure`.
    pub fn save_agent_launch_config(&mut self) {
        let instance_id = self.settings.agent_detail.instance_id.clone();

        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let display_name = self
            .settings
            .agent_detail
            .display_name_edit
            .text
            .trim()
            .to_owned();
        if display_name.is_empty() {
            self.settings.agent_detail.error = Some("显示名称不能为空".into());
            return;
        }
        let compaction = if agent.agent_id == "claude" && self.claude_compaction_supported() {
            match self
                .settings
                .agent_detail
                .claude_compaction
                .patch(agent.config_summary.as_ref())
            {
                Ok(patch) => patch,
                Err(err) => {
                    self.settings.agent_detail.error = Some(err);
                    return;
                }
            }
        } else {
            serde_json::Map::new()
        };
        if agent.managed_codex() || agent.uses_legacy_slot(self.settings.agent_setup.legacy) {
            if !self.live_mode {
                if let Some(agent) = self
                    .settings
                    .agents
                    .iter_mut()
                    .find(|a| a.id == instance_id)
                {
                    agent.name = display_name;
                    agent.customized = true;
                }
                self.sync_sample_agent_to_store(&instance_id);
                self.sync_agent_detail_from_item(&instance_id, true);
                return;
            }
            self.send_bridge(BridgeCommand::AgentConfigure {
                host_id: self.settings_target_host_id(),
                instance_id: Some(instance_id),
                agent_id: agent.agent_id,
                display_name: Some(display_name),
                config: serde_json::json!({}),
                silent: false,
                select_after_save: true,
            });
            return;
        }
        let command = self
            .settings
            .agent_detail
            .command_edit
            .text
            .trim()
            .to_owned();
        if agent.custom_acp_settings() && command.is_empty() {
            self.settings.agent_detail.error = Some("ACP Agent 启动命令不能为空".into());
            return;
        }
        let args = if agent.literal_argv() {
            self.settings
                .agent_detail
                .literal_args
                .iter()
                .map(|item| item.text.clone())
                .collect()
        } else {
            split_cli_args(&self.settings.agent_detail.args_edit.text)
        };
        let config_dir = self
            .settings
            .agent_detail
            .config_dir_edit
            .text
            .trim()
            .to_owned();
        let shadow_home = self
            .settings
            .agent_detail
            .shadow_home_edit
            .text
            .trim()
            .to_owned();
        let auth_method = self
            .settings
            .agent_detail
            .auth_method_edit
            .text
            .trim()
            .to_owned();
        let live_only = self.settings.agent_detail.live_only;
        let is_codex =
            MultiInstanceProvider::from_agent(&agent) == Some(MultiInstanceProvider::Codex);

        if let Err(message) = SecretKvRow::validate_agent_env(&self.settings.agent_detail.env_rows)
        {
            self.settings.agent_detail.error = Some(message);
            return;
        }
        let mut env_map = BTreeMap::new();
        let mut secret_env_patch = serde_json::Map::new();
        let mut kept_secret_keys = HashSet::new();
        for row in &self.settings.agent_detail.env_rows {
            let k = row.key_edit.text.trim();
            if k.is_empty() {
                continue;
            }
            let v = row.value_edit.text.as_str();
            if row.agent_secret() {
                if !v.is_empty() {
                    secret_env_patch.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    kept_secret_keys.insert(k.to_owned());
                } else if row.clear_existing_secret {
                    secret_env_patch.insert(k.to_owned(), serde_json::Value::Null);
                } else if row.has_existing_secret {
                    kept_secret_keys.insert(k.to_owned());
                }
            } else {
                env_map.insert(k.to_owned(), v.to_owned());
            }
        }
        for orig_key in &self.settings.agent_detail.original_secret_env_keys {
            if !kept_secret_keys.contains(orig_key) && !secret_env_patch.contains_key(orig_key) {
                secret_env_patch.insert(orig_key.clone(), serde_json::Value::Null);
            }
        }

        self.settings.agent_detail.error = None;

        if !self.live_mode {
            let mut next_secret_keys: Vec<String> = kept_secret_keys.into_iter().collect();
            next_secret_keys.sort();
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.name = display_name.clone();
                slot.binary_path = command.clone();
                slot.customized = true;
                slot.config_dir = config_dir.clone();
                if is_codex {
                    slot.shadow_home = (!shadow_home.is_empty()).then_some(shadow_home.clone());
                }
                let prev_gcp_project = slot.gcp_project.clone();
                let prev_gcp_location = slot.gcp_location.clone();
                slot.config_summary = Some(AgentConfigSummary {
                    auto_compact_window: self
                        .settings
                        .agent_detail
                        .claude_compaction
                        .settings()
                        .ok()
                        .flatten(),
                    idle_compaction: (agent.agent_id == "claude")
                        .then_some(self.settings.agent_detail.claude_compaction.idle),
                    setup_mode: None,
                    server_url: None,
                    command: (!command.is_empty()).then_some(command),
                    args,
                    config_dir: (!config_dir.is_empty()).then_some(config_dir),
                    shadow_home: slot.shadow_home.clone(),
                    gcp_project: prev_gcp_project,
                    gcp_location: prev_gcp_location,
                    env: env_map,
                    secret_env_keys: next_secret_keys,
                    has_api_key: slot.has_api_key,
                    auth_method_id: (!auth_method.is_empty()).then_some(auth_method),
                    live_only,
                    resolved_binary_path: slot.resolved_binary_path.clone(),
                });
            }
            self.sync_sample_agent_to_store(&instance_id);
            self.sync_agent_detail_from_item(&instance_id, true);
            self.show_toast(format!("已保存 Agent「{display_name}」配置"));
            return;
        }

        let mut cfg = compaction;
        cfg.insert("displayName".into(), serde_json::json!(display_name));
        cfg.insert(
            "binaryPath".into(),
            if command.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::json!(command)
            },
        );
        if agent.agent_id == "opencode" {
            let url = self.settings.agent_detail.server_url_edit.text.trim();
            cfg.insert(
                "serverUrl".into(),
                if url.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(url)
                },
            );
        }
        if agent.editable_args() {
            cfg.insert("launchArgs".into(), serde_json::json!(args));
        }
        if agent.editable_dir() {
            cfg.insert(
                "configDir".into(),
                if config_dir.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(config_dir)
                },
            );
        }
        if is_codex {
            cfg.insert(
                "shadowHome".into(),
                if shadow_home.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(shadow_home)
                },
            );
        }
        cfg.insert("env".into(), serde_json::json!(env_map));
        if !secret_env_patch.is_empty() {
            cfg.insert(
                "secretEnv".into(),
                serde_json::Value::Object(secret_env_patch),
            );
        }
        if agent.custom_acp_settings() {
            cfg.insert(
                "authMethodId".into(),
                if auth_method.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(auth_method)
                },
            );
            cfg.insert("liveOnly".into(), serde_json::json!(live_only));
        }

        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id),
            agent_id: agent.agent_id,
            display_name: Some(display_name),
            config: serde_json::Value::Object(cfg),
            silent: false,
            select_after_save: false,
        });
    }

    /// Immediately persists `enabled` toggle via partial `agent.configure` patch.
    pub fn toggle_agent_enabled(&mut self, instance_id: &str) {
        let Some((agent_id, next_enabled)) = self
            .settings
            .agents
            .iter_mut()
            .find(|a| a.id == instance_id)
            .map(|a| {
                a.enabled = !a.enabled;
                a.customized = true;
                (a.agent_id.clone(), a.enabled)
            })
        else {
            return;
        };
        if !self.live_mode {
            self.sync_sample_agent_to_store(instance_id);
            self.ensure_selected_agent_valid();
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id,
            display_name: None,
            config: serde_json::json!({ "enabled": next_enabled }),
            silent: true,
            select_after_save: false,
        });
    }

    /// Immediately persists `accentColor` (`Some("#RRGGBB")` or `None` to clear).
    pub fn set_agent_accent_color(&mut self, instance_id: &str, color: Option<String>) {
        let normalized = color.map(|c| c.to_ascii_uppercase());
        let Some(agent_id) = self
            .settings
            .agents
            .iter_mut()
            .find(|a| a.id == instance_id)
            .map(|a| {
                a.accent_color = normalized.clone();
                a.customized = true;
                a.agent_id.clone()
            })
        else {
            return;
        };
        if !self.live_mode {
            self.sync_sample_agent_to_store(instance_id);
            return;
        }
        let host_id = self.settings_target_host_id();
        let val = match normalized {
            Some(hex) => serde_json::Value::String(hex),
            None => serde_json::Value::Null,
        };
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id,
            display_name: None,
            config: serde_json::json!({ "accentColor": val }),
            silent: true,
            select_after_save: false,
        });
    }

    /// Immediately persists `defaultModelId` via partial `agent.configure` patch (never writing literal `"default"`).
    pub fn set_agent_default_model(&mut self, instance_id: &str, model_id: Option<String>) {
        let cleaned = model_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"));
        let Some(agent_id) = self
            .settings
            .agents
            .iter_mut()
            .find(|a| a.id == instance_id)
            .map(|a| {
                a.default_model_id = cleaned.clone();
                for m in &mut a.models {
                    m.is_default = cleaned.as_deref() == Some(m.id.as_str());
                }
                a.customized = true;
                a.agent_id.clone()
            })
        else {
            return;
        };
        if !self.live_mode {
            self.sync_sample_agent_to_store(instance_id);
            self.ensure_selected_agent_valid();
            return;
        }
        let host_id = self.settings_target_host_id();
        let val = match cleaned {
            Some(mid) => serde_json::Value::String(mid),
            None => serde_json::Value::Null,
        };
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id,
            display_name: None,
            config: serde_json::json!({ "defaultModelId": val }),
            silent: true,
            select_after_save: false,
        });
    }

    /// Immediately toggles a model ID in `hiddenModels` and syncs to Model Picker.
    pub fn toggle_agent_hidden_model(&mut self, instance_id: &str, model_id: &str) {
        let Some((agent_id, hidden_models)) = self
            .settings
            .agents
            .iter_mut()
            .find(|a| a.id == instance_id)
            .map(|a| {
                if let Some(pos) = a.hidden_models.iter().position(|h| h == model_id) {
                    a.hidden_models.remove(pos);
                } else {
                    a.hidden_models.push(model_id.to_owned());
                }
                for m in &mut a.models {
                    m.enabled = !a.hidden_models.iter().any(|h| h == &m.id);
                }
                a.customized = true;
                (a.agent_id.clone(), a.hidden_models.clone())
            })
        else {
            return;
        };
        if !self.live_mode {
            self.sync_sample_agent_to_store(instance_id);
            self.ensure_selected_agent_valid();
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id,
            display_name: None,
            config: serde_json::json!({ "hiddenModels": hidden_models }),
            silent: true,
            select_after_save: false,
        });
    }

    /// Immediately adds a custom model ID to `customModels` on `instance_id`.
    pub fn add_agent_custom_model(&mut self, instance_id: &str, raw_model_id: String) {
        let model_id = raw_model_id.trim().to_owned();
        if model_id.is_empty() || model_id.eq_ignore_ascii_case("default") {
            self.show_toast("请输入有效的模型 ID");
            return;
        }
        let Some((agent_id, custom_models)) = self
            .settings
            .agents
            .iter_mut()
            .find(|a| a.id == instance_id)
            .map(|a| {
                if !a.custom_models.iter().any(|m| m == &model_id) {
                    a.custom_models.push(model_id.clone());
                }
                if !a.models.iter().any(|m| m.id == model_id) {
                    a.models.push(AgentModelItem {
                        id: model_id.clone(),
                        display_name: model_id.clone(),
                        is_default: false,
                        enabled: true,
                        is_custom: true,
                        context_window: None,
                        efforts: Vec::new(),
                        default_effort: None,
                    });
                }
                a.customized = true;
                (a.agent_id.clone(), a.custom_models.clone())
            })
        else {
            return;
        };
        self.settings.agent_detail.new_model_edit.replace_text("");
        if !self.live_mode {
            self.sync_sample_agent_to_store(instance_id);
            self.show_toast(format!("已添加自定义模型「{model_id}」"));
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id,
            display_name: None,
            config: serde_json::json!({ "customModels": custom_models }),
            silent: false,
            select_after_save: false,
        });
    }

    /// Immediately removes a user-added custom model ID from `customModels` on `instance_id`.
    pub fn remove_agent_custom_model(&mut self, instance_id: &str, model_id: &str) {
        let Some((agent_id, custom_models, hidden_models, reset_default)) = self
            .settings
            .agents
            .iter_mut()
            .find(|a| a.id == instance_id)
            .map(|a| {
                a.custom_models.retain(|m| m != model_id);
                a.hidden_models.retain(|m| m != model_id);
                a.models.retain(|m| !(m.id == model_id && m.is_custom));
                let reset_default = a.default_model_id.as_deref() == Some(model_id);
                if reset_default {
                    a.default_model_id = None;
                    for m in &mut a.models {
                        m.is_default = false;
                    }
                }
                a.customized = true;
                (
                    a.agent_id.clone(),
                    a.custom_models.clone(),
                    a.hidden_models.clone(),
                    reset_default,
                )
            })
        else {
            return;
        };
        if !self.live_mode {
            self.sync_sample_agent_to_store(instance_id);
            self.ensure_selected_agent_valid();
            return;
        }
        let mut cfg = serde_json::Map::new();
        cfg.insert("customModels".into(), serde_json::json!(custom_models));
        cfg.insert("hiddenModels".into(), serde_json::json!(hidden_models));
        if reset_default {
            cfg.insert("defaultModelId".into(), serde_json::Value::Null);
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: true,
            select_after_save: false,
        });
    }

    /// Resets a built-in slot or removes a configured independent instance.
    pub fn reset_or_delete_agent(&mut self, instance_id: &str, remove_registry_files: bool) {
        self.settings.pending_confirm_delete_agent_id = None;
        let slot = DefaultAgentSlot::find(instance_id);
        if self.live_mode {
            let host_id = self.settings_target_host_id();
            let is_default = self
                .settings
                .agents
                .iter()
                .any(|item| item.id == instance_id && item.is_default());
            if !self.settings.agent_setup.legacy
                && self.settings.agent_setup.catalog.is_some()
                && is_default
            {
                self.send_bridge(BridgeCommand::AgentReset {
                    host_id,
                    params: pigcode_protocol::methods::AgentResetParams {
                        instance_id: instance_id.into(),
                        command_id: pigcode_protocol::CommandId(uuid::Uuid::new_v4().to_string()),
                    },
                });
                return;
            }
            if let Some(slot) = slot.filter(|_| is_default || self.settings.agent_setup.legacy) {
                self.send_bridge(BridgeCommand::AgentConfigure {
                    host_id,
                    instance_id: Some(slot.id.into()),
                    agent_id: slot.agent_id.into(),
                    display_name: None,
                    config: serde_json::json!({ "resetToDefault": true }),
                    silent: false,
                    select_after_save: false,
                });
            } else {
                self.send_bridge(BridgeCommand::AgentDelete {
                    host_id,
                    instance_id: instance_id.to_owned(),
                    remove_registry_files,
                });
            }
            return;
        }

        if let Some(slot) = slot.filter(|slot| {
            slot.enabled_by_default || slot.id.ends_with("-acp") || self.settings.agent_setup.legacy
        }) {
            if let Some(agent) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                agent.name = slot.display_name.into();
                agent.enabled |= slot.enabled_by_default;
                agent.accent_color = None;
                agent.config_dir.clear();
                agent.shadow_home = None;
                agent.gcp_project = None;
                agent.gcp_location = None;
                agent.default_model_id = None;
                agent.custom_models.clear();
                agent.hidden_models.clear();
                agent.models.retain(|m| !m.is_custom);
                for model in &mut agent.models {
                    model.enabled = true;
                    model.is_default = false;
                }
                agent.customized = !slot.enabled_by_default;
            }
            self.sync_sample_agent_to_store(instance_id);
            self.sync_agent_detail_from_item(instance_id, true);
        } else {
            self.settings.agents.retain(|agent| agent.id != instance_id);
            self.settings.agent_probes.remove(instance_id);
            let host_id = HostId(self.settings.active_host_id.clone());
            if let Some(host) = self.store.host_slot_mut(&host_id) {
                host.agents.retain(|agent| agent.id != instance_id);
            }
            self.ensure_selected_agent_valid();
        }
        self.show_toast(if slot.is_some() {
            "已重置默认配置"
        } else if remove_registry_files {
            "已卸载 Agent"
        } else {
            "已删除 Agent"
        });
    }

    /// Starts an interactive CLI authentication session (`agent.authStart`) for `instance_id`.
    pub fn start_agent_auth(&mut self, instance_id: &str) {
        self.settings.agent_detail.auth_error = None;
        // Explicit sign-in on a previously unmanaged CLI must not overwrite
        // the host's terminal login. Await the isolated home before starting.
        if self.live_mode
            && self.settings.agent_setup.catalog.is_some()
            && let Some(agent) = self.settings.agents.iter().find(|a| a.id == instance_id)
            && agent.is_default()
            && agent.config_dir.trim().is_empty()
            && agent.shadow_home.as_deref().is_none_or(str::is_empty)
            && matches!(instance_id, "claude" | "codex" | "antigravity")
        {
            if self.settings.pending_auto_auth_instance_id.as_deref() == Some(instance_id) {
                return;
            }
            self.settings.pending_auto_auth_instance_id = Some(instance_id.to_owned());
            self.send_bridge(BridgeCommand::AgentConfigure {
                host_id: self.settings_target_host_id(),
                instance_id: Some(instance_id.to_owned()),
                agent_id: agent.agent_id.clone(),
                display_name: None,
                config: serde_json::json!({"isolatedProfile":true}),
                silent: true,
                select_after_save: true,
            });
            return;
        }
        let provider = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .and_then(MultiInstanceProvider::from_agent);

        if !self.live_mode {
            let mut flow = AgentAuthFlowUiState::starting(instance_id);
            flow.login_session_id = format!("demo-auth-{instance_id}");
            match provider {
                Some(MultiInstanceProvider::Antigravity) => {
                    flow.phase = AgentAuthPhase::AwaitingCode;
                    flow.auth_url = Some(
                        "https://accounts.google.com/o/oauth2/v2/auth?client_id=pigcode-demo&redirect_uri=http://localhost:51121/oauth-callback".into(),
                    );
                    flow.message = Some(
                        "在浏览器完成 Google 授权后，粘贴页面显示的授权码或完整回调链接".into(),
                    );
                }
                Some(MultiInstanceProvider::Codex) => {
                    flow.phase = AgentAuthPhase::AwaitingBrowser;
                    flow.auth_url = Some("https://auth.openai.com/codex/device".into());
                    flow.user_code = Some("PIGC-8421".into());
                    flow.message = Some("请在浏览器输入下方设备码完成 ChatGPT 登录".into());
                }
                _ => {
                    flow.phase = AgentAuthPhase::AwaitingBrowser;
                    flow.auth_url =
                        Some("https://claude.ai/oauth/authorize?client_id=pigcode-demo".into());
                    flow.message = Some("请在浏览器中完成登录授权，完成后会自动同步".into());
                }
            }
            self.settings.agent_auth_flow = Some(flow);
            return;
        }

        if let Some(prev) = self.settings.agent_auth_flow.take() {
            let prev_in_progress = matches!(
                prev.phase,
                AgentAuthPhase::Starting
                    | AgentAuthPhase::AwaitingBrowser
                    | AgentAuthPhase::AwaitingCode
                    | AgentAuthPhase::Verifying
            );
            if prev_in_progress {
                if !prev.login_session_id.is_empty() {
                    let prev_host = self.settings_target_host_id();
                    self.send_bridge(BridgeCommand::AgentAuthCancel {
                        host_id: prev_host,
                        login_session_id: prev.login_session_id,
                    });
                } else if prev.instance_id != instance_id {
                    self.settings
                        .pending_cancel_auth_instances
                        .insert(prev.instance_id);
                }
            }
        }
        self.settings
            .pending_cancel_auth_instances
            .remove(instance_id);
        self.settings.agent_auth_busy_id = Some(instance_id.to_owned());
        self.settings.agent_auth_flow = Some(AgentAuthFlowUiState::starting(instance_id));
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentAuthStart {
            host_id,
            instance_id: instance_id.to_owned(),
        });
    }

    /// Submits the pasted OAuth authorization code / callback URL (`agent.authRespond`).
    pub fn submit_agent_auth_code(&mut self) {
        let Some(flow) = self.settings.agent_auth_flow.as_mut() else {
            return;
        };
        let code = flow.code_input.text.trim().to_owned();
        if code.is_empty() {
            flow.error = Some("请粘贴浏览器页面显示的授权码或完整回调链接".into());
            return;
        }
        let instance_id = flow.instance_id.clone();
        let login_session_id = flow.login_session_id.clone();
        flow.error = None;

        if !self.live_mode {
            flow.phase = AgentAuthPhase::Succeeded;
            flow.submitting = false;
            flow.message = Some("已完成 Google 登录，模型列表已刷新".into());
            flow.code_input.replace_text("");
            if let Some(agent) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                agent.auth_state = Some(AgentAuthState::Authenticated);
                agent.auth_summary = Some("已登录 · Google 隔离目录".into());
                agent.can_sign_in = true;
                agent.can_sign_out = true;
                if agent.config_dir.is_empty() {
                    let dir = format!("~/.pigcode/instances/antigravity/{instance_id}");
                    agent.config_dir = dir.clone();
                    if let Some(summary) = agent.config_summary.as_mut() {
                        summary.config_dir = Some(dir);
                    }
                }
            }
            self.sync_sample_agent_to_store(&instance_id);
            self.sync_agent_detail_from_item(&instance_id, false);
            self.show_toast("已完成 Google 登录，模型列表已刷新");
            return;
        }

        flow.submitting = true;
        flow.phase = AgentAuthPhase::Verifying;
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentAuthRespond {
            host_id,
            login_session_id,
            code,
        });
    }

    /// Cancels an active sign-in flow (`agent.authCancel`), or dismisses a finished/cancelled flow.
    pub fn cancel_agent_auth(&mut self) {
        let Some(active) = self.settings.agent_auth_flow.as_ref() else {
            return;
        };
        let login_session_id = active.login_session_id.clone();
        let in_progress = matches!(
            active.phase,
            AgentAuthPhase::Starting
                | AgentAuthPhase::AwaitingBrowser
                | AgentAuthPhase::AwaitingCode
                | AgentAuthPhase::Verifying
        );
        if !in_progress {
            self.settings.agent_auth_flow = None;
            return;
        }
        if !self.live_mode || login_session_id.is_empty() {
            let mut cancelled_instance = None;
            if let Some(flow) = self.settings.agent_auth_flow.as_mut() {
                if self.live_mode && login_session_id.is_empty() {
                    flow.cancel_requested = true;
                    cancelled_instance = Some(flow.instance_id.clone());
                }
                flow.phase = AgentAuthPhase::Cancelled;
                flow.submitting = false;
                flow.error = None;
                flow.message = Some("已取消登录".into());
            }
            if let Some(iid) = cancelled_instance {
                self.settings.pending_cancel_auth_instances.insert(iid);
            }
            self.show_toast("已取消登录");
            return;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentAuthCancel {
            host_id,
            login_session_id,
        });
    }

    /// Dismisses the inline sign-in status panel without invoking RPC cancellation.
    pub fn dismiss_agent_auth_flow(&mut self) {
        self.settings.agent_auth_flow = None;
    }

    /// Logs out an isolated Agent instance (`agent.authLogout`), refreshing models & draft options.
    pub fn logout_agent_auth(&mut self, instance_id: &str) {
        if !self.live_mode {
            if let Some(agent) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                agent.auth_state = Some(AgentAuthState::Unauthenticated);
                agent.auth_summary = Some("未登录".into());
                agent.can_sign_in = true;
                agent.can_sign_out = false;
            }
            if self
                .settings
                .agent_auth_flow
                .as_ref()
                .is_some_and(|f| f.instance_id == instance_id)
            {
                self.settings.agent_auth_flow = None;
            }
            self.sync_sample_agent_to_store(instance_id);
            self.show_toast("已退出登录");
            return;
        }
        self.settings.agent_auth_busy_id = Some(instance_id.to_owned());
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentAuthLogout {
            host_id,
            instance_id: instance_id.to_owned(),
        });
    }

    /// Switches Antigravity authentication method (`oauth-personal` | `gemini-api-key` |
    /// `agent-platform`) in the detail pane and persists via `agent.configure`.
    pub fn set_agent_antigravity_auth_mode(
        &mut self,
        instance_id: &str,
        mode: AntigravityAuthMode,
    ) {
        self.settings.agent_detail.antigravity_auth_mode = mode;
        self.settings
            .agent_detail
            .auth_method_edit
            .replace_text(mode.auth_method_id());
        self.settings.agent_detail.auth_error = None;
        if mode != AntigravityAuthMode::OAuthPersonal
            && self
                .settings
                .agent_auth_flow
                .as_ref()
                .is_some_and(|f| f.instance_id == instance_id)
        {
            self.settings.agent_auth_flow = None;
        }

        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let needs_isolated = !matches!(mode, AntigravityAuthMode::OAuthPersonal);

        if !self.live_mode {
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.customized = true;
                if needs_isolated && slot.config_dir.is_empty() {
                    slot.config_dir = format!("~/.pigcode/instances/antigravity/{instance_id}");
                }
                let summary = slot
                    .config_summary
                    .get_or_insert_with(AgentConfigSummary::default);
                summary.auth_method_id = Some(mode.auth_method_id().to_owned());
                if needs_isolated && summary.config_dir.is_none() {
                    summary.config_dir = Some(slot.config_dir.clone());
                }
                match mode {
                    AntigravityAuthMode::OAuthPersonal | AntigravityAuthMode::OAuthBusiness => {
                        slot.can_sign_in = true;
                        if slot.config_dir.is_empty() {
                            slot.auth_state = Some(AgentAuthState::Authenticated);
                            slot.auth_summary = Some("沿用本机 agy 登录".into());
                            slot.can_sign_out = false;
                        }
                    }
                    AntigravityAuthMode::GeminiApiKey => {
                        let has_key = summary
                            .secret_env_keys
                            .iter()
                            .any(|k| k.eq_ignore_ascii_case("GEMINI_API_KEY"));
                        slot.auth_state = Some(if has_key {
                            AgentAuthState::Configured
                        } else {
                            AgentAuthState::Unauthenticated
                        });
                        slot.auth_summary = Some(if has_key {
                            "Gemini API Key 已配置".into()
                        } else {
                            "未配置 GEMINI_API_KEY".into()
                        });
                        slot.can_sign_in = false;
                        slot.can_sign_out = false;
                    }
                    AntigravityAuthMode::AgentPlatform => {
                        let has_cfg = summary
                            .secret_env_keys
                            .iter()
                            .any(|k| k.eq_ignore_ascii_case("GOOGLE_API_KEY"))
                            || slot
                                .gcp_project
                                .as_deref()
                                .is_some_and(|p| !p.trim().is_empty());
                        slot.auth_state = Some(if has_cfg {
                            AgentAuthState::Configured
                        } else {
                            AgentAuthState::Unauthenticated
                        });
                        slot.auth_summary = Some("Agent Platform".into());
                        slot.can_sign_in = false;
                        slot.can_sign_out = false;
                    }
                }
            }
            self.sync_sample_agent_to_store(instance_id);
            return;
        }

        let mut cfg = serde_json::Map::new();
        cfg.insert(
            "authMethodId".into(),
            serde_json::json!(mode.auth_method_id()),
        );
        if needs_isolated && agent.config_dir.is_empty() {
            cfg.insert("isolatedProfile".into(), serde_json::json!(true));
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id: agent.agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: true,
            select_after_save: false,
        });
    }

    /// Saves Antigravity `Gemini API Key` or `Agent Platform` credentials via `agent.configure`.
    pub fn save_agent_antigravity_auth_config(&mut self, instance_id: &str) {
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let mode = self.settings.agent_detail.antigravity_auth_mode;
        let key = self
            .settings
            .agent_detail
            .auth_api_key_edit
            .text
            .trim()
            .to_owned();
        let gcp_project = self
            .settings
            .agent_detail
            .gcp_project_edit
            .text
            .trim()
            .to_owned();
        let gcp_location = self
            .settings
            .agent_detail
            .gcp_location_edit
            .text
            .trim()
            .to_owned();
        let existing_keys: &[String] = agent
            .config_summary
            .as_ref()
            .map(|s| s.secret_env_keys.as_slice())
            .unwrap_or(&[]);

        let mut secret_patch = serde_json::Map::new();
        match mode {
            AntigravityAuthMode::GeminiApiKey => {
                let has_existing = existing_keys
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case("GEMINI_API_KEY"));
                if key.is_empty() && !has_existing {
                    self.settings.agent_detail.auth_error = Some("请填写 GEMINI_API_KEY".into());
                    return;
                }
                if !key.is_empty() {
                    secret_patch.insert("GEMINI_API_KEY".into(), serde_json::Value::String(key));
                }
            }
            AntigravityAuthMode::AgentPlatform => {
                let has_existing = existing_keys
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case("GOOGLE_API_KEY"));
                if key.is_empty() && !has_existing && gcp_project.is_empty() {
                    self.settings.agent_detail.auth_error =
                        Some("请至少填写 GOOGLE_API_KEY 或 GCP Project".into());
                    return;
                }
                if !key.is_empty() {
                    secret_patch.insert("GOOGLE_API_KEY".into(), serde_json::Value::String(key));
                }
            }
            AntigravityAuthMode::OAuthBusiness => {
                if gcp_project.is_empty() {
                    self.settings.agent_detail.auth_error = Some("请填写 GCP 项目 ID".into());
                    return;
                }
                for name in ["GEMINI_API_KEY", "GOOGLE_API_KEY"] {
                    secret_patch.insert(name.into(), serde_json::Value::Null);
                }
            }
            AntigravityAuthMode::OAuthPersonal => return,
        }
        self.settings.agent_detail.auth_error = None;
        self.settings
            .agent_detail
            .auth_api_key_edit
            .replace_text("");

        if !self.live_mode {
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.customized = true;
                if slot.config_dir.is_empty() {
                    slot.config_dir = format!("~/.pigcode/instances/antigravity/{instance_id}");
                }
                slot.auth_state = Some(AgentAuthState::Configured);
                slot.can_sign_in = false;
                slot.can_sign_out = false;
                if matches!(
                    mode,
                    AntigravityAuthMode::AgentPlatform | AntigravityAuthMode::OAuthBusiness
                ) {
                    slot.gcp_project = (!gcp_project.is_empty()).then_some(gcp_project.clone());
                    slot.gcp_location = (!gcp_location.is_empty()).then_some(gcp_location.clone());
                    slot.auth_summary = Some(if !gcp_project.is_empty() {
                        format!("Agent Platform · {gcp_project}")
                    } else {
                        "Agent Platform 已配置".into()
                    });
                } else {
                    slot.auth_summary = Some("Gemini API Key 已配置".into());
                }
                let summary = slot
                    .config_summary
                    .get_or_insert_with(AgentConfigSummary::default);
                summary.auth_method_id = Some(mode.auth_method_id().to_owned());
                summary.config_dir = Some(slot.config_dir.clone());
                summary.gcp_project = slot.gcp_project.clone();
                summary.gcp_location = slot.gcp_location.clone();
                for k in secret_patch.keys() {
                    if !summary.secret_env_keys.contains(k) {
                        summary.secret_env_keys.push(k.clone());
                    }
                }
            }
            self.sync_sample_agent_to_store(instance_id);
            self.sync_agent_detail_from_item(instance_id, true);
            self.show_toast("已保存 Antigravity 认证配置");
            return;
        }

        let mut cfg = serde_json::Map::new();
        cfg.insert(
            "authMethodId".into(),
            serde_json::json!(mode.auth_method_id()),
        );
        cfg.insert("isolatedProfile".into(), serde_json::json!(true));
        if matches!(
            mode,
            AntigravityAuthMode::AgentPlatform | AntigravityAuthMode::OAuthBusiness
        ) {
            cfg.insert(
                "gcpProject".into(),
                if gcp_project.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(gcp_project)
                },
            );
            cfg.insert(
                "gcpLocation".into(),
                if gcp_location.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(gcp_location)
                },
            );
        }
        if !secret_patch.is_empty() {
            cfg.insert("secretEnv".into(), serde_json::Value::Object(secret_patch));
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id: agent.agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: false,
            select_after_save: false,
        });
    }

    /// Switches Claude Code auth mode between `OAuth 登录` and `API Key / 网关` in the detail pane.
    pub fn select_detail_claude_auth_mode(&mut self, instance_id: &str, mode: ClaudeAuthMode) {
        self.settings.agent_detail.claude_auth_mode = mode;
        self.settings.agent_detail.auth_error = None;
        if mode != ClaudeAuthMode::OAuth {
            return;
        }
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let summary = agent.config_summary.as_ref();
        let has_gateway = summary
            .and_then(|s| s.env.get("ANTHROPIC_BASE_URL"))
            .is_some_and(|v| !v.trim().is_empty())
            || summary.is_some_and(|s| {
                s.secret_env_keys.iter().any(|k| {
                    k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                        || k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                })
            });
        if !has_gateway {
            return;
        }
        let mut next_env = summary.map(|s| s.env.clone()).unwrap_or_default();
        next_env.remove("ANTHROPIC_BASE_URL");
        if !self.live_mode {
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.auth_state = Some(AgentAuthState::Unauthenticated);
                slot.auth_summary = Some("OAuth 未登录".into());
                slot.can_sign_in = true;
                slot.can_sign_out = false;
                if let Some(s) = slot.config_summary.as_mut() {
                    s.env = next_env;
                    s.secret_env_keys.retain(|k| {
                        !k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                            && !k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                    });
                }
            }
            self.sync_sample_agent_to_store(instance_id);
            self.sync_agent_detail_from_item(instance_id, true);
            return;
        }
        let mut cfg = serde_json::Map::new();
        cfg.insert("env".into(), serde_json::json!(next_env));
        cfg.insert(
            "secretEnv".into(),
            serde_json::json!({
                "ANTHROPIC_AUTH_TOKEN": serde_json::Value::Null,
                "ANTHROPIC_API_KEY": serde_json::Value::Null,
            }),
        );
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id: agent.agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: true,
            select_after_save: false,
        });
    }

    pub fn apply_detail_claude_gateway_preset(&mut self, preset_id: &str) {
        self.settings.agent_detail.claude_gateway_preset = preset_id.to_owned();
        self.settings.agent_detail.auth_error = None;
        if let Some(&(_, _, default_url, _)) = CLAUDE_GATEWAY_PRESETS
            .iter()
            .find(|&&(id, _, _, _)| id == preset_id)
            && preset_id != "custom"
        {
            self.settings
                .agent_detail
                .auth_base_url_edit
                .replace_text(default_url);
        }
    }

    /// Saves Claude Code `API Key / 网关` credentials via `agent.configure`.
    pub fn save_agent_claude_gateway_config(&mut self, instance_id: &str) {
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let preset_id = self.settings.agent_detail.claude_gateway_preset.clone();
        let base_url = self
            .settings
            .agent_detail
            .auth_base_url_edit
            .text
            .trim()
            .to_owned();
        let api_key = self
            .settings
            .agent_detail
            .auth_api_key_edit
            .text
            .trim()
            .to_owned();

        let use_anthropic_api_key = preset_id == "anthropic" && base_url.is_empty();
        let target_secret_key = if use_anthropic_api_key {
            "ANTHROPIC_API_KEY"
        } else {
            "ANTHROPIC_AUTH_TOKEN"
        };
        let other_secret_key = if use_anthropic_api_key {
            "ANTHROPIC_AUTH_TOKEN"
        } else {
            "ANTHROPIC_API_KEY"
        };

        if !base_url.is_empty()
            && !base_url.starts_with("https://")
            && !base_url.starts_with("http://")
        {
            self.settings.agent_detail.auth_error =
                Some("Base URL 需以 https:// 或 http:// 开头".into());
            return;
        }
        let has_existing_key = agent.config_summary.as_ref().is_some_and(|s| {
            s.secret_env_keys.iter().any(|k| {
                k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                    || k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
            })
        });
        if api_key.is_empty() && !has_existing_key {
            self.settings.agent_detail.auth_error = Some("请填写 API Key".into());
            return;
        }
        self.settings.agent_detail.auth_error = None;
        self.settings
            .agent_detail
            .auth_api_key_edit
            .replace_text("");

        let mut next_env = agent
            .config_summary
            .as_ref()
            .map(|s| s.env.clone())
            .unwrap_or_default();
        if base_url.is_empty() {
            next_env.remove("ANTHROPIC_BASE_URL");
        } else {
            next_env.insert("ANTHROPIC_BASE_URL".into(), base_url.clone());
        }

        let mut secret_patch = serde_json::Map::new();
        if !api_key.is_empty() {
            secret_patch.insert(target_secret_key.into(), serde_json::Value::String(api_key));
            secret_patch.insert(other_secret_key.into(), serde_json::Value::Null);
        }

        let preset_label = CLAUDE_GATEWAY_PRESETS
            .iter()
            .find(|&&(id, _, _, _)| id == preset_id)
            .map_or("自定义网关", |&(_, label, _, _)| label);

        if !self.live_mode {
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.customized = true;
                slot.auth_state = Some(AgentAuthState::Configured);
                slot.auth_summary = Some(format!("API 网关 · {preset_label}"));
                slot.can_sign_in = false;
                slot.can_sign_out = false;
                let summary = slot
                    .config_summary
                    .get_or_insert_with(AgentConfigSummary::default);
                summary.env = next_env;
                if !secret_patch.is_empty() {
                    summary
                        .secret_env_keys
                        .retain(|k| !k.eq_ignore_ascii_case(other_secret_key));
                    if !summary
                        .secret_env_keys
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(target_secret_key))
                    {
                        summary.secret_env_keys.push(target_secret_key.into());
                    }
                }
            }
            self.sync_sample_agent_to_store(instance_id);
            self.sync_agent_detail_from_item(instance_id, true);
            self.show_toast("已保存 Claude API Key / 网关配置");
            return;
        }

        let mut cfg = serde_json::Map::new();
        cfg.insert("env".into(), serde_json::json!(next_env));
        if !secret_patch.is_empty() {
            cfg.insert("secretEnv".into(), serde_json::Value::Object(secret_patch));
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id: agent.agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: false,
            select_after_save: false,
        });
    }

    /// Switches Codex auth mode between `ChatGPT 登录` and `API Key / 网关` in the detail pane.
    pub fn select_detail_codex_auth_mode(&mut self, instance_id: &str, mode: CodexAuthMode) {
        self.settings.agent_detail.codex_auth_mode = mode;
        self.settings.agent_detail.auth_error = None;
        if mode != CodexAuthMode::ChatGpt {
            return;
        }
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let summary = agent.config_summary.as_ref();
        let has_gateway = summary
            .and_then(|s| s.env.get("OPENAI_BASE_URL"))
            .is_some_and(|v| !v.trim().is_empty())
            || summary.is_some_and(|s| {
                s.secret_env_keys
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case("OPENAI_API_KEY"))
            });
        if !has_gateway {
            return;
        }
        let mut next_env = summary.map(|s| s.env.clone()).unwrap_or_default();
        next_env.remove("OPENAI_BASE_URL");
        if !self.live_mode {
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.auth_state = Some(AgentAuthState::Unauthenticated);
                slot.auth_summary = Some("ChatGPT 未登录".into());
                slot.can_sign_in = true;
                slot.can_sign_out = false;
                if let Some(s) = slot.config_summary.as_mut() {
                    s.env = next_env;
                    s.secret_env_keys
                        .retain(|k| !k.eq_ignore_ascii_case("OPENAI_API_KEY"));
                    if s.auth_method_id.as_deref() == Some("openai-api-key") {
                        s.auth_method_id = None;
                    }
                }
            }
            self.sync_sample_agent_to_store(instance_id);
            self.sync_agent_detail_from_item(instance_id, true);
            return;
        }
        let mut cfg = serde_json::Map::new();
        cfg.insert("env".into(), serde_json::json!(next_env));
        cfg.insert(
            "secretEnv".into(),
            serde_json::json!({ "OPENAI_API_KEY": serde_json::Value::Null }),
        );
        cfg.insert("authMethodId".into(), serde_json::Value::Null);
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id: agent.agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: true,
            select_after_save: false,
        });
    }

    /// Saves Codex `API Key / 网关` credentials via `agent.configure`.
    pub fn save_agent_codex_gateway_config(&mut self, instance_id: &str) {
        let Some(agent) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let base_url = self
            .settings
            .agent_detail
            .auth_base_url_edit
            .text
            .trim()
            .to_owned();
        let api_key = self
            .settings
            .agent_detail
            .auth_api_key_edit
            .text
            .trim()
            .to_owned();
        if !base_url.is_empty()
            && !base_url.starts_with("https://")
            && !base_url.starts_with("http://")
        {
            self.settings.agent_detail.auth_error =
                Some("Base URL 需以 https:// 或 http:// 开头".into());
            return;
        }
        let has_existing_key = agent.config_summary.as_ref().is_some_and(|s| {
            s.secret_env_keys
                .iter()
                .any(|k| k.eq_ignore_ascii_case("OPENAI_API_KEY"))
        });
        if api_key.is_empty() && !has_existing_key {
            self.settings.agent_detail.auth_error = Some("请填写 OPENAI_API_KEY".into());
            return;
        }
        self.settings.agent_detail.auth_error = None;
        self.settings
            .agent_detail
            .auth_api_key_edit
            .replace_text("");

        let mut next_env = agent
            .config_summary
            .as_ref()
            .map(|s| s.env.clone())
            .unwrap_or_default();
        if base_url.is_empty() {
            next_env.remove("OPENAI_BASE_URL");
        } else {
            next_env.insert("OPENAI_BASE_URL".into(), base_url);
        }

        let mut secret_patch = serde_json::Map::new();
        if !api_key.is_empty() {
            secret_patch.insert("OPENAI_API_KEY".into(), serde_json::Value::String(api_key));
        }

        if !self.live_mode {
            if let Some(slot) = self
                .settings
                .agents
                .iter_mut()
                .find(|a| a.id == instance_id)
            {
                slot.customized = true;
                slot.auth_state = Some(AgentAuthState::Configured);
                slot.auth_summary = Some("API Key 已配置".into());
                slot.can_sign_in = false;
                slot.can_sign_out = false;
                let summary = slot
                    .config_summary
                    .get_or_insert_with(AgentConfigSummary::default);
                summary.env = next_env;
                if !secret_patch.is_empty()
                    && !summary
                        .secret_env_keys
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case("OPENAI_API_KEY"))
                {
                    summary.secret_env_keys.push("OPENAI_API_KEY".into());
                }
            }
            self.sync_sample_agent_to_store(instance_id);
            self.sync_agent_detail_from_item(instance_id, true);
            self.show_toast("已保存 Codex API Key 配置");
            return;
        }

        let mut cfg = serde_json::Map::new();
        cfg.insert("env".into(), serde_json::json!(next_env));
        if !secret_patch.is_empty() {
            cfg.insert("secretEnv".into(), serde_json::Value::Object(secret_patch));
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id.to_owned()),
            agent_id: agent.agent_id,
            display_name: None,
            config: serde_json::Value::Object(cfg),
            silent: false,
            select_after_save: false,
        });
    }

    pub fn apply_new_instance_claude_preset(&mut self, preset_id: &str) {
        self.settings.new_instance_draft.claude_gateway_preset = preset_id.to_owned();
        self.settings.new_instance_draft.error = None;
        if let Some(&(_, _, default_url, _)) = CLAUDE_GATEWAY_PRESETS
            .iter()
            .find(|&&(id, _, _, _)| id == preset_id)
            && preset_id != "custom"
        {
            self.settings
                .new_instance_draft
                .auth_base_url_edit
                .replace_text(default_url);
        }
    }

    // ---- `+ 添加 Agent` -> T3 Code Multi-Instance Creator actions ----

    /// Picks the first palette accent color not currently assigned to any existing Agent instance.
    #[must_use]
    pub fn pick_unused_accent_color(&self) -> Option<String> {
        for &(hex, _) in AGENT_ACCENT_PALETTE {
            let used = self.settings.agents.iter().any(|a| {
                a.accent_color
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(hex))
            });
            if !used {
                return Some(hex.to_owned());
            }
        }
        AGENT_ACCENT_PALETTE
            .first()
            .map(|(hex, _)| (*hex).to_owned())
    }

    /// Computes the next non-colliding `(instance_id, display_name)` pair for a multi-instance
    /// provider (e.g. `("opencode-2", "OpenCode · 2")`, `("antigravity-2", "Antigravity · 2")`).
    #[must_use]
    pub fn suggest_next_instance_identity(
        &self,
        provider: MultiInstanceProvider,
    ) -> (String, String) {
        if self.settings.agent_setup.legacy {
            self.suggest_agent_identity(provider.slug_prefix(), provider.short_name())
        } else {
            (
                self.suggested_agent_id(provider, provider.short_name()),
                provider.short_name().to_owned(),
            )
        }
    }

    fn suggest_agent_identity(&self, prefix: &str, short: &str) -> (String, String) {
        for n in 2usize..=99 {
            let candidate_id = format!("{prefix}-{n}");
            let candidate_name = format!("{short} · {n}");
            let collides = self.settings.agents.iter().any(|a| {
                a.id.eq_ignore_ascii_case(&candidate_id)
                    || a.name.eq_ignore_ascii_case(&candidate_name)
            });
            if !collides {
                return (candidate_id, candidate_name);
            }
        }
        (format!("{prefix}-extra"), format!("{short} · 新实例"))
    }

    /// Switches the selected provider in `添加 Agent`, refreshing the suggested ID
    /// (and display name when empty or still holding an auto-generated suggestion).
    pub fn select_new_instance_provider(&mut self, provider: MultiInstanceProvider) {
        if self.settings.add_agent_wizard.awaiting_creation {
            return;
        }
        self.settings.agent_setup.source = None;
        self.settings.agent_setup.preparing = None;
        self.settings
            .agent_setup
            .change_provider(&mut self.settings.new_instance_draft, provider);
    }

    pub fn add_new_instance_env_row(&mut self) {
        let id = self.settings.new_instance_draft.next_env_id;
        self.settings.new_instance_draft.next_env_id = id.saturating_add(1);
        self.settings
            .new_instance_draft
            .env_rows
            .push(SecretKvRow::new(id, "", "", false, false));
    }

    pub fn remove_new_instance_env_row(&mut self, row_id: u64) {
        self.settings
            .new_instance_draft
            .env_rows
            .retain(|r| r.id != row_id);
    }

    pub fn toggle_new_instance_env_secret(&mut self, row_id: u64) {
        if let Some(row) = self
            .settings
            .new_instance_draft
            .env_rows
            .iter_mut()
            .find(|r| r.id == row_id)
        {
            row.is_secret = !row.is_secret;
        }
    }

    pub fn save_new_agent_instance_with_auth(&mut self, start_auth_immediately: bool) {
        let provider = self.settings.new_instance_draft.provider;
        let display_name = self
            .settings
            .new_instance_draft
            .display_name_edit
            .text
            .trim()
            .to_owned();
        if display_name.is_empty() {
            self.settings.new_instance_draft.error = Some(format!(
                "请填写实例显示名称（如 {} · 工作）",
                provider.short_name()
            ));
            return;
        }
        if self.settings.add_agent_wizard.awaiting_creation {
            return;
        }
        let instance_id = if !self.settings.agent_setup.legacy {
            if let Some(message) = self.agent_identity_error() {
                self.settings.new_instance_draft.error = Some(message);
                self.settings.add_agent_wizard.step = AddAgentWizardStep::Identity;
                return;
            }
            self.settings
                .new_instance_draft
                .instance_id_edit
                .text
                .trim()
                .to_owned()
        } else {
            let raw_id = self
                .settings
                .new_instance_draft
                .instance_id_edit
                .text
                .trim()
                .to_ascii_lowercase();
            if raw_id.is_empty() {
                let derived = derive_skill_slug(&display_name);
                let candidate = if derived.is_empty() {
                    self.suggest_next_instance_identity(provider).0
                } else if derived.starts_with(provider.slug_prefix()) {
                    derived
                } else {
                    format!("{}-{derived}", provider.slug_prefix())
                };
                if self
                    .settings
                    .agents
                    .iter()
                    .any(|a| a.id.eq_ignore_ascii_case(&candidate))
                {
                    self.suggest_next_instance_identity(provider).0
                } else {
                    candidate
                }
            } else {
                if !is_valid_instance_slug(&raw_id) {
                    self.settings.new_instance_draft.error = Some(
                    "实例 ID 仅支持小写英文字母、数字、连字符（-）与下划线（_），且需以字母或数字开头"
                        .into(),
                );
                    return;
                }
                if self
                    .settings
                    .agents
                    .iter()
                    .any(|a| a.id.eq_ignore_ascii_case(&raw_id))
                {
                    self.settings.new_instance_draft.error =
                        Some(format!("实例 ID「{raw_id}」已存在，请更换其他 ID"));
                    return;
                }
                raw_id
            }
        };
        let binary_path = self
            .settings
            .new_instance_draft
            .binary_path_edit
            .text
            .trim()
            .to_owned();
        let config_dir = self
            .settings
            .new_instance_draft
            .config_dir_edit
            .text
            .trim()
            .to_owned();
        let args = split_cli_args(&self.settings.new_instance_draft.args_edit.text);
        let accent_color = self.settings.new_instance_draft.accent_color.clone();
        let agy_mode = self.settings.new_instance_draft.antigravity_auth_mode;
        let claude_mode = self.settings.new_instance_draft.claude_auth_mode;
        let codex_mode = self.settings.new_instance_draft.codex_auth_mode;
        let claude_preset = self
            .settings
            .new_instance_draft
            .claude_gateway_preset
            .clone();
        let auth_base_url = self
            .settings
            .new_instance_draft
            .auth_base_url_edit
            .text
            .trim()
            .to_owned();
        let auth_api_key = self
            .settings
            .new_instance_draft
            .auth_api_key_edit
            .text
            .trim()
            .to_owned();
        let gcp_project = self
            .settings
            .new_instance_draft
            .gcp_project_edit
            .text
            .trim()
            .to_owned();
        let gcp_location = self
            .settings
            .new_instance_draft
            .gcp_location_edit
            .text
            .trim()
            .to_owned();

        let mut env_map = BTreeMap::new();
        let mut secret_env_map = serde_json::Map::new();
        let mut secret_keys = Vec::new();
        if let Err(message) =
            SecretKvRow::validate_agent_env(&self.settings.new_instance_draft.env_rows)
        {
            self.settings.new_instance_draft.error = Some(message);
            return;
        }
        for row in &self.settings.new_instance_draft.env_rows {
            let k = row.key_edit.text.trim();
            if k.is_empty() {
                continue;
            }
            let v = row.value_edit.text.as_str();
            if row.agent_secret() {
                if !v.is_empty() {
                    secret_env_map.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    secret_keys.push(k.to_owned());
                }
            } else {
                env_map.insert(k.to_owned(), v.to_owned());
            }
        }

        let mut auth_method_id: Option<String> = None;
        let mut use_isolated_profile = false;
        let mut use_shadow_home = false;
        let demo_auth_state: AgentAuthState;
        let demo_auth_summary: Option<String>;
        let mut demo_can_sign_in = false;

        match provider {
            MultiInstanceProvider::Antigravity => {
                auth_method_id = Some(agy_mode.auth_method_id().to_owned());
                use_isolated_profile = config_dir.is_empty();
                match agy_mode {
                    AntigravityAuthMode::OAuthPersonal | AntigravityAuthMode::OAuthBusiness => {
                        if agy_mode == AntigravityAuthMode::OAuthBusiness && gcp_project.is_empty()
                        {
                            self.settings.new_instance_draft.error =
                                Some("请填写 Gemini Enterprise 的 GCP 项目 ID".into());
                            return;
                        }
                        demo_auth_state = AgentAuthState::Unauthenticated;
                        demo_auth_summary = Some("未登录".into());
                        demo_can_sign_in = true;
                    }
                    AntigravityAuthMode::GeminiApiKey => {
                        if auth_api_key.is_empty() {
                            self.settings.new_instance_draft.error =
                                Some("请填写 GEMINI_API_KEY".into());
                            return;
                        }
                        secret_env_map.insert(
                            "GEMINI_API_KEY".into(),
                            serde_json::Value::String(auth_api_key),
                        );
                        secret_keys.push("GEMINI_API_KEY".into());
                        demo_auth_state = AgentAuthState::Configured;
                        demo_auth_summary = Some("Gemini API Key 已配置".into());
                    }
                    AntigravityAuthMode::AgentPlatform => {
                        if auth_api_key.is_empty() && gcp_project.is_empty() {
                            self.settings.new_instance_draft.error =
                                Some("请至少填写 GOOGLE_API_KEY 或 GCP Project".into());
                            return;
                        }
                        if !auth_api_key.is_empty() {
                            secret_env_map.insert(
                                "GOOGLE_API_KEY".into(),
                                serde_json::Value::String(auth_api_key),
                            );
                            secret_keys.push("GOOGLE_API_KEY".into());
                        }
                        demo_auth_state = AgentAuthState::Configured;
                        demo_auth_summary = Some(if !gcp_project.is_empty() {
                            format!("Agent Platform · {gcp_project}")
                        } else {
                            "Agent Platform 已配置".into()
                        });
                    }
                }
            }
            MultiInstanceProvider::Claude => {
                use_isolated_profile = config_dir.is_empty();
                match claude_mode {
                    ClaudeAuthMode::OAuth => {
                        demo_auth_state = AgentAuthState::Unauthenticated;
                        demo_auth_summary = Some("OAuth 未登录".into());
                        demo_can_sign_in = true;
                    }
                    ClaudeAuthMode::ApiKeyGateway => {
                        if !auth_base_url.is_empty()
                            && !auth_base_url.starts_with("https://")
                            && !auth_base_url.starts_with("http://")
                        {
                            self.settings.new_instance_draft.error =
                                Some("Base URL 需以 https:// 或 http:// 开头".into());
                            return;
                        }
                        if auth_api_key.is_empty() {
                            self.settings.new_instance_draft.error = Some("请填写 API Key".into());
                            return;
                        }
                        let key_name = if claude_preset == "anthropic" && auth_base_url.is_empty() {
                            "ANTHROPIC_API_KEY"
                        } else {
                            "ANTHROPIC_AUTH_TOKEN"
                        };
                        if !auth_base_url.is_empty() {
                            env_map.insert("ANTHROPIC_BASE_URL".into(), auth_base_url);
                        }
                        secret_env_map
                            .insert(key_name.into(), serde_json::Value::String(auth_api_key));
                        secret_keys.push(key_name.into());
                        let label = CLAUDE_GATEWAY_PRESETS
                            .iter()
                            .find(|&&(id, _, _, _)| id == claude_preset)
                            .map_or("自定义网关", |&(_, l, _, _)| l);
                        demo_auth_state = AgentAuthState::Configured;
                        demo_auth_summary = Some(format!("API 网关 · {label}"));
                    }
                }
            }
            MultiInstanceProvider::Codex => match codex_mode {
                CodexCreateAuthMode::ChatGptShared => {
                    use_shadow_home = config_dir.is_empty();
                    demo_auth_state = AgentAuthState::Unauthenticated;
                    demo_auth_summary = Some("ChatGPT 未登录（共享会话）".into());
                    demo_can_sign_in = true;
                }
                CodexCreateAuthMode::ChatGptIsolated => {
                    use_isolated_profile = config_dir.is_empty();
                    demo_auth_state = AgentAuthState::Unauthenticated;
                    demo_auth_summary = Some("ChatGPT 未登录（完全独立）".into());
                    demo_can_sign_in = true;
                }
                CodexCreateAuthMode::ApiKeyGateway => {
                    if !auth_base_url.is_empty()
                        && !auth_base_url.starts_with("https://")
                        && !auth_base_url.starts_with("http://")
                    {
                        self.settings.new_instance_draft.error =
                            Some("Base URL 需以 https:// 或 http:// 开头".into());
                        return;
                    }
                    if auth_api_key.is_empty() {
                        self.settings.new_instance_draft.error =
                            Some("请填写 OPENAI_API_KEY".into());
                        return;
                    }
                    use_shadow_home = config_dir.is_empty();
                    if !auth_base_url.is_empty() {
                        env_map.insert("OPENAI_BASE_URL".into(), auth_base_url);
                    }
                    secret_env_map.insert(
                        "OPENAI_API_KEY".into(),
                        serde_json::Value::String(auth_api_key),
                    );
                    secret_keys.push("OPENAI_API_KEY".into());
                    demo_auth_state = AgentAuthState::Configured;
                    demo_auth_summary = Some("API Key 已配置".into());
                }
            },
            MultiInstanceProvider::OpenCode => {
                use_isolated_profile = self.settings.agent_setup.legacy && config_dir.is_empty();
                let password = &self.settings.new_instance_draft.server_password_edit.text;
                if !password.is_empty() {
                    secret_env_map.insert(
                        "OPENCODE_SERVER_PASSWORD".into(),
                        serde_json::json!(password),
                    );
                    secret_keys.push("OPENCODE_SERVER_PASSWORD".into());
                }
                demo_auth_state = AgentAuthState::Configured;
                demo_auth_summary = if config_dir.is_empty() {
                    Some("独立配置目录".into())
                } else {
                    Some(format!("独立目录 · {config_dir}"))
                };
            }
            _ => {
                let key = match provider {
                    MultiInstanceProvider::Kiro => Some("KIRO_API_KEY"),
                    MultiInstanceProvider::Muse => Some("META_API_KEY"),
                    MultiInstanceProvider::GrokBuild => Some("CURSOR_API_KEY"),
                    _ => None,
                };
                if let Some(name) = key
                    && !auth_api_key.is_empty()
                {
                    secret_env_map.insert(name.into(), serde_json::json!(auth_api_key));
                    secret_keys.push(name.into());
                }
                demo_auth_state = AgentAuthState::Unknown;
                demo_auth_summary = None;
            }
        }
        self.settings.new_instance_draft.error = None;
        let compaction =
            if provider == MultiInstanceProvider::Claude && self.claude_compaction_supported() {
                match self
                    .settings
                    .new_instance_draft
                    .claude_compaction
                    .patch(None)
                {
                    Ok(patch) => patch,
                    Err(error) => {
                        self.settings.new_instance_draft.error = Some(error);
                        return;
                    }
                }
            } else {
                serde_json::Map::new()
            };

        if !self.live_mode {
            let template = self
                .settings
                .agents
                .iter()
                .find(|a| MultiInstanceProvider::from_agent(a) == Some(provider))
                .cloned();
            let models = if demo_auth_state == AgentAuthState::Unauthenticated
                && provider == MultiInstanceProvider::Antigravity
            {
                Vec::new()
            } else {
                template
                    .as_ref()
                    .map(|t| {
                        t.models
                            .iter()
                            .filter(|m| !m.is_custom)
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| sample_fallback_models_for_provider(provider))
            };
            let default_model_id = template
                .as_ref()
                .and_then(|t| t.default_model_id.clone())
                .filter(|mid| models.iter().any(|m| &m.id == mid))
                .or_else(|| models.first().map(|m| m.id.clone()));
            let resolved_bin = if !binary_path.is_empty() {
                Some(binary_path.clone())
            } else {
                template
                    .as_ref()
                    .and_then(|t| t.resolved_binary_path.clone())
                    .or_else(|| Some(format!("/usr/local/bin/{}", provider.slug_prefix())))
            };
            let version = template.as_ref().and_then(|t| t.version.clone());
            let effective_config_dir = if !config_dir.is_empty() {
                config_dir.clone()
            } else if use_isolated_profile {
                format!(
                    "~/.pigcode/instances/{}/{instance_id}",
                    provider.slug_prefix()
                )
            } else {
                String::new()
            };
            let effective_shadow_home =
                use_shadow_home.then(|| format!("~/.pigcode/instances/codex/{instance_id}"));
            let eff_gcp_project = (provider == MultiInstanceProvider::Antigravity
                && matches!(
                    agy_mode,
                    AntigravityAuthMode::AgentPlatform | AntigravityAuthMode::OAuthBusiness
                )
                && !gcp_project.is_empty())
            .then_some(gcp_project.clone());
            let eff_gcp_location = (provider == MultiInstanceProvider::Antigravity
                && matches!(
                    agy_mode,
                    AntigravityAuthMode::AgentPlatform | AntigravityAuthMode::OAuthBusiness
                )
                && !gcp_location.is_empty())
            .then_some(gcp_location.clone());

            let item = AgentConfigItem {
                driver_kind: Some(provider.driver_kind().into()),
                id: instance_id.clone(),
                agent_id: provider.definition().adapter.into(),
                name: display_name.clone(),
                installed: true,
                enabled: true,
                origin: Some(if provider.definition().default_id == Some(&instance_id) {
                    AgentInstanceOrigin::BuiltinDefault
                } else {
                    AgentInstanceOrigin::Custom
                }),
                version,
                status_message: Some("就绪".into()),
                auth_state: Some(demo_auth_state),
                auth_summary: demo_auth_summary,
                can_sign_in: demo_can_sign_in,
                can_sign_out: false,
                accent_color,
                preset_id: if provider == MultiInstanceProvider::OpenCode {
                    None
                } else {
                    provider.preset_id().map(str::to_owned)
                },
                registry_id: None,
                registry_version: None,
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: true,
                resolved_binary_path: resolved_bin.clone(),
                has_api_key: secret_keys.iter().any(|k| {
                    k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                        || k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                        || k.eq_ignore_ascii_case("OPENAI_API_KEY")
                        || k.eq_ignore_ascii_case("GEMINI_API_KEY")
                        || k.eq_ignore_ascii_case("GOOGLE_API_KEY")
                }),
                install_hint: None,
                binary_path: binary_path.clone(),
                config_dir: effective_config_dir.clone(),
                shadow_home: effective_shadow_home.clone(),
                gcp_project: eff_gcp_project.clone(),
                gcp_location: eff_gcp_location.clone(),
                default_model_id,
                models,
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: self
                        .settings
                        .new_instance_draft
                        .claude_compaction
                        .settings()
                        .ok()
                        .flatten(),
                    idle_compaction: (provider == MultiInstanceProvider::Claude)
                        .then_some(self.settings.new_instance_draft.claude_compaction.idle),
                    setup_mode: None,
                    server_url: None,
                    command: (!binary_path.is_empty()).then_some(binary_path),
                    args,
                    config_dir: (!effective_config_dir.is_empty()).then_some(effective_config_dir),
                    shadow_home: effective_shadow_home,
                    gcp_project: eff_gcp_project,
                    gcp_location: eff_gcp_location,
                    env: env_map,
                    secret_env_keys: secret_keys,
                    has_api_key: false,
                    auth_method_id,
                    live_only: false,
                    resolved_binary_path: resolved_bin,
                }),
                version_info: None,
                usage_limits: None,
                local_usage: None,
            };
            self.settings.agents.push(item);
            self.settings.new_instance_draft = NewInstanceDraft::default();
            self.sync_sample_agent_to_store(&instance_id);
            self.select_agent_instance(&instance_id);
            self.show_toast(format!("已创建实例「{display_name}」"));
            if start_auth_immediately {
                self.settings.add_agent_wizard.open = true;
                self.settings.add_agent_wizard.step = AddAgentWizardStep::Authenticate;
                self.settings.add_agent_wizard.created_instance_id = Some(instance_id.clone());
                self.settings.add_agent_wizard.awaiting_creation = false;
                self.start_agent_auth(&instance_id);
            } else {
                self.settings.add_agent_wizard.open = false;
                self.settings.add_agent_wizard.awaiting_creation = false;
                self.settings.add_agent_wizard.created_instance_id = None;
            }
            return;
        }

        let mut cfg = compaction;
        cfg.insert("displayName".into(), serde_json::json!(display_name));
        cfg.insert("enabled".into(), serde_json::json!(true));
        if let Some(preset_id) = provider.preset_id() {
            cfg.insert("presetId".into(), serde_json::json!(preset_id));
        }
        if let Some(method) = auth_method_id {
            cfg.insert("authMethodId".into(), serde_json::json!(method));
        }
        if use_isolated_profile {
            cfg.insert("isolatedProfile".into(), serde_json::json!(true));
        }
        if use_shadow_home {
            cfg.insert("useShadowHome".into(), serde_json::json!(true));
        }
        if provider == MultiInstanceProvider::Antigravity
            && matches!(
                agy_mode,
                AntigravityAuthMode::AgentPlatform | AntigravityAuthMode::OAuthBusiness
            )
        {
            if !gcp_project.is_empty() {
                cfg.insert("gcpProject".into(), serde_json::json!(gcp_project));
            }
            if !gcp_location.is_empty() {
                cfg.insert("gcpLocation".into(), serde_json::json!(gcp_location));
            }
        }
        if let Some(color) = accent_color {
            cfg.insert("accentColor".into(), serde_json::json!(color));
        }
        if !binary_path.is_empty() {
            cfg.insert("binaryPath".into(), serde_json::json!(binary_path));
        }
        if !config_dir.is_empty() {
            cfg.insert("configDir".into(), serde_json::json!(config_dir));
        }
        if !args.is_empty() {
            cfg.insert("launchArgs".into(), serde_json::json!(args));
        }
        if !env_map.is_empty() {
            cfg.insert("env".into(), serde_json::json!(env_map));
        }
        if !secret_env_map.is_empty() {
            cfg.insert(
                "secretEnv".into(),
                serde_json::Value::Object(secret_env_map),
            );
        }
        if !self.settings.agent_setup.legacy {
            let shadow = self
                .settings
                .new_instance_draft
                .shadow_home_edit
                .text
                .trim();
            if provider == MultiInstanceProvider::Codex {
                cfg.insert("setupMode".into(), serde_json::json!("existing"));
            }
            if provider == MultiInstanceProvider::Codex && !shadow.is_empty() {
                cfg.insert("shadowHome".into(), serde_json::json!(shadow));
            }
            if provider == MultiInstanceProvider::OpenCode {
                let url = self.settings.new_instance_draft.server_url_edit.text.trim();
                if !url.is_empty() {
                    cfg.insert("serverUrl".into(), serde_json::json!(url));
                }
            }
            self.create_agent_on_host(cfg, start_auth_immediately);
            return;
        }
        self.settings.pending_auto_auth_instance_id =
            start_auth_immediately.then(|| instance_id.clone());
        if start_auth_immediately {
            self.settings.add_agent_wizard.open = true;
            self.settings.add_agent_wizard.step = AddAgentWizardStep::Authenticate;
            self.settings.add_agent_wizard.created_instance_id = Some(instance_id.clone());
            self.settings.add_agent_wizard.awaiting_creation = true;
        } else {
            self.settings.new_instance_draft = NewInstanceDraft::default();
            self.settings.add_agent_wizard.open = false;
            self.settings.add_agent_wizard.awaiting_creation = false;
            self.settings.add_agent_wizard.created_instance_id = None;
        }
        let host_id = self.settings_target_host_id();
        self.send_bridge(BridgeCommand::AgentConfigure {
            host_id,
            instance_id: Some(instance_id),
            agent_id: provider.agent_id().into(),
            display_name: Some(display_name),
            config: serde_json::Value::Object(cfg),
            silent: false,
            select_after_save: true,
        });
    }

    /// Mirrors sample/demo mode Settings Agent mutations into `self.store` so the Composer Model
    /// Picker stays 100% live-synced in headless tests and showcase snapshots.
    fn sync_sample_agent_to_store(&mut self, instance_id: &str) {
        if self.live_mode {
            return;
        }
        let Some(cfg) = self
            .settings
            .agents
            .iter()
            .find(|a| a.id == instance_id)
            .cloned()
        else {
            return;
        };
        let opt = config_item_to_agent_option(&cfg);
        let host_id = HostId(self.selected_host_id.clone());
        if let Some(slot) = self.store.host_slot_mut(&host_id) {
            if let Some(existing) = slot.agents.iter_mut().find(|a| a.id == instance_id) {
                *existing = opt;
            } else {
                slot.agents.push(opt);
            }
        }
    }

    // ---- First-Launch Onboarding Wizard & Self-Update actions ----

    /// Evaluates first-launch onboarding auto-trigger and optional passive startup update check
    /// once the local host has hydrated.
    pub fn evaluate_startup_onboarding_and_updates(&mut self) {
        if !self.onboarding_checked_on_startup {
            self.onboarding_checked_on_startup = true;
            if !self.settings.onboarding_completed {
                if !self.projects.is_empty() {
                    // Existing users with projects are silently marked complete and never interrupted.
                    self.settings.onboarding_completed = true;
                    self.persist_ui_prefs();
                } else if self.live_mode {
                    self.open_onboarding_modal();
                }
            }
        }

        if self.live_mode
            && self.allow_startup_update_check
            && self.settings.auto_check_app_updates
            && !self.startup_update_check_triggered
        {
            self.startup_update_check_triggered = true;
            self.check_app_updates(true);
        }
    }

    /// Opens the 3-step Onboarding Modal starting at Step 1 (`Welcome`).
    pub fn open_onboarding_modal(&mut self) {
        self.onboarding.open = true;
        self.onboarding.step = OnboardingStep::Welcome;
    }

    /// Advances the Onboarding Modal to the next step (or finishes on the last step).
    pub fn onboarding_next(&mut self) {
        match self.onboarding.step {
            OnboardingStep::Welcome => self.onboarding_go_to_step(OnboardingStep::SetupAgent),
            OnboardingStep::SetupAgent => self.onboarding.step = OnboardingStep::AddProject,
            OnboardingStep::AddProject => self.complete_onboarding(),
        }
    }

    /// Moves the Onboarding Modal back one step.
    pub fn onboarding_prev(&mut self) {
        match self.onboarding.step {
            OnboardingStep::Welcome => {}
            OnboardingStep::SetupAgent => self.onboarding.step = OnboardingStep::Welcome,
            OnboardingStep::AddProject => self.onboarding.step = OnboardingStep::SetupAgent,
        }
    }

    /// Jumps directly to an earlier/target Onboarding step.
    pub fn onboarding_go_to_step(&mut self, step: OnboardingStep) {
        if step == OnboardingStep::SetupAgent {
            self.request_agent_catalog();
        }
        self.onboarding.step = step;
    }

    /// Marks onboarding as completed, persists UI prefs, and closes the modal.
    pub fn complete_onboarding(&mut self) {
        self.onboarding.open = false;
        self.onboarding.step = OnboardingStep::Welcome;
        if !self.settings.onboarding_completed {
            self.settings.onboarding_completed = true;
            self.persist_ui_prefs();
        }
    }

    /// Skips onboarding cleanly, marking it completed so future launches won't re-open it.
    pub fn skip_onboarding(&mut self) {
        self.complete_onboarding();
    }

    /// Closes the Onboarding Modal and jumps directly to `设置 → Agent`.
    pub fn onboarding_open_agent_settings(&mut self) {
        self.onboarding.open = false;
        self.open_settings(SettingsSection::Agents);
    }

    /// Triggers a live Agent CLI discovery rescan from Onboarding Step 2.
    pub fn onboarding_rescan_agents(&mut self) {
        self.refresh_settings_agents();
    }

    /// Triggers the native directory picker to add the user's first project from Onboarding Step 3.
    pub fn onboarding_pick_first_project(&mut self) {
        self.pick_and_add_project();
    }

    /// Checks for a newer Pigcode desktop version against `PIGCODE_UPDATE_CHECK_URL` or GitHub Releases.
    pub fn check_app_updates(&mut self, silent: bool) {
        if matches!(
            self.settings.app_update.phase,
            AppUpdatePhase::Checking | AppUpdatePhase::Downloading { .. }
        ) {
            return;
        }
        if !silent {
            self.settings.app_update.phase = AppUpdatePhase::Checking;
        }
        if !self.live_mode {
            if !silent {
                self.settings.app_update.phase = AppUpdatePhase::UpToDate {
                    latest_version: app_update::CURRENT_APP_VERSION.to_owned(),
                };
            }
            return;
        }
        let url_override = self.settings.app_update.test_url_override.clone();
        self.send_bridge(BridgeCommand::CheckAppUpdate {
            silent,
            url_override,
        });
    }

    /// Starts streaming & SHA-256 verifying the discovered desktop release archive.
    pub fn download_app_update(&mut self) {
        let Some(release) = self.settings.app_update.available_release().cloned() else {
            return;
        };
        let Some(asset) = release.asset.clone() else {
            self.show_toast("当前发布版本未包含本机架构的更新包，请前往发布说明页手动下载");
            return;
        };
        let allow_loopback_http = release.allow_loopback_http;
        let total_bytes = asset.size_bytes;
        self.settings.app_update.phase = AppUpdatePhase::Downloading {
            release,
            downloaded_bytes: 0,
            total_bytes,
        };
        self.send_bridge(BridgeCommand::DownloadAppUpdate {
            asset,
            allow_loopback_http,
        });
    }

    /// Opens the verified `<profileDir>/updates/` directory in the OS file manager.
    pub fn open_downloaded_update_dir(&mut self) {
        let dir = match &self.settings.app_update.phase {
            AppUpdatePhase::Downloaded { download, .. } => Some(download.directory.clone()),
            _ => None,
        };
        let Some(dir) = dir else {
            return;
        };
        if let Err(err) = app_update::open_local_directory(&dir) {
            self.show_toast(err);
        }
    }

    /// Opens the release notes URL in the system default browser (HTTPS enforced).
    pub fn open_app_update_notes(&mut self) {
        let url = self
            .settings
            .app_update
            .available_release()
            .and_then(|r| r.notes_url.clone());
        let Some(url) = url else {
            return;
        };
        if let Err(err) = open_external_https_url(&url) {
            self.show_toast(err);
        }
    }

    /// Toggles passive startup update checks and persists into desktop UI prefs.
    pub fn set_auto_check_app_updates(&mut self, enabled: bool) {
        self.settings.auto_check_app_updates = enabled;
        self.persist_ui_prefs();
    }

    /// Returns the active host's M3 capability status (`host.status` APNs & remote terminal).
    #[must_use]
    pub fn active_host_m3_status(&self) -> HostM3Status {
        if let Some(st) = self
            .settings
            .host_m3_status
            .get(&self.settings.active_host_id)
        {
            return st.clone();
        }
        if self.settings.active_host_id == "local"
            && let Some(local_id) = &self.local_host_id
            && let Some(st) = self.settings.host_m3_status.get(&local_id.0)
        {
            return st.clone();
        }
        if !self.live_mode {
            return HostM3Status {
                apns_enabled: true,
                apns_environments: vec![
                    pigcode_protocol::relay::RelayApnsEnvironment::Production,
                    pigcode_protocol::relay::RelayApnsEnvironment::Sandbox,
                ],
                remote_terminal_enabled: true,
            };
        }
        HostM3Status::default()
    }
}

fn config_item_to_agent_option(item: &AgentConfigItem) -> AgentInstanceOption {
    let all_perms = vec![
        PermissionMode::FullAccess,
        PermissionMode::AutoAcceptEdits,
        PermissionMode::ApprovalRequired,
        PermissionMode::Auto,
    ];
    AgentInstanceOption {
        driver_kind: item.driver_kind.clone(),
        id: item.id.clone(),
        agent_id: item.agent_id.clone(),
        display_name: item.name.clone(),
        available: item.installed,
        enabled: item.enabled,
        origin: item.origin,
        version: item.version.clone(),
        status_message: item.status_message.clone(),
        auth_state: item.auth_state,
        auth_summary: item.auth_summary.clone(),
        can_sign_in: item.can_sign_in,
        can_sign_out: item.can_sign_out,
        accent_color: item.accent_color.clone(),
        preset_id: item.preset_id.clone(),
        registry_id: item.registry_id.clone(),
        registry_version: item.registry_version.clone(),
        models: item
            .models
            .iter()
            .map(|m| AgentModelOption {
                id: m.id.clone(),
                display_name: m.display_name.clone(),
                context_window: m.context_window,
                efforts: m.efforts.clone(),
                default_effort: m.default_effort.clone(),
            })
            .collect(),
        default_model_id: item.default_model_id.clone(),
        custom_models: item.custom_models.clone(),
        hidden_models: item.hidden_models.clone(),
        supported_permission_modes: all_perms,
        supports_plan_mode: item.agent_id == "claude" || item.id.contains("codex"),
        customized: item.customized,
        config_summary: item.config_summary.clone(),
        version_info: item.version_info.clone(),
        usage_limits: item.usage_limits.clone(),
    }
}

fn split_cli_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\'
                && q == '"'
                && let Some(next) = chars.next()
            {
                current.push(next);
            } else {
                current.push(ch);
            }
        } else if matches!(ch, '"' | '\'') {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

fn join_cli_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.chars().any(char::is_whitespace) {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn derive_skill_slug(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if matches!(ch, '-' | '_' | ' ' | '/' | '.') && !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

fn is_valid_skill_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn agent_option_to_config_item(opt: &AgentInstanceOption) -> AgentConfigItem {
    let default_id = opt
        .default_model_id
        .as_deref()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"));
    let models = opt
        .models
        .iter()
        .filter(|m| !m.id.eq_ignore_ascii_case("default"))
        .map(|m| {
            let hidden = opt.hidden_models.iter().any(|h| h == &m.id);
            let is_custom = opt.custom_models.iter().any(|c| c == &m.id);
            AgentModelItem {
                id: m.id.clone(),
                display_name: m.display_name.clone(),
                is_default: default_id == Some(m.id.as_str()),
                enabled: !hidden,
                is_custom,
                context_window: m.context_window,
                efforts: m.efforts.clone(),
                default_effort: m.default_effort.clone(),
            }
        })
        .collect();
    let install_hint = (opt.enabled && !opt.available).then(|| {
        opt.status_message
            .clone()
            .unwrap_or_else(|| match opt.agent_id.as_str() {
                "claude" => "未检测到 claude CLI：安装 Claude Code 后即可直接在本页登录".into(),
                "codex" => "未检测到 codex CLI：安装 @openai/codex 后即可直接在本页登录".into(),
                "acp" => "未检测到对应的 ACP 可执行文件：可在下方填写二进制路径或从目录安装".into(),
                _ => "未检测到该 Agent 可执行文件".into(),
            })
    });
    let config_dir = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.config_dir.clone())
        .unwrap_or_default();
    let shadow_home = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.shadow_home.clone());
    let gcp_project = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.gcp_project.clone());
    let gcp_location = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.gcp_location.clone());
    let binary_path = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.command.clone())
        .unwrap_or_default();
    let resolved_binary_path = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.resolved_binary_path.clone());
    let has_api_key = opt.config_summary.as_ref().is_some_and(|s| {
        s.has_api_key
            || s.secret_env_keys.iter().any(|k| {
                k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                    || k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                    || k.eq_ignore_ascii_case("OPENAI_API_KEY")
                    || k.eq_ignore_ascii_case("GEMINI_API_KEY")
                    || k.eq_ignore_ascii_case("GOOGLE_API_KEY")
            })
    });
    AgentConfigItem {
        driver_kind: opt.driver_kind.clone(),
        id: opt.id.clone(),
        agent_id: opt.agent_id.clone(),
        name: opt.display_name.clone(),
        installed: opt.available,
        enabled: opt.enabled,
        origin: opt.origin,
        version: opt.version.clone(),
        status_message: opt.status_message.clone(),
        auth_state: opt.auth_state,
        auth_summary: opt.auth_summary.clone(),
        can_sign_in: opt.can_sign_in,
        can_sign_out: opt.can_sign_out,
        accent_color: opt.accent_color.clone(),
        preset_id: opt.preset_id.clone(),
        registry_id: opt.registry_id.clone(),
        registry_version: opt.registry_version.clone(),
        custom_models: opt.custom_models.clone(),
        hidden_models: opt.hidden_models.clone(),
        customized: opt.customized,
        resolved_binary_path,
        has_api_key,
        install_hint,
        binary_path,
        config_dir,
        shadow_home,
        gcp_project,
        gcp_location,
        default_model_id: default_id.map(ToOwned::to_owned),
        models,
        config_summary: opt.config_summary.clone(),
        version_info: opt.version_info.clone(),
        usage_limits: opt.usage_limits.clone(),
        local_usage: None,
    }
}

/// Active Composer quota warning descriptor returned by `DesktopState::active_composer_quota_warning`.
#[derive(Debug, Clone)]
pub struct ComposerQuotaWarning {
    pub dismiss_key: String,
    #[allow(dead_code)]
    pub instance_id: String,
    pub instance_name: String,
    pub window_label: String,
    pub used_percent: f64,
    pub resets_at_ms: Option<i64>,
    pub switch_target: Option<(String, String)>,
}

/// Canonical deduplication key identifying the underlying CLI runtime shared across multi-instances.
pub(crate) fn agent_version_runtime_key(agent: &AgentConfigItem) -> String {
    if matches!(agent.origin, Some(AgentInstanceOrigin::Registry))
        || agent.registry_id.is_some()
        || agent
            .version_info
            .as_ref()
            .is_some_and(|v| v.install_method == AgentInstallMethod::AcpRegistry)
    {
        return format!(
            "registry:{}",
            agent.registry_id.as_deref().unwrap_or(&agent.id)
        );
    }
    if let Some(bin) = agent
        .resolved_binary_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("bin:{bin}");
    }
    if let Some(vi) = &agent.version_info
        && let Some(pkg) = vi
            .package_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return format!("pkg:{:?}:{pkg}", vi.install_method);
    }
    if !agent.binary_path.trim().is_empty() {
        return format!("cmd:{}", agent.binary_path.trim());
    }
    format!("id:{}", agent.id)
}

fn agent_option_runtime_key(opt: &AgentInstanceOption) -> String {
    if matches!(opt.origin, Some(AgentInstanceOrigin::Registry))
        || opt.registry_id.is_some()
        || opt
            .version_info
            .as_ref()
            .is_some_and(|v| v.install_method == AgentInstallMethod::AcpRegistry)
    {
        return format!("registry:{}", opt.registry_id.as_deref().unwrap_or(&opt.id));
    }
    if let Some(bin) = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.resolved_binary_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("bin:{bin}");
    }
    if let Some(vi) = &opt.version_info
        && let Some(pkg) = vi
            .package_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return format!("pkg:{:?}:{pkg}", vi.install_method);
    }
    if let Some(cmd) = opt
        .config_summary
        .as_ref()
        .and_then(|s| s.command.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("cmd:{cmd}");
    }
    format!("id:{}", opt.id)
}

fn format_agent_chip_label(inst: &AgentInstanceOption, model_id: Option<&str>) -> String {
    if let Some(mid) = model_id
        && let Some(model) = inst.models.iter().find(|m| m.id == mid)
    {
        return model.display_name.clone();
    }
    inst.display_name.clone()
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn read_system_clipboard_text() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("pbpaste").output().ok()?;
        if out.status.success() {
            return String::from_utf8(out.stdout).ok();
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", "Get-Clipboard"])
            .output()
            .ok()?;
        if out.status.success() {
            return String::from_utf8(out.stdout).ok();
        }
        None
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for (bin, args) in [
            ("wl-paste", &["-n"][..]),
            ("xclip", &["-selection", "clipboard", "-o"][..]),
        ] {
            if let Ok(out) = std::process::Command::new(bin).args(args).output()
                && out.status.success()
                && let Ok(text) = String::from_utf8(out.stdout)
            {
                return Some(text);
            }
        }
        None
    }
}

/// Live preview parsed from an entered `pigcode://pair?v=1&d=...` URI or raw JSON payload
/// (matching Orca's `parseHostAccessLink` + loopback detection).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPairLink {
    pub host_name: String,
    pub endpoint_summary: String,
    pub has_lan: bool,
    pub has_relay: bool,
    pub needs_loopback_opt_in: bool,
    pub debug_relay: bool,
    pub expired: bool,
}

#[must_use]
pub fn parse_pair_link_preview(raw: &str) -> Option<Result<ParsedPairLink, String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let payload = match DesktopPairPayload::from_uri_or_json(trimmed) {
        Ok(p) => p,
        Err(_) => {
            return Some(Err(
                "无效的访问链接：请粘贴以 pigcode://pair? 开头的链接或完整配对 JSON".into(),
            ));
        }
    };
    // Validate the invitation before showing a destination or asking the
    // user to connect. Never render credentials or raw transport errors.
    if let Err(err) = payload.validate(None, cfg!(debug_assertions)) {
        use pigcode_protocol::pairing::PairingError;
        return Some(Err(match err {
            PairingError::RelayUrl(_) => "中继地址无效，请使用 wss:// 地址重新生成访问链接",
            PairingError::InvalidLanAddress(_) => "局域网地址无效，请在对端重新生成访问链接",
            PairingError::NoTransportEndpoint => "此链接未提供局域网或中继地址",
            PairingError::InvalidPayloadType { .. } => {
                "请使用桌面端访问链接，手机配对码无法添加远程主机"
            }
            _ => "访问链接不完整或版本不兼容，请在对端重新生成",
        }
        .into()));
    }
    let has_lan = !payload.lan_addresses.is_empty();
    let relay_host = payload.relay_url.as_deref();
    let has_relay = relay_host.is_some();
    // Only the debug transport accepts a plain loopback relay, and only
    // after a separate opt-in. A public relay is still required to use TLS.
    let debug_relay = relay_host
        .is_some_and(|address| pigcode_protocol::normalize_relay_url(address, false).is_err());
    let needs_loopback_opt_in = debug_relay
        || (!has_relay
            && has_lan
            && payload
                .lan_addresses
                .iter()
                .all(|addr| is_loopback_endpoint(addr)));

    let mut parts: Vec<String> = Vec::new();
    if let Some(first_lan) = payload.lan_addresses.first() {
        parts.push(display_endpoint(first_lan));
    }
    if let Some(relay) = relay_host {
        parts.push(display_endpoint(relay));
    }
    let endpoint_summary = if parts.is_empty() {
        "未指定连接地址".into()
    } else {
        parts.join(" · ")
    };

    let now_ms = chrono::Utc::now().timestamp_millis();
    let expired = payload.expires_at <= now_ms;

    Some(Ok(ParsedPairLink {
        host_name: payload.host_name,
        endpoint_summary,
        has_lan,
        has_relay,
        needs_loopback_opt_in,
        debug_relay,
        expired,
    }))
}

fn display_endpoint(raw: &str) -> String {
    let Ok(url) = url::Url::parse(raw.trim()) else {
        return "无效地址".to_owned();
    };
    url[url::Position::BeforeHost..url::Position::AfterPort].to_owned()
}

fn is_loopback_endpoint(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|url| match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    })
}

/// Human-readable Chinese label for [`PermissionMode`].
#[must_use]
pub const fn permission_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::FullAccess => "完全访问",
        PermissionMode::AutoAcceptEdits => "自动接受编辑",
        PermissionMode::Auto => "自动",
        PermissionMode::ApprovalRequired => "执行前确认",
    }
}

/// Validates that a preview URL uses `http://` or `https://` and contains no CRLF, whitespace,
/// or control characters before passing it to an external opener or raw HTTP request.
#[must_use]
pub(crate) fn is_safe_preview_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    !rest.is_empty() && !rest.starts_with('/')
}

/// Performs a short, bounded TCP + HTTP/1.1 GET probe against a local preview URL.
pub(crate) fn probe_url_blocking(raw_url: &str) -> LocalPreviewProbeStatus {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return LocalPreviewProbeStatus::Offline {
            reason: "未填写预览地址".into(),
        };
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return LocalPreviewProbeStatus::Offline {
            reason: "预览地址包含非法空白或控制字符".into(),
        };
    }
    let (default_port, rest) = if let Some(s) = trimmed.strip_prefix("https://") {
        (443u16, s)
    } else if let Some(s) = trimmed.strip_prefix("http://") {
        (80u16, s)
    } else if trimmed.contains("://") {
        return LocalPreviewProbeStatus::Offline {
            reason: "仅支持 http:// 或 https:// 协议".into(),
        };
    } else {
        (80u16, trimmed)
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        if let Some(end) = after_bracket.find(']') {
            let h = &after_bracket[..end];
            let p = after_bracket[end + 1..]
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(default_port);
            (h, p)
        } else {
            return LocalPreviewProbeStatus::Offline {
                reason: "IPv6 地址格式无效".into(),
            };
        }
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let Ok(p) = p_str.parse::<u16>() else {
            return LocalPreviewProbeStatus::Offline {
                reason: "端口号格式无效".into(),
            };
        };
        (h, p)
    } else {
        (authority, default_port)
    };
    if host.is_empty() {
        return LocalPreviewProbeStatus::Offline {
            reason: "主机名为空".into(),
        };
    }

    let timeout = Duration::from_millis(600);
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return LocalPreviewProbeStatus::Offline {
            reason: format!("无法解析主机 {host}:{port}"),
        };
    };
    let Some(sock_addr) = addrs.next() else {
        return LocalPreviewProbeStatus::Offline {
            reason: format!("未找到 {host}:{port} 可用地址"),
        };
    };

    let started = Instant::now();
    let mut stream = match TcpStream::connect_timeout(&sock_addr, timeout) {
        Ok(s) => s,
        Err(err) => {
            return LocalPreviewProbeStatus::Offline {
                reason: format!("连接失败（{host}:{port}：{err}）"),
            };
        }
    };
    drop(stream.set_read_timeout(Some(timeout)));
    drop(stream.set_write_timeout(Some(timeout)));

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: pigcode-desktop/0.1\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return LocalPreviewProbeStatus::Online {
            status_code: None,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            title: None,
        };
    }

    let mut buf = [0u8; 8192];
    let mut total = 0usize;
    while total < buf.len() {
        match stream.read(&mut buf[total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let response = String::from_utf8_lossy(&buf[..total]);
    let status_code = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok());
    let title = extract_html_title(&response);
    LocalPreviewProbeStatus::Online {
        status_code,
        latency_ms,
        title,
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start_tag = lower.find("<title")?;
    let after_open = html[start_tag..].find('>')? + start_tag + 1;
    let end_rel = lower[after_open..].find("</title>")?;
    let raw = html[after_open..after_open + end_rel].trim();
    if raw.is_empty() {
        return None;
    }
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(collapsed.chars().take(80).collect())
}

/// Concise localized Chinese label for a canonical reasoning effort level, falling back to the
/// provider's `label` (or raw `value`) for custom provider-defined effort levels.
#[must_use]
pub fn effort_short_label<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" => "关",
        "minimal" => "极低",
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "超高",
        "max" => "最高",
        _ => {
            if !fallback.trim().is_empty() {
                fallback
            } else {
                value
            }
        }
    }
}

fn is_valid_instance_slug(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
}

fn sample_fallback_models_for_provider(provider: MultiInstanceProvider) -> Vec<AgentModelItem> {
    match provider {
        MultiInstanceProvider::Claude => vec![
            AgentModelItem {
                id: "claude-sonnet-4-5".into(),
                display_name: "Claude Sonnet 4.5".into(),
                is_default: true,
                enabled: true,
                is_custom: false,
                context_window: Some(200),
                efforts: crate::state::sample_effort_options(&[
                    "low", "medium", "high", "xhigh", "max",
                ]),
                default_effort: Some("high".into()),
            },
            AgentModelItem {
                id: "claude-opus-4-1".into(),
                display_name: "Claude Opus 4.1".into(),
                is_default: false,
                enabled: true,
                is_custom: false,
                context_window: Some(200),
                efforts: crate::state::sample_effort_options(&[
                    "low", "medium", "high", "xhigh", "max",
                ]),
                default_effort: Some("high".into()),
            },
        ],
        MultiInstanceProvider::Antigravity => vec![
            AgentModelItem {
                id: "gemini-3.1-pro".into(),
                display_name: "Gemini 3.1 Pro".into(),
                is_default: true,
                enabled: true,
                is_custom: false,
                context_window: Some(1000),
                efforts: crate::state::sample_effort_options(&["low", "medium", "high"]),
                default_effort: Some("high".into()),
            },
            AgentModelItem {
                id: "claude-sonnet-4.6".into(),
                display_name: "Claude Sonnet 4.6".into(),
                is_default: false,
                enabled: true,
                is_custom: false,
                context_window: Some(200),
                efforts: crate::state::sample_effort_options(&["low", "medium", "high"]),
                default_effort: Some("medium".into()),
            },
        ],
        MultiInstanceProvider::OpenCode => vec![
            AgentModelItem {
                id: "deepseek/deepseek-v4-pro".into(),
                display_name: "DeepSeek V4 Pro".into(),
                is_default: true,
                enabled: true,
                is_custom: false,
                context_window: Some(256),
                efforts: crate::state::sample_effort_options(&["none", "low", "high", "max"]),
                default_effort: Some("high".into()),
            },
            AgentModelItem {
                id: "opencode/big-pickle".into(),
                display_name: "Big Pickle".into(),
                is_default: false,
                enabled: true,
                is_custom: false,
                context_window: Some(128),
                efforts: Vec::new(),
                default_effort: None,
            },
        ],
        MultiInstanceProvider::Codex => vec![
            AgentModelItem {
                id: "gpt-5.4".into(),
                display_name: "GPT-5.4".into(),
                is_default: true,
                enabled: true,
                is_custom: false,
                context_window: Some(256),
                efforts: crate::state::sample_effort_options(&[
                    "none", "minimal", "low", "medium", "high", "xhigh",
                ]),
                default_effort: Some("medium".into()),
            },
            AgentModelItem {
                id: "gpt-5.4-mini".into(),
                display_name: "GPT-5.4 Mini".into(),
                is_default: false,
                enabled: true,
                is_custom: false,
                context_window: Some(256),
                efforts: crate::state::sample_effort_options(&[
                    "none", "minimal", "low", "medium", "high",
                ]),
                default_effort: Some("medium".into()),
            },
        ],
        _ => Vec::new(),
    }
}

fn split_legacy_leveled_model_id(raw: &str) -> Option<(&str, &str)> {
    const LEVELS: &[&str] = &["xhigh", "minimal", "medium", "none", "low", "high", "max"];
    let trimmed = raw.trim();
    for sep in [':', '-'] {
        if let Some((base, suffix)) = trimmed.rsplit_once(sep)
            && !base.is_empty()
            && LEVELS.iter().any(|lvl| suffix.eq_ignore_ascii_case(lvl))
        {
            return Some((base, suffix));
        }
    }
    None
}

fn resolve_legacy_leveled_model(
    inst: &AgentInstanceOption,
    requested_model_id: &str,
    is_visible: &dyn Fn(&str) -> bool,
) -> Option<(String, String)> {
    let (base_id, level) = split_legacy_leveled_model_id(requested_model_id)?;
    let base_model = inst
        .models
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(base_id) && is_visible(&m.id))?;
    let matched_effort = base_model
        .efforts
        .iter()
        .find(|opt| opt.value.eq_ignore_ascii_case(level))?;
    Some((base_model.id.clone(), matched_effort.value.clone()))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserSettingsDisk {
    #[serde(default = "default_true_bool")]
    route_agent_to_builtin: bool,
    #[serde(default)]
    default_homepage: String,
    #[serde(default = "default_true_bool")]
    shared_profile: bool,
    #[serde(default)]
    html_click_opens_browser: bool,
    #[serde(default)]
    ignore_certificate_errors: bool,
    #[serde(default)]
    managed_chrome_binary: String,
    #[serde(default)]
    remote_cdp_url: String,
}

const fn default_true_bool() -> bool {
    true
}

fn is_external_chrome_grant(tab_id: &str) -> bool {
    tab_id.starts_with("local-chrome-")
        || tab_id.starts_with("managed-chrome-")
        || tab_id.starts_with("remote-cdp-")
}

fn find_enabled_builtin_skill<'a>(
    skills: &'a [SkillSummary],
    primary: &str,
    legacy: &str,
) -> Option<&'a SkillSummary> {
    let matches_key = |s: &SkillSummary, key: &str| {
        s.enabled
            && s.shadowed_by.is_none()
            && (s.name.eq_ignore_ascii_case(key) || s.slug.eq_ignore_ascii_case(key))
    };
    skills
        .iter()
        .find(|s| matches_key(s, primary))
        .or_else(|| skills.iter().find(|s| matches_key(s, legacy)))
}

pub(crate) fn classify_automation_tool(
    tool_name: &str,
) -> Option<(crate::state::AutomationPreviewKind, &str)> {
    use crate::state::AutomationPreviewKind;

    let trimmed = tool_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let bare = trimmed
        .rsplit("__")
        .next()
        .unwrap_or(trimmed)
        .rsplit(['/', ':', '.'])
        .next()
        .unwrap_or(trimmed);
    let bare_lower = bare.to_ascii_lowercase();
    let is_pigcode_browser = matches!(
        bare_lower.as_str(),
        "browser_open"
            | "browser_tabs"
            | "browser_list_tabs"
            | "browser_run"
            | "browser_snapshot"
            | "browser_find"
            | "browser_query"
            | "browser_element_info"
            | "browser_read_page"
            | "browser_get_text"
            | "browser_get_page_text"
            | "browser_click"
            | "browser_type"
            | "browser_key"
            | "browser_scroll"
            | "browser_screenshot"
            | "browser_console_messages"
            | "browser_network_requests"
            | "browser_diagnostics"
            | "browser_resize"
            | "browser_upload_image"
            | "browser_list_downloads"
            | "browser_download_media"
            | "browser_recording"
            | "browser_clipboard"
            | "browser_update_plan"
            | "browser_finalize_tabs"
            | "browser_request_human"
            | "browser_request_human_takeover"
            | "browser_attach_chrome"
            | "browser_close"
            | "browser_close_tab"
    );
    let is_browser_server = lower.starts_with("mcp__browser-use__")
        || lower == "browser-use"
        || lower.starts_with("browser-use/")
        || lower.starts_with("browser-use:")
        || lower.starts_with("browser-use.")
        || lower.contains("pigcode-browser-use");
    if is_browser_server || is_pigcode_browser {
        return Some((AutomationPreviewKind::Browser, bare));
    }
    let is_pigcode_computer = matches!(
        bare_lower.as_str(),
        "computer_permissions"
            | "computer_windows"
            | "computer_displays"
            | "computer_switch_display"
            | "computer_screenshot"
            | "computer_appshot"
            | "computer_ax_snapshot"
            | "computer_ax_elements"
            | "computer_ax_find"
            | "computer_ax_press"
            | "computer_ax_set_value"
            | "computer_ax_perform_action"
            | "computer_ax_select_text"
            | "computer_click"
            | "computer_type"
            | "computer_paste"
            | "computer_key"
            | "computer_scroll"
            | "computer_open_app"
            | "computer_focus_app"
            | "computer_request_access"
            | "computer_list_granted_apps"
            | "computer_read_clipboard"
            | "computer_write_clipboard"
            | "computer_clipboard"
            | "computer_run"
    );
    let is_computer_server = lower.starts_with("mcp__desktop-control__")
        || lower == "desktop-control"
        || lower.starts_with("desktop-control/")
        || lower.starts_with("desktop-control:")
        || lower.starts_with("desktop-control.")
        || lower.starts_with("mcp__computer-use__")
        || lower == "computer-use"
        || lower.starts_with("computer-use/")
        || lower.starts_with("computer-use:")
        || lower.starts_with("computer-use.")
        || lower.contains("pigcode-computer-use");
    if is_computer_server || is_pigcode_computer {
        return Some((AutomationPreviewKind::ComputerUse, bare));
    }
    None
}

fn extract_last_attachment_id(parsed: &serde_json::Value) -> Option<String> {
    if let Some(steps) = parsed.get("steps").and_then(serde_json::Value::as_array) {
        for step in steps.iter().rev() {
            if let Some(att) = step
                .get("attachmentId")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(att.to_owned());
            }
        }
    }
    parsed
        .get("attachmentId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn browser_tool_action_label(bare: &str) -> &'static str {
    match bare {
        "browser_open" => "正在打开网页",
        "browser_snapshot"
        | "browser_find"
        | "browser_query"
        | "browser_read_page"
        | "browser_get_text"
        | "browser_get_page_text" => "正在分析页面结构",
        "browser_run" => "正在执行页面操作",
        "browser_screenshot" => "正在截取页面画面",
        "browser_recording" => "正在录制操作动图",
        "browser_upload_image" => "正在上传图片",
        "browser_request_human" | "browser_request_human_takeover" => "等待人工接管浏览器",
        "browser_finalize_tabs" | "browser_tabs" => "正在整理标签页",
        "browser_console_messages" | "browser_network_requests" => "正在检查控制台与网络",
        "browser_attach_chrome" => "正在接入本机 Chrome",
        _ => "正在操控内置浏览器",
    }
}

fn computer_tool_action_label(bare: &str) -> &'static str {
    match bare {
        "computer_appshot" | "computer_screenshot" => "正在截取桌面画面",
        "computer_ax_snapshot" | "computer_ax_find" | "computer_ax_elements" => {
            "正在读取界面控件树"
        }
        "computer_ax_press" | "computer_ax_set_value" | "computer_ax_select_text" => {
            "正在操作原生界面控件"
        }
        "computer_open_app" | "computer_focus_app" => "正在切换目标应用",
        "computer_run" | "computer_click" | "computer_type" | "computer_key"
        | "computer_scroll" | "computer_paste" => "正在执行桌面操作",
        "computer_windows" | "computer_displays" => "正在扫描桌面窗口",
        _ => "正在执行桌面控制",
    }
}

#[cfg(test)]
pub(crate) fn validate_kill_switch_hotkey(hotkey: &str) -> Result<(), String> {
    let trimmed = hotkey.trim();
    if trimmed.is_empty() {
        return Err("急停快捷键不能为空".to_owned());
    }
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return Err("急停快捷键格式无效，需包含修饰键与主键（如 Ctrl+Shift+Esc）".to_owned());
    }
    let mut seen_mods: HashSet<&'static str> = HashSet::new();
    let mut key_count = 0usize;
    for part in parts {
        let lower = part.to_ascii_lowercase();
        let canonical_mod = match lower.as_str() {
            "ctrl" | "control" => Some("ctrl"),
            "cmd" | "command" | "meta" | "super" => Some("meta"),
            "alt" | "option" => Some("alt"),
            "shift" => Some("shift"),
            _ => None,
        };
        if let Some(m) = canonical_mod {
            if !seen_mods.insert(m) {
                return Err(format!("急停快捷键包含重复修饰键：{part}"));
            }
            continue;
        }
        let supported_key = matches!(
            lower.as_str(),
            "esc"
                | "escape"
                | "space"
                | "tab"
                | "enter"
                | "return"
                | "backspace"
                | "delete"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
                | "up"
                | "down"
                | "left"
                | "right"
                | "pause"
                | "break"
                | "f1"
                | "f2"
                | "f3"
                | "f4"
                | "f5"
                | "f6"
                | "f7"
                | "f8"
                | "f9"
                | "f10"
                | "f11"
                | "f12"
        ) || (part.len() == 1 && part.as_bytes()[0].is_ascii_alphanumeric());
        if supported_key {
            key_count += 1;
        } else {
            return Err(format!("急停快捷键包含不支持的按键：{part}"));
        }
    }
    if seen_mods.is_empty() || key_count != 1 {
        return Err("急停快捷键须由至少一个修饰键加一个主键组成（如 Ctrl+Shift+Esc）".to_owned());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Pigcode Bots State Machine, RPC Dispatch & `host.desktopActivity` Heartbeat
// ---------------------------------------------------------------------------

/// Interval for `host.desktopActivity` heartbeats powering Desktop-suppression cascade.
pub const DESKTOP_ACTIVITY_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

impl DesktopState {
    /// Returns `true` when `thread_id` is a host-delegated child thread (`parent_thread_id.is_some()`).
    #[must_use]
    pub fn is_delegated_child_thread(&self, thread_id: &str) -> bool {
        if self
            .store
            .thread(&ThreadId(thread_id.to_owned()))
            .and_then(|t| t.parent_thread_id.as_ref())
            .is_some()
        {
            return true;
        }
        self.delegated_tasks_by_thread
            .values()
            .any(|tasks| tasks.iter().any(|t| t.child_thread_id.0 == thread_id))
    }

    /// Returns cached cross-agent delegated tasks owned by `thread_id`.
    #[must_use]
    pub fn delegated_tasks_for_thread(
        &self,
        thread_id: &str,
    ) -> &[pigcode_protocol::DelegatedTaskView] {
        self.delegated_tasks_by_thread
            .get(thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Counts currently active (non-terminal) delegated subagent tasks belonging to `thread_id`.
    #[must_use]
    pub fn active_delegated_subagent_count(&self, thread_id: &str) -> usize {
        if let Some(tasks) = self.delegated_tasks_by_thread.get(thread_id) {
            return tasks.iter().filter(|t| !t.status.is_terminal()).count();
        }
        // Fallback before `thread.listSubagents` finishes hydrating: count live child threads in store.
        self.store
            .threads()
            .filter(|th| {
                th.parent_thread_id
                    .as_ref()
                    .is_some_and(|p| p.0 == thread_id)
                    && matches!(
                        th.status,
                        ThreadStatus::Queued
                            | ThreadStatus::Running
                            | ThreadStatus::WaitingApproval
                    )
            })
            .count()
    }

    /// Triggers an async `thread.listSubagents` refresh for `thread_id`.
    pub fn refresh_thread_subagents(&self, host_id: HostId, thread_id: ThreadId) {
        self.send_bridge(BridgeCommand::ThreadListSubagents { host_id, thread_id });
    }

    /// Returns the first delegated subagent of the currently active thread that has a live pending
    /// approval or interactive question ready to surface directly above the main chat composer
    /// (ZCode `chat.interactionOrigin.subagent` parity).
    #[must_use]
    pub fn active_thread_subagent_pending_request(
        &self,
    ) -> Option<(
        &pigcode_protocol::DelegatedTaskView,
        &pigcode_protocol::PendingRequestView,
    )> {
        let HomeView::Thread(tid) = &self.home_view else {
            return None;
        };
        let tasks = self.delegated_tasks_for_thread(tid);
        // Prioritize tasks explicitly marked with `pending_kind`, then any non-terminal child.
        tasks
            .iter()
            .filter(|task| task.pending_kind.is_some())
            .chain(tasks.iter().filter(|task| task.pending_kind.is_none()))
            .find_map(|task| {
                self.store
                    .timeline(&task.child_thread_id)
                    .and_then(|tl| tl.first_pending_request())
                    .map(|req| (task, req))
            })
    }

    /// Opens `子代理目录` as a tab directly inside the main conversation header multi-tab strip.
    pub fn open_subagent_directory_tab(&mut self) {
        self.composer_subagent_popover_open = false;
        self.thread_details_popover_open = false;
        self.workbench_subagent_model_picker_open = None;
        if self.workbench.maximized {
            self.workbench.full_view_chat.surface = crate::state::FullViewSurface::Conversation;
        }
        if let HomeView::Thread(tid) = &self.home_view {
            let tid = tid.clone();
            self.thread_subagent_directory_open.insert(tid.clone());
            self.active_thread_tab = "subagent-directory".into();
            if self.live_mode {
                let host_id = self.active_thread_host_id();
                self.refresh_thread_subagents(host_id, ThreadId(tid));
            }
        }
    }

    /// Closes the `子代理目录` tab inside the main conversation header and returns to `"main"`.
    pub fn close_subagent_directory_tab(&mut self) {
        if let HomeView::Thread(tid) = &self.home_view {
            self.thread_subagent_directory_open.remove(tid);
        }
        if self.active_thread_tab == "subagent-directory" {
            self.active_thread_tab = "main".into();
        }
    }

    /// Opens (or focuses) a delegated child thread as a tab directly inside the main conversation
    /// header multi-tab strip, subscribing to its live timeline stream without leaving the parent
    /// conversation context.
    pub fn open_subagent_tab(&mut self, child_thread_id: &str, title_hint: Option<&str>) {
        self.composer_subagent_popover_open = false;
        self.thread_details_popover_open = false;
        self.workbench_subagent_model_picker_open = None;
        let cid = child_thread_id.trim();
        if cid.is_empty() {
            return;
        }
        let resolved_title = title_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| crate::ui::transcript::strip_subagent_brand_prefix(s).to_owned())
            .or_else(|| {
                self.store
                    .thread(&ThreadId(cid.to_owned()))
                    .map(|th| {
                        crate::ui::transcript::strip_subagent_brand_prefix(&th.title).to_owned()
                    })
                    .filter(|t| !t.trim().is_empty())
            })
            .unwrap_or_else(|| "子代理".to_owned());

        if self.workbench.maximized {
            self.workbench.full_view_chat.surface = crate::state::FullViewSurface::Conversation;
        }
        self.dismissed_thread_subagent_tabs.remove(cid);
        if let HomeView::Thread(parent_tid) = &self.home_view {
            let entries = self
                .pinned_thread_subagent_tabs
                .entry(parent_tid.clone())
                .or_default();
            if let Some(existing) = entries.iter_mut().find(|(id, _)| id == cid) {
                if !resolved_title.is_empty() {
                    existing.1 = resolved_title;
                }
            } else {
                entries.push((cid.to_owned(), resolved_title));
            }
        }
        self.active_thread_tab = format!("subagent:{cid}");
        self.workbench_subagent_drafts
            .entry(cid.to_owned())
            .or_insert_with(|| rune::TextEdit::new(""));

        let host_id = self
            .store
            .thread(&ThreadId(cid.to_owned()))
            .map(|th| th.host_id.clone())
            .or_else(|| self.active_thread().map(|th| HostId(th.host_id.clone())))
            .unwrap_or_else(|| {
                self.local_host_id
                    .clone()
                    .unwrap_or_else(|| HostId("local".to_owned()))
            });

        self.send_bridge(BridgeCommand::SubagentSubscribe {
            host_id,
            thread_id: ThreadId(cid.to_owned()),
        });
    }

    /// Closes a subagent tab in the main conversation header; if active, falls back cleanly to `"main"`.
    pub fn close_thread_subagent_tab(&mut self, child_thread_id: &str) {
        let cid = child_thread_id.trim();
        if cid.is_empty() {
            return;
        }
        self.dismissed_thread_subagent_tabs.insert(cid.to_owned());
        if let HomeView::Thread(parent_tid) = &self.home_view
            && let Some(entries) = self.pinned_thread_subagent_tabs.get_mut(parent_tid)
        {
            entries.retain(|(id, _)| id != cid);
        }
        if self.workbench_subagent_model_picker_open.as_deref() == Some(cid) {
            self.workbench_subagent_model_picker_open = None;
        }
        if self.active_thread_tab == format!("subagent:{cid}") {
            self.active_thread_tab = "main".into();
        }
    }

    /// Sends a direct human follow-up prompt to a delegated child thread from the Workbench composer.
    pub fn send_message_to_subagent(&mut self, child_thread_id: &str) {
        let prompt = self
            .workbench_subagent_drafts
            .get_mut(child_thread_id)
            .map(|edit| {
                let text = edit.text.trim().to_owned();
                if !text.is_empty() {
                    edit.clear();
                }
                text
            })
            .unwrap_or_default();
        if prompt.is_empty() {
            return;
        }
        let Some(child_summary) = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .cloned()
        else {
            self.show_toast("未找到对应子代理会话");
            return;
        };
        let send_id = self.next_local_send_id;
        self.next_local_send_id = self.next_local_send_id.wrapping_add(1);
        let chosen_model = self
            .workbench_subagent_model_overrides
            .get(child_thread_id)
            .cloned()
            .or(child_summary.last_model_id);
        self.send_bridge(BridgeCommand::RunStart {
            kb_refs: Vec::new(),
            local_send_id: send_id,
            host_id: child_summary.host_id,
            thread_id: child_summary.id,
            text: prompt,
            instance_id: child_summary.default_instance_id,
            model_id: chosen_model,
            effort: None,
            permission_mode: Some(child_summary.permission_mode),
            plan_mode: Some(child_summary.plan_mode),
            images: Vec::new(),
            skill_refs: Vec::new(),
        });
    }

    /// Re-runs a failed or completed delegated subagent using its original initial prompt and the
    /// currently selected Workbench model override (one-click recovery from rate-limit / quota errors).
    pub fn retry_subagent_task(&mut self, child_thread_id: &str) {
        let Some(child_summary) = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .cloned()
        else {
            self.show_toast("未找到对应子代理会话");
            return;
        };
        let original_prompt = self
            .store
            .timeline(&child_summary.id)
            .and_then(|tl| {
                tl.projected_turns()
                    .into_iter()
                    .find_map(|turn| turn.user_text)
            })
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "请重新执行上一项子代理委派任务并输出最终结论。".to_owned());
        let chosen_model = self
            .workbench_subagent_model_overrides
            .get(child_thread_id)
            .cloned()
            .or(child_summary.last_model_id);
        let send_id = self.next_local_send_id;
        self.next_local_send_id = self.next_local_send_id.wrapping_add(1);
        self.send_bridge(BridgeCommand::RunStart {
            kb_refs: Vec::new(),
            local_send_id: send_id,
            host_id: child_summary.host_id,
            thread_id: child_summary.id,
            text: original_prompt,
            instance_id: child_summary.default_instance_id,
            model_id: chosen_model,
            effort: None,
            permission_mode: Some(child_summary.permission_mode),
            plan_mode: Some(child_summary.plan_mode),
            images: Vec::new(),
            skill_refs: Vec::new(),
        });
        self.show_toast("已重新派发子代理任务");
    }

    /// Opens the right-hand Workbench Diff tab loaded with the live git diff of a Worktree-isolated
    /// delegated child thread.
    pub fn open_subagent_worktree_diff(&mut self, child_thread_id: &str) {
        let Some(child_summary) = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .cloned()
        else {
            self.show_toast("未找到对应子代理会话");
            return;
        };
        self.workbench.open = true;
        self.workbench.diff_scope = WorkbenchDiffScope::Workspace;
        self.workbench.diff_base_checkpoint_id = None;
        self.workbench.diff_to_checkpoint_id = None;
        self.workbench.open_or_replace_new_tab(WorkbenchTab {
            id: "tab:diff".into(),
            kind: WorkbenchTabKind::Diff,
            title: "改动".into(),
            badge: None,
            closable: true,
            preview: false,
        });
        if self.live_mode {
            self.send_bridge(BridgeCommand::CheckpointDiff {
                host_id: child_summary.host_id,
                thread_id: child_summary.id,
                from_checkpoint_id: None,
                to_checkpoint_id: None,
                request_id: None,
            });
        } else {
            self.workbench.apply_patch_text(SAMPLE_DIFF_PATCH, false);
        }
    }

    /// Fetches `subagent.list` for the active/settings host so `@Subagent` and `Settings -> 子代理`
    /// stay synchronized with `settings.json["delegation.subagents"]`.
    pub fn refresh_subagent_profiles(&self) {
        if !self.live_mode {
            return;
        }
        let host_id = if self.nav == PrimaryNav::Settings {
            self.settings_target_host_id()
        } else {
            self.active_thread_host_id()
        };
        self.send_bridge(BridgeCommand::SubagentList { host_id });
    }

    /// Rebuilds `composer.available_subagents` from enabled [`SubagentProfile`] presets followed by
    /// enabled & available target Agent instances on the active host.
    pub fn sync_composer_subagents(&mut self) {
        let mut out: Vec<SubagentMentionCandidate> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();

        for profile in &self.subagent_profiles {
            if !profile.enabled {
                continue;
            }
            let key = profile.name.trim().to_ascii_lowercase();
            if key.is_empty() || !seen_names.insert(key) {
                continue;
            }
            let desc = if profile.description.trim().is_empty() {
                if profile.read_only {
                    "只读预设子代理".to_owned()
                } else {
                    "自定义子代理预设".to_owned()
                }
            } else {
                profile.description.clone()
            };
            out.push(SubagentMentionCandidate {
                id: format!("profile:{}", profile.id),
                name: profile.name.clone(),
                description: desc,
                profile_name: Some(profile.name.clone()),
                target_agent_id: profile.target_agent_id.clone(),
                target_instance_id: profile.target_instance_id.clone(),
                target_model_id: profile.target_model_id.clone(),
                isolation: Some(profile.isolation.clone()),
                read_only: profile.read_only,
            });
        }

        let host_id = self.active_thread_host_id();
        if let Some(slot) = self.store.host_slot(&host_id) {
            for agent in &slot.agents {
                if !agent.enabled || !agent.available {
                    continue;
                }
                let display = agent.display_name.trim();
                let key = display.to_ascii_lowercase();
                if key.is_empty() || !seen_names.insert(key) {
                    continue;
                }
                let desc = format!("跨 Agent 委派至 {} 执行", display);
                out.push(SubagentMentionCandidate {
                    id: format!("agent:{}", agent.id),
                    name: display.to_owned(),
                    description: desc,
                    profile_name: None,
                    target_agent_id: Some(agent.agent_id.clone()),
                    target_instance_id: Some(agent.id.clone()),
                    target_model_id: None,
                    isolation: Some("shared".into()),
                    read_only: false,
                });
            }
        }

        if out.is_empty() {
            out = crate::composer::default_subagent_mention_candidates();
        }
        self.composer.available_subagents = out;
    }

    /// Toggles `enabled` on a [`SubagentProfile`] and persists via `subagent.upsert`.
    pub fn toggle_subagent_profile_enabled(&mut self, profile_id: &str) {
        let Some(idx) = self
            .subagent_profiles
            .iter()
            .position(|p| p.id == profile_id)
        else {
            return;
        };
        self.subagent_profiles[idx].enabled = !self.subagent_profiles[idx].enabled;
        let updated = self.subagent_profiles[idx].clone();
        self.sync_composer_subagents();
        if self.live_mode {
            let host_id = self.settings_target_host_id();
            self.send_bridge(BridgeCommand::SubagentUpsert {
                host_id,
                params: SubagentUpsertParams { profile: updated },
            });
        }
    }

    /// Opens the inline editor in `Settings -> 子代理` for creating a brand-new custom Subagent.
    pub fn open_subagent_editor_new(&mut self) {
        let ed = &mut self.subagent_editor;
        ed.editing_id = Some(String::new());
        ed.is_builtin = false;
        ed.name.replace_text("");
        ed.description.replace_text("");
        ed.target_agent_id.clear();
        ed.target_instance_id.clear();
        ed.target_model_id.replace_text("");
        ed.isolation = "shared".to_owned();
        ed.read_only = false;
        ed.permission_mode.clear();
        ed.tools_mode_custom = false;
        ed.allowed_tools.clear();
        ed.enabled = true;
        ed.system_prompt.replace_text("");
        ed.advanced_open = false;
        ed.open_menu = None;
        ed.model_picker_tab.clear();
        ed.model_search.replace_text("");
    }

    /// Opens the inline editor in `Settings -> 子代理` populated with an existing profile.
    pub fn open_subagent_editor_existing(&mut self, profile_id: &str) {
        let Some(profile) = self
            .subagent_profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            return;
        };
        let ed = &mut self.subagent_editor;
        ed.editing_id = Some(profile.id);
        ed.is_builtin = profile.builtin;
        ed.name.replace_text(&profile.name);
        ed.description.replace_text(&profile.description);
        ed.target_agent_id = profile.target_agent_id.unwrap_or_default();
        ed.target_instance_id = profile.target_instance_id.unwrap_or_default();
        ed.target_model_id
            .replace_text(profile.target_model_id.as_deref().unwrap_or(""));
        ed.isolation = profile.isolation;
        let perm_mode = profile.permission_mode.unwrap_or_else(|| {
            if profile.read_only {
                "plan".to_owned()
            } else {
                String::new()
            }
        });
        ed.read_only = profile.read_only || perm_mode == "plan";
        ed.permission_mode = perm_mode;
        ed.tools_mode_custom = !profile.allowed_tools.is_empty();
        ed.allowed_tools = profile.allowed_tools;
        ed.enabled = profile.enabled;
        ed.system_prompt.replace_text(&profile.system_prompt);
        ed.advanced_open = false;
        ed.open_menu = None;
        ed.model_picker_tab = ed.target_instance_id.clone();
        ed.model_search.replace_text("");
    }

    /// Toggles one tool name in `subagent_editor.allowed_tools` (ZCode 9-tool custom matrix).
    pub fn toggle_subagent_editor_tool(&mut self, tool_name: &str) {
        if let Some(pos) = self
            .subagent_editor
            .allowed_tools
            .iter()
            .position(|t| t == tool_name)
        {
            self.subagent_editor.allowed_tools.remove(pos);
        } else {
            self.subagent_editor
                .allowed_tools
                .push(tool_name.to_owned());
        }
    }

    /// Closes the inline editor in `Settings -> 子代理` without saving.
    pub fn close_subagent_editor(&mut self) {
        self.subagent_editor.editing_id = None;
        self.subagent_editor.open_menu = None;
        self.subagent_editor.model_search.replace_text("");
    }

    /// Validates and persists the current [`SubagentEditorDraft`] via `subagent.upsert`.
    pub fn save_subagent_editor(&mut self) {
        let Some(editing_id) = self.subagent_editor.editing_id.clone() else {
            return;
        };
        let name = self.subagent_editor.name.text.trim().to_owned();
        if name.is_empty() {
            self.show_toast("请填写子代理名称");
            return;
        }
        let description = self.subagent_editor.description.text.trim().to_owned();
        let system_prompt = self.subagent_editor.system_prompt.text.trim().to_owned();
        let target_agent_id = (!self.subagent_editor.target_agent_id.trim().is_empty())
            .then(|| self.subagent_editor.target_agent_id.trim().to_owned());
        let target_instance_id = (!self.subagent_editor.target_instance_id.trim().is_empty())
            .then(|| self.subagent_editor.target_instance_id.trim().to_owned());
        let target_model_id = (!self.subagent_editor.target_model_id.text.trim().is_empty())
            .then(|| self.subagent_editor.target_model_id.text.trim().to_owned());
        let isolation = if self.subagent_editor.isolation == "worktree" {
            "worktree".to_owned()
        } else {
            "shared".to_owned()
        };
        let permission_mode = if !self.subagent_editor.permission_mode.trim().is_empty() {
            Some(self.subagent_editor.permission_mode.trim().to_owned())
        } else if self.subagent_editor.read_only {
            Some("plan".to_owned())
        } else {
            None
        };
        let read_only = permission_mode.as_deref() == Some("plan");
        let allowed_tools = if self.subagent_editor.tools_mode_custom {
            let mut dedup = Vec::new();
            for tool in &self.subagent_editor.allowed_tools {
                let trimmed = tool.trim();
                if !trimmed.is_empty() && !dedup.iter().any(|existing: &String| existing == trimmed)
                {
                    dedup.push(trimmed.to_owned());
                }
            }
            dedup
        } else {
            Vec::new()
        };
        let enabled = self.subagent_editor.enabled;
        let profile_id = if editing_id.is_empty() {
            let slug: String = name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            let base = if slug.is_empty() {
                let short = &uuid::Uuid::new_v4().simple().to_string()[..8];
                format!("custom:profile-{short}")
            } else {
                format!("custom:{}", slug.to_ascii_lowercase())
            };
            if self.subagent_profiles.iter().any(|p| p.id == base) {
                let short = &uuid::Uuid::new_v4().simple().to_string()[..6];
                format!("{base}-{short}")
            } else {
                base
            }
        } else {
            editing_id
        };
        let profile = SubagentProfile {
            id: profile_id.clone(),
            name: name.clone(),
            description,
            system_prompt,
            target_agent_id,
            target_instance_id,
            target_model_id,
            isolation,
            read_only,
            permission_mode,
            allowed_tools,
            enabled,
            builtin: self.subagent_editor.is_builtin,
        };

        if self.live_mode {
            let host_id = self.settings_target_host_id();
            self.send_bridge(BridgeCommand::SubagentUpsert {
                host_id,
                params: SubagentUpsertParams { profile },
            });
        } else {
            if let Some(existing) = self
                .subagent_profiles
                .iter_mut()
                .find(|p| p.id == profile_id)
            {
                *existing = profile;
            } else {
                self.subagent_profiles.push(profile);
            }
            self.subagent_editor.editing_id = None;
            self.sync_composer_subagents();
            self.show_toast(format!("已保存子代理「{name}」"));
        }
    }

    /// Deletes a custom Subagent profile (or resets a built-in override to defaults).
    pub fn delete_or_reset_subagent_profile(&mut self, profile_id: &str) {
        if self.live_mode {
            let host_id = self.settings_target_host_id();
            self.send_bridge(BridgeCommand::SubagentDelete {
                host_id,
                params: SubagentDeleteParams {
                    id: profile_id.to_owned(),
                },
            });
        } else {
            let is_builtin = self
                .subagent_profiles
                .iter()
                .find(|p| p.id == profile_id)
                .is_some_and(|p| p.builtin);
            if is_builtin {
                if let Some(def) = crate::state::default_sample_subagent_profiles()
                    .into_iter()
                    .find(|p| p.id == profile_id)
                    && let Some(slot) = self
                        .subagent_profiles
                        .iter_mut()
                        .find(|p| p.id == profile_id)
                {
                    *slot = def;
                }
                self.show_toast("已恢复内置子代理默认配置");
            } else {
                self.subagent_profiles.retain(|p| p.id != profile_id);
                self.show_toast("已删除自定义子代理");
            }
            self.subagent_editor.editing_id = None;
            self.sync_composer_subagents();
        }
    }

    /// Walks `parent_thread_id` links up to the root ancestor thread so events on nested
    /// grandchildren (depth >= 2) still refresh the active top-level thread's subagent cache.
    fn root_delegation_parent_for_thread(&self, thread_id: &ThreadId) -> Option<ThreadId> {
        let mut parent = self
            .store
            .thread(thread_id)
            .and_then(|t| t.parent_thread_id.clone())?;
        for _ in 0..8 {
            let Some(next) = self
                .store
                .thread(&parent)
                .and_then(|t| t.parent_thread_id.clone())
            else {
                break;
            };
            if next == parent {
                break;
            }
            parent = next;
        }
        Some(parent)
    }

    /// Interrupts any active or queued run on a delegated child thread.
    pub fn interrupt_subagent(&mut self, child_thread_id: &str) {
        let Some(child_summary) = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .cloned()
        else {
            return;
        };
        self.send_bridge(BridgeCommand::RunInterrupt {
            host_id: child_summary.host_id,
            thread_id: child_summary.id,
            run_id: None,
        });
    }

    /// Submits a human approval decision for a delegated child thread's pending tool call directly
    /// from the Workbench Subagent tab (strictly enforcing the human-only approval boundary).
    pub fn respond_subagent_approval(
        &mut self,
        child_thread_id: &str,
        request_id: pigcode_protocol::RequestId,
        decision: ProtoApprovalDecision,
    ) {
        let host_id = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .map(|th| th.host_id.clone())
            .unwrap_or_else(|| {
                self.local_host_id
                    .clone()
                    .unwrap_or_else(|| HostId("local".to_owned()))
            });
        self.send_bridge(BridgeCommand::RespondApproval {
            host_id,
            request_id,
            decision,
            reason: None,
        });
    }

    /// Submits a human answer for a delegated child thread's pending interactive question directly
    /// from the subagent tab (option selection).
    pub fn answer_subagent_question(
        &mut self,
        child_thread_id: &str,
        request_id: pigcode_protocol::RequestId,
        question_id: String,
        option_label: String,
    ) {
        let host_id = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .map(|th| th.host_id.clone())
            .unwrap_or_else(|| {
                self.local_host_id
                    .clone()
                    .unwrap_or_else(|| HostId("local".to_owned()))
            });
        self.send_bridge(BridgeCommand::AnswerQuestion {
            host_id,
            request_id,
            answers: vec![QuestionAnswer {
                question_id,
                selected: vec![option_label],
                custom_text: None,
            }],
        });
    }

    /// Submits a custom free-text human answer for a delegated child thread's pending interactive
    /// question (used when a child question has no preset options or the user types a custom reply).
    pub fn answer_subagent_question_custom(
        &mut self,
        child_thread_id: &str,
        request_id: pigcode_protocol::RequestId,
        question_id: String,
        draft_key: &str,
    ) {
        let text = self
            .question_draft_custom
            .remove(draft_key)
            .map(|edit| edit.text.trim().to_owned())
            .unwrap_or_default();
        if text.is_empty() {
            return;
        }
        let host_id = self
            .store
            .thread(&ThreadId(child_thread_id.to_owned()))
            .map(|th| th.host_id.clone())
            .unwrap_or_else(|| {
                self.local_host_id
                    .clone()
                    .unwrap_or_else(|| HostId("local".to_owned()))
            });
        self.send_bridge(BridgeCommand::AnswerQuestion {
            host_id,
            request_id,
            answers: vec![QuestionAnswer {
                question_id,
                selected: Vec::new(),
                custom_text: Some(text),
            }],
        });
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use pigcode_protocol::{DeltaKind, RunId, ThreadEvent, ThreadStatus};

    #[test]
    fn replayed_completion_does_not_clear_a_newer_run_or_downgrade_its_summary() {
        let mut state = DesktopState::default();
        let thread = state.store.threads().next().unwrap().clone();
        let host_id = &thread.host_id;
        let event = |seq, run: &str, payload| HostEvent::ThreadEvent {
            event: ThreadEvent {
                thread_id: thread.id.clone(),
                seq,
                run_id: Some(RunId(run.into())),
                created_at: format!("2026-12-01T12:00:{seq:02}Z"),
                payload,
            },
        };
        let completed = event(
            7,
            "old",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        );
        for event in [
            completed.clone(),
            event(
                8,
                "new",
                ThreadEventPayload::RunStarted {
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                },
            ),
            HostEvent::ThreadDelta {
                thread_id: thread.id.clone(),
                run_id: RunId("new".into()),
                revision: 1,
                kind: DeltaKind::Text,
                delta: "new reply".into(),
                tool_id: None,
            },
            completed,
        ] {
            state.apply_bridge_event(BridgeEvent::HostEvent {
                host_id: host_id.clone(),
                event,
            });
        }
        let summary = state.store.thread(&thread.id).unwrap();
        assert_eq!(summary.status, ThreadStatus::Running);
        assert_eq!(summary.updated_at, "2026-12-01T12:00:08Z");
        let timeline = state.store.timeline(&thread.id).unwrap();
        assert_eq!(timeline.active_run.as_ref().unwrap().id.0, "new");
        assert_eq!(timeline.streaming_text, "new reply");

        for queued in [
            event(
                9,
                "follow-up",
                ThreadEventPayload::RunQueued {
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                },
            ),
            event(
                10,
                "follow-up",
                ThreadEventPayload::RunInterrupted { reason: None },
            ),
        ] {
            state.apply_bridge_event(BridgeEvent::HostEvent {
                host_id: host_id.clone(),
                event: queued,
            });
            assert_eq!(
                state.store.thread(&thread.id).unwrap().status,
                ThreadStatus::Running
            );
        }
        let timeline = state.store.timeline(&thread.id).unwrap();
        assert_eq!(timeline.latest_seq, 10);
        assert_eq!(timeline.active_run.as_ref().unwrap().id.0, "new");
        assert_eq!(timeline.streaming_text, "new reply");
    }
}
