//! Agent-tailored orchestration instruction builders for Codex (`additionalContext` `< 4 KB`
//! entries), Claude Code (`--append-system-prompt`), and ACP (`<pigcode_orchestration_instructions>`).

use std::collections::BTreeMap;

/// MCP server name exposed to Claude Code and ACP agents for cross-agent orchestration tools.
pub const ORCHESTRATOR_MCP_SERVER_NAME: &str = "pigcode-orchestrator";

/// Sub-route prefix exposing all 6 delegation tools (Claude Code & ACP).
pub const DELEGATION_SUBROUTE_ALL: &str = "delegation";

/// Codex `turn/start` `additionalContext` per-entry byte safety ceiling (strictly `< 4,000` bytes
/// so Codex never truncates or spills orchestration instructions).
pub const CODEX_MAX_ADDITIONAL_CONTEXT_ENTRY_BYTES: usize = 3_900;

/// Tool names exposed on the delegation MCP server / Codex dynamic tools.
pub const TOOL_ORCHESTRATOR_CAPABILITIES: &str = "orchestrator_capabilities";
pub const TOOL_DELEGATE_TASK: &str = "delegate_task";
pub const TOOL_TASK_MESSAGE: &str = "task_message";
pub const TOOL_TASK_STATUS: &str = "task_status";
pub const TOOL_TASK_CANCEL: &str = "task_cancel";
pub const TOOL_CHILD_QUESTION_RESPOND: &str = "child_question_respond";

/// All 6 built-in delegation tool names.
pub const ALL_DELEGATION_TOOLS: &[&str] = &[
    TOOL_ORCHESTRATOR_CAPABILITIES,
    TOOL_DELEGATE_TASK,
    TOOL_TASK_MESSAGE,
    TOOL_TASK_STATUS,
    TOOL_TASK_CANCEL,
    TOOL_CHILD_QUESTION_RESPOND,
];

const CORE_DELEGATION_GUIDE: &str = "\
You have Pigcode cross-agent subagent orchestration tools: `delegate_task`, `task_message`, `task_status`, `task_cancel`, `child_question_respond`, and `orchestrator_capabilities`.
Use these tools directly whenever the user asks you to use subagents in plain language (e.g. \"使用3个子代理分析一下当前项目\" or \"use 3 subagents\"), delegates work to another coding agent (Claude Code, Codex, OpenCode, Antigravity), mentions a `@Subagent` preset (such as `@Explore`, `@Reviewer`, `@General`, or a custom profile), or when parallelizing independent subtasks:
1. Prefer calling `delegate_task` directly using the pre-loaded Agent & Subagent Directory below — skip calling `orchestrator_capabilities` unless you need full model lists or fresh permission metadata.
2. Call `delegate_task` with a clear `title`, `prompt`, optional `profile` (e.g. `\"Explore\"`, `\"Reviewer\"`, `\"General\"`), and target (`target_instance_id` or `target_agent_id`, e.g. `\"claude\"`, `\"codex\"`, `\"opencode-acp\"`). If the user did not specify a particular agent, omit target or pick the best available agent(s) automatically.
   - Prefer `mode: \"async\"` (the default). Launch one or more delegated tasks in parallel and IMMEDIATELY finish your current turn with a concise status note.
   - NEVER poll `task_status` in a loop or sleep while waiting. Pigcode will automatically wake your thread as soon as child task(s) finish or need a question answered.
   - Only use `mode: \"wait\"` (capped at 45s) for tiny tasks; if it returns `still_running: true`, stop polling and end your turn to wait for automatic wakeup.
   - Use `isolation: \"worktree\"` when a child will edit files concurrently with you or another subagent; use `isolation: \"shared\"` for read-only inspection or sequential edits.
   - Use `task_message(task_id, prompt)` to send follow-up instructions to an existing delegated subagent while preserving its full conversation context.";

const WAKEUP_AND_SAFETY_GUIDE: &str = "\
Subagent wakeup and safety rules:
- When Pigcode wakes you with `[子代理完成通知]` containing `<subagent_result>` inline, synthesize and present the final answer to the user directly WITHOUT calling `task_status` again (only call `task_status(task_id)` if the inline result is marked `truncated=\"true\"` or you need extra metadata).
- Security boundary: you CANNOT approve tool permission prompts for child subagents; the human user approves those directly in Pigcode Desktop or Mobile.
- If a child subagent asks a clarifying question, Pigcode wakes you with the `request_id` and question details; reply using `child_question_respond(task_id, request_id, answers)`.
- Use `task_cancel(task_id)` only if a running child task is no longer needed.";

const CLAUDE_DISAMBIGUATION_NOTE: &str = "\
IMPORTANT for Claude Code subagent delegation:
- Whenever the user asks to spawn subagents (including plain natural language like \"使用3个子代理分析一下当前项目\" without `@` tags), asks to delegate to ANOTHER coding agent (e.g. Codex, OpenCode, Antigravity), or invokes a Pigcode `@Subagent` preset (`@Explore`, `@Reviewer`, `@General`, or custom Pigcode profile), ALWAYS call `mcp__pigcode-orchestrator__delegate_task` (and `mcp__pigcode-orchestrator__task_message` for follow-ups).
- Do NOT substitute Claude Code's built-in internal `Agent` / `Task` tool so every subagent stays visible in Pigcode's UI, Workbench, and permission controls.";

const DEPTH_LIMIT_NOTE: &str = "\
You are running inside a delegated subagent at the maximum nesting depth. Do NOT attempt to spawn additional subagents; complete the assigned task directly and return a concise, self-contained final summary.";

/// Builds Codex `turn/start` `additionalContext` entries, guaranteed strictly `< 4,000` UTF-8 bytes
/// per entry so Codex never truncates or spills them.
#[must_use]
pub fn codex_orchestration_context_entries(can_delegate: bool) -> BTreeMap<String, String> {
    codex_orchestration_context_entries_with_directory(can_delegate, None)
}

/// Builds Codex `turn/start` `additionalContext` entries including an optional live directory of
/// available target Agents and enabled Subagent presets (each entry guaranteed `< 3,900` bytes).
#[must_use]
pub fn codex_orchestration_context_entries_with_directory(
    can_delegate: bool,
    live_directory: Option<&str>,
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if can_delegate {
        map.insert(
            "pigcode_orchestration_1".to_owned(),
            CORE_DELEGATION_GUIDE.to_owned(),
        );
        map.insert(
            "pigcode_orchestration_2".to_owned(),
            WAKEUP_AND_SAFETY_GUIDE.to_owned(),
        );
        if let Some(dir) = live_directory.map(str::trim).filter(|s| !s.is_empty()) {
            let clipped = truncate_utf8_bytes(dir, CODEX_MAX_ADDITIONAL_CONTEXT_ENTRY_BYTES);
            map.insert("pigcode_orchestration_3_dir".to_owned(), clipped);
        }
    } else {
        map.insert(
            "pigcode_orchestration_depth".to_owned(),
            DEPTH_LIMIT_NOTE.to_owned(),
        );
    }
    debug_assert!(
        map.values()
            .all(|v| v.len() <= CODEX_MAX_ADDITIONAL_CONTEXT_ENTRY_BYTES),
        "Codex additionalContext entry exceeded 3,900 byte safety ceiling"
    );
    map
}

/// Builds Claude Code `--append-system-prompt` text for cross-agent orchestration.
#[must_use]
pub fn claude_orchestration_system_prompt(can_delegate: bool) -> String {
    claude_orchestration_system_prompt_with_directory(can_delegate, None)
}

/// Builds Claude Code `--append-system-prompt` / MCP `instructions` text including anti-conflict
/// routing guidance and the live available Agent & Subagent preset directory.
#[must_use]
pub fn claude_orchestration_system_prompt_with_directory(
    can_delegate: bool,
    live_directory: Option<&str>,
) -> String {
    if !can_delegate {
        return DEPTH_LIMIT_NOTE.to_owned();
    }
    let mut out = format!(
        "{CORE_DELEGATION_GUIDE}\n\n{WAKEUP_AND_SAFETY_GUIDE}\n\n{CLAUDE_DISAMBIGUATION_NOTE}"
    );
    if let Some(dir) = live_directory.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("\n\n");
        out.push_str(dir);
    }
    out
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end = max_bytes.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_owned()
}

/// Builds an XML-framed instruction block prepended to the first prompt of an ACP session.
#[must_use]
pub fn acp_orchestration_prompt_block(can_delegate: bool) -> String {
    acp_orchestration_prompt_block_with_directory(can_delegate, None)
}

/// Builds agent-agnostic MCP 2025-03-26 `initialize.result.instructions` text using plain tool
/// names (`delegate_task`, `task_message`, `task_status`, `task_cancel`, `child_question_respond`,
/// `orchestrator_capabilities`) plus the live available Agent & Subagent preset directory.
#[must_use]
pub fn mcp_orchestration_instructions_with_directory(
    can_delegate: bool,
    live_directory: Option<&str>,
) -> String {
    if !can_delegate {
        return DEPTH_LIMIT_NOTE.to_owned();
    }
    let mut out = format!("{CORE_DELEGATION_GUIDE}\n\n{WAKEUP_AND_SAFETY_GUIDE}");
    if let Some(dir) = live_directory.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("\n\n");
        out.push_str(dir);
    }
    out
}

/// Builds an XML-framed instruction block including the live available Agent & Subagent preset
/// directory, using plain MCP tool names without Claude-specific `mcp__pigcode-orchestrator__*`
/// prefixes.
#[must_use]
pub fn acp_orchestration_prompt_block_with_directory(
    can_delegate: bool,
    live_directory: Option<&str>,
) -> String {
    let body = mcp_orchestration_instructions_with_directory(can_delegate, live_directory);
    format!("<pigcode_orchestration_instructions>\n{body}\n</pigcode_orchestration_instructions>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_context_entries_stay_under_4kb_limit() {
        let entries = codex_orchestration_context_entries(true);
        assert_eq!(entries.len(), 2);
        for (k, v) in &entries {
            assert!(
                v.len() < 4000,
                "entry `{k}` is {} bytes, must stay < 4000 bytes",
                v.len()
            );
            assert!(v.len() <= CODEX_MAX_ADDITIONAL_CONTEXT_ENTRY_BYTES);
        }
        let depth_entries = codex_orchestration_context_entries(false);
        assert_eq!(depth_entries.len(), 1);
        for v in depth_entries.values() {
            assert!(v.len() < 4000);
        }
    }

    #[test]
    fn acp_block_wraps_instructions_cleanly() {
        let block = acp_orchestration_prompt_block(true);
        assert!(block.starts_with("<pigcode_orchestration_instructions>"));
        assert!(block.ends_with("</pigcode_orchestration_instructions>"));
        assert!(block.contains("delegate_task"));
        assert!(!block.contains("mcp__pigcode-orchestrator__delegate_task"));
    }
}
