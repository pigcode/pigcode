//! Pigcode Bots state synchronization & event handlers (extracted from `state_sync.rs`).
//!
//! Keeps core Bots `DesktopState` actions, BridgeEvent handling, and offline sample seeding
//! isolated in a Bots-owned module so shared `state_sync.rs` stays slim across parallel worktrees.

use std::collections::HashSet;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use pigcode_protocol::{
    AgentInstanceOption, AgentModelOption, BotAvatarConfig, BotBackupModel, BotChannelAuthorKind,
    BotChannelId, BotChannelMessage, BotChannelMessageId, BotChannelSummary, BotCodeWorktreeMode,
    BotConnectorConnectionState, BotConnectorDirection, BotConnectorEventId,
    BotConnectorEventStatus, BotConnectorEventSummary, BotConnectorId, BotConnectorKind,
    BotConnectorListResult, BotConnectorPairingStatus, BotConnectorPairingSummary,
    BotConnectorSummary, BotConnectorTransport, BotCreateParams, BotDeleteParams, BotDetail,
    BotEstopSetParams, BotEstopStatus, BotExternalActionPolicy, BotId, BotItemAnswerParams,
    BotItemId, BotItemListParams, BotItemQuestion, BotItemSnoozeParams, BotItemStatus,
    BotItemSummary, BotLearningId, BotLearningKind, BotLearningListResult, BotLearningProposal,
    BotLearningStatus, BotListResult, BotMemoryMode, BotNotifyPolicy, BotPermissionLevel,
    BotRoutineId, BotRoutineListResult, BotRoutineMissedPolicy, BotRoutineRunId,
    BotRoutineRunStatus, BotRoutineRunSummary, BotRoutineSessionMode, BotRoutineSummary,
    BotRoutineToggleParams, BotRoutineTriggerKind, BotRoutineUpsertParams, BotSkillSummary,
    BotSummary, BotTaskArchiveParams, BotTaskCreateParams, BotTaskState, BotTaskSummary,
    BotUnattendedPolicy, BotUpdateParams, DESKTOP_MAX_IMAGE_BYTES, HostEvent, HostId, ProjectId,
    QuestionAnswer, QuestionItem, RequestId, RunId, SkillRef, SkillSummary, ThreadEvent,
    ThreadEventPayload, ThreadId, ThreadStatus, WorktreeId,
};
use rune::FileHandle;

use crate::bots_types::BotCreateAgentStatus;
use crate::host_bridge::{BridgeCommand, BridgeEvent};
use crate::state::{
    BOT_AVATAR_COLORS, BotCreateDraft, BotDrawerPage, BotPermissionConfirm, BotPinnedMessage,
    BotPolicyConfirmKind, BotReplyQuote, BotRoutineDraft, BotRoutineSchedulePreset,
    BotSideTaskDraft, BotWorkbench, DesktopState, HomeScheduleConfirm, HomeScheduleDraftForm,
    HomeScheduleEditorTab, HomeScheduleFrequency, HomeSchedulePopover, HomeScheduleTemplate,
    HomeSchedulesViewMode, HomeView, PrimaryNav, WorkbenchDiffScope, WorkbenchState, WorkbenchTab,
    WorkbenchTabKind, default_local_timezone_spec, is_scheduled_assistant_slug,
    parse_cron_dow_mask, parse_interval_minutes_spec, parse_interval_seconds_spec,
};
use crate::state_sync::DESKTOP_ACTIVITY_HEARTBEAT_INTERVAL;

impl DesktopState {
    /// Applies every `BridgeEvent::Bot*` variant inside the Bots module.
    pub(crate) fn apply_bot_bridge_event(&mut self, event: BridgeEvent) {
        match event {
            BridgeEvent::BotListLoaded { host_id, result } => {
                let hydrated_bot_ids: Vec<BotId> =
                    result.bots.iter().map(|b| b.id.clone()).collect();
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
                self.store.bots_mut().set_host_bots(&host_id, result);
                self.reconcile_bot_active_draft_binding(prev_draft_key);
                self.reconcile_home_schedules_after_bot_list(&host_id);
                // P1 #29: Hydrate pending Auto-Learning proposals for all Bots on this host so
                // left-rail badge, list filter, and row counts are accurate immediately on launch.
                let viewing_home_schedules =
                    self.nav == PrimaryNav::Home && matches!(self.home_view, HomeView::Schedules);
                if self.host_bridge.is_some() {
                    for bot_id in hydrated_bot_ids {
                        if viewing_home_schedules {
                            self.send_bridge(BridgeCommand::BotRoutineList {
                                host_id: host_id.clone(),
                                bot_id: bot_id.clone(),
                            });
                        }
                        self.send_bridge(BridgeCommand::BotLearningList {
                            host_id: host_id.clone(),
                            bot_id,
                            include_decided: false,
                            silent: true,
                        });
                    }
                }
                let selected_missing_on_host =
                    self.bots.selected_bot.as_ref().is_some_and(|(hid, bid)| {
                        hid == &host_id && self.store.bots().bot(hid, bid).is_none()
                    });
                if selected_missing_on_host {
                    self.handle_selected_bot_removed();
                } else if self.bots.selected_bot.is_none()
                    && self.bots.selected_channel.is_none()
                    && self.nav == PrimaryNav::Bots
                {
                    self.auto_select_first_bot();
                } else {
                    self.sync_bot_identity_edits_from_store(false);
                }
            }
            BridgeEvent::BotDetailLoaded {
                host_id,
                request_gen,
                bot,
            } => {
                let detail = *bot;
                let key = (host_id.clone(), detail.summary.id.clone());
                let host_floor = self
                    .bots
                    .host_bot_detail_floor_gen
                    .get(&host_id)
                    .copied()
                    .unwrap_or(0);
                let last_update_gen = self
                    .bots
                    .bot_update_last_applied_gen
                    .get(&key)
                    .copied()
                    .unwrap_or(0);
                let last_detail_gen = self
                    .bots
                    .bot_detail_last_applied_gen
                    .get(&key)
                    .copied()
                    .unwrap_or(0);
                let min_gen = host_floor.max(last_update_gen).max(last_detail_gen);
                if request_gen > 0 && request_gen < min_gen {
                    return;
                }
                if request_gen > 0 {
                    self.bots
                        .bot_detail_last_applied_gen
                        .insert(key, request_gen);
                }
                let prev_draft_key = self
                    .bots
                    .active_draft_key
                    .clone()
                    .or_else(|| self.current_bot_draft_key());
                self.store.bots_mut().set_bot_detail(&host_id, detail);
                self.reconcile_bot_active_draft_binding(prev_draft_key);
                self.sync_bot_identity_edits_from_store(false);
            }
            BridgeEvent::BotCreated {
                host_id,
                draft_submit_gen,
                result,
            } => {
                let matches_draft = draft_submit_gen == self.bots.create_draft_gen;
                if matches_draft {
                    self.bots.create_draft.submitting = false;
                }
                match result {
                    Ok(bot) => {
                        let detail = *bot;
                        let bot_id = detail.summary.id.clone();
                        let bot_name = detail.summary.name.clone();
                        self.store.bots_mut().set_bot_detail(&host_id, detail);
                        if matches_draft {
                            self.bots.create_draft = BotCreateDraft::default();
                            self.bots.create_draft_gen = self.bots.create_draft_gen.wrapping_add(1);
                            self.select_bot(host_id, bot_id);
                        }
                        self.show_toast(format!("已创建 Bot「{bot_name}」"));
                    }
                    Err(err) => {
                        if matches_draft {
                            self.bots.create_draft.error = Some(err.clone());
                        }
                        self.show_toast(format!("创建 Bot 失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotUpdated {
                host_id,
                bot_id,
                identity_save_gen,
                update_gen,
                result,
            } => {
                let key = (host_id.clone(), bot_id.clone());
                if self
                    .bots
                    .pending_default_models
                    .get(&key)
                    .is_some_and(|(generation, _)| *generation == update_gen)
                {
                    self.bots.pending_default_models.remove(&key);
                }
                let is_selected =
                    self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()));
                let host_floor = self
                    .bots
                    .host_bot_detail_floor_gen
                    .get(&host_id)
                    .copied()
                    .unwrap_or(0);
                // R9-P1-12: Pre-disconnect / pre-hydration `BotUpdated` responses (both Ok and Err)
                // must never overwrite freshly hydrated Bot state, emit stale toasts, or trigger
                // redundant `BotGet` calls.
                if update_gen > 0 && update_gen < host_floor {
                    if is_selected
                        && self.bots.identity_saving
                        && let Some(saved_gen) = identity_save_gen
                        && self.bots.identity_saving_gen == Some(saved_gen)
                    {
                        self.bots.identity_saving = false;
                        self.bots.identity_saving_gen = None;
                    }
                    return;
                }
                match result {
                    Ok(bot) => {
                        let key = (host_id.clone(), bot_id.clone());
                        let is_stale_update = if update_gen > 0 {
                            let prev_applied = self
                                .bots
                                .bot_update_last_applied_gen
                                .get(&key)
                                .copied()
                                .unwrap_or(0);
                            let last_detail = self
                                .bots
                                .bot_detail_last_applied_gen
                                .get(&key)
                                .copied()
                                .unwrap_or(0);
                            update_gen < prev_applied.max(last_detail)
                        } else if let Some(saved_gen) = identity_save_gen {
                            let prev_applied = self
                                .bots
                                .identity_last_applied_gen
                                .get(&key)
                                .copied()
                                .unwrap_or(0);
                            saved_gen < prev_applied
                        } else {
                            false
                        };
                        if is_stale_update {
                            // Strictly older out-of-order response: settle in-flight identity
                            // spinner AND clear dirty flag if this was our latest save gen so it
                            // does not re-save endlessly, then fetch authoritative `bot.get` so
                            // local store converges with server commit order.
                            if is_selected
                                && self.bots.identity_saving
                                && let Some(saved_gen) = identity_save_gen
                                && self.bots.identity_saving_gen == Some(saved_gen)
                            {
                                self.bots.identity_saving = false;
                                self.bots.identity_saving_gen = None;
                                if self.bots.identity_save_gen == saved_gen {
                                    self.bots.identity_dirty = false;
                                    self.bots.identity_dirty_since = None;
                                } else {
                                    self.bots.identity_dirty = true;
                                    self.bots.identity_dirty_since = Some(Instant::now());
                                }
                            }
                            let request_gen = self.alloc_bot_update_gen();
                            self.send_bridge(BridgeCommand::BotGet {
                                host_id,
                                bot_id,
                                request_gen,
                            });
                            return;
                        }
                        if update_gen > 0 {
                            self.bots
                                .bot_update_last_applied_gen
                                .insert(key.clone(), update_gen);
                            let detail_entry = self
                                .bots
                                .bot_detail_last_applied_gen
                                .entry(key.clone())
                                .or_insert(0);
                            *detail_entry = (*detail_entry).max(update_gen);
                        }
                        if let Some(saved_gen) = identity_save_gen {
                            self.bots.identity_last_applied_gen.insert(key, saved_gen);
                        }
                        let detail = *bot;
                        let bot_name = detail.summary.name.clone();
                        self.store.bots_mut().set_bot_detail(&host_id, detail);
                        if is_selected
                            && self.bots.identity_saving
                            && let Some(saved_gen) = identity_save_gen
                            && self.bots.identity_saving_gen == Some(saved_gen)
                        {
                            self.bots.identity_saving = false;
                            self.bots.identity_saving_gen = None;
                            if self.bots.identity_save_gen == saved_gen {
                                self.bots.identity_dirty = false;
                                self.bots.identity_dirty_since = None;
                                self.sync_bot_identity_edits_from_store(true);
                            } else {
                                // P1 #28: User typed newer edits while the previous save was
                                // in flight — preserve their live inputs and reschedule debounce.
                                self.bots.identity_dirty = true;
                                self.bots.identity_dirty_since = Some(Instant::now());
                            }
                        }
                        self.show_toast(format!("已更新「{bot_name}」配置"));
                    }
                    Err(err) => {
                        if is_selected
                            && identity_save_gen.is_some()
                            && self.bots.identity_saving_gen == identity_save_gen
                        {
                            self.bots.identity_saving = false;
                            self.bots.identity_saving_gen = None;
                        }
                        // Re-sync authoritative state from Host to roll back any optimistic
                        // avatar/policy edits.
                        let request_gen = self.alloc_bot_update_gen();
                        self.send_bridge(BridgeCommand::BotGet {
                            host_id,
                            bot_id,
                            request_gen,
                        });
                        self.show_toast(format!("更新 Bot 失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotDeleted {
                host_id,
                bot_id,
                result,
            } => {
                self.bots.delete_confirm_open = false;
                self.bots.delete_purge_files = false;
                match result {
                    Ok(_) => {
                        self.remove_bot_workbench_resources(&host_id, &bot_id);
                        let item_keys: Vec<(HostId, BotItemId)> = self
                            .store
                            .bots()
                            .items_for_bot(&host_id, &bot_id)
                            .into_iter()
                            .map(|item| (host_id.clone(), item.id.clone()))
                            .collect();
                        for key in item_keys {
                            self.prune_bot_item_state(&key);
                        }
                        if let Some(summary) = self.store.bots().bot(&host_id, &bot_id).cloned() {
                            self.store.bots_mut().apply_event(
                                &host_id,
                                &HostEvent::BotChanged {
                                    bot: summary,
                                    removed: true,
                                },
                            );
                        }
                        self.bots
                            .identity_last_applied_gen
                            .remove(&(host_id.clone(), bot_id.clone()));
                        self.bots
                            .bot_update_last_applied_gen
                            .remove(&(host_id.clone(), bot_id.clone()));
                        self.bots
                            .bot_detail_last_applied_gen
                            .remove(&(host_id.clone(), bot_id.clone()));
                        self.cleanup_home_schedules_for_bot(&host_id, &bot_id);
                        if self.bots.selected_bot.as_ref() == Some(&(host_id, bot_id)) {
                            self.handle_selected_bot_removed();
                        }
                        self.show_toast("已删除 Bot");
                    }
                    Err(err) => {
                        self.show_toast(format!("删除 Bot 失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotSoulLoaded {
                host_id,
                bot_id,
                load_gen,
                result,
            } => {
                if self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()))
                    && self.bots.soul_load_gen == load_gen
                {
                    self.bots.soul_loading = false;
                    match result {
                        Ok(doc) => {
                            if !self.bots.soul_dirty {
                                self.bots.soul_edit.replace_text(&doc.content);
                            }
                            self.bots.soul_loaded_for = Some((host_id, bot_id));
                        }
                        Err(err) => {
                            self.show_toast(format!("读取 SOUL.md 失败: {err}"));
                        }
                    }
                }
            }
            BridgeEvent::BotSoulSaved {
                host_id,
                bot_id,
                save_gen,
                result,
            } => {
                let is_selected = self.bots.selected_bot.as_ref() == Some(&(host_id, bot_id));
                let matches_inflight = is_selected && self.bots.soul_saving_gen == Some(save_gen);
                if !matches_inflight {
                    return;
                }
                self.bots.soul_saving = false;
                self.bots.soul_saving_gen = None;
                let saved_snapshot = self.bots.soul_saved_content.take();
                match result {
                    Ok(_) => {
                        if saved_snapshot.as_deref() == Some(self.bots.soul_edit.text.as_str()) {
                            self.bots.soul_dirty = false;
                        }
                        self.show_toast("已保存 SOUL.md 指令");
                    }
                    Err(err) => {
                        self.show_toast(format!("保存 SOUL.md 失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotMemoryLoaded {
                host_id,
                bot_id,
                load_gen,
                result,
            } => {
                if self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()))
                    && self.bots.memory_load_gen == load_gen
                {
                    self.bots.memory_loading = false;
                    match result {
                        Ok(doc) => {
                            if !self.bots.memory_dirty {
                                self.bots.memory_edit.replace_text(&doc.content);
                            }
                            self.bots.memory_loaded_for = Some((host_id, bot_id));
                        }
                        Err(err) => {
                            self.show_toast(format!("读取 MEMORY.md 失败: {err}"));
                        }
                    }
                }
            }
            BridgeEvent::BotMemorySaved {
                host_id,
                bot_id,
                save_gen,
                result,
            } => {
                let is_selected = self.bots.selected_bot.as_ref() == Some(&(host_id, bot_id));
                let matches_inflight = is_selected && self.bots.memory_saving_gen == Some(save_gen);
                if !matches_inflight {
                    return;
                }
                self.bots.memory_saving = false;
                self.bots.memory_saving_gen = None;
                let saved_snapshot = self.bots.memory_saved_content.take();
                match result {
                    Ok(_) => {
                        if saved_snapshot.as_deref() == Some(self.bots.memory_edit.text.as_str()) {
                            self.bots.memory_dirty = false;
                        }
                        self.show_toast("已保存 MEMORY.md 记忆");
                    }
                    Err(err) => {
                        self.show_toast(format!("保存 MEMORY.md 失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotTasksLoaded {
                host_id,
                bot_id,
                mut tasks,
            } => {
                // A list request can have left before a new local tab was acknowledged.
                if let Some(open) = self
                    .bots
                    .open_topics
                    .get(&(host_id.clone(), bot_id.clone()))
                {
                    for task in self.store.bots().tasks_for_bot(&host_id, &bot_id) {
                        if open.contains(&task.thread_id)
                            && !tasks.iter().any(|t| t.thread_id == task.thread_id)
                        {
                            tasks.push(task.clone());
                        }
                    }
                }
                self.store
                    .bots_mut()
                    .set_bot_tasks(&host_id, &bot_id, tasks);
            }
            BridgeEvent::BotWorkspaceLoaded {
                host_id,
                bot_id,
                thread_id,
                result,
                home_entries,
                topic_entries,
            } => {
                let local = self.local_host_id.as_ref() == Some(&host_id);
                let wake = self.wake_cb.clone();
                let pane = self
                    .bot_workbench
                    .as_mut()
                    .filter(|pane| {
                        pane.host_id == host_id
                            && pane.bot_id == bot_id
                            && pane.thread_id == thread_id
                    })
                    .or_else(|| self.bot_workbenches.get_mut(&(host_id, bot_id, thread_id)));
                match (pane, result) {
                    (Some(pane), Ok(workspace)) if local => {
                        let home = PathBuf::from(workspace.home_dir);
                        pane.topic_dir = workspace.topic_dir.map(PathBuf::from);
                        pane.home_entries = home_entries;
                        pane.topic_entries = topic_entries;
                        if pane.home_dir.as_ref() != Some(&home) {
                            pane.panel.files =
                                crate::workspace_fs::WorkspaceFilesState::with_entries(
                                    home.clone(),
                                    pane.home_entries.clone(),
                                );
                            if let Some(wake) = wake {
                                pane.panel.files.attach_wake_cb(wake);
                            }
                            pane.home_dir = Some(home);
                        }
                    }
                    (Some(pane), Ok(workspace)) => {
                        pane.remote_home_label = Some(workspace.home_dir)
                    }
                    (Some(_), Err(err)) => self.show_toast(format!("读取助手目录失败：{err}")),
                    (None, _) => {}
                }
            }
            BridgeEvent::BotTerminalOpened {
                host_id,
                bot_id,
                thread_id,
                terminal,
                sender,
            } => {
                if self
                    .store
                    .bots()
                    .tasks_for_bot(&host_id, &bot_id)
                    .iter()
                    .any(|task| task.thread_id == thread_id && task.state == BotTaskState::Archived)
                {
                    return;
                }
                let light = self.theme_mode != crate::ui::theme::ThemeMode::Dark;
                let pane = self
                    .bot_workbench
                    .as_mut()
                    .filter(|pane| {
                        pane.host_id == host_id
                            && pane.bot_id == bot_id
                            && pane.thread_id == thread_id
                    })
                    .or_else(|| self.bot_workbenches.get_mut(&(host_id, bot_id, thread_id)));
                if let Some(pane) = pane {
                    let seq = pane.panel.open_new_terminal_tab_with_pty(light, None, None);
                    if let Some(view) = pane.panel.terminals.get_mut(&seq) {
                        view.connect_remote(
                            terminal.session_id,
                            terminal.cwd_label,
                            pigcode_terminal::TerminalSize {
                                cols: terminal.cols,
                                rows: terminal.rows,
                            },
                            sender,
                        );
                    }
                }
            }
            BridgeEvent::BotTerminalOutput {
                host_id,
                session_id,
                data,
            } => {
                if let Some(view) = self
                    .bot_workbench
                    .iter_mut()
                    .chain(self.bot_workbenches.values_mut())
                    .filter(|pane| pane.host_id == host_id)
                    .flat_map(|pane| pane.panel.terminals.values_mut())
                    .find(|view| view.remote_id.as_deref() == Some(&session_id))
                {
                    view.on_remote_output(data.as_deref());
                }
            }
            BridgeEvent::BotTaskCreated {
                host_id,
                bot_id,
                draft_submit_gen,
                result,
            } => {
                if self.store.bots().bot(&host_id, &bot_id).is_none() {
                    return;
                }
                let is_selected = self.nav == PrimaryNav::Bots
                    && self.bots.selected_channel.is_none()
                    && self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()));
                let matches_draft = draft_submit_gen == self.bots.side_task_draft_gen;
                if is_selected && matches_draft {
                    self.bots.side_task_draft.submitting = false;
                }
                match result {
                    Ok(task) => {
                        let tid = task.thread_id.clone();
                        let title = task.title.clone();
                        let tabs = self
                            .bots
                            .open_topics
                            .entry((host_id.clone(), bot_id))
                            .or_default();
                        if !tabs.contains(&tid) {
                            tabs.push(tid.clone());
                            self.persist_ui_prefs();
                        }
                        self.store
                            .bots_mut()
                            .apply_event(&host_id, &HostEvent::BotTaskChanged { task });
                        if is_selected && matches_draft {
                            self.bots.side_task_draft = BotSideTaskDraft::default();
                            self.bots.side_task_draft_gen =
                                self.bots.side_task_draft_gen.wrapping_add(1);
                            self.select_bot_thread(Some(tid));
                        }
                        self.show_toast(format!("已新建话题「{title}」"));
                    }
                    Err(err) => {
                        if is_selected && matches_draft {
                            self.bots.side_task_draft.error = Some(err.clone());
                        }
                        self.show_toast(format!("新建话题失败：{err}"));
                    }
                }
            }
            BridgeEvent::BotTaskArchived { host_id, result } => match result {
                Ok(task) => {
                    let archived = task.state == BotTaskState::Archived;
                    let tid = task.thread_id.clone();
                    let task_bot_id = task.bot_id.clone();
                    if archived {
                        self.retire_bot_topic_tools(&host_id, &task_bot_id, &tid);
                    }
                    self.store
                        .bots_mut()
                        .apply_event(&host_id, &HostEvent::BotTaskChanged { task });
                    if archived
                        && self.bots.selected_bot.as_ref() == Some(&(host_id, task_bot_id))
                        && self.bots.active_side_thread_id.as_ref() == Some(&tid)
                    {
                        self.select_bot_thread(None);
                    }
                    self.show_toast(if archived {
                        "已归档话题"
                    } else {
                        "已恢复话题"
                    });
                }
                Err(err) => {
                    self.show_toast(format!("更新话题归档状态失败：{err}"));
                }
            },
            BridgeEvent::BotItemsLoaded {
                host_id,
                bot_id,
                request_gen,
                items,
            } => {
                let min_host_gen = self
                    .bots
                    .host_item_list_gen
                    .get(&host_id)
                    .copied()
                    .unwrap_or(0);
                let is_stale = if let Some(ref bid) = bot_id {
                    let min_bot_gen = self
                        .bots
                        .bot_item_list_gen
                        .get(&(host_id.clone(), bid.clone()))
                        .copied()
                        .unwrap_or(0);
                    request_gen < min_host_gen || request_gen < min_bot_gen
                } else {
                    request_gen < min_host_gen
                };
                let fetch_seq = self
                    .bots
                    .item_list_fetch_seqs
                    .remove(&request_gen)
                    .map(|(_, _, seq)| seq);
                if !is_stale {
                    self.store.bots_mut().set_host_items_for_fetch(
                        &host_id,
                        bot_id.as_ref(),
                        items,
                        fetch_seq,
                    );
                    self.prune_missing_bot_item_ui_state(&host_id);
                } else if let Some(seq) = fetch_seq {
                    self.store
                        .bots_mut()
                        .cancel_host_items_fetch(&host_id, bot_id.as_ref(), seq);
                }
            }
            BridgeEvent::BotItemsLoadFailed {
                host_id,
                bot_id,
                request_gen,
            } => {
                if let Some((_, _, seq)) = self.bots.item_list_fetch_seqs.remove(&request_gen) {
                    self.store
                        .bots_mut()
                        .cancel_host_items_fetch(&host_id, bot_id.as_ref(), seq);
                }
            }
            BridgeEvent::BotItemAnswered {
                host_id,
                item_id,
                result,
            } => {
                let key = (host_id.clone(), item_id);
                let _ = self.bots.answering_item_ids.remove(&key);
                match result {
                    Ok(item) => {
                        self.store
                            .bots_mut()
                            .apply_event(&host_id, &HostEvent::BotItemChanged { item });
                        self.prune_bot_item_state(&key);
                        self.show_toast("已回复待处理项");
                    }
                    Err(err) => {
                        self.show_toast(format!("回复待处理项失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotItemSnoozed { host_id, result } => match result {
                Ok(item) => {
                    self.bots.snooze_menu_item_id = None;
                    self.store
                        .bots_mut()
                        .apply_event(&host_id, &HostEvent::BotItemChanged { item });
                    self.show_toast("已延后提醒");
                }
                Err(err) => {
                    self.show_toast(format!("延后提醒失败: {err}"));
                }
            },
            BridgeEvent::BotRoutinesLoaded {
                host_id,
                bot_id,
                result,
            } => {
                if let Some((ref ch, ref cb, ref rid, _)) = self.bots.confirm_delete_routine
                    && ch == &host_id
                    && cb == &bot_id
                    && !result.routines.iter().any(|r| &r.id == rid)
                {
                    self.bots.confirm_delete_routine = None;
                }
                if let Some(HomeScheduleConfirm::Delete {
                    host_id: ref ch,
                    bot_id: ref cb,
                    routine_id: ref rid,
                }) = self.home_schedules.confirm
                    && ch == &host_id
                    && cb == &bot_id
                    && !result.routines.iter().any(|r| &r.id == rid)
                {
                    self.home_schedules.confirm = None;
                }
                if let Some(HomeSchedulePopover::CardMenu {
                    host_id: ref ch,
                    bot_id: ref cb,
                    routine_id: ref rid,
                }) = self.home_schedules.open_popover
                    && ch == &host_id
                    && cb == &bot_id
                    && !result.routines.iter().any(|r| &r.id == rid)
                {
                    self.home_schedules.open_popover = None;
                }
                if let HomeSchedulesViewMode::Edit {
                    host_id: ref eh,
                    bot_id: ref eb,
                    routine_id: ref er,
                } = self.home_schedules.mode
                    && eh == &host_id
                    && eb == &bot_id
                {
                    if let Some(latest) = result.routines.iter().find(|r| &r.id == er) {
                        self.sync_home_schedule_preserved_fields(latest);
                    } else {
                        self.close_home_schedule_form();
                    }
                }
                self.store
                    .bots_mut()
                    .set_bot_routines(&host_id, &bot_id, result);
            }
            BridgeEvent::HomeScheduleSaved {
                host_id,
                bot_id,
                submit_gen,
                bot_detail_gen,
                bot_detail,
                result,
            } => {
                if let Some(detail) = bot_detail {
                    let key = (host_id.clone(), detail.summary.id.clone());
                    let floor = self
                        .bots
                        .host_bot_detail_floor_gen
                        .get(&host_id)
                        .copied()
                        .unwrap_or(0);
                    let last_applied = self
                        .bots
                        .bot_update_last_applied_gen
                        .get(&key)
                        .copied()
                        .unwrap_or(0);
                    let last_detail = self
                        .bots
                        .bot_detail_last_applied_gen
                        .get(&key)
                        .copied()
                        .unwrap_or(0);
                    if bot_detail_gen >= floor
                        && bot_detail_gen >= last_applied
                        && bot_detail_gen >= last_detail
                    {
                        self.bots
                            .bot_update_last_applied_gen
                            .insert(key.clone(), bot_detail_gen);
                        self.bots
                            .bot_detail_last_applied_gen
                            .insert(key, bot_detail_gen);
                        self.store.bots_mut().set_bot_detail(&host_id, *detail);
                    }
                }
                let matches_form = submit_gen == self.home_schedules.form.submit_gen;
                if matches_form {
                    self.home_schedules.form.submitting = false;
                }
                match result {
                    Ok(routine) => {
                        let name = routine.name.clone();
                        if matches_form {
                            self.close_home_schedule_form();
                        }
                        if let Some(bid) = bot_id {
                            self.send_bridge(BridgeCommand::BotRoutineList {
                                host_id,
                                bot_id: bid,
                            });
                        }
                        self.show_toast(format!("已保存定时任务「{name}」"));
                    }
                    Err(err) => {
                        if matches_form {
                            self.home_schedules.form.error = Some(format!("没保存上：{err}"));
                        }
                        self.show_toast(format!("保存定时任务失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotRoutineUpserted {
                host_id,
                bot_id,
                draft_submit_gen,
                result,
            } => {
                let is_selected =
                    self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()));
                let matches_active_draft = is_selected
                    && draft_submit_gen.is_some()
                    && draft_submit_gen == Some(self.bots.routine_draft_gen);
                if matches_active_draft {
                    self.bots.routine_draft.submitting = false;
                }
                match result {
                    Ok(routine) => {
                        let name = routine.name.clone();
                        if matches_active_draft {
                            self.bots.reset_routine_draft();
                        }
                        self.send_bridge(BridgeCommand::BotRoutineList { host_id, bot_id });
                        self.show_toast(format!("已保存例程「{name}」"));
                    }
                    Err(err) => {
                        if matches_active_draft {
                            self.bots.routine_draft.error = Some(err.clone());
                        }
                        self.show_toast(format!("保存例程失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotRoutineToggled {
                host_id,
                bot_id,
                result,
            } => {
                let in_home_schedules =
                    self.nav == PrimaryNav::Home && matches!(self.home_view, HomeView::Schedules);
                match result {
                    Ok(routine) => {
                        if matches!(
                            &self.home_schedules.mode,
                            HomeSchedulesViewMode::Edit {
                                host_id: eh,
                                bot_id: eb,
                                routine_id: er,
                            } if eh == &host_id && eb == &bot_id && er == &routine.id
                        ) {
                            self.sync_home_schedule_preserved_fields(&routine);
                        }
                        self.send_bridge(BridgeCommand::BotRoutineList { host_id, bot_id });
                    }
                    Err(err) => {
                        let noun = if in_home_schedules {
                            "定时任务"
                        } else {
                            "例程"
                        };
                        self.show_toast(format!("切换{noun}状态失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotRoutineRunNowDone {
                host_id,
                bot_id,
                result,
            } => {
                let in_home_schedules =
                    self.nav == PrimaryNav::Home && matches!(self.home_view, HomeView::Schedules);
                let noun = if in_home_schedules {
                    "定时任务"
                } else {
                    "例程"
                };
                match result {
                    Ok(run) => {
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotRoutineRunChanged {
                                bot_id: bot_id.clone(),
                                run,
                            },
                        );
                        self.send_bridge(BridgeCommand::BotRoutineList { host_id, bot_id });
                        self.show_toast(format!("已立即触发{noun}运行"));
                    }
                    Err(err) => {
                        self.show_toast(format!("触发{noun}失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotRoutineDeleted {
                host_id,
                bot_id,
                result,
            } => {
                let in_home_schedules =
                    self.nav == PrimaryNav::Home && matches!(self.home_view, HomeView::Schedules);
                let noun = if in_home_schedules {
                    "定时任务"
                } else {
                    "例程"
                };
                match result {
                    Ok(_) => {
                        self.send_bridge(BridgeCommand::BotRoutineList { host_id, bot_id });
                        self.show_toast(format!("已删除{noun}"));
                    }
                    Err(err) => {
                        self.show_toast(format!("删除{noun}失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotEstopUpdated { host_id, estop } => {
                let engaged = estop.engaged;
                if engaged {
                    self.bots
                        .channel_pending_bots
                        .retain(|(hid, _), _| hid != &host_id);
                }
                self.store.bots_mut().set_host_estop(&host_id, estop);
                self.show_toast(if engaged {
                    "已启动全局急停 (ESTOP)"
                } else {
                    "已解除全局急停"
                });
            }
            event @ (BridgeEvent::BotLearningsLoaded { .. }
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
            | BridgeEvent::BotChannelRetried { .. }
            | BridgeEvent::BotTopicCreated { .. }) => {
                let _ = self.try_apply_bot_bridge_event(event);
            }
            _ => {}
        }
    }
}

pub fn requires_permission_widening_confirm(
    from: BotPermissionLevel,
    to: BotPermissionLevel,
) -> bool {
    if from == to {
        return false;
    }
    pigcode_host::bots::widens_bot_permission(from, to)
        || matches!(
            (from, to),
            (BotPermissionLevel::Ask, BotPermissionLevel::Workspace)
        )
}

#[must_use]
pub fn empty_bot_update(bot_id: BotId) -> BotUpdateParams {
    BotUpdateParams {
        bot_id,
        name: None,
        title: None,
        description: None,
        avatar: None,
        default_agent_id: None,
        default_instance_id: None,
        default_model_id: None,
        default_effort: None,
        backup_models: None,
        linked_project_ids: None,
        excluded_folders: None,
        permission_level: None,
        external_action_policy: None,
        unattended_policy: None,
        code_task_worktree_mode: None,
        max_concurrent_tasks: None,
        memory_mode: None,
        tool_grants: None,
        notify_policy: None,
        paused: None,
    }
}

impl DesktopState {
    /// Records recent user pointer/keyboard/focus activity for `host.desktopActivity`.
    pub fn record_user_interaction(&mut self, now: Instant) {
        self.last_user_interaction = now;
    }

    /// Periodic 15s (or immediate focus-transition) `host.desktopActivity` heartbeat emitter.
    ///
    /// Always returns `false` so `AppSpec::poll` does not trigger needless full UI rebuilds
    /// when a background heartbeat is dispatched.
    pub fn poll_desktop_activity_heartbeat(&mut self, now: Instant) -> bool {
        if self.host_bridge.is_none() {
            return false;
        }
        let focus_changed = self.last_desktop_activity_focused != Some(self.window_focused);
        let interval_elapsed = self.last_desktop_activity_sent.is_none_or(|prev| {
            now.saturating_duration_since(prev) >= DESKTOP_ACTIVITY_HEARTBEAT_INTERVAL
        });
        if !focus_changed && !interval_elapsed {
            return false;
        }
        let idle_secs = now
            .saturating_duration_since(self.last_user_interaction)
            .as_secs();
        self.last_desktop_activity_sent = Some(now);
        self.last_desktop_activity_focused = Some(self.window_focused);
        self.send_bridge(BridgeCommand::HostDesktopActivity {
            idle_secs,
            window_focused: self.window_focused,
        });
        false
    }

    /// Quiet left-rail badge count for `Bots`: counts unsnoozed `NeedsYou` work items, pending
    /// Approval/Question requests on Bot-owned threads, pending Auto-Learning proposals, and
    /// pending 8-digit external IM DM pairing requests. Silent routine completions NEVER count.
    #[must_use]
    pub fn bots_badge_count(&self) -> u32 {
        let needs_you = self.store.bots().total_needs_you_count();
        let pending_bot_requests = self.pending_bot_thread_request_count();
        let pending_learnings = self.store.bots().total_pending_learning_count();
        let pending_pairings = self.store.bots().total_pending_pairing_count();
        needs_you
            .saturating_add(pending_bot_requests)
            .saturating_add(pending_learnings)
            .saturating_add(pending_pairings)
    }

    /// Returns only blocking approval / `NeedsYou` work-item counts for a Bot (excluding passive
    /// `MEMORY.md` learning proposals and connector pairing codes). Used by Group Channels to warn
    /// when a Bot's channel reply is genuinely waiting on an owner approval without mislabeling
    /// background memory proposals or hiding the live working indicator.
    #[must_use]
    pub fn bot_blocking_approval_count(&self, host_id: &HostId, bot_id: &BotId) -> u32 {
        let needs_you = self.store.bots().bot_needs_you_count(host_id, bot_id);
        let mut bot_threads: HashSet<ThreadId> = HashSet::new();
        if let Some(bot) = self.store.bots().bot(host_id, bot_id)
            && let Some(tid) = &bot.home_thread_id
        {
            bot_threads.insert(tid.clone());
        }
        for task in self.store.bots().tasks_for_bot(host_id, bot_id) {
            bot_threads.insert(task.thread_id.clone());
        }
        for item in self.store.bots().items_for_bot(host_id, bot_id) {
            if let Some(tid) = &item.thread_id {
                bot_threads.insert(tid.clone());
            }
        }
        let mut pending_requests = 0u32;
        for tid in bot_threads {
            if let Some(tl) = self.store.timeline(&tid)
                && !tl.pending_requests.is_empty()
            {
                pending_requests =
                    pending_requests.saturating_add(tl.pending_requests.len() as u32);
            } else if self
                .store
                .thread(&tid)
                .is_some_and(|th| th.pending_kind.is_some())
            {
                pending_requests = pending_requests.saturating_add(1);
            }
        }
        needs_you.saturating_add(pending_requests)
    }

    /// Unified per-Bot pending attention count matching `bots_badge_count()` (unsnoozed `NeedsYou`
    /// items + pending approvals/questions on this Bot's threads + pending Auto-Learning proposals
    /// + unexpired 8-digit DM pairings). Used consistently by the left Bot list filter & row badge.
    #[must_use]
    pub fn bot_attention_count(&self, host_id: &HostId, bot_id: &BotId) -> u32 {
        let blocking = self.bot_blocking_approval_count(host_id, bot_id);
        let pending_learnings = self
            .store
            .bots()
            .learnings_for_bot(host_id, bot_id)
            .iter()
            .filter(|p| p.status == pigcode_protocol::BotLearningStatus::Pending)
            .count() as u32;
        let pending_pairings = self
            .store
            .bots()
            .pending_pairings_for_bot(host_id, bot_id)
            .len() as u32;
        blocking
            .saturating_add(pending_learnings)
            .saturating_add(pending_pairings)
    }

    /// Clears a pending Bot entry from `channel_pending_bots` when its isolated `#<channel>`
    /// thread reaches a terminal run state (`Idle` / `Error` / `RunCompleted` / `RunFailed` /
    /// `RunInterrupted`) without emitting a channel message.
    pub(crate) fn clear_pending_channel_bot_for_thread(
        &mut self,
        host_id: &HostId,
        thread: &pigcode_protocol::ThreadSummary,
    ) {
        if self.bots.channel_pending_bots.is_empty() || !thread.title.starts_with('#') {
            return;
        }
        let matching_bot_ids: Vec<BotId> = self
            .store
            .bots()
            .bots_for_host(host_id)
            .into_iter()
            .filter(|bot| {
                bot.home_thread_id
                    .as_ref()
                    .and_then(|htid| self.store.thread(htid))
                    .is_some_and(|home| home.project_id == thread.project_id)
            })
            .map(|bot| bot.id.clone())
            .collect();
        let matching_channels: Vec<BotChannelId> = self
            .bots
            .channel_pending_bots
            .keys()
            .filter(|(hid, cid)| {
                hid == host_id
                    && self
                        .store
                        .bots()
                        .channel(hid, cid)
                        .is_some_and(|ch| format!("#{}", ch.name) == thread.title)
            })
            .map(|(_, cid)| cid.clone())
            .collect();
        for cid in matching_channels {
            if let Some(pending) = self
                .bots
                .channel_pending_bots
                .get_mut(&(host_id.clone(), cid.clone()))
            {
                if !matching_bot_ids.is_empty() {
                    pending.retain(|bid| !matching_bot_ids.contains(bid));
                } else if pending.len() == 1 {
                    pending.clear();
                }
                if pending.is_empty() {
                    self.bots
                        .channel_pending_bots
                        .remove(&(host_id.clone(), cid));
                }
            }
        }
    }

    /// Cleans up all Bots UI state scoped to a removed remote host.
    pub(crate) fn cleanup_removed_host_bots_state(&mut self, host_id: &HostId) {
        self.bots.topic_models.retain(|(h, _, _), _| h != host_id);
        self.bots
            .pending_default_models
            .retain(|(h, _), _| h != host_id);
        self.bots
            .open_topics
            .retain(|(owner, _), _| owner != host_id);
        self.bots
            .channel_read_at
            .retain(|(owner, _), _| owner != host_id);
        self.selected_bot_topics
            .retain(|(owner, _), _| owner != host_id);
        self.bots
            .item_reply_edits
            .retain(|(hid, _), _| hid != host_id);
        self.bots
            .identity_last_applied_gen
            .retain(|(hid, _), _| hid != host_id);
        self.bots
            .bot_update_last_applied_gen
            .retain(|(hid, _), _| hid != host_id);
        self.bots
            .bot_detail_last_applied_gen
            .retain(|(hid, _), _| hid != host_id);
        self.bots.host_bot_detail_floor_gen.remove(host_id);
        if self
            .bots
            .confirm_delete_routine
            .as_ref()
            .is_some_and(|(hid, _, _, _)| hid == host_id)
        {
            self.bots.confirm_delete_routine = None;
        }
        self.cleanup_home_schedules_for_host(host_id);
        self.bots
            .answering_item_ids
            .retain(|(hid, _)| hid != host_id);
        self.bots
            .pending_bot_sends
            .retain(|_, snap| &snap.host_id != host_id);
        self.bots
            .failed_bot_sends
            .retain(|(hid, _, _), _| hid != host_id);
        self.bots
            .queued_messages
            .retain(|(hid, _), _| hid != host_id);
        self.bots
            .pending_steer_after_interrupt
            .retain(|(hid, _), _| hid != host_id);
        self.bots
            .pending_steer_inflight
            .retain(|_, (_, msg)| &msg.host_id != host_id);
        self.bots
            .user_interrupted_threads
            .retain(|(hid, _)| hid != host_id);
        self.bots
            .learning_reviewing
            .retain(|(hid, _)| hid != host_id);
        self.bots
            .deciding_learning_ids
            .retain(|(hid, _)| hid != host_id);
        self.bots
            .testing_connector_ids
            .retain(|(hid, _)| hid != host_id);
        self.bots
            .resolving_pairing_codes
            .retain(|(hid, _)| hid != host_id);
        self.bots.channel_sending.retain(|(hid, _)| hid != host_id);
        self.bots
            .channel_pending_bots
            .retain(|(hid, _), _| hid != host_id);
        self.bots
            .expanded_bot_skill_slugs
            .retain(|(hid, _, _)| hid != host_id);
        self.bots
            .enabled_skill_ids_by_bot
            .retain(|(hid, _), _| hid != host_id);
        self.bots.skills_by_host.remove(host_id);
        self.bots.channel_list_gen.remove(host_id);
        self.bots.host_item_list_gen.remove(host_id);
        self.bots
            .bot_item_list_gen
            .retain(|(hid, _), _| hid != host_id);
        self.prune_item_list_fetch_seqs_for_host(host_id);
        if self
            .bots
            .confirm_delete_connector
            .as_ref()
            .is_some_and(|(hid, _, _, _)| hid == host_id)
        {
            self.bots.confirm_delete_connector = None;
        }
        if self
            .bots
            .confirm_delete_skill
            .as_ref()
            .is_some_and(|(hid, _, _)| hid == host_id)
        {
            self.bots.confirm_delete_skill = None;
        }
        if self
            .bots
            .snooze_menu_item_id
            .as_ref()
            .is_some_and(|(hid, _)| hid == host_id)
        {
            self.bots.snooze_menu_item_id = None;
        }
        if self
            .bots
            .selected_channel
            .as_ref()
            .is_some_and(|(hid, _)| hid == host_id)
        {
            self.bots.selected_channel = None;
            self.channel_workbench.open = false;
            self.channel_workbench.maximized = false;
            self.bots.channel_delete_confirm_open = false;
        }
        if self
            .bots
            .selected_bot
            .as_ref()
            .is_some_and(|(hid, _)| hid == host_id)
        {
            self.handle_selected_bot_removed();
        }
    }

    pub(crate) fn prune_item_list_fetch_seqs_for_host(&mut self, host_id: &HostId) {
        let doomed: Vec<(u64, Option<BotId>, u64)> = self
            .bots
            .item_list_fetch_seqs
            .iter()
            .filter(|(_, (hid, _, _))| hid == host_id)
            .map(|(&gen_id, (_, bid, seq))| (gen_id, bid.clone(), *seq))
            .collect();
        for (gen_id, bid, seq) in doomed {
            let _ = self.bots.item_list_fetch_seqs.remove(&gen_id);
            self.store
                .bots_mut()
                .cancel_host_items_fetch(host_id, bid.as_ref(), seq);
        }
    }

    /// Returns global skills scoped to `host_id`. Online mode (`host_bridge.is_some()`) strictly
    /// reads per-host `skills_by_host` so switching hosts, projects, or invalidating skills can
    /// never bleed stale `settings.skills` into Bot skill pickers; offline sample mode falls back
    /// to `settings.skills`.
    #[must_use]
    pub fn global_skills_for_host(&self, host_id: &HostId) -> &[SkillSummary] {
        if let Some(list) = self.bots.skills_by_host.get(host_id) {
            return list.as_slice();
        }
        if self.host_bridge.is_none() {
            return self.settings.skills.as_slice();
        }
        &[]
    }

    pub(crate) fn alloc_bot_update_gen(&mut self) -> u64 {
        self.bots.next_bot_update_gen = self.bots.next_bot_update_gen.wrapping_add(1).max(1);
        self.bots.next_bot_update_gen
    }

    /// Dispatches `BridgeCommand::BotUpdate` with a strictly monotonic `update_gen` so
    /// out-of-order responses across identity and non-identity updates never roll back store state.
    pub(crate) fn send_bot_update(
        &mut self,
        host_id: HostId,
        params: BotUpdateParams,
        identity_save_gen: Option<u64>,
    ) {
        let update_gen = self.alloc_bot_update_gen();
        if (params.default_agent_id.is_some()
            || params.default_instance_id.is_some()
            || params.default_model_id.is_some()
            || params.default_effort.is_some())
            && let Some(mut choice) = self.bot_default_model(&host_id, &params.bot_id)
        {
            if let Some(instance) = &params.default_instance_id
                && let Some(id) = instance.as_ref().or(params.default_agent_id.as_ref())
            {
                choice.instance_id.clone_from(id);
            }
            if let Some(model) = &params.default_model_id {
                choice.model_id.clone_from(model);
            }
            if let Some(effort) = &params.default_effort {
                choice.effort.clone_from(effort);
            }
            self.bots.pending_default_models.insert(
                (host_id.clone(), params.bot_id.clone()),
                (update_gen, choice),
            );
        }
        self.send_bridge(BridgeCommand::BotUpdate {
            host_id,
            params: Box::new(params),
            identity_save_gen,
            update_gen,
        });
    }

    /// Ensures global skills for `host_id` are hydrated from the Host.
    pub fn ensure_host_skills_loaded(&mut self, host_id: &HostId) {
        if self.host_bridge.is_some() && !self.bots.skills_by_host.contains_key(host_id) {
            self.send_bridge(BridgeCommand::SkillList {
                host_id: host_id.clone(),
                project_id: None,
                for_composer: false,
            });
        }
    }

    #[must_use]
    pub fn pending_bot_thread_request_count(&self) -> u32 {
        let mut bot_threads: HashSet<ThreadId> = HashSet::new();
        for bot in self.store.bots().all_bots() {
            if let Some(tid) = &bot.home_thread_id {
                bot_threads.insert(tid.clone());
            }
            for task in self.store.bots().tasks_for_bot(&bot.host_id, &bot.id) {
                bot_threads.insert(task.thread_id.clone());
            }
            for item in self.store.bots().items_for_bot(&bot.host_id, &bot.id) {
                if let Some(tid) = &item.thread_id {
                    bot_threads.insert(tid.clone());
                }
            }
        }
        let mut total = 0u32;
        for tid in bot_threads {
            if let Some(tl) = self.store.timeline(&tid)
                && !tl.pending_requests.is_empty()
            {
                total = total.saturating_add(tl.pending_requests.len() as u32);
            } else if self
                .store
                .thread(&tid)
                .is_some_and(|th| th.pending_kind.is_some())
            {
                total = total.saturating_add(1);
            }
        }
        total
    }

    /// Switches primary navigation to `Bots` without mutating Home's selected project/thread.
    pub fn open_bots_page(&mut self) {
        if self.nav != PrimaryNav::Bots {
            self.bot_workbench = None;
        }
        self.nav = crate::state::PrimaryNav::Bots;
        self.rail_hovered = None;
        self.usage.ring_menu_open = false;
        if self.host_bridge.is_some() {
            let online_hosts: Vec<HostId> = self
                .store
                .host_slots()
                .filter(|slot| slot.online)
                .map(|slot| slot.summary.id.clone())
                .collect();
            for host_id in online_hosts {
                self.send_bridge(BridgeCommand::BotList {
                    host_id: host_id.clone(),
                });
                self.send_bridge(BridgeCommand::BotConnectorPairingList {
                    host_id: host_id.clone(),
                    bot_id: None,
                    connector_id: None,
                });
                self.ensure_host_skills_loaded(&host_id);
                self.request_bot_channel_list(host_id);
            }
        }
        let selection_valid = self
            .bots
            .selected_bot
            .as_ref()
            .is_some_and(|(hid, bid)| self.store.bots().bot(hid, bid).is_some());
        let channel_valid = self
            .bots
            .selected_channel
            .as_ref()
            .is_some_and(|(hid, cid)| self.store.bots().channel(hid, cid).is_some());
        if self.bots.selected_channel.is_some() && !channel_valid {
            self.bots.selected_channel = None;
        }
        if !selection_valid && !channel_valid {
            self.auto_select_first_bot();
        }
    }

    /// Refreshes Host-backed routines across all online hosts for the Home「定时任务」page.
    pub fn refresh_home_schedules(&mut self) {
        if self.host_bridge.is_none() {
            return;
        }
        let online_hosts: Vec<HostId> = self
            .store
            .host_slots()
            .filter(|slot| slot.online)
            .map(|slot| slot.summary.id.clone())
            .collect();
        for host_id in online_hosts {
            self.send_bridge(BridgeCommand::BotList {
                host_id: host_id.clone(),
            });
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
    }

    /// Aggregates every Host routine visible to the Home「定时任务」page in deterministic order:
    /// local host first, enabled routines first, then routine name and ID ascending.
    #[must_use]
    pub fn home_schedule_entries(&self) -> Vec<(&BotSummary, &BotRoutineSummary)> {
        let mut entries = Vec::new();
        for bot in self.store.bots().all_bots() {
            for routine in self.store.bots().routines_for_bot(&bot.host_id, &bot.id) {
                entries.push((bot, routine));
            }
        }
        let local_id = self.local_host_id.as_ref();
        entries.sort_by(|(ba, ra), (bb, rb)| {
            let a_local = local_id.is_some_and(|id| id == &ba.host_id);
            let b_local = local_id.is_some_and(|id| id == &bb.host_id);
            b_local
                .cmp(&a_local)
                .then_with(|| rb.enabled.cmp(&ra.enabled))
                .then_with(|| ra.name.cmp(&rb.name))
                .then_with(|| ra.id.0.cmp(&rb.id.0))
        });
        entries
    }

    /// Reads `<local_profile_dir>/schedules.json.migrated` once off the UI render pass and caches
    /// the migrated `botId` in memory so `find_preferred_home_schedule_bot` performs zero disk I/O
    /// during Rune `view()`.
    pub(crate) fn refresh_migrated_home_schedule_bot_cache(&mut self) {
        self.bots.migrated_home_schedule_bot_id = self
            .local_profile_dir
            .as_ref()
            .and_then(|profile| {
                let path = profile.join("schedules.json.migrated");
                if !std::fs::symlink_metadata(&path).ok()?.is_file() {
                    return None;
                }
                let mut bytes = Vec::new();
                std::fs::File::open(path)
                    .ok()?
                    .take(4096)
                    .read_to_end(&mut bytes)
                    .ok()?;
                Some(bytes)
            })
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|marker| marker.get("botId")?.as_str().map(str::to_owned))
            .map(BotId);
    }

    /// Finds the dedicated Home schedule assistant Bot on `host_id`, checking the cached local
    /// `schedules.json.migrated` marker first and then `slug == "scheduled-assistant"`.
    #[must_use]
    pub(crate) fn find_preferred_home_schedule_bot(&self, host_id: &HostId) -> Option<BotId> {
        if Some(host_id) == self.local_host_id.as_ref()
            && let Some(ref migrated_id) = self.bots.migrated_home_schedule_bot_id
            && self.store.bots().bot(host_id, migrated_id).is_some()
        {
            return Some(migrated_id.clone());
        }
        self.store
            .bots()
            .bots_for_host(host_id)
            .into_iter()
            .find(|b| is_scheduled_assistant_slug(&b.slug))
            .map(|b| b.id.clone())
    }

    /// Resolves the canonical default `(agent_id, instance_id, model_id)` for `host_id` used by
    /// both the Home「定时任务」UI default preview and auto-creating `定时助手`.
    #[must_use]
    pub(crate) fn preferred_default_agent_selection_for_host(
        &self,
        host_id: &HostId,
    ) -> (String, Option<String>, Option<String>) {
        let agents = self
            .store
            .host_slot(host_id)
            .map_or(&[][..], |slot| slot.agents.as_slice());
        let find_inst = |iid: &str| {
            agents
                .iter()
                .find(|a| a.id == iid && a.enabled && a.available)
                .or_else(|| agents.iter().find(|a| a.id == iid && a.enabled))
                .or_else(|| agents.iter().find(|a| a.id == iid))
        };
        let resolve_visible_model = |inst: &AgentInstanceOption, requested: Option<&str>| {
            let is_visible = |mid: &str| {
                !mid.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == mid)
            };
            requested
                .map(str::trim)
                .filter(|s| !s.is_empty() && is_visible(s))
                .and_then(|mid| {
                    inst.models
                        .iter()
                        .find(|m| m.id == mid)
                        .map(|m| m.id.clone())
                })
                .or_else(|| {
                    inst.default_model_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && is_visible(s))
                        .map(str::to_owned)
                })
                .or_else(|| {
                    inst.models
                        .iter()
                        .find(|m| is_visible(&m.id))
                        .map(|m| m.id.clone())
                })
        };

        if let Some(defaults) = self.agent_defaults_by_host.get(&host_id.0)
            && let Some(ref sel) = defaults.default_selection
            && let Some(inst) = find_inst(&sel.instance_id)
        {
            let mid = resolve_visible_model(inst, sel.model_id.as_deref());
            return (inst.agent_id.clone(), Some(inst.id.clone()), mid);
        }
        if self.selected_host_id == host_id.0
            && let Some(sel_id) = self.selected_instance_id.as_deref()
            && let Some(inst) = find_inst(sel_id)
        {
            let mid = resolve_visible_model(inst, self.selected_model_id.as_deref());
            return (inst.agent_id.clone(), Some(inst.id.clone()), mid);
        }
        if let Some(inst) = agents
            .iter()
            .find(|a| a.enabled && a.available)
            .or_else(|| agents.iter().find(|a| a.enabled))
            .or_else(|| agents.first())
        {
            let mid = resolve_visible_model(inst, None);
            return (inst.agent_id.clone(), Some(inst.id.clone()), mid);
        }
        ("claude".to_owned(), None, None)
    }

    /// Resolves a sensible default `agent_id` when auto-creating `定时助手` on `host_id`.
    #[must_use]
    pub(crate) fn preferred_default_agent_id_for_host(&self, host_id: &HostId) -> String {
        self.preferred_default_agent_selection_for_host(host_id).0
    }

    /// Resolves the owning Bot whose default Agent/Model applies to the Home「定时任务」editor
    /// (returns `editing_bot` in Edit mode, or the existing `scheduled-assistant` on `host_id` in
    /// Create mode so the Create pill always matches actual Host execution).
    #[must_use]
    pub fn home_schedule_effective_bot<'a>(
        &'a self,
        host_id: &str,
        editing_bot: Option<&'a BotSummary>,
    ) -> Option<&'a BotSummary> {
        if let Some(bot) = editing_bot {
            return Some(bot);
        }
        let hid = HostId(host_id.to_owned());
        let bid = self.find_preferred_home_schedule_bot(&hid)?;
        self.store.bots().bot(&hid, &bid)
    }

    /// Synchronizes authoritative non-edited routine fields into the open Edit form without
    /// discarding unsaved user edits or marking an untouched form dirty.
    fn sync_home_schedule_preserved_fields(&mut self, routine: &BotRoutineSummary) {
        let was_dirty = self.home_schedules.form.is_dirty();
        self.home_schedules.form.preserved_enabled = routine.enabled;
        if !routine.timezone.trim().is_empty() {
            self.home_schedules.form.preserved_timezone = routine.timezone.clone();
        }
        self.home_schedules.form.preserved_precheck_cmd = routine.precheck_cmd.clone();
        self.home_schedules.form.preserved_unattended_override = routine.unattended_override;
        self.home_schedules.form.preserved_skill_refs = routine.skill_refs.clone();
        self.home_schedules.form.preserved_missed_run_policy = routine.missed_run_policy;
        if !was_dirty {
            self.home_schedules.form.initial_signature =
                self.home_schedules.form.compute_signature();
        }
    }

    /// Reconciles open Home「定时任务」UI targets after `set_host_bots` replaces `host_id`'s Bot list.
    pub(crate) fn reconcile_home_schedules_after_bot_list(&mut self, host_id: &HostId) {
        if let Some(HomeScheduleConfirm::Delete {
            host_id: ref ch,
            bot_id: ref cb,
            ..
        }) = self.home_schedules.confirm
            && ch == host_id
            && self.store.bots().bot(ch, cb).is_none()
        {
            self.home_schedules.confirm = None;
        }
        if let Some(HomeSchedulePopover::CardMenu {
            host_id: ref ch,
            bot_id: ref cb,
            ..
        }) = self.home_schedules.open_popover
            && ch == host_id
            && self.store.bots().bot(ch, cb).is_none()
        {
            self.home_schedules.open_popover = None;
        }
        if let HomeSchedulesViewMode::Edit {
            host_id: ref eh,
            bot_id: ref eb,
            ..
        } = self.home_schedules.mode
            && eh == host_id
            && self.store.bots().bot(eh, eb).is_none()
        {
            self.close_home_schedule_form();
        }
    }

    /// Cleans up any open Home Schedules editor/popover/confirm scoped to a deleted Bot.
    pub(crate) fn cleanup_home_schedules_for_bot(&mut self, host_id: &HostId, bot_id: &BotId) {
        if let Some(HomeScheduleConfirm::Delete {
            host_id: ref ch,
            bot_id: ref cb,
            ..
        }) = self.home_schedules.confirm
            && ch == host_id
            && cb == bot_id
        {
            self.home_schedules.confirm = None;
        }
        if let Some(HomeSchedulePopover::CardMenu {
            host_id: ref ch,
            bot_id: ref cb,
            ..
        }) = self.home_schedules.open_popover
            && ch == host_id
            && cb == bot_id
        {
            self.home_schedules.open_popover = None;
        }
        if matches!(
            &self.home_schedules.mode,
            HomeSchedulesViewMode::Edit {
                host_id: eh,
                bot_id: eb,
                ..
            } if eh == host_id && eb == bot_id
        ) {
            self.close_home_schedule_form();
        }
    }

    /// Cleans up any open Home Schedules editor/popover/confirm scoped to a removed Host.
    pub(crate) fn cleanup_home_schedules_for_host(&mut self, host_id: &HostId) {
        if let Some(HomeScheduleConfirm::Delete {
            host_id: ref ch, ..
        }) = self.home_schedules.confirm
            && ch == host_id
        {
            self.home_schedules.confirm = None;
        }
        if let Some(HomeSchedulePopover::CardMenu {
            host_id: ref ch, ..
        }) = self.home_schedules.open_popover
            && ch == host_id
        {
            self.home_schedules.open_popover = None;
        }
        if matches!(
            &self.home_schedules.mode,
            HomeSchedulesViewMode::Edit { host_id: eh, .. } if eh == host_id
        ) {
            self.close_home_schedule_form();
        } else if self.home_schedules.mode == HomeSchedulesViewMode::Create
            && self.home_schedules.form.host_id.as_deref() == Some(host_id.0.as_str())
        {
            let fallback_host = self
                .local_host_id
                .as_ref()
                .filter(|h| *h != host_id)
                .map(|h| h.0.clone())
                .or_else(|| {
                    self.hosts
                        .iter()
                        .find(|h| h.id != host_id.0)
                        .map(|h| h.id.clone())
                });
            self.home_schedules.form.host_id = fallback_host.clone();
            self.home_schedules.form.project_id = fallback_host.as_deref().and_then(|hid| {
                self.projects
                    .iter()
                    .find(|p| p.host_id == hid)
                    .map(|p| p.id.clone())
            });
            self.home_schedules.form.agent_id = None;
            self.home_schedules.form.instance_id = None;
            self.home_schedules.form.model_id = None;
            self.home_schedules.form.effort = None;
            self.home_schedules.model_picker_tab.clear();
            self.home_schedules.model_picker_search.replace_text("");
            if matches!(
                self.home_schedules.open_popover,
                Some(
                    HomeSchedulePopover::FormHost
                        | HomeSchedulePopover::FormProject
                        | HomeSchedulePopover::FormAgentModel
                )
            ) {
                self.home_schedules.open_popover = None;
            }
        }
    }

    /// Closes the Home「定时任务」editor sub-page, returning to the list view and advancing
    /// `submit_gen` so any late response from an abandoned submission is ignored.
    pub fn close_home_schedule_form(&mut self) {
        let next_gen = self.home_schedules.form.submit_gen.wrapping_add(1);
        self.home_schedules.mode = HomeSchedulesViewMode::List;
        self.home_schedules.editor_tab = HomeScheduleEditorTab::Settings;
        self.home_schedules.open_popover = None;
        self.home_schedules.model_picker_tab.clear();
        self.home_schedules.model_picker_search.replace_text("");
        self.home_schedules.confirm = None;
        self.home_schedules.form = HomeScheduleDraftForm {
            submit_gen: next_gen,
            ..HomeScheduleDraftForm::default()
        };
    }

    /// Handles `< 定时任务` breadcrumb or `Esc` inside the editor: prompts if unsaved changes exist.
    pub fn request_home_schedule_back(&mut self) {
        if self.home_schedules.form.submitting {
            return;
        }
        self.home_schedules.open_popover = None;
        if self.home_schedules.form.is_dirty() {
            self.home_schedules.confirm = Some(HomeScheduleConfirm::DiscardEdits);
        } else {
            self.close_home_schedule_form();
        }
    }

    /// Opens the blank「新建任务」sub-page (default rule: `每天 09:00`).
    pub fn open_new_home_schedule_form(&mut self) {
        self.open_home_schedule_create_with(
            "",
            "",
            HomeScheduleFrequency::Daily,
            9,
            0,
            [true, false, false, false, false, false, false],
        );
    }

    /// Opens the「新建任务」sub-page pre-filled from a starter template card.
    pub fn open_home_schedule_from_template(&mut self, template: &HomeScheduleTemplate) {
        self.open_home_schedule_create_with(
            template.title,
            template.prompt,
            template.frequency,
            template.hour,
            template.minute,
            template.weekdays,
        );
    }

    fn open_home_schedule_create_with(
        &mut self,
        title: &str,
        prompt: &str,
        frequency: HomeScheduleFrequency,
        hour: u8,
        minute: u8,
        weekdays: [bool; 7],
    ) {
        self.home_schedules.open_popover = None;
        self.home_schedules.model_picker_tab.clear();
        self.home_schedules.model_picker_search.replace_text("");
        self.home_schedules.confirm = None;
        self.home_schedules.mode = HomeSchedulesViewMode::Create;
        self.home_schedules.editor_tab = HomeScheduleEditorTab::Settings;
        let next_gen = self.home_schedules.form.submit_gen.wrapping_add(1);
        let default_project = self
            .selected_project_id
            .clone()
            .filter(|pid| self.project_by_id(pid).is_some())
            .or_else(|| self.projects.first().map(|p| p.id.clone()));
        let default_host = default_project
            .as_deref()
            .and_then(|pid| self.project_by_id(pid))
            .map(|p| p.host_id.clone())
            .or_else(|| self.local_host_id.as_ref().map(|h| h.0.clone()))
            .or_else(|| self.hosts.first().map(|h| h.id.clone()))
            .unwrap_or_else(|| self.selected_host_id.clone());
        let mut form = HomeScheduleDraftForm {
            editing_target: None,
            host_id: Some(default_host),
            project_id: default_project,
            frequency,
            hour,
            minute,
            weekdays,
            submit_gen: next_gen,
            ..HomeScheduleDraftForm::default()
        };
        form.name.replace_text(title);
        form.prompt.replace_text(prompt);
        form.initial_signature = form.compute_signature();
        self.home_schedules.form = form;
    }

    /// Opens the「编辑任务」sub-page for an existing Host routine while preserving all advanced
    /// routine fields (`enabled`, `timezone`, `precheck_cmd`, `unattended_override`, `skill_refs`,
    /// `missed_run_policy`).
    pub fn edit_home_schedule(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        routine: &BotRoutineSummary,
    ) {
        self.home_schedules.open_popover = None;
        self.home_schedules.model_picker_tab.clear();
        self.home_schedules.model_picker_search.replace_text("");
        self.home_schedules.confirm = None;
        self.home_schedules.mode = HomeSchedulesViewMode::Edit {
            host_id: host_id.clone(),
            bot_id: bot_id.clone(),
            routine_id: routine.id.clone(),
        };
        self.home_schedules.editor_tab = HomeScheduleEditorTab::Settings;
        let next_gen = self.home_schedules.form.submit_gen.wrapping_add(1);
        let spec = routine.schedule_spec.as_deref().unwrap_or("").trim();

        let mut frequency = HomeScheduleFrequency::Custom;
        let mut hour = 9u8;
        let mut minute = 0u8;
        let mut weekdays = [true, false, false, false, false, false, false];
        let mut month_day = 1u8;
        let mut custom_trigger_kind = routine.trigger_kind;
        let mut interval_secs = 3600u64;

        match routine.trigger_kind {
            BotRoutineTriggerKind::Interval => {
                frequency = HomeScheduleFrequency::Custom;
                custom_trigger_kind = BotRoutineTriggerKind::Interval;
                interval_secs = parse_interval_seconds_spec(spec).unwrap_or(3600);
            }
            BotRoutineTriggerKind::Cron => {
                let parts: Vec<&str> = spec.split_whitespace().collect();
                if parts.len() == 5
                    && let Ok(m) = parts[0].parse::<u8>()
                    && m < 60
                    && parts[3] == "*"
                {
                    if parts[1] == "*" && parts[2] == "*" && parts[4] == "*" {
                        frequency = HomeScheduleFrequency::Hourly;
                        minute = m;
                    } else if let Ok(h) = parts[1].parse::<u8>()
                        && h < 24
                    {
                        hour = h;
                        minute = m;
                        if parts[2] == "*" {
                            if parts[4] == "*" {
                                frequency = HomeScheduleFrequency::Daily;
                            } else if parts[4] == "1-5" {
                                frequency = HomeScheduleFrequency::Weekdays;
                                weekdays = [true, true, true, true, true, false, false];
                            } else if let Some(mask) = parse_cron_dow_mask(parts[4]) {
                                frequency = HomeScheduleFrequency::Weekly;
                                weekdays = mask;
                            }
                        } else if parts[4] == "*"
                            && let Ok(dom) = parts[2].parse::<u8>()
                            && (1..=31).contains(&dom)
                        {
                            frequency = HomeScheduleFrequency::Monthly;
                            month_day = dom;
                        }
                    }
                }
            }
            BotRoutineTriggerKind::Once | BotRoutineTriggerKind::Event => {
                frequency = HomeScheduleFrequency::Custom;
                custom_trigger_kind = routine.trigger_kind;
            }
        }

        let mut form = HomeScheduleDraftForm {
            editing_target: Some((host_id.clone(), bot_id, routine.id.clone())),
            host_id: Some(host_id.0),
            project_id: routine.target_project_id.as_ref().map(|p| p.0.clone()),
            frequency,
            hour,
            minute,
            weekdays,
            month_day,
            custom_trigger_kind,
            interval_secs,
            session_mode: routine.session_mode,
            agent_id: routine.agent_id.clone(),
            instance_id: routine.instance_id.clone(),
            model_id: routine.model_id.clone(),
            effort: routine.effort.clone(),
            preserved_enabled: routine.enabled,
            preserved_timezone: if routine.timezone.trim().is_empty() {
                default_local_timezone_spec()
            } else {
                routine.timezone.clone()
            },
            preserved_precheck_cmd: routine.precheck_cmd.clone(),
            preserved_unattended_override: routine.unattended_override,
            preserved_skill_refs: routine.skill_refs.clone(),
            preserved_missed_run_policy: routine.missed_run_policy,
            submit_gen: next_gen,
            ..HomeScheduleDraftForm::default()
        };
        form.name.replace_text(&routine.name);
        if routine.trigger_kind != BotRoutineTriggerKind::Interval {
            form.cron_expr.replace_text(spec);
        }
        form.prompt.replace_text(&routine.prompt);
        form.initial_signature = form.compute_signature();
        self.home_schedules.form = form;
    }

    /// Selects the target host in Create mode and updates `project_id` to a project on that host.
    pub fn set_home_schedule_form_host(&mut self, host_id: String) {
        self.home_schedules.open_popover = None;
        if self.home_schedules.form.editing_target.is_some() {
            return;
        }
        let changed = self.home_schedules.form.host_id.as_deref() != Some(host_id.as_str());
        self.home_schedules.form.host_id = Some(host_id.clone());
        if changed {
            self.home_schedules.form.agent_id = None;
            self.home_schedules.form.instance_id = None;
            self.home_schedules.form.model_id = None;
            self.home_schedules.form.effort = None;
            self.home_schedules.model_picker_tab.clear();
            self.home_schedules.model_picker_search.replace_text("");
            let still_valid = self
                .home_schedules
                .form
                .project_id
                .as_deref()
                .and_then(|pid| self.project_by_id(pid))
                .is_some_and(|p| p.host_id == host_id);
            if !still_valid {
                self.home_schedules.form.project_id = self
                    .projects
                    .iter()
                    .find(|p| p.host_id == host_id)
                    .map(|p| p.id.clone());
            }
        }
        self.home_schedules.form.error = None;
    }

    /// Selects a specific project (or `None` for unbound) in the Home schedule editor.
    pub fn set_home_schedule_form_project(&mut self, project_id: Option<String>) {
        self.home_schedules.open_popover = None;
        if let Some(ref pid) = project_id
            && let Some(proj) = self.project_by_id(pid)
            && self.home_schedules.form.editing_target.is_none()
        {
            let next_host = proj.host_id.clone();
            if self.home_schedules.form.host_id.as_deref() != Some(next_host.as_str()) {
                self.home_schedules.form.agent_id = None;
                self.home_schedules.form.instance_id = None;
                self.home_schedules.form.model_id = None;
                self.home_schedules.form.effort = None;
                self.home_schedules.model_picker_tab.clear();
                self.home_schedules.model_picker_search.replace_text("");
            }
            self.home_schedules.form.host_id = Some(next_host);
        }
        self.home_schedules.form.project_id = project_id;
        self.home_schedules.form.error = None;
    }

    /// Resolves the active Host ID currently targeted by the Home「定时任务」editor.
    #[must_use]
    pub fn home_schedule_active_host_id(&self) -> String {
        if let Some((ref hid, _, _)) = self.home_schedules.form.editing_target {
            return hid.0.clone();
        }
        self.home_schedules
            .form
            .host_id
            .clone()
            .filter(|h| !h.is_empty())
            .or_else(|| self.local_host_id.as_ref().map(|h| h.0.clone()))
            .or_else(|| self.hosts.first().map(|h| h.id.clone()))
            .unwrap_or_else(|| self.selected_host_id.clone())
    }

    /// Returns selectable Agent instances for `host_id` in the Home「定时任务」Model Picker.
    /// Prefers `enabled && available` instances (matching New Thread's Model Picker), falling back
    /// to `enabled` or all configured instances when none report `available`.
    #[must_use]
    pub fn home_schedule_agent_options_for_host(&self, host_id: &str) -> Vec<AgentInstanceOption> {
        let Some(slot) = self.store.host_slot(&HostId(host_id.to_owned())) else {
            return Vec::new();
        };
        let ready: Vec<AgentInstanceOption> = slot
            .agents
            .iter()
            .filter(|a| a.enabled && a.available)
            .cloned()
            .collect();
        if !ready.is_empty() {
            return ready;
        }
        let enabled: Vec<AgentInstanceOption> =
            slot.agents.iter().filter(|a| a.enabled).cloned().collect();
        if !enabled.is_empty() {
            return enabled;
        }
        slot.agents.clone()
    }

    /// Resolves the effective Agent instance shown in the Home「定时任务」composer pill and picker.
    ///
    /// When the form carries an explicit task-level override (`agent_id` / `instance_id`), this
    /// never falls through to unrelated fallback Agents if that target was deleted or uninstalled.
    #[must_use]
    pub fn resolve_home_schedule_effective_agent<'a>(
        &'a self,
        host_id: &str,
        editing_bot: Option<&BotSummary>,
    ) -> Option<&'a AgentInstanceOption> {
        let agents = self
            .store
            .host_slot(&HostId(host_id.to_owned()))
            .map_or(&[][..], |s| s.agents.as_slice());
        let form = &self.home_schedules.form;

        let find_by_iid = |iid: &str| {
            agents
                .iter()
                .find(|a| a.id == iid && a.enabled && a.available)
                .or_else(|| agents.iter().find(|a| a.id == iid && a.enabled))
                .or_else(|| agents.iter().find(|a| a.id == iid))
        };
        let find_by_aid = |aid: &str| {
            agents
                .iter()
                .find(|a| a.agent_id == aid && a.enabled && a.available)
                .or_else(|| agents.iter().find(|a| a.agent_id == aid && a.enabled))
                .or_else(|| agents.iter().find(|a| a.agent_id == aid))
        };

        let explicit_iid = form
            .instance_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let explicit_aid = form
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(iid) = explicit_iid {
            return find_by_iid(iid);
        }
        if let Some(aid) = explicit_aid {
            return find_by_aid(aid);
        }

        let effective_bot = self.home_schedule_effective_bot(host_id, editing_bot);
        if let Some(bot) = effective_bot {
            if let Some(iid) = bot
                .default_instance_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(inst) = find_by_iid(iid)
            {
                return Some(inst);
            }
            if let Some(inst) = find_by_aid(bot.default_agent_id.trim()) {
                return Some(inst);
            }
        }
        let (def_aid, def_iid, _) =
            self.preferred_default_agent_selection_for_host(&HostId(host_id.to_owned()));
        if let Some(iid) = def_iid.as_deref()
            && let Some(inst) = find_by_iid(iid)
        {
            return Some(inst);
        }
        find_by_aid(&def_aid)
    }

    /// Resolves the effective `AgentModelOption` for the Home「定时任务」composer pill & effort bar.
    ///
    /// When the form specifies an explicit `model_id`, matches by exact ID (even if hidden from
    /// the picker) and returns `None` instead of silently substituting an unrelated default model
    /// if that model no longer exists.
    #[must_use]
    pub fn resolve_home_schedule_effective_model<'a>(
        &'a self,
        host_id: &str,
        editing_bot: Option<&BotSummary>,
    ) -> Option<&'a AgentModelOption> {
        let inst = self.resolve_home_schedule_effective_agent(host_id, editing_bot)?;
        let is_visible = |mid: &str| {
            !mid.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == mid)
        };
        if let Some(explicit_mid) = self
            .home_schedules
            .form
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return inst.models.iter().find(|m| m.id == explicit_mid);
        }
        if self.home_schedules.form.has_explicit_model_override() {
            return inst
                .default_model_id
                .as_deref()
                .and_then(|mid| {
                    inst.models
                        .iter()
                        .find(|m| m.id == mid && is_visible(&m.id))
                })
                .or_else(|| inst.models.iter().find(|m| is_visible(&m.id)));
        }

        let effective_bot = self.home_schedule_effective_bot(host_id, editing_bot);
        let requested_model = effective_bot
            .and_then(|b| b.default_model_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                if effective_bot.is_some() {
                    return None;
                }
                let (_, def_iid, def_mid) =
                    self.preferred_default_agent_selection_for_host(&HostId(host_id.to_owned()));
                (def_iid.as_deref() == Some(inst.id.as_str()))
                    .then_some(def_mid)
                    .flatten()
            });
        requested_model
            .as_deref()
            .and_then(|mid| inst.models.iter().find(|m| m.id == mid))
            .or_else(|| {
                inst.default_model_id.as_deref().and_then(|mid| {
                    inst.models
                        .iter()
                        .find(|m| m.id == mid && is_visible(&m.id))
                })
            })
            .or_else(|| inst.models.iter().find(|m| is_visible(&m.id)))
    }

    /// Resolves the active canonical reasoning effort value for the Home「定时任务」form.
    #[must_use]
    pub fn resolve_home_schedule_effective_effort(
        &self,
        host_id: &str,
        editing_bot: Option<&BotSummary>,
    ) -> Option<String> {
        let model = self.resolve_home_schedule_effective_model(host_id, editing_bot)?;
        if model.efforts.is_empty() {
            return None;
        }
        let raw = self.home_schedules.form.effort.as_deref()?.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("default") {
            return None;
        }
        model
            .efforts
            .iter()
            .find(|opt| opt.value.eq_ignore_ascii_case(raw))
            .map(|opt| opt.value.clone())
    }

    /// Selects a specific Agent instance & optional model for the Home「定时任务」form, keeping
    /// the picker open so the user can tune reasoning effort in the footer before dismissing.
    pub fn select_home_schedule_model(
        &mut self,
        host_id: &str,
        instance_id: &str,
        model_id: Option<String>,
    ) {
        let maybe_inst = self
            .store
            .host_slot(&HostId(host_id.to_owned()))
            .and_then(|slot| slot.agents.iter().find(|a| a.id == instance_id))
            .cloned();
        let Some(inst) = maybe_inst else {
            return;
        };
        let eff_model = model_id
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"));
        self.home_schedules.form.agent_id = Some(inst.agent_id);
        self.home_schedules.form.instance_id = Some(inst.id);
        self.home_schedules.form.model_id = eff_model;
        self.home_schedules.form.effort = None;
        self.home_schedules.form.error = None;
    }

    /// Sets the reasoning effort override for the Home「定时任务」form (anchoring the currently
    /// resolved instance & model so effort always pairs with its owning model).
    pub fn set_home_schedule_effort(&mut self, host_id: &str, next: Option<String>) {
        let editing_bot = self
            .home_schedules
            .form
            .editing_target
            .as_ref()
            .and_then(|(hid, bid, _)| self.store.bots().bot(hid, bid))
            .cloned();
        let effective_bot = self
            .home_schedule_effective_bot(host_id, editing_bot.as_ref())
            .cloned();
        let resolved = self
            .resolve_home_schedule_effective_agent(host_id, effective_bot.as_ref())
            .cloned()
            .and_then(|inst| {
                self.resolve_home_schedule_effective_model(host_id, effective_bot.as_ref())
                    .cloned()
                    .map(|m| (inst, m))
            });
        let Some((inst, model)) = resolved else {
            self.home_schedules.form.effort = None;
            return;
        };
        let canonical = next.and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                return None;
            }
            model
                .efforts
                .iter()
                .find(|opt| opt.value.eq_ignore_ascii_case(trimmed))
                .map(|opt| opt.value.clone())
        });
        if canonical.is_some() && !self.home_schedules.form.has_explicit_model_override() {
            self.home_schedules.form.agent_id = Some(inst.agent_id);
            self.home_schedules.form.instance_id = Some(inst.id);
            self.home_schedules.form.model_id = Some(model.id);
        }
        self.home_schedules.form.effort = canonical;
        self.home_schedules.form.error = None;
    }

    /// Clears any explicit Agent/Model/Effort override on the Home「定时任务」form so the routine
    /// inherits the Host/Bot default Agent.
    pub fn reset_home_schedule_model_override(&mut self) {
        self.home_schedules.form.agent_id = None;
        self.home_schedules.form.instance_id = None;
        self.home_schedules.form.model_id = None;
        self.home_schedules.form.effort = None;
        self.home_schedules.form.error = None;
    }

    /// Validates and persists the Home「定时任务」editor form to Host's `BotRoutineScheduler`.
    pub fn submit_home_schedule(&mut self) {
        if self.home_schedules.form.submitting {
            return;
        }
        if self.home_schedules.form.editing_target.is_some() && !self.home_schedules.form.is_dirty()
        {
            return;
        }
        self.home_schedules.open_popover = None;
        let prompt = self.home_schedules.form.prompt.text.trim().to_owned();
        if prompt.is_empty() {
            self.home_schedules.form.error = Some("请填写要做什么".into());
            return;
        }
        let raw_name = self.home_schedules.form.name.text.trim();
        let name = if !raw_name.is_empty() {
            raw_name.to_owned()
        } else {
            let first_line = prompt
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim();
            let mut derived: String = first_line.chars().take(40).collect();
            if first_line.chars().count() > 40 {
                derived.push('…');
            }
            if derived.is_empty() {
                "没有名字的任务".to_owned()
            } else {
                derived
            }
        };
        let (trigger_kind, schedule_spec) = match self.home_schedules.form.validated_schedule() {
            Ok(pair) => pair,
            Err(err) => {
                self.home_schedules.form.error = Some(err);
                return;
            }
        };

        let target_project_id = self
            .home_schedules
            .form
            .project_id
            .clone()
            .filter(|pid| !pid.is_empty())
            .map(ProjectId);

        let (host_id, target_bot_id, editing_routine_id) =
            if let Some((hid, bid, rid)) = self.home_schedules.form.editing_target.clone() {
                (hid, Some(bid), Some(rid))
            } else {
                let resolved_host = target_project_id
                    .as_ref()
                    .and_then(|pid| self.project_by_id(&pid.0))
                    .map(|p| HostId(p.host_id.clone()))
                    .or_else(|| {
                        self.home_schedules
                            .form
                            .host_id
                            .clone()
                            .filter(|h| !h.is_empty())
                            .map(HostId)
                    })
                    .or_else(|| self.local_host_id.clone())
                    .or_else(|| self.hosts.first().map(|h| HostId(h.id.clone())))
                    .unwrap_or_else(|| HostId(self.selected_host_id.clone()));
                let preferred_bot = self.find_preferred_home_schedule_bot(&resolved_host);
                (resolved_host, preferred_bot, None)
            };

        if self.host_bridge.is_some()
            && let Some(host) = self.host_meta(&host_id.0)
            && !host.online
        {
            self.home_schedules.form.error =
                Some(format!("主机「{}」当前离线，重连后再保存", host.name));
            return;
        }

        let timezone = if self
            .home_schedules
            .form
            .preserved_timezone
            .trim()
            .is_empty()
        {
            default_local_timezone_spec()
        } else {
            self.home_schedules.form.preserved_timezone.clone()
        };
        let mut effective_enabled = self.home_schedules.form.preserved_enabled;
        if !effective_enabled
            && trigger_kind == BotRoutineTriggerKind::Once
            && let Some((ref eh, ref eb, ref er)) = self.home_schedules.form.editing_target
            && let Some(prev) = self
                .store
                .bots()
                .routines_for_bot(eh, eb)
                .iter()
                .find(|r| &r.id == er)
            && prev.trigger_kind == BotRoutineTriggerKind::Once
            && prev.next_run_at.is_none()
            && prev.schedule_spec != schedule_spec
            && pigcode_host::bots::compute_next_run(
                trigger_kind,
                schedule_spec.as_deref(),
                &timezone,
                chrono::Utc::now(),
            )
            .ok()
            .flatten()
            .is_some()
        {
            effective_enabled = true;
        }
        let (default_agent_id, default_instance_id, default_model_id) =
            self.preferred_default_agent_selection_for_host(&host_id);
        let params = BotRoutineUpsertParams {
            id: editing_routine_id.clone(),
            bot_id: target_bot_id
                .clone()
                .unwrap_or_else(|| BotId(String::new())),
            name: name.clone(),
            enabled: effective_enabled,
            trigger_kind,
            schedule_spec,
            timezone,
            precheck_cmd: self.home_schedules.form.preserved_precheck_cmd.clone(),
            session_mode: self.home_schedules.form.session_mode,
            target_project_id,
            unattended_override: self.home_schedules.form.preserved_unattended_override,
            agent_id: self.home_schedules.form.agent_id.clone(),
            instance_id: self.home_schedules.form.instance_id.clone(),
            model_id: self.home_schedules.form.model_id.clone(),
            effort: self.home_schedules.form.effort.clone(),
            prompt,
            skill_refs: self.home_schedules.form.preserved_skill_refs.clone(),
            missed_run_policy: self.home_schedules.form.preserved_missed_run_policy,
        };

        if self.host_bridge.is_some() {
            self.home_schedules.form.submit_gen =
                self.home_schedules.form.submit_gen.wrapping_add(1);
            let submit_gen = self.home_schedules.form.submit_gen;
            let bot_detail_gen = self.alloc_bot_update_gen();
            self.home_schedules.form.submitting = true;
            self.home_schedules.form.error = None;
            self.send_bridge(BridgeCommand::HomeScheduleSave {
                host_id,
                target_bot_id,
                default_agent_id,
                default_instance_id,
                default_model_id,
                bot_detail_gen,
                params: Box::new(params),
                submit_gen,
            });
            return;
        }

        // Offline / sample mode: mirror Host auto-creation of `scheduled-assistant` cleanly.
        let bot_id = match target_bot_id {
            Some(bid) => bid,
            None => {
                let bid = BotId(format!("bot_sched_{}", uuid::Uuid::new_v4().simple()));
                let now = chrono::Utc::now().to_rfc3339();
                let summary = BotSummary {
                    id: bid.clone(),
                    host_id: host_id.clone(),
                    slug: "scheduled-assistant".into(),
                    name: "定时助手".into(),
                    title: "定时任务助手".into(),
                    description: "负责执行首页定时任务的本地助手".into(),
                    avatar: BotAvatarConfig::default(),
                    default_agent_id,
                    default_instance_id,
                    default_model_id,
                    home_thread_id: None,
                    permission_level: BotPermissionLevel::Workspace,
                    paused: false,
                    needs_you_count: 0,
                    active_task_count: 0,
                    main_unread: false,
                    side_unread_dot: false,
                    last_preview: None,
                    updated_at: now.clone(),
                };
                let detail = BotDetail {
                    summary,
                    default_effort: None,
                    backup_models: Vec::new(),
                    linked_project_ids: params.target_project_id.clone().into_iter().collect(),
                    excluded_folders: Vec::new(),
                    external_action_policy: BotExternalActionPolicy::Ask,
                    unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
                    code_task_worktree_mode: BotCodeWorktreeMode::Auto,
                    max_concurrent_tasks: 2,
                    memory_mode: BotMemoryMode::Auto,
                    tool_grants: None,
                    notify_policy: BotNotifyPolicy::default(),
                    created_at: now,
                };
                self.store.bots_mut().set_bot_detail(&host_id, detail);
                bid
            }
        };
        let mut routines = self
            .store
            .bots()
            .routines_for_bot(&host_id, &bot_id)
            .to_vec();
        let runs = self
            .store
            .bots()
            .routine_runs_for_bot(&host_id, &bot_id)
            .to_vec();
        let id = editing_routine_id
            .unwrap_or_else(|| BotRoutineId(format!("rtn_{}", uuid::Uuid::new_v4().simple())));
        let next_run_at = if params.enabled {
            pigcode_host::bots::compute_next_run(
                params.trigger_kind,
                params.schedule_spec.as_deref(),
                &params.timezone,
                chrono::Utc::now(),
            )
            .ok()
            .flatten()
            .map(|dt| dt.to_rfc3339())
        } else {
            None
        };
        let summary = BotRoutineSummary {
            id: id.clone(),
            bot_id: bot_id.clone(),
            host_id: host_id.clone(),
            name: params.name,
            enabled: params.enabled,
            trigger_kind: params.trigger_kind,
            schedule_spec: params.schedule_spec,
            timezone: params.timezone,
            precheck_cmd: params.precheck_cmd,
            session_mode: params.session_mode,
            target_project_id: params.target_project_id,
            unattended_override: params.unattended_override,
            agent_id: params.agent_id,
            instance_id: params.instance_id,
            model_id: params.model_id,
            effort: params.effort,
            prompt: params.prompt,
            skill_refs: params.skill_refs,
            missed_run_policy: params.missed_run_policy,
            next_run_at,
            quota_hold_until: None,
            consecutive_failures: 0,
            auto_paused_reason: None,
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        if let Some(pos) = routines.iter().position(|r| r.id == id) {
            routines[pos] = summary;
        } else {
            routines.push(summary);
        }
        self.store.bots_mut().set_bot_routines(
            &host_id,
            &bot_id,
            BotRoutineListResult {
                routines,
                recent_runs: runs,
            },
        );
        self.close_home_schedule_form();
        self.show_toast(format!("已保存定时任务「{name}」"));
    }

    pub fn toggle_home_schedule(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
        enabled: bool,
    ) {
        self.home_schedules.open_popover = None;
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotRoutineToggle {
                host_id,
                bot_id,
                params: BotRoutineToggleParams {
                    routine_id,
                    enabled,
                },
            });
        } else {
            if self
                .home_schedules
                .form
                .editing_target
                .as_ref()
                .is_some_and(|(h, b, r)| h == &host_id && b == &bot_id && r == &routine_id)
            {
                self.home_schedules.form.preserved_enabled = enabled;
            }
            let mut routines = self
                .store
                .bots()
                .routines_for_bot(&host_id, &bot_id)
                .to_vec();
            let runs = self
                .store
                .bots()
                .routine_runs_for_bot(&host_id, &bot_id)
                .to_vec();
            if let Some(r) = routines.iter_mut().find(|r| r.id == routine_id) {
                r.enabled = enabled;
                if enabled {
                    r.auto_paused_reason = None;
                    if r.next_run_at.is_none() {
                        r.next_run_at = pigcode_host::bots::compute_next_run(
                            r.trigger_kind,
                            r.schedule_spec.as_deref(),
                            &r.timezone,
                            chrono::Utc::now(),
                        )
                        .ok()
                        .flatten()
                        .map(|dt| dt.to_rfc3339());
                    }
                } else {
                    r.next_run_at = None;
                }
            }
            self.store.bots_mut().set_bot_routines(
                &host_id,
                &bot_id,
                BotRoutineListResult {
                    routines,
                    recent_runs: runs,
                },
            );
        }
    }

    pub fn run_home_schedule_now(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    ) {
        self.home_schedules.open_popover = None;
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotRoutineRunNow {
                host_id,
                bot_id,
                routine_id,
            });
        } else {
            self.show_toast("任务开始了");
        }
    }

    pub fn delete_home_schedule(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    ) {
        self.home_schedules.confirm = None;
        self.home_schedules.open_popover = None;
        if matches!(
            &self.home_schedules.mode,
            HomeSchedulesViewMode::Edit {
                host_id: h,
                bot_id: b,
                routine_id: r,
            } if h == &host_id && b == &bot_id && r == &routine_id
        ) {
            self.close_home_schedule_form();
        }
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotRoutineDelete {
                host_id,
                bot_id,
                routine_id,
            });
        } else {
            let mut routines = self
                .store
                .bots()
                .routines_for_bot(&host_id, &bot_id)
                .to_vec();
            let runs = self
                .store
                .bots()
                .routine_runs_for_bot(&host_id, &bot_id)
                .to_vec();
            routines.retain(|r| r.id != routine_id);
            self.store.bots_mut().set_bot_routines(
                &host_id,
                &bot_id,
                BotRoutineListResult {
                    routines,
                    recent_runs: runs,
                },
            );
            self.show_toast("已删除定时任务");
        }
    }

    /// Selects the highest-priority Bot (unsnoozed `NeedsYou` first, then most recently updated).
    pub fn auto_select_first_bot(&mut self) {
        let mut bots: Vec<&BotSummary> = self.store.bots().all_bots();
        bots.sort_by(|a, b| {
            let a_needs = self.store.bots().bot_needs_you_count(&a.host_id, &a.id);
            let b_needs = self.store.bots().bot_needs_you_count(&b.host_id, &b.id);
            b_needs
                .cmp(&a_needs)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.name.cmp(&b.name))
        });
        if let Some(first) = bots.first() {
            let hid = first.host_id.clone();
            let bid = first.id.clone();
            self.select_bot(hid, bid);
        }
    }

    /// Resolves a user-friendly display name for a Bot's Agent instance (e.g. `Claude Code` or
    /// `OpenCode`) instead of raw IDs like `claude` / `opencode-acp`.
    #[must_use]
    pub fn resolve_bot_agent_display_name(
        &self,
        host_id: &HostId,
        agent_id: &str,
        instance_id: Option<&str>,
    ) -> String {
        let agents = self
            .store
            .host_slot(host_id)
            .map_or(&[][..], |slot| slot.agents.as_slice());
        let inst = instance_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|iid| agents.iter().find(|a| a.id == iid))
            .or_else(|| agents.iter().find(|a| a.agent_id == agent_id && a.enabled))
            .or_else(|| agents.iter().find(|a| a.agent_id == agent_id));
        if let Some(inst) = inst {
            return inst.display_name.clone();
        }
        instance_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(agent_id)
            .to_owned()
    }

    /// Resolves a user-friendly display name for a Bot's configured model (preferring the live
    /// `AgentModelOption.display_name` over raw model IDs like `opencode-go/deepseek-v4.1-flash`).
    #[must_use]
    pub fn resolve_bot_model_display_name(
        &self,
        host_id: &HostId,
        agent_id: &str,
        instance_id: Option<&str>,
        model_id: Option<&str>,
    ) -> String {
        let agents = self
            .store
            .host_slot(host_id)
            .map_or(&[][..], |slot| slot.agents.as_slice());
        let inst = instance_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|iid| agents.iter().find(|a| a.id == iid))
            .or_else(|| agents.iter().find(|a| a.agent_id == agent_id && a.enabled))
            .or_else(|| agents.iter().find(|a| a.agent_id == agent_id));

        if let Some(mid) = model_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(model) = inst.and_then(|a| a.models.iter().find(|m| m.id == mid)) {
                return model.display_name.clone();
            }
            if let Some(model) = agents
                .iter()
                .flat_map(|a| a.models.iter())
                .find(|m| m.id == mid)
            {
                return model.display_name.clone();
            }
            return mid.to_owned();
        }
        if let Some(inst) = inst {
            if let Some(def_mid) = inst.default_model_id.as_deref()
                && let Some(model) = inst.models.iter().find(|m| m.id == def_mid)
            {
                return model.display_name.clone();
            }
            return inst.display_name.clone();
        }
        agent_id.to_owned()
    }

    /// Closes every mutually-exclusive Bot popover (archived threads, snooze menu, model pickers).
    pub fn close_all_bot_popovers(&mut self) {
        self.bots.create_draft.model_menu_open = false;
        self.bots.create_menu_open = false;
        self.bots.topic_tabs_menu_open = false;
        self.bots.header_model_menu_open = false;
        self.bots.snooze_menu_item_id = None;
        self.bots.model_menu_open = false;
        self.bots.backup_model_menu_open = false;
        self.bots.model_picker_tab.clear();
        self.bots.model_picker_search.replace_text("");
        self.bots.avatar_popover_open = false;
        self.bots.chat_color_popover_open = false;
        self.bots.pinned_popover_open = false;
        self.bots.reaction_picker_key = None;
        self.bots.message_more_menu_key = None;
        self.bots.composer_add_menu_open = false;
        self.bots.composer_skill_picker_open = false;
        self.bots.composer_context_popover_open = false;
    }

    pub(crate) fn prune_bot_item_state(&mut self, key: &(HostId, BotItemId)) {
        let _ = self.bots.item_reply_edits.remove(key);
        let _ = self.bots.answering_item_ids.remove(key);
        if self.bots.snooze_menu_item_id.as_ref() == Some(key) {
            self.bots.snooze_menu_item_id = None;
        }
    }

    pub(crate) fn handle_selected_bot_removed(&mut self) {
        self.bots.selected_bot = None;
        self.bots.active_side_thread_id = None;
        self.bot_workbench = None;
        self.bots.drawer_page = BotDrawerPage::Root;
        self.bots.delete_confirm_open = false;
        self.bots.delete_purge_files = false;
        self.bots.permission_confirm = None;
        self.bots.side_task_draft = BotSideTaskDraft::default();
        self.bots.reset_routine_draft();
        self.bots.reset_connector_draft();
        self.bots.confirm_delete_connector = None;
        self.bots.confirm_delete_skill = None;
        self.bots.confirm_delete_routine = None;
        self.bots.side_task_draft_gen = self.bots.side_task_draft_gen.wrapping_add(1);
        self.bots.identity_dirty = false;
        self.bots.identity_dirty_since = None;
        self.bots.identity_saving = false;
        self.bots.identity_save_gen = self.bots.identity_save_gen.wrapping_add(1);
        self.bots.identity_saving_gen = None;
        self.bots.reply_quote = None;
        self.bots.composer_skills.clear();
        self.bots.composer_images.clear();
        self.bots.clear_history_modal_open = false;
        self.bots.edit_bot_key = None;
        self.bots.name_edit.replace_text("");
        self.bots.title_edit.replace_text("");
        self.bots.desc_edit.replace_text("");
        self.bots.soul_edit.replace_text("");
        self.bots.soul_loaded_for = None;
        self.bots.soul_dirty = false;
        self.bots.soul_loading = false;
        self.bots.soul_load_gen = self.bots.soul_load_gen.wrapping_add(1);
        self.bots.soul_saving = false;
        self.bots.soul_save_gen = self.bots.soul_save_gen.wrapping_add(1);
        self.bots.soul_saving_gen = None;
        self.bots.soul_saved_content = None;
        self.bots.memory_edit.replace_text("");
        self.bots.memory_loaded_for = None;
        self.bots.memory_dirty = false;
        self.bots.memory_loading = false;
        self.bots.memory_load_gen = self.bots.memory_load_gen.wrapping_add(1);
        self.bots.memory_saving = false;
        self.bots.memory_save_gen = self.bots.memory_save_gen.wrapping_add(1);
        self.bots.memory_saving_gen = None;
        self.bots.memory_saved_content = None;
        self.bots.excluded_folder_edit.replace_text("");
        self.bots.chat_composer_edit.replace_text("");
        self.bots.pending_question_selected.clear();
        self.bots.pending_question_custom.clear();
        self.user_message_menu = None;
        self.close_all_bot_popovers();
        // R9-P2-8: Do not evict an actively viewed Group Channel when an unrelated background Bot
        // is deleted remotely.
        if self.bots.selected_channel.is_none() {
            self.auto_select_first_bot();
        }
    }

    /// Returns the active `(HostId, BotId, ThreadId)` key bound to the Bot chat composer.
    #[must_use]
    pub fn current_bot_draft_key(&self) -> Option<(HostId, BotId, ThreadId)> {
        let (hid, bid) = self.bots.selected_bot.clone()?;
        let (_, tid) = self.active_bot_thread_id()?;
        Some((hid, bid, tid))
    }

    /// Saves the currently visible Bot chat composer draft (text, quote, skills, images) into
    /// `bots.thread_drafts` under its owning `(HostId, BotId, ThreadId)`.
    pub fn save_active_bot_thread_draft(&mut self) {
        let Some(key) = self
            .bots
            .active_draft_key
            .clone()
            .or_else(|| self.current_bot_draft_key())
        else {
            return;
        };
        let draft = crate::bots_types::BotThreadDraft {
            text: self.bots.chat_composer_edit.text.clone(),
            reply_quote: self.bots.reply_quote.clone(),
            skills: self.bots.composer_skills.clone(),
            images: self.bots.composer_images.clone(),
            restored_failed_send_id: self
                .bots
                .thread_drafts
                .get(&key)
                .and_then(|draft| draft.restored_failed_send_id),
        };
        if draft.is_empty() {
            self.bots.thread_drafts.remove(&key);
        } else {
            self.bots.thread_drafts.insert(key, draft);
        }
    }

    /// Loads any saved per-thread composer draft for `key` into the live Bot composer (or clears
    /// the live composer cleanly when `key` has no saved draft), re-caching image preview handles.
    pub fn load_bot_thread_draft(&mut self, key: &(HostId, BotId, ThreadId)) {
        self.bots.active_draft_key = Some(key.clone());
        if let Some(draft) = self.bots.thread_drafts.get(key).cloned() {
            self.bots.chat_composer_edit.replace_text(&draft.text);
            self.bots
                .chat_composer_edit
                .set_caret(self.bots.chat_composer_edit.text.len());
            self.bots.reply_quote = draft.reply_quote;
            self.bots.composer_skills = draft.skills;
            self.bots.composer_images.clear();
            for img in draft.images {
                let _ = self.cache_composer_image_handle(&img);
                self.bots.composer_images.push(img);
            }
        } else {
            self.bots.chat_composer_edit.replace_text("");
            self.bots.reply_quote = None;
            self.bots.composer_skills.clear();
            self.bots.composer_images.clear();
        }
        self.bots.last_persisted_chat_draft =
            Some((key.clone(), self.bots.chat_composer_edit.text.clone()));
        self.bots.chat_draft_dirty_since = None;
    }

    /// Saves the currently visible group channel composer text and explicit mentions.
    pub fn save_active_channel_draft(&mut self) {
        let Some(key) = self
            .bots
            .active_channel_draft_key
            .clone()
            .or_else(|| self.bots.selected_channel.clone())
        else {
            return;
        };
        let text = self.bots.channel_composer_edit.text.clone();
        let mentions = self.bots.channel_explicit_mentions.clone();
        if text.trim().is_empty() && mentions.is_empty() {
            self.bots.channel_drafts.remove(&key);
        } else {
            self.bots.channel_drafts.insert(key, (text, mentions));
        }
    }

    /// Loads saved group channel composer text and explicit mentions for `key`.
    pub fn load_channel_draft(&mut self, key: &(HostId, BotChannelId)) {
        self.bots.active_channel_draft_key = Some(key.clone());
        if let Some((text, mentions)) = self.bots.channel_drafts.get(key).cloned() {
            self.bots.channel_composer_edit.replace_text(&text);
            self.bots
                .channel_composer_edit
                .set_caret(self.bots.channel_composer_edit.text.len());
            self.bots.channel_explicit_mentions = mentions;
        } else {
            self.bots.channel_composer_edit.replace_text("");
            self.bots.channel_explicit_mentions.clear();
        }
        self.bots.last_persisted_channel_draft =
            Some((key.clone(), self.bots.channel_composer_edit.text.clone()));
        self.bots.channel_draft_dirty_since = None;
    }

    /// Flushes active Bot / channel composer drafts to memory and disk when leaving `PrimaryNav::Bots`
    /// so unsent text typed right before switching pages or closing the app is persisted.
    pub fn flush_active_bot_drafts_on_leave(&mut self) {
        if self.nav != crate::state::PrimaryNav::Bots {
            return;
        }
        let mut dirty = false;
        if let Some(key) = self
            .bots
            .active_draft_key
            .clone()
            .or_else(|| self.current_bot_draft_key())
        {
            let text = self.bots.chat_composer_edit.text.clone();
            if self.bots.last_persisted_chat_draft.as_ref() != Some(&(key.clone(), text.clone())) {
                self.save_active_bot_thread_draft();
                self.bots.last_persisted_chat_draft = Some((key, text));
                self.bots.chat_draft_dirty_since = None;
                dirty = true;
            }
        }
        if let Some(key) = self
            .bots
            .active_channel_draft_key
            .clone()
            .or_else(|| self.bots.selected_channel.clone())
        {
            let text = self.bots.channel_composer_edit.text.clone();
            if self.bots.last_persisted_channel_draft.as_ref() != Some(&(key.clone(), text.clone()))
            {
                self.save_active_channel_draft();
                self.bots.last_persisted_channel_draft = Some((key, text));
                self.bots.channel_draft_dirty_since = None;
                dirty = true;
            }
        }
        if dirty {
            self.persist_ui_prefs();
        }
    }

    /// Debounced autosave (~600ms after the user pauses typing) for the active Bot chat or group
    /// channel composer so quitting the app without switching threads still preserves unsent drafts.
    pub fn tick_bot_draft_autosave(&mut self, now: std::time::Instant) -> bool {
        if self.nav != crate::state::PrimaryNav::Bots {
            return false;
        }
        let mut changed = false;
        if self.bots.selected_channel.is_none()
            && self.bots.chat_composer_edit.preedit().is_none()
            && let Some(key) = self
                .bots
                .active_draft_key
                .clone()
                .or_else(|| self.current_bot_draft_key())
        {
            let text = self.bots.chat_composer_edit.text.clone();
            let current = (key.clone(), text.clone());
            if self.bots.last_persisted_chat_draft.as_ref() == Some(&current) {
                self.bots.chat_draft_dirty_since = None;
            } else if let Some(dirty_at) = self.bots.chat_draft_dirty_since {
                if now.duration_since(dirty_at) >= std::time::Duration::from_millis(600) {
                    self.bots.chat_draft_dirty_since = None;
                    self.save_active_bot_thread_draft();
                    self.bots.last_persisted_chat_draft = Some(current);
                    self.persist_ui_prefs();
                    changed = true;
                }
            } else {
                self.bots.chat_draft_dirty_since = Some(now);
            }
        }
        if self.bots.selected_channel.is_some()
            && self.bots.channel_composer_edit.preedit().is_none()
            && let Some(key) = self
                .bots
                .active_channel_draft_key
                .clone()
                .or_else(|| self.bots.selected_channel.clone())
        {
            let text = self.bots.channel_composer_edit.text.clone();
            let current = (key.clone(), text.clone());
            if self.bots.last_persisted_channel_draft.as_ref() == Some(&current) {
                self.bots.channel_draft_dirty_since = None;
            } else if let Some(dirty_at) = self.bots.channel_draft_dirty_since {
                if now.duration_since(dirty_at) >= std::time::Duration::from_millis(600) {
                    self.bots.channel_draft_dirty_since = None;
                    self.save_active_channel_draft();
                    self.bots.last_persisted_channel_draft = Some(current);
                    self.persist_ui_prefs();
                    changed = true;
                }
            } else {
                self.bots.channel_draft_dirty_since = Some(now);
            }
        }
        changed
    }

    /// Reconciles `bots.active_draft_key` after a Bot summary/detail update (for example a remote
    /// `bot.topic.new` rotating `home_thread_id` while Desktop was editing the old main topic):
    /// saves the composer draft under the OLD topic key before rebinding & loading the NEW topic's
    /// draft so unsent old text can never leak into or be submitted onto the brand-new topic.
    pub(crate) fn reconcile_bot_active_draft_binding(
        &mut self,
        prev_key: Option<(HostId, BotId, ThreadId)>,
    ) {
        let Some(new_key) = self.current_bot_draft_key() else {
            return;
        };
        let bound_key = self.bots.active_draft_key.clone().or(prev_key);
        if bound_key.as_ref() == Some(&new_key) {
            self.bots.active_draft_key = Some(new_key);
            return;
        }
        if let Some(old_key) = bound_key
            && old_key.0 == new_key.0
            && old_key.1 == new_key.1
            && old_key.2 != new_key.2
        {
            self.bots.active_draft_key = Some(old_key);
            self.save_active_bot_thread_draft();
            self.load_bot_thread_draft(&new_key);
            self.bots.chat_stick_bottom = true;
            self.bots.highlighted_message_key = None;
            if self.host_bridge.is_some() {
                self.send_bridge(BridgeCommand::ThreadOpen {
                    host_id: new_key.0.clone(),
                    thread_id: new_key.2.clone(),
                    after_seq: None,
                });
                self.request_bot_topics(new_key.0.clone(), new_key.1.clone());
            }
            self.persist_ui_prefs();
            return;
        }
        // Initial hydration binding when `active_draft_key` was unset before bots loaded.
        if self.bots.chat_composer_edit.text.is_empty()
            && self.bots.composer_images.is_empty()
            && self.bots.composer_skills.is_empty()
            && self.bots.reply_quote.is_none()
        {
            self.load_bot_thread_draft(&new_key);
        } else {
            self.bots.active_draft_key = Some(new_key);
        }
    }

    /// Restores a failed Bot send snapshot (`text + quote + skills + images`) back to its original
    /// `(host_id, bot_id, thread_id)` without ever overwriting a newer user draft, clobbering
    /// earlier preserved failures, or leaking into another thread.
    pub fn restore_failed_bot_send(&mut self, snap: crate::bots_types::BotPendingSendSnapshot) {
        let key = (
            snap.host_id.clone(),
            snap.bot_id.clone(),
            snap.thread_id.clone(),
        );
        let has_existing_failed = self
            .bots
            .failed_bot_sends
            .get(&key)
            .is_some_and(|list| !list.is_empty());
        let is_active = self.bots.selected_channel.is_none()
            && self.current_bot_draft_key().as_ref() == Some(&key);

        let push_failed = |state: &mut Self, snap: crate::bots_types::BotPendingSendSnapshot| {
            let entry = state.bots.failed_bot_sends.entry(key.clone()).or_default();
            if let Some(existing) = entry
                .iter_mut()
                .find(|s| snap.send_id != 0 && s.send_id == snap.send_id)
            {
                *existing = snap;
            } else {
                entry.push(snap);
            }
        };

        // P1-4: Always preserve an independent recoverable record in `failed_bot_sends` even when
        // the composer or saved draft is currently empty, so editing the composer into message B
        // and sending B can never erase failed message A (including its images, quote, and skills).
        push_failed(self, snap.clone());

        if has_existing_failed {
            return;
        }

        if is_active {
            let active_empty = self.bots.chat_composer_edit.text.trim().is_empty()
                && self.bots.composer_images.is_empty()
                && self.bots.composer_skills.is_empty()
                && self.bots.reply_quote.is_none();
            if active_empty {
                self.bots.chat_composer_edit.replace_text(&snap.raw_text);
                self.bots
                    .chat_composer_edit
                    .set_caret(self.bots.chat_composer_edit.text.len());
                self.bots.reply_quote = snap.reply_quote;
                self.bots.composer_skills = snap.skills;
                self.bots.composer_images.clear();
                for img in snap.images {
                    let _ = self.cache_composer_image_handle(&img);
                    self.bots.composer_images.push(img);
                }
                self.save_active_bot_thread_draft();
                if let Some(draft) = self.bots.thread_drafts.get_mut(&key) {
                    draft.restored_failed_send_id = Some(snap.send_id);
                }
                self.persist_ui_prefs();
            }
        } else {
            let saved_empty = self
                .bots
                .thread_drafts
                .get(&key)
                .is_none_or(crate::bots_types::BotThreadDraft::is_empty);
            if saved_empty {
                self.bots.thread_drafts.insert(
                    key,
                    crate::bots_types::BotThreadDraft {
                        text: snap.raw_text,
                        reply_quote: snap.reply_quote,
                        skills: snap.skills,
                        images: snap.images,
                        restored_failed_send_id: Some(snap.send_id),
                    },
                );
                self.persist_ui_prefs();
            }
        }
    }

    /// Retries a specific preserved failed Bot send payload (`send_id`) directly onto its original
    /// target thread without disturbing the user's current composer draft or other failed items.
    pub fn retry_failed_bot_send(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        send_id: u64,
    ) {
        let key = (host_id.clone(), bot_id.clone(), thread_id.clone());
        let Some(snap) = self.take_failed_bot_send(&key, send_id) else {
            return;
        };
        self.clear_untouched_failed_send_draft(&key, &snap);
        let text = if let Some(ref quote) = snap.reply_quote {
            let clean_quote = quote.preview.replace('\n', " ");
            format!(
                "> 回复 {}：{clean_quote}\n\n{}",
                quote.author_name, snap.raw_text
            )
        } else {
            snap.raw_text.clone()
        };
        self.dispatch_bot_chat_payload_with_snapshot(
            host_id,
            bot_id,
            thread_id,
            text,
            snap.raw_text,
            snap.reply_quote,
            snap.skills,
            snap.images,
        );
    }

    pub fn dismiss_failed_bot_send(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        send_id: u64,
    ) {
        let key = (host_id, bot_id, thread_id);
        if let Some(snap) = self.take_failed_bot_send(&key, send_id) {
            self.clear_untouched_failed_send_draft(&key, &snap);
        }
    }

    fn take_failed_bot_send(
        &mut self,
        key: &(HostId, BotId, ThreadId),
        send_id: u64,
    ) -> Option<crate::bots_types::BotPendingSendSnapshot> {
        if send_id == 0 {
            return None;
        }
        let failures = self.bots.failed_bot_sends.get_mut(key)?;
        let index = failures.iter().position(|item| item.send_id == send_id)?;
        let snapshot = failures.remove(index);
        if failures.is_empty() {
            self.bots.failed_bot_sends.remove(key);
        }
        Some(snapshot)
    }

    fn clear_untouched_failed_send_draft(
        &mut self,
        key: &(HostId, BotId, ThreadId),
        snapshot: &crate::bots_types::BotPendingSendSnapshot,
    ) {
        let composer_bound = self.bots.active_draft_key.as_ref() == Some(key);
        if composer_bound {
            self.save_active_bot_thread_draft();
        }
        let Some(draft) = self.bots.thread_drafts.get_mut(key) else {
            return;
        };
        if draft.restored_failed_send_id != Some(snapshot.send_id) {
            return;
        }
        if draft.matches_failed_send(snapshot) {
            self.bots.thread_drafts.remove(key);
            if composer_bound {
                self.load_bot_thread_draft(key);
            }
            self.persist_ui_prefs();
        } else {
            draft.restored_failed_send_id = None;
        }
    }

    /// Sending an untouched restored draft is another way to retry that exact failed submission.
    pub(crate) fn consume_failed_send_for_composer(&mut self, key: &(HostId, BotId, ThreadId)) {
        let Some(send_id) = self
            .bots
            .thread_drafts
            .get(key)
            .and_then(|draft| draft.restored_failed_send_id)
        else {
            return;
        };
        self.save_active_bot_thread_draft();
        if let Some(draft) = self.bots.thread_drafts.get(key)
            && self
                .bots
                .failed_bot_sends
                .get(key)
                .is_some_and(|failures| failures.iter().any(|item| draft.matches_failed_send(item)))
        {
            self.take_failed_bot_send(key, send_id);
        }
    }

    /// Selects a Bot, preserves per-thread & per-channel drafts, resets transient popovers, loads
    /// detail/tasks/items/routines, and subscribes to its permanent Main thread (`home_thread_id`).
    pub fn select_bot(&mut self, host_id: HostId, bot_id: BotId) {
        if self.bots.selected_channel.is_some() {
            self.save_active_channel_draft();
        }
        let changed = self.bots.selected_bot.as_ref() != Some(&(host_id.clone(), bot_id.clone()))
            || self.bots.selected_channel.is_some();
        let reopen_workbench = changed && self.park_bot_workbench();
        if changed {
            self.save_active_bot_thread_draft();
        }
        self.bots.selected_channel = None;
        self.channel_workbench.open = false;
        self.channel_workbench.maximized = false;
        self.bots.channel_delete_confirm_open = false;
        self.bots.selected_bot = Some((host_id.clone(), bot_id.clone()));
        if changed {
            self.bot_topic_rename = None;
            self.bots.active_side_thread_id = self
                .selected_bot_topics
                .get(&(host_id.clone(), bot_id.clone()))
                .cloned()
                .filter(|id| {
                    self.store
                        .bots()
                        .tasks_for_bot(&host_id, &bot_id)
                        .iter()
                        .any(|task| &task.thread_id == id)
                });

            self.bots.drawer_page = BotDrawerPage::Root;
            self.bots.delete_confirm_open = false;
            self.bots.delete_purge_files = false;
            self.bots.identity_dirty = false;
            self.bots.identity_dirty_since = None;
            self.bots.identity_saving = false;
            self.bots.identity_save_gen = self.bots.identity_save_gen.wrapping_add(1);
            self.bots.identity_saving_gen = None;
            self.bots.confirm_delete_connector = None;
            self.bots.confirm_delete_skill = None;
            self.bots.confirm_delete_routine = None;
            self.bots.clear_history_modal_open = false;
            self.bots.soul_edit.replace_text("");
            self.bots.soul_loaded_for = None;
            self.bots.soul_dirty = false;
            self.bots.soul_loading = false;
            self.bots.soul_load_gen = self.bots.soul_load_gen.wrapping_add(1);
            self.bots.soul_saving = false;
            self.bots.soul_save_gen = self.bots.soul_save_gen.wrapping_add(1);
            self.bots.soul_saving_gen = None;
            self.bots.soul_saved_content = None;
            self.bots.memory_edit.replace_text("");
            self.bots.memory_loaded_for = None;
            self.bots.memory_dirty = false;
            self.bots.memory_loading = false;
            self.bots.memory_load_gen = self.bots.memory_load_gen.wrapping_add(1);
            self.bots.memory_saving = false;
            self.bots.memory_save_gen = self.bots.memory_save_gen.wrapping_add(1);
            self.bots.memory_saving_gen = None;
            self.bots.memory_saved_content = None;
            self.bots.permission_confirm = None;
            self.bots.side_task_draft_gen = self.bots.side_task_draft_gen.wrapping_add(1);
            self.bots.side_task_draft = BotSideTaskDraft::default();
            self.bots.excluded_folder_edit.replace_text("");
            self.bots.reset_routine_draft();
            self.bots.reset_connector_draft();
            self.bots.pending_question_selected.clear();
            self.bots.pending_question_custom.clear();
            self.bots.highlighted_message_key = None;
            self.user_message_menu = None;
            self.close_all_bot_popovers();
            self.sync_bot_identity_edits_from_store(true);
            if let Some(next_key) = self.current_bot_draft_key() {
                self.load_bot_thread_draft(&next_key);
            } else {
                self.bots.active_draft_key = None;
                self.bots.chat_composer_edit.replace_text("");
                self.bots.reply_quote = None;
                self.bots.composer_skills.clear();
                self.bots.composer_images.clear();
            }
            self.persist_ui_prefs();
        }

        if reopen_workbench {
            self.open_bot_workbench();
        }

        if self.host_bridge.is_some() {
            let request_gen = self.alloc_bot_update_gen();
            self.send_bridge(BridgeCommand::BotGet {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
                request_gen,
            });
            self.request_bot_topics(host_id.clone(), bot_id.clone());
            self.request_bot_item_list(
                host_id.clone(),
                BotItemListParams {
                    bot_id: Some(bot_id.clone()),
                    only_needs_you: false,
                    include_closed: true,
                },
            );
            self.send_bridge(BridgeCommand::BotRoutineList {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
            });
            self.send_bridge(BridgeCommand::BotLearningList {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
                include_decided: false,
                silent: true,
            });
            self.send_bridge(BridgeCommand::BotSkillList {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
            });
            self.send_bridge(BridgeCommand::BotConnectorList {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
            });
            self.send_bridge(BridgeCommand::BotConnectorPairingList {
                host_id: host_id.clone(),
                bot_id: Some(bot_id.clone()),
                connector_id: None,
            });
            self.ensure_host_skills_loaded(&host_id);
            if let Some((_, thread_id)) = self.active_bot_thread_id() {
                let after_seq = self
                    .store
                    .timeline(&thread_id)
                    .map(|tl| tl.latest_seq)
                    .filter(|&seq| seq > 0);
                self.send_bridge(BridgeCommand::ThreadOpen {
                    host_id,
                    thread_id,
                    after_seq,
                });
            }
        }
    }

    pub fn sync_bot_identity_edits_from_store(&mut self, force: bool) {
        let Some((hid, bid)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(bot) = self.store.bots().bot(&hid, &bid).cloned() else {
            return;
        };
        let key_changed = self.bots.edit_bot_key.as_ref() != Some(&(hid.clone(), bid.clone()));
        if force || key_changed || !self.bots.identity_dirty {
            self.bots.edit_bot_key = Some((hid, bid));
            self.bots.name_edit.replace_text(&bot.name);
            self.bots.title_edit.replace_text(&bot.title);
            self.bots.desc_edit.replace_text(&bot.description);
            self.bots.identity_dirty = false;
        }
    }

    /// Switches the active thread inside the selected Bot chat (`None` = Main, `Some(tid)` = Side),
    /// saving and restoring per-thread composer drafts so unsent text/images/quotes/skills never leak.
    pub fn select_bot_thread(&mut self, side_thread_id: Option<ThreadId>) {
        let changed = self.bots.active_side_thread_id != side_thread_id;
        let workbench_covers_chat = self.show_workbench()
            && (self.workbench_uses_overlay() || self.current_workbench().maximized);
        let retain_topics_tab = self
            .current_workbench()
            .active_tab()
            .is_some_and(|tab| tab.kind == WorkbenchTabKind::BotTopics);
        let reopen_workbench = changed && self.park_bot_workbench();
        if changed {
            self.save_active_bot_thread_draft();
        }
        if let Some(key) = self.bots.selected_bot.clone() {
            if let Some(id) = &side_thread_id {
                let tabs = self.bots.open_topics.entry(key.clone()).or_default();
                if !tabs.contains(id) {
                    tabs.push(id.clone());
                }
                self.selected_bot_topics.insert(key, id.clone());
            } else {
                self.selected_bot_topics.remove(&key);
            }
        }
        self.bots.active_side_thread_id = side_thread_id;
        self.bots.chat_stick_bottom = true;
        self.bots.clear_history_modal_open = false;
        self.bots.pending_question_selected.clear();
        self.bots.pending_question_custom.clear();
        self.bots.highlighted_message_key = None;
        self.user_message_menu = None;
        self.close_all_bot_popovers();
        if changed {
            if let Some(next_key) = self.current_bot_draft_key() {
                self.load_bot_thread_draft(&next_key);
            } else {
                self.bots.active_draft_key = None;
                self.bots.chat_composer_edit.replace_text("");
                self.bots.reply_quote = None;
                self.bots.composer_skills.clear();
                self.bots.composer_images.clear();
            }
            self.persist_ui_prefs();
        }
        if reopen_workbench && !workbench_covers_chat {
            self.open_bot_workbench();
            if retain_topics_tab {
                self.open_bot_workbench_tool(WorkbenchTabKind::BotTopics);
            }
        }
        if self.host_bridge.is_some()
            && let Some((host_id, thread_id)) = self.active_bot_thread_id()
        {
            let after_seq = self
                .store
                .timeline(&thread_id)
                .map(|tl| tl.latest_seq)
                .filter(|&seq| seq > 0);
            self.send_bridge(BridgeCommand::ThreadOpen {
                host_id,
                thread_id,
                after_seq,
            });
        }
    }

    pub(crate) fn request_bot_topics(&self, host_id: HostId, bot_id: BotId) {
        let mut drafts = self
            .bots
            .open_topics
            .get(&(host_id.clone(), bot_id.clone()))
            .cloned()
            .unwrap_or_default();
        drafts.extend(
            self.bots
                .thread_drafts
                .keys()
                .chain(self.bots.failed_bot_sends.keys())
                .filter(|(host, bot, _)| host == &host_id && bot == &bot_id)
                .map(|(_, _, thread)| thread.clone()),
        );
        drafts.sort_by(|a, b| a.0.cmp(&b.0));
        drafts.dedup();
        self.send_bridge(BridgeCommand::BotTaskList {
            host_id,
            params: pigcode_protocol::BotTaskListParams {
                bot_id,
                include_archived: true,
                draft_thread_ids: drafts,
            },
        });
    }

    pub(crate) fn select_bot_topic_from_list(&mut self, thread: Option<ThreadId>) {
        let covered = self.workbench_uses_overlay() || self.current_workbench().maximized;
        self.select_bot_thread(thread);
        if covered && self.show_workbench() {
            self.toggle_workbench();
        }
    }

    /// Closing a tab affects the local tab strip. Sent conversations remain in the topic list.
    pub(crate) fn close_bot_topic_tab(&mut self, thread: &ThreadId) {
        let Some(key) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.bots.active_side_thread_id.as_ref() == Some(thread) {
            self.select_bot_thread(None);
        }
        if let Some(tabs) = self.bots.open_topics.get_mut(&key) {
            tabs.retain(|id| id != thread);
        }
        self.persist_ui_prefs();
    }

    pub(crate) fn bot_topic_has_conversation(&self, task: &BotTaskSummary) -> bool {
        task.has_conversation
            .unwrap_or_else(|| !(task.needs_history_probe() && task.title == "新话题"))
            || self
                .store
                .thread(&task.thread_id)
                .is_some_and(|thread| thread.last_run_id.is_some())
            || self
                .store
                .timeline(&task.thread_id)
                .is_some_and(|timeline| {
                    timeline.events.iter().any(|event| {
                        matches!(
                            event.payload,
                            ThreadEventPayload::MessageUser { .. }
                                | ThreadEventPayload::MessageAssistant { .. }
                        )
                    })
                })
    }

    pub(crate) fn retire_bot_topic_tools(&mut self, host: &HostId, bot: &BotId, thread: &ThreadId) {
        let active = self.bot_workbench.as_ref().is_some_and(|pane| {
            &pane.host_id == host && &pane.bot_id == bot && &pane.thread_id == thread
        });
        if active {
            self.bot_desktop_lease = None;
        }
        let pane = self.bot_workbench.as_mut().filter(|_| active).or_else(|| {
            self.bot_workbenches
                .get_mut(&(host.clone(), bot.clone(), thread.clone()))
        });
        if let Some(pane) = pane {
            let terminal_tabs: Vec<_> = pane
                .panel
                .tabs
                .iter()
                .filter(|tab| matches!(tab.kind, WorkbenchTabKind::Terminal(_)))
                .map(|tab| tab.id.clone())
                .collect();
            for id in terminal_tabs {
                pane.panel.close_tab(&id);
            }
            pane.panel
                .recently_closed
                .retain(|tab| !matches!(tab.kind, WorkbenchTabKind::Terminal(_)));
            pane.panel.files.editing_paths.clear();
        }
    }

    pub(crate) fn remove_bot_workbench_resources(&mut self, host: &HostId, bot: &BotId) {
        let active = self
            .bot_workbench
            .as_ref()
            .is_some_and(|pane| &pane.host_id == host && &pane.bot_id == bot);
        let mut roots = Vec::new();
        let mut dispose = |pane: &BotWorkbench| {
            roots.extend(pane.home_dir.clone());
            if pane.worktree_id.is_some() {
                roots.extend(pane.topic_dir.clone());
            }
        };
        if active {
            if let Some(pane) = self.bot_workbench.take() {
                dispose(&pane);
            }
            self.bot_desktop_lease = None;
        }
        self.bot_workbenches
            .retain(|(owner_host, owner_bot, _), pane| {
                if owner_host == host && owner_bot == bot {
                    dispose(pane);
                    false
                } else {
                    true
                }
            });
        for root in roots {
            self.local_html_previews.remove(&root);
        }
        self.selected_bot_topics
            .remove(&(host.clone(), bot.clone()));
        self.bots.open_topics.remove(&(host.clone(), bot.clone()));
        self.bots
            .pending_default_models
            .remove(&(host.clone(), bot.clone()));
        self.bots
            .topic_models
            .retain(|(h, b, _), _| h != host || b != bot);
    }

    pub(crate) fn park_bot_workbench(&mut self) -> bool {
        self.bot_desktop_lease = None;
        let Some(mut pane) = self.bot_workbench.take() else {
            return false;
        };
        let open = pane.panel.open;
        pane.panel.browser_pane.handle_focus_change(false);
        self.bot_workbenches.insert(
            (
                pane.host_id.clone(),
                pane.bot_id.clone(),
                pane.thread_id.clone(),
            ),
            pane,
        );
        open
    }

    pub(super) fn open_bot_workbench(&mut self) {
        if self.bot_workbench_target().is_some() {
            let panel = self.current_workbench_mut();
            if panel.tabs.is_empty() {
                panel.open_new_tab();
            } else {
                panel.open = true;
            }
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some((_, thread_id)) = self.active_bot_thread_id() else {
            return;
        };
        let key = (host_id.clone(), bot_id.clone(), thread_id.clone());
        if let Some(mut existing) = self.bot_workbenches.remove(&key) {
            if existing.panel.tabs.is_empty() {
                existing.panel.open_new_tab();
            } else {
                existing.panel.open = true;
            }
            existing.panel.preferred_width = self.bot_workbench_width;
            self.bot_workbench = Some(existing);
            self.clamp_panes_to_content_width();
            return;
        }

        let task = self.active_bot_worktree_task();
        let worktree_id = task.and_then(|task| task.worktree_id.clone());
        let local = self.local_host_id.as_ref() == Some(&host_id);
        let home_dir = (local && self.host_bridge.is_none())
            .then_some(self.local_profile_dir.as_ref())
            .flatten()
            .zip(self.selected_bot_summary())
            .and_then(|(profile, bot)| {
                pigcode_host::bots::home::BotHome::open_verified(profile, &bot.id, &bot.slug)
                    .ok()
                    .map(|home| home.root().to_path_buf())
            });
        let topic_dir = if local {
            self.store
                .bots()
                .tasks_for_bot(&host_id, &bot_id)
                .iter()
                .find(|task| task.thread_id == thread_id)
                .and_then(|task| {
                    let project_id = task.project_id.as_ref()?;
                    let prefer_worktree = task.worktree_id.as_ref();
                    if let Some(id) = prefer_worktree {
                        let worktrees = self.store.worktrees_for_project(project_id);
                        return worktrees
                            .iter()
                            .find(|tree| {
                                &tree.id == id
                                    && tree.status == pigcode_protocol::WorktreeStatus::Active
                            })
                            .map(|tree| PathBuf::from(tree.cwd.as_deref().unwrap_or(&tree.path)));
                    }
                    self.store
                        .project(project_id)
                        .and_then(|project| project.root_path.as_deref())
                        .map(PathBuf::from)
                })
        } else {
            None
        };
        let mut panel = WorkbenchState::empty_live();
        panel.open = true;
        panel.preferred_width = self.bot_workbench_width;
        panel.browser_pane.use_bot_profile(&bot_id, &thread_id);
        if let (Some(profile), Some(wake)) = (self.local_profile_dir.clone(), self.wake_cb.clone())
        {
            panel.browser_pane.attach_runtime_context(profile, wake);
        }
        if let Some(root) = &home_dir {
            panel.files = crate::workspace_fs::WorkspaceFilesState::from_root(root.clone());
        }
        if worktree_id.is_some() {
            panel.diff_scope = WorkbenchDiffScope::Workspace;
            for (id, kind, title) in [
                ("tab:diff", WorkbenchTabKind::Diff, "改动"),
                ("tab:checkpoints", WorkbenchTabKind::Checkpoints, "检查点"),
            ] {
                panel.tabs.push(WorkbenchTab {
                    id: id.into(),
                    kind,
                    title: title.into(),
                    badge: None,
                    closable: false,
                    preview: false,
                });
            }
            panel.select_tab("tab:diff");
        } else {
            panel.open_new_tab();
        }
        let inspect_git = self.live_mode && worktree_id.is_some();
        self.bot_workbench = Some(BotWorkbench {
            host_id: host_id.clone(),
            bot_id,
            thread_id: thread_id.clone(),
            worktree_id,
            home_dir,
            topic_dir,
            remote_home_label: None,
            home_entries: Vec::new(),
            topic_entries: Vec::new(),
            panel,
            diff_request_id: None,
            diff_error: None,
        });
        self.bots.clear_confirmations();
        self.close_all_bot_popovers();
        self.clamp_panes_to_content_width();
        if inspect_git {
            self.send_bridge(BridgeCommand::CheckpointList { host_id, thread_id });
            self.refresh_active_diff();
        }
        if self.host_bridge.is_some()
            && let Some(pane) = self.bot_workbench.as_ref()
        {
            self.send_bridge(BridgeCommand::BotWorkspaceGet {
                host_id: pane.host_id.clone(),
                params: pigcode_protocol::bots::BotWorkspaceParams {
                    bot_id: pane.bot_id.clone(),
                    thread_id: pane.thread_id.clone(),
                },
            });
        }
    }

    pub(crate) fn open_bot_workbench_tool(&mut self, kind: WorkbenchTabKind) {
        self.open_bot_workbench();
        if self.bot_workbench_target().is_none() {
            return;
        }
        let (id, title) = match kind {
            WorkbenchTabKind::BotTopics => ("tab:bot-topics", "话题"),
            WorkbenchTabKind::BotSettings => ("tab:bot-settings", "助手设置"),
            WorkbenchTabKind::BotComputer => ("tab:bot-computer", "电脑"),
            WorkbenchTabKind::Files => ("tab:files", "文件"),
            _ => return,
        };
        self.current_workbench_mut()
            .open_or_replace_new_tab(WorkbenchTab {
                id: id.into(),
                kind,
                title: title.into(),
                badge: None,
                closable: true,
                preview: false,
            });
    }

    pub(crate) fn toggle_bot_desktop_takeover(&mut self) {
        if self.bot_desktop_lease.take().is_some() {
            return;
        }
        let Some((host_id, thread_id)) = self.active_bot_thread_id() else {
            return;
        };
        if self.local_host_id.as_ref() != Some(&host_id) || self.is_active_bot_thread_archived() {
            return;
        }
        let Some(leases) = &self.desktop_leases else {
            self.show_toast("当前主机的电脑控制尚未就绪");
            return;
        };
        match leases.acquire("direct-host") {
            Ok(lease) => {
                self.bot_desktop_lease = Some(lease);
                if let Some(id) = self
                    .cua_pip
                    .visible_windows_for_thread(&thread_id.0)
                    .into_iter()
                    .find(|window| window.kind == crate::state::AutomationPreviewKind::ComputerUse)
                    .map(|window| window.id.clone())
                {
                    self.handle_cua_pip_action(
                        &thread_id.0,
                        &id,
                        crate::ui::cua_pip_overlay::CuaPipAction::FocusTargetApp,
                    );
                }
            }
            Err(_) => self.show_toast("主机正在完成电脑操作，请稍后接管"),
        }
    }

    pub(crate) fn submit_bot_topic_rename(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some((thread_id, edit)) = self.bot_topic_rename.as_ref() else {
            return;
        };
        let title = edit.text.trim().to_owned();
        if title.is_empty() {
            self.show_toast("请输入话题名称");
            return;
        }
        let params = pigcode_protocol::bots::BotTaskRenameParams {
            bot_id: bot_id.clone(),
            thread_id: thread_id.clone(),
            title,
        };
        self.bot_topic_rename = None;
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotTaskRename { host_id, params });
        } else if let Some(mut task) = self
            .store
            .bots()
            .tasks_for_bot(&host_id, &bot_id)
            .iter()
            .find(|task| task.thread_id == params.thread_id)
            .cloned()
        {
            task.title = params.title;
            self.store
                .bots_mut()
                .apply_event(&host_id, &HostEvent::BotTaskChanged { task });
        }
    }

    pub(crate) fn select_bot_workspace_root(&mut self, topic: bool) {
        if self.bot_workbench_target().is_none() {
            return;
        }
        let Some(pane) = &mut self.bot_workbench else {
            return;
        };
        let root = if topic {
            pane.topic_dir.as_ref()
        } else {
            pane.home_dir.as_ref()
        };
        let Some(root) = root.filter(|root| **root != pane.panel.files.root).cloned() else {
            return;
        };
        if pane.panel.files.drafts.values().any(|draft| draft.dirty) {
            self.show_toast("请先保存或舍弃当前目录中的文件修改");
            return;
        }
        pane.panel
            .tabs
            .retain(|tab| !matches!(tab.kind, WorkbenchTabKind::FilePreview(_)));
        let entries = if topic {
            pane.topic_entries.clone()
        } else {
            pane.home_entries.clone()
        };
        let mut files = crate::workspace_fs::WorkspaceFilesState::with_entries(root, entries);
        if let Some(wake) = self.wake_cb.clone() {
            files.attach_wake_cb(wake);
        }
        pane.panel.files = files;
        pane.panel.select_tab("tab:files");
    }

    /// Returns the currently active Bot's `(HostId, BotSummary)`.
    #[must_use]
    pub fn selected_bot_summary(&self) -> Option<&BotSummary> {
        let (hid, bid) = self.bots.selected_bot.as_ref()?;
        self.store.bots().bot(hid, bid)
    }

    /// Returns the currently active Bot's full `BotDetail` (if loaded).
    #[must_use]
    pub fn selected_bot_detail(&self) -> Option<&BotDetail> {
        let (hid, bid) = self.bots.selected_bot.as_ref()?;
        self.store.bots().bot_detail(hid, bid)
    }

    /// Returns `(HostId, ThreadId)` for the currently focused Bot conversation (Main or Side).
    #[must_use]
    pub fn active_bot_thread_id(&self) -> Option<(HostId, ThreadId)> {
        let (hid, bid) = self.bots.selected_bot.as_ref()?;
        if let Some(side_tid) = &self.bots.active_side_thread_id {
            return Some((hid.clone(), side_tid.clone()));
        }
        let home_tid = self.store.bots().bot(hid, bid)?.home_thread_id.clone()?;
        Some((hid.clone(), home_tid))
    }

    /// Returns `true` when the currently viewed Bot thread has an active Agent run.
    #[must_use]
    pub fn is_active_bot_thread_running(&self) -> bool {
        let Some((hid, tid)) = self.active_bot_thread_id() else {
            return false;
        };
        if self
            .store
            .timeline(&tid)
            .is_some_and(|tl| tl.active_run.is_some())
        {
            return true;
        }
        if let Some((_, bid)) = self.bots.selected_bot.as_ref()
            && self
                .store
                .bots()
                .tasks_for_bot(&hid, bid)
                .iter()
                .any(|task| task.thread_id == tid && task.state == BotTaskState::Running)
        {
            return true;
        }
        self.store
            .thread(&tid)
            .is_some_and(|th| matches!(th.status, ThreadStatus::Running | ThreadStatus::Queued))
    }

    /// Returns `true` when the currently viewed Bot side thread is archived (read-only until restored).
    #[must_use]
    pub fn is_active_bot_thread_archived(&self) -> bool {
        let Some((hid, bid)) = self.bots.selected_bot.as_ref() else {
            return false;
        };
        let Some(side_tid) = self.bots.active_side_thread_id.as_ref() else {
            return false;
        };
        self.store
            .bots()
            .tasks_for_bot(hid, bid)
            .iter()
            .any(|task| &task.thread_id == side_tid && task.state == BotTaskState::Archived)
    }

    /// Marks the selected Bot's welcome onboarding bubble as skipped (matches OpenBot's `- 已跳过`).
    pub fn dismiss_bot_welcome(&mut self) {
        if let Some(key) = self.bots.selected_bot.clone()
            && self.bots.welcome_dismissed_bots.insert(key)
        {
            self.persist_ui_prefs();
        }
    }

    /// Sends one of the welcome card's starter prompts immediately to the selected Bot.
    pub fn send_bot_starter_prompt(&mut self, prompt: String) {
        self.dismiss_bot_welcome();
        self.bots.chat_composer_edit.replace_text(&prompt);
        self.send_bot_chat_message();
    }

    /// Toggles an emoji reaction pill on a Bot chat message bubble.
    pub fn toggle_bot_reaction(&mut self, thread_id: ThreadId, msg_key: String, emoji: String) {
        let entry = self
            .bots
            .reactions
            .entry((thread_id.clone(), msg_key.clone()))
            .or_default();
        if let Some(pos) = entry.iter().position(|e| e == &emoji) {
            let _ = entry.remove(pos);
            if entry.is_empty() {
                self.bots.reactions.remove(&(thread_id, msg_key));
            }
        } else {
            entry.push(emoji);
        }
        self.bots.reaction_picker_key = None;
    }

    /// Pins or unpins a message in the active Bot thread (persisted per `(HostId, ThreadId)`).
    pub fn toggle_bot_pin_message(
        &mut self,
        host_id: HostId,
        thread_id: ThreadId,
        msg_key: String,
        author_name: String,
        preview: String,
    ) {
        let pin_key = (host_id, thread_id);
        let list = self
            .bots
            .pinned_messages
            .entry(pin_key.clone())
            .or_default();
        if let Some(pos) = list.iter().position(|p| p.message_key == msg_key) {
            let _ = list.remove(pos);
            if list.is_empty() {
                self.bots.pinned_messages.remove(&pin_key);
                self.bots.pinned_popover_open = false;
            }
            self.show_toast("已取消置顶消息");
        } else {
            list.push(BotPinnedMessage {
                message_key: msg_key,
                author_name,
                preview,
            });
            self.show_toast("已置顶消息");
        }
        self.bots.message_more_menu_key = None;
        self.persist_ui_prefs();
    }

    /// Jumps to (and highlights) a persisted pinned message inside `thread_id`, or degrades
    /// gracefully when the original message is archived or unavailable in the loaded timeline.
    pub fn jump_to_pinned_bot_message(&mut self, thread_id: ThreadId, msg_key: String) {
        self.bots.pinned_popover_open = false;
        let exists_in_timeline = self.store.timeline(&thread_id).is_some_and(|tl| {
            tl.projected_turns().iter().any(|turn| {
                format!("bot:{}", turn.key) == msg_key || format!("user:{}", turn.key) == msg_key
            })
        });
        if exists_in_timeline {
            self.bots.chat_stick_bottom = false;
            self.bots.highlighted_message_key = Some((thread_id, msg_key));
            self.show_toast("已定位到置顶消息");
        } else {
            self.bots.highlighted_message_key = None;
            self.show_toast("原消息不在当前已加载视图中（可能已归档或已被清理）");
        }
    }

    /// Attaches a quote-reply reference banner above the Bot chat composer.
    pub fn set_bot_reply_quote(
        &mut self,
        message_key: String,
        author_name: String,
        preview: String,
    ) {
        self.bots.reply_quote = Some(BotReplyQuote {
            message_key,
            author_name,
            preview,
        });
        self.bots.message_more_menu_key = None;
        self.bots.reaction_picker_key = None;
    }

    pub fn clear_bot_reply_quote(&mut self) {
        self.bots.reply_quote = None;
    }

    /// Toggles the OpenBot-style `N 个步骤 M 秒 ›` inline step list for a Bot turn.
    pub fn toggle_bot_turn_steps(&mut self, turn_key: String) {
        if !self.bots.expanded_step_turns.remove(&turn_key) {
            self.bots.expanded_step_turns.insert(turn_key);
        }
    }

    /// Marks the Bot identity form dirty and schedules OpenBot-style 450ms debounced auto-save.
    pub fn mark_bot_identity_dirty(&mut self) {
        self.bots.identity_dirty = true;
        self.bots.identity_dirty_since = Some(Instant::now());
        self.bots.identity_save_gen = self.bots.identity_save_gen.wrapping_add(1);
    }

    /// Persists the Bot's chat bubble tint color (`None` clears tint back to neutral).
    pub fn set_bot_chat_color(&mut self, hex: Option<String>) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let mut avatar = self
            .store
            .bots()
            .bot(&host_id, &bot_id)
            .map(|b| b.avatar.clone())
            .unwrap_or_default();
        avatar.chat_color_hex = hex;
        if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.summary.avatar = avatar.clone();
            self.store.bots_mut().set_bot_detail(&host_id, detail);
        } else if let Some(mut summary) = self.store.bots().bot(&host_id, &bot_id).cloned() {
            summary.avatar = avatar.clone();
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChanged {
                    bot: summary,
                    removed: false,
                },
            );
        }
        self.bots.chat_color_popover_open = false;
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.avatar = Some(avatar);
            self.send_bot_update(host_id, params, None);
        }
    }

    /// Attaches a Skill chip (`$skill`) to the Bot composer (isolated from Home composer).
    pub fn attach_bot_composer_skill(&mut self, skill: &SkillSummary) {
        if !self.bots.composer_skills.iter().any(|s| s.id == skill.id) {
            self.bots.composer_skills.push(SkillRef {
                id: skill.id.clone(),
                name: skill.name.clone(),
            });
        }
        self.bots.composer_skill_picker_open = false;
        self.bots.composer_add_menu_open = false;
        self.bots.composer_skill_search_edit.replace_text("");
    }

    pub fn remove_bot_composer_skill(&mut self, idx: usize) {
        if idx < self.bots.composer_skills.len() {
            let _ = self.bots.composer_skills.remove(idx);
        }
    }

    /// Toggles a default skill enabled for the selected Bot inside Drawer -> 技能.
    pub fn toggle_bot_enabled_skill(&mut self, skill_id: String) {
        let Some(key) = self.bots.selected_bot.clone() else {
            return;
        };
        let set = self.bots.enabled_skill_ids_by_bot.entry(key).or_default();
        if !set.remove(&skill_id) {
            set.insert(skill_id);
        }
    }

    /// Attaches picked local image files to the Bot composer preview strip.
    pub fn attach_bot_picked_file_handles(&mut self, handles: Vec<FileHandle>) -> usize {
        let mut added = 0usize;
        let max_read = (DESKTOP_MAX_IMAGE_BYTES + 1) as u64;
        for handle in handles {
            if self.bots.composer_images.len() >= pigcode_protocol::MAX_MESSAGE_ATTACHMENTS {
                self.show_toast("单条消息最多附加 6 张图片");
                break;
            }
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
            let bytes: Arc<[u8]> = Arc::from(buf);
            match crate::composer::validate_and_sniff_image(&bytes) {
                Ok((mime_type, width, height)) => {
                    let local_id = self.composer.next_image_id;
                    self.composer.next_image_id = self.composer.next_image_id.saturating_add(1);
                    let draft = crate::composer::ComposerImageDraft {
                        local_id,
                        file_name: if file_name.trim().is_empty() {
                            format!("image-{local_id}.png")
                        } else {
                            file_name
                        },
                        mime_type: mime_type.to_owned(),
                        size_bytes: bytes.len() as u64,
                        bytes,
                        width,
                        height,
                    };
                    let _ = self.cache_composer_image_handle(&draft);
                    self.bots.composer_images.push(draft);
                    added += 1;
                }
                Err(err) => {
                    self.show_toast(err);
                }
            }
        }
        self.bots.composer_add_menu_open = false;
        added
    }

    /// Attaches raw image bytes (e.g. from clipboard paste) into the Bot composer preview strip.
    pub fn attach_bot_image_bytes(&mut self, file_name: String, bytes: Arc<[u8]>) -> bool {
        if self.bots.composer_images.len() >= pigcode_protocol::MAX_MESSAGE_ATTACHMENTS {
            self.show_toast("单条消息最多附加 6 张图片");
            return false;
        }
        match crate::composer::validate_and_sniff_image(&bytes) {
            Ok((mime_type, width, height)) => {
                let local_id = self.composer.next_image_id;
                self.composer.next_image_id = self.composer.next_image_id.saturating_add(1);
                let draft = crate::composer::ComposerImageDraft {
                    local_id,
                    file_name: if file_name.trim().is_empty() {
                        format!("image-{local_id}.png")
                    } else {
                        file_name
                    },
                    mime_type: mime_type.to_owned(),
                    size_bytes: bytes.len() as u64,
                    bytes,
                    width,
                    height,
                };
                let _ = self.cache_composer_image_handle(&draft);
                self.bots.composer_images.push(draft);
                true
            }
            Err(err) => {
                self.show_toast(err);
                false
            }
        }
    }

    /// Reads local image file paths (bounded to `DESKTOP_MAX_IMAGE_BYTES + 1`) and attaches them
    /// to the Bot composer preview strip.
    pub fn attach_bot_image_files_from_paths(&mut self, paths: &[PathBuf]) -> usize {
        let mut added = 0usize;
        let max_read = (DESKTOP_MAX_IMAGE_BYTES + 1) as u64;
        for path in paths {
            if self.bots.composer_images.len() >= pigcode_protocol::MAX_MESSAGE_ATTACHMENTS {
                self.show_toast("单条消息最多附加 6 张图片");
                break;
            }
            let Ok(file) = std::fs::File::open(path) else {
                self.show_toast("无法读取粘贴的图片文件");
                continue;
            };
            let mut buf = Vec::new();
            if file.take(max_read).read_to_end(&mut buf).is_err() {
                self.show_toast("无法读取粘贴的图片文件");
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("pasted-image.png")
                .to_owned();
            if self.attach_bot_image_bytes(file_name, Arc::from(buf)) {
                added += 1;
            }
        }
        added
    }

    pub fn remove_bot_composer_image(&mut self, idx: usize) {
        if idx < self.bots.composer_images.len() {
            let _ = self.bots.composer_images.remove(idx);
        }
    }

    /// Resolves the active Bot thread's context window utilization for the composer ring indicator.
    #[must_use]
    pub fn active_bot_thread_context_usage(&self) -> Option<pigcode_protocol::ThreadContextUsage> {
        let (_, tid) = self.active_bot_thread_id()?;
        let usage = self.store.timeline(&tid)?.context_usage.clone()?;
        if usage.context_used_tokens == 0
            && usage.total_input_tokens == 0
            && usage.total_output_tokens == 0
        {
            return None;
        }
        Some(usage)
    }

    /// Triggers native context compaction on the active Bot thread WITHOUT hiding history or
    /// claiming to start a new conversation.
    pub fn compact_active_bot_thread(&mut self) {
        let Some((host_id, thread_id)) = self.active_bot_thread_id() else {
            return;
        };
        self.bots.composer_context_popover_open = false;
        if self.is_active_bot_thread_archived() {
            self.show_toast("已归档话题不可压缩上下文");
            return;
        }
        if self.is_active_bot_thread_running() {
            self.show_toast("请等待当前回合完成后再压缩上下文");
            return;
        }
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::ThreadCompact {
                host_id,
                thread_id,
                instructions: None,
            });
            self.show_toast("正在请求原生压缩当前上下文（保留全部历史消息）…");
        } else {
            self.show_toast("已模拟压缩当前对话上下文（保留历史记录）");
        }
    }

    /// Starts a genuinely clean new Main conversation topic for the selected Bot (`bot.topic.new`),
    /// archiving the previous non-empty main conversation so it stays revisit-able across restarts
    /// and Mobile devices while keeping SOUL, MEMORY.md, and Work Items intact.
    pub fn start_new_bot_topic(&mut self) {
        if self.bots.starting_new_topic {
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if let Some(home_tid) = self
            .store
            .bots()
            .bot(&host_id, &bot_id)
            .and_then(|b| b.home_thread_id.clone())
            && self
                .store
                .thread(&home_tid)
                .is_some_and(|th| matches!(th.status, pigcode_protocol::ThreadStatus::Running))
        {
            self.show_toast("当前主对话正在运行。请先停止或等待完成，再重开主对话。");
            return;
        }

        self.save_active_bot_thread_draft();
        self.bots.clear_history_modal_open = false;
        self.close_all_bot_popovers();

        if self.host_bridge.is_some() {
            self.bots.starting_new_topic = true;
            self.send_bridge(BridgeCommand::BotTopicNew {
                host_id,
                bot_id,
                title: None,
            });
        } else if let Some(mut bot) = self.store.bots().bot(&host_id, &bot_id).cloned() {
            let old_tid = bot.home_thread_id.clone();
            let old_has_events = old_tid
                .as_ref()
                .and_then(|tid| self.store.timeline(tid))
                .is_some_and(|tl| tl.latest_seq > 0);
            if !old_has_events {
                self.bots.active_side_thread_id = None;
                self.show_toast("当前已是全新的空白话题");
                return;
            }
            let new_tid = ThreadId(format!("th_bot_{}", uuid::Uuid::new_v4().simple()));
            let now = chrono::Utc::now().to_rfc3339();
            if let Some(prev_tid) = old_tid {
                let archived = BotTaskSummary {
                    thread_id: prev_tid,
                    bot_id: bot_id.clone(),
                    host_id: host_id.clone(),
                    title: format!("历史话题 · {}", chrono::Local::now().format("%m-%d %H:%M")),
                    state: BotTaskState::Archived,
                    hold_reason: None,
                    project_id: None,
                    worktree_id: None,
                    routine_id: None,
                    is_archived_topic: true,
                    has_conversation: Some(true),
                    unread: false,
                    updated_at: now.clone(),
                };
                self.store
                    .bots_mut()
                    .apply_event(&host_id, &HostEvent::BotTaskChanged { task: archived });
            }
            bot.home_thread_id = Some(new_tid.clone());
            bot.updated_at = now;
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChanged {
                    bot,
                    removed: false,
                },
            );
            self.bots.active_side_thread_id = None;
            self.load_bot_thread_draft(&(host_id, bot_id, new_tid));
            self.show_toast("主对话已重开，原对话已归档");
        }
    }

    /// Toggles an option for a Bot thread's pending `AskUserQuestion` card (isolated from Home).
    pub fn toggle_bot_question_option(
        &mut self,
        question_id: &str,
        label: &str,
        multi_select: bool,
    ) {
        let entry = self
            .bots
            .pending_question_selected
            .entry(question_id.to_owned())
            .or_default();
        if multi_select {
            if let Some(pos) = entry.iter().position(|item| item == label) {
                let _ = entry.remove(pos);
            } else {
                entry.push(label.to_owned());
            }
        } else if entry.len() == 1 && entry[0] == label {
            entry.clear();
        } else {
            entry.clear();
            entry.push(label.to_owned());
        }
    }

    /// Submits answers for a Bot thread's pending `AskUserQuestion` request via `BridgeCommand::AnswerQuestion`.
    pub fn submit_bot_pending_question(
        &mut self,
        host_id: HostId,
        request_id: RequestId,
        questions: Vec<QuestionItem>,
    ) {
        let answers: Vec<QuestionAnswer> = questions
            .iter()
            .map(|q| {
                let selected = self
                    .bots
                    .pending_question_selected
                    .get(&q.id)
                    .cloned()
                    .unwrap_or_default();
                let custom_text = self
                    .bots
                    .pending_question_custom
                    .get(&q.id)
                    .map(|e| e.text.trim().to_owned())
                    .filter(|s| !s.is_empty());
                QuestionAnswer {
                    question_id: q.id.clone(),
                    selected,
                    custom_text,
                }
            })
            .collect();
        let has_any = answers
            .iter()
            .any(|a| !a.selected.is_empty() || a.custom_text.is_some());
        if !has_any {
            self.show_toast("请选择选项或输入回复内容");
            return;
        }
        self.bots.pending_question_selected.clear();
        self.bots.pending_question_custom.clear();
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::AnswerQuestion {
                host_id,
                request_id,
                answers,
            });
            self.show_toast("已提交回答");
        } else if let Some((_, tid)) = self.active_bot_thread_id() {
            self.store
                .timeline_mut(&tid)
                .pending_requests
                .retain(|req| req.id != request_id);
            self.show_toast("已提交回答");
        }
    }

    pub fn bot_settings_open(&self) -> bool {
        self.nav == PrimaryNav::Bots
            && self.bots.selected_channel.is_none()
            && self.show_workbench()
            && self
                .current_workbench()
                .active_tab()
                .is_some_and(|tab| tab.kind == WorkbenchTabKind::BotSettings)
    }

    pub fn close_bot_settings(&mut self) {
        if self.bot_settings_open() {
            self.current_workbench_mut().close_tab("tab:bot-settings");
        }
        self.close_all_bot_popovers();
        self.bots.clear_confirmations();
    }

    pub fn open_bot_drawer_page(&mut self, page: BotDrawerPage) {
        self.open_bot_workbench_tool(WorkbenchTabKind::BotSettings);
        self.bots.drawer_page = page;
        self.bots.clear_confirmations();
        self.close_all_bot_popovers();

        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.host_bridge.is_none() {
            match page {
                BotDrawerPage::Soul => {
                    self.bots.soul_loaded_for = Some((host_id, bot_id));
                }
                BotDrawerPage::Memory => {
                    self.bots.memory_loaded_for = Some((host_id, bot_id));
                }
                _ => {}
            }
            return;
        }
        match page {
            BotDrawerPage::Soul => {
                if self.bots.soul_loaded_for.as_ref() != Some(&(host_id.clone(), bot_id.clone())) {
                    self.bots.soul_loading = true;
                    self.bots.soul_dirty = false;
                    self.bots.soul_load_gen = self.bots.soul_load_gen.wrapping_add(1).max(1);
                    let load_gen = self.bots.soul_load_gen;
                    self.send_bridge(BridgeCommand::BotSoulRead {
                        host_id,
                        bot_id,
                        load_gen,
                    });
                }
            }
            BotDrawerPage::Memory => {
                if self.bots.memory_loaded_for.as_ref() != Some(&(host_id.clone(), bot_id.clone()))
                {
                    self.bots.memory_loading = true;
                    self.bots.memory_dirty = false;
                    self.bots.memory_load_gen = self.bots.memory_load_gen.wrapping_add(1).max(1);
                    let load_gen = self.bots.memory_load_gen;
                    self.send_bridge(BridgeCommand::BotMemoryRead {
                        host_id: host_id.clone(),
                        bot_id: bot_id.clone(),
                        load_gen,
                    });
                }
                self.send_bridge(BridgeCommand::BotLearningList {
                    host_id,
                    bot_id,
                    include_decided: false,
                    silent: false,
                });
            }
            BotDrawerPage::Skills => {
                self.ensure_host_skills_loaded(&host_id);
                self.send_bridge(BridgeCommand::BotLearningList {
                    host_id: host_id.clone(),
                    bot_id: bot_id.clone(),
                    include_decided: false,
                    silent: false,
                });
                self.send_bridge(BridgeCommand::BotSkillList { host_id, bot_id });
            }
            BotDrawerPage::Connectors => {
                self.send_bridge(BridgeCommand::BotConnectorList {
                    host_id: host_id.clone(),
                    bot_id: bot_id.clone(),
                });
                self.send_bridge(BridgeCommand::BotConnectorEvents {
                    host_id: host_id.clone(),
                    bot_id: bot_id.clone(),
                });
                self.send_bridge(BridgeCommand::BotConnectorPairingList {
                    host_id,
                    bot_id: Some(bot_id),
                    connector_id: None,
                });
            }
            BotDrawerPage::Routines => {
                self.send_bridge(BridgeCommand::BotRoutineList { host_id, bot_id });
            }
            BotDrawerPage::Items => {
                self.request_bot_item_list(
                    host_id,
                    BotItemListParams {
                        bot_id: Some(bot_id),
                        only_needs_you: false,
                        include_closed: true,
                    },
                );
            }
            BotDrawerPage::Root
            | BotDrawerPage::BackupModels
            | BotDrawerPage::Permissions
            | BotDrawerPage::Policies
            | BotDrawerPage::Advanced => {}
        }
    }

    /// Handles a user click on a `权限等级` choice (`工作区 | 询问 | 完全`).
    /// Widening transitions open a confirmation dialog WITHOUT sending `bot.update` until
    /// confirmed; strict narrowing applies immediately!
    pub fn request_bot_permission_level(&mut self, target: BotPermissionLevel) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(bot) = self.store.bots().bot(&host_id, &bot_id).cloned() else {
            return;
        };
        if bot.permission_level == target {
            return;
        }
        if requires_permission_widening_confirm(bot.permission_level, target) {
            self.close_all_bot_popovers();
            self.bots.permission_confirm = Some(BotPermissionConfirm {
                host_id,
                bot_id,
                bot_name: bot.name,
                kind: BotPolicyConfirmKind::PermissionLevel {
                    from: bot.permission_level,
                    to: target,
                },
            });
            return;
        }
        self.apply_bot_permission_level(host_id, bot_id, target);
    }

    /// Requests changing `external_action_policy`; widening `Ask -> Auto` requires confirmation
    /// (P1 #23) so external irreversible actions are never accidentally unlocked.
    pub fn request_bot_external_action_policy(&mut self, target: BotExternalActionPolicy) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let current = self
            .selected_bot_detail()
            .map_or(BotExternalActionPolicy::Ask, |d| d.external_action_policy);
        if current == target {
            return;
        }
        if target == BotExternalActionPolicy::Auto {
            let bot_name = self
                .store
                .bots()
                .bot(&host_id, &bot_id)
                .map(|b| b.name.clone())
                .unwrap_or_else(|| bot_id.0.clone());
            self.close_all_bot_popovers();
            self.bots.permission_confirm = Some(BotPermissionConfirm {
                host_id,
                bot_id,
                bot_name,
                kind: BotPolicyConfirmKind::ExternalActionAuto,
            });
            return;
        }
        self.update_bot_policy_patch(|params, det| {
            params.external_action_policy = Some(target);
            det.external_action_policy = target;
        });
    }

    /// Requests changing `unattended_policy`; widening to `Auto` requires confirmation (P1 #23)
    /// so background routines/connectors cannot silently bypass approval cards.
    pub fn request_bot_unattended_policy(&mut self, target: BotUnattendedPolicy) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let current = self
            .selected_bot_detail()
            .map_or(BotUnattendedPolicy::ParkNeedsYou, |d| d.unattended_policy);
        if current == target {
            return;
        }
        if target == BotUnattendedPolicy::Auto {
            let bot_name = self
                .store
                .bots()
                .bot(&host_id, &bot_id)
                .map(|b| b.name.clone())
                .unwrap_or_else(|| bot_id.0.clone());
            self.close_all_bot_popovers();
            self.bots.permission_confirm = Some(BotPermissionConfirm {
                host_id,
                bot_id,
                bot_name,
                kind: BotPolicyConfirmKind::UnattendedAuto,
            });
            return;
        }
        self.update_bot_policy_patch(|params, det| {
            params.unattended_policy = Some(target);
            det.unattended_policy = target;
        });
    }

    /// Confirms and dispatches a pending permission/policy-widening change.
    pub fn confirm_bot_permission_widening(&mut self) {
        let Some(confirm) = self.bots.permission_confirm.take() else {
            return;
        };
        match confirm.kind {
            BotPolicyConfirmKind::PermissionLevel { to, .. } => {
                self.apply_bot_permission_level(confirm.host_id, confirm.bot_id, to);
            }
            BotPolicyConfirmKind::ExternalActionAuto => {
                if self.host_bridge.is_some() {
                    let mut params = empty_bot_update(confirm.bot_id);
                    params.external_action_policy = Some(BotExternalActionPolicy::Auto);
                    self.send_bot_update(confirm.host_id, params, None);
                } else if let Some(mut det) = self
                    .store
                    .bots()
                    .bot_detail(&confirm.host_id, &confirm.bot_id)
                    .cloned()
                {
                    det.external_action_policy = BotExternalActionPolicy::Auto;
                    self.store.bots_mut().set_bot_detail(&confirm.host_id, det);
                    self.show_toast("已开启外部动作自动放行");
                }
            }
            BotPolicyConfirmKind::UnattendedAuto => {
                if self.host_bridge.is_some() {
                    let mut params = empty_bot_update(confirm.bot_id);
                    params.unattended_policy = Some(BotUnattendedPolicy::Auto);
                    self.send_bot_update(confirm.host_id, params, None);
                } else if let Some(mut det) = self
                    .store
                    .bots()
                    .bot_detail(&confirm.host_id, &confirm.bot_id)
                    .cloned()
                {
                    det.unattended_policy = BotUnattendedPolicy::Auto;
                    self.store.bots_mut().set_bot_detail(&confirm.host_id, det);
                    self.show_toast("已开启无人值守自动放行");
                }
            }
        }
    }

    /// Cancels a pending permission-widening confirmation dialog.
    pub fn cancel_bot_permission_widening(&mut self) {
        self.bots.permission_confirm = None;
    }

    fn apply_bot_permission_level(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        target: BotPermissionLevel,
    ) {
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.permission_level = Some(target);
            self.send_bot_update(host_id, params, None);
        } else if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.summary.permission_level = target;
            self.store.bots_mut().set_bot_detail(&host_id, detail);
            self.show_toast("已更新 Bot 权限等级");
        } else if let Some(mut summary) = self.store.bots().bot(&host_id, &bot_id).cloned() {
            summary.permission_level = target;
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChanged {
                    bot: summary,
                    removed: false,
                },
            );
            self.show_toast("已更新 Bot 权限等级");
        }
    }

    /// Saves edits made to the selected Bot's name, title, and description.
    pub fn save_bot_identity(&mut self) {
        if self.bots.identity_saving {
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let name = self.bots.name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.show_toast("Bot 名称不能为空");
            return;
        }
        let title = self.bots.title_edit.text.trim().to_owned();
        let description = self.bots.desc_edit.text.trim().to_owned();

        if self.host_bridge.is_some() {
            let save_gen = self.bots.identity_save_gen;
            self.bots.identity_saving = true;
            self.bots.identity_saving_gen = Some(save_gen);
            self.bots.identity_dirty_since = None;
            let mut params = empty_bot_update(bot_id);
            params.name = Some(name);
            params.title = Some(title);
            params.description = Some(description);
            self.send_bot_update(host_id, params, Some(save_gen));
        } else if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.summary.name = name;
            detail.summary.title = title;
            detail.summary.description = description;
            self.store.bots_mut().set_bot_detail(&host_id, detail);
            self.bots.identity_dirty = false;
            self.bots.identity_dirty_since = None;
            self.show_toast("已保存 Bot 资料");
        }
    }

    /// Updates the selected Bot's avatar accent hex color.
    pub fn set_bot_avatar_color(&mut self, hex: String) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let mut avatar = self
            .store
            .bots()
            .bot(&host_id, &bot_id)
            .map(|b| b.avatar.clone())
            .unwrap_or_default();
        avatar.accent_hex = Some(hex);
        if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.summary.avatar = avatar.clone();
            self.store.bots_mut().set_bot_detail(&host_id, detail);
        } else if let Some(mut summary) = self.store.bots().bot(&host_id, &bot_id).cloned() {
            summary.avatar = avatar.clone();
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChanged {
                    bot: summary,
                    removed: false,
                },
            );
        }
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.avatar = Some(avatar);
            self.send_bot_update(host_id, params, None);
        }
    }

    /// Updates the selected Bot's avatar emoji/glyph preset (`None` restores the default robot icon).
    pub fn set_bot_avatar_emoji(&mut self, emoji: Option<String>) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let mut avatar = self
            .store
            .bots()
            .bot(&host_id, &bot_id)
            .map(|b| b.avatar.clone())
            .unwrap_or_default();
        avatar.emoji = emoji;
        avatar.glyph = None;
        if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.summary.avatar = avatar.clone();
            self.store.bots_mut().set_bot_detail(&host_id, detail);
        } else if let Some(mut summary) = self.store.bots().bot(&host_id, &bot_id).cloned() {
            summary.avatar = avatar.clone();
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChanged {
                    bot: summary,
                    removed: false,
                },
            );
        }
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.avatar = Some(avatar);
            self.send_bot_update(host_id, params, None);
        }
    }

    /// Toggles the selected Bot's `paused` state.
    pub fn toggle_bot_paused(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let current = self
            .store
            .bots()
            .bot(&host_id, &bot_id)
            .is_some_and(|b| b.paused);
        let next = !current;
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.paused = Some(next);
            self.send_bot_update(host_id, params, None);
        } else if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.summary.paused = next;
            self.store.bots_mut().set_bot_detail(&host_id, detail);
        }
    }

    pub(crate) fn bot_default_model(
        &self,
        host: &HostId,
        bot: &BotId,
    ) -> Option<crate::bots_types::BotChatModel> {
        if let Some((_, selection)) = self
            .bots
            .pending_default_models
            .get(&(host.clone(), bot.clone()))
        {
            return Some(selection.clone());
        }
        let summary = self.store.bots().bot(host, bot)?;
        let instance_id = summary
            .default_instance_id
            .clone()
            .or_else(|| {
                self.store
                    .host_slot(host)
                    .and_then(|slot| {
                        slot.agents
                            .iter()
                            .find(|agent| agent.id == summary.default_agent_id)
                            .or_else(|| {
                                slot.agents
                                    .iter()
                                    .find(|agent| agent.agent_id == summary.default_agent_id)
                            })
                    })
                    .map(|agent| agent.id.clone())
            })
            .unwrap_or_else(|| summary.default_agent_id.clone());
        Some(crate::bots_types::BotChatModel {
            instance_id,
            model_id: summary.default_model_id.clone(),
            effort: self
                .store
                .bots()
                .bot_detail(host, bot)
                .and_then(|detail| detail.default_effort.clone()),
        })
    }

    pub(crate) fn bot_chat_model(
        &self,
        key: &(HostId, BotId, ThreadId),
    ) -> Option<crate::bots_types::BotChatModel> {
        self.bots
            .topic_models
            .get(key)
            .cloned()
            .or_else(|| self.bot_default_model(&key.0, &key.1))
    }

    /// Updates the selected Bot's primary Agent/Instance/Model.
    pub fn set_bot_primary_model(
        &mut self,
        agent_id: String,
        instance_id: Option<String>,
        model_id: Option<String>,
    ) {
        let Some((host, bot)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.bot_default_model(&host, &bot).is_some_and(|current| {
            current.instance_id == instance_id.as_deref().unwrap_or(&agent_id)
                && current.model_id == model_id
        }) {
            return;
        }
        if let Some(mut detail) = self.selected_bot_detail().cloned() {
            detail.summary.default_agent_id.clone_from(&agent_id);
            detail.summary.default_instance_id.clone_from(&instance_id);
            detail.summary.default_model_id.clone_from(&model_id);
            detail.default_effort = None;
            self.store.bots_mut().set_bot_detail(&host, detail);
        }
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot);
            params.default_agent_id = Some(agent_id);
            params.default_instance_id = Some(instance_id);
            params.default_model_id = Some(model_id);
            params.default_effort = Some(None);
            self.send_bot_update(host, params, None);
        }
    }

    pub fn add_bot_backup_model(&mut self, backup: BotBackupModel) {
        self.bots.backup_model_menu_open = false;
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() else {
            self.show_toast("正在加载 Bot 详情，请稍候…");
            return;
        };
        if detail.backup_models.iter().any(|b| {
            b.agent_id == backup.agent_id
                && b.instance_id == backup.instance_id
                && b.model_id == backup.model_id
        }) {
            return;
        }
        detail.backup_models.push(backup);
        let backups = detail.backup_models.clone();
        self.store.bots_mut().set_bot_detail(&host_id, detail);
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.backup_models = Some(backups);
            self.send_bot_update(host_id, params, None);
        }
    }

    pub fn remove_bot_backup_model(&mut self, index: usize) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() else {
            self.show_toast("正在加载 Bot 详情，请稍候…");
            return;
        };
        if index >= detail.backup_models.len() {
            return;
        }
        let _ = detail.backup_models.remove(index);
        let backups = detail.backup_models.clone();
        self.store.bots_mut().set_bot_detail(&host_id, detail);
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.backup_models = Some(backups);
            self.send_bot_update(host_id, params, None);
        }
    }

    pub fn set_bot_memory_mode(&mut self, mode: BotMemoryMode) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.memory_mode = Some(mode);
            self.send_bot_update(host_id, params, None);
        } else if let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() {
            detail.memory_mode = mode;
            self.store.bots_mut().set_bot_detail(&host_id, detail);
        }
    }

    pub fn save_bot_soul(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.bots.soul_loading
            || self.bots.soul_saving
            || self.bots.soul_loaded_for.as_ref() != Some(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        let content = self.bots.soul_edit.text.clone();
        if self.host_bridge.is_some() {
            self.bots.soul_load_gen = self.bots.soul_load_gen.wrapping_add(1).max(1);
            self.bots.soul_save_gen = self.bots.soul_save_gen.wrapping_add(1).max(1);
            let save_gen = self.bots.soul_save_gen;
            self.bots.soul_saving = true;
            self.bots.soul_saving_gen = Some(save_gen);
            self.bots.soul_saved_content = Some(content.clone());
            self.send_bridge(BridgeCommand::BotSoulWrite {
                host_id,
                bot_id,
                content,
                save_gen,
            });
        } else {
            self.bots.soul_dirty = false;
            self.bots.soul_saving_gen = None;
            self.bots.soul_saved_content = None;
            self.show_toast("已保存 SOUL.md 指令");
        }
    }

    pub fn save_bot_memory(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.bots.memory_loading
            || self.bots.memory_saving
            || self.bots.memory_loaded_for.as_ref() != Some(&(host_id.clone(), bot_id.clone()))
        {
            return;
        }
        let content = self.bots.memory_edit.text.clone();
        if self.host_bridge.is_some() {
            self.bots.memory_load_gen = self.bots.memory_load_gen.wrapping_add(1).max(1);
            self.bots.memory_save_gen = self.bots.memory_save_gen.wrapping_add(1).max(1);
            let save_gen = self.bots.memory_save_gen;
            self.bots.memory_saving = true;
            self.bots.memory_saving_gen = Some(save_gen);
            self.bots.memory_saved_content = Some(content.clone());
            self.send_bridge(BridgeCommand::BotMemoryWrite {
                host_id,
                bot_id,
                content,
                save_gen,
            });
        } else {
            self.bots.memory_dirty = false;
            self.bots.memory_saving_gen = None;
            self.bots.memory_saved_content = None;
            self.show_toast("已保存 MEMORY.md 记忆");
        }
    }

    pub fn toggle_bot_linked_project(&mut self, project_id: ProjectId) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() else {
            self.show_toast("正在加载 Bot 详情，请稍候…");
            return;
        };
        if let Some(pos) = detail
            .linked_project_ids
            .iter()
            .position(|id| id == &project_id)
        {
            let _ = detail.linked_project_ids.remove(pos);
        } else {
            detail.linked_project_ids.push(project_id);
        }
        let linked = detail.linked_project_ids.clone();
        self.store.bots_mut().set_bot_detail(&host_id, detail);
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.linked_project_ids = Some(linked);
            self.send_bot_update(host_id, params, None);
        }
    }

    pub fn add_bot_excluded_folder(&mut self) {
        let folder = self.bots.excluded_folder_edit.text.trim().to_owned();
        if folder.is_empty() {
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() else {
            self.show_toast("正在加载 Bot 详情，请稍候…");
            return;
        };
        if !detail.excluded_folders.iter().any(|f| f == &folder) {
            detail.excluded_folders.push(folder);
        }
        let folders = detail.excluded_folders.clone();
        self.bots.excluded_folder_edit.replace_text("");
        self.store.bots_mut().set_bot_detail(&host_id, detail);
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.excluded_folders = Some(folders);
            self.send_bot_update(host_id, params, None);
        }
    }

    pub fn remove_bot_excluded_folder(&mut self, index: usize) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() else {
            self.show_toast("正在加载 Bot 详情，请稍候…");
            return;
        };
        if index >= detail.excluded_folders.len() {
            return;
        }
        let _ = detail.excluded_folders.remove(index);
        let folders = detail.excluded_folders.clone();
        self.store.bots_mut().set_bot_detail(&host_id, detail);
        if self.host_bridge.is_some() {
            let mut params = empty_bot_update(bot_id);
            params.excluded_folders = Some(folders);
            self.send_bot_update(host_id, params, None);
        }
    }

    pub fn update_bot_policy_patch(
        &mut self,
        mutator: impl FnOnce(&mut BotUpdateParams, &mut BotDetail),
    ) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(mut detail) = self.store.bots().bot_detail(&host_id, &bot_id).cloned() else {
            self.show_toast("正在加载 Bot 详情，请稍候…");
            return;
        };
        let mut params = empty_bot_update(bot_id);
        mutator(&mut params, &mut detail);
        self.store.bots_mut().set_bot_detail(&host_id, detail);
        if self.host_bridge.is_some() {
            self.send_bot_update(host_id, params, None);
        }
    }

    pub fn open_create_bot_modal(&mut self) {
        self.close_all_bot_popovers();
        self.bots.clear_confirmations();
        self.bots.create_draft_gen = self.bots.create_draft_gen.wrapping_add(1);
        let host_id = self
            .local_host_id
            .as_ref()
            .map(|h| h.0.clone())
            .or_else(|| self.hosts.first().map(|h| h.id.clone()))
            .unwrap_or_else(|| self.selected_host_id.clone());
        self.bots.create_draft = BotCreateDraft {
            open: true,
            host_id,
            ..BotCreateDraft::default()
        };
    }

    pub(crate) fn bot_create_target_host(&self) -> HostId {
        let draft_host = &self.bots.create_draft.host_id;
        if draft_host.is_empty() {
            self.local_host_id
                .clone()
                .unwrap_or_else(|| HostId(self.selected_host_id.clone()))
        } else {
            HostId(draft_host.clone())
        }
    }

    pub(crate) fn bot_create_agent_options(&self) -> &[AgentInstanceOption] {
        self.store
            .host_slot(&self.bot_create_target_host())
            .map_or(&[][..], |slot| slot.agents.as_slice())
    }

    pub(crate) fn bot_create_selected_agent(&self) -> Option<&AgentInstanceOption> {
        let mut enabled = self
            .bot_create_agent_options()
            .iter()
            .filter(|agent| agent.enabled);
        if let Some(id) = &self.bots.create_draft.instance_id {
            enabled.find(|agent| &agent.id == id)
        } else {
            let selected_host = self.bot_create_target_host();
            let preferred = self
                .store
                .host_slot(&selected_host)
                .and_then(|slot| slot.default_instance_id.as_deref());
            let ready = |agent: &&AgentInstanceOption| {
                BotCreateAgentStatus::from_instance(agent).can_create()
            };
            enabled
                .clone()
                .filter(ready)
                .find(|agent| preferred == Some(agent.id.as_str()))
                .or_else(|| enabled.find(ready))
        }
    }

    pub(crate) fn bot_create_model_id(&self, agent: &AgentInstanceOption) -> Option<String> {
        let visible = |id: &str| {
            !id.eq_ignore_ascii_case("default")
                && !agent.hidden_models.iter().any(|item| item == id)
                && agent.models.iter().any(|model| model.id == id)
        };
        self.bots
            .create_draft
            .model_id
            .as_deref()
            .filter(|id| visible(id))
            .or_else(|| agent.default_model_id.as_deref().filter(|id| visible(id)))
            .or_else(|| {
                agent
                    .models
                    .iter()
                    .find(|model| visible(&model.id))
                    .map(|model| model.id.as_str())
            })
            .map(str::to_owned)
    }

    pub fn submit_create_bot(&mut self) {
        if self.bots.create_draft.submitting {
            return;
        }
        let name = self.bots.create_draft.name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.bots.create_draft.error = Some("请输入 Bot 名称".into());
            return;
        }
        let Some(agent) = self.bot_create_selected_agent() else {
            self.bots.create_draft.error = Some("请选择当前主机可用的 Agent".into());
            return;
        };
        let status = BotCreateAgentStatus::from_instance(agent);
        if !status.can_create() {
            self.bots.create_draft.error = Some(format!(
                "「{}」{}，请更换 Agent 或前往 Agent 设置",
                agent.display_name,
                status.label(),
            ));
            return;
        }
        let host_id = self.bot_create_target_host();
        let params = BotCreateParams {
            request_id: Some(self.bots.create_draft.request_id.to_string()),
            name: name.clone(),
            slug: None,
            title: String::new(),
            description: self.bots.create_draft.desc_edit.text.trim().to_owned(),
            avatar: BotAvatarConfig {
                accent_hex: Some(self.bots.create_draft.avatar_hex.clone()),
                emoji: self.bots.create_draft.avatar_emoji.clone(),
                glyph: None,
                chat_color_hex: None,
            },
            default_agent_id: agent.agent_id.clone(),
            default_instance_id: Some(agent.id.clone()),
            default_model_id: self.bot_create_model_id(agent),
            default_effort: self.bots.create_draft.effort.clone(),
            permission_level: pigcode_protocol::BotPermissionLevel::Workspace,
            linked_project_ids: Vec::new(),
        };
        if self.host_bridge.is_some() {
            self.bots.create_draft.submitting = true;
            self.bots.create_draft.error = None;
            let draft_submit_gen = self.bots.create_draft_gen;
            self.send_bridge(BridgeCommand::BotCreate {
                host_id,
                params: Box::new(params),
                draft_submit_gen,
            });
        } else {
            let bot_id = BotId(format!("bot_{}", uuid::Uuid::new_v4().simple()));
            let home_tid = ThreadId(format!("th_home_{}", bot_id.0));
            let now = chrono::Utc::now().to_rfc3339();
            let detail = BotDetail {
                summary: BotSummary {
                    id: bot_id.clone(),
                    host_id: host_id.clone(),
                    slug: name.to_ascii_lowercase().replace(' ', "-"),
                    name: name.clone(),
                    title: params.title,
                    description: params.description,
                    avatar: params.avatar,
                    default_agent_id: params.default_agent_id,
                    default_instance_id: params.default_instance_id,
                    default_model_id: params.default_model_id,
                    home_thread_id: Some(home_tid),
                    permission_level: params.permission_level,
                    paused: false,
                    needs_you_count: 0,
                    active_task_count: 0,
                    main_unread: false,
                    side_unread_dot: false,
                    last_preview: Some("随时可以给我发消息，想做什么都行。".into()),
                    updated_at: now.clone(),
                },
                default_effort: params.default_effort,
                backup_models: Vec::new(),
                linked_project_ids: params.linked_project_ids,
                excluded_folders: Vec::new(),
                external_action_policy: BotExternalActionPolicy::Ask,
                unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
                code_task_worktree_mode: BotCodeWorktreeMode::Auto,
                max_concurrent_tasks: 4,
                memory_mode: BotMemoryMode::Auto,
                tool_grants: None,
                notify_policy: BotNotifyPolicy::default(),
                created_at: now,
            };
            self.store.bots_mut().set_bot_detail(&host_id, detail);
            self.bots.create_draft = BotCreateDraft::default();
            self.select_bot(host_id, bot_id);
            self.show_toast(format!("已创建 Bot「{name}」"));
        }
    }

    /// Returns whether `project_id` on `host_id` is a valid Git repository that supports isolated
    /// Git Worktree execution for Bot side threads (`None` = BotHome always returns `false`).
    #[must_use]
    pub fn side_task_project_supports_worktree(
        &self,
        host_id: &HostId,
        project_id: Option<&ProjectId>,
    ) -> bool {
        let Some(pid) = project_id else {
            return false;
        };
        if let Some(proj) = self
            .projects
            .iter()
            .find(|p| p.host_id == host_id.0 && p.id == pid.0)
        {
            return proj.is_git;
        }
        self.store
            .project(pid)
            .and_then(|p| p.is_git)
            .unwrap_or(false)
    }

    /// Updates the target project inside the side-task creation modal and synchronizes
    /// `use_worktree` so BotHome and non-Git directories never send an invalid worktree request.
    pub fn set_side_task_project(&mut self, project_id: Option<ProjectId>) {
        self.bots.side_task_draft.project_id = project_id.clone();
        self.bots.side_task_draft.error = None;
        let Some((host_id, _)) = self.bots.selected_bot.clone() else {
            self.bots.side_task_draft.use_worktree = false;
            return;
        };
        let supports_wt = self.side_task_project_supports_worktree(&host_id, project_id.as_ref());
        if !supports_wt {
            self.bots.side_task_draft.use_worktree = false;
        } else {
            let auto_wt = self
                .selected_bot_detail()
                .is_none_or(|d| d.code_task_worktree_mode == BotCodeWorktreeMode::Auto);
            self.bots.side_task_draft.use_worktree = auto_wt;
        }
    }

    pub fn open_create_side_task_modal(&mut self) {
        self.close_all_bot_popovers();
        self.bots.clear_confirmations();
        self.bots.side_task_draft_gen = self.bots.side_task_draft_gen.wrapping_add(1);
        let mut draft = BotSideTaskDraft {
            open: true,
            ..BotSideTaskDraft::default()
        };
        if let Some(detail) = self.selected_bot_detail() {
            let host_id = detail.summary.host_id.clone();
            let auto_wt = detail.code_task_worktree_mode == BotCodeWorktreeMode::Auto;
            draft.project_id = detail
                .linked_project_ids
                .iter()
                .find(|pid| {
                    self.store.project_host(pid) == Some(&host_id)
                        && self
                            .store
                            .project(pid)
                            .is_some_and(|p| p.archived_at.is_none())
                })
                .cloned();
            let supports_wt =
                self.side_task_project_supports_worktree(&host_id, draft.project_id.as_ref());
            draft.use_worktree = supports_wt && auto_wt;
        } else {
            draft.use_worktree = false;
        }
        self.bots.side_task_draft = draft;
    }

    pub fn submit_create_side_task(&mut self) {
        if self.bots.side_task_draft.submitting {
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let title = self.bots.side_task_draft.title_edit.text.trim().to_owned();
        let prompt = self.bots.side_task_draft.prompt_edit.text.trim().to_owned();
        if title.is_empty() || prompt.is_empty() {
            self.bots.side_task_draft.error = Some("请填写任务标题与指令".into());
            return;
        }
        let project_id = self.bots.side_task_draft.project_id.clone();
        let supports_wt = self.side_task_project_supports_worktree(&host_id, project_id.as_ref());
        let effective_use_worktree = supports_wt.then_some(self.bots.side_task_draft.use_worktree);
        if !supports_wt {
            self.bots.side_task_draft.use_worktree = false;
        }
        let params = BotTaskCreateParams {
            bot_id: bot_id.clone(),
            title: title.clone(),
            prompt: prompt.clone(),
            project_id,
            use_worktree: effective_use_worktree,
        };
        self.submit_bot_topic(host_id, params);
    }

    pub fn open_blank_bot_topic(&mut self) {
        if self.bots.side_task_draft.submitting {
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        self.close_all_bot_popovers();
        self.bots.dismiss_side_task_modal();
        self.submit_bot_topic(
            host_id,
            BotTaskCreateParams {
                bot_id,
                title: "新话题".into(),
                prompt: String::new(),
                project_id: None,
                use_worktree: None,
            },
        );
    }

    fn submit_bot_topic(&mut self, host_id: HostId, params: BotTaskCreateParams) {
        if self.host_bridge.is_some() {
            self.bots.side_task_draft.submitting = true;
            self.bots.side_task_draft.error = None;
            let draft_submit_gen = self.bots.side_task_draft_gen;
            self.send_bridge(BridgeCommand::BotTaskCreate {
                host_id,
                params,
                draft_submit_gen,
            });
        } else {
            let tid = ThreadId(format!("th_side_{}", uuid::Uuid::new_v4().simple()));
            let task = BotTaskSummary {
                thread_id: tid.clone(),
                bot_id: params.bot_id,
                host_id: host_id.clone(),
                title: params.title,
                state: if params.prompt.is_empty() {
                    BotTaskState::Idle
                } else {
                    BotTaskState::Running
                },
                hold_reason: None,
                project_id: params.project_id,
                worktree_id: (params.use_worktree == Some(true))
                    .then(|| WorktreeId(format!("wt_{}", uuid::Uuid::new_v4().simple()))),
                routine_id: None,
                is_archived_topic: false,
                has_conversation: Some(!params.prompt.is_empty()),
                unread: false,
                updated_at: chrono::Utc::now().to_rfc3339(),
            };
            self.store
                .bots_mut()
                .apply_event(&host_id, &HostEvent::BotTaskChanged { task });
            self.bots.side_task_draft = BotSideTaskDraft::default();
            self.select_bot_thread(Some(tid));
        }
    }

    pub fn archive_bot_side_task(&mut self, thread_id: ThreadId, archived: bool) {
        self.close_all_bot_popovers();
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotTaskArchive {
                host_id,
                params: BotTaskArchiveParams {
                    bot_id,
                    thread_id,
                    archived,
                },
            });
        } else if let Some(mut task) = self
            .store
            .bots()
            .tasks_for_bot(&host_id, &bot_id)
            .iter()
            .find(|t| t.thread_id == thread_id)
            .cloned()
        {
            task.state = if archived {
                BotTaskState::Archived
            } else {
                BotTaskState::Idle
            };
            if archived {
                self.retire_bot_topic_tools(&host_id, &bot_id, &thread_id);
            }
            self.store
                .bots_mut()
                .apply_event(&host_id, &HostEvent::BotTaskChanged { task });
            if archived && self.bots.active_side_thread_id.as_ref() == Some(&thread_id) {
                self.select_bot_thread(None);
            }
        }
    }

    pub fn answer_bot_item(
        &mut self,
        host_id: HostId,
        item_id: BotItemId,
        expected_version: u64,
        selected_option_index: Option<u32>,
        text: Option<String>,
    ) {
        let clean_text = text.and_then(|s| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        if selected_option_index.is_none() && clean_text.is_none() {
            self.show_toast("请选择选项或输入回复内容");
            return;
        }
        let item_key = (host_id.clone(), item_id.clone());
        if self.host_bridge.is_some() {
            if !self.bots.answering_item_ids.insert(item_key) {
                return;
            }
            self.send_bridge(BridgeCommand::BotItemAnswer {
                host_id,
                params: BotItemAnswerParams {
                    item_id,
                    selected_option_index,
                    text: clean_text,
                    expected_version: Some(expected_version),
                },
            });
        } else if let Some((_, bid)) = self.bots.selected_bot.clone()
            && let Some(mut item) = self
                .store
                .bots()
                .items_for_bot(&host_id, &bid)
                .into_iter()
                .find(|i| i.id == item_id)
                .cloned()
        {
            item.status = BotItemStatus::Working;
            item.version = item.version.saturating_add(1);
            item.updated_at = chrono::Utc::now().to_rfc3339();
            self.store
                .bots_mut()
                .apply_event(&host_id, &HostEvent::BotItemChanged { item });
            self.prune_bot_item_state(&item_key);
            self.show_toast("已回复待处理项");
        }
    }

    pub fn snooze_bot_item(&mut self, host_id: HostId, item_id: BotItemId, snooze_minutes: u32) {
        self.bots.snooze_menu_item_id = None;
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotItemSnooze {
                host_id,
                params: BotItemSnoozeParams {
                    item_id,
                    snooze_minutes,
                },
            });
        } else if let Some((_, bid)) = self.bots.selected_bot.clone()
            && let Some(mut item) = self
                .store
                .bots()
                .items_for_bot(&host_id, &bid)
                .into_iter()
                .find(|i| i.id == item_id)
                .cloned()
        {
            let until = chrono::Utc::now() + chrono::Duration::minutes(i64::from(snooze_minutes));
            item.snoozed_until = Some(until.to_rfc3339());
            item.version = item.version.saturating_add(1);
            item.updated_at = chrono::Utc::now().to_rfc3339();
            self.store
                .bots_mut()
                .apply_event(&host_id, &HostEvent::BotItemChanged { item });
            self.show_toast(format!("已延后 {snooze_minutes} 分钟"));
        }
    }

    pub fn toggle_bot_routine(&mut self, routine_id: BotRoutineId, enabled: bool) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotRoutineToggle {
                host_id,
                bot_id,
                params: BotRoutineToggleParams {
                    routine_id,
                    enabled,
                },
            });
        } else {
            let mut routines = self
                .store
                .bots()
                .routines_for_bot(&host_id, &bot_id)
                .to_vec();
            let runs = self
                .store
                .bots()
                .routine_runs_for_bot(&host_id, &bot_id)
                .to_vec();
            if let Some(r) = routines.iter_mut().find(|r| r.id == routine_id) {
                r.enabled = enabled;
                if enabled {
                    r.auto_paused_reason = None;
                }
            }
            self.store.bots_mut().set_bot_routines(
                &host_id,
                &bot_id,
                BotRoutineListResult {
                    routines,
                    recent_runs: runs,
                },
            );
        }
    }

    pub fn run_bot_routine_now(&mut self, routine_id: BotRoutineId) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotRoutineRunNow {
                host_id,
                bot_id,
                routine_id,
            });
        } else {
            self.show_toast("已触发例程立即运行");
        }
    }

    pub fn delete_bot_routine(&mut self, routine_id: BotRoutineId) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.bots.routine_draft.editing_id.as_ref() == Some(&routine_id) {
            self.bots.reset_routine_draft();
        }
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotRoutineDelete {
                host_id,
                bot_id,
                routine_id,
            });
        } else {
            let mut routines = self
                .store
                .bots()
                .routines_for_bot(&host_id, &bot_id)
                .to_vec();
            let runs = self
                .store
                .bots()
                .routine_runs_for_bot(&host_id, &bot_id)
                .to_vec();
            routines.retain(|r| r.id != routine_id);
            self.store.bots_mut().set_bot_routines(
                &host_id,
                &bot_id,
                BotRoutineListResult {
                    routines,
                    recent_runs: runs,
                },
            );
            self.show_toast("已删除例程");
        }
    }

    /// Populates `routine_draft` for in-place editing of an existing routine, preserving its
    /// `enabled`, `target_project_id`, `unattended_override`, `skill_refs`, and `missed_run_policy`.
    pub fn edit_bot_routine(&mut self, routine: &BotRoutineSummary) {
        self.bots.confirm_delete_routine = None;
        let spec_str = routine.schedule_spec.as_deref().unwrap_or("1800").trim();
        let mut interval_minutes = 30u32;
        let mut hour = 9u8;
        let mut minute = 0u8;
        let mut weekdays = [true, true, true, true, true, false, false];
        let preset = match routine.trigger_kind {
            BotRoutineTriggerKind::Interval => {
                if let Some(mins) = parse_interval_minutes_spec(spec_str) {
                    interval_minutes = mins;
                }
                BotRoutineSchedulePreset::Interval
            }
            BotRoutineTriggerKind::Once => BotRoutineSchedulePreset::Once,
            BotRoutineTriggerKind::Cron | BotRoutineTriggerKind::Event => {
                let parts: Vec<&str> = spec_str.split_whitespace().collect();
                if parts.len() == 5
                    && let (Ok(m), Ok(h)) = (parts[0].parse::<u8>(), parts[1].parse::<u8>())
                    && m < 60
                    && h < 24
                    && parts[2] == "*"
                    && parts[3] == "*"
                {
                    minute = m;
                    hour = h;
                    match parts[4] {
                        "*" => BotRoutineSchedulePreset::Daily,
                        "1-5" => BotRoutineSchedulePreset::Weekdays,
                        dow_spec => {
                            let mut mask = [false; 7];
                            let mut valid = true;
                            for tok in dow_spec.split(',') {
                                match tok.trim().parse::<usize>() {
                                    Ok(0 | 7) => mask[6] = true,
                                    Ok(d @ 1..=6) => mask[d - 1] = true,
                                    _ => {
                                        valid = false;
                                        break;
                                    }
                                }
                            }
                            if valid && mask.iter().any(|&v| v) {
                                weekdays = mask;
                                BotRoutineSchedulePreset::Weekly
                            } else {
                                BotRoutineSchedulePreset::CustomCron
                            }
                        }
                    }
                } else {
                    BotRoutineSchedulePreset::CustomCron
                }
            }
        };
        let mut draft = BotRoutineDraft {
            open: true,
            editing_id: Some(routine.id.clone()),
            enabled: routine.enabled,
            trigger_kind: routine.trigger_kind,
            schedule_preset: preset,
            interval_minutes,
            hour,
            minute,
            weekdays,
            session_mode: routine.session_mode,
            target_project_id: routine.target_project_id.clone(),
            unattended_override: routine.unattended_override,
            agent_id: routine.agent_id.clone(),
            instance_id: routine.instance_id.clone(),
            model_id: routine.model_id.clone(),
            effort: routine.effort.clone(),
            skill_refs: routine.skill_refs.clone(),
            missed_run_policy: routine.missed_run_policy,
            submitting: false,
            error: None,
            ..BotRoutineDraft::default()
        };
        draft.name_edit.replace_text(&routine.name);
        draft
            .schedule_edit
            .replace_text(routine.schedule_spec.as_deref().unwrap_or("1800"));
        draft.timezone_edit.replace_text(&routine.timezone);
        draft
            .precheck_edit
            .replace_text(routine.precheck_cmd.as_deref().unwrap_or(""));
        draft.prompt_edit.replace_text(&routine.prompt);
        self.bots.routine_draft_gen = self.bots.routine_draft_gen.wrapping_add(1);
        self.bots.routine_draft = draft;
    }

    pub fn submit_bot_routine(&mut self) {
        if self.bots.routine_draft.submitting {
            return;
        }
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let name = self.bots.routine_draft.name_edit.text.trim().to_owned();
        let prompt = self.bots.routine_draft.prompt_edit.text.trim().to_owned();
        let raw_schedule = self.bots.routine_draft.schedule_edit.text.trim().to_owned();
        if name.is_empty() || prompt.is_empty() || raw_schedule.is_empty() {
            self.bots.routine_draft.error = Some("请完整填写例程名称、调度表达式与指令".into());
            return;
        }
        let schedule = if self.bots.routine_draft.trigger_kind == BotRoutineTriggerKind::Interval {
            match parse_interval_seconds_spec(&raw_schedule) {
                Some(secs) => secs.to_string(),
                None => {
                    self.bots.routine_draft.error =
                        Some("执行间隔需为有效时长（例如 1800、30m 或 1h）".into());
                    return;
                }
            }
        } else {
            raw_schedule
        };
        let raw_tz = self.bots.routine_draft.timezone_edit.text.trim();
        let timezone = if raw_tz.is_empty() {
            default_local_timezone_spec()
        } else if let Some(rest) = raw_tz
            .strip_prefix("UTC")
            .or_else(|| raw_tz.strip_prefix("utc"))
            .filter(|r| r.starts_with('+') || r.starts_with('-'))
        {
            rest.to_owned()
        } else {
            raw_tz.to_owned()
        };
        let precheck = self.bots.routine_draft.precheck_edit.text.trim().to_owned();
        let editing_id = self.bots.routine_draft.editing_id.clone();
        let params = BotRoutineUpsertParams {
            id: editing_id.clone(),
            bot_id: bot_id.clone(),
            name: name.clone(),
            enabled: self.bots.routine_draft.enabled,
            trigger_kind: self.bots.routine_draft.trigger_kind,
            schedule_spec: Some(schedule),
            timezone,
            precheck_cmd: (!precheck.is_empty()).then_some(precheck),
            session_mode: self.bots.routine_draft.session_mode,
            target_project_id: self.bots.routine_draft.target_project_id.clone(),
            unattended_override: self.bots.routine_draft.unattended_override,
            agent_id: self.bots.routine_draft.agent_id.clone(),
            instance_id: self.bots.routine_draft.instance_id.clone(),
            model_id: self.bots.routine_draft.model_id.clone(),
            effort: self.bots.routine_draft.effort.clone(),
            prompt,
            skill_refs: self.bots.routine_draft.skill_refs.clone(),
            missed_run_policy: self.bots.routine_draft.missed_run_policy,
        };
        if self.host_bridge.is_some() {
            self.bots.routine_draft_gen = self.bots.routine_draft_gen.wrapping_add(1);
            let submit_gen = self.bots.routine_draft_gen;
            self.bots.routine_draft.submitting = true;
            self.bots.routine_draft.error = None;
            self.send_bridge(BridgeCommand::BotRoutineUpsert {
                host_id,
                params: Box::new(params),
                draft_submit_gen: Some(submit_gen),
            });
        } else {
            let mut routines = self
                .store
                .bots()
                .routines_for_bot(&host_id, &bot_id)
                .to_vec();
            let runs = self
                .store
                .bots()
                .routine_runs_for_bot(&host_id, &bot_id)
                .to_vec();
            let id = editing_id
                .unwrap_or_else(|| BotRoutineId(format!("rtn_{}", uuid::Uuid::new_v4().simple())));
            let summary = BotRoutineSummary {
                id: id.clone(),
                bot_id: bot_id.clone(),
                host_id: host_id.clone(),
                name: params.name,
                enabled: params.enabled,
                trigger_kind: params.trigger_kind,
                schedule_spec: params.schedule_spec,
                timezone: params.timezone,
                precheck_cmd: params.precheck_cmd,
                session_mode: params.session_mode,
                target_project_id: params.target_project_id,
                unattended_override: params.unattended_override,
                agent_id: params.agent_id,
                instance_id: params.instance_id,
                model_id: params.model_id,
                effort: params.effort,
                prompt: params.prompt,
                skill_refs: params.skill_refs,
                missed_run_policy: params.missed_run_policy,
                next_run_at: Some("稍后".into()),
                quota_hold_until: None,
                consecutive_failures: 0,
                auto_paused_reason: None,
                updated_at: chrono::Utc::now().to_rfc3339(),
            };
            if let Some(pos) = routines.iter().position(|r| r.id == id) {
                routines[pos] = summary;
            } else {
                routines.push(summary);
            }
            self.store.bots_mut().set_bot_routines(
                &host_id,
                &bot_id,
                BotRoutineListResult {
                    routines,
                    recent_runs: runs,
                },
            );
            self.bots.reset_routine_draft();
            self.show_toast(format!("已保存例程「{name}」"));
        }
    }

    pub fn set_host_estop(&mut self, host_id: HostId, engaged: bool, reason: Option<String>) {
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotEstopSet {
                host_id,
                params: BotEstopSetParams { engaged, reason },
            });
        } else {
            self.store.bots_mut().set_host_estop(
                &host_id,
                BotEstopStatus {
                    engaged,
                    reason,
                    updated_at: Some(chrono::Utc::now().to_rfc3339()),
                },
            );
        }
    }

    pub fn confirm_delete_selected_bot(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let purge_files = self.bots.delete_purge_files;
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotDelete {
                host_id,
                params: BotDeleteParams {
                    bot_id,
                    purge_files,
                },
            });
        } else if let Some(summary) = self.store.bots().bot(&host_id, &bot_id).cloned() {
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChanged {
                    bot: summary,
                    removed: true,
                },
            );
            self.bots
                .identity_last_applied_gen
                .remove(&(host_id.clone(), bot_id.clone()));
            self.bots
                .bot_update_last_applied_gen
                .remove(&(host_id.clone(), bot_id.clone()));
            self.bots
                .bot_detail_last_applied_gen
                .remove(&(host_id, bot_id));
            self.handle_selected_bot_removed();
            self.show_toast("已删除 Bot");
        }
    }

    /// Populates realistic multi-host sample Bots, side threads (including an isolated Worktree
    /// thread), `Needs you` decision cards, routines & run history, SOUL.md, and MEMORY.md for
    /// deterministic GPU `--snap` verification and headless Rune tests.
    pub fn populate_sample_bots(&mut self) {
        let local_hid = self
            .hosts
            .iter()
            .find(|h| h.is_local)
            .map(|h| HostId(h.id.clone()))
            .unwrap_or_else(|| HostId(self.selected_host_id.clone()));
        let remote_hid = self
            .hosts
            .iter()
            .find(|h| !h.is_local)
            .map(|h| HostId(h.id.clone()))
            .unwrap_or_else(|| HostId("host_linux_build".into()));

        let bot_code_id = BotId("bot_code_watch".into());
        let bot_ops_id = BotId("bot_ops_sentry".into());
        let bot_research_id = BotId("bot_research_brief".into());

        let home_tid_code = ThreadId("th_bot_code_home".into());
        let side_tid_wt = ThreadId("th_bot_side_wt".into());
        let side_tid_ci = ThreadId("th_bot_side_ci".into());
        self.bots.open_topics.insert(
            (local_hid.clone(), bot_code_id.clone()),
            vec![side_tid_wt.clone(), side_tid_ci.clone()],
        );
        let side_tid_archived = ThreadId("th_bot_side_archived".into());
        let home_tid_ops = ThreadId("th_bot_ops_home".into());
        let home_tid_res = ThreadId("th_bot_res_home".into());

        let bot_code = BotSummary {
            id: bot_code_id.clone(),
            host_id: local_hid.clone(),
            slug: "code-watch".into(),
            name: "代码值班助手".into(),
            title: "CI 巡检与 PR 审查".into(),
            description: "负责监控 pigcode 工作区编译警告、自动隔离 Worktree 修复回归，并在需要决策时发待处理卡片。".into(),
            avatar: BotAvatarConfig {
                accent_hex: Some(BOT_AVATAR_COLORS[0].to_owned()),
                emoji: None,
                glyph: None,
                chat_color_hex: None,
            },
            default_agent_id: "claude".into(),
            default_instance_id: Some("claude".into()),
            default_model_id: Some("claude-sonnet-4-5".into()),
            home_thread_id: Some(home_tid_code.clone()),
            permission_level: BotPermissionLevel::Workspace,
            paused: false,
            needs_you_count: 1,
            active_task_count: 2,
            main_unread: false,
            side_unread_dot: true,
            last_preview: Some("已完成夜间 clippy 巡检，发现 1 处待确认的依赖升级方案…".into()),
            updated_at: "2026-12-06T09:38:00.000Z".into(),
        };

        let bot_research = BotSummary {
            id: bot_research_id.clone(),
            host_id: local_hid.clone(),
            slug: "research-brief".into(),
            name: "技术晨报".into(),
            title: "每日变更摘要".into(),
            description: "聚合关键仓库发布动态与架构讨论，静默归档无异常巡检。".into(),
            avatar: BotAvatarConfig {
                accent_hex: Some(BOT_AVATAR_COLORS[1].to_owned()),
                emoji: None,
                glyph: None,
                chat_color_hex: None,
            },
            default_agent_id: "codex".into(),
            default_instance_id: Some("codex".into()),
            default_model_id: Some("gpt-5.3-codex".into()),
            home_thread_id: Some(home_tid_res),
            permission_level: BotPermissionLevel::Ask,
            paused: false,
            needs_you_count: 0,
            active_task_count: 0,
            main_unread: false,
            side_unread_dot: true,
            last_preview: Some("今日例程已静默完成，无新增阻塞项。".into()),
            updated_at: "2026-12-06T08:15:00.000Z".into(),
        };

        let bot_ops = BotSummary {
            id: bot_ops_id.clone(),
            host_id: remote_hid.clone(),
            slug: "relay-ops".into(),
            name: "中继守护".into(),
            title: "Relay 延迟与证书值守".into(),
            description: "运行在 linux-build 远程主机，每 30 分钟检查中继背压与 TLS 证书有效期。"
                .into(),
            avatar: BotAvatarConfig {
                accent_hex: Some(BOT_AVATAR_COLORS[2].to_owned()),
                emoji: None,
                glyph: None,
                chat_color_hex: None,
            },
            default_agent_id: "claude".into(),
            default_instance_id: Some("claude".into()),
            default_model_id: Some("claude-sonnet-4-5".into()),
            home_thread_id: Some(home_tid_ops),
            permission_level: BotPermissionLevel::Workspace,
            paused: true,
            needs_you_count: 0,
            active_task_count: 0,
            main_unread: false,
            side_unread_dot: false,
            last_preview: Some("证书剩余 62 天，当前已手动暂停例程。".into()),
            updated_at: "2026-12-05T21:10:00.000Z".into(),
        };

        self.store.bots_mut().set_host_bots(
            &local_hid,
            BotListResult {
                bots: vec![bot_code.clone(), bot_research.clone()],
                estop: BotEstopStatus::default(),
            },
        );
        self.store.bots_mut().set_host_bots(
            &remote_hid,
            BotListResult {
                bots: vec![bot_ops.clone()],
                estop: BotEstopStatus::default(),
            },
        );

        let detail_code = BotDetail {
            summary: bot_code,
            default_effort: Some("medium".into()),
            backup_models: vec![BotBackupModel {
                agent_id: "codex".into(),
                instance_id: Some("codex".into()),
                model_id: Some("gpt-5.3-codex".into()),
                effort: Some("medium".into()),
            }],
            linked_project_ids: vec![ProjectId("proj_pigcode".into())],
            excluded_folders: vec![".env".into(), "secrets/prod".into()],
            external_action_policy: BotExternalActionPolicy::Ask,
            unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
            code_task_worktree_mode: BotCodeWorktreeMode::Auto,
            max_concurrent_tasks: 4,
            memory_mode: BotMemoryMode::Auto,
            tool_grants: None,
            notify_policy: BotNotifyPolicy::default(),
            created_at: "2026-12-01T08:00:00.000Z".into(),
        };
        let detail_research = BotDetail {
            summary: bot_research,
            default_effort: None,
            backup_models: Vec::new(),
            linked_project_ids: vec![ProjectId("proj_pigcode".into())],
            excluded_folders: Vec::new(),
            external_action_policy: BotExternalActionPolicy::Ask,
            unattended_policy: BotUnattendedPolicy::ParkNeedsYou,
            code_task_worktree_mode: BotCodeWorktreeMode::Auto,
            max_concurrent_tasks: 2,
            memory_mode: BotMemoryMode::Review,
            tool_grants: None,
            notify_policy: BotNotifyPolicy::default(),
            created_at: "2026-12-02T08:00:00.000Z".into(),
        };
        let detail_ops = BotDetail {
            summary: bot_ops,
            default_effort: None,
            backup_models: Vec::new(),
            linked_project_ids: vec![ProjectId("proj_relay".into())],
            excluded_folders: vec!["/etc/ssl/private".into()],
            external_action_policy: BotExternalActionPolicy::Ask,
            unattended_policy: BotUnattendedPolicy::FailClosed,
            code_task_worktree_mode: BotCodeWorktreeMode::Shared,
            max_concurrent_tasks: 2,
            memory_mode: BotMemoryMode::Auto,
            tool_grants: None,
            notify_policy: BotNotifyPolicy::default(),
            created_at: "2026-12-03T08:00:00.000Z".into(),
        };
        self.store
            .bots_mut()
            .set_bot_detail(&local_hid, detail_code);
        self.store
            .bots_mut()
            .set_bot_detail(&local_hid, detail_research);
        self.store
            .bots_mut()
            .set_bot_detail(&remote_hid, detail_ops);

        self.store.bots_mut().set_bot_tasks(
            &local_hid,
            &bot_code_id,
            vec![
                BotTaskSummary {
                    thread_id: side_tid_wt,
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    title: "修复 clippy 告警".into(),
                    state: BotTaskState::Running,
                    hold_reason: None,
                    project_id: Some(ProjectId("proj_pigcode".into())),
                    worktree_id: Some(WorktreeId("wt_bot_clippy".into())),
                    routine_id: None,
                    is_archived_topic: false,
                    has_conversation: Some(true),
                    unread: true,
                    updated_at: "2026-12-06T09:36:00.000Z".into(),
                },
                BotTaskSummary {
                    thread_id: side_tid_ci,
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    title: "依赖审计报告".into(),
                    state: BotTaskState::Idle,
                    hold_reason: None,
                    project_id: Some(ProjectId("proj_pigcode".into())),
                    worktree_id: None,
                    routine_id: None,
                    is_archived_topic: false,
                    has_conversation: Some(true),
                    unread: false,
                    updated_at: "2026-12-06T09:10:00.000Z".into(),
                },
                BotTaskSummary {
                    thread_id: side_tid_archived,
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    title: "上周测试覆盖率整理".into(),
                    state: BotTaskState::Archived,
                    hold_reason: None,
                    project_id: Some(ProjectId("proj_pigcode".into())),
                    worktree_id: None,
                    routine_id: None,
                    is_archived_topic: false,
                    has_conversation: Some(true),
                    unread: false,
                    updated_at: "2026-12-04T18:20:00.000Z".into(),
                },
            ],
        );

        self.store.bots_mut().set_host_items(
            &local_hid,
            None,
            vec![
                BotItemSummary {
                    id: BotItemId("item_deploy_choice".into()),
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    number: 12,
                    title: "确认隔离 Worktree 补丁合并策略".into(),
                    description: "夜间巡检已在独立 Worktree 修复 3 处 clippy 警告并跑通全部测试。".into(),
                    status: BotItemStatus::NeedsYou,
                    source: "routine".into(),
                    thread_id: Some(home_tid_code.clone()),
                    question: Some(BotItemQuestion {
                        prompt: "独立 Worktree 分支 bot/fix-clippy 已通过 142 项测试，是否直接创建本地提交并推送草稿 PR？".into(),
                        options: vec![
                            "仅保留本地提交待我审阅".into(),
                            "推送分支并创建 Draft PR".into(),
                            "暂不处理，稍后自行合并".into(),
                        ],
                        recommended_index: Some(0),
                        allow_free_text: true,
                    }),
                    wait_reason: None,
                    close_note: None,
                    snoozed_until: None,
                    version: 1,
                    created_at: "2026-12-06T09:35:00.000Z".into(),
                    updated_at: "2026-12-06T09:38:00.000Z".into(),
                },
                BotItemSummary {
                    id: BotItemId("item_done_audit".into()),
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    number: 11,
                    title: "核对 Workspace 依赖许可证清单".into(),
                    description: "全部 MIT / Apache-2.0 依赖校验通过。".into(),
                    status: BotItemStatus::Done,
                    source: "bot".into(),
                    thread_id: None,
                    question: None,
                    wait_reason: None,
                    close_note: Some("未发现不兼容许可证".into()),
                    snoozed_until: None,
                    version: 2,
                    created_at: "2026-12-05T14:00:00.000Z".into(),
                    updated_at: "2026-12-05T14:12:00.000Z".into(),
                },
            ],
        );

        let rtn_clippy = BotRoutineId("rtn_clippy_watch".into());
        let rtn_deps = BotRoutineId("rtn_deps_check".into());
        self.store.bots_mut().set_bot_routines(
            &local_hid,
            &bot_code_id,
            BotRoutineListResult {
                routines: vec![
                    BotRoutineSummary {
                        id: rtn_clippy.clone(),
                        bot_id: bot_code_id.clone(),
                        host_id: local_hid.clone(),
                        name: "每小时静态检查预检".into(),
                        enabled: true,
                        trigger_kind: BotRoutineTriggerKind::Interval,
                        schedule_spec: Some("3600".into()),
                        timezone: "Asia/Shanghai".into(),
                        precheck_cmd: Some("git status --porcelain | grep -q .".into()),
                        session_mode: BotRoutineSessionMode::Isolated,
                        target_project_id: Some(ProjectId("proj_pigcode".into())),
                        unattended_override: None,
                        agent_id: None,
                        instance_id: None,
                        model_id: None,
                        effort: None,
                        prompt: "运行 cargo clippy --workspace --all-targets -- -D warnings，若有异常开隔离 Worktree 修复。".into(),
                        skill_refs: Vec::new(),
                        missed_run_policy: BotRoutineMissedPolicy::Skip,
                        next_run_at: Some("10:00".into()),
                        quota_hold_until: None,
                        consecutive_failures: 0,
                        auto_paused_reason: None,
                        updated_at: "2026-12-06T09:00:00.000Z".into(),
                    },
                    BotRoutineSummary {
                        id: rtn_deps.clone(),
                        bot_id: bot_code_id.clone(),
                        host_id: local_hid.clone(),
                        name: "工作日早间依赖审计".into(),
                        enabled: true,
                        trigger_kind: BotRoutineTriggerKind::Cron,
                        schedule_spec: Some("0 9 * * 1-5".into()),
                        timezone: "Asia/Shanghai".into(),
                        precheck_cmd: None,
                        session_mode: BotRoutineSessionMode::ReuseSideThread,
                        target_project_id: Some(ProjectId("proj_pigcode".into())),
                        unattended_override: None,
                        agent_id: None,
                        instance_id: None,
                        model_id: None,
                        effort: None,
                        prompt: "检查 Cargo.lock 是否有已知安全公告并汇总建议。".into(),
                        skill_refs: Vec::new(),
                        missed_run_policy: BotRoutineMissedPolicy::RunOnceWithinGrace,
                        next_run_at: Some("明天 09:00".into()),
                        quota_hold_until: None,
                        consecutive_failures: 0,
                        auto_paused_reason: None,
                        updated_at: "2026-12-06T08:00:00.000Z".into(),
                    },
                ],
                recent_runs: vec![
                    BotRoutineRunSummary {
                        id: BotRoutineRunId("rrun_1".into()),
                        routine_id: rtn_clippy.clone(),
                        scheduled_instant: "2026-12-06T09:00:00.000Z".into(),
                        run_id: None,
                        status: BotRoutineRunStatus::Notified,
                        summary: Some("发现 3 处 clippy 告警，已发起待处理卡片 #12".into()),
                        started_at: "2026-12-06T09:00:02.000Z".into(),
                        finished_at: Some("2026-12-06T09:01:45.000Z".into()),
                    },
                    BotRoutineRunSummary {
                        id: BotRoutineRunId("rrun_2".into()),
                        routine_id: rtn_clippy,
                        scheduled_instant: "2026-12-06T08:00:00.000Z".into(),
                        run_id: None,
                        status: BotRoutineRunStatus::SkippedPrecheck,
                        summary: Some("工作区无变更，预检返回非零已跳过".into()),
                        started_at: "2026-12-06T08:00:01.000Z".into(),
                        finished_at: Some("2026-12-06T08:00:01.000Z".into()),
                    },
                    BotRoutineRunSummary {
                        id: BotRoutineRunId("rrun_3".into()),
                        routine_id: rtn_deps,
                        scheduled_instant: "2026-12-05T09:00:00.000Z".into(),
                        run_id: None,
                        status: BotRoutineRunStatus::QuietOk,
                        summary: Some("全部依赖校验正常，已静默折叠".into()),
                        started_at: "2026-12-05T09:00:02.000Z".into(),
                        finished_at: Some("2026-12-05T09:00:34.000Z".into()),
                    },
                ],
            },
        );

        // Populate a realistic conversation timeline for the selected Bot's Main thread.
        let tl = self.store.timeline_mut(&home_tid_code);
        if tl.events.is_empty() {
            let r1 = RunId("run_bot_sample_1".into());
            let events = vec![
                ThreadEvent {
                    seq: 1,
                    thread_id: home_tid_code.clone(),
                    run_id: None,
                    created_at: "2026-12-06T09:30:00.000Z".into(),
                    payload: ThreadEventPayload::MessageUser {
                        text: "帮我巡检一下昨晚 `pigcode` 的构建状态，如果有告警就在独立 Worktree 里先修复并跑完测试。".into(),
                        attachments: Vec::new(),
                        skill_refs: Vec::new(),
                    },
                },
                ThreadEvent {
                    seq: 2,
                    thread_id: home_tid_code.clone(),
                    run_id: Some(r1.clone()),
                    created_at: "2026-12-06T09:30:02.000Z".into(),
                    payload: ThreadEventPayload::RunStarted {
                        agent_id: Some("claude".into()),
                        instance_id: Some("claude".into()),
                        model_id: Some("claude-sonnet-4-5".into()),
                    },
                },
                ThreadEvent {
                    seq: 3,
                    thread_id: home_tid_code.clone(),
                    run_id: Some(r1.clone()),
                    created_at: "2026-12-06T09:30:28.000Z".into(),
                    payload: ThreadEventPayload::MessageAssistant {
                        text: "已完成工作区巡检并自动启动侧线程 **修复 clippy 告警**（已隔离独立 Git Worktree `bot/fix-clippy`）：\n\n- `pigcode-client` 与 `pigcode-host` 单元测试全部通过（142 passed）\n- 在隔离分支清理了 3 处 `unused_must_use` 告警，未改动主工作区\n\n下一步合并方式已在下方 **待处理 #12** 卡片中等待你确认。".into(),
                        parent_tool_use_id: None,
                    },
                },
                ThreadEvent {
                    seq: 4,
                    thread_id: home_tid_code,
                    run_id: Some(r1),
                    created_at: "2026-12-06T09:30:30.000Z".into(),
                    payload: ThreadEventPayload::RunCompleted {
                        checkpoint_id: None,
                    },
                },
            ];
            for ev in events {
                tl.apply_event(ev);
            }
        }

        self.select_bot(local_hid.clone(), bot_code_id.clone());

        self.bots.soul_edit.replace_text(
            "# 代码值班助手 (SOUL.md)\n\n你是 Pigcode 仓库的自动化工程助手：\n- 所有代码修改优先在隔离 Git Worktree 中完成，绝不污染主分支。\n- 无异常的例程巡检保持静默，仅在阻塞或需要人工决策时创建 Needs you 卡片。\n- 外部推送、发布或不可逆操作前必须先询问确认。",
        );
        self.bots
            .soul_loaded_for
            .replace((local_hid.clone(), bot_code_id.clone()));
        self.bots.memory_edit.replace_text(
            "# 持久记忆 (MEMORY.md)\n\n- 默认工作区测试命令：`cargo test -p pigcode-client -p pigcode-desktop`\n- 禁止引入新 Cargo 依赖，所有 lints 按 `-D warnings` 门禁执行。",
        );
        self.bots
            .memory_loaded_for
            .replace((local_hid.clone(), bot_code_id.clone()));

        let sample_learnings = BotLearningListResult {
            proposals: vec![
                BotLearningProposal {
                    id: BotLearningId("lrn_sample_mem_1".into()),
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    kind: BotLearningKind::MemoryAdd,
                    status: BotLearningStatus::Pending,
                    title: "记住规则：所有 Desktop UI 改完必须检查明暗双模式截图".into(),
                    target_doc: "MEMORY.md".into(),
                    summary: "从近期对话指令中自动提炼，待确认后写入长期记忆。".into(),
                    old_text: None,
                    proposed_text: "所有 Desktop UI 改完必须检查明暗双模式截图，禁止嵌套边框卡片。".into(),
                    skill_slug: None,
                    skill_description: None,
                    fact_hash: "sample_hash_mem_1".into(),
                    source_thread_id: Some(ThreadId("th_bot_code_home".into())),
                    decision_note: None,
                    created_at: "2026-12-06T09:42:00.000Z".into(),
                    updated_at: "2026-12-06T09:42:00.000Z".into(),
                    decided_at: None,
                },
                BotLearningProposal {
                    id: BotLearningId("lrn_sample_skill_1".into()),
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    kind: BotLearningKind::SkillCreate,
                    status: BotLearningStatus::Pending,
                    title: "技能草案：Worktree 隔离巡检与 Clippy 修复".into(),
                    target_doc: "skills/worktree-clippy-fix/SKILL.md".into(),
                    summary: "基于已验证成功的 3 个工具步骤提炼，批准后沉淀为 Bot 专属 SKILL.md。".into(),
                    old_text: None,
                    proposed_text: "## 执行步骤\n\n1. 创建独立 Git Worktree 隔离改动。\n2. 运行 `cargo clippy --workspace --all-targets -- -D warnings`。\n3. 跑通单测并生成 Checkpoint 供审查。".into(),
                    skill_slug: Some("worktree-clippy-fix".into()),
                    skill_description: Some("在隔离 Worktree 中巡检并修复 Rust clippy 告警。".into()),
                    fact_hash: "sample_hash_skill_1".into(),
                    source_thread_id: Some(ThreadId("th_bot_code_home".into())),
                    decision_note: None,
                    created_at: "2026-12-06T09:44:00.000Z".into(),
                    updated_at: "2026-12-06T09:44:00.000Z".into(),
                    decided_at: None,
                },
            ],
            forgotten_count: 2,
            last_reviewed_at: Some("2026-12-06 09:45".into()),
        };
        self.store
            .bots_mut()
            .set_bot_learnings(&local_hid, &bot_code_id, sample_learnings);
        self.store.bots_mut().set_bot_skills(
            &local_hid,
            &bot_code_id,
            vec![BotSkillSummary {
                slug: "release-preflight".into(),
                name: "发布前全量检查".into(),
                description: "依次校验 export_schema、clippy -D warnings 与 Flutter 协议单测。".into(),
                revision: 2,
                instructions: "1. export_schema --check\n2. cargo clippy --workspace --all-targets -- -D warnings\n3. dart test && flutter test".into(),
                updated_at: "2026-12-06T08:15:00.000Z".into(),
            }],
        );

        let sample_conn_feishu = BotConnectorId("conn_sample_feishu".into());
        let sample_conn_wh = BotConnectorId("conn_sample_ci".into());
        self.store.bots_mut().set_bot_connectors(
            &local_hid,
            &bot_code_id,
            BotConnectorListResult {
                webhook_base_url: Some("http://127.0.0.1:49210".into()),
                connectors: vec![
                    BotConnectorSummary {
                        id: sample_conn_feishu.clone(),
                        bot_id: bot_code_id.clone(),
                        host_id: local_hid.clone(),
                        kind: BotConnectorKind::Feishu,
                        transport: BotConnectorTransport::Outbound,
                        name: "飞书研发值班群".into(),
                        enabled: true,
                        route_token: Some("wh_feishu_9a8b7c6d".into()),
                        inbound_url: None,
                        outbound_url_preview: None,
                        app_id: Some("cli_a9pigcode_dev".into()),
                        chat_target: Some("oc_pigcode_dev".into()),
                        allowed_senders: vec!["ou_pigcode_owner".into()],
                        group_mention_only: true,
                        has_signing_secret: false,
                        has_bot_token: false,
                        has_app_secret: true,
                        has_app_token: false,
                        mcp_command: None,
                        mcp_args: Vec::new(),
                        auto_reply: true,
                        connection_state: BotConnectorConnectionState::Connected,
                        connection_error: None,
                        pending_pairing_count: 1,
                        last_event_at: Some("2026-12-06T09:38:00.000Z".into()),
                        last_error: None,
                        created_at: "2026-12-05T10:00:00.000Z".into(),
                        updated_at: "2026-12-06T09:38:00.000Z".into(),
                    },
                    BotConnectorSummary {
                        id: sample_conn_wh.clone(),
                        bot_id: bot_code_id.clone(),
                        host_id: local_hid.clone(),
                        kind: BotConnectorKind::Webhook,
                        transport: BotConnectorTransport::Webhook,
                        name: "GitHub Actions CI 回调".into(),
                        enabled: true,
                        route_token: Some("wh_github_1e2f3a4b".into()),
                        inbound_url: Some(
                            "http://127.0.0.1:49210/webhooks/wh_github_1e2f3a4b".into(),
                        ),
                        outbound_url_preview: None,
                        app_id: None,
                        chat_target: None,
                        allowed_senders: Vec::new(),
                        group_mention_only: true,
                        has_signing_secret: true,
                        has_bot_token: false,
                        has_app_secret: false,
                        has_app_token: false,
                        mcp_command: None,
                        mcp_args: Vec::new(),
                        auto_reply: false,
                        connection_state: BotConnectorConnectionState::Idle,
                        connection_error: None,
                        pending_pairing_count: 0,
                        last_event_at: Some("2026-12-06T09:12:00.000Z".into()),
                        last_error: None,
                        created_at: "2026-12-05T12:00:00.000Z".into(),
                        updated_at: "2026-12-06T09:12:00.000Z".into(),
                    },
                ],
            },
        );
        self.store.bots_mut().set_host_pairings(
            &local_hid,
            None,
            vec![BotConnectorPairingSummary {
                code: "K7M4P9X2".into(),
                connector_id: sample_conn_feishu.clone(),
                bot_id: bot_code_id.clone(),
                host_id: local_hid.clone(),
                kind: BotConnectorKind::Feishu,
                connector_name: "飞书研发值班群".into(),
                sender_id: "ou_new_teammate".into(),
                sender_label: "林晓 · 飞书私聊".into(),
                chat_id: Some("oc_dm_linxiao".into()),
                status: BotConnectorPairingStatus::Pending,
                expires_at: (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339(),
                created_at: "2026-12-06T09:46:00.000Z".into(),
                resolved_at: None,
            }],
        );
        self.store.bots_mut().set_bot_connector_events(
            &local_hid,
            &bot_code_id,
            vec![
                BotConnectorEventSummary {
                    id: BotConnectorEventId("cev_sample_1".into()),
                    connector_id: sample_conn_feishu.clone(),
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    direction: BotConnectorDirection::Outbound,
                    status: BotConnectorEventStatus::ParkedNeedsYou,
                    external_event_id: None,
                    sender_label: Some("代码值班助手".into()),
                    summary: "策略门禁拦截，已创建待处理审批：是否向研发群播报发布就绪".into(),
                    thread_id: None,
                    run_id: None,
                    created_at: "2026-12-06T09:38:00.000Z".into(),
                },
                BotConnectorEventSummary {
                    id: BotConnectorEventId("cev_sample_2".into()),
                    connector_id: sample_conn_wh,
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    direction: BotConnectorDirection::Inbound,
                    status: BotConnectorEventStatus::Accepted,
                    external_event_id: Some("gh_run_8821".into()),
                    sender_label: Some("github-actions".into()),
                    summary: "feat/bots clippy 构建发现 3 处告警，已触发隔离 Worktree 修复".into(),
                    thread_id: Some(ThreadId("th_bot_code_home".into())),
                    run_id: None,
                    created_at: "2026-12-06T09:12:00.000Z".into(),
                },
                BotConnectorEventSummary {
                    id: BotConnectorEventId("cev_sample_3".into()),
                    connector_id: sample_conn_feishu,
                    bot_id: bot_code_id.clone(),
                    host_id: local_hid.clone(),
                    direction: BotConnectorDirection::Outbound,
                    status: BotConnectorEventStatus::Delivered,
                    external_event_id: None,
                    sender_label: Some("代码值班助手".into()),
                    summary: "出站送达 HTTP 200 · 连通性测试通过".into(),
                    thread_id: None,
                    run_id: None,
                    created_at: "2026-12-06T08:40:00.000Z".into(),
                },
            ],
        );

        let sample_ch_id = BotChannelId("chn_sample_release".into());
        self.store.bots_mut().set_host_channels(
            &local_hid,
            vec![BotChannelSummary {
                id: sample_ch_id.clone(),
                host_id: local_hid.clone(),
                name: "核心研发协作群".into(),
                topic: "多 Bot @mention 协作：代码巡检、安全依赖审计与发布验收".into(),
                member_bot_ids: vec![bot_code_id.clone(), bot_research_id.clone()],
                default_bot_id: Some(bot_code_id.clone()),
                last_message_preview: Some(
                    "技术晨报: 外部依赖与安全公告已核对完毕，随时可发布。".into(),
                ),
                last_message_at: Some("2026-12-06T09:50:05.000Z".into()),
                needs_attention: Some(false),
                message_count: 3,
                created_at: "2026-12-05T14:00:00.000Z".into(),
                updated_at: "2026-12-06T09:50:05.000Z".into(),
            }],
        );
        self.store.bots_mut().set_channel_messages(
            &local_hid,
            &sample_ch_id,
            vec![
                BotChannelMessage {
                    id: BotChannelMessageId("cmsg_sample_1".into()),
                    channel_id: sample_ch_id.clone(),
                    host_id: local_hid.clone(),
                    author_kind: BotChannelAuthorKind::User,
                    author_bot_id: None,
                    author_name: "你".into(),
                    text: "@代码值班助手 同步一下 feat/bots 分支当前发版风险，检查完后请直接 @技术晨报 复核外部依赖与安全公告。".into(),
                    mentioned_bot_ids: vec![bot_code_id.clone()],
                    handoff_depth: 0,
                    run_id: None,
                    dispatches: Vec::new(),
                    seq: Some(1),
                    created_at: "2026-12-06T09:48:00.000Z".into(),
                },
                BotChannelMessage {
                    id: BotChannelMessageId("cmsg_sample_2".into()),
                    channel_id: sample_ch_id.clone(),
                    host_id: local_hid.clone(),
                    author_kind: BotChannelAuthorKind::Bot,
                    author_bot_id: Some(bot_code_id.clone()),
                    author_name: "代码值班助手".into(),
                    text: "Rust Workspace 与 Flutter 协议门禁全部绿灯：\n- `cargo clippy --workspace --all-targets -- -D warnings` 0 告警\n- `bots_e2e` 与 Mobile 角色隔离测试全部通过\n\n已交接给 @技术晨报 核对外部依赖与协议生成件一致性。".into(),
                    mentioned_bot_ids: vec![bot_research_id.clone()],
                    handoff_depth: 1,
                    run_id: None,
                    dispatches: Vec::new(),
                    seq: Some(2),
                    created_at: "2026-12-06T09:49:12.000Z".into(),
                },
                BotChannelMessage {
                    id: BotChannelMessageId("cmsg_sample_3".into()),
                    channel_id: sample_ch_id.clone(),
                    host_id: local_hid.clone(),
                    author_kind: BotChannelAuthorKind::Bot,
                    author_bot_id: Some(bot_research_id),
                    author_name: "技术晨报".into(),
                    text: "收到接力，外部依赖与安全公告已核对完毕：无新增 CVE，JSON Schema 与 Dart 3 生成件完全一致，随时可发布。".into(),
                    mentioned_bot_ids: Vec::new(),
                    handoff_depth: 2,
                    run_id: None,
                    dispatches: Vec::new(),
                    seq: Some(3),
                    created_at: "2026-12-06T09:50:05.000Z".into(),
                },
            ],
        );
    }
}
