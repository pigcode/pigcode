//! Claude Code CLI binary discovery, `--version` probe, and `claude auth status` JSON probe
//! with bounded 5-second timeouts (RFC 02 §5.2).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tracing::debug;

use crate::agents::adapter::{
    AgentAuthStatus, AgentDetection, AgentLaunchConfig, normalize_cli_version,
};
use crate::agents::claude::launch::{ENV_CLAUDE_PATH, build_claude_command, build_claude_env};
use crate::agents::process_tree::{capture_process_record, terminate_process_tree};
use crate::config::{build_augmented_path, default_extra_path_dirs};

/// Default timeout for `claude --version` and `claude auth status` probes (RFC 02 §5.2).
pub const DEFAULT_DETECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum bytes read from probe `stdout`/`stderr` streams to prevent unbounded memory growth.
const MAX_PROBE_OUTPUT_BYTES: usize = 256 * 1024;

/// Grace period when terminating a timed-out probe subprocess.
const PROBE_TERMINATE_GRACE: Duration = Duration::from_millis(500);

/// Binary discovery outcome distinguishing between found paths and explicit misconfiguration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryResolution {
    Found(PathBuf),
    NotFound { reason: String },
}

/// Resolves the `claude` CLI binary according to RFC 02 §5.2 precedence:
/// `settings.binaryPath` > `PIGCODE_CLAUDE_PATH` > augmented `PATH` and common directories.
#[must_use]
pub fn resolve_claude_binary(config: &AgentLaunchConfig) -> BinaryResolution {
    let env_override = config
        .env
        .get(ENV_CLAUDE_PATH)
        .map(OsString::from)
        .or_else(|| std::env::var_os(ENV_CLAUDE_PATH));
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let base_path = config
        .effective_path
        .clone()
        .or_else(|| std::env::var_os("PATH"));

    resolve_claude_binary_with(
        config.binary_path.as_deref(),
        env_override.as_deref(),
        base_path.as_deref(),
        home_dir.as_deref(),
    )
}

/// Deterministic, side-effect-free binary resolution helper accepting explicit inputs.
#[must_use]
pub fn resolve_claude_binary_with(
    settings_binary_path: Option<&Path>,
    env_claude_path: Option<&OsStr>,
    base_path: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> BinaryResolution {
    let search_path = build_claude_search_path(base_path, home_dir);

    // 1. Explicit `settings.binaryPath` takes top priority and never silently falls back.
    if let Some(configured) = settings_binary_path.filter(|p| !p.as_os_str().is_empty()) {
        if let Some(found) = resolve_explicit_candidate(configured, &search_path) {
            return BinaryResolution::Found(found);
        }
        return BinaryResolution::NotFound {
            reason: format!(
                "configured Claude Code CLI binaryPath `{}` does not exist or is not executable",
                configured.display()
            ),
        };
    }

    // 2. Explicit `PIGCODE_CLAUDE_PATH` override.
    if let Some(raw_env) = env_claude_path
        && let Some(trimmed) = trim_non_empty_os_str(raw_env)
    {
        let env_path = PathBuf::from(&trimmed);
        if let Some(found) = resolve_explicit_candidate(&env_path, &search_path) {
            return BinaryResolution::Found(found);
        }
        return BinaryResolution::NotFound {
            reason: format!(
                "{ENV_CLAUDE_PATH} path `{}` does not exist or is not executable",
                env_path.display()
            ),
        };
    }

    // 3. Search augmented `PATH` + common Claude installation locations.
    if let Some(found) = search_binary_in_path("claude", &search_path) {
        return BinaryResolution::Found(found);
    }

    BinaryResolution::NotFound {
        reason: "Claude Code CLI (`claude`) was not found in PATH or common user directories"
            .to_owned(),
    }
}

/// Probes Claude Code CLI availability, version (`claude --version`), and authentication status
/// (`claude auth status`) with a bounded per-command timeout (`5s` default).
pub async fn detect_claude(config: &AgentLaunchConfig, timeout: Duration) -> AgentDetection {
    let binary_path = match resolve_claude_binary(config) {
        BinaryResolution::Found(path) => path,
        BinaryResolution::NotFound { reason } => {
            return AgentDetection {
                available: false,
                version: None,
                binary_path: None,
                auth: None,
                reason: Some(reason),
            };
        }
    };

    let version_args = vec!["--version".to_owned()];
    let auth_args = vec!["auth".to_owned(), "status".to_owned()];
    let (version_res, auth_res) = tokio::join!(
        run_probe_command(&binary_path, &version_args, config, timeout),
        run_probe_command(&binary_path, &auth_args, config, timeout)
    );

    let version_probe = match version_res {
        Ok(output) => output,
        Err(reason) => {
            return AgentDetection {
                available: false,
                version: None,
                binary_path: Some(binary_path),
                auth: None,
                reason: Some(reason),
            };
        }
    };

    if !version_probe.success {
        let detail = first_non_empty_line(&version_probe.stderr)
            .or_else(|| first_non_empty_line(&version_probe.stdout))
            .unwrap_or("non-zero exit status");
        return AgentDetection {
            available: false,
            version: None,
            binary_path: Some(binary_path),
            auth: None,
            reason: Some(format!("`claude --version` failed: {detail}")),
        };
    }

    let version = parse_version_output(&version_probe.stdout)
        .or_else(|| parse_version_output(&version_probe.stderr));

    let (auth, auth_note) = match auth_res {
        Ok(output) => {
            // Note: `claude auth status` may exit non-zero when `loggedIn: false` while still
            // writing valid JSON to stdout; always attempt JSON parsing first.
            if let Some(parsed) = parse_auth_status_json(&output.stdout)
                .or_else(|| parse_auth_status_json(&output.stderr))
            {
                if !parsed.logged_in
                    && let Some(env_auth) = explicit_env_auth_status(config)
                {
                    (Some(env_auth), None)
                } else {
                    (Some(parsed), None)
                }
            } else if let Some(env_auth) = explicit_env_auth_status(config) {
                (Some(env_auth), None)
            } else if !output.success {
                let detail = first_non_empty_line(&output.stderr)
                    .or_else(|| first_non_empty_line(&output.stdout))
                    .unwrap_or("auth status unavailable");
                (None, Some(format!("`claude auth status`: {detail}")))
            } else {
                (None, None)
            }
        }
        Err(err_reason) => {
            debug!(
                binary = %binary_path.display(),
                error = %err_reason,
                "claude auth status probe failed; keeping CLI marked available"
            );
            let fallback_auth = explicit_env_auth_status(config);
            (fallback_auth, Some(err_reason))
        }
    };

    AgentDetection {
        available: true,
        version,
        binary_path: Some(binary_path),
        auth,
        reason: auth_note,
    }
}

/// Parses the JSON output of `claude auth status` (`loggedIn`, `authMethod`,
/// `subscriptionType`, `email`) while accepting both `camelCase` and `snake_case` keys.
#[must_use]
pub fn parse_auth_status_json(raw: &str) -> Option<AgentAuthStatus> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(parsed) = serde_json::from_str::<RawAuthStatus>(trimmed) {
        return Some(parsed.into_status());
    }

    // Tolerate leading diagnostic lines by scanning for an embedded JSON object.
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<RawAuthStatus>(&trimmed[start..=end])
        .ok()
        .map(RawAuthStatus::into_status)
}

/// Extracts the normalized version token from `claude --version` output.
#[must_use]
pub fn parse_version_output(raw: &str) -> Option<String> {
    normalize_cli_version(raw)
}

#[derive(Debug, Deserialize)]
struct RawAuthStatus {
    #[serde(alias = "loggedIn")]
    logged_in: bool,
    #[serde(default, alias = "authMethod")]
    auth_method: Option<String>,
    #[serde(default, alias = "subscriptionType")]
    subscription_type: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

impl RawAuthStatus {
    fn into_status(self) -> AgentAuthStatus {
        AgentAuthStatus {
            logged_in: self.logged_in,
            auth_method: normalize_optional_str(self.auth_method),
            subscription_type: normalize_optional_str(self.subscription_type),
            email: normalize_optional_str(self.email),
        }
    }
}

struct ProbeCommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

async fn run_probe_command(
    binary_path: &Path,
    args: &[String],
    config: &AgentLaunchConfig,
    timeout: Duration,
) -> Result<ProbeCommandOutput, String> {
    let mut cmd = build_claude_command(binary_path, args, None, config);
    cmd.stdin(Stdio::null());

    let mut child = cmd.spawn().map_err(|err| {
        format!(
            "failed to execute `{}` {}: {err}",
            binary_path.display(),
            args.join(" ")
        )
    })?;

    let child_pid = child.id();
    let tracked = child_pid.and_then(|pid| {
        capture_process_record(
            pid,
            Some(binary_path.to_string_lossy().into_owned()),
            Some("claude".to_owned()),
            None,
            None,
        )
    });

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move { read_bounded_stream(stdout_pipe).await });
    let stderr_task = tokio::spawn(async move { read_bounded_stream(stderr_pipe).await });

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => {
            stdout_task.abort();
            stderr_task.abort();
            return Err(format!("failed waiting on Claude probe process: {err}"));
        }
        Err(_) => {
            stdout_task.abort();
            stderr_task.abort();
            if let Some(record) = tracked
                && let Err(err) = terminate_process_tree(
                    record.pid,
                    record.start_time_secs,
                    record.pgid,
                    PROBE_TERMINATE_GRACE,
                )
                .await
            {
                debug!(
                    pid = record.pid,
                    error = %err,
                    "failed terminating timed-out Claude probe process tree"
                );
            }
            if let Err(err) = child.start_kill() {
                debug!(error = %err, "start_kill on timed-out Claude probe returned error");
            }
            if tokio::time::timeout(Duration::from_millis(500), child.wait())
                .await
                .is_err()
            {
                debug!("timed out waiting for killed Claude probe process to exit");
            }
            return Err(format!(
                "`claude {}` timed out after {}ms",
                args.join(" "),
                timeout.as_millis()
            ));
        }
    };

    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();

    Ok(ProbeCommandOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

async fn read_bounded_stream<R>(pipe: Option<R>) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(reader) = pipe else {
        return String::new();
    };
    let mut limited = reader.take(MAX_PROBE_OUTPUT_BYTES as u64);
    let mut buf = Vec::new();
    if let Err(err) = limited.read_to_end(&mut buf).await {
        debug!(error = %err, "failed reading Claude probe output stream");
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn build_claude_search_path(base_path: Option<&OsStr>, home_dir: Option<&Path>) -> OsString {
    let mut extra = default_extra_path_dirs(home_dir);
    if let Some(home) = home_dir {
        extra.push(home.join(".claude").join("local").join("bin"));
        extra.push(home.join(".claude").join("local"));
        extra.push(home.join(".npm-global").join("bin"));
    }
    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            extra.push(local_app_data.join("Programs").join("claude"));
        }
        if let Some(app_data) = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            extra.push(app_data.join("npm"));
        }
    }
    build_augmented_path(base_path, &extra)
}

fn resolve_explicit_candidate(candidate: &Path, search_path: &OsStr) -> Option<PathBuf> {
    let has_separator = candidate.components().count() > 1 || candidate.is_absolute();
    if has_separator {
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = candidate.with_extension(ext);
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
        return None;
    }

    if is_executable_file(candidate) {
        return Some(candidate.to_path_buf());
    }

    candidate
        .to_str()
        .and_then(|name| search_binary_in_path(name, search_path))
}

fn search_binary_in_path(name: &str, search_path: &OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(search_path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        #[cfg(windows)]
        {
            let candidates = [
                dir.join(format!("{name}.exe")),
                dir.join(format!("{name}.cmd")),
                dir.join(format!("{name}.bat")),
                dir.join(name),
            ];
            for path in candidates {
                if is_executable_file(&path) {
                    return Some(path);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let path = dir.join(name);
            if is_executable_file(&path) {
                return Some(path);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn trim_non_empty_os_str(raw: &OsStr) -> Option<OsString> {
    match raw.to_str() {
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(OsString::from(trimmed))
            }
        }
        None if !raw.is_empty() => Some(raw.to_os_string()),
        None => None,
    }
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

fn normalize_optional_str(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn explicit_env_auth_status(config: &AgentLaunchConfig) -> Option<AgentAuthStatus> {
    let env = build_claude_env(config);
    let has_api_key = env
        .get("ANTHROPIC_API_KEY")
        .is_some_and(|v| !v.trim().is_empty());
    let has_auth_token = env
        .get("ANTHROPIC_AUTH_TOKEN")
        .is_some_and(|v| !v.trim().is_empty());
    if !has_api_key && !has_auth_token {
        return None;
    }
    let has_custom_base = env
        .get("ANTHROPIC_BASE_URL")
        .is_some_and(|v| !v.trim().is_empty());
    let method = if has_custom_base || has_auth_token {
        "api_gateway"
    } else {
        "api_key"
    };
    Some(AgentAuthStatus {
        logged_in: true,
        auth_method: Some(method.to_owned()),
        subscription_type: None,
        email: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_auth_status_json_in_camel_and_snake_case() {
        let camel = r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","email":"dev@example.com"}"#;
        let parsed = parse_auth_status_json(camel).expect("parse camelCase auth status");
        assert!(parsed.logged_in);
        assert_eq!(parsed.auth_method.as_deref(), Some("claude.ai"));
        assert_eq!(parsed.subscription_type.as_deref(), Some("max"));
        assert_eq!(parsed.email.as_deref(), Some("dev@example.com"));

        let logged_out = r#"{"logged_in":false,"auth_method":"none"}"#;
        let parsed_out = parse_auth_status_json(logged_out).expect("parse snake_case auth status");
        assert!(!parsed_out.logged_in);
        assert_eq!(parsed_out.auth_method.as_deref(), Some("none"));
        assert_eq!(parsed_out.subscription_type, None);

        // Negative cases: arbitrary JSON objects lacking explicit `loggedIn`/`logged_in` must NOT
        // be misparsed as valid auth status.
        assert_eq!(parse_auth_status_json(r#"{"error":"unsupported"}"#), None);
        assert_eq!(parse_auth_status_json("{}"), None);
        assert_eq!(parse_auth_status_json(r#"{"authMethod":"none"}"#), None);
        assert_eq!(
            parse_auth_status_json(r#"Error: CLI failed {"error":"unknown subcommand"}"#),
            None
        );
    }

    #[test]
    fn resolves_binary_precedence_without_fallback_on_invalid_explicit_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin_a = dir.path().join("claude-a");
        let bin_b = dir.path().join("claude-b");
        std::fs::write(&bin_a, b"#!/bin/sh\nexit 0\n").expect("write bin_a");
        std::fs::write(&bin_b, b"#!/bin/sh\nexit 0\n").expect("write bin_b");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin_a, std::fs::Permissions::from_mode(0o755))
                .expect("chmod bin_a");
            std::fs::set_permissions(&bin_b, std::fs::Permissions::from_mode(0o755))
                .expect("chmod bin_b");
        }

        // settings.binaryPath beats PIGCODE_CLAUDE_PATH
        assert_eq!(
            resolve_claude_binary_with(Some(&bin_a), Some(bin_b.as_os_str()), None, None),
            BinaryResolution::Found(bin_a.clone())
        );

        // PIGCODE_CLAUDE_PATH used when settings.binaryPath absent
        assert_eq!(
            resolve_claude_binary_with(None, Some(bin_b.as_os_str()), None, None),
            BinaryResolution::Found(bin_b.clone())
        );

        // Invalid explicit settings.binaryPath must NOT fall back to PIGCODE_CLAUDE_PATH
        let missing = dir.path().join("does-not-exist");
        assert!(matches!(
            resolve_claude_binary_with(Some(&missing), Some(bin_b.as_os_str()), None, None),
            BinaryResolution::NotFound { .. }
        ));
    }

    #[test]
    fn parse_version_output_normalizes_claude_banner() {
        assert_eq!(
            parse_version_output("2.1.335 (Claude Code)\n"),
            Some("2.1.335".to_owned())
        );
        assert_eq!(parse_version_output("v2.1.335"), Some("2.1.335".to_owned()));
        assert_eq!(parse_version_output("   "), None);
    }
}
