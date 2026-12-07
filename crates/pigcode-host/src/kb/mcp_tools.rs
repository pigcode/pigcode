//! Built-in read-only Knowledge Base MCP tools registered on [`McpBridge`] via
//! [`McpToolHandler::call_with_context`] (`research/knowledge-base.md` §6.2):
//!
//! 1. `kb_list`
//! 2. `kb_search`
//! 3. `kb_read_note`
//! 4. `kb_graph_neighbors`
//! 5. `kb_query_view`
//!
//! All 5 tools are strictly read-only, included in [`crate::agents::BUILTIN_AUTO_APPROVE_TOOLS`],
//! and enforce same-host per-run visibility:
//! `VisibleKBs(run) = { kb ∈ Host | kb.global_enabled = 1 } ∪ MountedKBs(thread.project_id)`.

use std::sync::Arc;

use pigcode_protocol::domain::ThreadId;
use pigcode_protocol::kb::{
    KB_DEFAULT_SEARCH_LIMIT, KB_DEFAULT_VIEW_PAGE_SIZE, KbDataView, KbFilterExpr,
    KbGraphLocalParams, KbId, KbLinksBacklinksParams, KbLinksOutlinksParams, KbNoteReadParams,
    KbSearchQuery, KbTypeListParams, KbViewQueryParams,
};
use serde_json::{Value, json};

use crate::agents::adapter::BoxFuture;
use crate::agents::mcp_bridge::{
    McpBridgeError, McpBridgeHandle, McpToolDescriptor, McpToolHandler, McpToolOutput,
    ToolCallContext,
};

use super::manager::{KbManagerError, KnowledgeBaseManager};
use super::{
    BUILTIN_TOOL_KB_GRAPH_NEIGHBORS, BUILTIN_TOOL_KB_LIST, BUILTIN_TOOL_KB_QUERY_VIEW,
    BUILTIN_TOOL_KB_READ_NOTE, BUILTIN_TOOL_KB_SEARCH,
};

/// Registers all 5 built-in read-only Knowledge Base MCP tools on `bridge`.
pub fn register_kb_mcp_tools(bridge: &McpBridgeHandle, manager: KnowledgeBaseManager) {
    bridge.register_tool(Arc::new(KbListTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbSearchTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbReadNoteTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbGraphNeighborsTool::new(manager.clone())));
    bridge.register_tool(Arc::new(KbQueryViewTool::new(manager)));
}

fn serialize_tool_ok<T: serde::Serialize>(value: &T) -> Result<McpToolOutput, McpBridgeError> {
    let text = serde_json::to_string_pretty(value).map_err(|err| McpBridgeError::ToolExecution {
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
        other => Ok(McpToolOutput::error(other.to_string())),
    }
}

fn required_kb_id(arguments: &Value) -> Result<KbId, McpBridgeError> {
    let raw = arguments
        .get("kbId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| McpBridgeError::InvalidParams {
            message: "kbId must be a non-empty string".to_owned(),
        })?;
    Ok(KbId(raw.to_owned()))
}

fn optional_non_empty_str(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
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

// ---------------------------------------------------------------------------
// 1. `kb_list`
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
// 2. `kb_search`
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
            text: optional_non_empty_str(&arguments, "text")
                .or_else(|| optional_non_empty_str(&arguments, "query")),
            note_types: optional_string_vec(&arguments, "noteTypes"),
            tags: optional_string_vec(&arguments, "tags"),
            folder_prefix: optional_non_empty_str(&arguments, "folderPrefix"),
            filter,
            near_note_key: optional_non_empty_str(&arguments, "nearNoteKey"),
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
            Ok(result) => serialize_tool_ok(&result),
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbSearchTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_KB_SEARCH.to_owned(),
            description: "Search notes across visible Knowledge Bases using full-text, property/tag/type/folder filters, and optional graph neighborhood boost.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kbId": { "type": "string", "description": "Optional single visible Knowledge Base ID to search." },
                    "kbIds": { "type": "array", "items": { "type": "string" }, "description": "Optional list of visible Knowledge Base IDs to search." },
                    "text": { "type": "string", "description": "Full-text search query (CJK and English supported)." },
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
// 3. `kb_read_note`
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
        let anchor = optional_non_empty_str(&arguments, "anchor");

        match self
            .manager
            .read_note(KbNoteReadParams {
                kb_id,
                rel_path,
                note_key,
                anchor,
            })
            .await
        {
            Ok(result) => serialize_tool_ok(&result),
            Err(err) => map_manager_err_to_mcp(err),
        }
    }
}

impl McpToolHandler for KbReadNoteTool {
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
                    "anchor": { "type": "string", "description": "Optional `#heading` or `^block-id` excerpt anchor." }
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
// 4. `kb_graph_neighbors`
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
// 5. `kb_query_view`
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
