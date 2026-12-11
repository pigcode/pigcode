//! Dedicated Desktop state & bridge-event handlers for Pigcode Bots (`bots_state.rs`).
//!
//! Keeps Bots-specific chat queueing/steering, Auto-Learning, External Connectors, and Multi-Bot
//! Group Channel logic isolated in a Bots-owned green-zone module so shared `state_sync.rs` stays
//! minimal and low-conflict across parallel worktrees.

use std::sync::Arc;

use pigcode_protocol::{
    BotChannelAuthorKind, BotChannelCreateParams, BotChannelId, BotChannelMessage,
    BotChannelMessageId, BotChannelRetryParams, BotChannelSendParams, BotChannelSummary,
    BotChannelUpdateParams, BotConnectorConnectionState, BotConnectorDirection,
    BotConnectorEventId, BotConnectorEventStatus, BotConnectorEventSummary, BotConnectorId,
    BotConnectorPairingStatus, BotConnectorSummary, BotConnectorTransport,
    BotConnectorUpsertParams, BotId, BotItemListParams, BotLearningDecideParams, BotLearningId,
    BotLearningKind, BotLearningListResult, BotLearningProposal, BotLearningStatus,
    BotSkillSummary, BotSummary, BotTaskState, HostEvent, HostId, SkillRef, ThreadEvent,
    ThreadEventPayload, ThreadId,
};

use crate::host_bridge::{BridgeCommand, BridgeEvent, UploadImagePayload};
use crate::state::{
    BotChannelCreateDraft, BotConnectorDraft, BotDrawerPage, BotQueuedMessage, DesktopState,
    RunningSendMode,
};

fn parse_allowed_senders_input(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', '，', ';', '\n']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

impl DesktopState {
    /// Handles Bots Pillar 1–3 [`BridgeEvent`] variants directly inside the Bots module.
    /// Returns `None` when consumed, or `Some(event)` when the caller should continue matching.
    pub(crate) fn try_apply_bot_bridge_event(&mut self, event: BridgeEvent) -> Option<BridgeEvent> {
        match event {
            BridgeEvent::BotLearningsLoaded {
                host_id,
                bot_id,
                silent,
                result,
            } => match result {
                Ok(list) => {
                    self.store
                        .bots_mut()
                        .set_bot_learnings(&host_id, &bot_id, list);
                }
                Err(err) => {
                    if !silent {
                        self.show_toast(format!("读取学习提案失败: {err}"));
                    }
                }
            },
            BridgeEvent::BotLearningReviewed {
                host_id,
                bot_id,
                result,
            } => {
                self.bots
                    .learning_reviewing
                    .remove(&(host_id.clone(), bot_id.clone()));
                match result {
                    Ok(rev) => {
                        let created = rev.created_proposals.len();
                        let skipped = rev.skipped_by_readd_guard;
                        self.send_bridge(BridgeCommand::BotLearningList {
                            host_id,
                            bot_id,
                            include_decided: false,
                            silent: false,
                        });
                        if created > 0 {
                            self.show_toast(format!("复盘完成，新提炼 {created} 条待审核提案"));
                        } else if skipped > 0 {
                            self.show_toast(format!(
                                "复盘完成，无新提案（防复现保护已拦截 {skipped} 条）"
                            ));
                        } else {
                            self.show_toast("复盘完成，近期对话暂无新增可提炼规则");
                        }
                    }
                    Err(err) => {
                        self.show_toast(format!("复盘学习失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotLearningDecided {
                host_id,
                bot_id,
                proposal_id,
                result,
            } => {
                self.bots
                    .deciding_learning_ids
                    .remove(&(host_id.clone(), proposal_id));
                match result {
                    Ok(dec) => {
                        let approved = dec.proposal.status == BotLearningStatus::Approved;
                        let is_skill = matches!(
                            dec.proposal.kind,
                            BotLearningKind::SkillCreate | BotLearningKind::SkillUpdate
                        );
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotLearningChanged {
                                proposal: dec.proposal,
                            },
                        );
                        self.send_bridge(BridgeCommand::BotLearningList {
                            host_id: host_id.clone(),
                            bot_id: bot_id.clone(),
                            include_decided: false,
                            silent: false,
                        });
                        if approved && is_skill {
                            self.send_bridge(BridgeCommand::BotSkillList { host_id, bot_id });
                            self.show_toast("已生成 Bot 专属 SKILL.md");
                        } else if approved {
                            // P1 #24: Only clear `memory_loaded_for` when it belongs to this exact
                            // `(host_id, bot_id)`, preventing cross-Bot/cross-Host state pollution.
                            let target_key = (host_id.clone(), bot_id.clone());
                            if self.bots.memory_loaded_for.as_ref() == Some(&target_key) {
                                self.bots.memory_loaded_for = None;
                            }
                            if self.bots.selected_bot.as_ref() == Some(&target_key) {
                                self.bots.memory_loading = true;
                                self.bots.memory_load_gen =
                                    self.bots.memory_load_gen.wrapping_add(1).max(1);
                                let load_gen = self.bots.memory_load_gen;
                                self.send_bridge(BridgeCommand::BotMemoryRead {
                                    host_id,
                                    bot_id,
                                    load_gen,
                                });
                            }
                            self.show_toast("已批准并更新 MEMORY.md");
                        } else {
                            self.show_toast("已拒绝该提案并加入防复现保护");
                        }
                    }
                    Err(err) => {
                        self.show_toast(format!("处理学习提案失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotLearningGuardsCleared {
                host_id,
                bot_id,
                result,
            } => match result {
                Ok(res) => {
                    self.send_bridge(BridgeCommand::BotLearningList {
                        host_id,
                        bot_id,
                        include_decided: false,
                        silent: false,
                    });
                    self.show_toast(format!("已清除 {} 条防复现记录", res.cleared_count));
                }
                Err(err) => {
                    self.show_toast(format!("清除防复现记录失败: {err}"));
                }
            },
            BridgeEvent::BotSkillsLoaded {
                host_id,
                bot_id,
                result,
            } => match result {
                Ok(skills) => {
                    if let Some((ref ch, ref cb, ref slug)) = self.bots.confirm_delete_skill
                        && ch == &host_id
                        && cb == &bot_id
                        && !skills.iter().any(|s| &s.slug == slug)
                    {
                        self.bots.confirm_delete_skill = None;
                    }
                    self.store
                        .bots_mut()
                        .set_bot_skills(&host_id, &bot_id, skills);
                }
                Err(err) => {
                    self.show_toast(format!("读取 Bot 专属技能失败: {err}"));
                }
            },
            BridgeEvent::BotSkillDeleted {
                host_id,
                bot_id,
                slug,
                result,
            } => match result {
                Ok(_) => {
                    self.send_bridge(BridgeCommand::BotSkillList { host_id, bot_id });
                    self.show_toast(format!("已删除专属技能 ${slug}"));
                }
                Err(err) => {
                    self.show_toast(format!("删除专属技能失败: {err}"));
                }
            },
            BridgeEvent::BotConnectorsLoaded {
                host_id,
                bot_id,
                result,
            } => match result {
                Ok(list) => {
                    if let Some((ref ch, ref cb, ref cid, _)) = self.bots.confirm_delete_connector
                        && ch == &host_id
                        && cb == &bot_id
                        && !list.connectors.iter().any(|c| &c.id == cid)
                    {
                        self.bots.confirm_delete_connector = None;
                    }
                    self.store
                        .bots_mut()
                        .set_bot_connectors(&host_id, &bot_id, list);
                }
                Err(err) => {
                    self.show_toast(format!("读取连接器列表失败: {err}"));
                }
            },
            BridgeEvent::BotConnectorUpserted {
                host_id,
                bot_id,
                draft_submit_gen,
                result,
            } => {
                let is_selected =
                    self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()));
                let matches_active_draft = is_selected
                    && draft_submit_gen.is_some()
                    && draft_submit_gen == Some(self.bots.connector_draft_gen);
                if matches_active_draft {
                    self.bots.connector_draft.submitting = false;
                }
                match result {
                    Ok(connector) => {
                        let name = connector.name.clone();
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotConnectorChanged {
                                connector,
                                removed: false,
                            },
                        );
                        if matches_active_draft {
                            self.bots.reset_connector_draft();
                        }
                        self.send_bridge(BridgeCommand::BotConnectorList {
                            host_id: host_id.clone(),
                            bot_id: bot_id.clone(),
                        });
                        self.on_bot_connector_host_event(&host_id, &bot_id);
                        self.refresh_bot_items_after_channel_purge(
                            &host_id,
                            std::slice::from_ref(&bot_id),
                        );
                        self.show_toast(format!("已保存连接器「{name}」"));
                    }
                    Err(err) => {
                        if matches_active_draft {
                            self.bots.connector_draft.error = Some(err.clone());
                        }
                        self.show_toast(format!("保存连接器失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotConnectorDeleted {
                host_id,
                bot_id,
                result,
            } => match result {
                Ok(_) => {
                    self.send_bridge(BridgeCommand::BotConnectorList {
                        host_id: host_id.clone(),
                        bot_id: bot_id.clone(),
                    });
                    self.send_bridge(BridgeCommand::BotConnectorEvents {
                        host_id: host_id.clone(),
                        bot_id: bot_id.clone(),
                    });
                    self.refresh_bot_items_after_channel_purge(
                        &host_id,
                        std::slice::from_ref(&bot_id),
                    );
                    self.show_toast("已删除连接器");
                }
                Err(err) => {
                    self.show_toast(format!("删除连接器失败: {err}"));
                }
            },
            BridgeEvent::BotConnectorTested {
                host_id,
                bot_id,
                connector_id,
                result,
            } => {
                self.bots
                    .testing_connector_ids
                    .remove(&(host_id.clone(), connector_id));
                match result {
                    Ok(res) => {
                        self.send_bridge(BridgeCommand::BotConnectorList {
                            host_id: host_id.clone(),
                            bot_id: bot_id.clone(),
                        });
                        self.send_bridge(BridgeCommand::BotConnectorEvents { host_id, bot_id });
                        if res.ok {
                            self.show_toast(format!("连接测试成功：{}", res.message));
                        } else {
                            self.show_toast(format!("连接测试未通过：{}", res.message));
                        }
                    }
                    Err(err) => {
                        self.show_toast(format!("连接测试失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotConnectorEventsLoaded {
                host_id,
                bot_id,
                result,
            } => match result {
                Ok(events) => {
                    self.store
                        .bots_mut()
                        .set_bot_connector_events(&host_id, &bot_id, events);
                }
                Err(err) => {
                    self.show_toast(format!("读取连接器日志失败: {err}"));
                }
            },
            BridgeEvent::BotConnectorPairingsLoaded {
                host_id,
                bot_id,
                result,
            } => match result {
                Ok(requests) => {
                    self.store
                        .bots_mut()
                        .set_host_pairings(&host_id, bot_id.as_ref(), requests);
                }
                Err(err) => {
                    self.show_toast(format!("读取私聊配对列表失败: {err}"));
                }
            },
            BridgeEvent::BotConnectorPairingResolved {
                host_id,
                code,
                approve,
                result,
            } => {
                self.bots
                    .resolving_pairing_codes
                    .remove(&(host_id.clone(), code));
                match result {
                    Ok(res) => {
                        let bot_id = res.request.bot_id.clone();
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotConnectorPairingChanged {
                                request: res.request,
                            },
                        );
                        self.send_bridge(BridgeCommand::BotConnectorList {
                            host_id: host_id.clone(),
                            bot_id: bot_id.clone(),
                        });
                        self.send_bridge(BridgeCommand::BotConnectorPairingList {
                            host_id,
                            bot_id: None,
                            connector_id: None,
                        });
                        self.show_toast(if approve {
                            "已批准私聊配对并加入发送者白名单"
                        } else {
                            "已拒绝该私聊配对请求"
                        });
                    }
                    Err(err) => {
                        self.show_toast(format!("处理私聊配对失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotChannelsLoaded {
                host_id,
                request_gen,
                result,
            } => {
                let expected_gen = self
                    .bots
                    .channel_list_gen
                    .get(&host_id)
                    .copied()
                    .unwrap_or(0);
                if request_gen < expected_gen {
                    return None;
                }
                match result {
                    Ok(channels) => {
                        self.store.bots_mut().set_host_channels(&host_id, channels);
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
                    Err(err) => {
                        self.show_toast(format!("读取群聊频道失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotChannelCreated {
                host_id,
                draft_submit_gen,
                result,
            } => {
                let matches_draft = draft_submit_gen == self.bots.channel_create_draft_gen;
                if matches_draft {
                    self.bots.channel_create_draft.submitting = false;
                }
                match result {
                    Ok(channel) => {
                        let cid = channel.id.clone();
                        let name = channel.name.clone();
                        self.bump_bot_channel_list_gen(&host_id);
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotChannelChanged {
                                channel,
                                removed: false,
                            },
                        );
                        if matches_draft {
                            self.bots.channel_create_draft = BotChannelCreateDraft::default();
                            self.bots.channel_create_draft_gen =
                                self.bots.channel_create_draft_gen.wrapping_add(1);
                            self.select_bot_channel(host_id, cid);
                        }
                        self.show_toast(format!("已创建群聊频道「#{name}」"));
                    }
                    Err(err) => {
                        if matches_draft {
                            self.bots.channel_create_draft.error = Some(err.clone());
                        }
                        self.show_toast(format!("创建群聊频道失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotChannelUpdated { host_id, result } => match result {
                Ok(channel) => {
                    let channel_id = channel.id.clone();
                    let prev_channel = self.store.bots().channel(&host_id, &channel_id).cloned();
                    let removed_members: Vec<BotId> = prev_channel
                        .as_ref()
                        .map(|prev| {
                            prev.member_bot_ids
                                .iter()
                                .filter(|bid| !channel.member_bot_ids.contains(bid))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    self.bump_bot_channel_list_gen(&host_id);
                    self.store.bots_mut().apply_event(
                        &host_id,
                        &HostEvent::BotChannelChanged {
                            channel,
                            removed: false,
                        },
                    );
                    // R8-P2-8 / R9-P2-7: Sync clean name/topic editors from the POST-apply store
                    // state so stale out-of-order responses discarded by `is_channel_strictly_newer`
                    // never roll back `channel_name_edit` / `channel_topic_edit`, while preserving
                    // unsaved user edits during member/coordinator toggles.
                    let is_sel = self.bots.selected_channel.as_ref()
                        == Some(&(host_id.clone(), channel_id.clone()));
                    if is_sel
                        && let Some(committed) =
                            self.store.bots().channel(&host_id, &channel_id).cloned()
                    {
                        let prev_name = prev_channel.as_ref().map(|c| c.name.as_str());
                        let prev_topic = prev_channel.as_ref().map(|c| c.topic.as_str());
                        if prev_name.is_none_or(|p| self.bots.channel_name_edit.text == p)
                            || self.bots.channel_name_edit.text.trim() == committed.name
                        {
                            self.bots.channel_name_edit.replace_text(&committed.name);
                        }
                        if prev_topic.is_none_or(|p| self.bots.channel_topic_edit.text == p)
                            || self.bots.channel_topic_edit.text.trim() == committed.topic
                        {
                            self.bots.channel_topic_edit.replace_text(&committed.topic);
                        }
                    }
                    if !removed_members.is_empty() {
                        self.refresh_bot_items_after_channel_purge(&host_id, &removed_members);
                    }
                    self.show_toast("已更新频道设置");
                }
                Err(err) => {
                    self.show_toast(format!("更新频道设置失败: {err}"));
                }
            },
            BridgeEvent::BotChannelDeleted {
                host_id,
                channel_id,
                result,
            } => match result {
                Ok(_) => {
                    let affected_bots: Vec<BotId> = self
                        .store
                        .bots()
                        .channel(&host_id, &channel_id)
                        .map(|ch| ch.member_bot_ids.clone())
                        .unwrap_or_default();
                    self.bump_bot_channel_list_gen(&host_id);
                    if let Some(ch) = self.store.bots().channel(&host_id, &channel_id).cloned() {
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotChannelChanged {
                                channel: ch,
                                removed: true,
                            },
                        );
                    } else {
                        self.store
                            .bots_mut()
                            .mark_channel_deleted(&host_id, &channel_id);
                    }
                    self.bots
                        .channel_pending_bots
                        .remove(&(host_id.clone(), channel_id.clone()));
                    if self.bots.selected_channel.as_ref()
                        == Some(&(host_id.clone(), channel_id.clone()))
                    {
                        self.bots.selected_channel = None;
                        self.channel_workbench.open = false;
                        self.channel_workbench.maximized = false;
                        self.bots.channel_delete_confirm_open = false;
                    }
                    self.request_bot_channel_list(host_id.clone());
                    self.refresh_bot_items_after_channel_purge(&host_id, &affected_bots);
                    self.show_toast("已删除群聊频道");
                }
                Err(err) => {
                    self.show_toast(format!("删除群聊频道失败: {err}"));
                }
            },
            BridgeEvent::BotChannelMessagesLoaded {
                host_id,
                channel_id,
                before_message_id,
                result,
            } => {
                let is_older = before_message_id.is_some();
                if is_older {
                    self.bots
                        .channel_loading_older
                        .remove(&(host_id.clone(), channel_id.clone()));
                    if self
                        .store
                        .bots()
                        .channel_next_before_message_id(&host_id, &channel_id)
                        != before_message_id.as_ref()
                    {
                        return None;
                    }
                }
                match result {
                    Ok(page) => {
                        if is_older
                            && self.bots.selected_channel.as_ref()
                                == Some(&(host_id.clone(), channel_id.clone()))
                        {
                            self.bots.channel_stick_bottom = false;
                        }
                        self.store.bots_mut().merge_channel_messages_page(
                            &host_id,
                            &channel_id,
                            page.messages,
                            page.has_more,
                            page.next_before_message_id,
                            is_older,
                        );
                    }
                    Err(err) => {
                        self.show_toast(format!("读取频道消息失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotChannelSent {
                host_id,
                channel_id,
                text,
                explicit_mention_bot_ids,
                result,
            } => {
                self.bots
                    .channel_sending
                    .remove(&(host_id.clone(), channel_id.clone()));
                match result {
                    Ok(res) => {
                        let sent_msg_id = res.message.id.clone();
                        let sent_created_at = res.message.created_at.clone();
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotChannelMessageAppended {
                                message: res.message,
                            },
                        );
                        for dispatch in &res.dispatches {
                            self.store.bots_mut().apply_event(
                                &host_id,
                                &HostEvent::BotChannelDispatchChanged {
                                    dispatch: dispatch.clone(),
                                },
                            );
                        }
                        if !res.dispatched_bot_ids.is_empty() {
                            let existing_msgs =
                                self.store.bots().channel_messages(&host_id, &channel_id);
                            let already_replied: Vec<BotId> = res
                                .dispatched_bot_ids
                                .iter()
                                .filter(|bid| {
                                    existing_msgs.iter().any(|m| {
                                        m.id != sent_msg_id
                                            && m.author_bot_id.as_ref() == Some(*bid)
                                            && m.created_at >= sent_created_at
                                    })
                                })
                                .cloned()
                                .collect();
                            let entry = self
                                .bots
                                .channel_pending_bots
                                .entry((host_id.clone(), channel_id.clone()))
                                .or_default();
                            for bid in &res.dispatched_bot_ids {
                                if !already_replied.contains(bid) && !entry.contains(bid) {
                                    entry.push(bid.clone());
                                }
                            }
                            if entry.is_empty() {
                                self.bots
                                    .channel_pending_bots
                                    .remove(&(host_id.clone(), channel_id.clone()));
                            }
                        }
                        // BOT-05: Surface skipped/failed reasons even on PARTIAL failures!
                        if !res.skipped_reasons.is_empty() {
                            let summary = if res.skipped_reasons.len() == 1 {
                                res.skipped_reasons[0].clone()
                            } else {
                                format!(
                                    "{}（另有 {} 项状态提示）",
                                    res.skipped_reasons[0],
                                    res.skipped_reasons.len() - 1
                                )
                            };
                            self.show_toast(summary);
                        }
                    }
                    Err(err) => {
                        let ch_key = (host_id, channel_id);
                        if !text.is_empty() {
                            if self.bots.selected_channel.as_ref() == Some(&ch_key) {
                                if self.bots.channel_composer_edit.text.trim().is_empty() {
                                    self.bots.channel_composer_edit.replace_text(&text);
                                    self.bots
                                        .channel_composer_edit
                                        .set_caret(self.bots.channel_composer_edit.text.len());
                                    self.bots.channel_explicit_mentions = explicit_mention_bot_ids;
                                    self.save_active_channel_draft();
                                    self.persist_ui_prefs();
                                }
                            } else {
                                let saved_empty = self
                                    .bots
                                    .channel_drafts
                                    .get(&ch_key)
                                    .is_none_or(|(t, _)| t.trim().is_empty());
                                if saved_empty {
                                    self.bots
                                        .channel_drafts
                                        .insert(ch_key, (text, explicit_mention_bot_ids));
                                    self.persist_ui_prefs();
                                }
                            }
                        }
                        self.show_toast(format!("发送群聊消息失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotChannelRetried {
                host_id,
                channel_id,
                message_id,
                result,
            } => {
                self.bots.channel_retrying.remove(&(
                    host_id.clone(),
                    channel_id.clone(),
                    message_id,
                ));
                match result {
                    Ok(res) => {
                        let mut restarted = 0usize;
                        for dispatch in res.dispatches {
                            if !dispatch.status.is_terminal() {
                                restarted += 1;
                            }
                            self.store.bots_mut().apply_event(
                                &host_id,
                                &HostEvent::BotChannelDispatchChanged { dispatch },
                            );
                        }
                        if restarted > 0 {
                            self.show_toast(format!("已重新派发 {restarted} 位未完成的 Bot"));
                        } else {
                            self.show_toast("当前消息没有需要重试的失败或中断任务");
                        }
                    }
                    Err(err) => {
                        self.show_toast(format!("重试群聊派发失败: {err}"));
                    }
                }
            }
            BridgeEvent::BotTopicCreated {
                host_id,
                bot_id,
                result,
            } => {
                self.bots.starting_new_topic = false;
                match result {
                    Ok(res) => {
                        let prev_draft_key = self
                            .bots
                            .active_draft_key
                            .clone()
                            .or_else(|| self.current_bot_draft_key());
                        let archived_prev = res.archived_topic.is_some();
                        let new_tid = res.home_thread_id.clone();
                        if let Some(archived) = res.archived_topic {
                            self.store.bots_mut().apply_event(
                                &host_id,
                                &HostEvent::BotTaskChanged { task: archived },
                            );
                        }
                        self.store.bots_mut().apply_event(
                            &host_id,
                            &HostEvent::BotChanged {
                                bot: res.bot,
                                removed: false,
                            },
                        );
                        if self.bots.selected_bot.as_ref()
                            == Some(&(host_id.clone(), bot_id.clone()))
                        {
                            let new_key = (host_id.clone(), bot_id.clone(), new_tid.clone());
                            if let Some(old_key) = prev_draft_key
                                && old_key != new_key
                            {
                                self.bots.active_draft_key = Some(old_key);
                                self.save_active_bot_thread_draft();
                            }
                            self.bots.active_side_thread_id = None;
                            self.bot_workbench = None;
                            self.bots.chat_stick_bottom = true;
                            self.bots.highlighted_message_key = None;
                            self.load_bot_thread_draft(&new_key);
                            self.persist_ui_prefs();
                            if self.host_bridge.is_some() {
                                self.send_bridge(BridgeCommand::ThreadOpen {
                                    host_id,
                                    thread_id: new_tid,
                                    after_seq: None,
                                });
                            }
                        }
                        self.show_toast(if archived_prev {
                            "已开启新话题，原主对话已归档至「已归档」可随时回访"
                        } else {
                            "当前已是全新的空白话题"
                        });
                    }
                    Err(err) => {
                        self.show_toast(format!("开启新话题失败: {err}"));
                    }
                }
            }
            other => return Some(other),
        }
        None
    }

    // -----------------------------------------------------------------------
    // Bot Chat Sending, Multi-Host Safe Queueing & Native `run.steer`
    // -----------------------------------------------------------------------

    /// Sends the Bot chat composer's current prompt (plus reply quote, images, and attached skills)
    /// into the active Bot thread, honoring `RunningSendMode::Queue` vs `RunningSendMode::Steer`
    /// while preserving target `(host_id, bot_id)` ownership and image attachments.
    pub fn send_bot_chat_message(&mut self) {
        if self.is_active_bot_thread_archived() {
            return;
        }
        let raw_text = self.bots.chat_composer_edit.text.trim().to_owned();
        let has_images = !self.bots.composer_images.is_empty();
        let has_skills = !self.bots.composer_skills.is_empty();
        if raw_text.is_empty() && !has_images && !has_skills {
            return;
        }
        let Some((bot_host_id, bot_id)) = self.bots.selected_bot.clone() else {
            self.show_toast("请先选择一个 Bot");
            return;
        };
        let Some((host_id, thread_id)) = self.active_bot_thread_id() else {
            self.show_toast("请先选择一个 Bot");
            return;
        };

        // P1-5 defense-in-depth: if the live composer was still bound to an earlier thread/topic
        // (for instance during a remote `bot.topic.new` race), save it back to the old topic and
        // rebind to the new topic instead of silently submitting the old draft into the new topic.
        let target_key = (host_id.clone(), bot_id.clone(), thread_id.clone());
        if let Some(bound_key) = self.bots.active_draft_key.clone()
            && bound_key != target_key
        {
            self.save_active_bot_thread_draft();
            self.load_bot_thread_draft(&target_key);
            self.persist_ui_prefs();
            self.show_toast("检测到话题已切换，原草稿已自动保存到旧话题，未误发到新话题");
            return;
        }
        self.bots.active_draft_key = Some(target_key.clone());
        let is_running = self.is_active_bot_thread_running();
        if !is_running {
            self.consume_failed_send_for_composer(&target_key);
        }

        let saved_quote = self.bots.reply_quote.take();
        let text = if let Some(ref quote) = saved_quote {
            let clean_quote = quote.preview.replace('\n', " ");
            format!("> 回复 {}：{clean_quote}\n\n{raw_text}", quote.author_name)
        } else {
            raw_text.clone()
        };

        let explicit_skills = std::mem::take(&mut self.bots.composer_skills);
        let mut skill_refs = explicit_skills.clone();
        // Merge any Bot-pinned skills enabled in the Skills drawer subpage (deduplicated).
        // P1 #27: Read global skills scoped to `bot_host_id` (NOT local `self.settings.skills`).
        if let Some(enabled) = self
            .bots
            .enabled_skill_ids_by_bot
            .get(&(bot_host_id.clone(), bot_id.clone()))
        {
            for skill in self.global_skills_for_host(&bot_host_id) {
                if enabled.contains(&skill.id) && !skill_refs.iter().any(|r| r.id == skill.id) {
                    skill_refs.push(SkillRef {
                        id: skill.id.clone(),
                        name: skill.name.clone(),
                    });
                }
            }
        }
        let images_draft = std::mem::take(&mut self.bots.composer_images);

        self.bots.chat_composer_edit.replace_text("");
        self.bots.thread_drafts.remove(&target_key);
        self.bots.chat_stick_bottom = true;
        self.close_all_bot_popovers();
        self.persist_ui_prefs();

        if is_running {
            let queued_item = BotQueuedMessage {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
                text,
                skill_refs,
                images: images_draft,
            };
            match self.bots.busy_message_mode {
                RunningSendMode::Queue => {
                    self.bots
                        .queued_messages
                        .entry((host_id, thread_id))
                        .or_default()
                        .push(queued_item);
                    self.show_toast("已加入待发队列，当前回复完成后自动发送");
                    return;
                }
                RunningSendMode::Steer => {
                    self.start_bot_steer_message(thread_id, queued_item);
                    return;
                }
            }
        }

        self.dispatch_bot_chat_payload_with_snapshot(
            host_id,
            bot_id,
            thread_id,
            text,
            raw_text,
            saved_quote,
            explicit_skills,
            images_draft,
        );
    }

    /// Retries a previously failed Bot turn on its original `(host_id, bot_id, thread_id)`
    /// without clobbering any in-progress draft in the composer.
    pub fn retry_bot_turn_message(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        text: String,
        skill_refs: Vec<SkillRef>,
    ) {
        if self.is_bot_thread_archived(&host_id, &bot_id, &thread_id) {
            self.show_toast("该侧线程已归档，请先恢复后再重试");
            return;
        }
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() && skill_refs.is_empty() {
            return;
        }
        if self.is_thread_running(&thread_id.0) {
            self.bots
                .queued_messages
                .entry((host_id.clone(), thread_id))
                .or_default()
                .push(BotQueuedMessage {
                    host_id,
                    bot_id,
                    text: trimmed,
                    skill_refs,
                    images: Vec::new(),
                });
            self.show_toast("当前回合仍在运行，已将重试消息加入待发队列");
            return;
        }
        self.bots.chat_stick_bottom = true;
        self.dispatch_bot_chat_payload(host_id, bot_id, thread_id, trimmed, skill_refs, Vec::new());
    }

    /// Copies a failed turn's original prompt back into the active Bot composer without losing any
    /// text the user has already started typing.
    pub fn restore_bot_turn_to_composer(&mut self, text: String, skill_refs: Vec<SkillRef>) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let current = self.bots.chat_composer_edit.text.trim().to_owned();
            let merged = if current.is_empty() {
                trimmed.to_owned()
            } else if current.contains(trimmed) {
                current
            } else {
                format!("{current}\n\n{trimmed}")
            };
            self.bots.chat_composer_edit.replace_text(&merged);
            self.bots
                .chat_composer_edit
                .set_caret(self.bots.chat_composer_edit.text.len());
        }
        for sr in skill_refs {
            if !self
                .bots
                .composer_skills
                .iter()
                .any(|existing| existing.id == sr.id)
            {
                self.bots.composer_skills.push(sr);
            }
        }
        self.show_toast("已将原消息填回输入框");
    }

    fn is_bot_thread_archived(
        &self,
        host_id: &HostId,
        bot_id: &BotId,
        thread_id: &ThreadId,
    ) -> bool {
        self.store
            .bots()
            .tasks_for_bot(host_id, bot_id)
            .iter()
            .any(|t| &t.thread_id == thread_id && t.state == BotTaskState::Archived)
    }

    pub(crate) fn dispatch_bot_chat_payload(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        text: String,
        skill_refs: Vec<SkillRef>,
        images_draft: Vec<crate::composer::ComposerImageDraft>,
    ) {
        self.dispatch_bot_chat_payload_with_snapshot(
            host_id,
            bot_id,
            thread_id,
            text.clone(),
            text,
            None,
            skill_refs,
            images_draft,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dispatch_bot_chat_payload_with_snapshot(
        &mut self,
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        text: String,
        raw_text: String,
        reply_quote: Option<crate::bots_types::BotReplyQuote>,
        explicit_skills: Vec<SkillRef>,
        images_draft: Vec<crate::composer::ComposerImageDraft>,
    ) {
        let mut skill_refs = explicit_skills.clone();
        if let Some(enabled) = self
            .bots
            .enabled_skill_ids_by_bot
            .get(&(host_id.clone(), bot_id.clone()))
        {
            for skill in self.global_skills_for_host(&host_id) {
                if enabled.contains(&skill.id) && !skill_refs.iter().any(|r| r.id == skill.id) {
                    skill_refs.push(SkillRef {
                        id: skill.id.clone(),
                        name: skill.name.clone(),
                    });
                }
            }
        }
        let upload_images: Vec<UploadImagePayload> = images_draft
            .iter()
            .map(|img| UploadImagePayload {
                local_id: img.local_id,
                file_name: img.file_name.clone(),
                mime_type: img.mime_type.clone(),
                bytes: Arc::clone(&img.bytes),
            })
            .collect();

        if self.host_bridge.is_some() {
            let assistant = (host_id.clone(), bot_id.clone());
            let selection = self
                .bots
                .topic_models
                .get(&(host_id.clone(), bot_id.clone(), thread_id.clone()))
                .or_else(|| {
                    self.bots
                        .pending_default_models
                        .get(&assistant)
                        .map(|(_, choice)| choice)
                })
                .cloned();
            // The host owns the saved default model and effort, even before BotDetail arrives.
            let instance_id = selection
                .as_ref()
                .map(|choice| choice.instance_id.clone())
                .or_else(|| {
                    self.bot_default_model(&host_id, &bot_id)
                        .map(|choice| choice.instance_id)
                });
            let local_send_id = self.next_local_send_id;
            self.next_local_send_id = self.next_local_send_id.saturating_add(1);
            self.bots.pending_bot_sends.insert(
                local_send_id,
                crate::bots_types::BotPendingSendSnapshot {
                    send_id: local_send_id,
                    host_id: host_id.clone(),
                    bot_id,
                    thread_id: thread_id.clone(),
                    raw_text,
                    reply_quote,
                    skills: explicit_skills,
                    images: images_draft,
                    error: None,
                },
            );
            self.send_bridge(BridgeCommand::RunStart {
                local_send_id,
                host_id,
                thread_id,
                text,
                instance_id,
                model_id: selection
                    .as_ref()
                    .and_then(|choice| choice.model_id.clone()),
                effort: selection.and_then(|choice| choice.effort),
                permission_mode: None,
                plan_mode: None,
                images: upload_images,
                skill_refs,
            });
        } else {
            let tl = self.store.timeline_mut(&thread_id);
            let next_seq = tl.latest_seq.saturating_add(1);
            tl.apply_event(ThreadEvent {
                seq: next_seq,
                thread_id: thread_id.clone(),
                run_id: None,
                created_at: chrono::Utc::now().to_rfc3339(),
                payload: ThreadEventPayload::MessageUser {
                    text,
                    attachments: Vec::new(),
                    skill_refs,
                },
            });
        }
    }

    fn start_bot_steer_message(&mut self, thread_id: ThreadId, item: BotQueuedMessage) {
        let key = (item.host_id.clone(), thread_id.clone());
        if let Some(host_name) = self
            .host_meta(&item.host_id.0)
            .filter(|h| !h.online)
            .map(|h| h.name.clone())
        {
            self.bots
                .queued_messages
                .entry(key)
                .or_default()
                .insert(0, item);
            self.show_toast(format!("主机「{host_name}」当前离线，已暂存至待发队列"));
            return;
        }

        self.bots.user_interrupted_threads.remove(&key);
        let local_steer_id = self.allocate_follow_up_id();
        let upload_images: Vec<UploadImagePayload> = item
            .images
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
            .timeline(&thread_id)
            .and_then(|tl| tl.active_run.as_ref().map(|r| r.id.clone()));
        let host_id = item.host_id.clone();
        let text = item.text.clone();
        let skill_refs = item.skill_refs.clone();
        self.bots
            .pending_steer_inflight
            .insert(local_steer_id, (thread_id.clone(), item));
        self.send_bridge(BridgeCommand::RunSteer {
            local_steer_id,
            host_id,
            thread_id,
            run_id,
            text,
            images: upload_images,
            skill_refs,
        });
    }

    /// Handles `BridgeEvent::RunSteerOutcome` for in-flight Bot steers; returns `true` if the
    /// `local_steer_id` belonged to a Bot thread.
    pub(crate) fn try_handle_bot_run_steer_outcome(
        &mut self,
        local_steer_id: u64,
        steered: bool,
        error: Option<&str>,
    ) -> bool {
        let Some((thread_id, item)) = self.bots.pending_steer_inflight.remove(&local_steer_id)
        else {
            return false;
        };
        let key = (item.host_id.clone(), thread_id.clone());
        if let Some(err) = error {
            self.bots
                .queued_messages
                .entry(key)
                .or_default()
                .insert(0, item);
            self.show_toast(err.to_owned());
            return true;
        }
        if steered {
            self.show_toast("已实时插话到当前回合");
            return true;
        }
        // Native mid-turn steering unavailable: dispatch immediately if idle, or gracefully
        // interrupt the running turn and drain `pending_steer_after_interrupt` upon completion.
        let still_running = self
            .store
            .timeline(&thread_id)
            .is_some_and(|tl| tl.active_run.is_some());
        if !still_running {
            self.dispatch_bot_chat_payload(
                item.host_id,
                item.bot_id,
                thread_id,
                item.text,
                item.skill_refs,
                item.images,
            );
            return true;
        }
        let host_id = item.host_id.clone();
        if let Some(previous) = self
            .bots
            .pending_steer_after_interrupt
            .insert(key.clone(), item)
        {
            self.bots
                .queued_messages
                .entry(key)
                .or_default()
                .insert(0, previous);
        }
        let run_id = self
            .store
            .timeline(&thread_id)
            .and_then(|tl| tl.active_run.as_ref().map(|r| r.id.clone()));
        self.send_bridge(BridgeCommand::RunInterrupt {
            host_id,
            thread_id,
            run_id,
        });
        self.show_toast("正在中断当前回合以发送插话…");
        true
    }

    /// Drains either a pending steer-after-interrupt or the front queued Bot message strictly for
    /// `(host_id, thread_id)`, always routing to the item's captured `(host_id, bot_id)` with its
    /// original attachments and skill refs (never consulting `self.bots.selected_bot`).
    pub(crate) fn handle_bot_thread_run_terminal(
        &mut self,
        host_id: &HostId,
        thread_id: &ThreadId,
        completed_cleanly: bool,
    ) {
        let key = (host_id.clone(), thread_id.clone());

        // 1. Steer fallback waiting for `run.interrupt` always dispatches immediately.
        if let Some(steer_item) = self.bots.pending_steer_after_interrupt.remove(&key) {
            self.bots.user_interrupted_threads.remove(&key);
            self.dispatch_bot_chat_payload(
                steer_item.host_id,
                steer_item.bot_id,
                thread_id.clone(),
                steer_item.text,
                steer_item.skill_refs,
                steer_item.images,
            );
            return;
        }

        let user_stopped = self.bots.user_interrupted_threads.remove(&key);
        if !completed_cleanly || user_stopped {
            if self
                .bots
                .queued_messages
                .get(&key)
                .is_some_and(|q| !q.is_empty())
                && self.active_bot_thread_id().as_ref() == Some(&key)
            {
                self.show_toast("已保留待发队列中的消息");
            }
            return;
        }

        let still_busy = self
            .store
            .timeline(thread_id)
            .is_some_and(|tl| tl.active_run.is_some() || !tl.pending_requests.is_empty());
        if still_busy {
            return;
        }

        let next = self.bots.queued_messages.get_mut(&key).and_then(|q| {
            if q.is_empty() {
                None
            } else {
                Some(q.remove(0))
            }
        });
        if self
            .bots
            .queued_messages
            .get(&key)
            .is_some_and(Vec::is_empty)
        {
            self.bots.queued_messages.remove(&key);
        }
        let Some(item) = next else {
            return;
        };

        if let Some(host_name) = self
            .host_meta(&item.host_id.0)
            .filter(|h| !h.online)
            .map(|h| h.name.clone())
        {
            self.bots
                .queued_messages
                .entry(key)
                .or_default()
                .insert(0, item);
            self.show_toast(format!("主机「{host_name}」当前离线，已保留待发消息"));
            return;
        }

        self.dispatch_bot_chat_payload(
            item.host_id,
            item.bot_id,
            thread_id.clone(),
            item.text,
            item.skill_refs,
            item.images,
        );
    }

    /// Cancels a queued message waiting behind an active Bot run.
    pub fn cancel_bot_queued_message(
        &mut self,
        host_id: &HostId,
        thread_id: &ThreadId,
        idx: usize,
    ) {
        let key = (host_id.clone(), thread_id.clone());
        if let Some(q) = self.bots.queued_messages.get_mut(&key)
            && idx < q.len()
        {
            let _ = q.remove(idx);
            if q.is_empty() {
                self.bots.queued_messages.remove(&key);
            }
        }
    }

    /// Interrupts the active run on the currently viewed Bot thread (preserving queued messages).
    pub fn interrupt_bot_chat_run(&mut self) {
        let Some((host_id, thread_id)) = self.active_bot_thread_id() else {
            return;
        };
        let key = (host_id.clone(), thread_id.clone());
        self.bots.user_interrupted_threads.insert(key.clone());
        if let Some(pending_steer) = self.bots.pending_steer_after_interrupt.remove(&key) {
            self.bots
                .queued_messages
                .entry(key)
                .or_default()
                .insert(0, pending_steer);
        }
        let run_id = self
            .store
            .timeline(&thread_id)
            .and_then(|tl| tl.active_run.as_ref().map(|r| r.id.clone()));
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::RunInterrupt {
                host_id,
                thread_id,
                run_id,
            });
            self.show_toast("正在停止当前运行…");
        }
    }

    // -----------------------------------------------------------------------
    // Pillar 1: Auto-Learning, Memory Review, Re-add Guard & Bot Skills
    // -----------------------------------------------------------------------

    /// Triggers incremental Auto-Learning review (memory + optional skill distillation) for the
    /// currently selected Bot.
    pub fn review_bot_learnings(&mut self, include_skills: bool) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let key = (host_id.clone(), bot_id.clone());
        if self.bots.learning_reviewing.contains(&key) {
            return;
        }
        if self.host_bridge.is_some() {
            self.bots.learning_reviewing.insert(key);
            self.send_bridge(BridgeCommand::BotLearningReview {
                host_id,
                bot_id,
                include_skills,
            });
        } else {
            self.show_toast("已完成离线示例复盘，当前提案已为最新");
        }
    }

    /// Approves or rejects a pending learning proposal (recording Re-add Guard on rejection).
    pub fn decide_bot_learning(
        &mut self,
        proposal_id: BotLearningId,
        approve: bool,
        record_readd_guard: bool,
    ) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let busy_key = (host_id.clone(), proposal_id.clone());
        if self.bots.deciding_learning_ids.contains(&busy_key) {
            return;
        }
        if self.host_bridge.is_some() {
            self.bots.deciding_learning_ids.insert(busy_key);
            self.send_bridge(BridgeCommand::BotLearningDecide {
                host_id,
                params: BotLearningDecideParams {
                    bot_id,
                    proposal_id,
                    approve,
                    record_readd_guard,
                    note: None,
                },
            });
        } else if let Some(mut prop) = self
            .store
            .bots()
            .learnings_for_bot(&host_id, &bot_id)
            .iter()
            .find(|p| p.id == proposal_id)
            .cloned()
        {
            prop.status = if approve {
                BotLearningStatus::Approved
            } else {
                BotLearningStatus::Rejected
            };
            if approve {
                match prop.kind {
                    BotLearningKind::MemoryAdd
                    | BotLearningKind::MemoryReplace
                    | BotLearningKind::MemoryRemove => {
                        let existing = self.bots.memory_edit.text.trim_end().to_owned();
                        let next = if existing.is_empty() {
                            format!("- {}", prop.proposed_text)
                        } else {
                            format!("{existing}\n- {}", prop.proposed_text)
                        };
                        self.bots.memory_edit.replace_text(&next);
                    }
                    BotLearningKind::SkillCreate | BotLearningKind::SkillUpdate => {
                        let mut existing: Vec<BotSkillSummary> =
                            self.store.bots().skills_for_bot(&host_id, &bot_id).to_vec();
                        let slug = prop
                            .skill_slug
                            .clone()
                            .unwrap_or_else(|| "distilled-skill".into());
                        existing.retain(|s| s.slug != slug);
                        existing.push(BotSkillSummary {
                            slug,
                            name: prop
                                .title
                                .strip_prefix("技能草案：")
                                .unwrap_or(&prop.title)
                                .to_owned(),
                            description: prop.skill_description.clone().unwrap_or_default(),
                            revision: 1,
                            instructions: prop.proposed_text.clone(),
                            updated_at: "2026-12-06T09:50:00.000Z".into(),
                        });
                        self.store
                            .bots_mut()
                            .set_bot_skills(&host_id, &bot_id, existing);
                    }
                }
                self.show_toast("已批准提案");
            } else {
                let count = self
                    .store
                    .bots()
                    .forgotten_memory_count_for_bot(&host_id, &bot_id);
                let last = self
                    .store
                    .bots()
                    .last_reviewed_at_for_bot(&host_id, &bot_id)
                    .map(str::to_owned);
                let mut rest: Vec<BotLearningProposal> = self
                    .store
                    .bots()
                    .learnings_for_bot(&host_id, &bot_id)
                    .to_vec();
                rest.retain(|p| p.id != proposal_id);
                self.store.bots_mut().set_bot_learnings(
                    &host_id,
                    &bot_id,
                    BotLearningListResult {
                        proposals: rest,
                        forgotten_count: if record_readd_guard {
                            count.saturating_add(1)
                        } else {
                            count
                        },
                        last_reviewed_at: last,
                    },
                );
                self.show_toast("已拒绝并加入防复现保护");
                return;
            }
            self.store
                .bots_mut()
                .apply_event(&host_id, &HostEvent::BotLearningChanged { proposal: prop });
        }
    }

    /// Clears all Re-add Guard fingerprints for the selected Bot.
    pub fn clear_bot_learning_guards(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotLearningClearGuards { host_id, bot_id });
        } else {
            let proposals = self
                .store
                .bots()
                .learnings_for_bot(&host_id, &bot_id)
                .to_vec();
            let last = self
                .store
                .bots()
                .last_reviewed_at_for_bot(&host_id, &bot_id)
                .map(str::to_owned);
            self.store.bots_mut().set_bot_learnings(
                &host_id,
                &bot_id,
                BotLearningListResult {
                    proposals,
                    forgotten_count: 0,
                    last_reviewed_at: last,
                },
            );
            self.show_toast("已清除防复现保护记录");
        }
    }

    /// Opens a confirmation dialog before deleting a Bot-scoped learned skill.
    pub fn request_delete_bot_skill(&mut self, slug: String) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        self.bots.confirm_delete_skill = Some((host_id, bot_id, slug));
    }

    /// Toggles expandable instruction preview for a Bot-scoped learned skill.
    pub fn toggle_bot_skill_expanded(&mut self, slug: String) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let key = (host_id, bot_id, slug);
        if !self.bots.expanded_bot_skill_slugs.remove(&key) {
            self.bots.expanded_bot_skill_slugs.insert(key);
        }
    }

    /// Deletes a Bot-scoped learned skill from `<bot_home>/skills/<slug>/SKILL.md`.
    pub fn delete_bot_skill(&mut self, slug: String) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        self.bots.confirm_delete_skill = None;
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotSkillDelete {
                host_id,
                bot_id,
                slug,
            });
        } else {
            let mut skills = self.store.bots().skills_for_bot(&host_id, &bot_id).to_vec();
            skills.retain(|s| s.slug != slug);
            self.store
                .bots_mut()
                .set_bot_skills(&host_id, &bot_id, skills);
            self.show_toast(format!("已删除专属技能 ${slug}"));
        }
    }

    /// Attaches a Bot-scoped learned skill into the Bot composer's active skill chips.
    pub fn attach_bot_home_skill_to_composer(&mut self, skill: &BotSkillSummary) {
        let id = format!("bot-skill:{}", skill.slug);
        if !self.bots.composer_skills.iter().any(|s| s.id == id) {
            self.bots.composer_skills.push(SkillRef {
                id,
                name: skill.name.clone(),
            });
        }
        self.show_toast(format!("已挂载专属技能「{}」到输入框", skill.name));
    }

    // -----------------------------------------------------------------------
    // Pillar 2: External IM & Webhook Connectors
    // -----------------------------------------------------------------------

    /// Opens the inline connector form pre-populated for editing an existing connector in place
    /// (preserving its `connector_id`, `route_token`, and untouched credentials).
    pub fn edit_bot_connector(&mut self, connector: &BotConnectorSummary) {
        self.bots.confirm_delete_connector = None;
        let mut draft = BotConnectorDraft {
            open: true,
            editing_id: Some(connector.id.clone()),
            kind: connector.kind,
            transport: connector.transport,
            group_mention_only: connector.group_mention_only,
            existing_has_outbound_url: connector.outbound_url_preview.is_some(),
            existing_has_signing_secret: connector.has_signing_secret,
            existing_has_bot_token: connector.has_bot_token,
            existing_has_app_secret: connector.has_app_secret,
            existing_has_app_token: connector.has_app_token,
            original_kind: Some(connector.kind),
            original_has_outbound_url: connector.outbound_url_preview.is_some(),
            original_has_signing_secret: connector.has_signing_secret,
            original_has_bot_token: connector.has_bot_token,
            original_has_app_secret: connector.has_app_secret,
            original_has_app_token: connector.has_app_token,
            auto_reply: connector.auto_reply,
            submitting: false,
            error: None,
            ..BotConnectorDraft::default()
        };
        draft.name_edit.replace_text(&connector.name);
        draft
            .app_id_edit
            .replace_text(connector.app_id.as_deref().unwrap_or(""));
        draft
            .chat_target_edit
            .replace_text(connector.chat_target.as_deref().unwrap_or(""));
        draft
            .allowed_senders_edit
            .replace_text(connector.allowed_senders.join(", "));
        draft
            .mcp_command_edit
            .replace_text(connector.mcp_command.as_deref().unwrap_or(""));
        draft
            .mcp_args_edit
            .replace_text(crate::state::format_shell_args(&connector.mcp_args));
        self.bots.connector_draft_gen = self.bots.connector_draft_gen.wrapping_add(1);
        self.bots.connector_draft = draft;
    }

    /// Submits the inline create/edit connector form in `BotDrawerPage::Connectors`.
    pub fn submit_bot_connector_draft(&mut self) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        if self.bots.connector_draft.submitting {
            return;
        }
        let name = self.bots.connector_draft.name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.bots.connector_draft.error = Some("请填写连接器名称".into());
            return;
        }
        let editing_id = self.bots.connector_draft.editing_id.clone();
        let existing = editing_id.as_ref().and_then(|cid| {
            self.store
                .bots()
                .connectors_for_bot(&host_id, &bot_id)
                .iter()
                .find(|c| &c.id == cid)
                .cloned()
        });
        let enabled = existing.as_ref().is_none_or(|e| e.enabled);
        let kind = self.bots.connector_draft.kind;
        let transport = self.bots.connector_draft.transport;
        let kind_changed = editing_id.is_some()
            && self
                .bots
                .connector_draft
                .original_kind
                .is_some_and(|orig| orig != kind);
        let uses_outbound_url = transport == BotConnectorTransport::Webhook;
        let uses_signing_secret = transport == BotConnectorTransport::Webhook;
        let uses_bot_token = (transport == BotConnectorTransport::Webhook
            && kind != pigcode_protocol::BotConnectorKind::McpChannel)
            || matches!(
                (kind, transport),
                (
                    pigcode_protocol::BotConnectorKind::Telegram
                        | pigcode_protocol::BotConnectorKind::Slack
                        | pigcode_protocol::BotConnectorKind::Discord,
                    BotConnectorTransport::Outbound
                )
            );
        let uses_app_id = matches!(
            (kind, transport),
            (
                pigcode_protocol::BotConnectorKind::Feishu,
                BotConnectorTransport::Outbound
            )
        );
        let uses_app_secret = uses_app_id;
        let uses_app_token = matches!(
            (kind, transport),
            (
                pigcode_protocol::BotConnectorKind::Slack,
                BotConnectorTransport::Outbound
            )
        );
        let uses_mcp = kind == pigcode_protocol::BotConnectorKind::McpChannel
            || transport == BotConnectorTransport::McpPlugin;

        let outbound_url = if uses_outbound_url {
            let raw = self.bots.connector_draft.outbound_url_edit.text.trim();
            (!raw.is_empty()).then(|| raw.to_owned())
        } else {
            None
        };
        let app_id = if !uses_app_id {
            editing_id.is_some().then(String::new)
        } else {
            let raw = self.bots.connector_draft.app_id_edit.text.trim();
            if editing_id.is_some() {
                Some(raw.to_owned())
            } else {
                (!raw.is_empty()).then(|| raw.to_owned())
            }
        };
        let app_secret = if uses_app_secret {
            let raw = self.bots.connector_draft.app_secret_edit.text.trim();
            (!raw.is_empty()).then(|| raw.to_owned())
        } else {
            None
        };
        let app_token = if uses_app_token {
            let raw = self.bots.connector_draft.app_token_edit.text.trim();
            (!raw.is_empty()).then(|| raw.to_owned())
        } else {
            None
        };
        let chat_target = {
            let raw = self.bots.connector_draft.chat_target_edit.text.trim();
            if editing_id.is_some() {
                // Explicit `Some("")` tells Host to clear `chat_target` when emptied during edit.
                Some(raw.to_owned())
            } else {
                (!raw.is_empty()).then(|| raw.to_owned())
            }
        };
        let allowed_senders =
            parse_allowed_senders_input(&self.bots.connector_draft.allowed_senders_edit.text);
        let signing_secret = if uses_signing_secret {
            let raw = self.bots.connector_draft.signing_secret_edit.text.trim();
            (!raw.is_empty()).then(|| raw.to_owned())
        } else {
            None
        };
        let bot_token = if uses_bot_token {
            let raw = self.bots.connector_draft.bot_token_edit.text.trim();
            (!raw.is_empty()).then(|| raw.to_owned())
        } else {
            None
        };
        let mcp_command = if !uses_mcp {
            editing_id.is_some().then(String::new)
        } else {
            let raw = self.bots.connector_draft.mcp_command_edit.text.trim();
            if editing_id.is_some() {
                // P1 #25: Explicit `Some("")` tells Host to clear `mcp_command` when emptied.
                Some(raw.to_owned())
            } else {
                (!raw.is_empty()).then(|| raw.to_owned())
            }
        };
        let mcp_args: Vec<String> = if uses_mcp {
            crate::state::split_shell_args(&self.bots.connector_draft.mcp_args_edit.text)
        } else {
            Vec::new()
        };
        let group_mention_only = self.bots.connector_draft.group_mention_only;
        let orig_has_outbound = self.bots.connector_draft.original_has_outbound_url
            || existing
                .as_ref()
                .is_some_and(|e| e.outbound_url_preview.is_some());
        let orig_has_signing = self.bots.connector_draft.original_has_signing_secret
            || existing.as_ref().is_some_and(|e| e.has_signing_secret);
        let orig_has_bot_token = self.bots.connector_draft.original_has_bot_token
            || existing.as_ref().is_some_and(|e| e.has_bot_token);
        let orig_has_app_secret = self.bots.connector_draft.original_has_app_secret
            || existing.as_ref().is_some_and(|e| e.has_app_secret);
        let orig_has_app_token = self.bots.connector_draft.original_has_app_token
            || existing.as_ref().is_some_and(|e| e.has_app_token);
        let clear_outbound_url = outbound_url.is_none()
            && (self.bots.connector_draft.clear_outbound_url
                || (editing_id.is_some()
                    && orig_has_outbound
                    && (kind_changed || !uses_outbound_url)));
        let clear_signing_secret = signing_secret.is_none()
            && (self.bots.connector_draft.clear_signing_secret
                || (editing_id.is_some()
                    && orig_has_signing
                    && (kind_changed || !uses_signing_secret)));
        let clear_bot_token = bot_token.is_none()
            && (self.bots.connector_draft.clear_bot_token
                || (editing_id.is_some()
                    && orig_has_bot_token
                    && (kind_changed || !uses_bot_token)));
        let clear_app_secret = app_secret.is_none()
            && (self.bots.connector_draft.clear_app_secret
                || (editing_id.is_some()
                    && orig_has_app_secret
                    && (kind_changed || !uses_app_secret)));
        let clear_app_token = app_token.is_none()
            && (self.bots.connector_draft.clear_app_token
                || (editing_id.is_some()
                    && orig_has_app_token
                    && (kind_changed || !uses_app_token)));
        let auto_reply = self.bots.connector_draft.auto_reply;

        // P1 #25: Validate required fields per kind/transport upfront so errors surface inline.
        let has_bot_token = bot_token.is_some()
            || (self.bots.connector_draft.existing_has_bot_token && !clear_bot_token);
        let has_app_secret = app_secret.is_some()
            || (self.bots.connector_draft.existing_has_app_secret && !clear_app_secret);
        let has_app_token = app_token.is_some()
            || (self.bots.connector_draft.existing_has_app_token && !clear_app_token);
        let has_app_id = app_id.as_deref().is_some_and(|s| !s.is_empty());
        let has_mcp_cmd = mcp_command.as_deref().is_some_and(|s| !s.is_empty());
        let validation_err = match (kind, transport) {
            (pigcode_protocol::BotConnectorKind::McpChannel, _)
            | (_, BotConnectorTransport::McpPlugin)
                if !has_mcp_cmd =>
            {
                Some("请填写 MCP 通道插件启动命令")
            }
            (pigcode_protocol::BotConnectorKind::Feishu, BotConnectorTransport::Outbound)
                if !has_app_id || !has_app_secret =>
            {
                Some("飞书出站长连接需填写 App ID 与 App Secret")
            }
            (pigcode_protocol::BotConnectorKind::Telegram, BotConnectorTransport::Outbound)
                if !has_bot_token =>
            {
                Some("Telegram 长轮询需填写 Bot Token")
            }
            (pigcode_protocol::BotConnectorKind::Slack, BotConnectorTransport::Outbound)
                if !has_bot_token || !has_app_token =>
            {
                Some("Slack Socket Mode 需同时填写 Bot Token (xoxb-) 与 App Token (xapp-)")
            }
            (pigcode_protocol::BotConnectorKind::Discord, BotConnectorTransport::Outbound)
                if !has_bot_token =>
            {
                Some("Discord Gateway 需填写 Bot Token")
            }
            _ => None,
        };
        if let Some(msg) = validation_err {
            self.bots.connector_draft.error = Some(msg.to_owned());
            return;
        }

        if self.host_bridge.is_some() {
            self.bots.connector_draft_gen = self.bots.connector_draft_gen.wrapping_add(1);
            let submit_gen = self.bots.connector_draft_gen;
            self.bots.connector_draft.submitting = true;
            self.bots.connector_draft.error = None;
            self.send_bridge(BridgeCommand::BotConnectorUpsert {
                host_id,
                draft_submit_gen: Some(submit_gen),
                params: Box::new(BotConnectorUpsertParams {
                    bot_id,
                    connector_id: editing_id,
                    kind,
                    transport: Some(transport),
                    name,
                    enabled,
                    outbound_url,
                    clear_outbound_url,
                    app_id,
                    app_secret,
                    app_token,
                    clear_app_secret,
                    clear_app_token,
                    chat_target,
                    allowed_senders,
                    group_mention_only,
                    signing_secret,
                    bot_token,
                    clear_signing_secret,
                    clear_bot_token,
                    mcp_command,
                    mcp_args,
                    auto_reply,
                }),
            });
        } else {
            let is_edit = existing.is_some();
            let id = existing
                .as_ref()
                .map(|e| e.id.clone())
                .or(editing_id)
                .unwrap_or_else(|| {
                    BotConnectorId(format!("conn_{}", uuid::Uuid::new_v4().simple()))
                });
            let route_token = existing
                .as_ref()
                .and_then(|e| e.route_token.clone())
                .unwrap_or_else(|| {
                    format!("wh_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
                });
            let base = self
                .store
                .bots()
                .webhook_base_url_for_host(&host_id)
                .unwrap_or("http://127.0.0.1:49210");
            let inbound_url = if transport == BotConnectorTransport::Webhook {
                existing
                    .as_ref()
                    .and_then(|e| e.inbound_url.clone())
                    .or_else(|| Some(format!("{base}/webhooks/{route_token}")))
            } else {
                None
            };
            let resolved_chat_target = chat_target.filter(|s| !s.is_empty());
            let resolved_app_id = app_id.filter(|s| !s.is_empty());
            let summary = BotConnectorSummary {
                id,
                bot_id,
                host_id: host_id.clone(),
                kind,
                transport,
                name: name.clone(),
                enabled,
                route_token: Some(route_token),
                inbound_url,
                outbound_url_preview: if clear_outbound_url {
                    None
                } else {
                    outbound_url.or_else(|| {
                        existing
                            .as_ref()
                            .and_then(|e| e.outbound_url_preview.clone())
                    })
                },
                app_id: resolved_app_id,
                chat_target: resolved_chat_target,
                allowed_senders,
                group_mention_only,
                has_signing_secret: !clear_signing_secret
                    && (signing_secret.is_some()
                        || existing.as_ref().is_some_and(|e| e.has_signing_secret)),
                has_bot_token: !clear_bot_token
                    && (bot_token.is_some() || existing.as_ref().is_some_and(|e| e.has_bot_token)),
                has_app_secret: !clear_app_secret
                    && (app_secret.is_some()
                        || existing.as_ref().is_some_and(|e| e.has_app_secret)),
                has_app_token: !clear_app_token
                    && (app_token.is_some() || existing.as_ref().is_some_and(|e| e.has_app_token)),
                mcp_command: mcp_command.filter(|s| !s.is_empty()),
                mcp_args,
                auto_reply,
                connection_state: if enabled && transport != BotConnectorTransport::Webhook {
                    BotConnectorConnectionState::Connected
                } else {
                    BotConnectorConnectionState::Idle
                },
                connection_error: None,
                pending_pairing_count: existing.as_ref().map_or(0, |e| e.pending_pairing_count),
                last_event_at: existing.as_ref().and_then(|e| e.last_event_at.clone()),
                last_error: existing.as_ref().and_then(|e| e.last_error.clone()),
                created_at: existing
                    .as_ref()
                    .map(|e| e.created_at.clone())
                    .unwrap_or_else(|| "2026-12-06T10:00:00.000Z".into()),
                updated_at: "2026-12-06T10:00:00.000Z".into(),
            };
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotConnectorChanged {
                    connector: summary,
                    removed: false,
                },
            );
            self.bots.reset_connector_draft();
            self.show_toast(if is_edit {
                format!("已更新连接器「{name}」")
            } else {
                format!("已创建连接器「{name}」")
            });
        }
    }

    /// Toggles a connector's `enabled` state (preserving `allowed_senders` and existing config).
    pub fn toggle_bot_connector_enabled(&mut self, connector_id: BotConnectorId, enabled: bool) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let Some(existing) = self
            .store
            .bots()
            .connectors_for_bot(&host_id, &bot_id)
            .iter()
            .find(|c| c.id == connector_id)
            .cloned()
        else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotConnectorUpsert {
                host_id,
                draft_submit_gen: None,
                params: Box::new(BotConnectorUpsertParams {
                    bot_id,
                    connector_id: Some(existing.id),
                    kind: existing.kind,
                    transport: Some(existing.transport),
                    name: existing.name,
                    enabled,
                    outbound_url: None,
                    clear_outbound_url: false,
                    app_id: existing.app_id,
                    app_secret: None,
                    app_token: None,
                    clear_app_secret: false,
                    clear_app_token: false,
                    chat_target: existing.chat_target,
                    allowed_senders: existing.allowed_senders,
                    group_mention_only: existing.group_mention_only,
                    signing_secret: None,
                    bot_token: None,
                    clear_signing_secret: false,
                    clear_bot_token: false,
                    mcp_command: existing.mcp_command,
                    mcp_args: existing.mcp_args,
                    auto_reply: existing.auto_reply,
                }),
            });
        } else {
            let mut updated = existing;
            updated.enabled = enabled;
            updated.connection_state =
                if enabled && updated.transport != BotConnectorTransport::Webhook {
                    BotConnectorConnectionState::Connected
                } else if !enabled {
                    BotConnectorConnectionState::Stopped
                } else {
                    BotConnectorConnectionState::Idle
                };
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotConnectorChanged {
                    connector: updated,
                    removed: false,
                },
            );
        }
    }

    /// Tests connectivity of a configured connector.
    pub fn test_bot_connector(&mut self, connector_id: BotConnectorId) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        let busy_key = (host_id.clone(), connector_id.clone());
        if self.bots.testing_connector_ids.contains(&busy_key) {
            return;
        }
        if self.host_bridge.is_some() {
            self.bots.testing_connector_ids.insert(busy_key);
            self.send_bridge(BridgeCommand::BotConnectorTest {
                host_id,
                bot_id,
                connector_id,
            });
        } else {
            let mut events = self
                .store
                .bots()
                .connector_events_for_bot(&host_id, &bot_id)
                .to_vec();
            events.insert(
                0,
                BotConnectorEventSummary {
                    id: BotConnectorEventId(format!("cev_{}", uuid::Uuid::new_v4().simple())),
                    connector_id,
                    bot_id: bot_id.clone(),
                    host_id: host_id.clone(),
                    direction: BotConnectorDirection::Outbound,
                    status: BotConnectorEventStatus::Delivered,
                    external_event_id: None,
                    sender_label: Some("本地测试".into()),
                    summary: "离线连接测试通过（HTTP 200）".into(),
                    thread_id: None,
                    run_id: None,
                    created_at: "2026-12-06T10:05:00.000Z".into(),
                },
            );
            self.store
                .bots_mut()
                .set_bot_connector_events(&host_id, &bot_id, events);
            self.show_toast("连接测试通过");
        }
    }

    /// Approves or rejects an 8-digit external IM DM pairing request.
    pub fn resolve_bot_connector_pairing(&mut self, host_id: HostId, code: String, approve: bool) {
        let busy_key = (host_id.clone(), code.clone());
        if self.bots.resolving_pairing_codes.contains(&busy_key) {
            return;
        }
        if self.host_bridge.is_some() {
            self.bots.resolving_pairing_codes.insert(busy_key);
            self.send_bridge(BridgeCommand::BotConnectorPairingResolve {
                host_id,
                code,
                approve,
            });
        } else if let Some(mut req) = self
            .store
            .bots()
            .all_pending_pairings()
            .into_iter()
            .find(|r| r.host_id == host_id && r.code == code)
            .cloned()
        {
            req.status = if approve {
                BotConnectorPairingStatus::Approved
            } else {
                BotConnectorPairingStatus::Rejected
            };
            req.resolved_at = Some("2026-12-07T00:00:00Z".into());
            let cid = req.connector_id.clone();
            let bid = req.bot_id.clone();
            let sender = req.sender_id.clone();
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotConnectorPairingChanged { request: req },
            );
            if approve
                && let Some(mut conn) = self
                    .store
                    .bots()
                    .connectors_for_bot(&host_id, &bid)
                    .iter()
                    .find(|c| c.id == cid)
                    .cloned()
            {
                if !conn.allowed_senders.contains(&sender) {
                    conn.allowed_senders.push(sender);
                }
                conn.pending_pairing_count = conn.pending_pairing_count.saturating_sub(1);
                self.store.bots_mut().apply_event(
                    &host_id,
                    &HostEvent::BotConnectorChanged {
                        connector: conn,
                        removed: false,
                    },
                );
            }
            self.show_toast(if approve {
                "已批准私聊配对并加入发送者白名单"
            } else {
                "已拒绝该私聊配对请求"
            });
        }
    }

    fn alloc_bot_list_req_gen(&mut self) -> u64 {
        self.bots.next_bot_list_req_gen = self.bots.next_bot_list_req_gen.saturating_add(1);
        self.bots.next_bot_list_req_gen
    }

    /// Invalidates any earlier in-flight `BotChannelList` responses for `host_id` after a local or
    /// live channel mutation, disconnect, or `HostHydrated` snapshot.
    pub(crate) fn bump_bot_channel_list_gen(&mut self, host_id: &HostId) {
        let next_gen = self.alloc_bot_list_req_gen();
        self.bots.channel_list_gen.insert(host_id.clone(), next_gen);
    }

    /// Invalidates any earlier in-flight host-wide or single-Bot `BotItemList` responses for
    /// `host_id` (e.g. on disconnect or `HostHydrated`).
    pub(crate) fn bump_bot_item_list_gen_for_host(&mut self, host_id: &HostId) {
        let next_gen = self.alloc_bot_list_req_gen();
        self.bots
            .host_item_list_gen
            .insert(host_id.clone(), next_gen);
    }

    pub(crate) fn set_bot_list_filter(&mut self, filter: crate::state::BotListFilter) {
        self.bots.filter = filter;
        if filter == crate::state::BotListFilter::NeedsYou && self.host_bridge.is_some() {
            let hosts: Vec<_> = self
                .store
                .host_slots()
                .map(|slot| slot.summary.id.clone())
                .collect();
            for host in hosts {
                self.request_bot_channel_list(host);
            }
        }
    }

    /// Requests an authoritative group list while guarding against stale responses.
    pub(crate) fn request_bot_channel_list(&mut self, host_id: HostId) {
        let request_gen = self.alloc_bot_list_req_gen();
        self.bots
            .channel_list_gen
            .insert(host_id.clone(), request_gen);
        self.send_bridge(BridgeCommand::BotChannelList {
            host_id,
            request_gen,
        });
    }

    /// Dispatches a generation-tagged `BotItemList` request and records the fetch boundary on
    /// `BotsState` so stale responses cannot regress newer item versions or wipe live item drafts.
    pub(crate) fn request_bot_item_list(&mut self, host_id: HostId, params: BotItemListParams) {
        debug_assert!(
            !params.only_needs_you && params.include_closed,
            "Desktop request_bot_item_list expects full host/bot snapshots for set_host_items_for_fetch"
        );
        let request_gen = self.alloc_bot_list_req_gen();
        if let Some(ref bid) = params.bot_id {
            self.bots
                .bot_item_list_gen
                .insert((host_id.clone(), bid.clone()), request_gen);
        } else {
            self.bots
                .host_item_list_gen
                .insert(host_id.clone(), request_gen);
        }
        let fetch_seq = self
            .store
            .bots_mut()
            .begin_host_items_fetch(&host_id, params.bot_id.as_ref());
        if self.bots.item_list_fetch_seqs.len() >= 128
            && let Some((evict_gen, (evict_hid, evict_bid, evict_seq))) =
                self.bots.item_list_fetch_seqs.pop_first()
        {
            self.store.bots_mut().cancel_host_items_fetch(
                &evict_hid,
                evict_bid.as_ref(),
                evict_seq,
            );
            // If the evicted token was still the latest generation for its scope, advance that
            // scope's min generation to `evict_gen + 1` (NEVER `alloc_bot_list_req_gen()`, which
            // would exceed the just-allocated `request_gen` and drop newly dispatched or surviving
            // in-flight per-Bot requests on the same host!).
            if let Some(ref bid) = evict_bid {
                let min_gen = self
                    .bots
                    .bot_item_list_gen
                    .get(&(evict_hid.clone(), bid.clone()))
                    .copied()
                    .unwrap_or(0)
                    .max(
                        self.bots
                            .host_item_list_gen
                            .get(&evict_hid)
                            .copied()
                            .unwrap_or(0),
                    );
                if evict_gen >= min_gen {
                    self.bots
                        .bot_item_list_gen
                        .insert((evict_hid, bid.clone()), evict_gen.saturating_add(1));
                }
            } else {
                let min_gen = self
                    .bots
                    .host_item_list_gen
                    .get(&evict_hid)
                    .copied()
                    .unwrap_or(0);
                if evict_gen >= min_gen {
                    self.bots
                        .host_item_list_gen
                        .insert(evict_hid, evict_gen.saturating_add(1));
                }
            }
        }
        self.bots.item_list_fetch_seqs.insert(
            request_gen,
            (host_id.clone(), params.bot_id.clone(), fetch_seq),
        );
        self.send_bridge(BridgeCommand::BotItemList {
            host_id,
            params,
            request_gen,
        });
    }

    /// Invalidates cached `bot_items` for Bots whose `bot-channel` threads may have been purged
    /// (channel delete, channel member removal, connector delete/rebind) and refreshes `bot.list`
    /// and `bot.item.list` from the Host so 待处理 lists and `needs_you` badges never retain
    /// deleted items. When online, pruning of Desktop item draft UI state is deferred until the
    /// authoritative host-wide `BotItemsLoaded` response returns so unsent drafts on surviving
    /// `bot-home` / `bot-task` items are never wiped during the transient invalidation window.
    pub(crate) fn refresh_bot_items_after_channel_purge(
        &mut self,
        host_id: &HostId,
        affected_bot_ids: &[BotId],
    ) {
        self.store
            .bots_mut()
            .invalidate_items_for_bots(host_id, affected_bot_ids);
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotList {
                host_id: host_id.clone(),
            });
            self.request_bot_item_list(
                host_id.clone(),
                BotItemListParams {
                    bot_id: None,
                    only_needs_you: false,
                    include_closed: true,
                },
            );
        } else {
            self.prune_missing_bot_item_ui_state(host_id);
        }
    }

    /// Removes Desktop-only UI state (`item_reply_edits`, `answering_item_ids`,
    /// `snooze_menu_item_id`) for items on `host_id` that no longer exist in `store.bots()`.
    /// In online mode, requires an authoritative host-wide `bot.item.list` snapshot so partial or
    /// invalidated per-Bot caches never discard unrelated surviving drafts.
    pub(crate) fn prune_missing_bot_item_ui_state(&mut self, host_id: &HostId) {
        let store = self.store.bots();
        if self.host_bridge.is_some() && !store.is_host_items_hydrated(host_id) {
            return;
        }
        self.bots
            .item_reply_edits
            .retain(|k, _| &k.0 != host_id || store.has_item(&k.0, &k.1));
        self.bots
            .answering_item_ids
            .retain(|k| &k.0 != host_id || store.has_item(&k.0, &k.1));
        if self
            .bots
            .snooze_menu_item_id
            .as_ref()
            .is_some_and(|k| &k.0 == host_id && !store.has_item(&k.0, &k.1))
        {
            self.bots.snooze_menu_item_id = None;
        }
    }

    /// Handles a `HostEvent::BotChannelChanged` broadcast when a channel is deleted or members
    /// are removed (including from another window/client), clearing stale selection and refreshing
    /// affected Bots' cached work items and badges.
    pub(crate) fn on_bot_channel_host_purged(
        &mut self,
        host_id: &HostId,
        channel_id: &BotChannelId,
        removed: bool,
        affected_bot_ids: &[BotId],
    ) {
        if removed
            && self.bots.selected_channel.as_ref() == Some(&(host_id.clone(), channel_id.clone()))
        {
            self.bots.selected_channel = None;
            self.channel_workbench.open = false;
            self.channel_workbench.maximized = false;
            self.bots.channel_delete_confirm_open = false;
        }
        if removed || !affected_bot_ids.is_empty() {
            self.refresh_bot_items_after_channel_purge(host_id, affected_bot_ids);
        }
    }

    /// Refreshes the live Connector Events ledger when a `HostEvent::BotConnectorChanged`
    /// broadcast arrives for the Bot currently open in `连接器与 Webhook`.
    pub(crate) fn on_bot_connector_host_event(&mut self, host_id: &HostId, bot_id: &BotId) {
        if self.host_bridge.is_some()
            && self.bot_settings_open()
            && self.bots.drawer_page == BotDrawerPage::Connectors
            && self.bots.selected_bot.as_ref() == Some(&(host_id.clone(), bot_id.clone()))
        {
            self.send_bridge(BridgeCommand::BotConnectorEvents {
                host_id: host_id.clone(),
                bot_id: bot_id.clone(),
            });
        }
    }

    /// Opens a confirmation dialog before deleting a configured Bot connector.
    pub fn request_delete_bot_connector(&mut self, connector_id: BotConnectorId, name: String) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        self.bots.confirm_delete_connector = Some((host_id, bot_id, connector_id, name));
    }

    /// Deletes a configured Bot connector.
    pub fn delete_bot_connector(&mut self, connector_id: BotConnectorId) {
        let Some((host_id, bot_id)) = self.bots.selected_bot.clone() else {
            return;
        };
        self.bots.confirm_delete_connector = None;
        if self.bots.connector_draft.editing_id.as_ref() == Some(&connector_id) {
            self.bots.reset_connector_draft();
        }
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotConnectorDelete {
                host_id,
                bot_id,
                connector_id,
            });
        } else if let Some(existing) = self
            .store
            .bots()
            .connectors_for_bot(&host_id, &bot_id)
            .iter()
            .find(|c| c.id == connector_id)
            .cloned()
        {
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotConnectorChanged {
                    connector: existing,
                    removed: true,
                },
            );
            self.show_toast("已删除连接器");
        }
    }

    // -----------------------------------------------------------------------
    // Pillar 3: Multi-Bot Group Channels
    // -----------------------------------------------------------------------

    /// Returns the currently selected multi-Bot channel summary, if any.
    #[must_use]
    pub fn selected_bot_channel_summary(&self) -> Option<&BotChannelSummary> {
        let (hid, cid) = self.bots.selected_channel.as_ref()?;
        self.store.bots().channel(hid, cid)
    }

    /// Selects a multi-Bot group channel, preserves per-thread & per-channel drafts, loads its
    /// latest chronological page, and syncs drawer fields.
    pub fn select_bot_channel(&mut self, host_id: HostId, channel_id: BotChannelId) {
        if self.bots.create_draft.open {
            self.bots.dismiss_create_bot_modal();
        }
        if self.bots.selected_channel.is_none() {
            self.save_active_bot_thread_draft();
        } else {
            self.save_active_channel_draft();
        }
        let changed =
            self.bots.selected_channel.as_ref() != Some(&(host_id.clone(), channel_id.clone()));
        if let Some(at) = self
            .store
            .bots()
            .channel(&host_id, &channel_id)
            .and_then(|ch| ch.last_message_at.as_ref())
        {
            self.bots
                .channel_read_at
                .insert((host_id.clone(), channel_id.clone()), at.clone());
        }
        self.bots.selected_channel = Some((host_id.clone(), channel_id.clone()));
        self.park_bot_workbench();
        self.bots.channel_delete_confirm_open = false;
        self.bots.delete_confirm_open = false;
        self.bots.delete_purge_files = false;
        self.bots.confirm_delete_connector = None;
        self.bots.confirm_delete_skill = None;
        self.bots.confirm_delete_routine = None;
        self.bots.permission_confirm = None;
        self.bots.clear_history_modal_open = false;
        self.bots.channel_stick_bottom = true;
        self.close_all_bot_popovers();
        if changed {
            self.load_channel_draft(&(host_id.clone(), channel_id.clone()));
            self.persist_ui_prefs();
        }
        if let Some(ch) = self.store.bots().channel(&host_id, &channel_id).cloned() {
            self.bots.channel_name_edit.replace_text(&ch.name);
            self.bots.channel_topic_edit.replace_text(&ch.topic);
        }
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotChannelMessages {
                host_id,
                channel_id,
                before_message_id: None,
            });
        }
    }

    /// Loads an older page of history upward for the currently selected group channel without
    /// jumping scroll back to bottom (`BOT-07`).
    pub fn load_older_channel_messages(&mut self) {
        let Some((host_id, channel_id)) = self.bots.selected_channel.clone() else {
            return;
        };
        let key = (host_id.clone(), channel_id.clone());
        if self.bots.channel_loading_older.contains(&key) {
            return;
        }
        let Some(cursor) = self
            .store
            .bots()
            .channel_next_before_message_id(&host_id, &channel_id)
            .cloned()
        else {
            return;
        };
        self.bots.channel_stick_bottom = false;
        if self.host_bridge.is_some() {
            self.bots.channel_loading_older.insert(key);
            self.send_bridge(BridgeCommand::BotChannelMessages {
                host_id,
                channel_id,
                before_message_id: Some(cursor),
            });
        }
    }

    /// Retries a failed, skipped, or interrupted Bot dispatch on a channel message without
    /// re-dispatching already completed Bots (`BOT-05`).
    pub fn retry_bot_channel_dispatch(
        &mut self,
        host_id: HostId,
        channel_id: BotChannelId,
        message_id: BotChannelMessageId,
        bot_id: Option<BotId>,
    ) {
        let key = (host_id.clone(), channel_id.clone(), message_id.clone());
        if self.bots.channel_retrying.contains(&key) {
            return;
        }
        let (expected_attempt, expected_run_id, expected_updated_at) =
            if let Some(ref target_bot) = bot_id {
                self.store
                    .bots()
                    .channel_messages(&host_id, &channel_id)
                    .iter()
                    .find(|m| m.id == message_id)
                    .and_then(|m| m.dispatches.iter().find(|d| &d.bot_id == target_bot))
                    .map(|d| (d.attempt, d.run_id.clone(), Some(d.updated_at.clone())))
                    .unwrap_or((None, None, None))
            } else {
                (None, None, None)
            };
        if self.host_bridge.is_some() {
            self.bots.channel_retrying.insert(key);
            self.send_bridge(BridgeCommand::BotChannelRetry {
                host_id,
                params: BotChannelRetryParams {
                    channel_id,
                    message_id,
                    bot_id,
                    expected_attempt,
                    expected_run_id,
                    expected_updated_at,
                },
            });
        }
    }

    /// Opens the "新建群聊频道" modal pre-populated with bots from the active host.
    pub fn open_create_channel_modal(&mut self) {
        self.close_all_bot_popovers();
        self.bots.clear_confirmations();
        self.bots.channel_create_draft_gen = self.bots.channel_create_draft_gen.wrapping_add(1);
        let default_host = self
            .bots
            .selected_bot
            .as_ref()
            .map(|(h, _)| h.0.clone())
            .or_else(|| self.local_host_id.clone().map(|h| h.0))
            .or_else(|| {
                self.store
                    .host_slots()
                    .next()
                    .map(|s| s.summary.id.0.clone())
            })
            .unwrap_or_default();
        let default_members: Vec<BotId> = self
            .store
            .bots()
            .all_bots()
            .into_iter()
            .filter(|b| b.host_id.0 == default_host)
            .take(2)
            .map(|b| b.id.clone())
            .collect();
        self.bots.channel_create_draft = BotChannelCreateDraft {
            open: true,
            host_id: default_host,
            name_edit: rune::TextEdit::new(""),
            topic_edit: rune::TextEdit::new(""),
            default_bot_id: default_members.first().cloned(),
            member_bot_ids: default_members,
            submitting: false,
            error: None,
        };
    }

    /// Submits the "新建群聊频道" modal.
    pub fn submit_create_channel_draft(&mut self) {
        if self.bots.channel_create_draft.submitting {
            return;
        }
        let name = self
            .bots
            .channel_create_draft
            .name_edit
            .text
            .trim()
            .to_owned();
        if name.is_empty() {
            self.bots.channel_create_draft.error = Some("请填写群聊频道名称".into());
            return;
        }
        if self.bots.channel_create_draft.member_bot_ids.is_empty() {
            self.bots.channel_create_draft.error = Some("请至少选择 1 位成员 Bot".into());
            return;
        }
        let host_id = HostId(self.bots.channel_create_draft.host_id.clone());
        let topic = self
            .bots
            .channel_create_draft
            .topic_edit
            .text
            .trim()
            .to_owned();
        let member_bot_ids = self.bots.channel_create_draft.member_bot_ids.clone();
        let default_bot_id = self
            .bots
            .channel_create_draft
            .default_bot_id
            .clone()
            .filter(|id| member_bot_ids.contains(id));

        if self.host_bridge.is_some() {
            self.bots.channel_create_draft.submitting = true;
            self.bots.channel_create_draft.error = None;
            let draft_submit_gen = self.bots.channel_create_draft_gen;
            self.send_bridge(BridgeCommand::BotChannelCreate {
                host_id,
                params: BotChannelCreateParams {
                    name,
                    topic,
                    member_bot_ids,
                    default_bot_id,
                },
                draft_submit_gen,
            });
        } else {
            let cid = BotChannelId(format!("chn_{}", uuid::Uuid::new_v4().simple()));
            let summary = BotChannelSummary {
                id: cid.clone(),
                host_id: host_id.clone(),
                name: name.clone(),
                topic,
                member_bot_ids,
                default_bot_id,
                last_message_preview: None,
                last_message_at: None,
                needs_attention: Some(false),
                message_count: 0,
                created_at: "2026-12-06T10:10:00.000Z".into(),
                updated_at: "2026-12-06T10:10:00.000Z".into(),
            };
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChannelChanged {
                    channel: summary,
                    removed: false,
                },
            );
            self.bots.channel_create_draft = BotChannelCreateDraft::default();
            self.select_bot_channel(host_id, cid);
            self.show_toast(format!("已创建群聊频道「#{name}」"));
        }
    }

    /// Inserts `@mention ` for a member Bot into the active group channel composer and records
    /// its stable [`BotId`] so duplicate display names still route deterministically (`BOT-07`).
    pub fn insert_channel_mention_bot(&mut self, bot_id: BotId, handle: &str) {
        let mut current = self.bots.channel_composer_edit.text.clone();
        if !current.is_empty() && !current.ends_with(char::is_whitespace) {
            current.push(' ');
        }
        current.push('@');
        current.push_str(handle);
        current.push(' ');
        self.bots.channel_composer_edit.replace_text(&current);
        self.bots
            .channel_composer_edit
            .set_caret(self.bots.channel_composer_edit.text.len());
        if !self.bots.channel_explicit_mentions.contains(&bot_id) {
            self.bots.channel_explicit_mentions.push(bot_id);
        }
        self.save_active_channel_draft();
    }

    /// Computes live pre-send recipient routing preview matching Host's exact
    /// `resolve_channel_mentions` + `default_bot_id` fallback rules (`BOT-07`).
    #[must_use]
    pub fn preview_channel_recipients(
        &self,
        channel: &BotChannelSummary,
        member_bots: &[BotSummary],
    ) -> (Vec<BotSummary>, bool) {
        let roster: Vec<(BotId, String, String)> = member_bots
            .iter()
            .map(|b| (b.id.clone(), b.slug.clone(), b.name.clone()))
            .collect();
        let text = self.bots.channel_composer_edit.text.trim();
        let active_explicit: Vec<BotId> = if text.is_empty() {
            Vec::new()
        } else {
            pigcode_host::bots::channels::filter_valid_explicit_mentions(
                text,
                &roster,
                &self.bots.channel_explicit_mentions,
            )
        };
        let mentioned =
            pigcode_host::bots::channels::resolve_channel_mentions(text, &roster, &active_explicit);
        if !mentioned.is_empty() {
            let bots = mentioned
                .iter()
                .filter_map(|id| member_bots.iter().find(|b| &b.id == id).cloned())
                .collect();
            return (bots, false);
        }
        if let Some(ref def_id) = channel.default_bot_id
            && let Some(bot) = member_bots.iter().find(|b| &b.id == def_id).cloned()
        {
            return (vec![bot], true);
        }
        (Vec::new(), false)
    }

    /// Sends the current channel composer message into the selected multi-Bot group channel.
    pub fn send_bot_channel_message(&mut self) {
        let Some((host_id, channel_id)) = self.bots.selected_channel.clone() else {
            return;
        };
        let text = self.bots.channel_composer_edit.text.trim().to_owned();
        let busy_key = (host_id.clone(), channel_id.clone());
        if text.is_empty() || self.bots.channel_sending.contains(&busy_key) {
            return;
        }
        // Keep only explicit Bot IDs that still have an active, boundary-valid, unmasked `@name`
        // or `@slug` mention span in `text` (matching Host's exact mention router).
        let roster: Vec<(BotId, String, String)> = self
            .store
            .bots()
            .channel(&host_id, &channel_id)
            .map(|ch| {
                ch.member_bot_ids
                    .iter()
                    .filter_map(|bid| self.store.bots().bot(&host_id, bid))
                    .map(|b| (b.id.clone(), b.slug.clone(), b.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let explicit_mention_bot_ids: Vec<BotId> =
            pigcode_host::bots::channels::filter_valid_explicit_mentions(
                &text,
                &roster,
                &self.bots.channel_explicit_mentions,
            );

        self.bots.channel_composer_edit.replace_text("");
        self.bots.channel_explicit_mentions.clear();
        self.bots.channel_drafts.remove(&busy_key);
        self.bots.channel_stick_bottom = true;
        self.persist_ui_prefs();

        if self.host_bridge.is_some() {
            self.bots.channel_sending.insert(busy_key);
            self.send_bridge(BridgeCommand::BotChannelSend {
                host_id,
                params: BotChannelSendParams {
                    channel_id,
                    text,
                    explicit_mention_bot_ids,
                },
            });
        } else {
            let msg = BotChannelMessage {
                id: BotChannelMessageId(format!("cmsg_{}", uuid::Uuid::new_v4().simple())),
                channel_id: channel_id.clone(),
                host_id: host_id.clone(),
                author_kind: BotChannelAuthorKind::User,
                author_bot_id: None,
                author_name: "你".into(),
                text,
                mentioned_bot_ids: explicit_mention_bot_ids,
                handoff_depth: 0,
                run_id: None,
                dispatches: Vec::new(),
                seq: None,
                created_at: chrono::Utc::now().to_rfc3339(),
            };
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChannelMessageAppended { message: msg },
            );
        }
    }

    /// Saves updated name & topic from the right Channel Settings Drawer.
    pub fn save_channel_meta(&mut self) {
        let Some((host_id, channel_id)) = self.bots.selected_channel.clone() else {
            return;
        };
        let name = self.bots.channel_name_edit.text.trim().to_owned();
        if name.is_empty() {
            self.show_toast("频道名称不能为空");
            return;
        }
        let topic = self.bots.channel_topic_edit.text.trim().to_owned();
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotChannelUpdate {
                host_id,
                params: BotChannelUpdateParams {
                    channel_id,
                    name: Some(name),
                    topic: Some(topic),
                    member_bot_ids: None,
                    default_bot_id: None,
                    clear_default_bot: false,
                },
            });
        } else if let Some(mut ch) = self.store.bots().channel(&host_id, &channel_id).cloned() {
            ch.name = name;
            ch.topic = topic;
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChannelChanged {
                    channel: ch,
                    removed: false,
                },
            );
            self.show_toast("已更新频道信息");
        }
    }

    /// Toggles membership of `bot_id` in the currently selected group channel.
    pub fn toggle_channel_member(&mut self, bot_id: BotId) {
        let Some((host_id, channel_id)) = self.bots.selected_channel.clone() else {
            return;
        };
        let Some(mut ch) = self.store.bots().channel(&host_id, &channel_id).cloned() else {
            return;
        };
        if ch.member_bot_ids.contains(&bot_id) {
            if ch.member_bot_ids.len() <= 1 {
                self.show_toast("群聊频道至少保留 1 位成员 Bot");
                return;
            }
            ch.member_bot_ids.retain(|id| id != &bot_id);
            if ch.default_bot_id.as_ref() == Some(&bot_id) {
                ch.default_bot_id = None;
            }
        } else {
            ch.member_bot_ids.push(bot_id);
        }
        let members = ch.member_bot_ids.clone();
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotChannelUpdate {
                host_id,
                params: BotChannelUpdateParams {
                    channel_id,
                    name: None,
                    topic: None,
                    member_bot_ids: Some(members),
                    default_bot_id: None,
                    clear_default_bot: false,
                },
            });
        } else {
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChannelChanged {
                    channel: ch,
                    removed: false,
                },
            );
        }
    }

    /// Sets or clears the default coordinator Bot for the selected group channel.
    pub fn set_channel_default_bot(&mut self, default_bot_id: Option<BotId>) {
        let Some((host_id, channel_id)) = self.bots.selected_channel.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotChannelUpdate {
                host_id,
                params: BotChannelUpdateParams {
                    channel_id,
                    name: None,
                    topic: None,
                    member_bot_ids: None,
                    clear_default_bot: default_bot_id.is_none(),
                    default_bot_id,
                },
            });
        } else if let Some(mut ch) = self.store.bots().channel(&host_id, &channel_id).cloned() {
            ch.default_bot_id = default_bot_id;
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChannelChanged {
                    channel: ch,
                    removed: false,
                },
            );
        }
    }

    /// Deletes the currently selected group channel.
    pub fn confirm_delete_selected_channel(&mut self) {
        let Some((host_id, channel_id)) = self.bots.selected_channel.clone() else {
            return;
        };
        if self.host_bridge.is_some() {
            self.send_bridge(BridgeCommand::BotChannelDelete {
                host_id,
                channel_id,
            });
        } else if let Some(ch) = self.store.bots().channel(&host_id, &channel_id).cloned() {
            self.bots.selected_channel = None;
            self.channel_workbench.open = false;
            self.channel_workbench.maximized = false;
            self.bots.channel_delete_confirm_open = false;
            self.store.bots_mut().apply_event(
                &host_id,
                &HostEvent::BotChannelChanged {
                    channel: ch,
                    removed: true,
                },
            );
            self.show_toast("已删除群聊频道");
        }
    }
}
