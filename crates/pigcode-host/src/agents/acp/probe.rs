//! Live ACP `initialize` handshake probe (`agent.probe`, RFC 05 §4.1).
//!
//! Spawns a candidate ACP command (saved instance or unsaved draft) inside an isolated
//! `process_tree` group, executes a real JSON-RPC 2.0 `initialize` handshake bounded by a
//! hard `8s` default timeout, captures the trailing `4 KiB` of `stderr` for diagnostics,
//! and guarantees clean process-tree teardown on success, error, or timeout.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use pigcode_protocol::domain::{AcpAuthMethodSummary, AcpProbeCapabilities, AcpProbeResult};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::acp::catalog::{resolve_acp_launch, resolve_executable};
use crate::agents::acp::session::ACP_PROTOCOL_VERSION;
use crate::agents::adapter::{AgentError, AgentLaunchConfig};
use crate::agents::process_tree::{
    ProcessTreeRegistry, capture_process_record, configure_isolated_command,
    resolve_windows_shim_command, terminate_process_tree,
};
use crate::config::{build_augmented_path, default_extra_path_dirs};

/// Hard timeout enforced by `agent.probe` for the full spawn + `initialize` handshake (`8s`,
/// RFC 05 §4.1).
pub const DEFAULT_ACP_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Maximum byte length retained for the diagnostic `stderr` tail (`4 KiB`, RFC 05 §4.1).
pub const MAX_PROBE_STDERR_BYTES: usize = 4 * 1024;

/// Hard single-line byte cap while reading `stdout` NDJSON frames during probe (`4 MiB`).
const MAX_PROBE_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum `stdout` lines scanned while waiting for the `initialize` response.
const MAX_PROBE_STDOUT_LINES: usize = 256;

/// Brief grace period after closing `stdin` so compliant ACP processes exit cleanly.
const PROBE_STDIN_EOF_GRACE: Duration = Duration::from_millis(200);

/// Escalation grace between `SIGTERM` and `SIGKILL` during probe teardown.
const PROBE_TERMINATE_GRACE: Duration = Duration::from_millis(500);

/// Bounded drain wait for the `stderr` collector after process exit so fast crashes keep diagnostics.
const PROBE_STDERR_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// Parameters for probing a candidate ACP executable via a live `initialize` handshake.
#[derive(Debug, Clone, Default)]
pub struct AcpProbeCommand {
    /// Executable name (resolved via `PATH`) or explicit path.
    pub command: String,
    /// Arguments passed to the ACP executable.
    pub args: Vec<String>,
    /// Working directory for spawning the probe process (defaults to OS temp dir).
    pub cwd: Option<PathBuf>,
    /// Child-process-only environment variables (including unsealed secret env entries).
    pub env: BTreeMap<String, String>,
    /// Ambient host environment variable names stripped from the probe subprocess before `env`.
    pub env_remove: Vec<String>,
    /// Optional augmented `PATH` overriding the process `PATH`.
    pub effective_path: Option<OsString>,
    /// Optional Host `profileDir` for registering the probe subprocess in `agent-processes.json`.
    pub profile_dir: Option<PathBuf>,
    /// Optional override for the hard handshake timeout (defaults to [`DEFAULT_ACP_PROBE_TIMEOUT`]).
    pub timeout: Option<Duration>,
}

impl AcpProbeCommand {
    /// Resolves an [`AgentLaunchConfig`] (saved instance or draft) into an [`AcpProbeCommand`].
    pub fn from_launch_config(
        config: &AgentLaunchConfig,
        cwd: Option<PathBuf>,
        timeout: Option<Duration>,
    ) -> Result<Self, AgentError> {
        let resolved = resolve_acp_launch(config)?;
        Ok(Self {
            command: resolved.program.to_string_lossy().into_owned(),
            args: resolved.args,
            cwd,
            env: resolved.env,
            env_remove: resolved.env_remove,
            effective_path: resolved.effective_path,
            profile_dir: config.profile_dir.clone(),
            timeout,
        })
    }
}

/// Resolves an [`AgentLaunchConfig`] and runs a live ACP `initialize` probe, returning a
/// structured [`AcpProbeResult`] even if resolution or spawn fails.
pub async fn probe_acp_launch(
    config: &AgentLaunchConfig,
    cwd: Option<PathBuf>,
    timeout: Option<Duration>,
) -> AcpProbeResult {
    let started = Instant::now();
    match AcpProbeCommand::from_launch_config(config, cwd, timeout) {
        Ok(cmd) => probe_acp_command(&cmd).await,
        Err(err) => failed_probe(elapsed_ms(started), err.to_string(), None),
    }
}

/// Runs a real ACP `initialize` JSON-RPC 2.0 handshake against `spec` with hard timeout,
/// `process_tree` tracking & cleanup, and 4 KiB `stderr` tail capture (RFC 05 §4.1).
pub async fn probe_acp_command(spec: &AcpProbeCommand) -> AcpProbeResult {
    let started = Instant::now();
    let timeout = spec.timeout.unwrap_or(DEFAULT_ACP_PROBE_TIMEOUT);

    let trimmed_command = spec.command.trim();
    if trimmed_command.is_empty() {
        return failed_probe(
            elapsed_ms(started),
            "ACP probe command must not be empty".to_owned(),
            None,
        );
    }
    if let Err(msg) = validate_probe_inputs(trimmed_command, &spec.args, &spec.env) {
        return failed_probe(elapsed_ms(started), msg, None);
    }

    let search_path = compute_search_path(spec.effective_path.as_deref());
    let Some(resolved_program) =
        resolve_executable(Path::new(trimmed_command), Some(search_path.as_os_str()))
    else {
        return failed_probe(
            elapsed_ms(started),
            format!("ACP executable not found: {trimmed_command}"),
            None,
        );
    };

    let work_dir = match spec.cwd.as_ref() {
        Some(dir) => {
            if !dir.is_dir() {
                return failed_probe(
                    elapsed_ms(started),
                    format!(
                        "ACP probe working directory does not exist: {}",
                        dir.display()
                    ),
                    None,
                );
            }
            dir.clone()
        }
        None => std::env::temp_dir(),
    };

    let raw_args: Vec<OsString> = spec.args.iter().map(OsString::from).collect();
    let shim = resolve_windows_shim_command(&resolved_program, &raw_args);

    let mut cmd = Command::new(&shim.program);
    cmd.args(&shim.args)
        .current_dir(&work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_isolated_command(&mut cmd);
    cmd.env("PATH", &search_path);
    for k in &spec.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return failed_probe(
                elapsed_ms(started),
                format!(
                    "failed to spawn ACP process `{}`: {err}",
                    resolved_program.display()
                ),
                None,
            );
        }
    };

    let pid = child.id();
    let process_registry = spec.profile_dir.as_ref().map(ProcessTreeRegistry::new);
    let probe_session_id = format!("acp_probe_{}", Uuid::new_v4().simple());
    let tracked_record = pid.and_then(|child_pid| {
        capture_process_record(
            child_pid,
            Some(resolved_program.to_string_lossy().into_owned()),
            Some("acp-probe".to_owned()),
            Some(probe_session_id),
            None,
        )
    });
    if let (Some(reg), Some(rec)) = (&process_registry, &tracked_record)
        && let Err(err) = reg.register_process(rec.clone())
    {
        warn!(
            pid = rec.pid,
            error = %err,
            "failed to register ACP probe child in agent-processes.json"
        );
    }

    let Some(mut stdin) = child.stdin.take() else {
        cleanup_probe_process(&mut child, &tracked_record, &process_registry, false).await;
        return failed_probe(
            elapsed_ms(started),
            "spawned ACP probe process missing stdin pipe".to_owned(),
            None,
        );
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        cleanup_probe_process(&mut child, &tracked_record, &process_registry, false).await;
        return failed_probe(
            elapsed_ms(started),
            "spawned ACP probe process missing stdout pipe".to_owned(),
            None,
        );
    };
    let Some(mut stderr) = child.stderr.take() else {
        drop(stdin);
        cleanup_probe_process(&mut child, &tracked_record, &process_registry, false).await;
        return failed_probe(
            elapsed_ms(started),
            "spawned ACP probe process missing stderr pipe".to_owned(),
            None,
        );
    };

    // Stream `stderr` concurrently into a bounded ring retaining the trailing 4 KiB (+4 bytes slack
    // for UTF-8 boundary alignment).
    let stderr_ring = Arc::new(Mutex::new(VecDeque::<u8>::with_capacity(
        MAX_PROBE_STDERR_BYTES + 4,
    )));
    let stderr_ring_writer = Arc::clone(&stderr_ring);
    let mut stderr_task = tokio::spawn(async move {
        let mut chunk = [0u8; 1024];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    let mut guard = stderr_ring_writer
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    append_bounded_tail(&mut guard, &chunk[..n], MAX_PROBE_STDERR_BYTES + 4);
                }
                Err(err) => {
                    debug!(error = %err, "ACP probe stderr reader stopped");
                    break;
                }
            }
        }
    });

    let handshake = tokio::time::timeout(timeout, async move {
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

        let mut frame = serde_json::to_vec(&init_req)
            .map_err(|err| format!("failed to serialize ACP initialize request: {err}"))?;
        frame.push(b'\n');

        stdin
            .write_all(&frame)
            .await
            .map_err(|err| format!("failed writing ACP initialize to stdin: {err}"))?;
        stdin
            .flush()
            .await
            .map_err(|err| format!("failed flushing ACP initialize to stdin: {err}"))?;

        let mut reader = BufReader::new(stdout);
        let init_result = read_initialize_response(&mut reader).await?;
        drop(stdin);
        Ok::<Value, String>(init_result)
    })
    .await;

    let allow_graceful_exit = matches!(handshake, Ok(Ok(_)));
    cleanup_probe_process(
        &mut child,
        &tracked_record,
        &process_registry,
        allow_graceful_exit,
    )
    .await;

    // Allow `stderr` pipe to finish flushing diagnostic output after process exit.
    if tokio::time::timeout(PROBE_STDERR_DRAIN_GRACE, &mut stderr_task)
        .await
        .is_err()
    {
        stderr_task.abort();
    }

    let stderr_tail = {
        let guard = stderr_ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let bytes: Vec<u8> = guard.iter().copied().collect();
        truncate_stderr_tail(&bytes, MAX_PROBE_STDERR_BYTES)
    };

    let latency_ms = elapsed_ms(started);
    match handshake {
        Ok(Ok(result_val)) => parse_initialize_probe_result(&result_val, latency_ms, stderr_tail),
        Ok(Err(message)) => failed_probe(latency_ms, message, stderr_tail),
        Err(_) => failed_probe(
            latency_ms,
            format!(
                "ACP initialize probe timed out after {}ms",
                timeout.as_millis()
            ),
            stderr_tail,
        ),
    }
}

/// Parses a raw JSON-RPC `initialize` `result` object into an [`AcpProbeResult`].
#[must_use]
pub fn parse_initialize_probe_result(
    result: &Value,
    latency_ms: u64,
    stderr_tail: Option<String>,
) -> AcpProbeResult {
    let protocol_version = result
        .get("protocolVersion")
        .and_then(|v| {
            v.as_u64().map(|n| n.to_string()).or_else(|| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
        })
        .or_else(|| Some(ACP_PROTOCOL_VERSION.to_string()));

    let agent_info = result.get("agentInfo").unwrap_or(&Value::Null);
    let agent_name = agent_info
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let agent_version = agent_info
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let caps_val = result.get("agentCapabilities").unwrap_or(&Value::Null);
    let session_caps = caps_val
        .get("sessionCapabilities")
        .or_else(|| caps_val.get("session_capabilities"))
        .unwrap_or(&Value::Null);
    let mcp_caps = caps_val
        .get("mcpCapabilities")
        .or_else(|| caps_val.get("mcp_capabilities"))
        .unwrap_or(&Value::Null);
    let prompt_caps = caps_val
        .get("promptCapabilities")
        .or_else(|| caps_val.get("prompt_capabilities"))
        .unwrap_or(&Value::Null);
    let default_remote_mcp = super::session::is_antigravity_acp_initialize(result);

    let capabilities = AcpProbeCapabilities {
        load_session: caps_val
            .get("loadSession")
            .or_else(|| caps_val.get("load_session"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        resume_session: has_capability_flag(session_caps.get("resume"))
            || caps_val
                .get("resumeSession")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        mcp_http: mcp_caps
            .get("http")
            .and_then(Value::as_bool)
            .unwrap_or(default_remote_mcp),
        mcp_sse: mcp_caps
            .get("sse")
            .and_then(Value::as_bool)
            .unwrap_or(default_remote_mcp),
        image_prompt: prompt_caps
            .get("image")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };

    let mut auth_methods = Vec::new();
    if let Some(items) = result.get("authMethods").and_then(Value::as_array) {
        for item in items {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned();
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            auth_methods.push(AcpAuthMethodSummary {
                id: id.to_owned(),
                name,
                description,
            });
        }
    }

    AcpProbeResult {
        ok: true,
        latency_ms,
        protocol_version,
        agent_name,
        agent_version,
        capabilities,
        auth_methods,
        error: None,
        stderr_tail,
        probed_at_ms: Utc::now().timestamp_millis(),
    }
}

/// Truncates raw `stderr` bytes to the trailing `max_bytes` bytes on a valid UTF-8 boundary,
/// returning `None` if no non-whitespace content remains.
#[must_use]
pub fn truncate_stderr_tail(raw: &[u8], max_bytes: usize) -> Option<String> {
    if raw.is_empty() || max_bytes == 0 {
        return None;
    }
    let slice = if raw.len() > max_bytes {
        let mut start = raw.len() - max_bytes;
        // Skip UTF-8 continuation bytes (`10xxxxxx`) so we never split a multi-byte scalar.
        while start < raw.len() && (raw[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
        &raw[start..]
    } else {
        raw
    };
    let text = String::from_utf8_lossy(slice);
    let trimmed = text.trim_end();
    if trimmed.trim().is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn append_bounded_tail(ring: &mut VecDeque<u8>, chunk: &[u8], cap: usize) {
    if cap == 0 || chunk.is_empty() {
        return;
    }
    if chunk.len() >= cap {
        ring.clear();
        ring.extend(&chunk[chunk.len() - cap..]);
        return;
    }
    let total = ring.len() + chunk.len();
    if total > cap {
        let excess = total - cap;
        ring.drain(..excess);
    }
    ring.extend(chunk.iter().copied());
}

async fn read_initialize_response<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Value, String> {
    for _ in 0..MAX_PROBE_STDOUT_LINES {
        match read_bounded_line(reader, MAX_PROBE_MESSAGE_BYTES).await {
            Ok(BoundedLine::Eof) => {
                return Err(
                    "ACP subprocess closed stdout before responding to initialize".to_owned(),
                );
            }
            Ok(BoundedLine::TooLarge { bytes_seen, limit }) => {
                return Err(format!(
                    "ACP initialize response exceeded hard line limit ({bytes_seen} > {limit} bytes)"
                ));
            }
            Ok(BoundedLine::Line(bytes)) => {
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                    continue;
                };
                let Some(obj) = val.as_object() else {
                    continue;
                };
                let matches_id = obj.get("id").is_some_and(|id| {
                    id.as_u64() == Some(1) || id.as_i64() == Some(1) || id.as_str() == Some("1")
                });
                if !matches_id {
                    continue;
                }
                if let Some(err_val) = obj.get("error").filter(|v| !v.is_null()) {
                    let code = err_val
                        .get("code")
                        .and_then(Value::as_i64)
                        .unwrap_or(-32603);
                    let message = err_val
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown JSON-RPC error");
                    return Err(format!(
                        "ACP initialize returned JSON-RPC error ({code}): {message}"
                    ));
                }
                if let Some(result) = obj.get("result") {
                    return Ok(result.clone());
                }
                return Err("ACP initialize response missing both `result` and `error`".to_owned());
            }
            Err(err) => {
                return Err(format!(
                    "failed reading ACP stdout during initialize: {err}"
                ));
            }
        }
    }

    Err(format!(
        "ACP subprocess emitted {MAX_PROBE_STDOUT_LINES} stdout lines without an initialize response"
    ))
}

async fn cleanup_probe_process(
    child: &mut tokio::process::Child,
    tracked_record: &Option<crate::agents::process_tree::TrackedProcessRecord>,
    process_registry: &Option<ProcessTreeRegistry>,
    allow_graceful_exit: bool,
) {
    let exited_cleanly = if allow_graceful_exit {
        tokio::time::timeout(PROBE_STDIN_EOF_GRACE, child.wait())
            .await
            .is_ok()
    } else {
        false
    };

    if !exited_cleanly {
        if let Some(rec) = tracked_record
            && let Err(err) = terminate_process_tree(
                rec.pid,
                rec.start_time_secs,
                rec.pgid,
                PROBE_TERMINATE_GRACE,
            )
            .await
        {
            debug!(
                pid = rec.pid,
                error = %err,
                "ACP probe process_tree termination returned error; falling back to child.kill()"
            );
        }
        if let Err(err) = child.kill().await {
            debug!(
                error = %err,
                "ACP probe child.kill() returned error (process likely already exited)"
            );
        }
        if tokio::time::timeout(Duration::from_millis(250), child.wait())
            .await
            .is_err()
        {
            debug!("timed out waiting to reap ACP probe child after kill");
        }
    }

    if let (Some(reg), Some(rec)) = (process_registry, tracked_record)
        && let Err(err) = reg.unregister_process(rec.pid, rec.start_time_secs)
    {
        warn!(
            pid = rec.pid,
            error = %err,
            "failed to unregister ACP probe process from agent-processes.json"
        );
    }
}

enum BoundedLine {
    Line(Vec<u8>),
    TooLarge { bytes_seen: usize, limit: usize },
    Eof,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<BoundedLine> {
    let mut buf = Vec::new();
    let mut bytes_seen = 0usize;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(BoundedLine::Eof)
            } else {
                Ok(BoundedLine::Line(buf))
            };
        }

        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..nl_pos];
            bytes_seen = bytes_seen.saturating_add(chunk.len());
            if bytes_seen > limit {
                reader.consume(nl_pos + 1);
                return Ok(BoundedLine::TooLarge { bytes_seen, limit });
            }
            buf.extend_from_slice(chunk);
            reader.consume(nl_pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(BoundedLine::Line(buf));
        }

        let len = available.len();
        bytes_seen = bytes_seen.saturating_add(len);
        if bytes_seen > limit {
            reader.consume(len);
            return Ok(BoundedLine::TooLarge { bytes_seen, limit });
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

fn validate_probe_inputs(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    if command.as_bytes().contains(&0) {
        return Err("ACP probe command must not contain NUL bytes".to_owned());
    }
    for arg in args {
        if arg.as_bytes().contains(&0) {
            return Err("ACP probe arguments must not contain NUL bytes".to_owned());
        }
    }
    for (k, v) in env {
        if k.as_bytes().contains(&0) || v.as_bytes().contains(&0) {
            return Err("ACP probe env entries must not contain NUL bytes".to_owned());
        }
    }
    Ok(())
}

fn compute_search_path(effective_path: Option<&OsStr>) -> OsString {
    let base = effective_path
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("PATH"));
    let home = std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let extra = default_extra_path_dirs(home.as_deref());
    build_augmented_path(base.as_deref(), &extra)
}

fn has_capability_flag(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn failed_probe(latency_ms: u64, error: String, stderr_tail: Option<String>) -> AcpProbeResult {
    AcpProbeResult {
        ok: false,
        latency_ms,
        protocol_version: None,
        agent_name: None,
        agent_version: None,
        capabilities: AcpProbeCapabilities::default(),
        auth_methods: Vec::new(),
        error: Some(error),
        stderr_tail,
        probed_at_ms: Utc::now().timestamp_millis(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use tempfile::TempDir;

    use crate::agents::process_tree::query_process_start_time;

    const MOCK_PROBE_PY: &str = r#"
import json
import os
import signal
import subprocess
import sys
import time

for _s in (sys.stdin, sys.stdout, sys.stderr):
    if hasattr(_s, "reconfigure"):
        _s.reconfigure(encoding="utf-8")

MODE = os.environ.get("PROBE_MODE", "ok")
GC_PID_FILE = os.environ.get("PROBE_GC_PID_FILE", "")

def emit(obj):
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()

if MODE == "crash_stderr":
    # Emit > 6 KiB of stderr including multi-byte UTF-8 and a unique trailing marker.
    sys.stderr.write("PREFIX-" + ("日志填充" * 600) + "\n")
    sys.stderr.write("FINAL_CRASH_MARKER: invalid api token\n")
    sys.stderr.flush()
    sys.exit(2)

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    if msg.get("method") != "initialize":
        continue

    if MODE == "hang":
        if GC_PID_FILE:
            gc = subprocess.Popen(
                [sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            with open(GC_PID_FILE, "w", encoding="utf-8") as f:
                f.write(str(gc.pid))
        sys.stderr.write("still booting...\n")
        sys.stderr.flush()
        time.sleep(30.0)
        sys.exit(0)

    if MODE == "rpc_error":
        sys.stderr.write("auth token missing\n")
        sys.stderr.flush()
        emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "Authentication required"}})
        sys.exit(0)

    # Emit non-JSON banner & unrelated notification prior to the actual initialize response.
    sys.stdout.write("starting mock acp banner\n")
    sys.stdout.flush()
    emit({"jsonrpc": "2.0", "method": "telemetry/boot", "params": {}})
    sys.stderr.write("mock-acp initialized cleanly\n")
    sys.stderr.flush()
    emit({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": {
            "protocolVersion": 1,
            "agentInfo": {
                "name": "Mock ACP Agent",
                "version": "2.3.4",
            },
            "agentCapabilities": {
                "loadSession": True,
                "sessionCapabilities": {"resume": {}},
                "mcpCapabilities": {"http": True, "sse": True},
                "promptCapabilities": {"image": True},
            },
            "authMethods": [
                {"id": "api-key", "name": "API Key", "description": "Set MOCK_API_KEY"},
                {"id": "oauth", "name": "Browser OAuth"},
            ],
        },
    })
    break
"#;

    fn python_executable() -> PathBuf {
        static PYTHON: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        PYTHON
            .get_or_init(|| {
                for candidate in ["python3", "python"] {
                    if let Some(found) = resolve_executable(Path::new(candidate), None)
                        && std::process::Command::new(&found)
                            .arg("--version")
                            .output()
                            .is_ok_and(|out| out.status.success())
                    {
                        return found;
                    }
                }
                panic!("python3 or python executable is required to run ACP probe unit tests");
            })
            .clone()
    }

    fn write_mock_script(dir: &Path) -> PathBuf {
        let path = dir.join("mock_probe_acp.py");
        fs::write(&path, MOCK_PROBE_PY).expect("write mock probe script");
        path
    }

    #[tokio::test]
    async fn probe_succeeds_and_parses_info_capabilities_auth_and_cleans_registry() {
        let dir = TempDir::new().expect("tempdir");
        let profile_dir = dir.path().join("profile");
        fs::create_dir_all(&profile_dir).expect("create profile");
        let script = write_mock_script(dir.path());
        let python = python_executable();

        let res = probe_acp_command(&AcpProbeCommand {
            command: python.to_string_lossy().into_owned(),
            args: vec!["-u".to_owned(), script.to_string_lossy().into_owned()],
            cwd: Some(dir.path().to_path_buf()),
            env: BTreeMap::from([("PROBE_MODE".to_owned(), "ok".to_owned())]),
            env_remove: Vec::new(),
            effective_path: None,
            profile_dir: Some(profile_dir.clone()),
            timeout: Some(Duration::from_secs(20)),
        })
        .await;

        assert!(res.ok, "expected ok probe, got error: {:?}", res.error);
        assert_eq!(res.protocol_version.as_deref(), Some("1"));
        assert!(res.probed_at_ms > 0);
        assert_eq!(res.agent_name.as_deref(), Some("Mock ACP Agent"));
        assert_eq!(res.agent_version.as_deref(), Some("2.3.4"));
        assert_eq!(
            res.capabilities,
            AcpProbeCapabilities {
                load_session: true,
                resume_session: true,
                mcp_http: true,
                mcp_sse: true,
                image_prompt: true,
            }
        );
        assert_eq!(res.auth_methods.len(), 2);
        assert_eq!(res.auth_methods[0].id, "api-key");
        assert_eq!(res.auth_methods[0].name, "API Key");
        assert_eq!(
            res.auth_methods[0].description.as_deref(),
            Some("Set MOCK_API_KEY")
        );
        assert_eq!(res.auth_methods[1].id, "oauth");
        assert_eq!(res.auth_methods[1].description, None);
        assert!(
            res.stderr_tail
                .as_deref()
                .is_some_and(|s| s.contains("mock-acp initialized cleanly"))
        );

        let registry = ProcessTreeRegistry::new(&profile_dir);
        let tracked = registry.list_tracked().expect("list tracked");
        assert!(
            tracked.is_empty(),
            "probe process must be unregistered after completion, found: {tracked:?}"
        );
    }

    #[tokio::test]
    async fn probe_enforces_hard_timeout_and_terminates_process_tree() {
        let dir = TempDir::new().expect("tempdir");
        let profile_dir = dir.path().join("profile");
        fs::create_dir_all(&profile_dir).expect("create profile");
        let script = write_mock_script(dir.path());
        let gc_pid_file = dir.path().join("gc.pid");
        let python = python_executable();

        let res = probe_acp_command(&AcpProbeCommand {
            command: python.to_string_lossy().into_owned(),
            args: vec![script.to_string_lossy().into_owned()],
            cwd: Some(dir.path().to_path_buf()),
            env: BTreeMap::from([
                ("PROBE_MODE".to_owned(), "hang".to_owned()),
                (
                    "PROBE_GC_PID_FILE".to_owned(),
                    gc_pid_file.to_string_lossy().into_owned(),
                ),
            ]),
            env_remove: Vec::new(),
            effective_path: None,
            profile_dir: Some(profile_dir.clone()),
            timeout: Some(Duration::from_millis(600)),
        })
        .await;

        assert!(!res.ok);
        assert!(
            res.error
                .as_deref()
                .is_some_and(|e| e.contains("timed out")),
            "expected timeout error, got: {:?}",
            res.error
        );

        let registry = ProcessTreeRegistry::new(&profile_dir);
        let tracked = registry.list_tracked().expect("list tracked");
        assert!(
            tracked.is_empty(),
            "timed out probe must be unregistered from process registry"
        );

        if let Ok(raw_pid) = fs::read_to_string(&gc_pid_file)
            && let Ok(gc_pid) = raw_pid.trim().parse::<u32>()
        {
            // Give the OS a brief moment to reap the killed grandchild.
            for _ in 0..20 {
                if query_process_start_time(gc_pid).is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(
                query_process_start_time(gc_pid).is_none(),
                "stubborn grandchild pid {gc_pid} must be terminated on probe timeout"
            );
        }
    }

    #[tokio::test]
    async fn probe_captures_and_truncates_stderr_tail_to_4kib_on_crash() {
        let dir = TempDir::new().expect("tempdir");
        let script = write_mock_script(dir.path());
        let python = python_executable();

        let res = probe_acp_command(&AcpProbeCommand {
            command: python.to_string_lossy().into_owned(),
            args: vec!["-u".to_owned(), script.to_string_lossy().into_owned()],
            cwd: Some(dir.path().to_path_buf()),
            env: BTreeMap::from([("PROBE_MODE".to_owned(), "crash_stderr".to_owned())]),
            env_remove: Vec::new(),
            effective_path: None,
            profile_dir: None,
            timeout: Some(Duration::from_secs(20)),
        })
        .await;

        assert!(!res.ok);
        let tail = res.stderr_tail.as_deref().unwrap_or_else(|| {
            panic!(
                "expected stderr_tail on crash (probe error={:?}, latency_ms={})",
                res.error, res.latency_ms
            )
        });
        assert!(
            tail.len() <= MAX_PROBE_STDERR_BYTES,
            "stderr_tail exceeded 4 KiB cap: {} bytes",
            tail.len()
        );
        assert!(
            tail.contains("FINAL_CRASH_MARKER: invalid api token"),
            "stderr_tail must retain trailing diagnostic marker, got len={}",
            tail.len()
        );
        assert!(
            !tail.contains("PREFIX-"),
            "older stderr prefix should be trimmed when exceeding 4 KiB"
        );
    }

    #[tokio::test]
    async fn probe_surfaces_jsonrpc_error_response() {
        let dir = TempDir::new().expect("tempdir");
        let script = write_mock_script(dir.path());
        let python = python_executable();

        let res = probe_acp_command(&AcpProbeCommand {
            command: python.to_string_lossy().into_owned(),
            args: vec!["-u".to_owned(), script.to_string_lossy().into_owned()],
            cwd: Some(dir.path().to_path_buf()),
            env: BTreeMap::from([("PROBE_MODE".to_owned(), "rpc_error".to_owned())]),
            env_remove: Vec::new(),
            effective_path: None,
            profile_dir: None,
            timeout: Some(Duration::from_secs(20)),
        })
        .await;

        assert!(!res.ok);
        assert!(
            res.error
                .as_deref()
                .is_some_and(|e| e.contains("-32000") && e.contains("Authentication required")),
            "unexpected error: {:?}",
            res.error
        );
        assert!(
            res.stderr_tail
                .as_deref()
                .is_some_and(|s| s.contains("auth token missing"))
        );
    }

    #[tokio::test]
    async fn probe_rejects_missing_executable_and_invalid_inputs_cleanly() {
        let missing = probe_acp_command(&AcpProbeCommand {
            command: "pigcode-definitely-nonexistent-acp-bin-9999".to_owned(),
            ..AcpProbeCommand::default()
        })
        .await;
        assert!(!missing.ok);
        assert!(
            missing
                .error
                .as_deref()
                .is_some_and(|e| e.contains("not found"))
        );

        let empty = probe_acp_command(&AcpProbeCommand::default()).await;
        assert!(!empty.ok);
        assert!(empty.error.as_deref().is_some_and(|e| e.contains("empty")));

        let nul_arg = probe_acp_command(&AcpProbeCommand {
            command: "echo".to_owned(),
            args: vec!["bad\0arg".to_owned()],
            ..AcpProbeCommand::default()
        })
        .await;
        assert!(!nul_arg.ok);
        assert!(nul_arg.error.as_deref().is_some_and(|e| e.contains("NUL")));
    }

    #[test]
    fn truncate_stderr_tail_respects_utf8_boundaries() {
        let mut buf = String::new();
        for _ in 0..500 {
            buf.push_str("中文日志");
        }
        buf.push_str("END");
        let tail = truncate_stderr_tail(buf.as_bytes(), 32).expect("tail");
        assert!(tail.len() <= 32);
        assert!(tail.ends_with("END"));
        assert!(!tail.contains('\u{FFFD}'));
    }
}
