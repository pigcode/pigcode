//! Built-in Knowledge Base MCP tools registered on [`McpBridge`] via
//! [`McpToolHandler::call_with_context`] (`research/knowledge-base.md` §6.2):
//!
//! Read-only tools (auto-approved via [`crate::agents::BUILTIN_AUTO_APPROVE_TOOLS`]):
//! 1. `kb_list`
//! 2. `kb_search`
//! 3. `kb_read_note`
//! 4. `kb_graph_neighbors`
//! 5. `kb_query_view`
//!
//! Write tools (NEVER in `BUILTIN_AUTO_APPROVE_TOOLS`; enforce project visibility, policy matrix,
//! high-risk forced-approval floor via [`ApprovalBridge::request_host_tool_approval`], mandatory
//! pre-write snapshots, and atomic `batch_group_id` rollback):
//! 6. `kb_write_note`
//! 7. `kb_propose_batch`
//! 8. `kb_rename_note`
//! 9. `kb_delete_note`
//! 10. `kb_upsert_schema`

use std::collections::HashSet;
use std::sync::Arc;

use pigcode_protocol::domain::{ApprovalPayload, ThreadId};
use pigcode_protocol::kb::{
    KB_DEFAULT_SEARCH_LIMIT, KB_DEFAULT_VIEW_PAGE_SIZE, KbAgentPolicy, KbDataView, KbFilterExpr,
    KbGraphLocalParams, KbId, KbLinksBacklinksParams, KbLinksOutlinksParams, KbNoteDeleteParams,
    KbNoteReadParams, KbNoteRenameParams, KbNoteType, KbSearchQuery, KbTypeListParams,
    KbViewQueryParams,
};
use serde_json::{Map, Value, json};

use crate::agents::adapter::{ApprovalResolution, BoxFuture};
use crate::agents::approval::ApprovalBridge;
use crate::agents::mcp_bridge::{
    McpBridgeError, McpBridgeHandle, McpToolDescriptor, McpToolEffect, McpToolHandler,
    McpToolOutput, ToolCallContext,
};

use super::batch::{
    KB_AUTO_WRITE_MAX_BATCH_OPS, KB_AUTO_WRITE_MAX_RENAME_BACKLINKS, KbBatchOp, KbBatchOpResult,
    KbDiffPreviewItem, KbWriteNoteInput, SectionEdit, SectionEditMode,
};
use super::manager::{KbManagerError, KnowledgeBaseManager, VisibleKbEntry};
use super::{
    BUILTIN_TOOL_KB_DELETE_NOTE, BUILTIN_TOOL_KB_GRAPH_NEIGHBORS, BUILTIN_TOOL_KB_LIST,
    BUILTIN_TOOL_KB_PROPOSE_BATCH, BUILTIN_TOOL_KB_QUERY_VIEW, BUILTIN_TOOL_KB_READ_NOTE,
    BUILTIN_TOOL_KB_RENAME_NOTE, BUILTIN_TOOL_KB_SEARCH, BUILTIN_TOOL_KB_UPSERT_SCHEMA,
    BUILTIN_TOOL_KB_WRITE_NOTE,
};

/// Registers the 5 built-in read-only Knowledge Base MCP tools on `bridge`.
pub fn register_kb_mcp_tools(bridge: &McpBridgeHandle, manager: KnowledgeBaseManager) {
    bridge.register_tool(Arc::new(KbListTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbSearchTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbReadNoteTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbGraphNeighborsTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbQueryViewTool::new(manager)));
}

/// Registers the 5 built-in write Knowledge Base MCP tools on `bridge`, wired to `approvals`.
pub fn register_kb_write_mcp_tools(
    bridge: &McpBridgeHandle,
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
) {
    bridge.register_tool(Arc::new(KbWriteNoteTool::new(
        manager.clone(),
        approvals.clone(),
    )));
    bridge.register_tool(Arc::new(KbProposeBatchTool::new(
        manager.clone(),
        approvals.clone(),
    )));
    bridge.register_tool(Arc::new(KbRenameNoteTool::new(
        manager.clone(),
        approvals.clone(),
    )));
    bridge.register_tool(Arc::new(KbDeleteNoteTool::new(
        manager.clone(),
        approvals.clone(),
    )));
    bridge.register_tool(Arc::new(KbUpsertSchemaTool::new(manager, approvals)));
}

/// Registers all 10 built-in Knowledge Base MCP tools (5 read-only + 5 write) on `bridge`.
pub fn register_all_kb_mcp_tools(
    bridge: &McpBridgeHandle,
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
) {
    register_kb_mcp_tools(bridge, manager.clone());
    register_kb_write_mcp_tools(bridge, manager, approvals);
}

fn serialize_tool_ok<T: serde::Serialize>(value: &T) -> Result<McpToolOutput, McpBridgeError> {
    let text =
        serde_json::to_string_pretty(value).map_err(|err| McpBridgeError::ToolExecution {
            message: err.to_string(),
        })?;
    Ok(McpToolOutput::ok(text))
}

fn map_manager_err_to_mcp(err: KbManagerError) -> Result<McpToolOutput, McpBridgeError> {
    match err {
        KbManagerError::InvalidParams(message) => Err(McpBridgeError::InvalidParams { message }),
        KbManagerError::Forbidden(msg)
        | KbManagerError::KbNotFound(msg)
        | KbManagerError::NotFound(msg) => Ok(McpToolOutput::error(msg)),
        KbManagerError::Conflict { message, .. } => Ok(McpToolOutput::error(message)),
        other => Ok(McpToolOutput::error(other.to_string())),
    }
}

fn required_kb_id(arguments: &Value) -> Result<KbId, McpBridgeError> {
    let raw = arguments
        .get("kbId")
        .or_else(|| arguments.get("kb_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpBridgeError::InvalidParams {
            message: "kbId must be a non-empty string".to_owned(),
        })?;
    Ok(KbId(raw.to_owned()))
}

fn required_str_alias(
    arguments: &Value,
    keys: &[&str],
    label: &str,
) -> Result<String, McpBridgeError> {
    for key in keys {
        if let Some(s) = arguments
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(s.to_owned());
        }
    }
    Err(McpBridgeError::InvalidParams {
        message: format!("{label} must be a non-empty string"),
    })
}

fn optional_non_empty_str(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn optional_str_alias(arguments: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(val) = optional_non_empty_str(arguments, key) {
            return Some(val);
        }
    }
    None
}

fn optional_raw_str(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn optional_u64_alias(arguments: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = arguments.get(*key).and_then(Value::as_u64) {
            return Some(v);
        }
    }
    None
}

fn optional_string_vec(arguments: &Value, key: &str) -> Vec<String> {
    arguments
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn optional_string_vec_present(arguments: &Value, key: &str) -> Option<Vec<String>> {
    arguments.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
}

fn optional_json_object_alias(
    arguments: &Value,
    keys: &[&str],
    label: &str,
) -> Result<Option<Map<String, Value>>, McpBridgeError> {
    for key in keys {
        if let Some(raw) = arguments.get(*key) {
            if raw.is_null() {
                return Ok(None);
            }
            let obj = raw
                .as_object()
                .ok_or_else(|| McpBridgeError::InvalidParams {
                    message: format!("{label} must be a JSON object"),
                })?;
            return Ok(Some(obj.clone()));
        }
    }
    Ok(None)
}

fn parse_section_edit(arguments: &Value) -> Result<Option<SectionEdit>, McpBridgeError> {
    let Some(raw) = arguments.get("section") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    if let Some(heading_str) = raw.as_str() {
        let heading = heading_str.trim();
        if heading.is_empty() {
            return Err(McpBridgeError::InvalidParams {
                message: "section heading must not be empty".to_owned(),
            });
        }
        let content = optional_raw_str(arguments, "content")
            .or_else(|| optional_raw_str(arguments, "body"))
            .unwrap_or_default();
        let mode = match optional_str_alias(arguments, &["sectionMode", "section_mode", "mode"])
            .as_deref()
        {
            Some("append") => SectionEditMode::Append,
            _ => SectionEditMode::Replace,
        };
        return Ok(Some(SectionEdit {
            heading: heading.to_owned(),
            content,
            mode,
        }));
    }
    let obj = raw
        .as_object()
        .ok_or_else(|| McpBridgeError::InvalidParams {
            message: "section must be a heading string or { heading, content, mode? } object"
                .to_owned(),
        })?;
    let heading = obj
        .get("heading")
        .or_else(|| obj.get("anchor"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpBridgeError::InvalidParams {
            message: "section.heading must be a non-empty string".to_owned(),
        })?;
    let content = obj
        .get("content")
        .or_else(|| obj.get("body"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mode = match obj.get("mode").and_then(Value::as_str) {
        Some("append") => SectionEditMode::Append,
        None | Some("replace") => SectionEditMode::Replace,
        Some(other) => {
            return Err(McpBridgeError::InvalidParams {
                message: format!("invalid section.mode `{other}`; expected `replace` or `append`"),
            });
        }
    };
    Ok(Some(SectionEdit {
        heading: heading.to_owned(),
        content,
        mode,
    }))
}

fn parse_write_note_input(arguments: &Value) -> Result<KbWriteNoteInput, McpBridgeError> {
    let rel_path = required_str_alias(arguments, &["relPath", "rel_path"], "relPath")?;
    let section = parse_section_edit(arguments)?;
    let (content, body) =
        if section.is_some() && arguments.get("section").is_some_and(Value::is_string) {
            // When `section` was passed as a string heading, `content`/`body` belonged to the section.
            (None, None)
        } else {
            (
                optional_raw_str(arguments, "content"),
                optional_raw_str(arguments, "body"),
            )
        };
    let title = optional_str_alias(arguments, &["title"]);
    let note_type = optional_str_alias(arguments, &["noteType", "note_type"]);
    let properties_patch = optional_json_object_alias(
        arguments,
        &["propertiesPatch", "properties_patch", "properties"],
        "propertiesPatch",
    )?;
    let tags = optional_string_vec_present(arguments, "tags");
    let aliases = optional_string_vec_present(arguments, "aliases");
    let base_revision = optional_u64_alias(arguments, &["baseRevision", "base_revision"]);

    Ok(KbWriteNoteInput {
        rel_path,
        content,
        body,
        section,
        title,
        note_type,
        properties_patch,
        tags,
        aliases,
        base_revision,
        require_absent: false,
    })
}

fn parse_batch_op(raw: &Value, idx: usize) -> Result<KbBatchOp, McpBridgeError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| McpBridgeError::InvalidParams {
            message: format!("ops[{idx}] must be a JSON object"),
        })?;
    let op_str = obj
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpBridgeError::InvalidParams {
            message: format!("ops[{idx}].op must be a non-empty string"),
        })?;

    match op_str {
        "create_note" => {
            let input = parse_write_note_input(raw)?;
            Ok(KbBatchOp::CreateNote(input))
        }
        "update_note" => {
            let input = parse_write_note_input(raw)?;
            Ok(KbBatchOp::UpdateNote(input))
        }
        "patch_properties" => {
            let rel_path = required_str_alias(raw, &["relPath", "rel_path"], "relPath")?;
            let note_type = optional_str_alias(raw, &["noteType", "note_type"]);
            let properties_patch = optional_json_object_alias(
                raw,
                &["propertiesPatch", "properties_patch", "properties"],
                "propertiesPatch",
            )?
            .unwrap_or_default();
            if properties_patch.is_empty() && note_type.is_none() {
                return Err(McpBridgeError::InvalidParams {
                    message: format!(
                        "ops[{idx}] patch_properties requires propertiesPatch or noteType"
                    ),
                });
            }
            let base_revision = optional_u64_alias(raw, &["baseRevision", "base_revision"]);
            Ok(KbBatchOp::PatchProperties {
                rel_path,
                note_type,
                properties_patch,
                base_revision,
            })
        }
        "rename_note" => {
            let from_rel_path = required_str_alias(
                raw,
                &["fromRelPath", "from_rel_path", "relPath", "rel_path"],
                "fromRelPath",
            )?;
            let to_rel_path = required_str_alias(
                raw,
                &[
                    "toRelPath",
                    "to_rel_path",
                    "targetRelPath",
                    "target_rel_path",
                ],
                "toRelPath",
            )?;
            let base_revision = optional_u64_alias(raw, &["baseRevision", "base_revision"]);
            let update_links = raw
                .get("updateLinks")
                .or_else(|| raw.get("update_links"))
                .and_then(Value::as_bool);
            Ok(KbBatchOp::RenameNote {
                reviewed_paths: None,
                from_rel_path,
                to_rel_path,
                base_revision,
                update_links,
            })
        }
        "delete_note" => {
            let rel_path = required_str_alias(raw, &["relPath", "rel_path"], "relPath")?;
            let base_revision = optional_u64_alias(raw, &["baseRevision", "base_revision"]);
            Ok(KbBatchOp::DeleteNote {
                rel_path,
                base_revision,
            })
        }
        "upsert_type" => {
            let schema_val = raw
                .get("noteType")
                .or_else(|| raw.get("note_type"))
                .ok_or_else(|| McpBridgeError::InvalidParams {
                    message: format!("ops[{idx}] upsert_type requires noteType object"),
                })?;
            let note_type: KbNoteType =
                serde_json::from_value(schema_val.clone()).map_err(|err| {
                    McpBridgeError::InvalidParams {
                        message: format!("ops[{idx}] invalid noteType schema: {err}"),
                    }
                })?;
            Ok(KbBatchOp::UpsertType {
                note_type,
                expected_prev_sha256: None,
            })
        }
        "delete_type" => {
            let slug = required_str_alias(raw, &["slug"], "slug")?;
            Ok(KbBatchOp::DeleteType {
                slug,
                expected_prev_sha256: None,
            })
        }
        "upsert_view" => {
            let view_val = raw
                .get("view")
                .or_else(|| raw.get("dataView"))
                .or_else(|| raw.get("data_view"))
                .ok_or_else(|| McpBridgeError::InvalidParams {
                    message: format!("ops[{idx}] upsert_view requires view object"),
                })?;
            let view: KbDataView = serde_json::from_value(view_val.clone()).map_err(|err| {
                McpBridgeError::InvalidParams {
                    message: format!("ops[{idx}] invalid view definition: {err}"),
                }
            })?;
            Ok(KbBatchOp::UpsertView {
                view,
                expected_prev_sha256: None,
            })
        }
        "delete_view" => {
            let slug = required_str_alias(raw, &["slug"], "slug")?;
            Ok(KbBatchOp::DeleteView {
                slug,
                expected_prev_sha256: None,
            })
        }
        other => Err(McpBridgeError::InvalidParams {
            message: format!(
                "ops[{idx}] unsupported op `{other}` (expected create_note, update_note, \
                 patch_properties, rename_note, delete_note, upsert_type, delete_type, \
                 upsert_view, or delete_view)"
            ),
        }),
    }
}

fn require_writable_kb<'a>(
    ctx: &ToolCallContext,
    visible: &'a VisibleKbEntry,
    tool_name: &str,
) -> Result<&'a VisibleKbEntry, McpToolOutput> {
    if ctx.cancel.is_cancelled() {
        return Err(McpToolOutput::error("知识库写入已取消。"));
    }
    if ctx.plan_mode {
        return Err(McpToolOutput::error("计划模式仅允许读取知识库。"));
    }
    if visible.effective_policy == KbAgentPolicy::ReadOnly {
        return Err(McpToolOutput::error(format!(
            "write rejected: `{tool_name}` cannot modify knowledge base `{}` (`{}`) because its effective Agent policy is `read_only`",
            visible.record.name, visible.record.id
        )));
    }
    Ok(visible)
}

/// Re-verifies `VisibleKBs(run)` and `effective_policy != ReadOnly` AFTER human approval returns
/// and immediately BEFORE mutating disk (closes the approval-window TOCTOU gap).
async fn recheck_writable_kb_after_approval(
    manager: &KnowledgeBaseManager,
    ctx: &ToolCallContext,
    kb_id: &KbId,
    tool_name: &str,
) -> Result<(), Result<McpToolOutput, McpBridgeError>> {
    let visible_now = manager
        .require_kb_visible_for_thread(Some(&ctx.thread_id), kb_id)
        .await
        .map_err(map_manager_err_to_mcp)?;
    if let Err(denied_out) = require_writable_kb(ctx, &visible_now, tool_name) {
        return Err(Ok(denied_out));
    }
    Ok(())
}

fn policy_wire_str(policy: KbAgentPolicy) -> &'static str {
    match policy {
        KbAgentPolicy::ReadOnly => "read_only",
        KbAgentPolicy::ApprovalWrite => "approval_write",
        KbAgentPolicy::AutoWrite => "auto_write",
    }
}

/// Builds the canonical `ApprovalPayload` for all 5 KB write tools (`kind: "kb_batch_diff"`).
fn build_kb_approval_payload(
    tool_name: &str,
    visible: &VisibleKbEntry,
    summary: String,
    high_risk: bool,
    high_risk_reasons: Vec<&'static str>,
    allow_partial_exclusion: bool,
    items: Vec<KbDiffPreviewItem>,
) -> ApprovalPayload {
    ApprovalPayload {
        tool_name: tool_name.to_owned(),
        summary: Some(summary.clone()),
        command: None,
        input: Some(json!({
            "kind": "kb_batch_diff",
            "tool": tool_name,
            "kbId": visible.record.id,
            "kbName": visible.record.name,
            "effectivePolicy": policy_wire_str(visible.effective_policy),
            "summary": summary,
            "highRisk": high_risk,
            "highRiskReasons": high_risk_reasons,
            "allowPartialExclusion": allow_partial_exclusion,
            "items": items,
        })),
        risk_level: Some(if high_risk { "high" } else { "medium" }.to_owned()),
        allows_session_grant: false,
    }
}

async fn request_kb_approval(
    approvals: &ApprovalBridge,
    ctx: &ToolCallContext,
    payload: ApprovalPayload,
) -> Result<ApprovalResolution, McpToolOutput> {
    let resolution = approvals
        .request_host_tool_approval(&ctx.thread_id, &ctx.run_id, payload, None, &ctx.cancel)
        .await
        .map_err(|err| McpToolOutput::error(format!("approval request failed: {err}")))?;

    if !resolution.is_allowed() {
        let reason = resolution
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("rejected by user");
        return Err(McpToolOutput::error(format!("approval denied: {reason}")));
    }

    Ok(resolution)
}

/// Extracts `excludedIndices` from `ApprovalResolution::updated_input` (with JSON `reason`
/// fallback), clamping to `0..total_items`.
fn extract_excluded_indices(resolution: &ApprovalResolution, total_items: usize) -> HashSet<usize> {
    let mut out = HashSet::new();
    let collect_from_val = |val: &Value, set: &mut HashSet<usize>| {
        if let Some(arr) = val
            .get("excludedIndices")
            .or_else(|| val.get("excluded_indices"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(idx) = item.as_u64().and_then(|v| usize::try_from(v).ok())
                    && idx < total_items
                {
                    set.insert(idx);
                }
            }
        }
    };

    if let Some(ref updated) = resolution.updated_input {
        collect_from_val(updated, &mut out);
        if let Some(nested) = updated
            .get("updatedInput")
            .or_else(|| updated.get("updated_input"))
        {
            collect_from_val(nested, &mut out);
        }
    }
    if out.is_empty()
        && let Some(ref raw_reason) = resolution.reason
        && let Ok(parsed) = serde_json::from_str::<Value>(raw_reason.trim())
    {
        collect_from_val(&parsed, &mut out);
        if let Some(nested) = parsed
            .get("updatedInput")
            .or_else(|| parsed.get("updated_input"))
        {
            collect_from_val(nested, &mut out);
        }
    }
    out
}

fn agent_actor(ctx: &ToolCallContext) -> String {
    format!("agent:{}", ctx.run_id.0)
}

fn missing_session_context_error(tool_name: &str) -> McpToolOutput {
    McpToolOutput::error(format!(
        "`{tool_name}` requires a run-scoped MCP session context (thread_id & run_id) for scope isolation and approval"
    ))
}

// ---------------------------------------------------------------------------
// 1. `kb_list` (Read-only)
// ---------------------------------------------------------------------------

pub struct KbListTool {
    manager: KnowledgeBaseManager,
}

impl KbListTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager) -> Self {
        Self { manager }
    }

    async fn execute(&self, thread_id: Option<&ThreadId>) -> Result<McpToolOutput, McpBridgeError> {
        let visible = match self.manager.visible_kbs_for_thread(thread_id).await {
            Ok(list) => list,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        let mut entries = Vec::with_capacity(visible.len());
        for item in visible {
            let kb_id = KbId(item.record.id.clone());
            let note_types = self
                .manager
                .list_types(KbTypeListParams {
                    kb_id: kb_id.clone(),
                })
                .await
                .map(|r| r.types)
                .unwrap_or_default();

            entries.push(json!({
                "kbId": kb_id,
                "name": item.record.name,
                "description": item.record.description,
                "globalEnabled": item.record.global_enabled,
                "explicitlyMounted": item.explicitly_mounted,
                "effectiveAgentPolicy": item.effective_policy,
                "noteTypes": note_types,
            }));
        }

        serialize_tool_ok(&json!({ "knowledgeBases": entries }))
    }
}

impl McpToolHandler for KbListTool {
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::ReadOnly
    }

    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_LIST.to_owned(),
            description: "List Knowledge Bases visible to the current Agent run (globally enabled or explicitly mounted to this project), including effective write policy and NoteType schemas.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(None).await })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(Some(&ctx.thread_id)).await })
    }
}

// ---------------------------------------------------------------------------
// 2. `kb_search` (Read-only)
// ---------------------------------------------------------------------------

pub struct KbSearchTool {
    manager: KnowledgeBaseManager,
}

impl KbSearchTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager) -> Self {
        Self { manager }
    }

    async fn execute(
        &self,
        thread_id: Option<&ThreadId>,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let visible = match self.manager.visible_kbs_for_thread(thread_id).await {
            Ok(list) => list,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        let visible_ids: Vec<KbId> = visible.iter().map(|v| KbId(v.record.id.clone())).collect();

        let mut requested_ids = Vec::new();
        if let Some(single) = optional_non_empty_str(&arguments, "kbId") {
            requested_ids.push(KbId(single));
        }
        for id in optional_string_vec(&arguments, "kbIds") {
            let kb_id = KbId(id);
            if !requested_ids.contains(&kb_id) {
                requested_ids.push(kb_id);
            }
        }

        let scoped_ids = if requested_ids.is_empty() {
            visible_ids
        } else {
            for req in &requested_ids {
                if !visible_ids.contains(req) {
                    return Ok(McpToolOutput::error(format!(
                        "access denied: knowledge base `{}` is not visible to this run",
                        req.0
                    )));
                }
            }
            requested_ids
        };

        let filter: Option<KbFilterExpr> = match arguments.get("filter") {
            None | Some(Value::Null) => None,
            Some(raw) => Some(serde_json::from_value(raw.clone()).map_err(|err| {
                McpBridgeError::InvalidParams {
                    message: format!("invalid filter AST: {err}"),
                }
            })?),
        };

        let query = KbSearchQuery {
            mention_scope: None,
            text: optional_non_empty_str(&arguments, "text")
                .or_else(|| optional_non_empty_str(&arguments, "query")),
            note_types: optional_string_vec(&arguments, "noteTypes"),
            tags: optional_string_vec(&arguments, "tags"),
            folder_prefix: optional_non_empty_str(&arguments, "folderPrefix"),
            filter,
            near_note_key: optional_non_empty_str(&arguments, "nearNoteKey"),
            include_snippets: None,
            match_all: arguments.get("matchAll").and_then(Value::as_bool),
            limit: arguments
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .or(Some(KB_DEFAULT_SEARCH_LIMIT)),
            cursor: optional_non_empty_str(&arguments, "cursor"),
        };

        if scoped_ids.is_empty() {
            return serialize_tool_ok(&json!({
                "hits": [],
                "totalCount": 0
            }));
        }

        match self.manager.search_in_kbs(&scoped_ids, &query).await {
            Ok(result) => {
                let current = match self.manager.visible_kbs_for_thread(thread_id).await {
                    Ok(list) => list,
                    Err(err) => return map_manager_err_to_mcp(err),
                };
                if scoped_ids
                    .iter()
                    .any(|id| !current.iter().any(|item| item.record.id == id.0))
                {
                    return Ok(McpToolOutput::error("知识库范围已变化，请重新搜索。"));
                }
                serialize_tool_ok(&result)
            }
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbSearchTool {
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::ReadOnly
    }

    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_SEARCH.to_owned(),
            description: "Search notes across visible Knowledge Bases using full-text, property/tag/type/folder filters, and optional graph neighborhood boost.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Optional single visible Knowledge Base ID to search." },
                    "kbIds": { "type": "array", "items": { "type": "string" }, "description": "Optional list of visible Knowledge Base IDs to search." },
                    "text": { "type": "string", "description": "Terms or a Chinese question. Double quotes force a literal phrase. Use a hit's matchedAnchor and note.contentSha256 for an excerpt." },
                    "matchAll": { "type": "boolean", "description":"Require all literal keywords, without graph-only results." },
                    "noteTypes": { "type": "array", "items": { "type": "string" } },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "folderPrefix": { "type": "string" },
                    "filter": { "type": "object", "description": "Optional declarative KbFilterExpr AST." },
                    "nearNoteKey": { "type": "string", "description": "Optional note key to boost 1-2 hop graph neighbors." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "cursor": { "type": "string" }
                }
            }),
        }
    }

    fn call<'a>(
        &'a self,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(None, arguments).await })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(Some(&ctx.thread_id), arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 3. `kb_read_note` (Read-only)
// ---------------------------------------------------------------------------

pub struct KbReadNoteTool {
    manager: KnowledgeBaseManager,
}

impl KbReadNoteTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager) -> Self {
        Self { manager }
    }

    async fn execute(
        &self,
        context: Option<&ToolCallContext>,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        if let Err(err) = self
            .manager
            .require_kb_visible_for_thread(context.map(|ctx| &ctx.thread_id), &kb_id)
            .await
        {
            return map_manager_err_to_mcp(err);
        }

        let rel_path = optional_non_empty_str(&arguments, "relPath");
        let note_key = optional_non_empty_str(&arguments, "noteKey");
        if rel_path.is_none() && note_key.is_none() {
            return Err(McpBridgeError::InvalidParams {
                message: "either relPath or noteKey must be provided".to_owned(),
            });
        }
        let anchor = optional_non_empty_str(&arguments, "anchor");
        let mode = arguments
            .get("mode")
            .map(|m| m.as_str().unwrap_or_default());
        if !matches!(mode, None | Some("full" | "excerpt"))
            || (mode == Some("excerpt") && anchor.is_none())
            || (mode == Some("full") && anchor.is_some())
            || (arguments.get("anchor").is_some_and(|v| !v.is_null()) && anchor.is_none())
        {
            return Ok(McpToolOutput::error(
                "读取片段需要明确的 anchor，读取全文请省略 anchor。",
            ));
        }
        let requested_anchor = anchor.clone();
        let source_kb = kb_id.clone();

        let request = KbNoteReadParams {
            kb_id,
            rel_path,
            note_key,
            anchor,
        };
        let result = match context {
            Some(ctx) => {
                self.manager
                    .read_for_run(&ctx.thread_id, &ctx.run_id, request, mode == Some("full"))
                    .await
            }
            None => self.manager.read_note(request).await,
        };
        let result = match result {
            Ok(result) => result,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        let note = &result.note;
        if arguments
            .get("contentSha256")
            .is_some_and(|digest| digest.as_str() != Some(&note.content_sha256))
        {
            return Ok(McpToolOutput::error("原文已更新，请重新搜索并选择片段。"));
        }
        if mode == Some("excerpt") {
            return serialize_tool_ok(&json!({"note":{
                "hostId": self.manager.host_id(),
                "kbId": source_kb,
                "noteKey": note.summary.note_key,
                "relPath": note.summary.rel_path,
                "revision": note.summary.revision,
                "contentSha256": note.content_sha256,
                "anchor": requested_anchor,
                "body": note.body
            }}));
        }
        serialize_tool_ok(&result)
    }
}

impl McpToolHandler for KbReadNoteTool {
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::ReadOnly
    }

    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_READ_NOTE.to_owned(),
            description: "Read a single note (content, structured properties, soft diagnostics, anchors) or extract a specific `#heading` / `^block-id` section from a visible Knowledge Base.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Visible Knowledge Base identifier." },
                    "relPath": { "type": "string", "description": "POSIX relative path to the note." },
                    "noteKey": { "type": "string", "description": "Stable note key (`nt_<ulid>` or `path:<relPath>`)." },
                    "mode": { "type": "string", "enum":["excerpt","full"], "description":"Prefer excerpt with an anchor. Full reads require omitting anchor." },
                    "contentSha256": { "type":"string","description":"Optional note digest from the search hit. Rejects changed sources." },
                    "anchor": { "type": "string", "description": "Use matchedAnchor from kb_search verbatim, or a unique #heading or ^block-id." }
                },
                "required": ["kbId"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(None, arguments).await })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(Some(ctx), arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 4. `kb_graph_neighbors` (Read-only)
// ---------------------------------------------------------------------------

pub struct KbGraphNeighborsTool {
    manager: KnowledgeBaseManager,
}

impl KbGraphNeighborsTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager) -> Self {
        Self { manager }
    }

    async fn execute(
        &self,
        thread_id: Option<&ThreadId>,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        if let Err(err) = self
            .manager
            .require_kb_visible_for_thread(thread_id, &kb_id)
            .await
        {
            return map_manager_err_to_mcp(err);
        }

        let rel_path = optional_non_empty_str(&arguments, "relPath");
        let note_key = optional_non_empty_str(&arguments, "noteKey");
        if rel_path.is_none() && note_key.is_none() {
            return Err(McpBridgeError::InvalidParams {
                message: "either relPath or noteKey must be provided".to_owned(),
            });
        }
        let depth = arguments
            .get("depth")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .map(|d| d.clamp(1, 2))
            .unwrap_or(1);
        let include_ghosts = arguments
            .get("includeGhosts")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let max_nodes = arguments
            .get("maxNodes")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());

        let backlinks = match self
            .manager
            .backlinks(KbLinksBacklinksParams {
                kb_id: kb_id.clone(),
                note_key: note_key.clone(),
                rel_path: rel_path.clone(),
            })
            .await
        {
            Ok(res) => res,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        let outlinks = match self
            .manager
            .outlinks(KbLinksOutlinksParams {
                kb_id: kb_id.clone(),
                note_key: Some(backlinks.note_key.clone()),
                rel_path: None,
            })
            .await
        {
            Ok(res) => res,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        let graph = match self
            .manager
            .local_graph(KbGraphLocalParams {
                kb_id: kb_id.clone(),
                note_key: Some(backlinks.note_key.clone()),
                rel_path: None,
                depth: Some(depth),
                include_ghosts: Some(include_ghosts),
                max_nodes,
            })
            .await
        {
            Ok(res) => res,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        serialize_tool_ok(&json!({
            "kbId": kb_id,
            "noteKey": backlinks.note_key,
            "backlinks": backlinks.backlinks,
            "outlinks": outlinks.outlinks,
            "graph": graph,
        }))
    }
}

impl McpToolHandler for KbGraphNeighborsTool {
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::ReadOnly
    }

    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_GRAPH_NEIGHBORS.to_owned(),
            description: "Inspect incoming backlinks, outgoing links, and 1-2 hop knowledge graph neighbors for a note inside a visible Knowledge Base.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Visible Knowledge Base identifier." },
                    "relPath": { "type": "string", "description": "POSIX relative path to the center note." },
                    "noteKey": { "type": "string", "description": "Stable center note key." },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 2, "description": "Graph hop radius (1 or 2)." },
                    "includeGhosts": { "type": "boolean" },
                    "maxNodes": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "required": ["kbId"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(None, arguments).await })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(Some(&ctx.thread_id), arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 5. `kb_query_view` (Read-only)
// ---------------------------------------------------------------------------

pub struct KbQueryViewTool {
    manager: KnowledgeBaseManager,
}

impl KbQueryViewTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager) -> Self {
        Self { manager }
    }

    async fn execute(
        &self,
        thread_id: Option<&ThreadId>,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        if let Err(err) = self
            .manager
            .require_kb_visible_for_thread(thread_id, &kb_id)
            .await
        {
            return map_manager_err_to_mcp(err);
        }

        let slug = optional_non_empty_str(&arguments, "slug");
        let inline_view: Option<KbDataView> = match arguments.get("inlineView") {
            None | Some(Value::Null) => None,
            Some(raw) => Some(serde_json::from_value(raw.clone()).map_err(|err| {
                McpBridgeError::InvalidParams {
                    message: format!("invalid inlineView definition: {err}"),
                }
            })?),
        };
        if slug.is_none() && inline_view.is_none() {
            return Err(McpBridgeError::InvalidParams {
                message: "either slug or inlineView must be provided".to_owned(),
            });
        }

        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .or(Some(KB_DEFAULT_VIEW_PAGE_SIZE));
        let cursor = optional_non_empty_str(&arguments, "cursor");

        match self
            .manager
            .query_view(KbViewQueryParams {
                kb_id,
                slug,
                inline_view,
                limit,
                cursor,
            })
            .await
        {
            Ok(result) => serialize_tool_ok(&result),
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbQueryViewTool {
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::ReadOnly
    }

    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_QUERY_VIEW.to_owned(),
            description: "Execute a saved Data View (by slug) or an ad-hoc declarative KbDataView query against a visible Knowledge Base.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Visible Knowledge Base identifier." },
                    "slug": { "type": "string", "description": "Saved view slug from `.pigcode-kb/views/<slug>.json`." },
                    "inlineView": { "type": "object", "description": "Ad-hoc declarative KbDataView definition." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "cursor": { "type": "string" }
                },
                "required": ["kbId"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(None, arguments).await })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(Some(&ctx.thread_id), arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 6. `kb_write_note` (Write — policy-gated + mandatory AgentWrite snapshot)
// ---------------------------------------------------------------------------

pub struct KbWriteNoteTool {
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
}

impl KbWriteNoteTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager, approvals: ApprovalBridge) -> Self {
        Self { manager, approvals }
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        let visible = match self
            .manager
            .require_kb_visible_for_thread(Some(&ctx.thread_id), &kb_id)
            .await
        {
            Ok(v) => v,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        if let Err(denied_out) = require_writable_kb(ctx, &visible, BUILTIN_TOOL_KB_WRITE_NOTE) {
            return Ok(denied_out);
        }

        let mut input = parse_write_note_input(&arguments)?;
        if input.content.is_none()
            && input.body.is_none()
            && input.section.is_none()
            && input.note_type.is_none()
            && input.properties_patch.is_none()
            && input.tags.is_none()
            && input.aliases.is_none()
        {
            return Err(McpBridgeError::InvalidParams {
                message: "kb_write_note requires at least one of content, body, section, noteType, propertiesPatch, tags, or aliases".to_owned(),
            });
        }

        let preview = match self
            .manager
            .preview_agent_write_note(&kb_id, input.clone())
            .await
        {
            Ok(p) => p,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        let preview_op = preview.op.clone();
        let observed_revision = preview.observed_revision;

        if visible.effective_policy == KbAgentPolicy::ApprovalWrite {
            let summary = optional_str_alias(&arguments, &["summary"]).unwrap_or_else(|| {
                if preview.op == "create_note" {
                    format!(
                        "Create note `{}` in {}",
                        preview.rel_path, visible.record.name
                    )
                } else {
                    format!(
                        "Update note `{}` in {}",
                        preview.rel_path, visible.record.name
                    )
                }
            });
            let payload = build_kb_approval_payload(
                BUILTIN_TOOL_KB_WRITE_NOTE,
                &visible,
                summary,
                false,
                Vec::new(),
                false,
                vec![preview],
            );
            if let Err(err_out) = request_kb_approval(&self.approvals, ctx, payload).await {
                return Ok(err_out);
            }
            // Post-approval TOCTOU check: re-verify KB visibility & policy, and pin the previewed
            // revision (or absence for creates) when caller omitted `baseRevision`.
            if let Err(res) = recheck_writable_kb_after_approval(
                &self.manager,
                ctx,
                &kb_id,
                BUILTIN_TOOL_KB_WRITE_NOTE,
            )
            .await
            {
                return res;
            }
            if input.base_revision.is_none() {
                if preview_op == "create_note" {
                    input.require_absent = true;
                } else {
                    input.base_revision = observed_revision;
                }
            }
        }

        let actor = agent_actor(ctx);
        match self
            .manager
            .execute_agent_write_note(&kb_id, input, &actor)
            .await
        {
            Ok(res) => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "op": res.op,
                "note": res.note,
                "revision": res.revision,
                "snapshotId": res.snapshot_id,
                "diagnostics": res.diagnostics,
            })),
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbWriteNoteTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_WRITE_NOTE.to_owned(),
            description: "Create or update a single Markdown note (full content, body, targeted #heading section, NoteType, or structured properties) in a writable Knowledge Base. Always records a pre-write AgentWrite snapshot and requires approval under approval_write.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Visible writable Knowledge Base identifier." },
                    "relPath": { "type": "string", "description": "POSIX relative path ending in `.md`." },
                    "content": { "type": "string", "description": "Full Markdown document (including optional YAML frontmatter)." },
                    "body": { "type": "string", "description": "Body-only Markdown content preserving existing YAML frontmatter." },
                    "section": {
                        "description": "Targeted #heading edit: object `{ heading, content, mode?: 'replace'|'append' }` or heading string paired with `content`/`body`.",
                        "oneOf": [
                            { "type": "string" },
                            {
                                "type": "object",
                                "properties": {
                                    "heading": { "type": "string" },
                                    "content": { "type": "string" },
                                    "mode": { "type": "string", "enum": ["replace", "append"] }
                                },
                                "required": ["heading", "content"]
                            }
                        ]
                    },
                    "title": { "type": "string" },
                    "noteType": { "type": "string" },
                    "propertiesPatch": { "type": "object", "description": "Structured YAML frontmatter patch (`null` removes key)." },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "aliases": { "type": "array", "items": { "type": "string" } },
                    "baseRevision": { "type": "integer", "minimum": 1 },
                    "summary": { "type": "string", "description": "Human-readable summary displayed on the approval card." }
                },
                "required": ["kbId", "relPath"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async { Ok(missing_session_context_error(BUILTIN_TOOL_KB_WRITE_NOTE)) })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(ctx, arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 7. `kb_propose_batch` (Single-Card Batch Diff Approval + Partial Exclusion + Atomic Rollback)
// ---------------------------------------------------------------------------

pub struct KbProposeBatchTool {
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
}

impl KbProposeBatchTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager, approvals: ApprovalBridge) -> Self {
        Self { manager, approvals }
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        let visible = match self
            .manager
            .require_kb_visible_for_thread(Some(&ctx.thread_id), &kb_id)
            .await
        {
            Ok(v) => v,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        if let Err(denied_out) = require_writable_kb(ctx, &visible, BUILTIN_TOOL_KB_PROPOSE_BATCH) {
            return Ok(denied_out);
        }

        let raw_ops = arguments
            .get("ops")
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty())
            .ok_or_else(|| McpBridgeError::InvalidParams {
                message: "ops must be a non-empty array of batch operations".to_owned(),
            })?;

        let mut ops = Vec::with_capacity(raw_ops.len());
        for (idx, raw) in raw_ops.iter().enumerate() {
            ops.push(parse_batch_op(raw, idx)?);
        }

        let previews = match self.manager.preview_agent_batch(&kb_id, ops.clone()).await {
            Ok(p) => p,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        // Keep the approved scope even on the fast path. A new reference
        // discovered while waiting for approval must trigger a new preview.
        for (op, preview) in ops.iter_mut().zip(&previews) {
            if let KbBatchOp::RenameNote { reviewed_paths, .. } = op {
                *reviewed_paths = Some(preview.affected_paths.clone());
            }
        }

        // Evaluate high-risk forced-approval floor (applies EVEN under `auto_write`!).
        let mut high_risk_reasons: Vec<&'static str> = Vec::new();
        if ops.len() > KB_AUTO_WRITE_MAX_BATCH_OPS {
            high_risk_reasons.push("batch_size_exceeds_5");
        }
        if ops.iter().any(KbBatchOp::is_delete) {
            high_risk_reasons.push("delete_note");
        }
        if ops.iter().any(KbBatchOp::is_schema) {
            high_risk_reasons.push("schema_change");
        }
        if previews.iter().any(|p| {
            p.op == "rename_note"
                && p.affected_backlinks > KB_AUTO_WRITE_MAX_RENAME_BACKLINKS as u64
        }) {
            high_risk_reasons.push("rename_backlinks_exceeds_5");
        }

        let is_high_risk = !high_risk_reasons.is_empty();
        let requires_approval =
            visible.effective_policy == KbAgentPolicy::ApprovalWrite || is_high_risk;

        let mut excluded_indices: HashSet<usize> = HashSet::new();
        let preview_guards: Vec<(String, Option<u64>, Option<String>)> = previews
            .iter()
            .map(|p| {
                (
                    p.rel_path.clone(),
                    p.observed_revision,
                    p.observed_schema_sha256.clone(),
                )
            })
            .collect();
        if requires_approval {
            let summary = optional_str_alias(&arguments, &["summary"]).unwrap_or_else(|| {
                format!(
                    "Apply {} Knowledge Base change(s) in {}",
                    ops.len(),
                    visible.record.name
                )
            });
            let allow_partial_exclusion = previews.len() > 1;
            let payload = build_kb_approval_payload(
                BUILTIN_TOOL_KB_PROPOSE_BATCH,
                &visible,
                summary,
                is_high_risk,
                high_risk_reasons,
                allow_partial_exclusion,
                previews,
            );
            let resolution = match request_kb_approval(&self.approvals, ctx, payload).await {
                Ok(res) => res,
                Err(err_out) => return Ok(err_out),
            };
            excluded_indices = extract_excluded_indices(&resolution, ops.len());

            // Post-approval TOCTOU check: re-verify KB visibility & policy, and pin previewed
            // revisions/schema hashes on the FIRST non-excluded op touching each path.
            if excluded_indices.len() < ops.len() {
                if let Err(res) = recheck_writable_kb_after_approval(
                    &self.manager,
                    ctx,
                    &kb_id,
                    BUILTIN_TOOL_KB_PROPOSE_BATCH,
                )
                .await
                {
                    return res;
                }
                let mut seen_paths: HashSet<String> = HashSet::new();
                for (idx, op) in ops.iter_mut().enumerate() {
                    if excluded_indices.contains(&idx) {
                        continue;
                    }
                    let Some((rel_path, obs_rev, obs_sha)) = preview_guards.get(idx) else {
                        continue;
                    };
                    let first_touch = seen_paths.insert(rel_path.clone());
                    if !first_touch {
                        continue;
                    }
                    match op {
                        KbBatchOp::UpdateNote(input) => {
                            if input.base_revision.is_none() {
                                input.base_revision = *obs_rev;
                            }
                        }
                        KbBatchOp::PatchProperties { base_revision, .. }
                        | KbBatchOp::RenameNote { base_revision, .. }
                        | KbBatchOp::DeleteNote { base_revision, .. } => {
                            if base_revision.is_none() {
                                *base_revision = *obs_rev;
                            }
                        }
                        KbBatchOp::UpsertType {
                            expected_prev_sha256,
                            ..
                        }
                        | KbBatchOp::DeleteType {
                            expected_prev_sha256,
                            ..
                        }
                        | KbBatchOp::UpsertView {
                            expected_prev_sha256,
                            ..
                        }
                        | KbBatchOp::DeleteView {
                            expected_prev_sha256,
                            ..
                        } => {
                            if expected_prev_sha256.is_none() {
                                *expected_prev_sha256 = obs_sha.clone();
                            }
                        }
                        KbBatchOp::CreateNote(_) => {}
                    }
                }
            }
        }

        let excluded_count = excluded_indices.len();
        if excluded_count >= ops.len() {
            let results: Vec<KbBatchOpResult> = ops
                .iter()
                .enumerate()
                .map(|(idx, op)| KbBatchOpResult {
                    index: idx,
                    op: op.op_name().to_owned(),
                    rel_path: op.display_rel_path(),
                    target_rel_path: op.target_rel_path(),
                    status: "excluded".to_owned(),
                    note: None,
                    revision: None,
                    snapshot_id: None,
                    trash_id: None,
                    updated_backlinks: None,
                    diagnostics: Vec::new(),
                })
                .collect();
            return serialize_tool_ok(&json!({
                "kbId": kb_id,
                "batchGroupId": Value::Null,
                "appliedCount": 0,
                "excludedCount": excluded_count,
                "results": results,
            }));
        }

        let actor = agent_actor(ctx);
        match self
            .manager
            .execute_agent_batch(&kb_id, ops, excluded_indices, &actor)
            .await
        {
            Ok(outcome) => {
                let applied_count = outcome
                    .results
                    .iter()
                    .filter(|r| r.status == "applied")
                    .count();
                serialize_tool_ok(&json!({
                    "kbId": kb_id,
                    "batchGroupId": outcome.batch_group_id,
                    "appliedCount": applied_count,
                    "excludedCount": excluded_count,
                    "results": outcome.results,
                }))
            }
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbProposeBatchTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_PROPOSE_BATCH.to_owned(),
            description: "Propose a multi-operation Knowledge Base ChangeSet (create_note, update_note, patch_properties, rename_note, delete_note, upsert_type, delete_type, upsert_view, delete_view). Presents ONE unified diff approval card supporting partial item exclusion (`excludedIndices`), forces approval when ops > 5 or containing any delete/schema/high-impact rename op, and commits atomically under one rollbackable `batchGroupId`.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Visible writable Knowledge Base identifier." },
                    "summary": { "type": "string", "description": "Concise human-readable description of the batch ChangeSet." },
                    "ops": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": {
                                    "type": "string",
                                    "enum": [
                                        "create_note",
                                        "update_note",
                                        "patch_properties",
                                        "rename_note",
                                        "delete_note",
                                        "upsert_type",
                                        "delete_type",
                                        "upsert_view",
                                        "delete_view"
                                    ]
                                }
                            },
                            "required": ["op"]
                        }
                    }
                },
                "required": ["kbId", "summary", "ops"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async { Ok(missing_session_context_error(BUILTIN_TOOL_KB_PROPOSE_BATCH)) })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(ctx, arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 8. `kb_rename_note` (High-risk forced approval when affected backlinks > 5)
// ---------------------------------------------------------------------------

pub struct KbRenameNoteTool {
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
}

impl KbRenameNoteTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager, approvals: ApprovalBridge) -> Self {
        Self { manager, approvals }
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        let visible = match self
            .manager
            .require_kb_visible_for_thread(Some(&ctx.thread_id), &kb_id)
            .await
        {
            Ok(v) => v,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        if let Err(denied_out) = require_writable_kb(ctx, &visible, BUILTIN_TOOL_KB_RENAME_NOTE) {
            return Ok(denied_out);
        }

        let from_rel_path = required_str_alias(
            &arguments,
            &["fromRelPath", "from_rel_path", "relPath", "rel_path"],
            "fromRelPath",
        )?;
        let to_rel_path = required_str_alias(
            &arguments,
            &[
                "toRelPath",
                "to_rel_path",
                "targetRelPath",
                "target_rel_path",
            ],
            "toRelPath",
        )?;
        let base_revision = optional_u64_alias(&arguments, &["baseRevision", "base_revision"]);
        let update_links = arguments
            .get("updateLinks")
            .or_else(|| arguments.get("update_links"))
            .and_then(Value::as_bool);

        let preview = match self
            .manager
            .preview_agent_rename_note(
                &kb_id,
                from_rel_path.clone(),
                to_rel_path.clone(),
                base_revision,
                update_links,
            )
            .await
        {
            Ok(p) => p,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        let reviewed_paths = preview.affected_paths.clone();
        let is_high_risk = preview.high_risk;
        let requires_approval =
            visible.effective_policy == KbAgentPolicy::ApprovalWrite || is_high_risk;
        let observed_revision = preview.observed_revision;
        let mut effective_base_revision = base_revision;

        if requires_approval {
            let summary = optional_str_alias(&arguments, &["summary"]).unwrap_or_else(|| {
                format!(
                    "Rename `{}` -> `{}` ({} referencing backlink(s)) in {}",
                    preview.rel_path,
                    preview.target_rel_path.as_deref().unwrap_or(&to_rel_path),
                    preview.affected_backlinks,
                    visible.record.name
                )
            });
            let high_risk_reasons = if is_high_risk {
                vec!["rename_backlinks_exceeds_5"]
            } else {
                Vec::new()
            };
            let payload = build_kb_approval_payload(
                BUILTIN_TOOL_KB_RENAME_NOTE,
                &visible,
                summary,
                is_high_risk,
                high_risk_reasons,
                false,
                vec![preview],
            );
            if let Err(err_out) = request_kb_approval(&self.approvals, ctx, payload).await {
                return Ok(err_out);
            }
            if let Err(res) = recheck_writable_kb_after_approval(
                &self.manager,
                ctx,
                &kb_id,
                BUILTIN_TOOL_KB_RENAME_NOTE,
            )
            .await
            {
                return res;
            }
            if effective_base_revision.is_none() {
                effective_base_revision = observed_revision;
            }
        }

        let actor = agent_actor(ctx);
        match self
            .manager
            .rename_note_reviewed(
                KbNoteRenameParams {
                    kb_id: kb_id.clone(),
                    from_rel_path,
                    to_rel_path,
                    base_revision: effective_base_revision,
                    update_links,
                },
                &actor,
                Some(reviewed_paths),
            )
            .await
        {
            Ok(res) => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "note": res.note.summary,
                "revision": res.note.summary.revision,
                "updatedBacklinks": res.updated_backlinks,
                "affectedPaths": res.affected_paths,
                "batchGroupId": res.batch_group_id,
            })),
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbRenameNoteTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_RENAME_NOTE.to_owned(),
            description: "Rename or move a note with automatic wikilink/Markdown backlink refactoring and atomic batch snapshot. Forces human approval whenever referencing backlinks > 5 (even under auto_write).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string" },
                    "fromRelPath": { "type": "string" },
                    "toRelPath": { "type": "string" },
                    "baseRevision": { "type": "integer", "minimum": 1 },
                    "updateLinks": { "type": "boolean" },
                    "summary": { "type": "string" }
                },
                "required": ["kbId", "fromRelPath", "toRelPath"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async { Ok(missing_session_context_error(BUILTIN_TOOL_KB_RENAME_NOTE)) })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(ctx, arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 9. `kb_delete_note` (ALWAYS forced approval + soft-delete to trash ONLY)
// ---------------------------------------------------------------------------

pub struct KbDeleteNoteTool {
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
}

impl KbDeleteNoteTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager, approvals: ApprovalBridge) -> Self {
        Self { manager, approvals }
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        let visible = match self
            .manager
            .require_kb_visible_for_thread(Some(&ctx.thread_id), &kb_id)
            .await
        {
            Ok(v) => v,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        if let Err(denied_out) = require_writable_kb(ctx, &visible, BUILTIN_TOOL_KB_DELETE_NOTE) {
            return Ok(denied_out);
        }

        let rel_path = required_str_alias(&arguments, &["relPath", "rel_path"], "relPath")?;
        let base_revision = optional_u64_alias(&arguments, &["baseRevision", "base_revision"]);

        let preview = match self
            .manager
            .preview_agent_delete_note(&kb_id, rel_path.clone(), base_revision)
            .await
        {
            Ok(p) => p,
            Err(err) => return map_manager_err_to_mcp(err),
        };

        // HIGH-RISK FLOOR: ALWAYS requires human approval EVEN when effective policy == `auto_write`!
        let observed_revision = preview.observed_revision;
        let summary = optional_str_alias(&arguments, &["summary"]).unwrap_or_else(|| {
            format!(
                "Move note `{}` to trash in {} (soft-delete with pre-delete snapshot)",
                preview.rel_path, visible.record.name
            )
        });
        let payload = build_kb_approval_payload(
            BUILTIN_TOOL_KB_DELETE_NOTE,
            &visible,
            summary,
            true,
            vec!["delete_note"],
            false,
            vec![preview],
        );
        if let Err(err_out) = request_kb_approval(&self.approvals, ctx, payload).await {
            return Ok(err_out);
        }
        if let Err(res) = recheck_writable_kb_after_approval(
            &self.manager,
            ctx,
            &kb_id,
            BUILTIN_TOOL_KB_DELETE_NOTE,
        )
        .await
        {
            return res;
        }
        let effective_base_revision = base_revision.or(observed_revision);

        let actor = agent_actor(ctx);
        match self
            .manager
            .delete_note(
                KbNoteDeleteParams {
                    kb_id: kb_id.clone(),
                    rel_path,
                    base_revision: effective_base_revision,
                },
                &actor,
            )
            .await
        {
            Ok(res) => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "deleted": res.deleted,
                "relPath": res.trash_item.original_path,
                "trashItem": res.trash_item,
                "snapshotId": res.snapshot_id,
            })),
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbDeleteNoteTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_DELETE_NOTE.to_owned(),
            description: "Soft-delete a note into the Knowledge Base trash with a forced PreDelete snapshot (never physically hard-deletes). ALWAYS requires human approval even under auto_write.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string" },
                    "relPath": { "type": "string" },
                    "baseRevision": { "type": "integer", "minimum": 1 },
                    "summary": { "type": "string" }
                },
                "required": ["kbId", "relPath"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async { Ok(missing_session_context_error(BUILTIN_TOOL_KB_DELETE_NOTE)) })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(ctx, arguments).await })
    }
}

// ---------------------------------------------------------------------------
// 10. `kb_upsert_schema` (ALWAYS forced approval for NoteType / DataView changes)
// ---------------------------------------------------------------------------

pub struct KbUpsertSchemaTool {
    manager: KnowledgeBaseManager,
    approvals: ApprovalBridge,
}

impl KbUpsertSchemaTool {
    #[must_use]
    pub fn new(manager: KnowledgeBaseManager, approvals: ApprovalBridge) -> Self {
        Self { manager, approvals }
    }

    async fn execute(
        &self,
        ctx: &ToolCallContext,
        arguments: Value,
    ) -> Result<McpToolOutput, McpBridgeError> {
        let kb_id = required_kb_id(&arguments)?;
        let visible = match self
            .manager
            .require_kb_visible_for_thread(Some(&ctx.thread_id), &kb_id)
            .await
        {
            Ok(v) => v,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        if let Err(denied_out) = require_writable_kb(ctx, &visible, BUILTIN_TOOL_KB_UPSERT_SCHEMA) {
            return Ok(denied_out);
        }

        let raw_kind =
            required_str_alias(&arguments, &["kind", "schemaKind", "schema_kind"], "kind")?;
        let action = optional_str_alias(&arguments, &["action"])
            .unwrap_or_else(|| "upsert".to_owned())
            .to_ascii_lowercase();

        let mut schema_op = match (raw_kind.to_ascii_lowercase().as_str(), action.as_str()) {
            ("note_type" | "notetype" | "type", "upsert" | "create" | "update") => {
                let raw = arguments
                    .get("noteType")
                    .or_else(|| arguments.get("note_type"))
                    .or_else(|| arguments.get("definition"))
                    .ok_or_else(|| McpBridgeError::InvalidParams {
                        message: "kb_upsert_schema (note_type) requires noteType object".to_owned(),
                    })?;
                let note_type: KbNoteType = serde_json::from_value(raw.clone()).map_err(|err| {
                    McpBridgeError::InvalidParams {
                        message: format!("invalid noteType schema: {err}"),
                    }
                })?;
                KbBatchOp::UpsertType {
                    note_type,
                    expected_prev_sha256: None,
                }
            }
            ("note_type" | "notetype" | "type", "delete") => {
                let slug = required_str_alias(&arguments, &["slug"], "slug")?;
                KbBatchOp::DeleteType {
                    slug,
                    expected_prev_sha256: None,
                }
            }
            ("data_view" | "dataview" | "view", "upsert" | "create" | "update") => {
                let raw = arguments
                    .get("view")
                    .or_else(|| arguments.get("dataView"))
                    .or_else(|| arguments.get("data_view"))
                    .or_else(|| arguments.get("definition"))
                    .ok_or_else(|| McpBridgeError::InvalidParams {
                        message: "kb_upsert_schema (data_view) requires view object".to_owned(),
                    })?;
                let view: KbDataView = serde_json::from_value(raw.clone()).map_err(|err| {
                    McpBridgeError::InvalidParams {
                        message: format!("invalid view definition: {err}"),
                    }
                })?;
                KbBatchOp::UpsertView {
                    view,
                    expected_prev_sha256: None,
                }
            }
            ("data_view" | "dataview" | "view", "delete") => {
                let slug = required_str_alias(&arguments, &["slug"], "slug")?;
                KbBatchOp::DeleteView {
                    slug,
                    expected_prev_sha256: None,
                }
            }
            _ => {
                return Err(McpBridgeError::InvalidParams {
                    message: format!(
                        "invalid kind=`{raw_kind}` / action=`{action}` (expected kind in [note_type, data_view] and action in [upsert, delete])"
                    ),
                });
            }
        };

        let preview = match self
            .manager
            .preview_agent_schema_op(&kb_id, schema_op.clone())
            .await
        {
            Ok(p) => p,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        let observed_schema_sha256 = preview.observed_schema_sha256.clone();

        // HIGH-RISK FLOOR: ALWAYS requires human approval EVEN when effective policy == `auto_write`!
        let mut high_risk_reasons = vec!["schema_change"];
        if schema_op.is_delete() {
            high_risk_reasons.push("delete_schema");
        }
        let summary = optional_str_alias(&arguments, &["summary"]).unwrap_or_else(|| {
            format!(
                "{} `{}` in {}",
                preview.op, preview.rel_path, visible.record.name
            )
        });
        let rel_path_out = preview.rel_path.clone();
        let payload = build_kb_approval_payload(
            BUILTIN_TOOL_KB_UPSERT_SCHEMA,
            &visible,
            summary,
            true,
            high_risk_reasons,
            false,
            vec![preview],
        );
        if let Err(err_out) = request_kb_approval(&self.approvals, ctx, payload).await {
            return Ok(err_out);
        }

        // Post-approval TOCTOU check: re-verify KB visibility & writable policy, and pin the
        // previewed pre-state SHA-256 so concurrent schema modifications fail with Conflict.
        if let Err(res) = recheck_writable_kb_after_approval(
            &self.manager,
            ctx,
            &kb_id,
            BUILTIN_TOOL_KB_UPSERT_SCHEMA,
        )
        .await
        {
            return res;
        }
        match &mut schema_op {
            KbBatchOp::UpsertType {
                expected_prev_sha256,
                ..
            }
            | KbBatchOp::DeleteType {
                expected_prev_sha256,
                ..
            }
            | KbBatchOp::UpsertView {
                expected_prev_sha256,
                ..
            }
            | KbBatchOp::DeleteView {
                expected_prev_sha256,
                ..
            } => {
                *expected_prev_sha256 = observed_schema_sha256;
            }
            _ => unreachable!("schema_op constructed strictly from schema variants"),
        }

        // Spec Invariant #6: execute through the atomic batch engine so a pre-write `AgentWrite`
        // schema backup + `batchGroupId` snapshot is ALWAYS recorded BEFORE mutating disk.
        let actor = agent_actor(ctx);
        let outcome = match self
            .manager
            .execute_agent_batch(&kb_id, vec![schema_op.clone()], HashSet::new(), &actor)
            .await
        {
            Ok(o) => o,
            Err(err) => return map_manager_err_to_mcp(err),
        };
        let snapshot_id = outcome.results.first().and_then(|r| r.snapshot_id.clone());

        match schema_op {
            KbBatchOp::UpsertType { note_type, .. } => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "kind": "note_type",
                "action": "upsert",
                "slug": note_type.slug,
                "relPath": rel_path_out,
                "noteType": note_type,
                "batchGroupId": outcome.batch_group_id,
                "snapshotId": snapshot_id,
            })),
            KbBatchOp::DeleteType { slug, .. } => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "kind": "note_type",
                "action": "delete",
                "slug": slug,
                "relPath": rel_path_out,
                "deleted": true,
                "batchGroupId": outcome.batch_group_id,
                "snapshotId": snapshot_id,
            })),
            KbBatchOp::UpsertView { view, .. } => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "kind": "data_view",
                "action": "upsert",
                "slug": view.slug,
                "relPath": rel_path_out,
                "view": view,
                "batchGroupId": outcome.batch_group_id,
                "snapshotId": snapshot_id,
            })),
            KbBatchOp::DeleteView { slug, .. } => serialize_tool_ok(&json!({
                "kbId": kb_id,
                "kind": "data_view",
                "action": "delete",
                "slug": slug,
                "relPath": rel_path_out,
                "deleted": true,
                "batchGroupId": outcome.batch_group_id,
                "snapshotId": snapshot_id,
            })),
            _ => unreachable!("schema_op constructed strictly from schema variants"),
        }
    }
}

impl McpToolHandler for KbUpsertSchemaTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_UPSERT_SCHEMA.to_owned(),
            description: "Create, update, or delete a NoteType schema (`.pigcode-kb/types/<slug>.json`) or DataView definition (`.pigcode-kb/views/<slug>.json`) with JSON diff preview. ALWAYS requires human approval even under auto_write.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string" },
                    "kind": { "type": "string", "enum": ["note_type", "data_view"] },
                    "action": { "type": "string", "enum": ["upsert", "delete"], "default": "upsert" },
                    "noteType": { "type": "object", "description": "KbNoteType definition (when kind=note_type & action=upsert)." },
                    "view": { "type": "object", "description": "KbDataView definition (when kind=data_view & action=upsert)." },
                    "slug": { "type": "string", "description": "Target slug (when action=delete)." },
                    "summary": { "type": "string" }
                },
                "required": ["kbId", "kind"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async { Ok(missing_session_context_error(BUILTIN_TOOL_KB_UPSERT_SCHEMA)) })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move { self.execute(ctx, arguments).await })
    }
}
