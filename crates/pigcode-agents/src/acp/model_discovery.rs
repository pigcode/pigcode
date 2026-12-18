//! Fast, cached ACP & CLI model catalog discovery (RFC 06 v3.1).
//!
//! Resolution strategy:
//! 1. **CLI fast-path** (zero session-history pollution):
//!    - `opencode` / `opencode2`: runs `<program> models` (`5s` timeout) supporting both OpenCode
//!      2.x plain `<provider>/<model>` lines (including ` — window ...` annotations) and OpenCode
//!      1.x `--verbose` indented JSON metadata blocks.
//!    - `agy` (Google Antigravity CLI): runs `<program> models` (`8s` timeout) parsing exact
//!      2-column `<model_id>\t<Display Name>` TSV lines.
//! 2. **Generic ACP Session Discovery fallback** (Registry `antigravity-acp` / `agy_acp_server.par`,
//!    `codex-acp`, `claude-acp`, `goose-acp`, `kiro-acp`, OpenCode/Antigravity
//!    fallback if CLI failed, custom ACP):
//!    - Runs inside a fresh RAII temporary working directory with a hard `8s` total timeout (`4s`
//!      for `initialize`), tracked via [`ProcessTreeRegistry`].
//!    - Sends `initialize` -> `session/new` (retrying once with `authenticate` ONLY when `-32000`
//!      and `auth_method_id` is explicitly configured; failing fast otherwise), collects any
//!      in-flight `config_option_update` notifications, extracts models via
//!      [`extract_models_from_session_result`], and cleanly disposes the ephemeral session with
//!      `session/delete` (preferred) or `session/close` before guaranteed process-tree teardown.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pigcode_protocol::{AgentModelOption, ModelEffortOption};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::Instant;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::acp::catalog::ResolvedAcpLaunch;
use crate::acp::connection::{ACP_AUTH_REQUIRED, JSONRPC_METHOD_NOT_FOUND};
use crate::acp::session::{ACP_PROTOCOL_VERSION, parse_initialize_result};
use crate::acp::turn::{
    AcpConfigOption, available_models_supply_family_efforts, collapse_antigravity_models,
    effort_display_label, extract_efforts_from_thought_level_option, extract_metadata_update,
    extract_models_from_session_result, find_model_config_option, find_thought_level_config_option,
    parse_config_options, sort_model_efforts,
};
use crate::process_tree::{
    ProcessTreeRegistry, TrackedProcessRecord, capture_process_record, configure_isolated_command,
    resolve_windows_shim_command, terminate_process_tree,
};
use crate::support::fs::{ensure_private_dir, write_private_file_atomic};

/// Timeout for the `opencode models` CLI fast-path (`5s`).
pub const OPENCODE_CLI_MODELS_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for the `agy models` CLI fast-path (`8s`).
pub const AGY_CLI_MODELS_TIMEOUT: Duration = Duration::from_secs(8);

/// Hard total timeout for generic ACP `initialize` + `session/new` model discovery (`8s`).
pub const ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT: Duration = Duration::from_secs(8);

/// Sub-timeout for the initial `initialize` handshake during generic ACP model discovery (`4s`).
pub const ACP_SESSION_DISCOVERY_INIT_TIMEOUT: Duration = Duration::from_secs(4);

/// Grace period for best-effort `session/delete` or `session/close` cleanup (`500ms`).
const SESSION_DISPOSE_GRACE: Duration = Duration::from_millis(500);

/// Maximum number of models probed via `session/set_config_option` during ephemeral discovery.
const MAX_EFFORT_SWEEP_MODELS: usize = 64;

/// Total wall-clock budget for per-model `session/set_config_option` effort discovery (`2.5s`).
const EFFORT_SWEEP_TOTAL_BUDGET: Duration = Duration::from_millis(2_500);

/// Per-call timeout for a single `session/set_config_option` probe during discovery (`400ms`).
const EFFORT_SWEEP_PER_CALL_TIMEOUT: Duration = Duration::from_millis(400);

/// Minimum remaining discovery budget required to attempt per-model effort sweeping (`1s`).
const EFFORT_SWEEP_MIN_REMAINING_BUDGET: Duration = Duration::from_secs(1);

/// Grace period after dropping `stdin` before escalating to process-tree termination.
const STDIN_EOF_GRACE: Duration = Duration::from_millis(150);

/// Escalation grace between `SIGTERM` and `SIGKILL` during discovery teardown.
const DISCOVERY_TERMINATE_GRACE: Duration = Duration::from_millis(400);

/// Hard cap on stdout bytes read from a CLI `models` fast-path (`2 MiB`).
const MAX_CLI_MODELS_STDOUT_BYTES: usize = 2 * 1024 * 1024;

/// Hard single-line byte cap while reading ACP NDJSON frames (`4 MiB`).
const MAX_ACP_DISCOVERY_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum NDJSON lines read per JSON-RPC request during discovery.
const MAX_ACP_DISCOVERY_LINES: usize = 256;

/// Recognized CLI fast-path flavor matched by executable filename stem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliModelFastPath {
    OpenCode,
    Antigravity,
}

/// Computes a deterministic SHA-256 fingerprint covering the resolved program path, arguments,
/// environment map, auth method, `PATH`, and optional Account Pool fingerprint so model cache
/// entries invalidate automatically whenever launch or account configuration changes.
#[must_use]
pub fn compute_launch_model_fingerprint(
    launch: &ResolvedAcpLaunch,
    account_fingerprint: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(launch.program.to_string_lossy().as_bytes());
    hasher.update([0]);
    for arg in &launch.args {
        hasher.update(arg.as_bytes());
        hasher.update([0]);
    }
    hasher.update([1]);
    for (k, v) in &launch.env {
        hasher.update(k.as_bytes());
        hasher.update(b"=");
        hasher.update(v.as_bytes());
        hasher.update([0]);
    }
    hasher.update([2]);
    if let Some(auth) = &launch.auth_method_id {
        hasher.update(auth.as_bytes());
    }
    hasher.update([3]);
    if let Some(path) = &launch.effective_path {
        hasher.update(path.to_string_lossy().as_bytes());
    }
    hasher.update([4]);
    if let Some(fp) = account_fingerprint {
        hasher.update(fp.as_bytes());
    }
    hasher.update([5]);
    if !launch.env_remove.is_empty() {
        let mut sorted_remove = launch.env_remove.clone();
        sorted_remove.sort();
        sorted_remove.dedup();
        for key in sorted_remove {
            hasher.update(key.as_bytes());
            hasher.update([0]);
        }
    }
    hex::encode(hasher.finalize())
}

/// Classifies an executable path for a fast CLI `<program> models` discovery path by matching its
/// lowercased filename stem (stripping `.exe`, `.cmd`, `.bat`, `.sh`).
#[must_use]
pub fn classify_cli_fast_path(program: &Path) -> Option<CliModelFastPath> {
    let raw = program.to_string_lossy();
    let file_name = raw.rsplit(['/', '\\']).next()?.trim().to_ascii_lowercase();
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".cmd"))
        .or_else(|| file_name.strip_suffix(".bat"))
        .or_else(|| file_name.strip_suffix(".sh"))
        .unwrap_or(&file_name);

    match stem {
        "opencode" | "opencode2" => Some(CliModelFastPath::OpenCode),
        "agy" => Some(CliModelFastPath::Antigravity),
        _ => None,
    }
}

fn isolated_antigravity_gemini_home(launch: &ResolvedAcpLaunch) -> Option<PathBuf> {
    if let Some(val) = launch
        .env
        .get("GEMINI_HOME")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(val));
    }

    let mut iter = launch.args.iter();
    while let Some(arg) = iter.next() {
        let trimmed = arg.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "--gemini-dir" || lower == "--gemini_dir" {
            if let Some(next) = iter
                .next()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(next));
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("--gemini-dir=")
            .or_else(|| trimmed.strip_prefix("--gemini_dir="))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

/// Discovers selectable models for a resolved ACP launch:
/// - `opencode` / `opencode2`: tries disposable ACP session discovery FIRST (capturing pretty
///   display names and exact per-model `thought_level` efforts via bounded `session/set_config_option`
///   probing + `session/delete`), falling back cleanly to `<program> models` CLI if ACP fails or
///   times out.
/// - `agy` (Antigravity CLI): runs `<program> models` CLI fast-path FIRST (collapsing level-suffixed
///   rows into model families with per-model efforts), falling back to ACP session discovery.
/// - All other ACP launches: runs bounded ephemeral ACP `initialize` -> `session/new` -> optional
///   per-model effort sweep -> `session/delete`/`session/close`.
pub async fn discover_acp_models(
    launch: &ResolvedAcpLaunch,
    profile_dir: Option<&Path>,
) -> Vec<AgentModelOption> {
    match classify_cli_fast_path(&launch.program) {
        Some(CliModelFastPath::OpenCode) => {
            let oc_config_dir = launch
                .env
                .get("OPENCODE_CONFIG_DIR")
                .map(std::path::Path::new);
            let mut acp_models = discover_models_via_acp_session(
                launch,
                profile_dir,
                ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
                ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
            )
            .await;
            if !acp_models.is_empty() {
                for m in &mut acp_models {
                    if m.context_window.is_none() {
                        m.context_window =
                            crate::support::model_limits::resolve_catalog_model_context_window(
                                &m.id,
                                Some("opencode"),
                                oc_config_dir,
                            )
                            .and_then(|v| u32::try_from(v).ok());
                    }
                }
                return acp_models;
            }
            debug!(
                program = %launch.program.display(),
                "OpenCode ACP session discovery returned empty; falling back to CLI `models`"
            );
            let mut cli_models = run_cli_models_fast_path(
                launch,
                profile_dir,
                OPENCODE_CLI_MODELS_TIMEOUT,
                "opencode-models",
                parse_opencode_models_output,
            )
            .await;
            for m in &mut cli_models {
                if m.context_window.is_none() {
                    m.context_window =
                        crate::support::model_limits::resolve_catalog_model_context_window(
                            &m.id,
                            Some("opencode"),
                            oc_config_dir,
                        )
                        .and_then(|v| u32::try_from(v).ok());
                }
            }
            cli_models
        }
        Some(CliModelFastPath::Antigravity) => {
            if let Some(gemini_home) = isolated_antigravity_gemini_home(launch) {
                let auth_type = launch
                    .auth_method_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if launch
                            .env
                            .get("GEMINI_API_KEY")
                            .is_some_and(|v| !v.trim().is_empty())
                        {
                            "gemini-api-key"
                        } else if launch
                            .env
                            .get("GOOGLE_API_KEY")
                            .is_some_and(|v| !v.trim().is_empty())
                        {
                            "agent-platform"
                        } else {
                            "oauth-personal"
                        }
                    });
                if auth_type.eq_ignore_ascii_case("oauth-personal")
                    || auth_type.eq_ignore_ascii_case("oauth-business")
                {
                    let token_path = gemini_home
                        .join("antigravity-acp")
                        .join("antigravity-oauth-token");
                    let Ok(token_bytes) = fs::read(&token_path) else {
                        // CRITICAL: never fall back to global OS keychain when an isolated
                        // Antigravity OAuth instance (`oauth-personal` or `oauth-business`) has
                        // not yet logged in!
                        return Vec::new();
                    };
                    if token_bytes.is_empty() {
                        return Vec::new();
                    }

                    // For `oauth-personal`, run `agy models` inside an isolated RAII temp HOME
                    // carrying ONLY this instance's token (0o600 on Unix, auto-deleted on drop)
                    // with `GEMINI_HOME=<temp>/.gemini` + `SSH_CONNECTION` forcing file storage
                    // instead of either the original `GEMINI_HOME` or the global OS keychain!
                    if auth_type.eq_ignore_ascii_case("oauth-personal")
                        && let Ok(temp_home) = TempDiscoveryDir::create()
                    {
                        let temp_gemini_dir = temp_home.path().join(".gemini");
                        let cli_token_dir = temp_gemini_dir.join("antigravity-cli");
                        let cli_token_path = cli_token_dir.join("antigravity-oauth-token");
                        if ensure_private_dir(&cli_token_dir).is_ok()
                            && write_private_file_atomic(&cli_token_path, &token_bytes).is_ok()
                        {
                            let mut cli_launch = launch.clone();
                            let temp_home_str = temp_home.path().to_string_lossy().into_owned();
                            let temp_gemini_str = temp_gemini_dir.to_string_lossy().into_owned();
                            cli_launch
                                .env
                                .insert("HOME".to_owned(), temp_home_str.clone());
                            cli_launch
                                .env
                                .insert("USERPROFILE".to_owned(), temp_home_str);
                            cli_launch
                                .env
                                .insert("GEMINI_HOME".to_owned(), temp_gemini_str);
                            cli_launch.env.insert(
                                "SSH_CONNECTION".to_owned(),
                                "127.0.0.1 0 127.0.0.1 0".to_owned(),
                            );
                            cli_launch
                                .env
                                .insert("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned());
                            cli_launch.env.insert(
                                "AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(),
                                "1".to_owned(),
                            );
                            let cli_models = run_cli_models_fast_path(
                                &cli_launch,
                                profile_dir,
                                AGY_CLI_MODELS_TIMEOUT,
                                "agy-models",
                                parse_agy_models_output,
                            )
                            .await;
                            if !cli_models.is_empty() {
                                return cli_models;
                            }
                        }
                    }

                    return discover_models_via_acp_session(
                        launch,
                        profile_dir,
                        ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
                        ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
                    )
                    .await;
                }

                // Isolated `gemini-api-key` or `agent-platform`: discover models directly over the
                // isolated ACP session (never probing global keychain via `agy models`).
                return discover_models_via_acp_session(
                    launch,
                    profile_dir,
                    ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
                    ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
                )
                .await;
            }

            let cli_models = run_cli_models_fast_path(
                launch,
                profile_dir,
                AGY_CLI_MODELS_TIMEOUT,
                "agy-models",
                parse_agy_models_output,
            )
            .await;
            if !cli_models.is_empty() {
                return cli_models;
            }
            debug!(
                program = %launch.program.display(),
                "agy CLI models fast-path returned empty; falling back to generic ACP session discovery"
            );
            discover_models_via_acp_session(
                launch,
                profile_dir,
                ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
                ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
            )
            .await
        }
        None => {
            discover_models_via_acp_session(
                launch,
                profile_dir,
                ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
                ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
            )
            .await
        }
    }
}

/// Parses `opencode models` output supporting BOTH:
/// - OpenCode 2.x plain `<provider>/<model>` lines (including MiMo ` — window ...` suffixes)
/// - OpenCode 1.x `--verbose` indented JSON `{ "name": ..., "limit": { "context": ... }, "variants": ... }` blocks
///
/// Deduplicates by model `id` while preserving output order.
#[must_use]
pub fn parse_opencode_models_output(raw: &str) -> Vec<AgentModelOption> {
    let lines: Vec<&str> = raw.lines().collect();
    let mut models: Vec<AgentModelOption> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut i = 0usize;

    while i < lines.len() {
        let cleaned = strip_ansi_escapes(lines[i]);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Skip standalone JSON blocks that don't follow a model header line.
        if trimmed.starts_with('{') {
            i = skip_json_block(&lines, i);
            continue;
        }

        let Some((model_id, annotation_ctx)) = parse_opencode_model_header(trimmed) else {
            i += 1;
            continue;
        };

        let mut display_name = model_id.clone();
        let mut context_window = annotation_ctx;
        let mut efforts: Vec<ModelEffortOption> = Vec::new();

        // Look ahead for an optional OpenCode 1.x `--verbose` JSON metadata block.
        let mut next_idx = i + 1;
        while next_idx < lines.len() && strip_ansi_escapes(lines[next_idx]).trim().is_empty() {
            next_idx += 1;
        }
        if next_idx < lines.len() && strip_ansi_escapes(lines[next_idx]).trim().starts_with('{') {
            let (json_text, after_block) = collect_json_block(&lines, next_idx);
            if let Ok(meta) = serde_json::from_str::<Value>(&json_text) {
                if let Some(name) = meta
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    display_name = name.to_owned();
                }
                if let Some(ctx) = extract_opencode_context_window(&meta) {
                    context_window = Some(ctx);
                }
                efforts = extract_opencode_variants(&meta);
            }
            i = after_block;
        } else {
            i += 1;
        }

        if seen.insert(model_id.clone()) {
            models.push(AgentModelOption {
                id: model_id,
                display_name,
                context_window,
                efforts,
                default_effort: None,
            });
        }
    }

    models
}

/// Parses `agy models` output matching exact 2-column `<model_id>\t<Display Name>` TSV lines
/// (ignoring non-TSV status banners such as `Fetching available models...`), deduplicating by
/// `id` and collapsing `<family>-<level>` / `<family>:<level>` rows into clean model families
/// with ordered per-model `efforts` and `default_effort`.
#[must_use]
pub fn parse_agy_models_output(raw: &str) -> Vec<AgentModelOption> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();

    for raw_line in raw.lines() {
        let cleaned = strip_ansi_escapes(raw_line);
        let line = cleaned.trim_end_matches('\r');
        if !line.contains('\t') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 2 {
            continue;
        }
        let id = parts[0].trim();
        let display_name = parts[1].trim();
        if id.is_empty() || display_name.is_empty() {
            continue;
        }
        // Ignore possible TSV column headers (`ID\tName` / `Model ID\tDisplay Name`).
        if (id.eq_ignore_ascii_case("id") || id.eq_ignore_ascii_case("model id"))
            && (display_name.eq_ignore_ascii_case("name")
                || display_name.eq_ignore_ascii_case("display name"))
        {
            continue;
        }
        if seen.insert(id.to_owned()) {
            models.push(AgentModelOption {
                id: id.to_owned(),
                display_name: display_name.to_owned(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            });
        }
    }

    collapse_antigravity_models(models)
}

/// Runs `<launch.program> models` with Windows shim unwrapping, isolated process groups,
/// `ProcessTreeRegistry` cleanup, and bounded stdout capture.
async fn run_cli_models_fast_path<F>(
    launch: &ResolvedAcpLaunch,
    profile_dir: Option<&Path>,
    timeout: Duration,
    label: &str,
    parser: F,
) -> Vec<AgentModelOption>
where
    F: Fn(&str) -> Vec<AgentModelOption>,
{
    let raw_args = [OsString::from("models")];
    let shim = resolve_windows_shim_command(&launch.program, &raw_args);

    let mut cmd = Command::new(&shim.program);
    cmd.args(&shim.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    configure_isolated_command(&mut cmd);
    if let Some(ref eff_path) = launch.effective_path
        && !eff_path.is_empty()
    {
        cmd.env("PATH", eff_path);
    }
    for k in &launch.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            debug!(
                program = %launch.program.display(),
                error = %err,
                "failed to spawn CLI models fast-path"
            );
            return Vec::new();
        }
    };

    let process_registry = profile_dir.map(ProcessTreeRegistry::new);
    let tracked = child.id().and_then(|pid| {
        capture_process_record(
            pid,
            Some(launch.program.to_string_lossy().into_owned()),
            Some(label.to_owned()),
            Some(format!("acp_models_{}", Uuid::new_v4().simple())),
            None,
        )
    });
    if let (Some(reg), Some(rec)) = (&process_registry, &tracked)
        && let Err(err) = reg.register_process(rec.clone())
    {
        warn!(
            pid = rec.pid,
            error = %err,
            "failed registering CLI model discovery child"
        );
    }

    let Some(stdout) = child.stdout.take() else {
        cleanup_discovery_process(&mut child, &tracked, &process_registry, false).await;
        return Vec::new();
    };

    let read_fut = async {
        let mut buf = Vec::new();
        let mut limited = stdout.take((MAX_CLI_MODELS_STDOUT_BYTES + 1) as u64);
        let read_res = limited.read_to_end(&mut buf).await;
        let status_res = child.wait().await;
        (read_res, status_res, buf)
    };

    let result = match tokio::time::timeout(timeout, read_fut).await {
        Ok((Ok(_), Ok(status), buf)) if status.success() => {
            let text = String::from_utf8_lossy(&buf);
            parser(&text)
        }
        Ok((Ok(_), Ok(status), _)) => {
            debug!(
                program = %launch.program.display(),
                code = ?status.code(),
                "CLI models fast-path exited non-zero"
            );
            Vec::new()
        }
        Ok((read_res, status_res, _)) => {
            debug!(
                program = %launch.program.display(),
                ?read_res,
                ?status_res,
                "CLI models fast-path I/O error"
            );
            Vec::new()
        }
        Err(_) => {
            debug!(
                program = %launch.program.display(),
                timeout_ms = timeout.as_millis(),
                "CLI models fast-path timed out"
            );
            cleanup_discovery_process(&mut child, &tracked, &process_registry, false).await;
            return Vec::new();
        }
    };

    if let (Some(reg), Some(rec)) = (&process_registry, &tracked)
        && let Err(err) = reg.unregister_process(rec.pid, rec.start_time_secs)
    {
        debug!(
            pid = rec.pid,
            error = %err,
            "failed unregistering CLI model discovery child"
        );
    }

    result
}

/// Runs a bounded ephemeral ACP `initialize` -> `session/new` -> `session/delete`/`session/close`
/// handshake inside a fresh temporary directory to discover live models advertised via
/// `configOptions` (`category == "model"` or `id == "model"`) or `models.availableModels`.
pub async fn discover_models_via_acp_session(
    launch: &ResolvedAcpLaunch,
    profile_dir: Option<&Path>,
    total_timeout: Duration,
    init_timeout: Duration,
) -> Vec<AgentModelOption> {
    let Ok(temp_dir) = TempDiscoveryDir::create() else {
        return Vec::new();
    };

    let raw_args: Vec<OsString> = launch.args.iter().map(OsString::from).collect();
    let shim = resolve_windows_shim_command(&launch.program, &raw_args);

    let mut cmd = Command::new(&shim.program);
    cmd.args(&shim.args)
        .current_dir(temp_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    configure_isolated_command(&mut cmd);
    if let Some(ref eff_path) = launch.effective_path
        && !eff_path.is_empty()
    {
        cmd.env("PATH", eff_path);
    }
    for k in &launch.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &launch.env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            debug!(
                program = %launch.program.display(),
                error = %err,
                "failed to spawn ACP process for model discovery"
            );
            return Vec::new();
        }
    };

    let process_registry = profile_dir.map(ProcessTreeRegistry::new);
    let tracked = child.id().and_then(|pid| {
        capture_process_record(
            pid,
            Some(launch.program.to_string_lossy().into_owned()),
            Some("acp-model-discovery".to_owned()),
            Some(format!("acp_discover_{}", Uuid::new_v4().simple())),
            None,
        )
    });
    if let (Some(reg), Some(rec)) = (&process_registry, &tracked)
        && let Err(err) = reg.register_process(rec.clone())
    {
        warn!(
            pid = rec.pid,
            error = %err,
            "failed registering ACP model discovery child"
        );
    }

    let Some(mut stdin) = child.stdin.take() else {
        cleanup_discovery_process(&mut child, &tracked, &process_registry, false).await;
        return Vec::new();
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        cleanup_discovery_process(&mut child, &tracked, &process_registry, false).await;
        return Vec::new();
    };

    let deadline = Instant::now() + total_timeout;
    let cwd_str = temp_dir.path().to_string_lossy().into_owned();
    let configured_auth_method_id = launch
        .auth_method_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let handshake_res = async {
        let mut reader = BufReader::new(stdout);
        let mut streamed_config_options: Vec<AcpConfigOption> = Vec::new();

        // Step 1: `initialize` (bounded by min(init_timeout, remaining)).
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {
                        "readTextFile": false,
                        "writeTextFile": false
                    },
                    "terminal": false
                },
                "clientInfo": {
                    "name": "pigcode-host",
                    "title": "Pigcode Host",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        write_ndjson_frame(&mut stdin, &init_req).await?;

        let init_budget = remaining_budget(deadline).min(init_timeout);
        if init_budget.is_zero() {
            return Err("ACP model discovery timed out before initialize".to_owned());
        }
        let init_val = match tokio::time::timeout(
            init_budget,
            read_rpc_response(&mut reader, 1, &mut streamed_config_options),
        )
        .await
        {
            Ok(Ok(RpcOutcome::Result(v))) => v,
            Ok(Ok(RpcOutcome::Error { code, message })) => {
                return Err(format!("ACP initialize error ({code}): {message}"));
            }
            Ok(Err(err)) => return Err(err),
            Err(_) => return Err("ACP initialize timed out during model discovery".to_owned()),
        };

        let init_info = parse_initialize_result(&init_val);

        // Step 2: `session/new` (retrying once with `authenticate` ONLY if -32000 and an explicit
        // `auth_method_id` is configured; failing fast otherwise so unauthenticated CLIs never stall).
        let session_new_params = json!({
            "cwd": cwd_str,
            "mcpServers": []
        });
        let session_res = match send_session_new_and_wait(
            &mut stdin,
            &mut reader,
            2,
            &session_new_params,
            deadline,
            &mut streamed_config_options,
        )
        .await?
        {
            RpcOutcome::Result(val) => val,
            RpcOutcome::Error { code, message } if code == ACP_AUTH_REQUIRED => {
                let Some(auth_id) = configured_auth_method_id.as_deref() else {
                    debug!(
                        program = %launch.program.display(),
                        message = %message,
                        "ACP session/new requires authentication (-32000) and no auth_method_id is configured; failing fast"
                    );
                    return Ok(Vec::new());
                };
                // Verify configured auth method exists if server advertised explicit authMethods.
                if !init_info.auth_methods.is_empty()
                    && !init_info.auth_methods.iter().any(|m| m.id == auth_id)
                {
                    return Ok(Vec::new());
                }

                let auth_req = json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "authenticate",
                    "params": { "methodId": auth_id }
                });
                write_ndjson_frame(&mut stdin, &auth_req).await?;
                let auth_budget = remaining_budget(deadline);
                if auth_budget.is_zero() {
                    return Ok(Vec::new());
                }
                match tokio::time::timeout(
                    auth_budget,
                    read_rpc_response(&mut reader, 3, &mut streamed_config_options),
                )
                .await
                {
                    Ok(Ok(RpcOutcome::Result(_))) => {}
                    _ => return Ok(Vec::new()),
                }

                match send_session_new_and_wait(
                    &mut stdin,
                    &mut reader,
                    4,
                    &session_new_params,
                    deadline,
                    &mut streamed_config_options,
                )
                .await?
                {
                    RpcOutcome::Result(val) => val,
                    RpcOutcome::Error { .. } => return Ok(Vec::new()),
                }
            }
            RpcOutcome::Error { code, message } => {
                debug!(
                    program = %launch.program.display(),
                    code,
                    message = %message,
                    "ACP session/new returned error during model discovery"
                );
                return Ok(Vec::new());
            }
        };

        let mut config_options = session_res
            .get("configOptions")
            .map(parse_config_options)
            .unwrap_or_default();
        if config_options.is_empty() && !streamed_config_options.is_empty() {
            config_options = streamed_config_options.clone();
        }
        let mut discovered = dedup_models(extract_models_from_session_result(
            &session_res,
            &config_options,
        ));

        let session_id = session_res
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        // Step 2b: Optional bounded per-model `session/set_config_option` sweep to discover exact
        // per-model `thought_level` / `effort` choices (e.g. OpenCode v2 `opencode acp`) when:
        // - `configOptions` advertises a `model` selector with >1 models
        // - `models.availableModels` did NOT already supply family efforts (e.g. Antigravity)
        // - `configOptions` choices did NOT already collapse from gateway `:<level>` entries
        // - remaining wall-clock budget > 1s (reserving grace for `session/delete`/`session/close`).
        let mut next_req_id: u64 = 10;
        if let Some(ref sid) = session_id
            && let Some(model_opt) = find_model_config_option(&config_options)
            && discovered.len() > 1
            && !available_models_supply_family_efforts(&session_res)
            && !(discovered.iter().any(|m| !m.efforts.is_empty())
                && model_opt.options.len() > discovered.len())
            && remaining_budget(deadline) > EFFORT_SWEEP_MIN_REMAINING_BUDGET
        {
            let model_config_id = model_opt.id.clone();
            let initial_active = model_opt
                .current_value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);
            let dispose_reserve = deadline
                .checked_sub(SESSION_DISPOSE_GRACE)
                .unwrap_or(deadline);
            let sweep_deadline = (Instant::now() + EFFORT_SWEEP_TOTAL_BUDGET).min(dispose_reserve);
            let mut probed = 0usize;
            let mut consecutive_errors = 0usize;

            for model in &mut discovered {
                if probed >= MAX_EFFORT_SWEEP_MODELS {
                    break;
                }
                if initial_active.as_deref() == Some(model.id.to_ascii_lowercase().as_str()) {
                    continue;
                }
                let call_budget =
                    remaining_budget(sweep_deadline).min(EFFORT_SWEEP_PER_CALL_TIMEOUT);
                if call_budget.is_zero() {
                    break;
                }

                let req_id = next_req_id;
                next_req_id = next_req_id.saturating_add(1);
                probed += 1;
                streamed_config_options.clear();

                let set_req = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "session/set_config_option",
                    "params": {
                        "sessionId": sid,
                        "configId": model_config_id,
                        "value": model.id,
                    }
                });
                if write_ndjson_frame(&mut stdin, &set_req).await.is_err() {
                    break;
                }

                match tokio::time::timeout(
                    call_budget,
                    read_rpc_response(&mut reader, req_id, &mut streamed_config_options),
                )
                .await
                {
                    Ok(Ok(RpcOutcome::Result(res))) => {
                        consecutive_errors = 0;
                        let mut updated_opts = res
                            .get("configOptions")
                            .map(parse_config_options)
                            .unwrap_or_default();
                        if updated_opts.is_empty() && !streamed_config_options.is_empty() {
                            updated_opts = streamed_config_options.clone();
                        }
                        if updated_opts.is_empty() {
                            // Server does not report updated configOptions on model switch.
                            break;
                        }
                        if let Some(thought_opt) = find_thought_level_config_option(&updated_opts) {
                            let (efforts, default_effort) =
                                extract_efforts_from_thought_level_option(thought_opt);
                            model.efforts = efforts;
                            model.default_effort = default_effort;
                        } else {
                            model.efforts.clear();
                            model.default_effort = None;
                        }
                    }
                    Ok(Ok(RpcOutcome::Error { code, .. })) if code == JSONRPC_METHOD_NOT_FOUND => {
                        break;
                    }
                    Ok(Ok(RpcOutcome::Error { .. })) => {
                        consecutive_errors += 1;
                        if consecutive_errors >= 3 {
                            break;
                        }
                    }
                    Ok(Err(_)) | Err(_) => {
                        break;
                    }
                }
            }
        }

        // Step 3: Cleanly dispose the ephemeral session via `session/delete` (preferred) or
        // `session/close` when advertised by `initialize`.
        if let Some(ref sid) = session_id {
            let dispose_method = if init_info.capabilities.delete_session {
                Some("session/delete")
            } else if init_info.capabilities.close_session {
                Some("session/close")
            } else {
                None
            };
            if let Some(method) = dispose_method {
                let dispose_req_id = next_req_id;
                let dispose_req = json!({
                    "jsonrpc": "2.0",
                    "id": dispose_req_id,
                    "method": method,
                    "params": { "sessionId": sid }
                });
                if write_ndjson_frame(&mut stdin, &dispose_req).await.is_ok() {
                    let wait_budget = remaining_budget(deadline).min(SESSION_DISPOSE_GRACE);
                    if !wait_budget.is_zero() {
                        let _dispose_reply = tokio::time::timeout(
                            wait_budget,
                            read_rpc_response(
                                &mut reader,
                                dispose_req_id,
                                &mut streamed_config_options,
                            ),
                        )
                        .await;
                    }
                }
            }
        }

        Ok::<Vec<AgentModelOption>, String>(discovered)
    }
    .await;

    drop(stdin);
    let allow_graceful_exit = handshake_res.is_ok();
    cleanup_discovery_process(&mut child, &tracked, &process_registry, allow_graceful_exit).await;

    match handshake_res {
        Ok(models) => models,
        Err(reason) => {
            debug!(
                program = %launch.program.display(),
                reason = %reason,
                "generic ACP session model discovery did not yield models"
            );
            Vec::new()
        }
    }
}

enum RpcOutcome {
    Result(Value),
    Error { code: i64, message: String },
}

async fn send_session_new_and_wait<R: AsyncBufRead + Unpin>(
    stdin: &mut tokio::process::ChildStdin,
    reader: &mut R,
    req_id: u64,
    params: &Value,
    deadline: Instant,
    streamed_config_options: &mut Vec<AcpConfigOption>,
) -> Result<RpcOutcome, String> {
    let req = json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/new",
        "params": params
    });
    write_ndjson_frame(stdin, &req).await?;

    let budget = remaining_budget(deadline);
    if budget.is_zero() {
        return Err("ACP model discovery timed out before session/new".to_owned());
    }
    match tokio::time::timeout(
        budget,
        read_rpc_response(reader, req_id, streamed_config_options),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err("ACP session/new timed out during model discovery".to_owned()),
    }
}

async fn write_ndjson_frame(
    stdin: &mut tokio::process::ChildStdin,
    payload: &Value,
) -> Result<(), String> {
    let mut frame = serde_json::to_vec(payload)
        .map_err(|err| format!("failed to serialize ACP request: {err}"))?;
    frame.push(b'\n');
    stdin
        .write_all(&frame)
        .await
        .map_err(|err| format!("failed writing ACP request: {err}"))?;
    stdin
        .flush()
        .await
        .map_err(|err| format!("failed flushing ACP request: {err}"))?;
    Ok(())
}

async fn read_rpc_response<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_id: u64,
    streamed_config_options: &mut Vec<AcpConfigOption>,
) -> Result<RpcOutcome, String> {
    let mut buf = Vec::new();
    for _ in 0..MAX_ACP_DISCOVERY_LINES {
        buf.clear();
        let n = read_bounded_line(reader, &mut buf, MAX_ACP_DISCOVERY_LINE_BYTES)
            .await
            .map_err(|err| format!("failed reading ACP stdout: {err}"))?;
        if n == 0 {
            return Err("ACP process closed stdout before replying".to_owned());
        }
        let Ok(text) = std::str::from_utf8(&buf) else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        // Capture out-of-band `session/update` notifications carrying `config_option_update`.
        if msg.get("id").is_none() {
            if msg.get("method").and_then(Value::as_str) == Some("session/update")
                && let Some(params) = msg.get("params")
            {
                let norm = extract_metadata_update(params);
                if let Some(opts) = norm.config_options
                    && !opts.is_empty()
                {
                    *streamed_config_options = opts;
                }
            }
            continue;
        }

        let matches_id = msg.get("id").and_then(Value::as_u64) == Some(expected_id)
            || msg
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|s| s == expected_id.to_string());
        if !matches_id {
            continue;
        }

        if let Some(err_obj) = msg.get("error").filter(|v| !v.is_null()) {
            let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ACP error")
                .to_owned();
            return Ok(RpcOutcome::Error { code, message });
        }

        return Ok(RpcOutcome::Result(
            msg.get("result").cloned().unwrap_or(Value::Null),
        ));
    }

    Err(format!(
        "exceeded {MAX_ACP_DISCOVERY_LINES} stdout lines waiting for ACP response id={expected_id}"
    ))
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total.saturating_add(take) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("ACP discovery stdout line exceeded {max_bytes} bytes"),
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let len = available.len();
        if total.saturating_add(len) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ACP discovery stdout line exceeded {max_bytes} bytes"),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}

fn remaining_budget(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

async fn cleanup_discovery_process(
    child: &mut tokio::process::Child,
    tracked: &Option<TrackedProcessRecord>,
    registry: &Option<ProcessTreeRegistry>,
    allow_graceful_exit: bool,
) {
    let exited_cleanly = if allow_graceful_exit {
        tokio::time::timeout(STDIN_EOF_GRACE, child.wait())
            .await
            .is_ok_and(|res| res.is_ok())
    } else {
        false
    };

    if !exited_cleanly {
        if let Some(rec) = tracked {
            let _term = terminate_process_tree(
                rec.pid,
                rec.start_time_secs,
                rec.pgid,
                DISCOVERY_TERMINATE_GRACE,
            )
            .await;
        }
        let _kill = child.start_kill();
        let _wait = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
    }

    if let (Some(reg), Some(rec)) = (registry, tracked)
        && let Err(err) = reg.unregister_process(rec.pid, rec.start_time_secs)
    {
        debug!(
            pid = rec.pid,
            error = %err,
            "failed unregistering ACP discovery process"
        );
    }
}

struct TempDiscoveryDir {
    path: PathBuf,
}

impl TempDiscoveryDir {
    fn create() -> io::Result<Self> {
        let path =
            std::env::temp_dir().join(format!("pigcode-acp-discover-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDiscoveryDir {
    fn drop(&mut self) {
        let _removed = fs::remove_dir_all(&self.path);
    }
}

fn dedup_models(models: Vec<AgentModelOption>) -> Vec<AgentModelOption> {
    let mut out = Vec::with_capacity(models.len());
    let mut seen = HashSet::new();
    for m in models {
        if seen.insert(m.id.clone()) {
            out.push(m);
        }
    }
    out
}

fn parse_opencode_model_header(trimmed: &str) -> Option<(String, Option<u32>)> {
    // Strip optional MiMo / annotation suffix (` — window 128k`, ` -- ...`, or trailing info).
    let (head, suffix) = if let Some((h, s)) = trimmed.split_once(" — ") {
        (h.trim(), Some(s.trim()))
    } else if let Some((h, s)) = trimmed.split_once(" -- ") {
        (h.trim(), Some(s.trim()))
    } else if let Some((h, s)) = trimmed.split_once('\t') {
        (h.trim(), Some(s.trim()))
    } else if let Some((h, s)) = trimmed.split_once(char::is_whitespace) {
        (h.trim(), Some(s.trim()))
    } else {
        (trimmed, None)
    };

    if !is_valid_opencode_model_id(head) {
        return None;
    }

    let ctx = suffix.and_then(parse_window_hint);
    Some((head.to_owned(), ctx))
}

fn is_valid_opencode_model_id(token: &str) -> bool {
    if token.is_empty()
        || token.starts_with('/')
        || token.starts_with("./")
        || token.starts_with("../")
        || token.starts_with("~/")
        || token.starts_with("http://")
        || token.starts_with("https://")
        || token.contains("://")
    {
        return false;
    }
    let Some((provider, model)) = token.split_once('/') else {
        return false;
    };
    if provider.is_empty() || model.is_empty() {
        return false;
    }
    if !provider
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    // Disallow prose punctuation at the start/end of model segment.
    if model.chars().any(char::is_whitespace)
        || model.starts_with('/')
        || model.ends_with('/')
        || model.ends_with(',')
        || model.ends_with(';')
    {
        return false;
    }
    model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/' | b'@'))
}

fn parse_window_hint(suffix: &str) -> Option<u32> {
    let lower = suffix.to_ascii_lowercase();
    let after_window = lower.split("window").nth(1)?.trim();
    let token = after_window
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .next()
        .filter(|s| !s.is_empty())?;
    if let Some(num_str) = token.strip_suffix('k') {
        let n: f64 = num_str.parse().ok()?;
        let val = (n * 1_000.0).round();
        return (val > 0.0 && val <= f64::from(u32::MAX)).then_some(val as u32);
    }
    if let Some(num_str) = token.strip_suffix('m') {
        let n: f64 = num_str.parse().ok()?;
        let val = (n * 1_000_000.0).round();
        return (val > 0.0 && val <= f64::from(u32::MAX)).then_some(val as u32);
    }
    token.parse::<u32>().ok().filter(|&v| v > 0)
}

fn extract_opencode_context_window(meta: &Value) -> Option<u32> {
    meta.get("limit")
        .and_then(|l| l.get("context"))
        .or_else(|| meta.get("contextWindow"))
        .or_else(|| meta.get("context_window"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
}

fn extract_opencode_variants(meta: &Value) -> Vec<ModelEffortOption> {
    let Some(variants) = meta.get("variants").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut efforts = Vec::with_capacity(variants.len());
    for key in variants.keys() {
        let trimmed = key.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            continue;
        }
        efforts.push(ModelEffortOption {
            value: trimmed.to_owned(),
            label: effort_display_label(trimmed),
        });
    }
    sort_model_efforts(&mut efforts);
    efforts
}

fn collect_json_block(lines: &[&str], start: usize) -> (String, usize) {
    let mut out = String::new();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut idx = start;

    while idx < lines.len() {
        let cleaned = strip_ansi_escapes(lines[idx]);
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&cleaned);
        for ch in cleaned.chars() {
            if in_string {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
            } else {
                match ch {
                    '"' => in_string = true,
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
            }
        }
        idx += 1;
        if depth <= 0 {
            break;
        }
    }

    (out, idx)
}

fn skip_json_block(lines: &[&str], start: usize) -> usize {
    collect_json_block(lines, start).1
}

fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                let _ = chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::collections::BTreeMap;

    #[test]
    fn parse_opencode_models_supports_v2_plain_mimo_suffix_and_v1_verbose_json() {
        let output = r#"
anthropic/claude-sonnet-4-5
openai/gpt-5.3-codex
xiaomi/mimo-v2-flash — window 128k
anthropic/claude-sonnet-4-5
opencode/big-pickle
{
  "id": "big-pickle",
  "providerID": "opencode",
  "name": "Big Pickle",
  "limit": {
    "context": 200000,
    "output": 16384
  },
  "variants": {
    "default": {},
    "max": { "reasoning": "max" },
    "low": { "reasoning": "low" },
    "xhigh": { "reasoning": "xhigh" },
    "fast": { "reasoning": false }
  }
}
Warning: skipping deprecated provider https://example.com/api
/usr/local/bin/opencode
"#;
        let models = parse_opencode_models_output(output);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "anthropic/claude-sonnet-4-5",
                "openai/gpt-5.3-codex",
                "xiaomi/mimo-v2-flash",
                "opencode/big-pickle",
            ]
        );
        assert_eq!(models[2].context_window, Some(128_000));
        assert_eq!(models[3].display_name, "Big Pickle");
        assert_eq!(models[3].context_window, Some(200_000));
        assert_eq!(
            models[3]
                .efforts
                .iter()
                .map(|e| (e.value.as_str(), e.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("low", "Low"),
                ("xhigh", "Extra High"),
                ("max", "Max"),
                ("fast", "Fast"),
            ]
        );
    }

    #[test]
    fn parse_agy_models_collapses_20_lines_into_8_families_with_exact_efforts() {
        let output = "\x1b[2mFetching available models...\x1b[0m\n\
ID\tName\n\
gemini-4-neon-high\tGemini 4 Neon (High)\n\
gemini-4-neon-xhigh\tGemini 4 Neon (Extra High)\n\
gemini-4-neon-medium\tGemini 4 Neon (Medium)\n\
gemini-4-neon-low\tGemini 4 Neon (Low)\n\
gemini-4-carbon-medium\tGemini 4 Carbon (Medium)\n\
gemini-4-carbon-high\tGemini 4 Carbon (High)\n\
gemini-4-carbon-low\tGemini 4 Carbon (Low)\n\
gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\n\
gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)\n\
gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)\n\
gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n\
gemini-pro-orchestrator-neon\tGemini Pro Orchestrator Neon\n\
gemini-pro-orchestrator\tGemini Pro Orchestrator\n\
gemini-pro-orchestrator-argon\tGemini Pro Orchestrator Argon\n\
claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)\n\
claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
claude-sonnet-5-5-high\tClaude Sonnet 5.5 (High)\n\
claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n\
claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n\
not-a-tsv-line\n\
too\tmany\tcolumns\n";

        let models = parse_agy_models_output(output);
        assert_eq!(models.len(), 8);

        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gemini-4-neon",
                "gemini-4-carbon",
                "gemini-4-hydrogen",
                "gemini-pro-orchestrator-neon",
                "gemini-pro-orchestrator",
                "gemini-pro-orchestrator-argon",
                "claude-opus-5-5",
                "claude-sonnet-5-5",
            ]
        );

        fn effort_vals(m: &AgentModelOption) -> Vec<&str> {
            m.efforts.iter().map(|e| e.value.as_str()).collect()
        }

        assert_eq!(models[0].display_name, "Gemini 4 Neon");
        assert_eq!(
            effort_vals(&models[0]),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(models[0].efforts[3].label, "Extra High");
        assert_eq!(models[0].default_effort.as_deref(), Some("high"));

        assert_eq!(models[1].display_name, "Gemini 4 Carbon");
        assert_eq!(effort_vals(&models[1]), vec!["low", "medium", "high"]);
        assert_eq!(models[1].default_effort.as_deref(), Some("medium"));

        assert_eq!(models[2].display_name, "Gemini 4 Hydrogen");
        assert_eq!(
            effort_vals(&models[2]),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(models[2].default_effort.as_deref(), Some("high"));

        // Standalone orchestrator models keep zero efforts and no default_effort.
        for orch in &models[3..6] {
            assert!(orch.efforts.is_empty());
            assert_eq!(orch.default_effort, None);
        }

        assert_eq!(models[6].display_name, "Claude Opus 5.5");
        assert_eq!(effort_vals(&models[6]), vec!["low", "medium", "high"]);
        assert_eq!(models[6].default_effort.as_deref(), Some("high"));

        assert_eq!(models[7].display_name, "Claude Sonnet 5.5");
        assert_eq!(effort_vals(&models[7]), vec!["low", "medium", "high"]);
        assert_eq!(models[7].default_effort.as_deref(), Some("high"));

        // Edge cases: single-level `qwen-max` stays standalone; bare + `-level` does not collapse;
        // bare + `:level` DOES collapse into a single family entry.
        let edge_raw = vec![
            AgentModelOption {
                id: "qwen-max".into(),
                display_name: "Qwen Max".into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "alpha".into(),
                display_name: "Alpha".into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "alpha-low".into(),
                display_name: "Alpha (Low)".into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "alpha-high".into(),
                display_name: "Alpha (High)".into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "beta".into(),
                display_name: "Beta".into(),
                context_window: Some(128_000),
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "beta:high".into(),
                display_name: "Beta:high".into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            },
            AgentModelOption {
                id: "beta:low".into(),
                display_name: "Beta:low".into(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            },
        ];
        let collapsed = collapse_antigravity_models(edge_raw);
        let edge_ids: Vec<&str> = collapsed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            edge_ids,
            vec!["qwen-max", "alpha", "alpha-low", "alpha-high", "beta"]
        );
        assert!(collapsed[0].efforts.is_empty());
        assert_eq!(effort_vals(&collapsed[4]), vec!["low", "high"]);
        assert_eq!(collapsed[4].context_window, Some(128_000));
        assert_eq!(collapsed[4].default_effort, None);
    }

    #[test]
    fn extract_models_from_session_result_merges_config_options_available_models_and_thought_level()
    {
        let session_result = json!({
            "sessionId": "sess-agy-1",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "currentValue": "gemini-4-neon",
                    "options": [
                        { "value": "gemini-4-neon", "name": "Gemini 4 Neon" },
                        { "value": "claude-opus-5-5", "name": "Claude Opus 5.5" },
                        { "value": "gemini-pro-orchestrator", "name": "Gemini Pro Orchestrator" }
                    ]
                },
                {
                    "id": "thought_level",
                    "name": "Thinking Depth",
                    "category": "thought_level",
                    "currentValue": "xhigh",
                    "options": [
                        { "value": "default", "name": "Default" },
                        { "value": "low", "name": "Low" },
                        { "value": "medium", "name": "Medium" },
                        { "value": "high", "name": "High" },
                        { "value": "xhigh", "name": "Extra High" }
                    ]
                }
            ],
            "models": {
                "currentModelId": "gemini-4-neon",
                "availableModels": [
                    { "modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)", "contextWindow": 1000000 },
                    { "modelId": "gemini-4-neon-low", "name": "Gemini 4 Neon (Low)" },
                    { "modelId": "claude-opus-5-5-high", "name": "Claude Opus 5.5 (High)", "contextWindow": 200000 },
                    { "modelId": "claude-opus-5-5-medium", "name": "Claude Opus 5.5 (Medium)" },
                    { "modelId": "claude-opus-5-5-low", "name": "Claude Opus 5.5 (Low)" },
                    { "modelId": "gemini-pro-orchestrator", "name": "Gemini Pro Orchestrator" }
                ]
            }
        });
        let config_options = parse_config_options(&session_result["configOptions"]);
        let models = extract_models_from_session_result(&session_result, &config_options);

        assert_eq!(models.len(), 3);
        // Live `thought_level` (4 levels, excluding "default", default_effort = "xhigh") takes
        // precedence over the 2-level subset in `availableModels` for the active model!
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert_eq!(
            models[0]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(models[0].default_effort.as_deref(), Some("xhigh"));

        // Non-active family derives its exact per-model efforts from `availableModels`.
        assert_eq!(models[1].id, "claude-opus-5-5");
        assert_eq!(models[1].context_window, Some(200_000));
        assert_eq!(
            models[1]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high"]
        );
        assert_eq!(models[1].default_effort.as_deref(), Some("high"));

        // Standalone model has empty efforts.
        assert_eq!(models[2].id, "gemini-pro-orchestrator");
        assert!(models[2].efforts.is_empty());

        // Legacy `availableModels`-only response (no `configOptions[model]`) also collapses cleanly.
        let legacy_only = json!({
            "models": {
                "availableModels": [
                    { "modelId": "gpt-5:high", "name": "GPT-5:high" },
                    { "modelId": "gpt-5:low", "name": "GPT-5:low" },
                    { "modelId": "haiku", "name": "Haiku" }
                ]
            }
        });
        let legacy_models = extract_models_from_session_result(&legacy_only, &[]);
        assert_eq!(legacy_models.len(), 2);
        assert_eq!(legacy_models[0].id, "gpt-5");
        assert_eq!(legacy_models[0].display_name, "GPT-5");
        assert_eq!(
            legacy_models[0]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "high"]
        );
        assert_eq!(legacy_models[1].id, "haiku");
        assert!(legacy_models[1].efforts.is_empty());
    }

    #[test]
    fn classify_cli_fast_path_matches_stems_and_skips_registry_par() {
        assert_eq!(
            classify_cli_fast_path(Path::new("/opt/homebrew/bin/opencode")),
            Some(CliModelFastPath::OpenCode)
        );
        assert_eq!(
            classify_cli_fast_path(Path::new(r"C:\Tools\opencode2.cmd")),
            Some(CliModelFastPath::OpenCode)
        );
        assert_eq!(
            classify_cli_fast_path(Path::new("/usr/local/bin/agy")),
            Some(CliModelFastPath::Antigravity)
        );
        assert_eq!(
            classify_cli_fast_path(Path::new("agy.exe")),
            Some(CliModelFastPath::Antigravity)
        );
        assert_eq!(
            classify_cli_fast_path(Path::new("/tmp/agy_acp_server.par")),
            None
        );
        assert_eq!(
            classify_cli_fast_path(Path::new("/usr/bin/codex-acp")),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn generic_acp_session_discovery_covers_config_options_available_models_dispose_and_auth_fail_fast()
     {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().expect("tempdir");
        let log_file = dir.path().join("acp-calls.log");
        let mock_acp = dir.path().join("mock-acp-discover.py");
        fs::write(
            &mock_acp,
            r#"#!/usr/bin/env python3
import json
import os
import sys

mode = os.environ.get("DISCOVER_MODE", "config_delete")
log_path = os.environ.get("DISCOVER_LOG", "")

def record(method):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(method + "\n")

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method", "")
    record(method)

    if method == "initialize":
        session_caps = {"delete": {}} if mode == "config_delete" else {"close": {}}
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "mock-discover", "version": "1.0.0"},
                "agentCapabilities": {"sessionCapabilities": session_caps},
                "authMethods": [{"id": "oauth", "name": "OAuth"}],
            },
        }
    elif method == "session/new":
        if mode == "auth_required":
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32000, "message": "Authentication required"},
            }
        elif mode == "config_delete":
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessionId": "sess-del-1",
                    "configOptions": [
                        {
                            "id": "model",
                            "name": "Model",
                            "category": "model",
                            "currentValue": "ag-pro",
                            "options": [
                                {"value": "ag-pro", "name": "Antigravity Pro"},
                                {"value": "ag-flash", "name": "Antigravity Flash"},
                            ],
                        }
                    ],
                },
            }
        else:
            resp = {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "sessionId": "sess-close-1",
                    "models": {
                        "availableModels": [
                            {"modelId": "legacy-m1", "name": "Legacy M1", "contextWindow": 128000},
                            {"modelId": "legacy-m2", "name": "Legacy M2"},
                        ]
                    },
                },
            }
    elif method in ("session/delete", "session/close"):
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {}}
    else:
        resp = {"jsonrpc": "2.0", "id": req_id, "result": {}}

    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();
        fs::set_permissions(&mock_acp, fs::Permissions::from_mode(0o755)).unwrap();

        let make_launch = |mode: &str| {
            let mut env = BTreeMap::new();
            env.insert("DISCOVER_MODE".to_owned(), mode.to_owned());
            env.insert(
                "DISCOVER_LOG".to_owned(),
                log_file.to_string_lossy().into_owned(),
            );
            ResolvedAcpLaunch {
                preset_id: None,
                display_name: "Mock Discover".to_owned(),
                program: mock_acp.clone(),
                args: Vec::new(),
                env,
                env_remove: Vec::new(),
                effective_path: None,
                auth_method_id: None,
                live_only_override: None,
                mcp_stdio_fallback: None,
                extra_mcp_servers: Vec::new(),
                static_models: Vec::new(),
                static_commands: Vec::new(),
            }
        };

        // 1. configOptions + session/delete disposal
        let models_cfg = discover_models_via_acp_session(
            &make_launch("config_delete"),
            Some(dir.path()),
            ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
            ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
        )
        .await;
        assert_eq!(models_cfg.len(), 2);
        assert_eq!(models_cfg[0].id, "ag-pro");
        assert_eq!(models_cfg[0].display_name, "Antigravity Pro");
        let calls_1 = fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            calls_1.contains("session/delete"),
            "expected session/delete: {calls_1}"
        );

        // 2. availableModels + session/close disposal
        fs::write(&log_file, "").unwrap();
        let models_legacy = discover_models_via_acp_session(
            &make_launch("available_close"),
            Some(dir.path()),
            ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
            ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
        )
        .await;
        assert_eq!(models_legacy.len(), 2);
        assert_eq!(models_legacy[0].id, "legacy-m1");
        assert_eq!(models_legacy[0].context_window, Some(128_000));
        let calls_2 = fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            calls_2.contains("session/close"),
            "expected session/close: {calls_2}"
        );

        // 3. -32000 AuthRequired fails fast without authenticate when auth_method_id is unset
        fs::write(&log_file, "").unwrap();
        let started = Instant::now();
        let models_unauth = discover_models_via_acp_session(
            &make_launch("auth_required"),
            Some(dir.path()),
            ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
            ACP_SESSION_DISCOVERY_INIT_TIMEOUT,
        )
        .await;
        assert!(models_unauth.is_empty());
        assert!(started.elapsed() < Duration::from_secs(2));
        let calls_3 = fs::read_to_string(&log_file).unwrap_or_default();
        assert!(!calls_3.contains("authenticate"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_adapter_list_models_caches_positive_negative_and_invalidates_on_fp_or_explicit_clear()
     {
        use std::os::unix::fs::PermissionsExt;

        use crate::acp::AcpAdapter;
        use crate::adapter::{AgentAdapter, AgentLaunchConfig};

        let dir = tempfile::TempDir::new().expect("tempdir");
        let count_file = dir.path().join("invocations.log");
        let mock_opencode = dir.path().join("opencode");
        fs::write(
            &mock_opencode,
            format!(
                r#"#!/bin/sh
echo "call" >> "{}"
if [ "$1" = "models" ]; then
  if [ "$MOCK_EMPTY" = "1" ]; then
    exit 1
  fi
  echo "anthropic/claude-sonnet-4-5"
  echo "opencode/big-pickle"
  exit 0
fi
exit 1
"#,
                count_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&mock_opencode, fs::Permissions::from_mode(0o755)).unwrap();

        let adapter = AcpAdapter::new();
        let mut cfg = AgentLaunchConfig {
            instance_id: Some("opencode-acp".to_owned()),
            binary_path: Some(mock_opencode.clone()),
            launch_args: vec!["acp".to_owned()],
            profile_dir: Some(dir.path().to_path_buf()),
            ..AgentLaunchConfig::default()
        };

        // 1. Positive discovery (OpenCode tries ACP first, falls back to `models` CLI) + cache hit.
        let first = adapter.list_models(&cfg).await.expect("first list_models");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].id, "anthropic/claude-sonnet-4-5");
        let calls_after_first = fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(calls_after_first >= 1);
        let second = adapter.list_models(&cfg).await.expect("cached list_models");
        assert_eq!(second, first);
        let calls_after_second = fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(
            calls_after_second, calls_after_first,
            "second call should hit positive TTL cache without respawning"
        );

        // 2. Explicit invalidation forces a fresh discovery.
        adapter.invalidate_model_cache(Some(&cfg));
        let _third = adapter
            .list_models(&cfg)
            .await
            .expect("re-probed list_models");
        let calls_after_third = fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(
            calls_after_third > calls_after_second,
            "invalidate_model_cache must trigger re-probe"
        );

        // 3. Changing env/account fingerprint automatically misses cache and caches negative result.
        fs::write(&count_file, "").unwrap();
        cfg.env.insert("MOCK_EMPTY".to_owned(), "1".to_owned());
        let neg_1 = adapter.list_models(&cfg).await.expect("negative probe 1");
        assert!(neg_1.is_empty());
        let calls_after_neg_1 = fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(calls_after_neg_1 >= 1);

        let neg_2 = adapter
            .list_models(&cfg)
            .await
            .expect("negative cached hit");
        assert!(neg_2.is_empty());
        let calls_after_neg_2 = fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(
            calls_after_neg_2, calls_after_neg_1,
            "second call after empty failure must hit 60s negative cache without respawning"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_populated_model_cache_invalidates_on_account_fingerprint_or_env_change() {
        use std::os::unix::fs::PermissionsExt;

        use crate::acp::AcpAdapter;
        use crate::adapter::{
            AgentAdapter, AgentLaunchConfig, CreateSessionRequest, ExecutionPolicySnapshot,
        };
        use pigcode_protocol::PermissionMode;

        let dir = tempfile::TempDir::new().expect("tempdir");
        let calls_log = dir.path().join("calls.log");
        let mock_acp = dir.path().join("mock-acp-acct.py");
        fs::write(
            &mock_acp,
            format!(
                r#"#!/usr/bin/env python3
import json
import os
import sys

with open("{}", "a", encoding="utf-8") as fh:
    fh.write("spawn:" + os.environ.get("ACCOUNT_TIER", "a") + "\n")

tier = os.environ.get("ACCOUNT_TIER", "a")

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "mock-acct", "version": "1.0.0"}},
                "agentCapabilities": {{"sessionCapabilities": {{"close": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        model_id = "model-acct-a" if tier == "a" else "model-acct-b"
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "sess-" + tier,
                "configOptions": [
                    {{
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "currentValue": model_id,
                        "options": [{{"value": model_id, "name": model_id}}],
                    }}
                ],
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
                calls_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&mock_acp, fs::Permissions::from_mode(0o755)).unwrap();

        let adapter = AcpAdapter::new();
        let mut cfg_a = AgentLaunchConfig {
            instance_id: Some("acct-acp".to_owned()),
            binary_path: Some(mock_acp.clone()),
            profile_dir: Some(dir.path().to_path_buf()),
            account_fingerprint: Some("fp-account-a".to_owned()),
            ..AgentLaunchConfig::default()
        };
        cfg_a.env.insert("ACCOUNT_TIER".to_owned(), "a".to_owned());

        // 1. Live session populates `metadata_cache` tagged with `cfg_a`'s fingerprint.
        let handle = adapter
            .create_session(CreateSessionRequest {
                thread_id: pigcode_protocol::ThreadId("th-acct-cache".to_owned()),
                host_session_id: "hs-1".to_owned(),
                cwd: dir.path().to_path_buf(),
                resume_native_session_id: None,
                fork_session: false,
                policy: ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false),
                launch_config: cfg_a.clone(),
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
            })
            .await
            .expect("create_session");

        // Same config hits session-populated cache (still only 1 spawn).
        let models_a = adapter.list_models(&cfg_a).await.expect("list_models a");
        assert_eq!(models_a.len(), 1);
        assert_eq!(models_a[0].id, "model-acct-a");
        assert_eq!(
            fs::read_to_string(&calls_log)
                .unwrap_or_default()
                .lines()
                .count(),
            1,
            "same account_fingerprint must hit live-session-populated cache"
        );

        // 2. Switching `account_fingerprint` / `env` MUST invalidate the session-populated cache
        //    immediately and discover the new account's models!
        let mut cfg_b = cfg_a.clone();
        cfg_b.account_fingerprint = Some("fp-account-b".to_owned());
        cfg_b.env.insert("ACCOUNT_TIER".to_owned(), "b".to_owned());
        let models_b = adapter.list_models(&cfg_b).await.expect("list_models b");
        assert_eq!(models_b.len(), 1);
        assert_eq!(
            models_b[0].id, "model-acct-b",
            "changing account_fingerprint/env must bypass stale live-session model cache"
        );

        adapter.dispose(&handle.session_id).await.expect("dispose");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn opencode_acp_session_discovery_sweeps_per_model_efforts_and_deletes_session() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().expect("tempdir");
        let calls_log = dir.path().join("opencode-sweep.log");
        let mock_opencode = dir.path().join("opencode");
        fs::write(
            &mock_opencode,
            format!(
                r#"#!/usr/bin/env python3
import json
import sys

log_path = r"{}"
if len(sys.argv) > 1 and sys.argv[1] == "models":
    print("fallback/should-not-be-used")
    sys.exit(0)

MODEL_OPTS = [
    {{"value": "opencode/big-pickle", "name": "Big Pickle"}},
    {{"value": "deepseek/deepseek-v4-pro", "name": "DeepSeek V4 Pro"}},
    {{"value": "flint/flint-40b-free", "name": "Flint 40B Free"}},
]

EFFORTS_BY_MODEL = {{
    "opencode/big-pickle": None,
    "deepseek/deepseek-v4-pro": ("high", ["default", "none", "low", "high", "max"]),
    "flint/flint-40b-free": ("medium", ["low", "medium", "high", "xhigh", "max"]),
}}

def build_config_options(current_model):
    opts = [
        {{
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": current_model,
            "options": MODEL_OPTS,
        }}
    ]
    eff = EFFORTS_BY_MODEL.get(current_model)
    if eff is not None:
        cur_eff, levels = eff
        opts.append({{
            "id": "effort",
            "name": "Reasoning Effort",
            "category": "thought_level",
            "currentValue": cur_eff,
            "options": [{{"value": v, "name": v}} for v in levels],
        }})
    return opts

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method", "")
    params = msg.get("params") or {{}}
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(f"{{method}}:{{params.get('configId', '')}}={{params.get('value', '')}}\n")

    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "opencode", "version": "2.4.1"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "oc-ephemeral-1",
                "configOptions": build_config_options("opencode/big-pickle"),
            }},
        }}
    elif method == "session/set_config_option":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "configOptions": build_config_options(params.get("value", "")),
            }},
        }}
    elif method == "session/delete":
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}

    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
                calls_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&mock_opencode, fs::Permissions::from_mode(0o755)).unwrap();

        let launch = ResolvedAcpLaunch {
            preset_id: Some("opencode-acp".to_owned()),
            display_name: "OpenCode".to_owned(),
            program: mock_opencode,
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            effective_path: None,
            auth_method_id: None,
            live_only_override: None,
            mcp_stdio_fallback: None,
            extra_mcp_servers: Vec::new(),
            static_models: Vec::new(),
            static_commands: Vec::new(),
        };

        let models = discover_acp_models(&launch, Some(dir.path())).await;
        assert_eq!(models.len(), 3);

        assert_eq!(models[0].id, "opencode/big-pickle");
        assert_eq!(models[0].display_name, "Big Pickle");
        assert!(models[0].efforts.is_empty());

        assert_eq!(models[1].id, "deepseek/deepseek-v4-pro");
        assert_eq!(models[1].display_name, "DeepSeek V4 Pro");
        assert_eq!(
            models[1]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            vec!["none", "low", "high", "max"]
        );
        assert_eq!(models[1].default_effort.as_deref(), Some("high"));

        assert_eq!(models[2].id, "flint/flint-40b-free");
        assert_eq!(models[2].display_name, "Flint 40B Free");
        assert_eq!(
            models[2]
                .efforts
                .iter()
                .map(|e| (e.value.as_str(), e.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
                ("xhigh", "Extra High"),
                ("max", "Max"),
            ]
        );
        assert_eq!(models[2].default_effort.as_deref(), Some("medium"));

        let calls = fs::read_to_string(&calls_log).unwrap_or_default();
        assert!(
            calls.contains("session/set_config_option:model=deepseek/deepseek-v4-pro"),
            "expected set_config_option sweep for deepseek: {calls}"
        );
        assert!(
            calls.contains("session/set_config_option:model=flint/flint-40b-free"),
            "expected set_config_option sweep for flint: {calls}"
        );
        assert!(
            !calls.contains("session/set_config_option:model=opencode/big-pickle"),
            "initial active model from session/new does not need redundant re-probing: {calls}"
        );
        assert!(
            calls.contains("session/delete"),
            "expected ephemeral OpenCode session cleanup via session/delete: {calls}"
        );
    }
}
