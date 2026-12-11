//! Pigcode Bots JSON-RPC bridge dispatch (extracted from `host_bridge.rs`).
//!
//! Keeps Bots-specific RPC command dispatch isolated in a Bots-owned green-zone module so shared
//! `host_bridge.rs` stays slim and low-conflict across parallel worktrees.

use pigcode_client::BotRpcExt;
use pigcode_protocol::{
    BotChannelDeleteParams, BotChannelListParams, BotChannelMessagesParams,
    BotConnectorDeleteParams, BotConnectorEventsParams, BotConnectorListParams,
    BotConnectorPairingListParams, BotConnectorPairingResolveParams, BotConnectorTestParams,
    BotDocReadParams, BotDocWriteParams, BotGetParams, BotLearningClearGuardsParams,
    BotLearningListParams, BotLearningReviewParams, BotListParams, BotRoutineIdParams,
    BotRoutineListParams, BotSkillDeleteParams, BotSkillListParams, BotTopicNewParams,
    HostDesktopActivityParams, HostId,
};
use tracing::{debug, warn};

use crate::host_bridge::{
    BridgeCommand, BridgeContext, BridgeEvent, RpcTarget, resolve_rpc_target,
};

/// Dispatches all Bots and `HostDesktopActivity` bridge commands against the resolved local or
/// remote RPC target.
pub(crate) fn dispatch_bot_command(ctx: &mut BridgeContext, cmd: BridgeCommand) {
    match cmd {
        BridgeCommand::BotList { host_id } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    match target.bot_list(&BotListParams::default()).await {
                        Ok(result) => emitter.send(BridgeEvent::BotListLoaded {
                            host_id: hid,
                            result,
                        }),
                        Err(err) => {
                            warn!(host_id = %hid.0, %err, "bot.list failed");
                        }
                    }
                }));
            }
            Err(err) => warn!(host_id = %host_id.0, %err, "bot.list target unavailable"),
        },
        BridgeCommand::BotGet {
            host_id,
            bot_id,
            request_gen,
        } => {
            if let Ok(target) = resolve_rpc_target(ctx, &host_id) {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    match target.bot_get(&BotGetParams { bot_id }).await {
                        Ok(res) => emitter.send(BridgeEvent::BotDetailLoaded {
                            host_id: hid,
                            request_gen,
                            bot: Box::new(res.bot),
                        }),
                        Err(err) => {
                            emitter.send(BridgeEvent::Error(format!("获取 Bot 详情失败: {err}")));
                        }
                    }
                }));
            }
        }
        BridgeCommand::BotCreate {
            host_id,
            params,
            draft_submit_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_create(&params)
                        .await
                        .map(|r| Box::new(r.bot))
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotCreated {
                        host_id: hid,
                        draft_submit_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotCreated {
                host_id,
                draft_submit_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotUpdate {
            host_id,
            params,
            identity_save_gen,
            update_gen,
        } => {
            let bot_id = params.bot_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    // Register in UI dispatch order, before spawning: adjacent model and effort
                    // clicks must reach the same assistant in that order, including over a relay.
                    ctx.bot_update_tails.retain(|_, tail| {
                        matches!(
                            tail.try_recv(),
                            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                        )
                    });
                    let (completed, tail) = tokio::sync::oneshot::channel();
                    let previous = ctx
                        .bot_update_tails
                        .insert((hid.clone(), bot_id.clone()), tail);
                    drop(tokio::spawn(async move {
                        if let Some(previous) = previous {
                            let _previous_finished = previous.await;
                        }
                        let result = target
                            .bot_update(&params)
                            .await
                            .map(|r| Box::new(r.bot))
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotUpdated {
                            host_id: hid,
                            bot_id,
                            identity_save_gen,
                            update_gen,
                            result,
                        });
                        let _next_notified = completed.send(());
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotUpdated {
                    host_id,
                    bot_id,
                    identity_save_gen,
                    update_gen,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotDelete { host_id, params } => {
            let bot_id = params.bot_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_delete(&params)
                            .await
                            .map(|r| r.deleted)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotDeleted {
                            host_id: hid,
                            bot_id,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotDeleted {
                    host_id,
                    bot_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotSoulRead {
            host_id,
            bot_id,
            load_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_soul_read(&BotDocReadParams {
                            bot_id: bid.clone(),
                            topic: None,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotSoulLoaded {
                        host_id: hid,
                        bot_id: bid,
                        load_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotSoulLoaded {
                host_id,
                bot_id,
                load_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotSoulWrite {
            host_id,
            bot_id,
            content,
            save_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_soul_write(&BotDocWriteParams {
                            bot_id: bid.clone(),
                            topic: None,
                            content,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotSoulSaved {
                        host_id: hid,
                        bot_id: bid,
                        save_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotSoulSaved {
                host_id,
                bot_id,
                save_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotMemoryRead {
            host_id,
            bot_id,
            load_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_memory_read(&BotDocReadParams {
                            bot_id: bid.clone(),
                            topic: None,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotMemoryLoaded {
                        host_id: hid,
                        bot_id: bid,
                        load_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotMemoryLoaded {
                host_id,
                bot_id,
                load_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotMemoryWrite {
            host_id,
            bot_id,
            content,
            save_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_memory_write(&BotDocWriteParams {
                            bot_id: bid.clone(),
                            topic: None,
                            content,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotMemorySaved {
                        host_id: hid,
                        bot_id: bid,
                        save_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotMemorySaved {
                host_id,
                bot_id,
                save_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotTaskList { host_id, params } => {
            let bot_id = params.bot_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    drop(tokio::spawn(async move {
                        match target.bot_task_list(&params).await {
                            Ok(res) => {
                                use futures_util::{StreamExt, stream};
                                let tasks = stream::iter(res.tasks)
                                    .map(|task| resolve_legacy_topic_history(&target, task))
                                    .buffered(4)
                                    .collect()
                                    .await;
                                emitter.send(BridgeEvent::BotTasksLoaded {
                                    host_id,
                                    bot_id,
                                    tasks,
                                });
                            }
                            Err(err) => {
                                warn!(host_id=%host_id.0,bot_id=%bot_id.0,%err,"bot.task.list failed")
                            }
                        }
                    }));
                }
                Err(err) => {
                    warn!(host_id=%host_id.0,bot_id=%bot_id.0,%err,"bot.task.list target unavailable")
                }
            }
        }
        BridgeCommand::BotTerminalOpen { host_id, params } => {
            if let Ok(RpcTarget::Remote(remote)) = resolve_rpc_target(ctx, &host_id) {
                let emitter = ctx.emitter.clone();
                drop(tokio::spawn(run_bot_terminal(
                    host_id, params, remote, emitter,
                )));
            } else {
                ctx.emitter
                    .send(BridgeEvent::Toast("助手所属的远程主机未连接".into()));
            }
        }
        BridgeCommand::BotWorkspaceGet { host_id, params } => {
            use pigcode_client::HostRpcCaller;
            if let Ok(target) = resolve_rpc_target(ctx, &host_id) {
                let emitter = ctx.emitter.clone();
                let local = matches!(target, RpcTarget::Local(_));
                drop(tokio::spawn(async move {
                    let result = target
                        .call_json_rpc(
                            pigcode_protocol::methods::desktop_only::BOT_WORKSPACE_GET,
                            Some(serde_json::json!(params)),
                        )
                        .await
                        .map_err(|err| err.to_string())
                        .and_then(|value| {
                            serde_json::from_value::<pigcode_protocol::bots::BotWorkspaceResult>(
                                value,
                            )
                            .map_err(|err| err.to_string())
                        });
                    let (home_entries, topic_entries) = if local {
                        if let Ok(info) = &result {
                            let info: pigcode_protocol::bots::BotWorkspaceResult = info.clone();
                            tokio::task::spawn_blocking(move || {
                                let home = crate::workspace_fs::read_directory_entries(
                                    std::path::Path::new(&info.home_dir),
                                    "",
                                );
                                let topic =
                                    info.topic_dir.as_deref().map_or_else(Vec::new, |path| {
                                        crate::workspace_fs::read_directory_entries(
                                            std::path::Path::new(path),
                                            "",
                                        )
                                    });
                                (home, topic)
                            })
                            .await
                            .unwrap_or_default()
                        } else {
                            (Vec::new(), Vec::new())
                        }
                    } else {
                        (Vec::new(), Vec::new())
                    };
                    emitter.send(BridgeEvent::BotWorkspaceLoaded {
                        host_id,
                        bot_id: params.bot_id,
                        thread_id: params.thread_id,
                        result,
                        home_entries,
                        topic_entries,
                    });
                }));
            }
        }
        BridgeCommand::BotTaskRename { host_id, params } => {
            use pigcode_client::HostRpcCaller;
            if let Ok(target) = resolve_rpc_target(ctx, &host_id) {
                let emitter = ctx.emitter.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .call_json_rpc(
                            pigcode_protocol::methods::desktop_only::BOT_TASK_RENAME,
                            Some(serde_json::json!(params)),
                        )
                        .await
                        .and_then(|value| {
                            serde_json::from_value::<pigcode_protocol::BotTaskCreateResult>(value)
                                .map_err(Into::into)
                        });
                    match result {
                        Ok(result) => emitter.send(BridgeEvent::HostEvent {
                            host_id,
                            event: pigcode_protocol::HostEvent::BotTaskChanged {
                                task: result.task,
                            },
                        }),
                        Err(err) => {
                            emitter.send(BridgeEvent::Toast(format!("重命名话题失败：{err}")))
                        }
                    }
                }));
            }
        }
        BridgeCommand::BotTaskCreate {
            host_id,
            params,
            draft_submit_gen,
        } => {
            let bot_id = params.bot_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_task_create(&params)
                            .await
                            .map(|mut r| {
                                r.task
                                    .has_conversation
                                    .get_or_insert(!params.prompt.trim().is_empty());
                                r.task
                            })
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotTaskCreated {
                            host_id: hid,
                            bot_id,
                            draft_submit_gen,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotTaskCreated {
                    host_id,
                    bot_id,
                    draft_submit_gen,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotTaskArchive { host_id, params } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_task_archive(&params)
                            .await
                            .map(|r| r.task)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotTaskArchived {
                            host_id: hid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotTaskArchived {
                    host_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotItemList {
            host_id,
            params,
            request_gen,
        } => {
            let bid = params.bot_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        match target.bot_item_list(&params).await {
                            Ok(res) => emitter.send(BridgeEvent::BotItemsLoaded {
                                host_id: hid,
                                bot_id: bid,
                                request_gen,
                                items: res.items,
                            }),
                            Err(err) => {
                                warn!(host_id = %hid.0, %err, "bot.item.list failed");
                                emitter.send(BridgeEvent::BotItemsLoadFailed {
                                    host_id: hid,
                                    bot_id: bid,
                                    request_gen,
                                });
                            }
                        }
                    }));
                }
                Err(err) => {
                    warn!(host_id = %host_id.0, %err, "bot.item.list target unavailable");
                    ctx.emitter.send(BridgeEvent::BotItemsLoadFailed {
                        host_id,
                        bot_id: bid,
                        request_gen,
                    });
                }
            }
        }
        BridgeCommand::BotItemAnswer { host_id, params } => {
            let item_id = params.item_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_item_answer(&params)
                            .await
                            .map(|r| r.item)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotItemAnswered {
                            host_id: hid,
                            item_id,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotItemAnswered {
                    host_id,
                    item_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotItemSnooze { host_id, params } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_item_snooze(&params)
                            .await
                            .map(|r| r.item)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotItemSnoozed {
                            host_id: hid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotItemSnoozed {
                    host_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotRoutineList { host_id, bot_id } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    let bid = bot_id.clone();
                    drop(tokio::spawn(async move {
                        match target
                            .bot_routine_list(&BotRoutineListParams {
                                bot_id: bid.clone(),
                            })
                            .await
                        {
                            Ok(result) => emitter.send(BridgeEvent::BotRoutinesLoaded {
                                host_id: hid,
                                bot_id: bid,
                                result,
                            }),
                            Err(err) => {
                                warn!(host_id = %hid.0, bot_id = %bid.0, %err, "bot.routine.list failed");
                            }
                        }
                    }));
                }
                Err(err) => warn!(
                    host_id = %host_id.0,
                    bot_id = %bot_id.0,
                    %err,
                    "bot.routine.list target unavailable"
                ),
            }
        }
        BridgeCommand::BotRoutineUpsert {
            host_id,
            params,
            draft_submit_gen,
        } => {
            let bot_id = params.bot_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_routine_upsert(&params)
                            .await
                            .map(|r| r.routine)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotRoutineUpserted {
                            host_id: hid,
                            bot_id,
                            draft_submit_gen,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotRoutineUpserted {
                    host_id,
                    bot_id,
                    draft_submit_gen,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::HomeScheduleSave {
            host_id,
            target_bot_id,
            default_agent_id,
            default_instance_id,
            default_model_id,
            bot_detail_gen,
            mut params,
            submit_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    let mut bot_detail: Option<Box<pigcode_protocol::BotDetail>> = None;
                    let client_assumed_new_sched_bot = target_bot_id.is_none();
                    let pin_previewed_model_if_needed =
                        |params: &mut pigcode_protocol::BotRoutineUpsertParams,
                         existing_bot: &pigcode_protocol::BotSummary| {
                            // If the client had not yet hydrated an existing remote
                            // `scheduled-assistant` while creating a new schedule, ensure
                            // the persisted routine honors the model previewed in the UI
                            // instead of silently inheriting a different remote default.
                            if client_assumed_new_sched_bot
                                && params.agent_id.is_none()
                                && params.instance_id.is_none()
                                && params.model_id.is_none()
                                && (existing_bot.default_agent_id != default_agent_id
                                    || existing_bot.default_instance_id != default_instance_id
                                    || existing_bot.default_model_id != default_model_id)
                            {
                                params.agent_id = Some(default_agent_id.clone());
                                params.instance_id = default_instance_id.clone();
                                params.model_id = default_model_id.clone();
                            }
                        };

                    let mut resolved_existing_bot_id = match target_bot_id {
                        Some(bid) => Some(bid),
                        None => match target.bot_list(&BotListParams::default()).await {
                            Ok(res) => res
                                .bots
                                .into_iter()
                                .find(|b| crate::state::is_scheduled_assistant_slug(&b.slug))
                                .map(|b| {
                                    pin_previewed_model_if_needed(&mut params, &b);
                                    b.id
                                }),
                            Err(err) => {
                                emitter.send(BridgeEvent::HomeScheduleSaved {
                                    host_id: hid,
                                    bot_id: None,
                                    submit_gen,
                                    bot_detail_gen,
                                    bot_detail: None,
                                    result: Err(err.to_string()),
                                });
                                return;
                            }
                        },
                    };
                    let mut newly_created_bot_id: Option<pigcode_protocol::BotId> = None;
                    if resolved_existing_bot_id.is_none() {
                        let base_create = pigcode_protocol::BotCreateParams {
                            request_id: None,
                            name: "定时助手".to_owned(),
                            slug: Some("scheduled-assistant".to_owned()),
                            title: "定时任务助手".to_owned(),
                            description: "负责执行首页定时任务的本地助手".to_owned(),
                            avatar: pigcode_protocol::BotAvatarConfig::default(),
                            default_agent_id: default_agent_id.clone(),
                            default_instance_id: default_instance_id.clone(),
                            default_model_id: default_model_id.clone(),
                            default_effort: None,
                            permission_level: pigcode_protocol::BotPermissionLevel::Workspace,
                            linked_project_ids: params
                                .target_project_id
                                .clone()
                                .into_iter()
                                .collect(),
                        };
                        match target.bot_create(&base_create).await {
                            Ok(res) => {
                                newly_created_bot_id = Some(res.bot.summary.id.clone());
                                bot_detail = Some(Box::new(res.bot));
                            }
                            Err(first_err) => {
                                let err_text = first_err.to_string();
                                let lower = err_text.to_ascii_lowercase();
                                let is_conflict = lower.contains("conflict")
                                    || lower.contains("already")
                                    || lower.contains("slug")
                                    || err_text.contains("冲突")
                                    || err_text.contains("已存在")
                                    || err_text.contains("占用");
                                if !is_conflict {
                                    emitter.send(BridgeEvent::HomeScheduleSaved {
                                        host_id: hid,
                                        bot_id: None,
                                        submit_gen,
                                        bot_detail_gen,
                                        bot_detail: None,
                                        result: Err(err_text),
                                    });
                                    return;
                                } else if let Ok(list) =
                                    target.bot_list(&BotListParams::default()).await
                                    && let Some(existing) = list.bots.into_iter().find(|b| {
                                        crate::state::is_scheduled_assistant_slug(&b.slug)
                                    })
                                {
                                    // Unify with the existing-bot path so conflict-discovered
                                    // `scheduled-assistant` also pins previewed model & auto-links
                                    // `target_project_id` in `Workspace` mode.
                                    pin_previewed_model_if_needed(&mut params, &existing);
                                    resolved_existing_bot_id = Some(existing.id);
                                } else {
                                    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
                                    let mut fallback = base_create;
                                    fallback.slug = Some(format!("scheduled-assistant-{suffix}"));
                                    match target.bot_create(&fallback).await {
                                        Ok(res) => {
                                            newly_created_bot_id = Some(res.bot.summary.id.clone());
                                            bot_detail = Some(Box::new(res.bot));
                                        }
                                        Err(_) => {
                                            emitter.send(BridgeEvent::HomeScheduleSaved {
                                                host_id: hid,
                                                bot_id: None,
                                                submit_gen,
                                                bot_detail_gen,
                                                bot_detail: None,
                                                result: Err(err_text),
                                            });
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let resolved_bot_id = if let Some(bid) = resolved_existing_bot_id {
                        if let Some(ref pid) = params.target_project_id
                            && let Ok(get_res) = target
                                .bot_get(&BotGetParams {
                                    bot_id: bid.clone(),
                                })
                                .await
                        {
                            let detail = get_res.bot;
                            if crate::state::is_scheduled_assistant_slug(&detail.summary.slug)
                                && detail.summary.permission_level
                                    == pigcode_protocol::BotPermissionLevel::Workspace
                                && !detail.linked_project_ids.contains(pid)
                            {
                                let mut merged = detail.linked_project_ids.clone();
                                merged.push(pid.clone());
                                match target
                                    .bot_update(&pigcode_protocol::BotUpdateParams {
                                        bot_id: bid.clone(),
                                        name: None,
                                        title: None,
                                        description: None,
                                        avatar: None,
                                        default_agent_id: None,
                                        default_instance_id: None,
                                        default_model_id: None,
                                        default_effort: None,
                                        backup_models: None,
                                        linked_project_ids: Some(merged),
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
                                    })
                                    .await
                                {
                                    Ok(upd) => bot_detail = Some(Box::new(upd.bot)),
                                    Err(err) => {
                                        emitter.send(BridgeEvent::HomeScheduleSaved {
                                            host_id: hid,
                                            bot_id: Some(bid),
                                            submit_gen,
                                            bot_detail_gen,
                                            bot_detail: None,
                                            result: Err(err.to_string()),
                                        });
                                        return;
                                    }
                                }
                            }
                        }
                        bid
                    } else {
                        newly_created_bot_id.expect("bot created when existing is None")
                    };
                    params.bot_id = resolved_bot_id.clone();
                    let result = target
                        .bot_routine_upsert(&params)
                        .await
                        .map(|r| r.routine)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::HomeScheduleSaved {
                        host_id: hid,
                        bot_id: Some(resolved_bot_id),
                        submit_gen,
                        bot_detail_gen,
                        bot_detail,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::HomeScheduleSaved {
                host_id,
                bot_id: target_bot_id,
                submit_gen,
                bot_detail_gen,
                bot_detail: None,
                result: Err(err),
            }),
        },
        BridgeCommand::BotRoutineToggle {
            host_id,
            bot_id,
            params,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_routine_toggle(&params)
                        .await
                        .map(|r| r.routine)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotRoutineToggled {
                        host_id: hid,
                        bot_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotRoutineToggled {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotRoutineRunNow {
            host_id,
            bot_id,
            routine_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_routine_run_now(&BotRoutineIdParams { routine_id })
                        .await
                        .map(|r| r.run)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotRoutineRunNowDone {
                        host_id: hid,
                        bot_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotRoutineRunNowDone {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotRoutineDelete {
            host_id,
            bot_id,
            routine_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let rid = routine_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_routine_delete(&BotRoutineIdParams {
                            routine_id: rid.clone(),
                        })
                        .await
                        .map(|r| r.deleted)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotRoutineDeleted {
                        host_id: hid,
                        bot_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotRoutineDeleted {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotEstopSet { host_id, params } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    match target.bot_estop_set(&params).await {
                        Ok(estop) => emitter.send(BridgeEvent::BotEstopUpdated {
                            host_id: hid,
                            estop,
                        }),
                        Err(err) => {
                            emitter.send(BridgeEvent::Error(format!("更新全局急停状态失败: {err}")))
                        }
                    }
                }));
            }
            Err(err) => ctx
                .emitter
                .send(BridgeEvent::Error(format!("更新全局急停状态失败: {err}"))),
        },
        BridgeCommand::BotLearningList {
            host_id,
            bot_id,
            include_decided,
            silent,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_learning_list(&BotLearningListParams {
                            bot_id: bid.clone(),
                            include_decided,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotLearningsLoaded {
                        host_id: hid,
                        bot_id: bid,
                        silent,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotLearningsLoaded {
                host_id,
                bot_id,
                silent,
                result: Err(err),
            }),
        },
        BridgeCommand::BotLearningReview {
            host_id,
            bot_id,
            include_skills,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_learning_review(&BotLearningReviewParams {
                            bot_id: bid.clone(),
                            include_skills,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotLearningReviewed {
                        host_id: hid,
                        bot_id: bid,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotLearningReviewed {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotLearningDecide { host_id, params } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    let bid = params.bot_id.clone();
                    let pid = params.proposal_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_learning_decide(&params)
                            .await
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotLearningDecided {
                            host_id: hid,
                            bot_id: bid,
                            proposal_id: pid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotLearningDecided {
                    host_id,
                    bot_id: params.bot_id,
                    proposal_id: params.proposal_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotLearningClearGuards { host_id, bot_id } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    let bid = bot_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_learning_clear_guards(&BotLearningClearGuardsParams {
                                bot_id: bid.clone(),
                            })
                            .await
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotLearningGuardsCleared {
                            host_id: hid,
                            bot_id: bid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotLearningGuardsCleared {
                    host_id,
                    bot_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotSkillList { host_id, bot_id } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    let bid = bot_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_skill_list(&BotSkillListParams {
                                bot_id: bid.clone(),
                            })
                            .await
                            .map(|r| r.skills)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotSkillsLoaded {
                            host_id: hid,
                            bot_id: bid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotSkillsLoaded {
                    host_id,
                    bot_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotSkillDelete {
            host_id,
            bot_id,
            slug,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                let sl = slug.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_skill_delete(&BotSkillDeleteParams {
                            bot_id: bid.clone(),
                            slug: sl.clone(),
                        })
                        .await
                        .map(|r| r.deleted)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotSkillDeleted {
                        host_id: hid,
                        bot_id: bid,
                        slug: sl,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotSkillDeleted {
                host_id,
                bot_id,
                slug,
                result: Err(err),
            }),
        },
        BridgeCommand::BotConnectorList { host_id, bot_id } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    let bid = bot_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_connector_list(&BotConnectorListParams {
                                bot_id: bid.clone(),
                            })
                            .await
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotConnectorsLoaded {
                            host_id: hid,
                            bot_id: bid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorsLoaded {
                    host_id,
                    bot_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotConnectorUpsert {
            host_id,
            params,
            draft_submit_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = params.bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_connector_upsert(&params)
                        .await
                        .map(|r| r.connector)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotConnectorUpserted {
                        host_id: hid,
                        bot_id: bid,
                        draft_submit_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorUpserted {
                host_id,
                bot_id: params.bot_id,
                draft_submit_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotConnectorDelete {
            host_id,
            bot_id,
            connector_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                let cid = connector_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_connector_delete(&BotConnectorDeleteParams {
                            bot_id: bid.clone(),
                            connector_id: cid.clone(),
                        })
                        .await
                        .map(|r| r.deleted)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotConnectorDeleted {
                        host_id: hid,
                        bot_id: bid,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorDeleted {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotConnectorTest {
            host_id,
            bot_id,
            connector_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                let cid = connector_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_connector_test(&BotConnectorTestParams {
                            bot_id: bid.clone(),
                            connector_id: cid.clone(),
                            sample_text: None,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotConnectorTested {
                        host_id: hid,
                        bot_id: bid,
                        connector_id: cid,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorTested {
                host_id,
                bot_id,
                connector_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotConnectorEvents { host_id, bot_id } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    let bid = bot_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_connector_events(&BotConnectorEventsParams {
                                bot_id: bid.clone(),
                                connector_id: None,
                                limit: Some(30),
                            })
                            .await
                            .map(|r| r.events)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotConnectorEventsLoaded {
                            host_id: hid,
                            bot_id: bid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorEventsLoaded {
                    host_id,
                    bot_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotChannelList {
            host_id,
            request_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_channel_list(&BotChannelListParams {})
                        .await
                        .map(|r| r.channels)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotChannelsLoaded {
                        host_id: hid,
                        request_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotChannelsLoaded {
                host_id,
                request_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotChannelCreate {
            host_id,
            params,
            draft_submit_gen,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_channel_create(&params)
                        .await
                        .map(|r| r.channel)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotChannelCreated {
                        host_id: hid,
                        draft_submit_gen,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotChannelCreated {
                host_id,
                draft_submit_gen,
                result: Err(err),
            }),
        },
        BridgeCommand::BotChannelUpdate { host_id, params } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_channel_update(&params)
                            .await
                            .map(|r| r.channel)
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotChannelUpdated {
                            host_id: hid,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotChannelUpdated {
                    host_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotChannelDelete {
            host_id,
            channel_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let cid = channel_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_channel_delete(&BotChannelDeleteParams {
                            channel_id: cid.clone(),
                        })
                        .await
                        .map(|r| r.deleted)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotChannelDeleted {
                        host_id: hid,
                        channel_id: cid,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotChannelDeleted {
                host_id,
                channel_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotChannelMessages {
            host_id,
            channel_id,
            before_message_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let cid = channel_id.clone();
                let cursor = before_message_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_channel_messages(&BotChannelMessagesParams {
                            channel_id: cid.clone(),
                            limit: Some(80),
                            before_message_id: cursor.clone(),
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotChannelMessagesLoaded {
                        host_id: hid,
                        channel_id: cid,
                        before_message_id: cursor,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotChannelMessagesLoaded {
                host_id,
                channel_id,
                before_message_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotChannelSend { host_id, params } => {
            let channel_id = params.channel_id.clone();
            let text = params.text.clone();
            let explicit_mention_bot_ids = params.explicit_mention_bot_ids.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_channel_send(&params)
                            .await
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotChannelSent {
                            host_id: hid,
                            channel_id,
                            text,
                            explicit_mention_bot_ids,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotChannelSent {
                    host_id,
                    channel_id,
                    text,
                    explicit_mention_bot_ids,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotChannelRetry { host_id, params } => {
            let channel_id = params.channel_id.clone();
            let message_id = params.message_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    let hid = host_id.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .bot_channel_retry(&params)
                            .await
                            .map_err(|e| e.to_string());
                        emitter.send(BridgeEvent::BotChannelRetried {
                            host_id: hid,
                            channel_id,
                            message_id,
                            result,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::BotChannelRetried {
                    host_id,
                    channel_id,
                    message_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::BotTopicNew {
            host_id,
            bot_id,
            title,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_topic_new(&BotTopicNewParams {
                            bot_id: bid.clone(),
                            title,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotTopicCreated {
                        host_id: hid,
                        bot_id: bid,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotTopicCreated {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::HostDesktopActivity {
            idle_secs,
            window_focused,
        } => {
            let params = HostDesktopActivityParams {
                idle_secs,
                window_focused,
            };
            let local_target = RpcTarget::Local(ctx.local_rpc.clone());
            let local_params = params.clone();
            drop(tokio::spawn(async move {
                if let Err(err) = local_target.host_desktop_activity(&local_params).await {
                    debug!(%err, "local host.desktopActivity failed");
                }
            }));
            for remote in ctx.remote_sessions.values().cloned().map(RpcTarget::Remote) {
                let remote_params = params.clone();
                drop(tokio::spawn(async move {
                    if let Err(err) = remote.host_desktop_activity(&remote_params).await {
                        debug!(%err, "remote host.desktopActivity failed");
                    }
                }));
            }
        }
        BridgeCommand::BotConnectorPairingList {
            host_id,
            bot_id,
            connector_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let bid = bot_id.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_connector_pairing_list(&BotConnectorPairingListParams {
                            bot_id: bid.clone(),
                            connector_id,
                            only_pending: true,
                        })
                        .await
                        .map(|r| r.requests)
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotConnectorPairingsLoaded {
                        host_id: hid,
                        bot_id: bid,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorPairingsLoaded {
                host_id,
                bot_id,
                result: Err(err),
            }),
        },
        BridgeCommand::BotConnectorPairingResolve {
            host_id,
            code,
            approve,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let hid = host_id.clone();
                let code_clone = code.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .bot_connector_pairing_resolve(&BotConnectorPairingResolveParams {
                            code: code_clone.clone(),
                            approve,
                        })
                        .await
                        .map_err(|e| e.to_string());
                    emitter.send(BridgeEvent::BotConnectorPairingResolved {
                        host_id: hid,
                        code: code_clone,
                        approve,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::BotConnectorPairingResolved {
                host_id,
                code,
                approve,
                result: Err(err),
            }),
        },
        _ => {}
    }
}

/// Older hosts reserve empty topics without emitting any timeline events.
async fn resolve_legacy_topic_history(
    target: &RpcTarget,
    mut task: pigcode_protocol::BotTaskSummary,
) -> pigcode_protocol::BotTaskSummary {
    if task.has_conversation.is_none()
        && task.project_id.is_none()
        && task.worktree_id.is_none()
        && task.routine_id.is_none()
        && task.state == pigcode_protocol::BotTaskState::Idle
    {
        let params = pigcode_protocol::methods::ThreadEventsParams {
            thread_id: task.thread_id.clone(),
            after_seq: Some(0),
            before_seq: None,
            limit: Some(1),
        };
        if let Ok(events) = target
            .call_typed::<_, pigcode_protocol::methods::ThreadEventsResult>(
                pigcode_protocol::methods::shared::THREAD_EVENTS,
                Some(&params),
            )
            .await
        {
            task.has_conversation = Some(events.latest_seq > 0);
        }
    }
    task
}

async fn run_bot_terminal(
    host_id: HostId,
    params: pigcode_protocol::methods::BotTerminalOpenParams,
    remote: pigcode_client::RemoteRpcSession,
    emitter: crate::host_bridge::UiEmitter,
) {
    use crate::terminal_view::RemoteTerminalInput;
    use pigcode_client::remote::RemoteTerminalEvent;
    use pigcode_protocol::methods::{
        TerminalCloseParams, TerminalOpenResult, TerminalResizeParams, TerminalWriteParams,
        desktop_only, shared,
    };
    let mut events = remote.subscribe_terminal_events();
    let mut disconnected = remote.disconnected_rx();
    let result = remote
        .call_typed::<_, TerminalOpenResult>(desktop_only::BOT_TERMINAL_OPEN, Some(&params))
        .await;
    let terminal = match result {
        Ok(terminal) => terminal,
        Err(err) => {
            emitter.send(BridgeEvent::Toast(format!("打开助手终端失败：{err}")));
            return;
        }
    };
    let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
    let session_id = terminal.session_id.clone();
    let initial_size = (terminal.cols, terminal.rows);
    emitter.send(BridgeEvent::BotTerminalOpened {
        host_id: host_id.clone(),
        bot_id: params.bot_id,
        thread_id: params.thread_id,
        terminal,
        sender,
    });
    let resize = TerminalResizeParams {
        session_id: session_id.clone(),
        cols: initial_size.0,
        rows: initial_size.1,
    };
    let ready = remote
        .call_typed::<_, serde_json::Value>(shared::TERMINAL_RESIZE, Some(&resize))
        .await;
    if let Err(err) = &ready {
        emitter.send(BridgeEvent::Toast(format!("终端初始化失败：{err}")));
    }
    while ready.is_ok() {
        tokio::select! {
            _ = disconnected.changed() => break,
            event = events.recv() => match event {
                Ok(RemoteTerminalEvent::Output(event)) if event.session_id == session_id => {
                    emitter.send(BridgeEvent::BotTerminalOutput {
                        host_id: host_id.clone(), session_id: session_id.clone(), data: Some(event.data),
                    });
                }
                Ok(RemoteTerminalEvent::Exit(event)) if event.session_id == session_id => break,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    emitter.send(BridgeEvent::Toast("远程终端输出已中断，请重新打开终端".into()));
                    break;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                _ => {}
            },
            cmd = commands.recv() => {
                let result = match cmd {
                    Some(RemoteTerminalInput::Write(data)) => {
                        let request = TerminalWriteParams { session_id: session_id.clone(), data };
                        remote.call_typed::<_, serde_json::Value>(shared::TERMINAL_WRITE, Some(&request)).await
                    }
                    Some(RemoteTerminalInput::Resize(size)) => {
                        let request = TerminalResizeParams { session_id: session_id.clone(), cols: size.cols, rows: size.rows };
                        remote.call_typed::<_, serde_json::Value>(shared::TERMINAL_RESIZE, Some(&request)).await
                    }
                    None => break,
                };
                if let Err(err) = result {
                    emitter.send(BridgeEvent::Toast(format!("助手终端连接已中断：{err}")));
                    break;
                }
            }
        }
    }
    if remote.is_connected() {
        let request = TerminalCloseParams {
            session_id: session_id.clone(),
        };
        drop(
            remote
                .call_typed::<_, serde_json::Value>(shared::TERMINAL_CLOSE, Some(&request))
                .await,
        );
    }
    emitter.send(BridgeEvent::BotTerminalOutput {
        host_id,
        session_id,
        data: None,
    });
}
