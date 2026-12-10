//! Policy enforcement, permission monotonicity, depth limiting, prompt framing, and
//! Git Base Drift inspection for cross-agent subagent delegation.

use std::path::Path;

use pigcode_protocol::PermissionMode;
use uuid::Uuid;

use crate::git::{GitCli, GitExecOptions};

/// Default maximum cross-agent delegation nesting depth (`root = 0`, `child = 1..=4`).
pub const DEFAULT_MAX_DELEGATION_DEPTH: u8 = 4;

/// Hard upper bound for bounded synchronous `delegate_task(mode = "wait")` calls (`45s`).
pub const MAX_WAIT_TIMEOUT_MS: u64 = 45_000;

/// Default wait timeout when `mode = "wait"` omits `timeout_ms`.
pub const DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;

/// Monotonic security rank for [`PermissionMode`]: strictly non-increasing across delegation hops.
#[must_use]
pub const fn permission_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::ApprovalRequired => 0,
        PermissionMode::AutoAcceptEdits => 1,
        PermissionMode::Auto => 2,
        PermissionMode::FullAccess => 3,
    }
}

/// Standard built-in tools configurable via `SubagentProfile.allowed_tools`.
pub const ALL_SUBAGENT_BUILTIN_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Bash",
    "Edit",
    "Write",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
];

/// Computes the concrete built-in tool denylist enforced on a delegated child run from an optional
/// `SubagentProfile.allowed_tools` allowlist and read-only `plan_mode` guardrail.
///
/// Agent-aware: Codex has no dedicated `Read`/`Grep`/`Glob` tools and inspects files through
/// `exec_command` (`Bash`) inside Codex's OS-level read-only sandbox, so read-only plan-mode
/// profiles on Codex keep `Bash` available while still hard-blocking mutating tools
/// (`Edit`/`Write`/`apply_patch`). When `read_only_plan` is `false`, `Bash` is NOT exempted so
/// a non-read-only profile that omits `Bash` cannot execute arbitrary mutating shell commands.
#[must_use]
pub fn compute_disallowed_builtin_tools_for_agent(
    agent_id: &str,
    allowed_tools: &[String],
    read_only_plan: bool,
) -> Vec<String> {
    let mut denied: Vec<String> = Vec::new();
    let mut push_unique = |tool: &str| {
        if !denied
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(tool))
        {
            denied.push(tool.to_owned());
        }
    };

    let is_codex = agent_id.trim().eq_ignore_ascii_case("codex");
    let allows_read_inspection = allowed_tools.iter().any(|a| {
        let t = a.trim();
        t.eq_ignore_ascii_case("Read")
            || t.eq_ignore_ascii_case("Grep")
            || t.eq_ignore_ascii_case("Glob")
    });

    if !allowed_tools.is_empty() {
        for &builtin in ALL_SUBAGENT_BUILTIN_TOOLS {
            if is_codex && builtin == "Bash" && read_only_plan && allows_read_inspection {
                continue;
            }
            let permitted = allowed_tools
                .iter()
                .any(|allowed| allowed.trim().eq_ignore_ascii_case(builtin));
            if !permitted {
                push_unique(builtin);
            }
        }
        let allows_edit_or_write = allowed_tools.iter().any(|a| {
            let t = a.trim();
            t.eq_ignore_ascii_case("Edit") || t.eq_ignore_ascii_case("Write")
        });
        if !allows_edit_or_write {
            push_unique("NotebookEdit");
        }
    }

    if read_only_plan {
        for tool in ["Edit", "Write", "NotebookEdit", "ExitPlanMode"] {
            push_unique(tool);
        }
    }

    denied
}

/// Convenience wrapper defaulting to standard Claude/ACP tool semantics.
#[must_use]
pub fn compute_disallowed_builtin_tools(
    allowed_tools: &[String],
    read_only_plan: bool,
) -> Vec<String> {
    compute_disallowed_builtin_tools_for_agent("claude", allowed_tools, read_only_plan)
}

/// Returns `true` if `tool_name` (from Claude/Codex/ACP tool-approval callbacks) matches any entry
/// in a subagent's `disallowed_tools` list.
#[must_use]
pub fn tool_matches_disallowed(tool_name: &str, disallowed_tools: &[String]) -> bool {
    if disallowed_tools.is_empty() {
        return false;
    }
    let normalized = tool_name.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    for entry in disallowed_tools {
        let d = entry.trim().to_ascii_lowercase();
        if d.is_empty() {
            continue;
        }
        if normalized == d {
            return true;
        }
        // Normalize Codex/ACP shell & file-edit aliases onto canonical built-in names.
        let alias_hit = match d.as_str() {
            "bash" => matches!(
                normalized.as_str(),
                "shell" | "exec_command" | "command_execution" | "run_command" | "terminal"
            ),
            "edit" | "write" => matches!(
                normalized.as_str(),
                "apply_patch"
                    | "write_file"
                    | "edit_file"
                    | "create_file"
                    | "delete_file"
                    | "file_change"
                    | "str_replace_editor"
                    | "notebookedit"
            ),
            "webfetch" => matches!(normalized.as_str(), "web_fetch" | "fetch_url"),
            "websearch" => matches!(normalized.as_str(), "web_search"),
            _ => false,
        };
        if alias_hit {
            return true;
        }
    }
    false
}

/// Parses a string permission mode name accepted by MCP `delegate_task` inputs.
#[must_use]
pub fn parse_permission_mode_arg(raw: &str) -> Option<PermissionMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "approval-required" | "approval_required" | "default" | "manual" | "read-only"
        | "readonly" => Some(PermissionMode::ApprovalRequired),
        "auto-accept-edits" | "auto_accept_edits" | "accept-edits" | "acceptedits" => {
            Some(PermissionMode::AutoAcceptEdits)
        }
        "auto" => Some(PermissionMode::Auto),
        "full-access" | "full_access" | "fullaccess" | "bypass" | "bypasspermissions" => {
            Some(PermissionMode::FullAccess)
        }
        _ => None,
    }
}

/// Canonical kebab-case wire name for [`PermissionMode`].
#[must_use]
pub const fn permission_mode_wire_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ApprovalRequired => "approval-required",
        PermissionMode::AutoAcceptEdits => "auto-accept-edits",
        PermissionMode::Auto => "auto",
        PermissionMode::FullAccess => "full-access",
    }
}

/// Enforces strict permission monotonicity: the child permission mode NEVER exceeds `parent` and
/// always falls back downward to a mode supported by the target agent.
#[must_use]
pub fn clamp_child_permission(
    parent: PermissionMode,
    requested: Option<PermissionMode>,
    target_supported: &[PermissionMode],
) -> PermissionMode {
    let parent_rank = permission_rank(parent);
    let desired = match requested {
        Some(req) if permission_rank(req) <= parent_rank => req,
        _ => parent,
    };
    let desired_rank = permission_rank(desired);

    if target_supported.is_empty() || target_supported.contains(&desired) {
        return desired;
    }

    // Pick the highest-rank mode supported by the target that does not exceed `desired`.
    target_supported
        .iter()
        .copied()
        .filter(|m| permission_rank(*m) <= desired_rank)
        .max_by_key(|m| permission_rank(*m))
        .unwrap_or(PermissionMode::ApprovalRequired)
}

/// Enforces `plan_mode` monotonicity: a parent in read-only Plan Mode (`true`) cannot spawn a
/// mutating child (`false`).
#[must_use]
pub const fn clamp_child_plan_mode(parent_plan_mode: bool, requested: Option<bool>) -> bool {
    if parent_plan_mode {
        true
    } else {
        match requested {
            Some(flag) => flag,
            None => false,
        }
    }
}

/// Validates that `current_depth` is strictly below `max_depth` and returns the child's depth.
pub fn check_delegation_depth(current_depth: u8, max_depth: u8) -> Result<u8, String> {
    if current_depth >= max_depth {
        return Err(format!(
            "Delegation depth limit reached ({current_depth}/{max_depth}). Complete this task directly without spawning further subagents."
        ));
    }
    Ok(current_depth.saturating_add(1))
}

/// Formats the initial prompt sent to a delegated child thread, optionally injecting a concise
/// role framing line and a Git Base Drift advisory for isolated worktrees.
#[must_use]
pub fn format_child_prompt(
    prompt: &str,
    role: Option<&str>,
    base_drift_note: Option<&str>,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    if let Some(role_text) = role.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("[Delegated Subagent Role: {role_text}]"));
    }
    if let Some(drift) = base_drift_note.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("[Workspace Notice]\n{drift}"));
    }
    sections.push(prompt.trim().to_owned());
    sections.join("\n\n")
}

/// Derives a safe, valid Git branch name for an isolated subagent worktree.
#[must_use]
pub fn sanitize_subagent_branch_name(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 28 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    if slug.is_empty() {
        format!("subagent/task-{short_id}")
    } else {
        format!("subagent/{slug}-{short_id}")
    }
}

/// Checks whether a newly created isolated worktree's `HEAD` is behind the repository's default
/// branch (`origin/HEAD`, `main`, or `master`) and returns a concise Base Drift advisory if so.
pub async fn detect_worktree_base_drift(cli: &GitCli, workspace_path: &Path) -> Option<String> {
    let ro = GitExecOptions::new(cli.default_timeout()).read_only();

    // Try `origin/HEAD` first, then fall back to local `main` / `master`.
    let default_ref = if let Ok(out) = cli
        .run_raw(
            Some(workspace_path),
            ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
            &ro,
        )
        .await
        && out.success()
    {
        let trimmed = out.stdout_trimmed();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    } else {
        None
    };

    let candidate = if let Some(r) = default_ref {
        Some(r)
    } else {
        let mut found = None;
        for fallback in ["refs/heads/main", "refs/heads/master"] {
            if let Ok(out) = cli
                .run_raw(
                    Some(workspace_path),
                    ["rev-parse", "--verify", "--quiet", fallback],
                    &ro,
                )
                .await
                && out.success()
            {
                found = Some(fallback.to_owned());
                break;
            }
        }
        found
    }?;

    let range = format!("HEAD..{candidate}");
    let out = cli
        .run_raw(Some(workspace_path), ["rev-list", "--count", &range], &ro)
        .await
        .ok()?;
    if !out.success() {
        return None;
    }
    let behind: u64 = out.stdout_trimmed().parse().ok()?;
    if behind == 0 {
        return None;
    }

    let short_name = candidate
        .strip_prefix("refs/remotes/")
        .or_else(|| candidate.strip_prefix("refs/heads/"))
        .unwrap_or(&candidate);
    Some(format!(
        "This isolated worktree is {behind} commit(s) behind `{short_name}`. Keep edits scoped to the current branch base unless asked to rebase."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_monotonicity_never_escalates_and_falls_back_downward() {
        let all = [
            PermissionMode::ApprovalRequired,
            PermissionMode::AutoAcceptEdits,
            PermissionMode::Auto,
            PermissionMode::FullAccess,
        ];
        // Cannot escalate from ApprovalRequired to FullAccess.
        assert_eq!(
            clamp_child_permission(
                PermissionMode::ApprovalRequired,
                Some(PermissionMode::FullAccess),
                &all
            ),
            PermissionMode::ApprovalRequired
        );
        // Can downgrade from FullAccess to AutoAcceptEdits.
        assert_eq!(
            clamp_child_permission(
                PermissionMode::FullAccess,
                Some(PermissionMode::AutoAcceptEdits),
                &all
            ),
            PermissionMode::AutoAcceptEdits
        );
        // When target lacks `Auto`, falls back downward to `AutoAcceptEdits` (never escalates).
        let no_auto = [
            PermissionMode::ApprovalRequired,
            PermissionMode::AutoAcceptEdits,
            PermissionMode::FullAccess,
        ];
        assert_eq!(
            clamp_child_permission(PermissionMode::Auto, None, &no_auto),
            PermissionMode::AutoAcceptEdits
        );
    }

    #[test]
    fn plan_mode_monotonicity_prevents_escaping_plan_mode() {
        assert!(clamp_child_plan_mode(true, Some(false)));
        assert!(clamp_child_plan_mode(true, None));
        assert!(!clamp_child_plan_mode(false, None));
        assert!(clamp_child_plan_mode(false, Some(true)));
    }

    #[test]
    fn delegation_depth_enforces_hard_cap() {
        assert_eq!(check_delegation_depth(0, 4).unwrap(), 1);
        assert_eq!(check_delegation_depth(3, 4).unwrap(), 4);
        assert!(check_delegation_depth(4, 4).is_err());
    }

    #[test]
    fn branch_name_sanitization_produces_valid_subagent_ref() {
        let b = sanitize_subagent_branch_name("Review Auth & Rate-Limiting Logic!");
        assert!(b.starts_with("subagent/review-auth-rate-limiting-lo-"));
    }

    #[test]
    fn disallowed_tools_enforces_profile_allowlist_and_read_only_guard() {
        let ro_allow = vec!["Read".into(), "Grep".into(), "Glob".into()];
        let denied = compute_disallowed_builtin_tools(&ro_allow, true);
        assert!(denied.iter().any(|t| t == "Bash"));
        assert!(denied.iter().any(|t| t == "Edit"));
        assert!(denied.iter().any(|t| t == "Write"));
        assert!(denied.iter().any(|t| t == "NotebookEdit"));
        assert!(denied.iter().any(|t| t == "ExitPlanMode"));
        assert!(!denied.iter().any(|t| t == "Read"));
        assert!(!denied.iter().any(|t| t == "Grep"));
        assert!(!denied.iter().any(|t| t == "Glob"));

        assert!(tool_matches_disallowed("Bash", &denied));
        assert!(tool_matches_disallowed("exec_command", &denied));
        assert!(tool_matches_disallowed("apply_patch", &denied));
        assert!(!tool_matches_disallowed("Read", &denied));
        assert!(!tool_matches_disallowed(
            "mcp__pigcode-orchestrator__delegate_task",
            &denied
        ));

        // Codex reads files via `exec_command` inside its OS read-only sandbox, so read-only
        // profiles MUST keep `exec_command`/`Bash` unblocked while still denying `apply_patch`/writes.
        let codex_denied = compute_disallowed_builtin_tools_for_agent("codex", &ro_allow, true);
        assert!(!tool_matches_disallowed("Bash", &codex_denied));
        assert!(!tool_matches_disallowed("exec_command", &codex_denied));
        assert!(tool_matches_disallowed("apply_patch", &codex_denied));
        assert!(tool_matches_disallowed("Write", &codex_denied));
        assert!(tool_matches_disallowed("Edit", &codex_denied));

        // When NOT in read-only plan mode, Codex does NOT run inside a read-only OS sandbox,
        // so omitting `Bash` from `allowed_tools` MUST still deny `Bash` / `exec_command`.
        let codex_rw_no_bash = compute_disallowed_builtin_tools_for_agent(
            "codex",
            &["Read".into(), "Edit".into()],
            false,
        );
        assert!(tool_matches_disallowed("Bash", &codex_rw_no_bash));
        assert!(tool_matches_disallowed("exec_command", &codex_rw_no_bash));
        assert!(!tool_matches_disallowed("Edit", &codex_rw_no_bash));
    }
}
