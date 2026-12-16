//! Desktop full-access JSON-RPC 2.0 handlers for Pigcode Bots (20 shared + 23 desktop-only
//! methods, including `host.desktopActivity`).

use chrono::{SecondsFormat, Utc};
use pigcode_protocol::bots::{
    BotChannelCreateParams, BotChannelDeleteParams, BotChannelListParams, BotChannelMessagesParams,
    BotChannelRetryParams, BotChannelSendParams, BotChannelUpdateParams, BotConnectorDeleteParams,
    BotConnectorDispatchInboundParams, BotConnectorEventsParams, BotConnectorListParams,
    BotConnectorPairingListParams, BotConnectorPairingResolveParams, BotConnectorTestParams,
    BotConnectorUpsertParams, BotCreateParams, BotCreateResult, BotDeleteParams, BotDeleteResult,
    BotDocReadParams, BotDocWriteParams, BotDocWriteResult, BotEstopSetParams, BotGetParams,
    BotGetResult, BotItemAnswerParams, BotItemAnswerResult, BotItemListParams, BotItemSnoozeParams,
    BotItemSnoozeResult, BotLearningClearGuardsParams, BotLearningDecideParams,
    BotLearningListParams, BotLearningReviewParams, BotListParams, BotRoutineDeleteResult,
    BotRoutineIdParams, BotRoutineListParams, BotRoutineRunNowResult, BotRoutineToggleParams,
    BotRoutineToggleResult, BotRoutineUpsertParams, BotRoutineUpsertResult, BotSkillDeleteParams,
    BotSkillListParams, BotTaskArchiveParams, BotTaskArchiveResult, BotTaskCreateParams,
    BotTaskCreateResult, BotTaskListParams, BotTaskListResult, BotTopicNewParams, BotUpdateParams,
    BotUpdateResult, HostDesktopActivityParams, HostDesktopActivityResult, InitiatorKind,
};
use pigcode_protocol::domain::DeviceRole;
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;

use crate::bots::{BotError, BotRoutineScheduler, BotService};
use crate::rpc::desktop::{
    CallContext, DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params,
    encode_result, map_git_error, map_scheduler_error, map_storage_error,
};
use crate::storage::DEFAULT_BOT_LOG_LIMIT;

pub(super) fn require_bot_service(inner: &DesktopRpcInner) -> Result<BotService, RpcError> {
    inner
        .bot_service()
        .ok_or_else(|| RpcError::new(ErrorCode::InternalError, "当前主机未启用 Bot 服务"))
}

fn require_routine_scheduler(inner: &DesktopRpcInner) -> Result<BotRoutineScheduler, RpcError> {
    inner
        .routine_scheduler()
        .ok_or_else(|| RpcError::new(ErrorCode::InternalError, "当前主机未启动例程调度器"))
}

pub(crate) fn map_bot_error(err: BotError) -> RpcError {
    match err {
        BotError::Storage(storage_err) => map_storage_error(storage_err),
        BotError::Scheduler(sched_err) => map_scheduler_error(sched_err),
        BotError::Git(git_err) => map_git_error(git_err),
        other => RpcError::new(other.to_error_code(), other.to_string()),
    }
}

fn require_non_empty_id(raw: &str, field: &'static str) -> Result<(), RpcError> {
    if raw.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("{field} must not be empty"),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared Bot RPCs (Desktop Full-Access View)
// ---------------------------------------------------------------------------

/// `bot.list` — lists Bots and global `ESTOP` status.
pub(crate) async fn bot_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotListParams = decode_optional_params(params)?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bots(parsed.include_archived)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.get` — fetches full unredacted Bot configuration detail.
pub(crate) async fn bot_get(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotGetParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let detail = service
        .get_bot(&parsed.bot_id)
        .await
        .map_err(map_bot_error)?
        .for_role(DeviceRole::Desktop);
    encode_result(&BotGetResult { bot: detail })
}

/// `bot.task.list` — lists parallel side task threads owned by `botId`.
pub(crate) async fn bot_task_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotTaskListParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let mut tasks = service
        .list_tasks(&parsed.bot_id, parsed.include_archived)
        .await
        .map_err(map_bot_error)?;
    let drafts: std::collections::HashSet<_> = parsed.draft_thread_ids.into_iter().collect();
    tasks.retain(|task| task.has_conversation != Some(false) || drafts.contains(&task.thread_id));
    encode_result(&BotTaskListResult { tasks })
}

/// `bot.task.create` — creates and starts (or queues) a parallel side task thread for `botId`.
pub(crate) async fn bot_task_create(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotTaskCreateParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    if parsed.prompt.trim().is_empty()
        && parsed.project_id.is_none()
        && parsed.use_worktree != Some(true)
    {
        let task = service
            .open_topic_for_client(&parsed.bot_id, &parsed.title, &ctx.topic_draft_owner())
            .await
            .map_err(map_bot_error)?;
        return encode_result(&BotTaskCreateResult { task });
    }
    let initiator_ref = Some(ctx.device_id.as_ref().map_or_else(
        || "rpc:desktop".to_owned(),
        |d| format!("rpc:desktop:{}", d.0),
    ));
    let task = service
        .start_side_task(parsed, InitiatorKind::Person, initiator_ref, None, 0)
        .await
        .map_err(map_bot_error)?;
    encode_result(&BotTaskCreateResult { task })
}

pub(crate) async fn bot_workspace_get(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: pigcode_protocol::bots::BotWorkspaceParams = decode_required_params(params)?;
    let result = require_bot_service(inner)?
        .workspace_directories(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

pub(crate) async fn bot_task_rename(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: pigcode_protocol::bots::BotTaskRenameParams = decode_required_params(params)?;
    let task = require_bot_service(inner)?
        .rename_topic(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&BotTaskCreateResult { task })
}

/// `bot.task.archive` — archives or unarchives a Bot side task thread.
pub(crate) async fn bot_task_archive(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotTaskArchiveParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    require_non_empty_id(&parsed.thread_id.0, "threadId")?;
    let service = require_bot_service(inner)?;
    let task = if parsed.archived {
        service
            .archive_side_task(&parsed.bot_id, &parsed.thread_id, None)
            .await
            .map_err(map_bot_error)?
    } else {
        service
            .unarchive_side_task(&parsed.bot_id, &parsed.thread_id)
            .await
            .map_err(map_bot_error)?
    };
    encode_result(&BotTaskArchiveResult { task })
}

/// `bot.item.list` — lists Bot work items across all Bots or scoped to a single `botId`.
pub(crate) async fn bot_item_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotItemListParams = decode_optional_params(params)?;
    if let Some(ref bot_id) = parsed.bot_id {
        require_non_empty_id(&bot_id.0, "botId")?;
    }
    let service = require_bot_service(inner)?;
    let result = service.list_items(parsed).await.map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.item.answer` — answers a `NeedsYou` work item and triggers transactional outbox wakeup.
pub(crate) async fn bot_item_answer(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotItemAnswerParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.item_id.0, "itemId")?;
    let service = require_bot_service(inner)?;
    let actor = ctx
        .device_id
        .as_ref()
        .map_or_else(|| "desktop".to_owned(), |d| format!("desktop:{}", d.0));
    let item = service
        .answer_item_with_actor(parsed, &actor)
        .await
        .map_err(map_bot_error)?;
    if let Some(scheduler) = inner.routine_scheduler() {
        scheduler.wake();
    }
    encode_result(&BotItemAnswerResult { item })
}

/// `bot.item.snooze` — snoozes a `NeedsYou` work item for `1..=43_200` minutes.
pub(crate) async fn bot_item_snooze(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotItemSnoozeParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.item_id.0, "itemId")?;
    let service = require_bot_service(inner)?;
    let item = service.snooze_item(parsed).await.map_err(map_bot_error)?;
    encode_result(&BotItemSnoozeResult { item })
}

/// `bot.routine.list` — lists full unredacted Routines and recent run ledger rows for `botId`.
pub(crate) async fn bot_routine_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotRoutineListParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_routines(&parsed.bot_id, DEFAULT_BOT_LOG_LIMIT)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.routine.runNow` — triggers a Routine immediately via `BotRoutineScheduler`.
pub(crate) async fn bot_routine_run_now(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotRoutineIdParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.routine_id.0, "routineId")?;
    let scheduler = require_routine_scheduler(inner)?;
    let run = scheduler
        .trigger_routine_now(&parsed.routine_id)
        .await
        .map_err(map_bot_error)?;
    encode_result(&BotRoutineRunNowResult { run })
}

/// `bot.routine.toggle` — enables or disables a Routine (waking the scheduler when enabled).
pub(crate) async fn bot_routine_toggle(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotRoutineToggleParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.routine_id.0, "routineId")?;
    let service = require_bot_service(inner)?;
    let routine = service
        .toggle_routine(&parsed.routine_id, parsed.enabled)
        .await
        .map_err(map_bot_error)?;
    if routine.enabled
        && let Some(scheduler) = inner.routine_scheduler()
    {
        scheduler.wake();
    }
    encode_result(&BotRoutineToggleResult { routine })
}

/// `bot.estop.get` — returns current global fail-safe `ESTOP` status.
pub(crate) fn bot_estop_get(inner: &DesktopRpcInner) -> RpcResult {
    let service = require_bot_service(inner)?;
    encode_result(&service.estop_status())
}

/// `bot.estop.set` — engages or disengages global `ESTOP` atomically.
pub(crate) fn bot_estop_set(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotEstopSetParams = decode_required_params(params)?;
    let service = require_bot_service(inner)?;
    let status = service
        .set_estop(parsed.engaged, parsed.reason)
        .map_err(map_bot_error)?;
    if !status.engaged
        && let Some(scheduler) = inner.routine_scheduler()
    {
        scheduler.wake();
    }
    encode_result(&status)
}

// ---------------------------------------------------------------------------
// Desktop-Only Bot Management & Activity RPCs
// ---------------------------------------------------------------------------

/// `bot.create` — creates a new persistent Bot and provisions its `BotHome` directory.
pub(crate) async fn bot_create(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotCreateParams = decode_required_params(params)?;
    let service = require_bot_service(inner)?;
    let detail = service
        .create_bot(parsed)
        .await
        .map_err(map_bot_error)?
        .for_role(DeviceRole::Desktop);
    encode_result(&BotCreateResult { bot: detail })
}

/// `bot.update` — updates a Bot's configuration and permissions.
pub(crate) async fn bot_update(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotUpdateParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let unpausing = parsed.paused == Some(false);
    let service = require_bot_service(inner)?;
    let detail = service
        .update_bot(parsed)
        .await
        .map_err(map_bot_error)?
        .for_role(DeviceRole::Desktop);
    if unpausing && let Some(scheduler) = inner.routine_scheduler() {
        scheduler.wake();
    }
    encode_result(&BotUpdateResult { bot: detail })
}

/// `bot.delete` — deletes a Bot and optionally purges its `BotHome` files.
pub(crate) async fn bot_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotDeleteParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let deleted = service
        .delete_bot(&parsed.bot_id, parsed.purge_files)
        .await
        .map_err(map_bot_error)?;
    encode_result(&BotDeleteResult { deleted })
}

/// `bot.soul.read` — reads `<bot_home>/SOUL.md` (rejecting any `topic` parameter).
pub(crate) async fn bot_soul_read(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotDocReadParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    if parsed.topic.is_some() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "bot.soul.read does not accept a topic parameter",
        ));
    }
    let service = require_bot_service(inner)?;
    let doc = service
        .read_soul(&parsed.bot_id)
        .await
        .map_err(map_bot_error)?;
    encode_result(&doc)
}

/// `bot.soul.write` — atomically writes `<bot_home>/SOUL.md` (rejecting any `topic` parameter).
pub(crate) async fn bot_soul_write(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotDocWriteParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    if parsed.topic.is_some() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "bot.soul.write does not accept a topic parameter",
        ));
    }
    let service = require_bot_service(inner)?;
    let doc = service
        .write_soul(&parsed.bot_id, &parsed.content)
        .await
        .map_err(map_bot_error)?;
    let updated_at = doc
        .updated_at
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true));
    encode_result(&BotDocWriteResult { updated_at })
}

/// `bot.memory.read` — reads `<bot_home>/MEMORY.md` or `<bot_home>/memory/<topic>.md`.
pub(crate) async fn bot_memory_read(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotDocReadParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let doc = service
        .read_memory(&parsed.bot_id, parsed.topic.as_deref())
        .await
        .map_err(map_bot_error)?;
    encode_result(&doc)
}

/// `bot.memory.write` — atomically writes `<bot_home>/MEMORY.md` or `<bot_home>/memory/<topic>.md`.
pub(crate) async fn bot_memory_write(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotDocWriteParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let doc = service
        .write_memory(&parsed.bot_id, parsed.topic.as_deref(), &parsed.content)
        .await
        .map_err(map_bot_error)?;
    let updated_at = doc
        .updated_at
        .unwrap_or_else(|| Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true));
    encode_result(&BotDocWriteResult { updated_at })
}

/// `bot.routine.upsert` — creates or updates an Owner-configured Routine and wakes the scheduler
/// when enabled.
pub(crate) async fn bot_routine_upsert(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotRoutineUpsertParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let routine = service
        .upsert_owner_routine(parsed)
        .await
        .map_err(map_bot_error)?;
    if routine.enabled
        && let Some(scheduler) = inner.routine_scheduler()
    {
        scheduler.wake();
    }
    encode_result(&BotRoutineUpsertResult { routine })
}

/// `bot.routine.delete` — deletes a Bot Routine and its execution ledger rows.
pub(crate) async fn bot_routine_delete(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotRoutineIdParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.routine_id.0, "routineId")?;
    let service = require_bot_service(inner)?;
    let deleted = service
        .delete_routine(&parsed.routine_id)
        .await
        .map_err(map_bot_error)?;
    encode_result(&BotRoutineDeleteResult { deleted })
}

/// Maximum reported Desktop idle duration still recorded for per-Bot APNs suppression windows.
const MAX_DESKTOP_ACTIVITY_IDLE_SECS: u64 = 86_400;

/// `host.desktopActivity` — records Desktop foreground activity for Mobile APNs suppression.
pub(crate) fn host_desktop_activity(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: HostDesktopActivityParams = decode_required_params(params)?;
    let Some(tracker) = inner.desktop_activity() else {
        return encode_result(&HostDesktopActivityResult { recorded: false });
    };

    let source_id = ctx.peer_connection_id;
    if parsed.window_focused && parsed.idle_secs < MAX_DESKTOP_ACTIVITY_IDLE_SECS {
        let now_ms = Utc::now().timestamp_millis();
        let idle_ms =
            i64::try_from(u128::from(parsed.idle_secs).saturating_mul(1_000)).unwrap_or(i64::MAX);
        let activity_ms = now_ms.saturating_sub(idle_ms).max(1);
        tracker.record_source_activity_at_ms(source_id, activity_ms);
        encode_result(&HostDesktopActivityResult { recorded: true })
    } else {
        tracker.clear_source_activity(source_id);
        encode_result(&HostDesktopActivityResult { recorded: false })
    }
}

/// `bot.learning.list` — lists learning proposals, forgotten Re-add Guard count, and last review timestamp.
pub(crate) async fn bot_learning_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotLearningListParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_learnings(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.learning.review` — scans unreviewed Bot thread activity and distills memory/skill proposals.
pub(crate) async fn bot_learning_review(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotLearningReviewParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .review_bot_learnings(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.learning.decide` — approves or rejects a pending learning proposal (recording Re-add Guard on reject).
pub(crate) async fn bot_learning_decide(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotLearningDecideParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    require_non_empty_id(&parsed.proposal_id.0, "proposalId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .decide_bot_learning(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.learning.clearGuards` — clears forgotten-memory Re-add Guard fingerprints for a Bot.
pub(crate) async fn bot_learning_clear_guards(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotLearningClearGuardsParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .clear_bot_learning_guards(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.skill.list` — lists Bot-scoped learned skills under `<bot_home>/skills/<slug>/SKILL.md`.
pub(crate) async fn bot_skill_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotSkillListParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_skills(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.skill.delete` — removes a Bot-scoped learned skill from `<bot_home>/skills/<slug>/`.
pub(crate) async fn bot_skill_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotSkillDeleteParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    require_non_empty_id(&parsed.slug, "slug")?;
    let service = require_bot_service(inner)?;
    let result = service
        .delete_bot_skill(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.list` — lists all external connectors configured for a Bot.
pub(crate) async fn bot_connector_list(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorListParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_connectors(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.upsert` — creates or updates a Bot connector (sealing credentials via MasterKey).
pub(crate) async fn bot_connector_upsert(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorUpsertParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .upsert_bot_connector(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.delete` — deletes a Bot connector.
pub(crate) async fn bot_connector_delete(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorDeleteParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    require_non_empty_id(&parsed.connector_id.0, "connectorId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .delete_bot_connector(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.test` — runs an interactive connectivity/delivery check on a connector.
pub(crate) async fn bot_connector_test(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorTestParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    require_non_empty_id(&parsed.connector_id.0, "connectorId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .test_bot_connector(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.events` — lists recent inbound/outbound connector events for a Bot.
pub(crate) async fn bot_connector_events(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorEventsParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_connector_events(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.dispatchInbound` — verifies and dispatches an inbound external webhook payload.
pub(crate) async fn bot_connector_dispatch_inbound(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorDispatchInboundParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.route_token, "routeToken")?;
    let service = require_bot_service(inner)?;
    let result = service
        .dispatch_connector_inbound(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.pairingList` — lists pending or historical 8-digit DM pairing requests.
pub(crate) async fn bot_connector_pairing_list(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorPairingListParams = decode_optional_params(params)?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_connector_pairings(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.connector.pairingResolve` — approves or rejects a pending 8-digit DM pairing code.
pub(crate) async fn bot_connector_pairing_resolve(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotConnectorPairingResolveParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.code, "code")?;
    let service = require_bot_service(inner)?;
    let result = service
        .resolve_bot_connector_pairing(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.list` — lists all multi-Bot group channels on this Host.
pub(crate) async fn bot_channel_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotChannelListParams = decode_optional_params(params)?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_channels(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.create` — creates a new multi-Bot group channel.
pub(crate) async fn bot_channel_create(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotChannelCreateParams = decode_required_params(params)?;
    let service = require_bot_service(inner)?;
    let result = service
        .create_bot_channel(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.update` — updates a channel's name, topic, members, or default coordinator Bot.
pub(crate) async fn bot_channel_update(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotChannelUpdateParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.channel_id.0, "channelId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .update_bot_channel(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.delete` — deletes a multi-Bot group channel.
pub(crate) async fn bot_channel_delete(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotChannelDeleteParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.channel_id.0, "channelId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .delete_bot_channel(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.messages` — lists chronological messages inside a group channel.
pub(crate) async fn bot_channel_messages(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotChannelMessagesParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.channel_id.0, "channelId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .list_bot_channel_messages(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.send` — posts a user message and dispatches deterministic `@mention` runs.
pub(crate) async fn bot_channel_send(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotChannelSendParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.channel_id.0, "channelId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .send_bot_channel_message(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// `bot.channel.retry` — retries failed/skipped/interrupted Bot dispatches without re-running
/// already completed or live targets.
pub(crate) async fn bot_channel_retry(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: BotChannelRetryParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.channel_id.0, "channelId")?;
    require_non_empty_id(&parsed.message_id.0, "messageId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .retry_bot_channel_dispatch(parsed)
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

/// Opens a side topic while keeping the main conversation available.
pub(crate) async fn bot_topic_new(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: BotTopicNewParams = decode_required_params(params)?;
    require_non_empty_id(&parsed.bot_id.0, "botId")?;
    let service = require_bot_service(inner)?;
    let result = service
        .start_new_bot_topic(parsed, &ctx.topic_draft_owner())
        .await
        .map_err(map_bot_error)?;
    encode_result(&result)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
    use pigcode_protocol::bots::{
        BotAvatarConfig, BotCreateParams, BotCreateResult, BotDeleteParams, BotDeleteResult,
        BotDocReadParams, BotDocReadResult, BotDocWriteParams, BotDocWriteResult,
        BotEstopSetParams, BotEstopStatus, BotGetParams, BotGetResult, BotItemAnswerParams,
        BotItemAnswerResult, BotItemListParams, BotItemListResult, BotItemQuestion,
        BotItemSnoozeParams, BotItemSnoozeResult, BotItemStatus, BotListParams, BotListResult,
        BotPermissionLevel, BotRoutineDeleteResult, BotRoutineIdParams, BotRoutineListParams,
        BotRoutineListResult, BotRoutineMissedPolicy, BotRoutineRunNowResult,
        BotRoutineSessionMode, BotRoutineToggleParams, BotRoutineToggleResult,
        BotRoutineTriggerKind, BotRoutineUpsertParams, BotRoutineUpsertResult,
        BotTaskArchiveParams, BotTaskArchiveResult, BotTaskCreateParams, BotTaskCreateResult,
        BotTaskListParams, BotTaskListResult, BotTaskState, BotUpdateParams, BotUpdateResult,
        HostDesktopActivityParams, HostDesktopActivityResult,
    };
    use pigcode_protocol::domain::{
        AgentModelOption, CommandId, DeviceId, DevicePlatform, DeviceRole, PermissionMode, RunId,
        ThreadId,
    };
    use pigcode_protocol::methods::{RunStartParams, RunStartResult, desktop_only, shared};
    use pigcode_protocol::pairing::TransportChannel;
    use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::Notify;
    use uuid::Uuid;

    use crate::agents::{
        AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
        AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, McpBridgeEndpoint,
        RunEventSink, SendTurnRequest, TurnOutcome,
    };
    use crate::bots::BotItemAskParams;
    use crate::storage::{NewProject, NewThread};
    use crate::transport::AuthenticatedPeer;
    use crate::{HostConfig, HostRuntime, HostStartOptions};

    #[derive(Debug, Clone)]
    struct CapturedTurn {
        thread_id: ThreadId,
        run_id: RunId,
        prompt: String,
        model_id: Option<String>,
        permission_mode: PermissionMode,
        mcp_endpoint: Option<McpBridgeEndpoint>,
    }

    type SendFn = Arc<
        dyn Fn(
                SendTurnRequest,
                Arc<dyn RunEventSink>,
            ) -> BoxFuture<'static, Result<TurnOutcome, AgentError>>
            + Send
            + Sync,
    >;

    struct TestAdapter {
        id: String,
        send_fn: SendFn,
    }

    impl TestAdapter {
        fn recording(id: &str, turns: Arc<Mutex<Vec<CapturedTurn>>>) -> Arc<dyn AgentAdapter> {
            Arc::new(Self {
                id: id.to_owned(),
                send_fn: Arc::new(move |req, sink| {
                    let turns = Arc::clone(&turns);
                    Box::pin(async move {
                        let native_id = req
                            .native_session_id
                            .clone()
                            .unwrap_or_else(|| format!("native_{}", Uuid::new_v4().simple()));
                        turns
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                prompt: req.prompt.clone(),
                                model_id: req.policy.model_id.clone(),
                                permission_mode: req.policy.permission_mode,
                                mcp_endpoint: req.mcp_endpoint.clone(),
                            });
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "acknowledged".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some(native_id),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    })
                }),
            })
        }

        fn gated(
            id: &str,
            turns: Arc<Mutex<Vec<CapturedTurn>>>,
            started: Arc<Notify>,
            release: Arc<Notify>,
        ) -> Arc<dyn AgentAdapter> {
            Arc::new(Self {
                id: id.to_owned(),
                send_fn: Arc::new(move |req, sink| {
                    let turns = Arc::clone(&turns);
                    let started = Arc::clone(&started);
                    let release = Arc::clone(&release);
                    Box::pin(async move {
                        let native_id = req
                            .native_session_id
                            .clone()
                            .unwrap_or_else(|| format!("native_{}", Uuid::new_v4().simple()));
                        turns
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                prompt: req.prompt.clone(),
                                model_id: req.policy.model_id.clone(),
                                permission_mode: req.policy.permission_mode,
                                mcp_endpoint: req.mcp_endpoint.clone(),
                            });
                        started.notify_waiters();
                        release.notified().await;
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "done".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some(native_id),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    })
                }),
            })
        }
    }

    impl AgentAdapter for TestAdapter {
        fn id(&self) -> &str {
            &self.id
        }

        fn display_name(&self) -> &str {
            &self.id
        }

        fn features(&self) -> AgentFeatures {
            AgentFeatures {
                streaming_text: true,
                session_resume: true,
                mcp_http: true,
                ..AgentFeatures::default()
            }
        }

        fn detect<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
            Box::pin(async {
                Ok(AgentDetection {
                    available: true,
                    version: Some("1.0.0".to_owned()),
                    binary_path: None,
                    auth: None,
                    reason: None,
                })
            })
        }

        fn list_models<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn list_commands<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_session<'a>(
            &'a self,
            request: CreateSessionRequest,
        ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
            Box::pin(async move {
                Ok(AdapterSessionHandle {
                    session_id: format!("sess_{}", Uuid::new_v4().simple()),
                    native_session_id: request
                        .resume_native_session_id
                        .or_else(|| Some(format!("native_{}", Uuid::new_v4().simple()))),
                    live_only: false,
                })
            })
        }

        fn send<'a>(
            &'a self,
            request: SendTurnRequest,
            sink: Arc<dyn RunEventSink>,
        ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
            (self.send_fn)(request, sink)
        }

        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a RunId,
        ) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }

        fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    async fn call_desktop_ok<P: Serialize, R: DeserializeOwned>(
        runtime: &HostRuntime,
        method: &str,
        params: Option<&P>,
    ) -> R {
        let encoded = params.map(|p| serde_json::to_value(p).expect("encode params"));
        let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, encoded);
        let resp = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .dispatch_local(req)
            .await;
        match resp {
            RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode result"),
            RpcMessage::Failure(fail) => {
                panic!(
                    "expected success for `{method}`, got failure: {:?}",
                    fail.error
                )
            }
            other => panic!("unexpected RPC message for `{method}`: {other:?}"),
        }
    }

    async fn call_desktop_err<P: Serialize>(
        runtime: &HostRuntime,
        method: &str,
        params: Option<&P>,
    ) -> ErrorCode {
        let encoded = params.map(|p| serde_json::to_value(p).expect("encode params"));
        let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, encoded);
        let resp = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .dispatch_local(req)
            .await;
        match resp {
            RpcMessage::Failure(fail) => fail.error.code,
            other => panic!("expected failure for `{method}`, got: {other:?}"),
        }
    }

    async fn send_mcp_http_post(endpoint: &McpBridgeEndpoint, body: &str) -> (u16, Value) {
        let parsed = url::Url::parse(&endpoint.url).expect("parse mcp url");
        let host = parsed.host_str().expect("host");
        let port = parsed.port().expect("port");
        let addr: SocketAddr = format!("{host}:{port}").parse().expect("socket addr");
        let mut stream = TcpStream::connect(addr).await.expect("connect mcp");
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            parsed.path(),
            body.len()
        );
        stream.write_all(req.as_bytes()).await.expect("write mcp");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw).await.expect("read mcp");
        let text = String::from_utf8_lossy(&raw);
        let (head, payload) = text.split_once("\r\n\r\n").expect("split http");
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .expect("http status");
        let json_val = serde_json::from_str(payload).unwrap_or(Value::Null);
        (status, json_val)
    }

    async fn boot_test_host(adapter: Arc<dyn AgentAdapter>) -> (tempfile::TempDir, HostRuntime) {
        let dir = tempdir().expect("host tempdir");
        let mut cfg = HostConfig::resolve(Some(dir.path())).expect("host config");
        cfg.lan_port = None;
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.extra_adapters.push(adapter);
        let runtime = HostRuntime::start_with_options(opts)
            .await
            .expect("start HostRuntime");
        (dir, runtime)
    }

    #[tokio::test]
    async fn desktop_rpc_full_23_method_bot_and_activity_lifecycle() {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_dir, mut runtime) =
            boot_test_host(TestAdapter::recording("mock", Arc::clone(&turns))).await;

        // 1. bot.create + bot.list + bot.get + bot.update
        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Sentinel".to_owned(),
                slug: Some("sentinel".to_owned()),
                title: "Release Watcher".to_owned(),
                description: "Monitors releases".to_owned(),
                avatar: BotAvatarConfig {
                    accent_hex: Some("#2563eb".to_owned()),
                    emoji: Some("🛡️".to_owned()),
                    glyph: None,
                    chat_color_hex: None,
                },
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: Some("mock-v1".to_owned()),
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();
        assert_eq!(created.bot.summary.slug, "sentinel");

        let listed: BotListResult =
            call_desktop_ok(&runtime, shared::BOT_LIST, Some(&BotListParams::default())).await;
        assert_eq!(listed.bots.len(), 1);
        assert!(!listed.estop.engaged);

        let updated: BotUpdateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_UPDATE,
            Some(&BotUpdateParams {
                bot_id: bot_id.clone(),
                name: Some("Sentinel Prime".to_owned()),
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: None,
                excluded_folders: Some(vec!["/Users/owner/private-secrets".to_owned()]),
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: Some(3),
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            }),
        )
        .await;
        assert_eq!(updated.bot.summary.name, "Sentinel Prime");
        assert_eq!(
            updated.bot.excluded_folders,
            vec!["/Users/owner/private-secrets".to_owned()]
        );

        let fetched: BotGetResult = call_desktop_ok(
            &runtime,
            shared::BOT_GET,
            Some(&BotGetParams {
                bot_id: bot_id.clone(),
            }),
        )
        .await;
        assert_eq!(
            fetched.bot.excluded_folders,
            vec!["/Users/owner/private-secrets".to_owned()]
        );

        // 2. bot.soul.read / write (rejecting topic) & bot.memory.read / write (main + topical)
        let soul_err = call_desktop_err(
            &runtime,
            desktop_only::BOT_SOUL_READ,
            Some(&BotDocReadParams {
                bot_id: bot_id.clone(),
                topic: Some("nope".to_owned()),
            }),
        )
        .await;
        assert_eq!(soul_err, ErrorCode::InvalidParams);

        let soul_write_err = call_desktop_err(
            &runtime,
            desktop_only::BOT_SOUL_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: Some("nope".to_owned()),
                content: "bad".to_owned(),
            }),
        )
        .await;
        assert_eq!(soul_write_err, ErrorCode::InvalidParams);

        let soul_written: BotDocWriteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_SOUL_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: None,
                content: "# Soul\nStay calm and verify logs.\n".to_owned(),
            }),
        )
        .await;
        assert!(!soul_written.updated_at.is_empty());

        let soul_read: BotDocReadResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_SOUL_READ,
            Some(&BotDocReadParams {
                bot_id: bot_id.clone(),
                topic: None,
            }),
        )
        .await;
        assert!(soul_read.content.contains("Stay calm and verify logs."));

        let _mem_written: BotDocWriteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_MEMORY_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: Some("release-notes".to_owned()),
                content: "- Always tag v1.x on Fridays.\n".to_owned(),
            }),
        )
        .await;
        let mem_read: BotDocReadResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_MEMORY_READ,
            Some(&BotDocReadParams {
                bot_id: bot_id.clone(),
                topic: Some("release-notes".to_owned()),
            }),
        )
        .await;
        assert!(mem_read.content.contains("Always tag v1.x on Fridays."));

        // 3. bot.task.create / list / archive (archive + unarchive)
        let task_created: BotTaskCreateResult = call_desktop_ok(
            &runtime,
            shared::BOT_TASK_CREATE,
            Some(&BotTaskCreateParams {
                bot_id: bot_id.clone(),
                title: "Inspect logs".to_owned(),
                prompt: "Check CI errors".to_owned(),
                project_id: None,
                use_worktree: None,
            }),
        )
        .await;
        let side_tid = task_created.task.thread_id.clone();

        let blank: BotTaskCreateResult = call_desktop_ok(
            &runtime,
            shared::BOT_TASK_CREATE,
            Some(&BotTaskCreateParams {
                bot_id: bot_id.clone(),
                title: "新话题".into(),
                prompt: String::new(),
                project_id: None,
                use_worktree: None,
            }),
        )
        .await;
        assert_eq!(blank.task.has_conversation, Some(false));
        let tabs: BotTaskListResult = call_desktop_ok(
            &runtime,
            shared::BOT_TASK_LIST,
            Some(&BotTaskListParams {
                bot_id: bot_id.clone(),
                include_archived: false,
                draft_thread_ids: vec![blank.task.thread_id.clone()],
            }),
        )
        .await;
        assert!(
            tabs.tasks
                .iter()
                .any(|task| task.thread_id == blank.task.thread_id)
        );
        let task_list: BotTaskListResult = call_desktop_ok(
            &runtime,
            shared::BOT_TASK_LIST,
            Some(&BotTaskListParams {
                draft_thread_ids: Vec::new(),
                bot_id: bot_id.clone(),
                include_archived: false,
            }),
        )
        .await;
        assert_eq!(task_list.tasks.len(), 1);

        let archived: BotTaskArchiveResult = call_desktop_ok(
            &runtime,
            shared::BOT_TASK_ARCHIVE,
            Some(&BotTaskArchiveParams {
                bot_id: bot_id.clone(),
                thread_id: side_tid.clone(),
                archived: true,
            }),
        )
        .await;
        assert_eq!(archived.task.state, BotTaskState::Archived);

        let unarchived: BotTaskArchiveResult = call_desktop_ok(
            &runtime,
            shared::BOT_TASK_ARCHIVE,
            Some(&BotTaskArchiveParams {
                bot_id: bot_id.clone(),
                thread_id: side_tid.clone(),
                archived: false,
            }),
        )
        .await;
        assert_eq!(unarchived.task.state, BotTaskState::Idle);

        // 4. bot.item.list / snooze (bounds check) / answer
        let asked = runtime
            .bot_service()
            .expect("bot service")
            .ask_item(BotItemAskParams {
                bot_id: bot_id.clone(),
                item_id: None,
                title: Some("Cut release?".to_owned()),
                description: Some("All checks passed".to_owned()),
                thread_id: Some(side_tid.clone()),
                question: BotItemQuestion {
                    prompt: "Proceed with release?".to_owned(),
                    options: vec!["Ship".to_owned(), "Hold".to_owned()],
                    recommended_index: Some(0),
                    allow_free_text: true,
                },
                source: Some("bot".to_owned()),
                expected_version: None,
            })
            .await
            .expect("ask item");

        let item_list: BotItemListResult = call_desktop_ok(
            &runtime,
            shared::BOT_ITEM_LIST,
            Some(&BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: true,
                include_closed: false,
            }),
        )
        .await;
        assert_eq!(item_list.items.len(), 1);
        assert_eq!(item_list.items[0].id, asked.id);

        assert_eq!(
            call_desktop_err(
                &runtime,
                shared::BOT_ITEM_SNOOZE,
                Some(&BotItemSnoozeParams {
                    item_id: asked.id.clone(),
                    snooze_minutes: 0,
                }),
            )
            .await,
            ErrorCode::InvalidParams
        );
        assert_eq!(
            call_desktop_err(
                &runtime,
                shared::BOT_ITEM_SNOOZE,
                Some(&BotItemSnoozeParams {
                    item_id: asked.id.clone(),
                    snooze_minutes: 43_201,
                }),
            )
            .await,
            ErrorCode::InvalidParams
        );

        let snoozed: BotItemSnoozeResult = call_desktop_ok(
            &runtime,
            shared::BOT_ITEM_SNOOZE,
            Some(&BotItemSnoozeParams {
                item_id: asked.id.clone(),
                snooze_minutes: 30,
            }),
        )
        .await;
        assert!(snoozed.item.snoozed_until.is_some());

        let answered: BotItemAnswerResult = call_desktop_ok(
            &runtime,
            shared::BOT_ITEM_ANSWER,
            Some(&BotItemAnswerParams {
                item_id: asked.id.clone(),
                selected_option_index: Some(0),
                text: Some("Ship it!".to_owned()),
                expected_version: Some(snoozed.item.version),
            }),
        )
        .await;
        assert_eq!(answered.item.status, BotItemStatus::Working);

        // 5. bot.routine.upsert / list / toggle / runNow / delete
        // Reject Event trigger in Phase 1
        assert_eq!(
            call_desktop_err(
                &runtime,
                desktop_only::BOT_ROUTINE_UPSERT,
                Some(&BotRoutineUpsertParams {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Bad Event".to_owned(),
                    enabled: true,
                    trigger_kind: BotRoutineTriggerKind::Event,
                    schedule_spec: None,
                    timezone: "UTC".to_owned(),
                    precheck_cmd: None,
                    session_mode: BotRoutineSessionMode::Isolated,
                    target_project_id: None,
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "noop".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                }),
            )
            .await,
            ErrorCode::InvalidParams
        );

        // Reject past Once timestamp when enabled
        let past_iso =
            (Utc::now() - ChronoDuration::hours(1)).to_rfc3339_opts(SecondsFormat::Millis, true);
        assert_eq!(
            call_desktop_err(
                &runtime,
                desktop_only::BOT_ROUTINE_UPSERT,
                Some(&BotRoutineUpsertParams {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Expired Once".to_owned(),
                    enabled: true,
                    trigger_kind: BotRoutineTriggerKind::Once,
                    schedule_spec: Some(past_iso.clone()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: None,
                    session_mode: BotRoutineSessionMode::Isolated,
                    target_project_id: None,
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "noop".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                }),
            )
            .await,
            ErrorCode::InvalidParams
        );

        // Disabled past-dated Once draft can be saved, but toggling it enabled is rejected.
        let disabled_once: BotRoutineUpsertResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_ROUTINE_UPSERT,
            Some(&BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Expired Once Draft".to_owned(),
                enabled: false,
                trigger_kind: BotRoutineTriggerKind::Once,
                schedule_spec: Some(past_iso),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "noop".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            }),
        )
        .await;
        assert_eq!(
            call_desktop_err(
                &runtime,
                shared::BOT_ROUTINE_TOGGLE,
                Some(&BotRoutineToggleParams {
                    routine_id: disabled_once.routine.id.clone(),
                    enabled: true,
                }),
            )
            .await,
            ErrorCode::Conflict
        );
        let _: BotRoutineDeleteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_ROUTINE_DELETE,
            Some(&BotRoutineIdParams {
                routine_id: disabled_once.routine.id,
            }),
        )
        .await;

        // Reject control characters in precheckCmd and unlinked Workspace targetProjectId.
        assert_eq!(
            call_desktop_err(
                &runtime,
                desktop_only::BOT_ROUTINE_UPSERT,
                Some(&BotRoutineUpsertParams {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Bad Precheck".to_owned(),
                    enabled: true,
                    trigger_kind: BotRoutineTriggerKind::Interval,
                    schedule_spec: Some("60".to_owned()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: Some("echo hi\nrm -rf /".to_owned()),
                    session_mode: BotRoutineSessionMode::Isolated,
                    target_project_id: None,
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "noop".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                }),
            )
            .await,
            ErrorCode::InvalidParams
        );

        let unlinked_dir = _dir.path().join("unlinked-proj");
        std::fs::create_dir_all(&unlinked_dir).expect("mkdir unlinked");
        let unlinked_proj = runtime
            .storage()
            .expect("storage")
            .create_project(NewProject {
                id: None,
                name: "Unlinked".to_owned(),
                root_path: unlinked_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create unlinked project");
        assert_eq!(
            call_desktop_err(
                &runtime,
                desktop_only::BOT_ROUTINE_UPSERT,
                Some(&BotRoutineUpsertParams {
                    id: None,
                    bot_id: bot_id.clone(),
                    name: "Unlinked Workspace Routine".to_owned(),
                    enabled: true,
                    trigger_kind: BotRoutineTriggerKind::Interval,
                    schedule_spec: Some("60".to_owned()),
                    timezone: "UTC".to_owned(),
                    precheck_cmd: None,
                    session_mode: BotRoutineSessionMode::Isolated,
                    target_project_id: Some(unlinked_proj.id),
                    unattended_override: None,
                    agent_id: None,
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    prompt: "noop".to_owned(),
                    skill_refs: Vec::new(),
                    missed_run_policy: BotRoutineMissedPolicy::Skip,
                }),
            )
            .await,
            ErrorCode::Forbidden
        );

        // Owner 60s interval with precheckCmd succeeds on Desktop and preserves precheckCmd
        let upserted: BotRoutineUpsertResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_ROUTINE_UPSERT,
            Some(&BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Health Check".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("60".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("true".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Report status".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            }),
        )
        .await;
        let routine_id = upserted.routine.id.clone();
        assert_eq!(upserted.routine.precheck_cmd.as_deref(), Some("true"));
        assert!(upserted.routine.next_run_at.is_some());

        let toggled_off: BotRoutineToggleResult = call_desktop_ok(
            &runtime,
            shared::BOT_ROUTINE_TOGGLE,
            Some(&BotRoutineToggleParams {
                routine_id: routine_id.clone(),
                enabled: false,
            }),
        )
        .await;
        assert!(!toggled_off.routine.enabled);

        let toggled_on: BotRoutineToggleResult = call_desktop_ok(
            &runtime,
            shared::BOT_ROUTINE_TOGGLE,
            Some(&BotRoutineToggleParams {
                routine_id: routine_id.clone(),
                enabled: true,
            }),
        )
        .await;
        assert!(toggled_on.routine.enabled);
        assert!(toggled_on.routine.next_run_at.is_some());

        let run_now: BotRoutineRunNowResult = call_desktop_ok(
            &runtime,
            shared::BOT_ROUTINE_RUN_NOW,
            Some(&BotRoutineIdParams {
                routine_id: routine_id.clone(),
            }),
        )
        .await;
        assert_eq!(run_now.run.routine_id, routine_id);
        runtime
            .routine_scheduler()
            .expect("routine scheduler")
            .wait_for_active_dispatches()
            .await;

        let routine_list: BotRoutineListResult = call_desktop_ok(
            &runtime,
            shared::BOT_ROUTINE_LIST,
            Some(&BotRoutineListParams {
                bot_id: bot_id.clone(),
            }),
        )
        .await;
        assert_eq!(routine_list.routines.len(), 1);
        assert_eq!(
            routine_list.routines[0].precheck_cmd.as_deref(),
            Some("true")
        );
        assert!(!routine_list.recent_runs.is_empty());

        let deleted_routine: BotRoutineDeleteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_ROUTINE_DELETE,
            Some(&BotRoutineIdParams {
                routine_id: routine_id.clone(),
            }),
        )
        .await;
        assert!(deleted_routine.deleted);

        // 6. bot.estop.get / set
        let estop_on: BotEstopStatus = call_desktop_ok(
            &runtime,
            shared::BOT_ESTOP_SET,
            Some(&BotEstopSetParams {
                engaged: true,
                reason: Some("incident".to_owned()),
            }),
        )
        .await;
        assert!(estop_on.engaged);
        assert_eq!(estop_on.reason.as_deref(), Some("incident"));

        let estop_cur: BotEstopStatus =
            call_desktop_ok(&runtime, shared::BOT_ESTOP_GET, None::<&()>).await;
        assert!(estop_cur.engaged);

        let estop_off: BotEstopStatus = call_desktop_ok(
            &runtime,
            shared::BOT_ESTOP_SET,
            Some(&BotEstopSetParams {
                engaged: false,
                reason: None,
            }),
        )
        .await;
        assert!(!estop_off.engaged);

        // 7. host.desktopActivity updates live DesktopActivityTracker
        let tracker = runtime.desktop_activity().expect("desktop_activity");
        assert!(!tracker.is_desktop_active());

        let active_res: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 2,
                window_focused: true,
            }),
        )
        .await;
        assert!(active_res.recorded);
        assert!(tracker.is_desktop_active());

        let unfocused_res: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 0,
                window_focused: false,
            }),
        )
        .await;
        assert!(!unfocused_res.recorded);
        assert!(!tracker.is_desktop_active());

        let idle_res: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 60,
                window_focused: true,
            }),
        )
        .await;
        assert!(idle_res.recorded);
        assert!(!tracker.is_desktop_active());
        assert!(tracker.is_desktop_active_within(Duration::from_secs(90)));

        let stale_res: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 86_400,
                window_focused: true,
            }),
        )
        .await;
        assert!(!stale_res.recorded);
        assert!(!tracker.is_desktop_active_within(Duration::from_secs(90)));

        // 8. bot.delete purges BotHome cleanly
        let home_dir = runtime.profile_dir().join("bots").join("sentinel");
        assert!(home_dir.is_dir());
        let del_res: BotDeleteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_DELETE,
            Some(&BotDeleteParams {
                bot_id: bot_id.clone(),
                purge_files: true,
            }),
        )
        .await;
        assert!(del_res.deleted);
        assert!(!home_dir.exists());

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_run_start_on_bot_thread_injects_frozen_context_and_working_mcp_session_lease()
    {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let started_notify = Arc::new(Notify::new());
        let release_notify = Arc::new(Notify::new());
        let adapter = TestAdapter::gated(
            "mock",
            Arc::clone(&turns),
            Arc::clone(&started_notify),
            Arc::clone(&release_notify),
        );
        let (tmp, mut runtime) = boot_test_host(adapter).await;

        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Architect".to_owned(),
                slug: Some("architect".to_owned()),
                title: "Design".to_owned(),
                description: "Reviews specs".to_owned(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();
        let home_tid = created
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("home_thread_id");

        let _: BotDocWriteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_SOUL_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: None,
                content: "You are Architect Bot.".to_owned(),
            }),
        )
        .await;
        let _: BotDocWriteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_MEMORY_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: None,
                content: "- Always verify workspace invariants.".to_owned(),
            }),
        )
        .await;

        let run_res: RunStartResult = call_desktop_ok(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-bot-home-1".to_owned()),
                thread_id: home_tid.clone(),
                text: "Review this design".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;

        tokio::time::timeout(Duration::from_secs(5), started_notify.notified())
            .await
            .expect("adapter received bot run");

        let captured = {
            let guard = turns.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("captured turn")
        };
        assert_eq!(captured.thread_id, home_tid);
        assert_eq!(captured.run_id, run_res.run_id);
        assert!(captured.prompt.contains("<bot_soul>"));
        assert!(captured.prompt.contains("You are Architect Bot."));
        assert!(captured.prompt.contains("<bot_memory trust=\"data-only\">"));
        assert!(
            captured
                .prompt
                .contains("Always verify workspace invariants.")
        );
        assert!(captured.prompt.contains("Review this design"));

        let session_ep = captured.mcp_endpoint.expect("session mcp endpoint");
        assert!(
            session_ep.url.contains("/s/"),
            "expected per-run /s/<token> MCP endpoint, got {}",
            session_ep.url
        );

        // Live per-run session token can invoke built-in Bot MCP tools (`bot_quiet_finish`).
        let call_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "bot_quiet_finish",
                "arguments": { "summary": "quiet check ok" }
            }
        })
        .to_string();
        let (status, payload) = send_mcp_http_post(&session_ep, &call_body).await;
        assert_eq!(status, 200);
        assert_eq!(payload["result"]["isError"], Value::Bool(false));
        assert!(
            runtime
                .bot_service()
                .expect("bot_service")
                .is_run_quiet(&run_res.run_id)
        );

        // Release run and wait for completion + lease revocation.
        release_notify.notify_waiters();
        let _report = runtime
            .scheduler()
            .expect("scheduler")
            .wait_for_run(&run_res.run_id)
            .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let (after_status, _) = send_mcp_http_post(&session_ep, &call_body).await;
            if after_status == 401 || after_status == 403 || after_status == 404 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "per-run MCP session lease was not revoked after run completion (status={after_status})"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Control check: a normal non-Bot thread does NOT receive `<bot_soul>` or `/s/<token>`.
        let user_dir = tmp.path().join("normal-proj");
        std::fs::create_dir_all(&user_dir).expect("mkdir normal proj");
        let project = runtime
            .storage()
            .expect("storage")
            .create_project(NewProject {
                id: None,
                name: "Normal".to_owned(),
                root_path: user_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create project");
        let user_thread = runtime
            .storage()
            .expect("storage")
            .create_thread(NewThread {
                id: None,
                project_id: project.id,
                parent_thread_id: None,
                worktree_id: None,
                title: "User chat".to_owned(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create normal thread");

        let normal_run: RunStartResult = call_desktop_ok(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-user-1".to_owned()),
                thread_id: user_thread.id.clone(),
                text: "Plain user message".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), started_notify.notified())
            .await
            .expect("normal run started");
        release_notify.notify_waiters();
        let _ = runtime
            .scheduler()
            .expect("scheduler")
            .wait_for_run(&normal_run.run_id)
            .await;

        let normal_turn = {
            let guard = turns.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("normal turn")
        };
        assert!(!normal_turn.prompt.contains("<bot_soul>"));
        // Normal runs also receive a per-run `/s/<token>` lease (with `bot_id: None`) so BaseMcp
        // stays locked down with HTTP 401, while keeping a distinct token from Bot runs.
        assert!(
            normal_turn
                .mcp_endpoint
                .as_ref()
                .is_some_and(|ep| ep.url.contains("/s/"))
        );
        assert_ne!(
            normal_turn.mcp_endpoint.as_ref().map(|ep| ep.url.as_str()),
            Some(session_ep.url.as_str()),
        );

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_run_start_enforces_permission_ceiling_model_priority_and_fail_closed_when_detached()
     {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_tmp, mut runtime) =
            boot_test_host(TestAdapter::recording("mock", Arc::clone(&turns))).await;

        let ws_bot: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Scoped Bot".to_owned(),
                slug: Some("scoped-bot".to_owned()),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: Some("bot-default-model".to_owned()),
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let ws_home_tid = ws_bot
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("ws home thread");

        let ask_bot: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Ask Bot".to_owned(),
                slug: Some("ask-bot".to_owned()),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Ask,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let ask_home_tid = ask_bot
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("ask home thread");

        // Escalating past Workspace (`AutoAcceptEdits`) to `FullAccess` or `Auto` -> Forbidden!
        let err_full = call_desktop_err(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-desk-esc-1".to_owned()),
                thread_id: ws_home_tid.clone(),
                text: "Escalate".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::FullAccess),
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        assert_eq!(err_full, ErrorCode::Forbidden);

        let err_auto = call_desktop_err(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-desk-esc-2".to_owned()),
                thread_id: ws_home_tid.clone(),
                text: "Escalate auto".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::Auto),
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        assert_eq!(err_auto, ErrorCode::Forbidden);

        // Escalating past Ask (`ApprovalRequired`) to `AutoAcceptEdits` -> Forbidden!
        let err_ask = call_desktop_err(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-desk-esc-3".to_owned()),
                thread_id: ask_home_tid,
                text: "Escalate ask".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::AutoAcceptEdits),
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        assert_eq!(err_ask, ErrorCode::Forbidden);

        // Narrower permission (`ApprovalRequired` <= `AutoAcceptEdits`) + Bot model inheritance works.
        let narrowed: RunStartResult = call_desktop_ok(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-desk-narrow-1".to_owned()),
                thread_id: ws_home_tid.clone(),
                text: "Use bot default model".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::ApprovalRequired),
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        let _ = runtime
            .scheduler()
            .expect("scheduler")
            .wait_for_run(&narrowed.run_id)
            .await;
        let first_turn = {
            let guard = turns.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("first turn")
        };
        assert_eq!(first_turn.permission_mode, PermissionMode::ApprovalRequired);
        assert_eq!(
            first_turn.model_id.as_deref(),
            Some("bot-default-model"),
            "Bot default_model_id must win when explicit model_id is omitted"
        );

        // Explicit `model_id` overrides `bot.default_model_id`.
        let explicit: RunStartResult = call_desktop_ok(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-desk-explicit-model".to_owned()),
                thread_id: ws_home_tid.clone(),
                text: "Use explicit model".to_owned(),
                instance_id: None,
                model_id: Some("explicit-override-model".to_owned()),
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        let _ = runtime
            .scheduler()
            .expect("scheduler")
            .wait_for_run(&explicit.run_id)
            .await;
        let second_turn = {
            let guard = turns.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("second turn")
        };
        assert_eq!(second_turn.permission_mode, PermissionMode::AutoAcceptEdits);
        assert_eq!(
            second_turn.model_id.as_deref(),
            Some("explicit-override-model")
        );

        // Fail-closed: once `bot_service` is detached (e.g. shutting down), Desktop `run.start`
        // targeting a Bot thread MUST reject with `Conflict` rather than falling back to bare scheduler!
        runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .desktop()
            .expect("desktop dispatcher")
            .set_bot_service(None);
        let turns_before = turns.lock().unwrap_or_else(|p| p.into_inner()).len();
        let err_detached = call_desktop_err(
            &runtime,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-desk-detached".to_owned()),
                thread_id: ws_home_tid,
                text: "Should fail closed".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        assert_eq!(err_detached, ErrorCode::Conflict);
        assert_eq!(
            turns.lock().unwrap_or_else(|p| p.into_inner()).len(),
            turns_before
        );

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn desktop_activity_tracks_per_source_peers_disconnect_and_custom_suppression_window() {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_tmp, mut runtime) = boot_test_host(TestAdapter::recording("mock", turns)).await;
        let desktop = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .desktop()
            .expect("desktop dispatcher");
        let tracker = runtime.desktop_activity().expect("desktop_activity");

        // Local Desktop becomes active.
        let local_active: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 1,
                window_focused: true,
            }),
        )
        .await;
        assert!(local_active.recorded);
        assert!(tracker.is_desktop_active());

        // Remote Desktop peer reporting `window_focused: false` MUST NOT clear local Desktop!
        let remote_peer = AuthenticatedPeer {
            connection_id: Uuid::new_v4(),
            device_id: DeviceId("remote-desktop-1".to_owned()),
            device_name: "MacBook Pro".to_owned(),
            platform: DevicePlatform::Macos,
            role: DeviceRole::Desktop,
            channel: TransportChannel::Lan,
            protocol_version: 1,
            capabilities: Vec::new(),
        };
        let remote_unfocus_req = RpcRequest::new(
            "req-remote-unfocus",
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(
                serde_json::to_value(HostDesktopActivityParams {
                    idle_secs: 0,
                    window_focused: false,
                })
                .expect("encode params"),
            ),
        );
        let resp = desktop
            .dispatch_for_peer(&remote_peer, remote_unfocus_req)
            .await;
        match resp {
            RpcMessage::Success(ok) => {
                let parsed: HostDesktopActivityResult =
                    serde_json::from_value(ok.result).expect("decode result");
                assert!(!parsed.recorded);
            }
            other => panic!("unexpected response: {other:?}"),
        }
        assert!(
            tracker.is_desktop_active(),
            "unfocused remote Desktop must not wipe local Desktop activity"
        );

        // Clear local Desktop; then remote Desktop reports active -> tracker becomes active.
        let _: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 0,
                window_focused: false,
            }),
        )
        .await;
        assert!(!tracker.is_desktop_active());

        let remote_focus_req = RpcRequest::new(
            "req-remote-focus",
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(
                serde_json::to_value(HostDesktopActivityParams {
                    idle_secs: 2,
                    window_focused: true,
                })
                .expect("encode params"),
            ),
        );
        let _ = desktop
            .dispatch_for_peer(&remote_peer, remote_focus_req)
            .await;
        assert!(tracker.is_desktop_active());

        // Disconnecting remote Desktop clears its activity slot immediately.
        desktop.unregister_peer(remote_peer.connection_id);
        assert!(
            !tracker.is_desktop_active(),
            "unregister_peer must clear disconnected remote Desktop's activity slot"
        );

        // Custom per-Bot `desktop_suppress_secs > 30s`: `idle_secs = 35` with `window_focused = true`
        // is recorded so a 60s suppression window still treats Desktop as active!
        let custom_res: HostDesktopActivityResult = call_desktop_ok(
            &runtime,
            desktop_only::HOST_DESKTOP_ACTIVITY,
            Some(&HostDesktopActivityParams {
                idle_secs: 35,
                window_focused: true,
            }),
        )
        .await;
        assert!(custom_res.recorded);
        assert!(!tracker.is_desktop_active());
        assert!(tracker.is_desktop_active_within(Duration::from_secs(60)));

        runtime.shutdown().await;
    }
}
