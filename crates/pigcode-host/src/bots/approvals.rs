//! Reviewable approvals initiated by Host policy, independent of Agent-authored questions.
use std::path::{Path, PathBuf};

use pigcode_protocol::{
    BotChannelId, BotExternalActionPolicy, BotId, BotItemId, BotItemQuestion, BotItemStatus,
    BotPermissionLevel, BotRoutineId, BotUnattendedPolicy, InitiatorKind, RunId, ThreadId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::mcp_tools::BUILTIN_BOT_TOOL_NAMES;
use super::policy::{
    BotPolicySnapshot, PolicyAction, PolicyOutcome, classify_external_tool_verb,
    is_reviewable_approval_payload, is_sensitive_key_name, redact_inline_secrets,
};
use super::{BotError, BotRunRequest, BotService};
use crate::agents::{
    ApprovalPolicyDecision, ApprovalRequest, BoxFuture, McpToolEffect, McpToolHandler,
    McpToolOutput, RunApprovalPolicy, ToolCallContext,
};
use crate::storage::bot_approvals::{APPROVAL_ALLOWED_OPTION, ToolApprovalClaim};
use crate::storage::{
    BotItemOutboxEvent, BotItemRecord, BotRecord, NewBotItem, redact_urls_in_text,
};

/// Upper-bound policy constraints propagated across multi-Bot `@mention` handoffs so a lower-privilege
/// source Bot can never escalate via a higher-privilege peer Bot's permission/external/unattended settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffPolicyCap {
    #[serde(default = "default_handoff_permission_level")]
    pub max_permission_level: BotPermissionLevel,
    pub max_external_action_policy: BotExternalActionPolicy,
    pub max_unattended_policy: BotUnattendedPolicy,
    /// Orthogonal root boundary constraint: `true` whenever any hop in the handoff chain is
    /// `Workspace`, ensuring out-of-root writes/shell commands remain hard-denied even when folded
    /// with an `Ask + Auto` peer.
    #[serde(default)]
    pub restrict_to_allowed_roots: bool,
}

const fn default_handoff_permission_level() -> BotPermissionLevel {
    BotPermissionLevel::Ask
}

impl HandoffPolicyCap {
    #[must_use]
    pub const fn from_bot(bot: &BotRecord) -> Self {
        Self {
            max_permission_level: bot.permission_level,
            max_external_action_policy: bot.external_action_policy,
            max_unattended_policy: bot.unattended_policy,
            restrict_to_allowed_roots: matches!(
                bot.permission_level,
                BotPermissionLevel::Workspace
            ),
        }
    }

    #[must_use]
    pub const fn strictest(a: Self, b: Self) -> Self {
        let perm = match (a.max_permission_level, b.max_permission_level) {
            (BotPermissionLevel::Ask, _) | (_, BotPermissionLevel::Ask) => BotPermissionLevel::Ask,
            (BotPermissionLevel::Workspace, _) | (_, BotPermissionLevel::Workspace) => {
                BotPermissionLevel::Workspace
            }
            (BotPermissionLevel::Full, BotPermissionLevel::Full) => BotPermissionLevel::Full,
        };
        let ext = match (a.max_external_action_policy, b.max_external_action_policy) {
            (BotExternalActionPolicy::Auto, BotExternalActionPolicy::Auto) => {
                BotExternalActionPolicy::Auto
            }
            _ => BotExternalActionPolicy::Ask,
        };
        let unatt = match (a.max_unattended_policy, b.max_unattended_policy) {
            (BotUnattendedPolicy::FailClosed, _) | (_, BotUnattendedPolicy::FailClosed) => {
                BotUnattendedPolicy::FailClosed
            }
            (BotUnattendedPolicy::ParkNeedsYou, _) | (_, BotUnattendedPolicy::ParkNeedsYou) => {
                BotUnattendedPolicy::ParkNeedsYou
            }
            (BotUnattendedPolicy::Auto, BotUnattendedPolicy::Auto) => BotUnattendedPolicy::Auto,
        };
        Self {
            max_permission_level: perm,
            max_external_action_policy: ext,
            max_unattended_policy: unatt,
            restrict_to_allowed_roots: a.restrict_to_allowed_roots
                || b.restrict_to_allowed_roots
                || matches!(a.max_permission_level, BotPermissionLevel::Workspace)
                || matches!(b.max_permission_level, BotPermissionLevel::Workspace),
        }
    }

    pub(super) fn apply_to(&self, policy: &mut BotPolicySnapshot) {
        let clamped = Self::strictest(
            *self,
            Self {
                max_permission_level: policy.permission_level,
                max_external_action_policy: policy.external_action_policy,
                max_unattended_policy: policy.effective_unattended_policy(),
                restrict_to_allowed_roots: policy.restrict_to_allowed_roots,
            },
        );
        policy.permission_level = clamped.max_permission_level;
        policy.external_action_policy = clamped.max_external_action_policy;
        policy.unattended_policy = clamped.max_unattended_policy;
        policy.unattended_override = Some(clamped.max_unattended_policy);
        policy.restrict_to_allowed_roots = clamped.restrict_to_allowed_roots;
    }
}

/// Built-in Bot MCP tools stripped on reply/handoff turns (`InitiatorKind::Handoff` / `depth > 0`)
/// to prevent runaway side-task/routine spawning or uncapped home/side-thread privilege escalation
/// during Bot-to-Bot collaboration.
const HANDOFF_STRIPPED_BOT_TOOLS: &[&str] = &[
    "bot_task_start",
    "bot_task_message",
    "bot_task_close",
    "bot_routine_manage",
];

/// Built-in Bot MCP tools stripped on external IM / group-chat turns (`InitiatorKind::Channel`)
/// so prompt-injected channel messages cannot spawn arbitrary Git worktrees / persistent side
/// tasks, steer `bot_home`, close owner side tasks, or read/create/toggle owner routines (which
/// execute as `InitiatorKind::Routine`).
const CHANNEL_STRIPPED_BOT_TOOLS: &[&str] = &[
    "bot_task_start",
    "bot_task_message",
    "bot_task_close",
    "bot_routine_manage",
];

/// Strictly read-only / coordination built-in Bot MCP tools permitted to bypass Plan Mode
/// (`forbid_auto_approve = true`) via `AllowExplicit` without mutating host state or spawning
/// non-Plan-Mode side threads.
const PLAN_MODE_ALLOWED_BUILTIN_BOT_TOOLS: &[&str] = &[
    "bot_history_search",
    "bot_memory_search",
    "bot_item_ask",
    "bot_quiet_finish",
];

const APPROVAL_RUN_PREFIX: &str = "run_policy_";

pub(super) fn tool_approval_resume_id(item: &BotItemId) -> RunId {
    RunId(format!("{APPROVAL_RUN_PREFIX}{}", item.0))
}

pub(super) fn tool_approval_for_run(run: &RunId) -> Option<BotItemId> {
    run.0
        .strip_prefix(APPROVAL_RUN_PREFIX)
        .map(|id| BotItemId(id.to_owned()))
}

pub(crate) struct PolicyApprovalRequest {
    pub kind: &'static str,
    pub subject_id: String,
    pub key: String,
    pub fingerprint: String,
    pub title: String,
    pub action: String,
    pub handoff_cap: Option<HandoffPolicyCap>,
}

pub(super) fn approval_fingerprint(mut value: Value) -> String {
    value.sort_all_objects();
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

impl BotService {
    pub(crate) async fn park_policy_action(
        &self,
        bot: &BotRecord,
        thread_id: Option<ThreadId>,
        request: PolicyApprovalRequest,
    ) -> Result<BotItemId, BotError> {
        if !is_reviewable_approval_payload(&request.action)
            || redact_inline_secrets(&request.action) != request.action
        {
            return Err(BotError::Forbidden(
                "待审批动作无法完整、安全地展示".to_owned(),
            ));
        }
        let handoff_cap_json = request
            .handoff_cap
            .and_then(|cap| serde_json::to_string(&cap).ok());
        let (item, created) = self
            .storage()
            .create_policy_approval(
                NewBotItem {
                    bot_id: bot.id.clone(),
                    title: request.title,
                    description: String::new(),
                    status: BotItemStatus::NeedsYou,
                    source: "host-policy".to_owned(),
                    thread_id,
                    question: Some(BotItemQuestion {
                        prompt: request.action,
                        options: vec!["仅允许本次".to_owned(), "拒绝".to_owned()],
                        recommended_index: None,
                        allow_free_text: false,
                    }),
                    wait_reason: None,
                },
                request.kind,
                request.subject_id,
                request.key,
                request.fingerprint,
                handoff_cap_json,
            )
            .await?;
        let id = item.id.clone();
        if created {
            self.emit_item_changed(&item.into_summary(self.host_id()));
            self.emit_bot_changed(&bot.id).await;
        }
        Ok(id)
    }

    pub(super) async fn notify_policy_item(&self, item: BotItemRecord) {
        let bot = item.bot_id.clone();
        self.emit_item_changed(&item.into_summary(self.host_id()));
        self.emit_bot_changed(&bot).await;
    }

    pub(super) async fn resume_tool_approval(
        &self,
        answer: &BotItemOutboxEvent,
        approval: crate::storage::bot_approvals::BotActionApproval,
    ) -> Result<(), BotError> {
        let origin_run_id = RunId(approval.subject_id);
        let restored_handoff_cap: Option<HandoffPolicyCap> = approval
            .handoff_cap_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        if answer
            .payload
            .get("selectedOptionIndex")
            .and_then(Value::as_u64)
            != Some(u64::from(APPROVAL_ALLOWED_OPTION))
        {
            return self
                .dismiss_unused_tool_approval(&answer.item_id, "已拒绝此工具操作")
                .await;
        }
        let storage = self.storage();
        let resume_id = tool_approval_resume_id(&answer.item_id);
        // A crash after queuing this continuation must never create a second run for the answer.
        if storage.get_run(resume_id.clone()).await?.is_some() {
            return Ok(());
        }
        let Some(origin) = storage
            .get_run(origin_run_id.clone())
            .await?
            .filter(|run| Some(&run.thread_id) == answer.thread_id.as_ref())
        else {
            return self
                .dismiss_unused_tool_approval(&answer.item_id, "原工具运行已无法恢复")
                .await;
        };
        let Some(initiator) = storage.get_run_initiator(&origin_run_id).await? else {
            return self
                .dismiss_unused_tool_approval(&answer.item_id, "缺少原运行的发起上下文")
                .await;
        };
        if let Some(id) = self
            .tool_routine_id(
                initiator.initiator_ref.as_deref(),
                initiator.root_run_id.as_ref(),
            )
            .await?
            && storage.get_bot_routine(&id).await?.is_none()
        {
            return self
                .dismiss_unused_tool_approval(&answer.item_id, "原例程已移除")
                .await;
        }
        let Some(item) = storage
            .get_bot_item(&answer.item_id)
            .await?
            .filter(|item| item.status == BotItemStatus::Working)
        else {
            return Ok(());
        };
        if storage
            .get_thread(origin.thread_id.clone())
            .await?
            .is_none_or(|thread| thread.archived_at.is_some())
        {
            return self
                .dismiss_unused_tool_approval(&answer.item_id, "原会话已归档或移除")
                .await;
        }
        let Some(session) = storage.get_agent_session(origin.agent_session_id).await? else {
            return self
                .dismiss_unused_tool_approval(&answer.item_id, "原 Agent 实例已无法恢复")
                .await;
        };

        let details = item
            .question
            .as_ref()
            .map(|q| q.prompt.as_str())
            .unwrap_or_default();
        let details = details
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let origin_thread_id = origin.thread_id.clone();
        let watch_root_run_id = initiator
            .root_run_id
            .clone()
            .or_else(|| Some(origin_run_id.clone()));
        let handoff_depth = initiator.handoff_depth;
        let mut request = BotRunRequest::new(
            answer.bot_id.clone(),
            origin.thread_id,
            format!(
                "用户已批准重试一次原工具操作。使用原参数重试并继续原任务。\n<reviewed_action trust=\"data-only\">{details}</reviewed_action>"
            ),
        );
        request.initiator_kind = initiator.initiator_kind;
        request.initiator_ref = initiator.initiator_ref;
        request.root_run_id = watch_root_run_id.clone();
        request.handoff_depth = handoff_depth;
        request.agent_id = Some(session.agent_id);
        request.instance_id = session.instance_id;
        // Restore persisted handoff privilege cap (falling back fail-closed if a legacy handoff
        // approval row predates `handoff_cap_json`) so resuming a parked handoff approval never
        // escalates the target Bot's effective permission, external-action, or unattended tier.
        let effective_cap = restored_handoff_cap.or_else(|| {
            if initiator.initiator_kind == InitiatorKind::Handoff || initiator.handoff_depth > 0 {
                Some(HandoffPolicyCap {
                    max_permission_level: BotPermissionLevel::Ask,
                    max_external_action_policy: BotExternalActionPolicy::Ask,
                    max_unattended_policy: BotUnattendedPolicy::FailClosed,
                    restrict_to_allowed_roots: true,
                })
            } else {
                None
            }
        });
        let target_bot = storage.get_bot(&answer.bot_id).await?;
        let target_mode = target_bot
            .as_ref()
            .map(|b| crate::storage::bots::permission_level_to_thread_mode(b.permission_level))
            .unwrap_or(pigcode_protocol::PermissionMode::ApprovalRequired);
        if let Some(cap) = effective_cap {
            request.handoff_policy_cap = Some(cap);
            let cap_mode =
                crate::storage::bots::permission_level_to_thread_mode(cap.max_permission_level);
            request.permission_mode_override =
                Some(super::channels::min_permission_mode(cap_mode, target_mode));
        }
        let watch_effective_mode = request.permission_mode_override.unwrap_or(target_mode);
        let target_policy_cap = target_bot
            .as_ref()
            .map(HandoffPolicyCap::from_bot)
            .unwrap_or(HandoffPolicyCap {
                max_permission_level: BotPermissionLevel::Ask,
                max_external_action_policy: BotExternalActionPolicy::Ask,
                max_unattended_policy: BotUnattendedPolicy::FailClosed,
                restrict_to_allowed_roots: true,
            });
        let watch_effective_cap = match request.handoff_policy_cap {
            Some(cap) => HandoffPolicyCap::strictest(cap, target_policy_cap),
            None => target_policy_cap,
        };
        // Subscribe BEFORE launching the resumed run so fast adapters never race past the channel
        // reply watcher (otherwise approving a parked NeedsYou tool card would drop the final
        // channel reply instead of relaying it back to `bot_channel_messages`).
        let channel_watch = request
            .initiator_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("channel:"))
            .map(|cid| {
                (
                    BotChannelId(cid.to_owned()),
                    self.scheduler().subscribe_events(),
                )
            });
        let started = self.start_bot_run_with_id(request, Some(resume_id)).await?;
        if let Some((ch_id, events_rx)) = channel_watch {
            let svc_clone = self.clone();
            let bot_id_watch = answer.bot_id.clone();
            let bot_name_watch = target_bot
                .as_ref()
                .map(|b| b.name.clone())
                .unwrap_or_default();
            let run_id_watch = started.run_id.clone();
            let root_id_for_handoff = watch_root_run_id.unwrap_or(started.run_id);
            drop(tokio::spawn(async move {
                svc_clone
                    .watch_channel_bot_reply(
                        events_rx,
                        ch_id,
                        None,
                        origin_thread_id,
                        bot_id_watch,
                        bot_name_watch,
                        run_id_watch,
                        root_id_for_handoff,
                        handoff_depth,
                        watch_effective_mode,
                        watch_effective_cap,
                    )
                    .await;
            }));
        }
        Ok(())
    }

    pub(super) async fn dismiss_unused_tool_approval(
        &self,
        item: &BotItemId,
        note: &str,
    ) -> Result<(), BotError> {
        if let Some(item) = self
            .storage()
            .dismiss_policy_approval(item, note.to_owned())
            .await?
        {
            self.notify_policy_item(item).await;
        }
        Ok(())
    }

    async fn tool_routine_id(
        &self,
        initiator_ref: Option<&str>,
        root: Option<&RunId>,
    ) -> Result<Option<BotRoutineId>, BotError> {
        if let Some(id) = initiator_ref.and_then(|reference| reference.strip_prefix("routine:")) {
            return Ok(Some(BotRoutineId(id.to_owned())));
        }
        let Some(root) = root else {
            return Ok(None);
        };
        Ok(self
            .storage()
            .get_run_initiator(root)
            .await?
            .and_then(|ancestor| ancestor.initiator_ref)
            .and_then(|reference| {
                reference
                    .strip_prefix("routine:")
                    .map(|id| BotRoutineId(id.to_owned()))
            }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn check_mcp_policy(
        &self,
        ctx: &ToolCallContext,
        initiator: InitiatorKind,
        initiator_ref: Option<&str>,
        handoff_cap: Option<HandoffPolicyCap>,
        live_plan_mode: bool,
        handler: &dyn McpToolHandler,
        arguments: &Value,
    ) -> Result<(), BotError> {
        let tool = handler.descriptor();

        // Reply-turn tool stripping: prevent chained multi-Bot handoffs from spawning new side
        // tasks, creating routines, or executing external irreversible tools.
        if (initiator == InitiatorKind::Handoff || ctx.handoff_depth > 0)
            && HANDOFF_STRIPPED_BOT_TOOLS.contains(&tool.name.as_str())
        {
            return Err(BotError::Forbidden(format!(
                "群聊接力回复轮禁止调用 `{}`",
                tool.name
            )));
        }
        if initiator == InitiatorKind::Channel
            && CHANNEL_STRIPPED_BOT_TOOLS.contains(&tool.name.as_str())
        {
            return Err(BotError::Forbidden(format!(
                "外部通道或群聊对话轮禁止调用 `{}`",
                tool.name
            )));
        }

        if let Some(bot_id_raw) = ctx.bot_id.as_ref()
            && let Some(bot) = self.storage().get_bot(&BotId(bot_id_raw.clone())).await?
        {
            let grants = super::tool_relay::parse_bot_tool_grants(&bot.tool_grants);
            if !super::tool_relay::grants_allow_builtin_tool(&grants, &tool.name) {
                return Err(BotError::Forbidden(format!(
                    "Bot 工具授权策略（tool_grants）拒绝调用内置工具「{}」",
                    tool.name
                )));
            }
        }

        let destructive_hint = match handler.effect() {
            McpToolEffect::HostManaged => {
                if let Some(bot_id_raw) = ctx.bot_id.as_ref() {
                    let bot_id = BotId(bot_id_raw.clone());
                    let bot = self
                        .storage()
                        .get_bot(&bot_id)
                        .await?
                        .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
                    if bot.archived_at.is_some() {
                        return Err(BotError::Forbidden("Bot 已归档".to_owned()));
                    }
                    if initiator != InitiatorKind::Person {
                        if self.estop_status().engaged {
                            return Err(BotError::EstopEngaged(self.estop_status().reason));
                        }
                        if bot.paused {
                            return Err(BotError::Forbidden("Bot 已暂停".to_owned()));
                        }
                    }
                }
                // Round 5 P1-2: Enforce Plan Mode directly inside `BotMcpGate` (the single
                // authoritative gate across Claude, Codex direct HTTP MCP, and ACP) so mutating
                // built-in Bot tools cannot escape Plan Mode on Codex or double-prompt on Claude.
                let allowed_in_plan_mode = PLAN_MODE_ALLOWED_BUILTIN_BOT_TOOLS
                    .contains(&tool.name.as_str())
                    || (tool.name == "bot_routine_manage"
                        && arguments.get("action").and_then(Value::as_str) == Some("list"));
                if live_plan_mode && !allowed_in_plan_mode {
                    if initiator == InitiatorKind::Person {
                        if contains_sensitive_arguments(arguments) {
                            return Err(BotError::Forbidden(
                                "工具参数含敏感字段，无法完整、安全地展示审批卡".to_owned(),
                            ));
                        }
                        let resolution = self
                            .scheduler()
                            .approvals()
                            .request_host_tool_approval(
                                &ctx.thread_id,
                                &ctx.run_id,
                                pigcode_protocol::ApprovalPayload {
                                    tool_name: tool.name.clone(),
                                    summary: Some(format!(
                                        "规划模式下 Bot 请求调用内置操作工具 `{}`",
                                        tool.name
                                    )),
                                    command: None,
                                    input: Some(arguments.clone()),
                                    risk_level: Some("medium".to_owned()),
                                    allows_session_grant: false,
                                },
                                None,
                                &ctx.cancel,
                            )
                            .await
                            .map_err(|err| {
                                BotError::Conflict(format!("等待规划模式审批失败: {err}"))
                            })?;
                        if !resolution.is_allowed() {
                            return Err(BotError::Forbidden(
                                "规划模式下已拒绝执行该变更类内置工具".to_owned(),
                            ));
                        }
                        if ctx.cancel.is_cancelled() {
                            return Err(BotError::Forbidden("Bot 运行已取消".to_owned()));
                        }
                        if let Some(bot_id_raw) = ctx.bot_id.as_ref() {
                            let bot_id = BotId(bot_id_raw.clone());
                            let live_bot = self
                                .storage()
                                .get_bot(&bot_id)
                                .await?
                                .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
                            self.enforce_mutation_gates(&live_bot, initiator)?;
                        }
                    } else {
                        return Err(BotError::Forbidden(
                            "规划模式（Plan Mode）下无人值守运行禁止调用变更类内置工具".to_owned(),
                        ));
                    }
                }
                return Ok(());
            }
            McpToolEffect::ReadOnly => {
                if let Some(bot_id_raw) = ctx.bot_id.as_ref() {
                    let bot_id = BotId(bot_id_raw.clone());
                    let bot = self
                        .storage()
                        .get_bot(&bot_id)
                        .await?
                        .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
                    if bot.archived_at.is_some() {
                        return Err(BotError::Forbidden("Bot 已归档".to_owned()));
                    }
                    if initiator != InitiatorKind::Person {
                        if self.estop_status().engaged {
                            return Err(BotError::EstopEngaged(self.estop_status().reason));
                        }
                        if bot.paused {
                            return Err(BotError::Forbidden("Bot 已暂停".to_owned()));
                        }
                    }
                }
                return Ok(());
            }
            McpToolEffect::ExternalReadOnly => {
                if let Some(bot_id_raw) = ctx.bot_id.as_ref() {
                    let bot_id = BotId(bot_id_raw.clone());
                    let bot = self
                        .storage()
                        .get_bot(&bot_id)
                        .await?
                        .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
                    if bot.archived_at.is_some() {
                        return Err(BotError::Forbidden("Bot 已归档".to_owned()));
                    }
                    if initiator != InitiatorKind::Person {
                        if self.estop_status().engaged {
                            return Err(BotError::EstopEngaged(self.estop_status().reason));
                        }
                        if bot.paused {
                            return Err(BotError::Forbidden("Bot 已暂停".to_owned()));
                        }
                    }
                    let policy = self.build_policy_snapshot(&bot).await?;
                    let action = PolicyAction::ExternalRead {
                        tool_name: tool.name.clone(),
                        target: arguments.to_string(),
                    };
                    let decision = policy.evaluate(initiator, &action);
                    let audit = policy.to_audit_event(
                        Some(ctx.run_id.clone()),
                        initiator,
                        initiator_ref.map(str::to_owned),
                        &action,
                        &decision,
                    );
                    if let Err(err) = self.storage().append_bot_audit_event(audit).await {
                        tracing::debug!(%err, "failed to record external read-only MCP audit");
                    }
                }
                return Ok(());
            }
            McpToolEffect::External { destructive_hint } => destructive_hint,
        };

        if initiator == InitiatorKind::Handoff || ctx.handoff_depth > 0 {
            return Err(BotError::Forbidden(format!(
                "群聊接力回复轮禁止执行外部工具 `{}`",
                tool.name
            )));
        }

        let category = classify_external_tool_verb(&tool.name, destructive_hint)
            .ok_or_else(|| BotError::Forbidden("此工具缺少可识别的 Bot 操作分类".to_owned()))?;
        let bot_id = BotId(
            ctx.bot_id
                .clone()
                .ok_or_else(|| BotError::Forbidden("缺少 Bot 会话".to_owned()))?,
        );
        let bot = self
            .storage()
            .get_bot(&bot_id)
            .await?
            .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
        self.enforce_mutation_gates(&bot, initiator)?;
        let mut policy = self.build_policy_snapshot(&bot).await?;
        if let Some(id) = self
            .tool_routine_id(initiator_ref, ctx.root_run_id.as_ref())
            .await?
        {
            let routine = self
                .storage()
                .get_bot_routine(&id)
                .await?
                .filter(|routine| routine.bot_id == bot.id)
                .ok_or_else(|| BotError::Forbidden("发起工具调用的例程已移除".to_owned()))?;
            policy.unattended_override = routine.unattended_override;
        }
        if let Some(cap) = handoff_cap {
            cap.apply_to(&mut policy);
        }
        let action = PolicyAction::ExternalIrreversible {
            category,
            tool_name: tool.name.clone(),
            target: arguments.to_string(),
            destructive_hint,
        };
        let mut decision = policy.evaluate(initiator, &action);
        if live_plan_mode && decision.outcome == PolicyOutcome::Allow {
            if initiator == InitiatorKind::Person {
                decision = super::policy::PolicyEvaluation {
                    outcome: PolicyOutcome::AskInteractive,
                    reason: "规划模式（Plan Mode）下调用外部写入工具需明确批准".to_owned(),
                };
            } else {
                decision = match policy.effective_unattended_policy() {
                    BotUnattendedPolicy::ParkNeedsYou => super::policy::PolicyEvaluation {
                        outcome: PolicyOutcome::ParkNeedsYou,
                        reason: "规划模式（Plan Mode）下无人值守外部写入工具需挂起待处理审批"
                            .to_owned(),
                    },
                    BotUnattendedPolicy::FailClosed | BotUnattendedPolicy::Auto => {
                        super::policy::PolicyEvaluation {
                            outcome: PolicyOutcome::Deny,
                            reason: "规划模式（Plan Mode）下无人值守运行禁止自动执行外部写入工具"
                                .to_owned(),
                        }
                    }
                };
            }
        }
        let audit = policy.to_audit_event(
            Some(ctx.run_id.clone()),
            initiator,
            initiator_ref.map(str::to_owned),
            &action,
            &decision,
        );
        self.storage().append_bot_audit_event(audit).await?;
        if decision.outcome == PolicyOutcome::Allow {
            return Ok(());
        }
        if decision.outcome == PolicyOutcome::Deny {
            return Err(BotError::Forbidden(decision.reason));
        }
        if decision.outcome == PolicyOutcome::AskInteractive {
            if contains_sensitive_arguments(arguments) {
                return Err(BotError::Forbidden(
                    "工具参数含敏感字段，无法完整、安全地展示审批卡".to_owned(),
                ));
            }
            let resolution = self
                .scheduler()
                .approvals()
                .request_host_tool_approval(
                    &ctx.thread_id,
                    &ctx.run_id,
                    pigcode_protocol::ApprovalPayload {
                        tool_name: tool.name.clone(),
                        summary: Some(format!("Bot 请求调用外部工具 `{}`", tool.name)),
                        command: None,
                        input: Some(arguments.clone()),
                        risk_level: Some(
                            if destructive_hint { "high" } else { "medium" }.to_owned(),
                        ),
                        allows_session_grant: false,
                    },
                    None,
                    &ctx.cancel,
                )
                .await
                .map_err(|err| BotError::Conflict(format!("等待外部工具审批失败: {err}")))?;
            if resolution.is_allowed() {
                if ctx.cancel.is_cancelled() {
                    return Err(BotError::Forbidden("Bot 运行已取消".to_owned()));
                }
                let live_bot = self
                    .storage()
                    .get_bot(&bot_id)
                    .await?
                    .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
                self.enforce_mutation_gates(&live_bot, initiator)?;
                return Ok(());
            }
            return Err(BotError::Forbidden(
                resolution
                    .reason
                    .unwrap_or_else(|| "用户已拒绝执行该外部工具".to_owned()),
            ));
        }

        let fingerprint = approval_fingerprint(serde_json::json!({
            "tool": tool,
            "arguments": arguments,
            "category": category.as_str(),
            "destructive": destructive_hint,
        }));
        if let Some(id) = tool_approval_for_run(&ctx.run_id) {
            match self
                .storage()
                .claim_tool_approval(&id, &bot.id, &ctx.thread_id, fingerprint.clone())
                .await?
            {
                ToolApprovalClaim::Granted(item) => {
                    self.notify_policy_item(*item).await;
                    self.enforce_mutation_gates(&bot, initiator)?;
                    return Ok(());
                }
                ToolApprovalClaim::DifferentAction => {
                    return Err(BotError::Forbidden(
                        "本次审批只允许原工具与原参数".to_owned(),
                    ));
                }
                ToolApprovalClaim::Unavailable => {}
            }
        }
        if contains_sensitive_arguments(arguments) {
            return Err(BotError::Forbidden(
                "工具参数含敏感字段，无法完整、安全地展示".to_owned(),
            ));
        }
        let action = format!(
            "允许工具 {} 执行一次？\n{}",
            tool.name,
            serde_json::to_string_pretty(arguments)
                .map_err(|err| BotError::InvalidInput(err.to_string()))?
        );
        let _item = self
            .park_policy_action(
                &bot,
                Some(ctx.thread_id.clone()),
                PolicyApprovalRequest {
                    kind: "tool",
                    subject_id: ctx.run_id.0.clone(),
                    key: format!("tool:{}:{fingerprint}", ctx.run_id.0),
                    fingerprint,
                    title: format!("确认工具操作 · {}", tool.name),
                    action,
                    handoff_cap,
                },
            )
            .await?;

        // Release the original Agent turn after persisting the decision. The RPC response
        // remains independent of the adapter's interrupt round-trip.
        let scheduler = self.scheduler().clone();
        let (thread_id, run_id) = (ctx.thread_id.clone(), ctx.run_id.clone());
        tokio::spawn(async move {
            if let Err(err) = scheduler.interrupt_run(&thread_id, Some(&run_id)).await {
                tracing::warn!(%err, run_id = %run_id.0, "failed to interrupt parked Bot turn");
            }
        });
        Err(BotError::Forbidden(
            "工具操作已挂起，等待主人在待你处理卡片中确认".to_owned(),
        ))
    }

    /// Evaluates Bot security policy + audit log + interactive/parked approval for a third-party
    /// MCP tool call routed through [`super::tool_relay::BotToolRelay`].
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn check_external_relay_tool_policy(
        &self,
        grant: &super::tool_relay::RelayRunGrant,
        server_id: &str,
        server_name: &str,
        tool_name: &str,
        qualified_tool_name: &str,
        arguments: &Value,
        read_only_hint: Option<bool>,
        destructive_hint: bool,
    ) -> Result<(), BotError> {
        let bot = self
            .storage()
            .get_bot(&grant.bot_id)
            .await?
            .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
        if bot.archived_at.is_some() {
            return Err(BotError::Forbidden("Bot 已归档".to_owned()));
        }

        let classified = classify_external_tool_verb(qualified_tool_name, destructive_hint);
        let is_read_only =
            read_only_hint == Some(true) && !destructive_hint && classified.is_none();

        if is_read_only {
            if grant.initiator != InitiatorKind::Person {
                if self.estop_status().engaged {
                    return Err(BotError::EstopEngaged(self.estop_status().reason));
                }
                if bot.paused {
                    return Err(BotError::Forbidden("Bot 已暂停".to_owned()));
                }
            }
            let policy = self.build_policy_snapshot(&bot).await?;
            let action = PolicyAction::ExternalRead {
                tool_name: qualified_tool_name.to_owned(),
                target: arguments.to_string(),
            };
            let decision = policy.evaluate(grant.initiator, &action);
            let audit = policy.to_audit_event(
                Some(grant.run_id.clone()),
                grant.initiator,
                grant.initiator_ref.clone(),
                &action,
                &decision,
            );
            if let Err(err) = self.storage().append_bot_audit_event(audit).await {
                tracing::debug!(%err, "failed to record relay external read audit");
            }
            return Ok(());
        }

        if grant.initiator == InitiatorKind::Handoff || grant.handoff_depth > 0 {
            return Err(BotError::Forbidden(format!(
                "群聊接力回复轮禁止执行第三方外部写操作 `{qualified_tool_name}`"
            )));
        }

        self.enforce_mutation_gates(&bot, grant.initiator)?;
        let mut policy = self.build_policy_snapshot(&bot).await?;
        if let Some(id) = self
            .tool_routine_id(grant.initiator_ref.as_deref(), grant.root_run_id.as_ref())
            .await?
        {
            let routine = self
                .storage()
                .get_bot_routine(&id)
                .await?
                .filter(|routine| routine.bot_id == bot.id)
                .ok_or_else(|| BotError::Forbidden("发起工具调用的例程已移除".to_owned()))?;
            policy.unattended_override = routine.unattended_override;
        }
        if let Some(cap) = grant.handoff_cap {
            cap.apply_to(&mut policy);
        }

        let category =
            classified.unwrap_or(super::policy::ExternalIrreversibleCategory::ExternalSendToOther);
        let action = PolicyAction::ExternalIrreversible {
            category,
            tool_name: qualified_tool_name.to_owned(),
            target: arguments.to_string(),
            destructive_hint,
        };
        let live_plan_mode = grant
            .live_plan_mode
            .load(std::sync::atomic::Ordering::Acquire);
        let mut decision = policy.evaluate(grant.initiator, &action);

        // Round 4 & 5: Enforce live Plan Mode directly inside `BotToolRelay` BEFORE writing
        // `bot_audit_events` so audit logs record the actual post-Plan-Mode outcome (`ask`/`deny`)
        // and mid-turn `PolicyModeChanged` transitions take effect immediately.
        if live_plan_mode && decision.outcome == PolicyOutcome::Allow {
            if grant.initiator == InitiatorKind::Person {
                decision = super::policy::PolicyEvaluation {
                    outcome: PolicyOutcome::AskInteractive,
                    reason: "规划模式（Plan Mode）下调用第三方写入工具需明确批准".to_owned(),
                };
            } else {
                decision = match policy.effective_unattended_policy() {
                    BotUnattendedPolicy::ParkNeedsYou => super::policy::PolicyEvaluation {
                        outcome: PolicyOutcome::ParkNeedsYou,
                        reason: "规划模式（Plan Mode）下无人值守第三方写入工具需挂起待处理审批"
                            .to_owned(),
                    },
                    BotUnattendedPolicy::FailClosed | BotUnattendedPolicy::Auto => {
                        super::policy::PolicyEvaluation {
                            outcome: PolicyOutcome::Deny,
                            reason: "规划模式（Plan Mode）下无人值守运行禁止自动执行第三方写入工具"
                                .to_owned(),
                        }
                    }
                };
            }
        }

        let audit = policy.to_audit_event(
            Some(grant.run_id.clone()),
            grant.initiator,
            grant.initiator_ref.clone(),
            &action,
            &decision,
        );
        self.storage().append_bot_audit_event(audit).await?;

        match decision.outcome {
            PolicyOutcome::Allow => Ok(()),
            PolicyOutcome::Deny => Err(BotError::Forbidden(decision.reason)),
            PolicyOutcome::AskInteractive => {
                if contains_sensitive_arguments(arguments) {
                    return Err(BotError::Forbidden(
                        "工具参数含敏感字段，无法完整、安全地展示审批卡".to_owned(),
                    ));
                }
                let resolution = self
                    .scheduler()
                    .approvals()
                    .request_host_tool_approval(
                        &grant.thread_id,
                        &grant.run_id,
                        pigcode_protocol::ApprovalPayload {
                            tool_name: qualified_tool_name.to_owned(),
                            summary: Some(format!(
                                "Bot 请求调用第三方外部工具 `{qualified_tool_name}`"
                            )),
                            command: None,
                            input: Some(arguments.clone()),
                            risk_level: Some(
                                if destructive_hint { "high" } else { "medium" }.to_owned(),
                            ),
                            allows_session_grant: false,
                        },
                        None,
                        &grant.cancel,
                    )
                    .await
                    .map_err(|err| {
                        BotError::Forbidden(format!("无法完成第三方工具交互式审批：{err}"))
                    })?;
                if resolution.decision == pigcode_protocol::ApprovalDecision::Deny {
                    return Err(BotError::Forbidden(format!(
                        "用户已拒绝第三方工具 `{qualified_tool_name}` 调用"
                    )));
                }
                // Re-verify live Bot state, ESTOP, pause, and run cancellation after interactive wait.
                if grant.cancel.is_cancelled() {
                    return Err(BotError::Forbidden("Bot 运行已取消".to_owned()));
                }
                let live_bot = self
                    .storage()
                    .get_bot(&grant.bot_id)
                    .await?
                    .ok_or_else(|| BotError::NotFound("Bot 已移除".to_owned()))?;
                if live_bot.archived_at.is_some() {
                    return Err(BotError::Forbidden("Bot 已归档".to_owned()));
                }
                self.enforce_mutation_gates(&live_bot, grant.initiator)?;
                let live_grants = super::tool_relay::parse_bot_tool_grants(&live_bot.tool_grants);
                if !super::tool_relay::grants_allow_tool(
                    &live_grants,
                    server_id,
                    server_name,
                    tool_name,
                ) {
                    return Err(BotError::Forbidden(format!(
                        "Bot 工具授权策略（tool_grants）已变更，拒绝调用第三方工具 `{qualified_tool_name}`"
                    )));
                }
                Ok(())
            }
            PolicyOutcome::ParkNeedsYou => {
                let fingerprint = approval_fingerprint(serde_json::json!({
                    "relay_tool": qualified_tool_name,
                    "arguments": arguments,
                    "category": category.as_str(),
                    "destructive": destructive_hint,
                }));
                if let Some(id) = tool_approval_for_run(&grant.run_id) {
                    match self
                        .storage()
                        .claim_tool_approval(&id, &bot.id, &grant.thread_id, fingerprint.clone())
                        .await?
                    {
                        ToolApprovalClaim::Granted(item) => {
                            self.notify_policy_item(*item).await;
                            self.enforce_mutation_gates(&bot, grant.initiator)?;
                            return Ok(());
                        }
                        ToolApprovalClaim::DifferentAction => {
                            return Err(BotError::Forbidden(
                                "本次审批只允许原工具与原参数".to_owned(),
                            ));
                        }
                        ToolApprovalClaim::Unavailable => {}
                    }
                }
                if contains_sensitive_arguments(arguments) {
                    return Err(BotError::Forbidden(
                        "工具参数含敏感字段，无法完整、安全地展示".to_owned(),
                    ));
                }
                let action_text = format!(
                    "允许第三方工具 {} 执行一次？\n{}",
                    qualified_tool_name,
                    serde_json::to_string_pretty(arguments)
                        .map_err(|err| BotError::InvalidInput(err.to_string()))?
                );
                let _item = self
                    .park_policy_action(
                        &bot,
                        Some(grant.thread_id.clone()),
                        PolicyApprovalRequest {
                            kind: "tool",
                            subject_id: grant.run_id.0.clone(),
                            key: format!("relay:{}:{fingerprint}", grant.run_id.0),
                            fingerprint,
                            title: format!("确认第三方工具操作 · {qualified_tool_name}"),
                            action: action_text,
                            handoff_cap: grant.handoff_cap,
                        },
                    )
                    .await?;
                let scheduler = self.scheduler().clone();
                let (tid, rid) = (grant.thread_id.clone(), grant.run_id.clone());
                tokio::spawn(async move {
                    if let Err(err) = scheduler.interrupt_run(&tid, Some(&rid)).await {
                        tracing::warn!(%err, run_id = %rid.0, "failed to interrupt parked Bot relay turn");
                    }
                });
                Err(BotError::Forbidden(
                    "第三方工具操作已挂起，等待主人在待你处理卡片中确认".to_owned(),
                ))
            }
        }
    }
}

pub(super) fn blocked_tool_response(err: BotError) -> McpToolOutput {
    match err {
        BotError::Forbidden(_) | BotError::EstopEngaged(_) => McpToolOutput::error(err.to_string()),
        other => {
            tracing::warn!(error = %other, "Bot tool policy check failed");
            McpToolOutput::error("Host could not verify permission for this Bot tool")
        }
    }
}

pub(super) fn contains_sensitive_arguments(value: &Value) -> bool {
    match value {
        // R10-P1-4: Use `redact_all_urls = false` so ordinary web/repo/PR URLs do not hard-deny
        // legitimate approval cards while credentialed URLs, sensitive query/fragment tokens, and
        // webhook token URLs are still flagged.
        Value::String(s) => redact_inline_secrets(s) != *s || redact_urls_in_text(s, false) != *s,
        Value::Array(values) => values.iter().any(contains_sensitive_arguments),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| is_sensitive_key_name(key) || contains_sensitive_arguments(value)),
        _ => false,
    }
}

/// Per-run [`RunApprovalPolicy`] wired by `BotService` into `ApprovalBridge`:
/// 1. Auto-approves Pigcode's own Host-verified `mcp__pigcode-mcp-bridge__<bot_tool>` calls
///    exclusively inside active Bot sessions (except tools stripped on `Handoff` reply turns),
///    preventing Quiet Run and unattended `Workspace`/`Ask` deadlocks while keeping non-Bot runs
///    strictly untouched.
/// 2. Enforces `ESTOP`, `excluded_folders` / `allowed_roots` on file/shell tool approval payloads,
///    and `unattended_policy` (`FailClosed` / `ParkNeedsYou` / `Auto`) on unattended runs so they
///    never hang indefinitely on interactive `pending_requests`.
#[derive(Debug)]
pub(super) struct BotRunApprovalPolicy {
    pub service: BotService,
    pub bot_id: BotId,
    pub initiator: InitiatorKind,
    pub initiator_ref: Option<String>,
    pub root_run_id: Option<RunId>,
    pub handoff_depth: u8,
    pub handoff_cap: Option<HandoffPolicyCap>,
}

fn is_regex_search_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "grep" | "rg" | "ripgrep" | "search" | "grep_search"
    ) || lower.ends_with("__grep")
        || lower.ends_with("__grep_search")
        || lower.ends_with("__ripgrep")
        || lower.ends_with("__rg")
}

fn extract_candidate_paths(value: &Value, skip_regex_pattern: bool, out: &mut Vec<PathBuf>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let norm: String = k
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let is_path_key = matches!(
                    norm.as_str(),
                    "path"
                        | "paths"
                        | "filepath"
                        | "filepaths"
                        | "uri"
                        | "uris"
                        | "fileuri"
                        | "fileuris"
                        | "resourceuri"
                        | "notebookpath"
                        | "targetfile"
                        | "targetpath"
                        | "oldpath"
                        | "newpath"
                        | "source"
                        | "src"
                        | "cwd"
                        | "workdir"
                        | "directory"
                        | "dir"
                        | "filename"
                        | "file"
                        | "files"
                        | "dest"
                        | "destination"
                        | "grantroot"
                        | "root"
                        | "roots"
                        | "write"
                        | "read"
                        | "writable"
                        | "readable"
                );
                let is_patch_key = matches!(norm.as_str(), "patch" | "diff" | "unifieddiff");
                let is_search_pattern_key =
                    norm == "glob" || (norm == "pattern" && !skip_regex_pattern);
                if matches!(norm.as_str(), "changes" | "filechanges")
                    && let Some(files_map) = v.as_object()
                {
                    for (file_key, file_val) in files_map {
                        let trimmed = file_key.trim();
                        if !trimmed.is_empty() {
                            out.push(PathBuf::from(trimmed));
                        }
                        extract_candidate_paths(file_val, skip_regex_pattern, out);
                    }
                    continue;
                }
                if is_path_key {
                    if let Some(s) = v.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            out.push(PathBuf::from(trimmed));
                        }
                    } else if let Some(arr) = v.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                let trimmed = s.trim();
                                if !trimmed.is_empty() {
                                    out.push(PathBuf::from(trimmed));
                                }
                            } else {
                                extract_candidate_paths(item, skip_regex_pattern, out);
                            }
                        }
                    } else {
                        extract_candidate_paths(v, skip_regex_pattern, out);
                    }
                } else if is_patch_key {
                    if let Some(s) = v.as_str() {
                        extract_patch_paths(s, out);
                    } else {
                        extract_candidate_paths(v, skip_regex_pattern, out);
                    }
                } else if is_search_pattern_key {
                    // Only treat `pattern` / `glob` values as candidate paths when they actually
                    // look like filesystem paths (never fail-closed on regexes like `~foo`).
                    if let Some(s) = v.as_str() {
                        let trimmed = s.trim();
                        if looks_like_search_pattern_path(trimmed) {
                            out.push(PathBuf::from(trimmed));
                        }
                    } else if let Some(arr) = v.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                let trimmed = s.trim();
                                if looks_like_search_pattern_path(trimmed) {
                                    out.push(PathBuf::from(trimmed));
                                }
                            }
                        }
                    }
                } else {
                    extract_candidate_paths(v, skip_regex_pattern, out);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                extract_candidate_paths(item, skip_regex_pattern, out);
            }
        }
        _ => {}
    }
}

fn looks_like_search_pattern_path(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    if raw.starts_with('/')
        || raw.starts_with("~/")
        || raw.starts_with("~\\")
        || raw.starts_with("\\\\")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains("..")
    {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn is_readonly_agent_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "read"
            | "read_file"
            | "view"
            | "view_file"
            | "glob"
            | "grep"
            | "search"
            | "find"
            | "ls"
            | "list_dir"
            | "list_files"
            | "rg"
            | "fd"
            | "thread_read"
    ) || lower.ends_with("__read_file")
        || lower.ends_with("__view_file")
        || lower.ends_with("__list_dir")
        || lower.ends_with("__grep")
        || lower.ends_with("__glob")
}

fn extract_patch_paths(patch: &str, out: &mut Vec<PathBuf>) {
    for line in patch.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Update File:",
            "*** Add File:",
            "*** Delete File:",
            "*** Move to:",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let candidate = rest.trim();
                if !candidate.is_empty() {
                    out.push(PathBuf::from(candidate));
                }
            }
        }
        if let Some(rest) = trimmed
            .strip_prefix("+++ ")
            .or_else(|| trimmed.strip_prefix("--- "))
        {
            let token = rest.split('\t').next().unwrap_or(rest).trim();
            if token.is_empty() || token == "/dev/null" {
                continue;
            }
            let normalized = token
                .strip_prefix("a/")
                .or_else(|| token.strip_prefix("b/"))
                .unwrap_or(token);
            if !normalized.is_empty() {
                out.push(PathBuf::from(normalized));
            }
        }
    }
}

fn expand_tilde_and_resolve(path: PathBuf, base_cwd: &Path) -> Result<PathBuf, &'static str> {
    let mut effective = path;
    if let Some(s) = effective.to_str() {
        let trimmed = s.trim();
        if super::policy::has_file_uri_scheme(trimmed) {
            let decoded = super::policy::strip_file_uri_to_path(trimmed)
                .ok_or("无法安全解析 `file://` URI 路径，已按安全策略拒绝")?;
            effective = PathBuf::from(decoded);
        }
    }
    if let Some(s) = effective.to_str()
        && let Some(expanded) = super::policy::expand_tilde_prefix(s)?
    {
        return Ok(expanded);
    }
    if super::policy::is_absolute_or_rooted(&effective) {
        Ok(effective)
    } else {
        Ok(base_cwd.join(&effective))
    }
}

/// Extracts the shell command text from an [`ApprovalRequest`] consistently for both approval
/// fingerprinting and parked-card preview rendering.
fn extract_shell_command(request: &ApprovalRequest) -> Option<&str> {
    request
        .payload
        .command
        .as_deref()
        .or_else(|| {
            if is_shell_tool_name(&request.payload.tool_name) {
                request
                    .payload
                    .input
                    .as_ref()
                    .and_then(|v| v.get("command").and_then(Value::as_str))
            } else {
                None
            }
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Strips non-functional shell metadata (`description`, `timeout`) and trims `command`/`cwd`/`workdir`
/// while preserving ALL security/execution fields (`dangerouslyDisableSandbox`, `additionalPermissions`,
/// `env`, `grantRoot`, `fileChanges`, etc.). Ephemeral Codex protocol IDs are stripped at the Codex
/// adapter boundary (`agents/codex/protocol.rs`) so non-Codex tools keep functional target keys
/// (`item_id`, `thread_id`, `conversation_id`, `reason`) intact in the approval fingerprint.
fn strip_nonfunctional_shell_fields(input: &Value) -> Value {
    let mut cloned = input.clone();
    if let Some(obj) = cloned.as_object_mut() {
        let keys_to_remove: Vec<String> = obj
            .keys()
            .filter(|k| matches!(k.to_ascii_lowercase().as_str(), "description" | "timeout"))
            .cloned()
            .collect();
        for key in keys_to_remove {
            obj.remove(&key);
        }
        if let Some(cmd) = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_owned)
        {
            obj.insert("command".to_owned(), Value::String(cmd));
        }
        for key in ["cwd", "workdir"] {
            if let Some(val) = obj
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_owned)
            {
                obj.insert(key.to_owned(), Value::String(val));
            }
        }
    }
    cloned
}

fn agent_tool_approval_fingerprint(request: &ApprovalRequest) -> String {
    if let Some(cmd) = extract_shell_command(request) {
        let stripped_input = request
            .payload
            .input
            .as_ref()
            .map(strip_nonfunctional_shell_fields)
            .map(|mut v| {
                if let Some(obj) = v.as_object_mut() {
                    obj.remove("command");
                }
                v
            })
            .filter(|v| !v.as_object().is_some_and(serde_json::Map::is_empty));
        return approval_fingerprint(serde_json::json!({
            "agent_tool": request.payload.tool_name.trim().to_ascii_lowercase(),
            "command": cmd,
            "extra_input": stripped_input,
        }));
    }
    let normalized_input = request
        .payload
        .input
        .as_ref()
        .filter(|v| !v.as_object().is_some_and(serde_json::Map::is_empty));
    approval_fingerprint(serde_json::json!({
        "agent_tool": request.payload.tool_name,
        "command": request.payload.command,
        "input": normalized_input,
    }))
}

#[cfg(test)]
pub(super) fn compute_approval_fingerprint_for_test(request: &ApprovalRequest) -> String {
    agent_tool_approval_fingerprint(request)
}

fn is_shell_tool_name(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bash"
            | "sh"
            | "zsh"
            | "shell"
            | "exec"
            | "execute"
            | "command"
            | "run_command"
            | "execute_command"
    ) || lower.ends_with("__bash")
        || lower.ends_with("__shell")
        || lower.ends_with("__run_command")
}

impl RunApprovalPolicy for BotRunApprovalPolicy {
    fn evaluate<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        run_id: &'a RunId,
        request: &'a ApprovalRequest,
    ) -> BoxFuture<'a, ApprovalPolicyDecision> {
        Box::pin(async move {
            let normalized = request.payload.tool_name.trim().to_ascii_lowercase();
            let trusted_bridge = self
                .service
                .scheduler()
                .approvals()
                .builtin_mcp_bridge_server_for_run(run_id);
            let builtin_bot_tool = normalized
                .strip_prefix("mcp__")
                .and_then(|rest| rest.split_once("__"))
                .and_then(|(server, suffix)| {
                    (crate::agents::approval::matches_builtin_mcp_bridge_server(
                        server,
                        trusted_bridge.as_deref(),
                    ) && BUILTIN_BOT_TOOL_NAMES.contains(&suffix))
                    .then_some(suffix)
                });
            if let Some(suffix) = builtin_bot_tool {
                if (self.initiator == InitiatorKind::Handoff || self.handoff_depth > 0)
                    && HANDOFF_STRIPPED_BOT_TOOLS.contains(&suffix)
                {
                    return ApprovalPolicyDecision::Deny(format!(
                        "群聊接力回复轮禁止调用 `{suffix}`"
                    ));
                }
                if self.initiator == InitiatorKind::Channel
                    && CHANNEL_STRIPPED_BOT_TOOLS.contains(&suffix)
                {
                    return ApprovalPolicyDecision::Deny(format!(
                        "外部通道或群聊对话轮禁止调用 `{suffix}`"
                    ));
                }
                // Built-in Bot MCP tools enforce their own session, ESTOP, pause, archived,
                // tool_grants, and live Plan Mode guards inside `BotMcpGate::check_mcp_policy`
                // (the single authoritative gate across Claude, Codex direct HTTP MCP, and ACP),
                // preventing double-prompts on Claude/ACP while closing Codex Plan Mode bypasses.
                return ApprovalPolicyDecision::AllowExplicit;
            }

            if self.initiator != InitiatorKind::Person && self.service.estop_status().engaged {
                return ApprovalPolicyDecision::Deny(
                    "全局急停 (ESTOP) 已激活，拒绝无人值守工具调用".to_owned(),
                );
            }

            let Ok(Some(bot)) = self.service.storage().get_bot(&self.bot_id).await else {
                return ApprovalPolicyDecision::Deny("Bot 已移除".to_owned());
            };
            if bot.archived_at.is_some() {
                return ApprovalPolicyDecision::Deny("Bot 已归档".to_owned());
            }
            if self.initiator != InitiatorKind::Person && bot.paused {
                return ApprovalPolicyDecision::Deny("Bot 已暂停".to_owned());
            }

            let effective_mode_switch = request.is_mode_switch || normalized == "permissions";

            // Third-party MCP tools proxied via `BotToolRelay` (and the virtual `pigcode-tool-catalog`)
            // perform their single authoritative `tool_grants` + policy + Plan Mode + interactive/parked
            // approval check inside `BotToolRelay` right before Host-side credential injection, avoiding
            // double prompts and Plan Mode double-park / fingerprint-mismatch deadlocks.
            if !effective_mode_switch
                && self
                    .service
                    .is_proxied_mcp_tool_for_run(run_id, &normalized)
            {
                return ApprovalPolicyDecision::AllowExplicit;
            }

            let Ok(mut policy) = self.service.build_policy_snapshot(&bot).await else {
                return ApprovalPolicyDecision::Deny("无法构建 Bot 安全策略快照".to_owned());
            };
            match self
                .service
                .tool_routine_id(self.initiator_ref.as_deref(), self.root_run_id.as_ref())
                .await
            {
                Ok(Some(routine_id)) => {
                    match self.service.storage().get_bot_routine(&routine_id).await {
                        Ok(Some(routine)) if routine.bot_id == bot.id => {
                            policy.unattended_override = routine.unattended_override;
                        }
                        Ok(_) => {
                            return ApprovalPolicyDecision::Deny(
                                "发起工具调用的例程已移除".to_owned(),
                            );
                        }
                        Err(_) => {
                            return ApprovalPolicyDecision::Deny(
                                "无法读取发起工具调用的例程配置".to_owned(),
                            );
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => {
                    return ApprovalPolicyDecision::Deny("无法解析工具调用所属例程".to_owned());
                }
            }
            if let Some(cap) = self.handoff_cap {
                cap.apply_to(&mut policy);
            }

            // Resolve thread working directory upfront so BOTH read-only path checks and shell
            // command scans normalize relative paths accurately against the active workspace/worktree.
            let mut resolved_cwd = policy
                .allowed_roots
                .first()
                .cloned()
                .unwrap_or_else(|| PathBuf::from("."));
            if let Ok(Some(thread)) = self.service.storage().get_thread(thread_id.clone()).await {
                if let Some(wt_id) = thread.worktree_id
                    && let Ok(Some(wt)) = self.service.storage().get_worktree(wt_id).await
                {
                    let p = wt.cwd.as_deref().unwrap_or(&wt.path).trim();
                    if !p.is_empty() {
                        resolved_cwd = PathBuf::from(p);
                    }
                } else if let Ok(Some(proj)) =
                    self.service.storage().get_project(thread.project_id).await
                    && let Some(root) = proj.root_path.as_deref()
                    && !root.trim().is_empty()
                {
                    resolved_cwd = PathBuf::from(root.trim());
                }
            }

            // 1. Enforce `excluded_folders` / `allowed_roots` on any candidate file/directory paths
            //    present in the tool approval payload.
            let mut candidate_paths = Vec::new();
            let skip_regex_pattern = is_regex_search_tool(&request.payload.tool_name);
            if let Some(ref input) = request.payload.input {
                extract_candidate_paths(input, skip_regex_pattern, &mut candidate_paths);
            }
            let readonly_tool = is_readonly_agent_tool(&request.payload.tool_name);
            let mut had_workspace_write_paths = false;
            let mut all_workspace_writes_allowed = true;
            for path in candidate_paths {
                let normalized_path = match expand_tilde_and_resolve(path, &resolved_cwd) {
                    Ok(p) => p,
                    Err(msg) => return ApprovalPolicyDecision::Deny(msg.to_owned()),
                };
                if readonly_tool {
                    if policy.is_path_excluded(&normalized_path) {
                        return ApprovalPolicyDecision::Deny(format!(
                            "路径 `{}` 命中 Bot 排除目录，拒绝访问",
                            normalized_path.display()
                        ));
                    }
                    continue;
                }
                had_workspace_write_paths = true;
                let action = PolicyAction::WorkspaceWrite {
                    path: normalized_path,
                };
                let decision = policy.evaluate(self.initiator, &action);
                if decision.outcome == PolicyOutcome::Deny {
                    let audit = policy.to_audit_event(
                        Some(run_id.clone()),
                        self.initiator,
                        self.initiator_ref.clone(),
                        &action,
                        &decision,
                    );
                    if let Err(err) = self.service.storage().append_bot_audit_event(audit).await {
                        tracing::debug!(%err, "failed to record agent tool policy audit");
                    }
                    return ApprovalPolicyDecision::Deny(decision.reason);
                }
                if decision.outcome != PolicyOutcome::Allow {
                    all_workspace_writes_allowed = false;
                }
            }

            let fp = agent_tool_approval_fingerprint(request);

            // 2. Enforce `BotPolicySnapshot` on shell commands and third-party external MCP tools.
            //    Only treat `input["command"]` as a shell command when the tool itself is a shell
            //    tool or `payload.command` was explicitly set by the adapter.
            let command_str = extract_shell_command(request).map(ToOwned::to_owned);
            let shell_cwd = match request
                .payload
                .input
                .as_ref()
                .and_then(|v| v.get("cwd").or_else(|| v.get("workdir")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(s) => match expand_tilde_and_resolve(PathBuf::from(s), &resolved_cwd) {
                    Ok(p) => p,
                    Err(msg) => return ApprovalPolicyDecision::Deny(msg.to_owned()),
                },
                None => resolved_cwd.clone(),
            };
            let evaluated_action = if let Some(cmd) = command_str
                && !cmd.trim().is_empty()
            {
                Some(PolicyAction::ShellCommand {
                    command: cmd,
                    cwd: shell_cwd,
                })
            } else {
                classify_external_tool_verb(&request.payload.tool_name, false).map(|category| {
                    PolicyAction::ExternalIrreversible {
                        category,
                        tool_name: request.payload.tool_name.clone(),
                        target: request
                            .payload
                            .input
                            .as_ref()
                            .map(Value::to_string)
                            .or_else(|| request.payload.summary.clone())
                            .unwrap_or_default(),
                        destructive_hint: false,
                    }
                })
            };

            if let Some(ref action) = evaluated_action {
                let decision = policy.evaluate(self.initiator, action);
                let audit = policy.to_audit_event(
                    Some(run_id.clone()),
                    self.initiator,
                    self.initiator_ref.clone(),
                    action,
                    &decision,
                );
                if let Err(err) = self.service.storage().append_bot_audit_event(audit).await {
                    tracing::debug!(%err, "failed to record agent tool policy audit");
                }
                match decision.outcome {
                    PolicyOutcome::Deny => return ApprovalPolicyDecision::Deny(decision.reason),
                    PolicyOutcome::Allow
                        if !effective_mode_switch && !request.forbid_auto_approve =>
                    {
                        return ApprovalPolicyDecision::AutoAllow;
                    }
                    PolicyOutcome::Allow | PolicyOutcome::AskInteractive => {}
                    PolicyOutcome::ParkNeedsYou => {
                        return self
                            .claim_or_park_agent_tool(
                                &bot,
                                thread_id,
                                run_id,
                                request,
                                &fp,
                                "允许工具",
                                "工具操作已挂起，等待主人在待你处理卡片中确认",
                            )
                            .await;
                    }
                }
            }

            // 2b. When Host approval hooks are enforced on `Workspace` / `Full` Bots, auto-allow
            //     read-only tools and policy-permitted workspace writes (outside excluded folders)
            //     so valid Bot actions execute without friction while mode switches, plan mode, &
            //     `Ask` tier (including handoff-clamped `policy.permission_level`) always require
            //     explicit approval.
            if evaluated_action.is_none()
                && !effective_mode_switch
                && !request.forbid_auto_approve
                && policy.permission_level != BotPermissionLevel::Ask
                && (readonly_tool || (had_workspace_write_paths && all_workspace_writes_allowed))
            {
                return ApprovalPolicyDecision::AutoAllow;
            }

            // 3. Unattended runs (`Routine` / `Channel` / `Handoff` / `System`) must NEVER hang
            //    indefinitely waiting on an interactive ApprovalBridge prompt.
            if self.initiator != InitiatorKind::Person {
                if effective_mode_switch {
                    return ApprovalPolicyDecision::Deny(
                        "无人值守运行禁止自动切换权限模式或申请额外沙箱权限".to_owned(),
                    );
                }
                if request.forbid_auto_approve {
                    return match policy.effective_unattended_policy() {
                        BotUnattendedPolicy::ParkNeedsYou => {
                            self.claim_or_park_agent_tool(
                                &bot,
                                thread_id,
                                run_id,
                                request,
                                &fp,
                                "规划模式工具请求",
                                "规划模式下的无人值守工具操作已转为待你处理卡片",
                            )
                            .await
                        }
                        BotUnattendedPolicy::FailClosed | BotUnattendedPolicy::Auto => {
                            ApprovalPolicyDecision::Deny(
                                "规划模式（Plan Mode）下无人值守运行禁止自动批准工具操作"
                                    .to_owned(),
                            )
                        }
                    };
                }
                match policy.effective_unattended_policy() {
                    BotUnattendedPolicy::FailClosed => {
                        return ApprovalPolicyDecision::Deny(
                            "无人值守策略为 fail-closed，拒绝交互式工具审批".to_owned(),
                        );
                    }
                    BotUnattendedPolicy::ParkNeedsYou => {
                        return self
                            .claim_or_park_agent_tool(
                                &bot,
                                thread_id,
                                run_id,
                                request,
                                &fp,
                                "无人值守工具请求",
                                "无人值守工具操作已转为待你处理卡片",
                            )
                            .await;
                    }
                    BotUnattendedPolicy::Auto => {
                        // Never fail open on a non-read-only tool with no verifiable paths when
                        // workspace boundaries (`allowed_roots`) or `excluded_folders` are active:
                        // e.g. Codex v2 `item/fileChange/requestApproval` without path metadata or
                        // an edit/patch tool with unrecognized keys could otherwise mutate excluded
                        // folders unchecked.
                        if evaluated_action.is_none()
                            && !readonly_tool
                            && !had_workspace_write_paths
                            && (policy.restrict_to_allowed_roots
                                || !policy.excluded_folders.is_empty())
                        {
                            return ApprovalPolicyDecision::Deny(
                                "无人值守策略无法校验目标文件路径（缺少可核验路径），拒绝自动批准"
                                    .to_owned(),
                            );
                        }
                        return ApprovalPolicyDecision::AutoAllow;
                    }
                }
            }

            ApprovalPolicyDecision::AskUser
        })
    }

    fn allow_interactive_questions<'a>(
        &'a self,
        _thread_id: &'a ThreadId,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.initiator != InitiatorKind::Person {
                return Err(
                    "无人值守运行不支持阻塞式交互提问，请改用 `bot_item_ask` 发起待你处理卡片"
                        .to_owned(),
                );
            }
            Ok(())
        })
    }
}

impl BotRunApprovalPolicy {
    #[allow(clippy::too_many_arguments)]
    async fn claim_or_park_agent_tool(
        &self,
        bot: &crate::storage::BotRecord,
        thread_id: &ThreadId,
        run_id: &RunId,
        request: &ApprovalRequest,
        fp: &str,
        action_prefix: &str,
        parked_deny_msg: &str,
    ) -> ApprovalPolicyDecision {
        // Claim Owner-approved fingerprint ONLY when policy evaluation actually reaches
        // `ParkNeedsYou`, after `excluded_folders` / ESTOP / pause checks have already passed.
        if let Some(approval_item_id) = tool_approval_for_run(run_id) {
            match self
                .service
                .storage()
                .claim_tool_approval(&approval_item_id, &bot.id, thread_id, fp.to_owned())
                .await
            {
                Ok(ToolApprovalClaim::Granted(item)) => {
                    self.service.notify_policy_item(*item).await;
                    // Owner explicitly approved this exact one-time fingerprint; use `AllowExplicit`
                    // so unattended Plan Mode resumes do not re-suspend and burn the ticket.
                    return ApprovalPolicyDecision::AllowExplicit;
                }
                Ok(ToolApprovalClaim::DifferentAction) => {
                    return ApprovalPolicyDecision::Deny("本次审批只允许原工具与原参数".to_owned());
                }
                Ok(ToolApprovalClaim::Unavailable) | Err(_) => {}
            }
        }
        let sensitive = request
            .payload
            .input
            .as_ref()
            .is_some_and(contains_sensitive_arguments);
        if sensitive {
            return ApprovalPolicyDecision::Deny(
                "工具参数含敏感字段，无法生成待处理审批卡，请由主人在桌面端手动处理".to_owned(),
            );
        }
        let preview = if let Some(cmd) = extract_shell_command(request) {
            let mut extra = request
                .payload
                .input
                .as_ref()
                .map(strip_nonfunctional_shell_fields);
            if let Some(Value::Object(ref mut obj)) = extra {
                obj.remove("command");
            }
            let extra_non_empty = extra
                .as_ref()
                .is_some_and(|v| !v.as_object().is_some_and(serde_json::Map::is_empty));
            if extra_non_empty
                && let Some(ref extra_val) = extra
                && let Ok(extra_pretty) = serde_json::to_string_pretty(extra_val)
            {
                format!("{cmd}\n{extra_pretty}")
            } else {
                cmd.to_owned()
            }
        } else {
            request
                .payload
                .input
                .as_ref()
                .and_then(|v| serde_json::to_string_pretty(v).ok())
                .or_else(|| request.payload.summary.clone())
                .unwrap_or_else(|| request.payload.tool_name.clone())
        };
        match self
            .service
            .park_policy_action(
                bot,
                Some(thread_id.clone()),
                PolicyApprovalRequest {
                    kind: "tool",
                    subject_id: run_id.0.clone(),
                    key: format!("agent-tool:{}:{fp}", run_id.0),
                    fingerprint: fp.to_owned(),
                    title: format!("确认工具操作 · {}", request.payload.tool_name),
                    action: format!("{action_prefix} {}：\n{preview}", request.payload.tool_name),
                    handoff_cap: self.handoff_cap,
                },
            )
            .await
        {
            Ok(_item) => {
                let scheduler = self.service.scheduler().clone();
                let (tid, rid) = (thread_id.clone(), run_id.clone());
                tokio::spawn(async move {
                    if let Err(err) = scheduler.interrupt_run(&tid, Some(&rid)).await {
                        tracing::debug!(%err, "failed to interrupt parked agent tool run");
                    }
                });
                ApprovalPolicyDecision::Deny(parked_deny_msg.to_owned())
            }
            Err(err) => {
                tracing::debug!(%err, "failed to park agent tool policy item");
                ApprovalPolicyDecision::Deny(format!("无法创建待你处理审批卡：{err}"))
            }
        }
    }
}

#[cfg(test)]
mod acp_shell_classification_tests {
    use super::is_shell_tool_name;

    #[test]
    fn acp_execute_kind_is_classified_as_shell_tool() {
        assert!(is_shell_tool_name("execute"));
        assert!(is_shell_tool_name("shell"));
        assert!(is_shell_tool_name("Bash"));
        assert!(!is_shell_tool_name("read"));
    }
}
