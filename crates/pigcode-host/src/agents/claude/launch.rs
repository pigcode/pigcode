//! Claude Code CLI command construction, managed argument filtering, permission mode mapping,
//! child-only environment injection, MCP config wiring, and `process_tree`-managed spawning
//! (RFC 02 D5 & §5.2).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;

use pigcode_protocol::PermissionMode;
use tokio::process::Command;
use tracing::warn;

use crate::agents::adapter::{AgentError, AgentLaunchConfig, ExecutionPolicySnapshot};
use crate::agents::mcp_bridge::{MCP_SERVER_NAME, McpBridgeEndpoint};
use crate::agents::process_tree::{
    ProcessTreeRegistry, TrackedProcessRecord, capture_process_record, configure_isolated_command,
    resolve_windows_shim_command,
};

/// Environment variable overriding the `claude` CLI binary location when `settings.binaryPath`
/// is not set (RFC 02 §5.2).
pub const ENV_CLAUDE_PATH: &str = "PIGCODE_CLAUDE_PATH";

/// Anthropic API key environment variable injected ONLY when explicitly configured so local
/// `claude auth login` (Pro/Max) credentials are never clobbered.
pub const ENV_ANTHROPIC_API_KEY: &str = "ANTHROPIC_API_KEY";

/// Default setting sources passed to `--setting-sources` (RFC 02 §5.2).
pub const DEFAULT_SETTING_SOURCES: &str = "user,project,local";

/// Permission prompt transport passed to `--permission-prompt-tool` under D5 Route A.
pub const CLAUDE_PERMISSION_PROMPT_TOOL: &str = "stdio";

/// Boolean / zero-argument CLI flags managed exclusively by Pigcode's [`ClaudeAdapter`].
const MANAGED_BOOL_FLAGS: &[&str] = &[
    "-p",
    "--print",
    "--verbose",
    "--include-partial-messages",
    "--forward-subagent-text",
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
    "--fork-session",
    "-c",
    "--continue",
    "--no-session-persistence",
    "--strict-mcp-config",
];

/// Value-taking CLI flags managed exclusively by Pigcode's [`ClaudeAdapter`].
const MANAGED_VALUE_FLAGS: &[&str] = &[
    "--output-format",
    "--input-format",
    "--permission-mode",
    "--permission-prompt-tool",
    "--permission-prompts",
    "--setting-sources",
    "--model",
    "--effort",
    "-r",
    "--resume",
    "--session-id",
    "--mcp-config",
];

/// Result of filtering user-configured `launchArgs` against managed Claude Code CLI flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilteredLaunchArgs {
    /// Safe extra arguments preserved for the child process.
    pub kept: Vec<String>,
    /// Conflicting managed arguments stripped from user input.
    pub stripped: Vec<String>,
}

/// Parameters required to build a Claude Code CLI session launch command line.
#[derive(Debug, Clone)]
pub struct ClaudeLaunchSpec<'a> {
    pub policy: &'a ExecutionPolicySnapshot,
    pub resume_native_session_id: Option<&'a str>,
    pub fork_session: bool,
    pub mcp_endpoint: Option<&'a McpBridgeEndpoint>,
    /// Optional `0o600` ephemeral `--mcp-config <path>` file generated under `<profileDir>/runtime/`.
    /// Takes precedence over inline `mcp_endpoint` JSON so secrets never appear in process argv.
    pub mcp_config_path: Option<&'a Path>,
    /// When `true` alongside `mcp_config_path`, appends `--strict-mcp-config` so disabled external
    /// MCP servers in `~/.claude.json` are not loaded behind Pigcode's back.
    pub strict_mcp_config: bool,
    /// Optional `0o600` ephemeral `--settings <path>` file generated under
    /// `<profileDir>/runtime/claude-settings-*.json` (e.g. disabled Claude-native `skillOverrides`).
    pub settings_path: Option<&'a Path>,
    /// Optional host-supplied `--append-system-prompt` text (merged cleanly with any user-supplied
    /// `--append-system-prompt` flag in `user_launch_args`).
    pub append_system_prompt: Option<&'a str>,
    /// Optional built-in tool names denied via `--disallowedTools <csv>` (used to hard-enforce
    /// `SubagentProfile.allowed_tools` and read-only subagent guardrails).
    pub disallowed_tools: &'a [String],
    pub user_launch_args: &'a [String],
}

/// Maps Pigcode's unified [`ExecutionPolicySnapshot`] onto Claude Code CLI's `--permission-mode`
/// value (RFC 02 D5 & §5.2).
///
/// Always maps `approval-required -> "default"` (officially accepted by both `<2.1.200` and
/// `>=2.1.200` CLI builds) and maps `plan_mode: true -> "plan"`.
#[must_use]
pub const fn map_permission_mode(policy: &ExecutionPolicySnapshot) -> &'static str {
    if policy.plan_mode {
        "plan"
    } else if policy.enforce_host_approval_hooks {
        // P0-3: Any Bot run with Host approval hooks (`Ask`, `Workspace`/`AutoAcceptEdits`,
        // `Auto`, or `FullAccess`) MUST route through `can_use_tool` -> `ApprovalBridge` ->
        // `BotRunApprovalPolicy` so `excluded_folders`, `allowed_roots`, `ESTOP`, and
        // `external_action_policy` cannot be bypassed by CLI `acceptEdits` / `bypassPermissions`.
        "default"
    } else {
        map_non_plan_permission_mode(policy.permission_mode)
    }
}

/// Maps a non-plan [`PermissionMode`] onto Claude Code CLI's permission mode identifier.
#[must_use]
pub const fn map_non_plan_permission_mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ApprovalRequired => "default",
        PermissionMode::AutoAcceptEdits => "acceptEdits",
        PermissionMode::Auto => "auto",
        PermissionMode::FullAccess => "bypassPermissions",
    }
}

/// Parses a Claude Code CLI permission mode string back into Pigcode's [`PermissionMode`].
#[must_use]
pub fn parse_claude_permission_mode(mode: &str) -> Option<PermissionMode> {
    match mode.trim() {
        "default" | "manual" | "dontAsk" => Some(PermissionMode::ApprovalRequired),
        "acceptEdits" => Some(PermissionMode::AutoAcceptEdits),
        "auto" => Some(PermissionMode::Auto),
        "bypassPermissions" => Some(PermissionMode::FullAccess),
        _ => None,
    }
}

/// Filters user-supplied `launchArgs`, stripping any flags (and their attached values) that
/// conflict with flags managed by Pigcode's Claude Code CLI adapter.
#[must_use]
pub fn filter_user_launch_args(args: &[String]) -> FilteredLaunchArgs {
    let mut result = FilteredLaunchArgs::default();
    let mut index = 0usize;

    while index < args.len() {
        let token = &args[index];
        let trimmed = token.trim();

        if trimmed.is_empty() {
            index += 1;
            continue;
        }

        if let Some((flag_part, _)) = trimmed.split_once('=')
            && (is_managed_bool_flag(flag_part) || is_managed_value_flag(flag_part))
        {
            result.stripped.push(token.clone());
            index += 1;
            continue;
        }

        if is_managed_bool_flag(trimmed) {
            result.stripped.push(token.clone());
            index += 1;
            continue;
        }

        if is_managed_value_flag(trimmed) {
            result.stripped.push(token.clone());
            index += 1;

            // `--mcp-config <configs...>` is variadic in Claude CLI, so consume all
            // immediately following non-flag arguments; other managed value flags take one value.
            if trimmed == "--mcp-config" {
                while let Some(next) = args.get(index) {
                    if next.starts_with('-') {
                        break;
                    }
                    result.stripped.push(next.clone());
                    index += 1;
                }
            } else if let Some(next) = args.get(index)
                && !next.starts_with('-')
            {
                result.stripped.push(next.clone());
                index += 1;
            }
            continue;
        }

        result.kept.push(token.clone());
        index += 1;
    }

    result
}

/// Builds the full Claude Code CLI argument list for a bidirectional `stream-json` session
/// following D5 Route A (RFC 02 §5.2).
///
/// Deliberately omits `--permission-prompts host` (default in 2.1.x, absent in 2.0.x) and
/// passes `--permission-prompt-tool stdio` alongside `--permission-mode <mapped>`.
pub fn build_launch_args(spec: &ClaudeLaunchSpec<'_>) -> Result<Vec<String>, AgentError> {
    let mapped_mode = map_permission_mode(spec.policy);

    let mut args = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--include-partial-messages".to_owned(),
        "--forward-subagent-text".to_owned(),
        "--setting-sources".to_owned(),
        DEFAULT_SETTING_SOURCES.to_owned(),
        "--permission-mode".to_owned(),
        mapped_mode.to_owned(),
    ];

    if spec.policy.permission_mode == PermissionMode::FullAccess
        && !spec.policy.enforce_host_approval_hooks
    {
        // Enables `bypassPermissions` both for direct full-access sessions and for
        // `ExitPlanMode` transitions out of plan mode without activating bypass while planning.
        args.push("--allow-dangerously-skip-permissions".to_owned());
    }

    args.push("--permission-prompt-tool".to_owned());
    args.push(CLAUDE_PERMISSION_PROMPT_TOOL.to_owned());

    if let Some(model_id) = spec
        .policy
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("default"))
    {
        args.push("--model".to_owned());
        args.push(model_id.to_owned());
    }

    if let Some(effort) = spec
        .policy
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        args.push("--effort".to_owned());
        args.push(effort.to_owned());
    }

    if let Some(resume_id) = spec
        .resume_native_session_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        args.push("--resume".to_owned());
        args.push(resume_id.to_owned());
        if spec.fork_session {
            args.push("--fork-session".to_owned());
        }
    }

    if let Some(mcp_path) = spec.mcp_config_path {
        args.push("--mcp-config".to_owned());
        args.push(mcp_path.to_string_lossy().into_owned());
        if spec.strict_mcp_config {
            args.push("--strict-mcp-config".to_owned());
        }
    } else if let Some(endpoint) = spec.mcp_endpoint {
        let mcp_payload = endpoint.claude_mcp_config_json(MCP_SERVER_NAME);
        let serialized =
            serde_json::to_string(&mcp_payload).map_err(|err| AgentError::InvalidConfig {
                message: format!("failed to serialize Claude --mcp-config JSON: {err}"),
            })?;
        args.push("--mcp-config".to_owned());
        args.push(serialized);
    }

    if let Some(settings_path) = spec.settings_path {
        args.push("--settings".to_owned());
        args.push(settings_path.to_string_lossy().into_owned());
    }

    let filtered = filter_user_launch_args(spec.user_launch_args);
    if !filtered.stripped.is_empty() {
        warn!(
            stripped = ?filtered.stripped,
            "filtered user launchArgs conflicting with managed Claude Code CLI flags"
        );
    }

    let mut user_append_prompts: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < filtered.kept.len() {
        let tok = filtered.kept[idx].trim();
        if spec.settings_path.is_some() {
            if tok == "--settings" {
                idx += 1;
                if idx < filtered.kept.len() && !filtered.kept[idx].starts_with('-') {
                    idx += 1;
                }
                continue;
            }
            if tok.starts_with("--settings=") {
                idx += 1;
                continue;
            }
        }
        if spec.append_system_prompt.is_some() {
            if tok == "--append-system-prompt" {
                idx += 1;
                if idx < filtered.kept.len() {
                    user_append_prompts.push(filtered.kept[idx].clone());
                    idx += 1;
                }
                continue;
            }
            if let Some(val) = tok.strip_prefix("--append-system-prompt=") {
                user_append_prompts.push(val.to_owned());
                idx += 1;
                continue;
            }
        }
        args.push(filtered.kept[idx].clone());
        idx += 1;
    }

    if let Some(host_prompt) = spec
        .append_system_prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let merged = if user_append_prompts.is_empty() {
            host_prompt.to_owned()
        } else {
            format!("{}\n\n{host_prompt}", user_append_prompts.join("\n\n"))
        };
        args.push("--append-system-prompt".to_owned());
        args.push(merged);
    }

    let disallowed: Vec<&str> = spec
        .disallowed_tools
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !disallowed.is_empty() {
        args.push("--disallowedTools".to_owned());
        args.push(disallowed.join(","));
    }

    Ok(args)
}

/// Builds the minimal bidirectional `stream-json` arguments used to probe `control_request(initialize)`
/// for dynamic model and slash-command discovery.
#[must_use]
pub fn build_initialize_probe_args(config: &AgentLaunchConfig) -> Vec<String> {
    let mut args = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--verbose".to_owned(),
        "--setting-sources".to_owned(),
        DEFAULT_SETTING_SOURCES.to_owned(),
        "--permission-mode".to_owned(),
        "default".to_owned(),
        "--permission-prompt-tool".to_owned(),
        CLAUDE_PERMISSION_PROMPT_TOOL.to_owned(),
    ];
    let filtered = filter_user_launch_args(&config.launch_args);
    args.extend(filtered.kept);
    args
}

/// Computes child-process environment overrides without mutating global process state.
///
/// Injects `ANTHROPIC_API_KEY` ONLY when `config.api_key` is explicitly configured (non-empty),
/// preserving local `claude auth login` (Pro/Max) credentials otherwise.
#[must_use]
pub fn build_claude_env(config: &AgentLaunchConfig) -> BTreeMap<String, String> {
    let mut env = config.env.clone();
    if let Some(api_key) = config
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        env.insert(ENV_ANTHROPIC_API_KEY.to_owned(), api_key.to_owned());
    }
    env
}

/// Constructs an isolated `tokio::process::Command` for executing `claude` (unwrapping Windows
/// `.cmd`/`.bat` shims and isolating POSIX process groups via zero-`unsafe` `process_tree`).
#[must_use]
pub fn build_claude_command(
    binary_path: &Path,
    args: &[String],
    cwd: Option<&Path>,
    config: &AgentLaunchConfig,
) -> Command {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(binary_path, &os_args);

    let mut cmd = Command::new(&resolved.program);
    cmd.args(&resolved.args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    if let Some(effective_path) = config
        .effective_path
        .as_ref()
        .filter(|path| !path.is_empty())
    {
        cmd.env("PATH", effective_path);
    }
    for key in &config.env_remove {
        cmd.env_remove(key);
    }
    for (key, value) in build_claude_env(config) {
        cmd.env(key, value);
    }

    configure_isolated_command(&mut cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Spawned Claude CLI child process coupled with its optional `process_tree` tracking metadata.
pub struct SpawnedClaudeProcess {
    pub child: tokio::process::Child,
    pub pid: Option<u32>,
    pub tracked: Option<TrackedProcessRecord>,
    pub registry: Option<ProcessTreeRegistry>,
}

/// Spawns `claude` with isolated process-tree configuration and registers the child PID in
/// `agent-processes.json` when a [`ProcessTreeRegistry`] or `config.profile_dir` is available.
pub fn spawn_claude_process(
    binary_path: &Path,
    args: &[String],
    cwd: Option<&Path>,
    config: &AgentLaunchConfig,
    shared_registry: Option<&ProcessTreeRegistry>,
    session_id: Option<&str>,
    run_id: Option<&str>,
) -> Result<SpawnedClaudeProcess, AgentError> {
    spawn_claude_process_with_stderr(
        binary_path,
        args,
        cwd,
        config,
        shared_registry,
        session_id,
        run_id,
        Stdio::piped(),
    )
}

/// Same as [`spawn_claude_process`], allowing callers (such as ephemeral `initialize` probes) to
/// configure `stderr` (e.g. `Stdio::null()`) so unread `stderr` pipes can never block the child.
#[allow(clippy::too_many_arguments)]
pub fn spawn_claude_process_with_stderr(
    binary_path: &Path,
    args: &[String],
    cwd: Option<&Path>,
    config: &AgentLaunchConfig,
    shared_registry: Option<&ProcessTreeRegistry>,
    session_id: Option<&str>,
    run_id: Option<&str>,
    stderr: Stdio,
) -> Result<SpawnedClaudeProcess, AgentError> {
    let mut cmd = build_claude_command(binary_path, args, cwd, config);
    cmd.stderr(stderr);
    let child = cmd.spawn().map_err(|err| AgentError::Process {
        message: format!(
            "failed to spawn Claude Code CLI `{}`: {err}",
            binary_path.display()
        ),
    })?;

    let pid = child.id();
    let registry = shared_registry
        .cloned()
        .or_else(|| config.profile_dir.clone().map(ProcessTreeRegistry::new));

    let tracked = pid.and_then(|child_pid| {
        capture_process_record(
            child_pid,
            Some(binary_path.to_string_lossy().into_owned()),
            Some("claude".to_owned()),
            session_id.map(ToOwned::to_owned),
            run_id.map(ToOwned::to_owned),
        )
    });

    if let (Some(reg), Some(record)) = (&registry, &tracked)
        && let Err(err) = reg.register_process(record.clone())
    {
        warn!(
            pid = record.pid,
            error = %err,
            "failed to register Claude Code CLI child process in agent-processes.json"
        );
    }

    Ok(SpawnedClaudeProcess {
        child,
        pid,
        tracked,
        registry,
    })
}

fn is_managed_bool_flag(flag: &str) -> bool {
    MANAGED_BOOL_FLAGS.contains(&flag)
}

fn is_managed_value_flag(flag: &str) -> bool {
    MANAGED_VALUE_FLAGS.contains(&flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_permission_modes_and_plan_mode_compatibly() {
        assert_eq!(
            map_permission_mode(&ExecutionPolicySnapshot::new(
                PermissionMode::ApprovalRequired,
                false
            )),
            "default"
        );
        assert_eq!(
            map_permission_mode(&ExecutionPolicySnapshot::new(
                PermissionMode::AutoAcceptEdits,
                false
            )),
            "acceptEdits"
        );
        assert_eq!(
            map_permission_mode(&ExecutionPolicySnapshot::new(PermissionMode::Auto, false)),
            "auto"
        );
        assert_eq!(
            map_permission_mode(&ExecutionPolicySnapshot::new(
                PermissionMode::FullAccess,
                false
            )),
            "bypassPermissions"
        );
        assert_eq!(
            map_permission_mode(&ExecutionPolicySnapshot::new(
                PermissionMode::FullAccess,
                true
            )),
            "plan"
        );
        assert_eq!(
            parse_claude_permission_mode("default"),
            Some(PermissionMode::ApprovalRequired)
        );
        assert_eq!(
            parse_claude_permission_mode("manual"),
            Some(PermissionMode::ApprovalRequired)
        );
        assert_eq!(
            parse_claude_permission_mode("acceptEdits"),
            Some(PermissionMode::AutoAcceptEdits)
        );
        assert_eq!(
            parse_claude_permission_mode("auto"),
            Some(PermissionMode::Auto)
        );
        assert_eq!(
            parse_claude_permission_mode("bypassPermissions"),
            Some(PermissionMode::FullAccess)
        );
    }

    #[test]
    fn filters_managed_user_launch_args_while_preserving_safe_flags() {
        let user_args: Vec<String> = [
            "-p",
            "--output-format",
            "text",
            "--input-format=text",
            "--permission-mode",
            "bypassPermissions",
            "--permission-prompt-tool",
            "custom",
            "--permission-prompts",
            "none",
            "--dangerously-skip-permissions",
            "--model=haiku",
            "--effort",
            "low",
            "-r",
            "old-sess",
            "--mcp-config",
            "{}",
            "extra.json",
            "--add-dir",
            "/tmp/extra",
            "--max-turns",
            "8",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();

        let filtered = filter_user_launch_args(&user_args);
        assert_eq!(
            filtered.kept,
            vec!["--add-dir", "/tmp/extra", "--max-turns", "8"]
        );
        assert!(filtered.stripped.contains(&"-p".to_owned()));
        assert!(
            filtered
                .stripped
                .contains(&"--permission-prompts".to_owned())
        );
        assert!(filtered.stripped.contains(&"none".to_owned()));
        assert!(filtered.stripped.contains(&"--mcp-config".to_owned()));
        assert!(filtered.stripped.contains(&"extra.json".to_owned()));
    }

    #[test]
    fn builds_launch_args_omitting_permission_prompts_and_default_model() {
        let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false)
            .with_model(Some("default".to_owned()))
            .with_effort(Some("high".to_owned()));
        let args = build_launch_args(&ClaudeLaunchSpec {
            policy: &policy,
            resume_native_session_id: Some("sess-42"),
            fork_session: true,
            mcp_endpoint: None,
            mcp_config_path: None,
            strict_mcp_config: false,
            settings_path: None,
            append_system_prompt: None,
            disallowed_tools: &[],
            user_launch_args: &["--add-dir".to_owned(), "/work".to_owned()],
        })
        .expect("build args");

        assert!(
            args.windows(2)
                .any(|w| w == ["--permission-mode", "default"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--permission-prompt-tool", "stdio"])
        );
        assert!(!args.iter().any(|arg| arg == "--permission-prompts"));
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--allow-dangerously-skip-permissions")
        );
        assert!(!args.iter().any(|arg| arg == "--model"));
        assert!(args.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(args.windows(2).any(|w| w == ["--resume", "sess-42"]));
        assert!(args.iter().any(|arg| arg == "--fork-session"));
        assert!(args.windows(2).any(|w| w == ["--add-dir", "/work"]));
    }

    #[test]
    fn only_injects_anthropic_api_key_when_explicitly_configured() {
        let default_cfg = AgentLaunchConfig::default();
        let env_default = build_claude_env(&default_cfg);
        assert!(!env_default.contains_key(ENV_ANTHROPIC_API_KEY));

        let blank_key_cfg = AgentLaunchConfig {
            api_key: Some("   ".to_owned()),
            ..AgentLaunchConfig::default()
        };
        assert!(!build_claude_env(&blank_key_cfg).contains_key(ENV_ANTHROPIC_API_KEY));

        let explicit_key_cfg = AgentLaunchConfig {
            api_key: Some("  sk-ant-test-123  ".to_owned()),
            ..AgentLaunchConfig::default()
        };
        let env_explicit = build_claude_env(&explicit_key_cfg);
        assert_eq!(
            env_explicit.get(ENV_ANTHROPIC_API_KEY).map(String::as_str),
            Some("sk-ant-test-123")
        );
    }
}
