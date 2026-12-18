//! Zero-`unsafe` Agent process tree isolation, atomic `agent-processes.json` lifecycle tracking,
//! PID-reuse-safe termination, and startup orphan sweeping (RFC 02 §2.3, §5.1, §7.2).

#[cfg(any(unix, windows))]
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(any(unix, windows))]
use std::time::Instant;

use chrono::{SecondsFormat, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};
use thiserror::Error;
#[cfg(any(unix, windows))]
use tracing::debug;
use tracing::warn;

use crate::support::fs::{
    AGENT_PROCESSES_FILE_NAME, SupportFsError, ensure_profile_dir, write_private_file_atomic,
};

/// Current schema version for `<profileDir>/agent-processes.json`.
pub const AGENT_PROCESSES_SNAPSHOT_VERSION: u32 = 1;

/// Default grace period between graceful termination (`SIGTERM` / `taskkill /T`) and
/// forced escalation (`SIGKILL` / `taskkill /T /F`) per RFC 02 §5.1.
pub const DEFAULT_TERMINATE_GRACE: Duration = Duration::from_secs(3);

/// Polling interval while waiting for a signalled process tree to exit during the grace window.
#[cfg(any(unix, windows))]
const TERMINATE_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Maximum allowed absolute difference (in seconds) between a persisted process start timestamp
/// and the live `sysinfo` start timestamp to absorb OS boot-time tick rounding while still
/// rejecting unrelated processes after PID reuse.
pub const START_TIME_TOLERANCE_SECS: u64 = 2;

/// Errors produced while tracking, terminating, or sweeping Agent process trees.
#[derive(Debug, Error)]
pub enum ProcessTreeError {
    #[error("failed to prepare profile directory: {0}")]
    Config(#[from] SupportFsError),
    #[error("failed to serialize agent-processes.json: {0}")]
    Serialize(#[source] serde_json::Error),
    #[error("filesystem error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("process inspection failed: {message}")]
    Inspect { message: String },
    #[error("process termination failed for pid {pid}: {message}")]
    Terminate { pid: u32, message: String },
}

/// On-disk snapshot persisted atomically to `<profileDir>/agent-processes.json` (`0o600` POSIX).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProcessesSnapshot {
    pub version: u32,
    pub updated_at: String,
    #[serde(default)]
    pub processes: Vec<TrackedProcessRecord>,
}

impl Default for AgentProcessesSnapshot {
    fn default() -> Self {
        Self {
            version: AGENT_PROCESSES_SNAPSHOT_VERSION,
            updated_at: now_utc_iso8601(),
            processes: Vec::new(),
        }
    }
}

/// Metadata recorded for each spawned Agent child process tree to prevent PID-reuse mistakes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackedProcessRecord {
    pub pid: u32,
    /// Process start time in seconds since the UNIX epoch (from `sysinfo::Process::start_time()`).
    pub start_time_secs: u64,
    /// POSIX process group ID (equal to `pid` when spawned via `process_group(0)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub recorded_at: String,
}

impl TrackedProcessRecord {
    /// Creates a new tracked process record with current UTC `recorded_at`.
    #[must_use]
    pub fn new(pid: u32, start_time_secs: u64) -> Self {
        Self {
            pid,
            start_time_secs,
            #[cfg(unix)]
            pgid: Some(pid),
            #[cfg(not(unix))]
            pgid: None,
            command: None,
            agent_id: None,
            session_id: None,
            run_id: None,
            recorded_at: now_utc_iso8601(),
        }
    }
}

/// Result of attempting to terminate a single tracked process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateOutcome {
    /// Process (and its process group / tree) was already gone or zombie before signalling.
    AlreadyExited,
    /// PID currently exists in the OS table, but its start timestamp did not match (PID reused).
    /// No signal was sent.
    SkippedPidReused,
    /// PID resolved to a protected target (`pid <= 1`, current host PID, or host process group).
    SkippedProtected,
    /// Process tree exited cleanly during the graceful termination window (`SIGTERM` / `taskkill /T`).
    TerminatedGracefully,
    /// Process tree survived the grace window and was escalated to forced termination (`SIGKILL` / `taskkill /T /F`).
    KilledForcibly,
}

/// Summary returned by [`sweep_orphaned_processes`] or [`ProcessTreeRegistry::terminate_all`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SweepReport {
    pub terminated_gracefully: Vec<u32>,
    pub killed_forcibly: Vec<u32>,
    pub already_exited: Vec<u32>,
    pub skipped_pid_reused: Vec<u32>,
    pub skipped_protected: Vec<u32>,
    pub failed: Vec<u32>,
    pub recovered_corrupt_snapshot: bool,
}

impl SweepReport {
    /// Total number of orphaned process trees that were actively terminated (gracefully or forcibly).
    #[must_use]
    pub fn total_terminated(&self) -> usize {
        self.terminated_gracefully.len() + self.killed_forcibly.len()
    }
}

/// Configures a `tokio::process::Command` so the spawned child runs in its own isolated
/// POSIX process group (`process_group(0)` — 100% safe, zero `unsafe`).
pub fn configure_isolated_command(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// Immediately sends `SIGKILL` to an isolated Unix process group (`pgid`), refusing to signal
/// PID/PGID `<= 1`, the current host process, or the host's own process group. No-op on non-Unix.
pub fn kill_process_group(pgid: u32) {
    #[cfg(unix)]
    {
        if pgid <= 1 || pgid == std::process::id() {
            return;
        }
        let Ok(raw) = i32::try_from(pgid) else {
            return;
        };
        let Some(rustix_pgid) = rustix::process::Pid::from_raw(raw) else {
            return;
        };
        if rustix_pgid.is_init() || current_host_pgid() == Some(rustix_pgid) {
            return;
        }
        let _signaled =
            rustix::process::kill_process_group(rustix_pgid, rustix::process::Signal::KILL);
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
    }
}

/// Configures a `std::process::Command` so the spawned child runs in its own isolated
/// POSIX process group (`CommandExt::process_group(0)` — 100% safe, zero `unsafe`).
pub fn configure_isolated_std_command(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// Queries the live start timestamp (seconds since UNIX epoch) of OS process `pid` via `sysinfo`.
#[must_use]
pub fn query_process_start_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let Ok(mut system) = System::new() else {
        return None;
    };
    let target = SysPid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(target)
        .filter(|proc_info| is_process_alive_status(proc_info.status()))
        .map(|proc_info| proc_info.start_time())
}

/// Builds a [`TrackedProcessRecord`] for a freshly spawned child PID by querying its OS start time.
#[must_use]
pub fn capture_process_record(
    pid: u32,
    command: Option<String>,
    agent_id: Option<String>,
    session_id: Option<String>,
    run_id: Option<String>,
) -> Option<TrackedProcessRecord> {
    let start_time_secs = query_process_start_time(pid)?;
    let mut record = TrackedProcessRecord::new(pid, start_time_secs);
    #[cfg(unix)]
    {
        record.pgid = query_unix_pgid(pid).or(Some(pid));
    }
    record.command = command;
    record.agent_id = agent_id;
    record.session_id = session_id;
    record.run_id = run_id;
    Some(record)
}

/// Checks whether a live `sysinfo` start timestamp matches a recorded process start timestamp
/// within [`START_TIME_TOLERANCE_SECS`], returning `false` on PID reuse or zero timestamps.
#[must_use]
pub const fn start_time_matches(recorded_secs: u64, live_secs: u64) -> bool {
    if recorded_secs == 0 || live_secs == 0 {
        return false;
    }
    recorded_secs.abs_diff(live_secs) <= START_TIME_TOLERANCE_SECS
}

/// Resolved command invocation produced by [`resolve_windows_shim_command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWindowsCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub used_cmd_wrapper: bool,
    pub unwrapped_shim: bool,
}

/// Resolves Windows `.cmd` / `.bat` command shims (such as npm/bun global CLI wrappers like
/// `claude.cmd`) either to their direct executable + script target (so the tracked PID is the
/// real Agent process rather than `cmd.exe`) or safely via `cmd.exe /D /S /C`.
///
/// Pure path and shim-content inspection so it is deterministically unit-testable on all platforms.
#[must_use]
pub fn resolve_windows_shim_command(program: &Path, args: &[OsString]) -> ResolvedWindowsCommand {
    let is_batch_shim = program
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));

    if !is_batch_shim {
        return ResolvedWindowsCommand {
            program: program.to_path_buf(),
            args: args.to_vec(),
            used_cmd_wrapper: false,
            unwrapped_shim: false,
        };
    }

    if let Ok(shim_text) = fs::read_to_string(program)
        && let Some(mut resolved) = parse_windows_cmd_shim(program, &shim_text)
    {
        resolved.args.extend(args.iter().cloned());
        return resolved;
    }

    let mut wrapped_args = Vec::with_capacity(args.len() + 4);
    wrapped_args.push(OsString::from("/D"));
    wrapped_args.push(OsString::from("/S"));
    wrapped_args.push(OsString::from("/C"));
    wrapped_args.push(program.as_os_str().to_os_string());
    wrapped_args.extend(args.iter().cloned());

    ResolvedWindowsCommand {
        program: PathBuf::from("cmd.exe"),
        args: wrapped_args,
        used_cmd_wrapper: true,
        unwrapped_shim: false,
    }
}

/// Attempts to unwrap standard npm/pnpm/bun `.cmd` shims of the form:
/// - `endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\node_modules\..." %*`
/// - `"%~dp0\node.exe"  "%~dp0\node_modules\...\cli.js" %*`
/// - `node "%~dp0\...\cli.js" %*`
fn parse_windows_cmd_shim(shim_path: &Path, content: &str) -> Option<ResolvedWindowsCommand> {
    let shim_dir = shim_path.parent()?;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || !line.contains("%*") {
            continue;
        }
        // Focus on the final command after any `&&` / `&` chaining on npm shim lines.
        let tail = line.rsplit('&').next()?.trim();
        let tokens = split_cmd_tokens(tail);
        if tokens.len() < 2 {
            continue;
        }
        let launcher = tokens.first()?;
        let script_token = tokens.get(1)?;
        if script_token == "%*" {
            continue;
        }

        let resolved_program = if launcher.eq_ignore_ascii_case("%_prog%")
            || launcher.eq_ignore_ascii_case("node")
            || launcher.eq_ignore_ascii_case("node.exe")
        {
            PathBuf::from("node.exe")
        } else if let Some(rel) = strip_dp0_prefix(launcher) {
            join_windows_relative(shim_dir, rel)
        } else {
            continue;
        };

        let resolved_script = if let Some(rel) = strip_dp0_prefix(script_token) {
            join_windows_relative(shim_dir, rel)
        } else {
            PathBuf::from(script_token)
        };

        let mut extra_args = vec![resolved_script.into_os_string()];
        for tok in tokens.iter().skip(2) {
            if tok == "%*" {
                break;
            }
            if let Some(rel) = strip_dp0_prefix(tok) {
                extra_args.push(join_windows_relative(shim_dir, rel).into_os_string());
            } else {
                extra_args.push(OsString::from(tok));
            }
        }

        return Some(ResolvedWindowsCommand {
            program: resolved_program,
            args: extra_args,
            used_cmd_wrapper: false,
            unwrapped_shim: true,
        });
    }
    None
}

fn strip_dp0_prefix(token: &str) -> Option<&str> {
    for prefix in ["%~dp0\\", "%~dp0/", "%dp0%\\", "%dp0%/"] {
        if token.len() >= prefix.len() && token[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return Some(&token[prefix.len()..]);
        }
    }
    None
}

fn join_windows_relative(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for segment in rel.split(['\\', '/']) {
        if !segment.is_empty() && segment != "." {
            out.push(segment);
        }
    }
    out
}

fn split_cmd_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Thread-safe registry persisting active Agent child process trees to
/// `<profileDir>/agent-processes.json`.
#[derive(Debug, Clone)]
pub struct ProcessTreeRegistry {
    profile_dir: PathBuf,
    file_lock: Arc<Mutex<()>>,
}

impl ProcessTreeRegistry {
    /// Creates a registry storing its snapshot at `<profile_dir>/agent-processes.json`.
    #[must_use]
    pub fn new(profile_dir: impl Into<PathBuf>) -> Self {
        Self {
            profile_dir: profile_dir.into(),
            file_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Returns the path to `<profileDir>/agent-processes.json`.
    #[must_use]
    pub fn snapshot_path(&self) -> PathBuf {
        self.profile_dir.join(AGENT_PROCESSES_FILE_NAME)
    }

    /// Reads the current snapshot from disk (returning an empty snapshot if absent).
    pub fn list_tracked(&self) -> Result<Vec<TrackedProcessRecord>, ProcessTreeError> {
        let _guard = self
            .file_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (snapshot, _) = read_snapshot(&self.snapshot_path())?;
        Ok(snapshot.processes)
    }

    /// Atomically registers (or updates) a spawned Agent process tree in `agent-processes.json`.
    pub fn register_process(&self, record: TrackedProcessRecord) -> Result<(), ProcessTreeError> {
        let _guard = self
            .file_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ensure_profile_dir(&self.profile_dir)?;
        let path = self.snapshot_path();
        let (mut snapshot, _) = read_snapshot(&path)?;
        snapshot
            .processes
            .retain(|existing| existing.pid != record.pid);
        snapshot.processes.push(record);
        snapshot.updated_at = now_utc_iso8601();
        write_snapshot(&path, &snapshot)
    }

    /// Atomically removes a process entry matching `(pid, start_time_secs)` from `agent-processes.json`.
    pub fn unregister_process(
        &self,
        pid: u32,
        start_time_secs: u64,
    ) -> Result<bool, ProcessTreeError> {
        let _guard = self
            .file_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = self.snapshot_path();
        let (mut snapshot, _) = read_snapshot(&path)?;
        let before = snapshot.processes.len();
        snapshot.processes.retain(|existing| {
            !(existing.pid == pid && start_time_matches(existing.start_time_secs, start_time_secs))
        });
        let removed = snapshot.processes.len() < before;
        if removed {
            snapshot.updated_at = now_utc_iso8601();
            write_snapshot(&path, &snapshot)?;
        }
        Ok(removed)
    }

    /// Terminates a tracked process tree (`SIGTERM` -> `grace` -> `SIGKILL` on Unix;
    /// `taskkill /T /F /PID` on Windows) and removes it from `agent-processes.json`.
    pub async fn terminate_and_unregister(
        &self,
        pid: u32,
        start_time_secs: u64,
        pgid: Option<u32>,
        grace: Duration,
    ) -> Result<TerminateOutcome, ProcessTreeError> {
        let outcome = terminate_process_tree(pid, start_time_secs, pgid, grace).await?;
        let _ = self.unregister_process(pid, start_time_secs)?;
        Ok(outcome)
    }

    /// Terminates all currently tracked Agent process trees (used during graceful host shutdown).
    pub async fn terminate_all(&self, grace: Duration) -> Result<SweepReport, ProcessTreeError> {
        sweep_orphaned_processes_with_grace(&self.profile_dir, grace).await
    }
}

/// Stage-2 startup orphan process tree sweep (RFC 02 §2.3 & §5.1).
///
/// Reads `<profile_dir>/agent-processes.json`, verifies every recorded PID against its
/// recorded `start_time_secs` via `sysinfo` to prevent PID-reuse mistakes, terminates any
/// surviving orphaned Agent process trees (`SIGTERM` -> 3s -> `SIGKILL` on Unix;
/// `taskkill /T /F /PID` on Windows), and atomically updates `agent-processes.json`.
pub async fn sweep_orphaned_processes(profile_dir: &Path) -> Result<SweepReport, ProcessTreeError> {
    sweep_orphaned_processes_with_grace(profile_dir, DEFAULT_TERMINATE_GRACE).await
}

/// Same as [`sweep_orphaned_processes`], allowing an explicit termination grace duration
/// (useful for fast deterministic integration tests).
pub async fn sweep_orphaned_processes_with_grace(
    profile_dir: &Path,
    grace: Duration,
) -> Result<SweepReport, ProcessTreeError> {
    let snapshot_path = profile_dir.join(AGENT_PROCESSES_FILE_NAME);
    if !snapshot_path.exists() {
        return Ok(SweepReport::default());
    }

    let (snapshot, recovered_corrupt) = read_snapshot(&snapshot_path)?;
    let mut report = SweepReport {
        recovered_corrupt_snapshot: recovered_corrupt,
        ..SweepReport::default()
    };

    if snapshot.processes.is_empty() {
        if recovered_corrupt {
            ensure_profile_dir(profile_dir)?;
            write_snapshot(&snapshot_path, &AgentProcessesSnapshot::default())?;
        }
        return Ok(report);
    }

    let mut remaining = Vec::new();
    for entry in snapshot.processes {
        match terminate_process_tree(entry.pid, entry.start_time_secs, entry.pgid, grace).await {
            Ok(TerminateOutcome::TerminatedGracefully) => {
                report.terminated_gracefully.push(entry.pid);
            }
            Ok(TerminateOutcome::KilledForcibly) => {
                report.killed_forcibly.push(entry.pid);
            }
            Ok(TerminateOutcome::AlreadyExited) => {
                report.already_exited.push(entry.pid);
            }
            Ok(TerminateOutcome::SkippedPidReused) => {
                warn!(
                    pid = entry.pid,
                    recorded_start_time = entry.start_time_secs,
                    "skipping orphan sweep for pid whose start_time no longer matches (PID reused)"
                );
                report.skipped_pid_reused.push(entry.pid);
            }
            Ok(TerminateOutcome::SkippedProtected) => {
                warn!(
                    pid = entry.pid,
                    "skipping orphan sweep for protected pid/process group"
                );
                report.skipped_protected.push(entry.pid);
            }
            Err(err) => {
                warn!(
                    pid = entry.pid,
                    error = %err,
                    "failed to terminate tracked orphan process tree"
                );
                report.failed.push(entry.pid);
                remaining.push(entry);
            }
        }
    }

    ensure_profile_dir(profile_dir)?;
    let updated = AgentProcessesSnapshot {
        version: AGENT_PROCESSES_SNAPSHOT_VERSION,
        updated_at: now_utc_iso8601(),
        processes: remaining,
    };
    write_snapshot(&snapshot_path, &updated)?;

    Ok(report)
}

/// Terminates a single tracked process tree safely after verifying PID + start timestamp.
pub async fn terminate_process_tree(
    pid: u32,
    start_time_secs: u64,
    pgid: Option<u32>,
    grace: Duration,
) -> Result<TerminateOutcome, ProcessTreeError> {
    if pid <= 1 || pid == std::process::id() {
        return Ok(TerminateOutcome::SkippedProtected);
    }

    #[cfg(unix)]
    {
        terminate_unix_process_tree(pid, start_time_secs, pgid, grace).await
    }

    #[cfg(windows)]
    {
        let _ = pgid;
        terminate_windows_process_tree(pid, start_time_secs, grace).await
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (start_time_secs, pgid, grace);
        Ok(TerminateOutcome::AlreadyExited)
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_stat_pgid(stat_content: &str) -> Option<u32> {
    // Format: `<pid> (<comm>) <state> <ppid> <pgrp> ...`
    // `<comm>` may contain spaces or `)`, while all trailing fields are numeric/single-char,
    // so anchoring on the last `)` unambiguously locates `<state>`.
    let after_comm = stat_content.rsplit_once(')')?.1;
    let mut fields = after_comm.split_ascii_whitespace();
    let _state = fields.next()?;
    let _ppid = fields.next()?;
    let pgrp: i32 = fields.next()?.parse().ok()?;
    if pgrp <= 0 {
        return None;
    }
    u32::try_from(pgrp).ok()
}

#[cfg(target_os = "linux")]
fn query_unix_pgid(pid: u32) -> Option<u32> {
    // Read `pgrp` from `/proc/<pid>/stat` instead of calling `rustix::process::getpgid(Some(pid))`.
    // Linux kernel threads (e.g. `kthreadd` PID 2, `kworker/*`) legitimately have `pgid == 0`,
    // which panics on `debug_assert!(pgid > 0)` inside `rustix`'s `linux_raw` backend and would
    // construct an invalid zero `NonZeroI32` in release builds.
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_linux_proc_stat_pgid(&stat)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn query_unix_pgid(pid: u32) -> Option<u32> {
    let raw = i32::try_from(pid).ok()?;
    if raw <= 0 {
        return None;
    }
    let rustix_pid = rustix::process::Pid::from_raw(raw)?;
    let pgid = rustix::process::getpgid(Some(rustix_pid)).ok()?;
    u32::try_from(pgid.as_raw_pid()).ok()
}

#[cfg(unix)]
fn current_host_pgid() -> Option<rustix::process::Pid> {
    rustix::process::getpgid(None).ok()
}

fn is_process_alive_status(status: ProcessStatus) -> bool {
    !matches!(status, ProcessStatus::Zombie | ProcessStatus::Dead)
}

#[cfg(any(unix, windows))]
fn refresh_all_processes() -> Result<System, ProcessTreeError> {
    let mut system = System::new().map_err(|err| ProcessTreeError::Inspect {
        message: err.to_string(),
    })?;
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    Ok(system)
}

#[cfg(unix)]
struct UnixTargetSet {
    /// Process groups safe to signal with `kill_process_group`.
    pgids: HashSet<rustix::process::Pid>,
    /// Individual PIDs (root + descendants) to check for liveness and signal directly if needed.
    pids: HashSet<u32>,
}

#[cfg(unix)]
fn collect_unix_targets(
    system: &System,
    root_pid: u32,
    recorded_start_time_secs: u64,
    recorded_pgid: Option<u32>,
    host_pid: u32,
    host_pgid: Option<rustix::process::Pid>,
) -> Result<Option<UnixTargetSet>, TerminateOutcome> {
    if recorded_start_time_secs == 0 {
        return Err(TerminateOutcome::SkippedPidReused);
    }

    let root_sys_pid = SysPid::from_u32(root_pid);
    let mut pids = HashSet::new();
    let mut pgids = HashSet::new();

    if let Some(root_proc) = system.process(root_sys_pid) {
        let live_start = root_proc.start_time();
        if !start_time_matches(recorded_start_time_secs, live_start) {
            return Err(TerminateOutcome::SkippedPidReused);
        }

        if is_process_alive_status(root_proc.status()) {
            pids.insert(root_pid);
        }
    }

    // Build parent -> children index so we capture the entire descendant tree,
    // including any children that created new process groups (escaped `pgid`).
    let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for (sys_pid, proc_info) in system.processes() {
        if !is_process_alive_status(proc_info.status()) {
            continue;
        }
        if let Some(parent_sys) = proc_info.parent() {
            children_by_parent
                .entry(parent_sys.as_u32())
                .or_default()
                .push(sys_pid.as_u32());
        }
    }

    let mut queue = VecDeque::new();
    queue.push_back(root_pid);
    let mut visited = HashSet::new();
    visited.insert(root_pid);
    while let Some(current) = queue.pop_front() {
        if let Some(children) = children_by_parent.get(&current) {
            for &child_pid in children {
                if child_pid > 1 && child_pid != host_pid && visited.insert(child_pid) {
                    pids.insert(child_pid);
                    queue.push_back(child_pid);
                }
            }
        }
    }

    // Also inspect processes that still belong to the recorded process group even if the
    // root leader already exited and children were reparented to PID 1.
    let expected_pgid = recorded_pgid.unwrap_or(root_pid);
    if expected_pgid > 1
        && expected_pgid != host_pid
        && host_pgid.is_none_or(|hp| hp.as_raw_pid() as u32 != expected_pgid)
        && let Ok(raw_pgid) = i32::try_from(expected_pgid)
        && let Some(rustix_expected_pgid) = rustix::process::Pid::from_raw(raw_pgid)
        && !rustix_expected_pgid.is_init()
    {
        for (sys_pid, proc_info) in system.processes() {
            let candidate_pid = sys_pid.as_u32();
            if candidate_pid <= 1
                || candidate_pid == host_pid
                || !is_process_alive_status(proc_info.status())
            {
                continue;
            }
            if proc_info.start_time()
                >= recorded_start_time_secs.saturating_sub(START_TIME_TOLERANCE_SECS)
                && query_unix_pgid(candidate_pid) == Some(expected_pgid)
            {
                pids.insert(candidate_pid);
                pgids.insert(rustix_expected_pgid);
            }
        }
    }

    // Collect every unique non-protected PGID across the collected live PIDs.
    for &pid in &pids {
        if let Some(pgid_u32) = query_unix_pgid(pid)
            && pgid_u32 > 1
            && let Ok(raw) = i32::try_from(pgid_u32)
            && let Some(rustix_pgid) = rustix::process::Pid::from_raw(raw)
            && !rustix_pgid.is_init()
            && host_pgid.is_none_or(|hp| hp != rustix_pgid)
        {
            pgids.insert(rustix_pgid);
        }
    }

    if pids.is_empty() && pgids.is_empty() {
        return Ok(None);
    }

    Ok(Some(UnixTargetSet { pgids, pids }))
}

#[cfg(unix)]
fn send_unix_signal(targets: &UnixTargetSet, signal: rustix::process::Signal) {
    let host_pid = std::process::id();
    let host_pgid = current_host_pgid();

    for &pgid in &targets.pgids {
        if pgid.is_init() || host_pgid.is_some_and(|hp| hp == pgid) {
            continue;
        }
        if let Err(err) = rustix::process::kill_process_group(pgid, signal) {
            debug!(
                pgid = pgid.as_raw_pid(),
                signal = ?signal,
                error = %err,
                "kill_process_group returned non-fatal error"
            );
        }
    }

    for &pid in &targets.pids {
        if pid <= 1 || pid == host_pid {
            continue;
        }
        if let Ok(raw) = i32::try_from(pid)
            && let Some(rustix_pid) = rustix::process::Pid::from_raw(raw)
            && !rustix_pid.is_init()
            && let Err(err) = rustix::process::kill_process(rustix_pid, signal)
        {
            debug!(
                pid,
                signal = ?signal,
                error = %err,
                "kill_process returned non-fatal error"
            );
        }
    }
}

#[cfg(unix)]
fn any_unix_targets_alive(targets: &UnixTargetSet) -> Result<bool, ProcessTreeError> {
    let mut system = System::new().map_err(|err| ProcessTreeError::Inspect {
        message: err.to_string(),
    })?;
    let sys_pids: Vec<SysPid> = targets.pids.iter().map(|&p| SysPid::from_u32(p)).collect();
    if !sys_pids.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&sys_pids),
            true,
            ProcessRefreshKind::nothing(),
        );
        for &pid in &targets.pids {
            if let Some(proc_info) = system.process(SysPid::from_u32(pid))
                && is_process_alive_status(proc_info.status())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(unix)]
async fn terminate_unix_process_tree(
    root_pid: u32,
    recorded_start_time_secs: u64,
    recorded_pgid: Option<u32>,
    grace: Duration,
) -> Result<TerminateOutcome, ProcessTreeError> {
    let host_pid = std::process::id();
    let host_pgid = current_host_pgid();

    let system = refresh_all_processes()?;
    let initial_targets = match collect_unix_targets(
        &system,
        root_pid,
        recorded_start_time_secs,
        recorded_pgid,
        host_pid,
        host_pgid,
    ) {
        Ok(Some(targets)) => targets,
        Ok(None) => return Ok(TerminateOutcome::AlreadyExited),
        Err(early_outcome) => return Ok(early_outcome),
    };

    send_unix_signal(&initial_targets, rustix::process::Signal::TERM);

    let deadline = Instant::now() + grace;
    loop {
        if !any_unix_targets_alive(&initial_targets)? {
            return Ok(TerminateOutcome::TerminatedGracefully);
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let sleep_for = (deadline - now).min(TERMINATE_POLL_INTERVAL);
        tokio::time::sleep(sleep_for).await;
    }

    // Re-scan before escalating to SIGKILL in case new children spawned while shutting down.
    let system_after = refresh_all_processes()?;
    let escalation_targets = match collect_unix_targets(
        &system_after,
        root_pid,
        recorded_start_time_secs,
        recorded_pgid,
        host_pid,
        host_pgid,
    ) {
        Ok(Some(targets)) => targets,
        Ok(None) => return Ok(TerminateOutcome::TerminatedGracefully),
        Err(_) => return Ok(TerminateOutcome::TerminatedGracefully),
    };

    send_unix_signal(&escalation_targets, rustix::process::Signal::KILL);

    // Give the kernel a brief window to reap processes after SIGKILL.
    let kill_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < kill_deadline {
        if !any_unix_targets_alive(&escalation_targets)? {
            break;
        }
        tokio::time::sleep(TERMINATE_POLL_INTERVAL).await;
    }

    Ok(TerminateOutcome::KilledForcibly)
}

#[cfg(windows)]
fn collect_windows_targets(
    system: &System,
    root_pid: u32,
    recorded_start_time_secs: u64,
    host_pid: u32,
) -> Result<Vec<u32>, TerminateOutcome> {
    if recorded_start_time_secs == 0 {
        return Err(TerminateOutcome::SkippedPidReused);
    }

    let root_sys_pid = SysPid::from_u32(root_pid);
    let mut targets = Vec::new();

    if let Some(root_proc) = system.process(root_sys_pid) {
        let live_start = root_proc.start_time();
        if !start_time_matches(recorded_start_time_secs, live_start) {
            return Err(TerminateOutcome::SkippedPidReused);
        }
        if is_process_alive_status(root_proc.status()) {
            targets.push(root_pid);
        }
    }

    let min_child_start = recorded_start_time_secs.saturating_sub(START_TIME_TOLERANCE_SECS);
    let mut children_by_parent: HashMap<u32, Vec<(u32, u64)>> = HashMap::new();
    for (sys_pid, proc_info) in system.processes() {
        if !is_process_alive_status(proc_info.status()) {
            continue;
        }
        if let Some(parent_sys) = proc_info.parent() {
            children_by_parent
                .entry(parent_sys.as_u32())
                .or_default()
                .push((sys_pid.as_u32(), proc_info.start_time()));
        }
    }

    // On Windows, `InheritedFromUniqueProcessId` persists even after the parent exits, so a BFS
    // from `root_pid` discovers orphaned descendants as well. Guard against parent-PID reuse by
    // requiring each descendant's start_time to be >= root's recorded start_time (minus tolerance).
    let mut queue = VecDeque::new();
    queue.push_back(root_pid);
    let mut visited = HashSet::new();
    visited.insert(root_pid);
    while let Some(current) = queue.pop_front() {
        if let Some(children) = children_by_parent.get(&current) {
            for &(child_pid, child_start) in children {
                if child_pid > 4
                    && child_pid != host_pid
                    && child_start >= min_child_start
                    && visited.insert(child_pid)
                {
                    targets.push(child_pid);
                    queue.push_back(child_pid);
                }
            }
        }
    }

    Ok(targets)
}

#[cfg(windows)]
fn any_windows_targets_alive(
    targets: &[u32],
    root_pid: u32,
    recorded_start_time_secs: u64,
) -> Result<bool, ProcessTreeError> {
    if targets.is_empty() {
        return Ok(false);
    }
    let mut system = System::new().map_err(|err| ProcessTreeError::Inspect {
        message: err.to_string(),
    })?;
    let sys_pids: Vec<SysPid> = targets.iter().map(|&p| SysPid::from_u32(p)).collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&sys_pids),
        true,
        ProcessRefreshKind::nothing(),
    );
    let min_child_start = recorded_start_time_secs.saturating_sub(START_TIME_TOLERANCE_SECS);
    for &target_pid in targets {
        if let Some(proc_info) = system.process(SysPid::from_u32(target_pid))
            && is_process_alive_status(proc_info.status())
        {
            let live_start = proc_info.start_time();
            let belongs_to_tree = if target_pid == root_pid {
                start_time_matches(recorded_start_time_secs, live_start)
            } else {
                live_start >= min_child_start
            };
            if belongs_to_tree {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(windows)]
async fn run_windows_taskkill(targets: &[u32], force: bool) -> Result<(), ProcessTreeError> {
    for &target_pid in targets {
        let pid_str = target_pid.to_string();
        let mut args = vec!["/T"];
        if force {
            args.push("/F");
        }
        args.push("/PID");
        args.push(&pid_str);

        let output = tokio::process::Command::new("taskkill")
            .args(&args)
            .output()
            .await
            .map_err(|err| ProcessTreeError::Terminate {
                pid: target_pid,
                message: format!(
                    "failed to execute taskkill {}: {err}",
                    if force { "/T /F" } else { "/T" }
                ),
            })?;
        debug!(
            pid = target_pid,
            force,
            status = ?output.status,
            "issued Windows taskkill"
        );
    }
    Ok(())
}

#[cfg(windows)]
async fn terminate_windows_process_tree(
    pid: u32,
    recorded_start_time_secs: u64,
    grace: Duration,
) -> Result<TerminateOutcome, ProcessTreeError> {
    let host_pid = std::process::id();
    let system = refresh_all_processes()?;
    let initial_targets =
        match collect_windows_targets(&system, pid, recorded_start_time_secs, host_pid) {
            Ok(targets) if targets.is_empty() => return Ok(TerminateOutcome::AlreadyExited),
            Ok(targets) => targets,
            Err(early_outcome) => return Ok(early_outcome),
        };

    // Graceful tree termination first (`taskkill /T /PID <pid>`).
    run_windows_taskkill(&initial_targets, false).await?;

    let deadline = Instant::now() + grace;
    loop {
        if !any_windows_targets_alive(&initial_targets, pid, recorded_start_time_secs)? {
            return Ok(TerminateOutcome::TerminatedGracefully);
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let sleep_for = (deadline - now).min(TERMINATE_POLL_INTERVAL);
        tokio::time::sleep(sleep_for).await;
    }

    // Re-scan before escalating to forced kill in case new descendants spawned or root exited
    // while grandchildren survived.
    let system_after = refresh_all_processes()?;
    let mut escalation_targets =
        collect_windows_targets(&system_after, pid, recorded_start_time_secs, host_pid)
            .unwrap_or_default();
    let min_child_start = recorded_start_time_secs.saturating_sub(START_TIME_TOLERANCE_SECS);
    for &prev_pid in &initial_targets {
        if escalation_targets.contains(&prev_pid) {
            continue;
        }
        if let Some(proc_info) = system_after.process(SysPid::from_u32(prev_pid))
            && is_process_alive_status(proc_info.status())
        {
            let live_start = proc_info.start_time();
            let belongs = if prev_pid == pid {
                start_time_matches(recorded_start_time_secs, live_start)
            } else {
                live_start >= min_child_start
            };
            if belongs {
                escalation_targets.push(prev_pid);
            }
        }
    }

    if escalation_targets.is_empty() {
        return Ok(TerminateOutcome::TerminatedGracefully);
    }

    // Escalate to forced tree kill (`taskkill /T /F /PID <pid>`).
    run_windows_taskkill(&escalation_targets, true).await?;

    let kill_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < kill_deadline {
        if !any_windows_targets_alive(&escalation_targets, pid, recorded_start_time_secs)? {
            break;
        }
        tokio::time::sleep(TERMINATE_POLL_INTERVAL).await;
    }

    Ok(TerminateOutcome::KilledForcibly)
}

fn read_snapshot(path: &Path) -> Result<(AgentProcessesSnapshot, bool), ProcessTreeError> {
    let raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok((AgentProcessesSnapshot::default(), false));
        }
        Err(source) => {
            return Err(ProcessTreeError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    match serde_json::from_slice::<AgentProcessesSnapshot>(&raw) {
        Ok(snapshot) => Ok((snapshot, false)),
        Err(err) => {
            warn!(
                path = %path.display(),
                error = %err,
                "corrupt agent-processes.json detected; resetting to empty snapshot"
            );
            Ok((AgentProcessesSnapshot::default(), true))
        }
    }
}

fn write_snapshot(path: &Path, snapshot: &AgentProcessesSnapshot) -> Result<(), ProcessTreeError> {
    let mut bytes = serde_json::to_vec_pretty(snapshot).map_err(ProcessTreeError::Serialize)?;
    bytes.push(b'\n');
    write_private_file_atomic(path, &bytes).map_err(|source| ProcessTreeError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn now_utc_iso8601() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_time_matching_tolerates_tick_jitter_and_rejects_pid_reuse() {
        assert!(start_time_matches(1_700_000_000, 1_700_000_000));
        assert!(start_time_matches(1_700_000_000, 1_700_000_002));
        assert!(start_time_matches(1_700_000_002, 1_700_000_000));
        assert!(!start_time_matches(1_700_000_000, 1_700_000_010));
        assert!(!start_time_matches(0, 1_700_000_000));
        assert!(!start_time_matches(1_700_000_000, 0));
    }

    #[test]
    fn windows_cmd_shim_resolution_unwraps_npm_shim_and_falls_back_to_cmd_exe() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Non-cmd binary passes through untouched.
        let exe = dir.path().join("claude.exe");
        let direct = resolve_windows_shim_command(&exe, &[OsString::from("--version")]);
        assert_eq!(direct.program, exe);
        assert_eq!(direct.args, vec![OsString::from("--version")]);
        assert!(!direct.used_cmd_wrapper);
        assert!(!direct.unwrapped_shim);

        // Standard npm .cmd shim unwraps to node.exe + script path.
        let npm_shim = dir.path().join("claude.cmd");
        fs::write(
            &npm_shim,
            "@ECHO off\r\nGOTO start\r\n:start\r\nSET _prog=node\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*\r\n",
        )
        .expect("write npm shim");
        let unwrapped = resolve_windows_shim_command(&npm_shim, &[OsString::from("-p")]);
        assert_eq!(unwrapped.program, PathBuf::from("node.exe"));
        assert!(!unwrapped.used_cmd_wrapper);
        assert!(unwrapped.unwrapped_shim);
        assert_eq!(
            unwrapped.args,
            vec![
                dir.path()
                    .join("node_modules")
                    .join("@anthropic-ai")
                    .join("claude-code")
                    .join("cli.js")
                    .into_os_string(),
                OsString::from("-p"),
            ]
        );

        // Arbitrary batch script falls back to cmd.exe /D /S /C.
        let custom_bat = dir.path().join("custom.bat");
        fs::write(&custom_bat, "@echo off\r\necho hello\r\n").expect("write custom bat");
        let wrapped = resolve_windows_shim_command(&custom_bat, &[OsString::from("arg1")]);
        assert_eq!(wrapped.program, PathBuf::from("cmd.exe"));
        assert!(wrapped.used_cmd_wrapper);
        assert!(!wrapped.unwrapped_shim);
        assert_eq!(wrapped.args[0], OsString::from("/D"));
        assert_eq!(wrapped.args[1], OsString::from("/S"));
        assert_eq!(wrapped.args[2], OsString::from("/C"));
        assert_eq!(wrapped.args[3], custom_bat.into_os_string());
        assert_eq!(wrapped.args[4], OsString::from("arg1"));
    }

    #[test]
    fn parse_linux_proc_stat_pgid_handles_kernel_threads_and_parentheses() {
        assert_eq!(
            parse_linux_proc_stat_pgid("1234 (python3) S 1000 1234 1000 0 -1"),
            Some(1234)
        );
        assert_eq!(
            parse_linux_proc_stat_pgid("42 (worker (foo) bar) R 1 42 42 0 -1"),
            Some(42)
        );
        // Kernel threads (such as kthreadd PID 2) report pgrp = 0 and must return None.
        assert_eq!(
            parse_linux_proc_stat_pgid("2 (kthreadd) S 0 0 0 0 -1"),
            None
        );
        assert_eq!(parse_linux_proc_stat_pgid("99 (bad) S 1 -1 0"), None);
        assert_eq!(parse_linux_proc_stat_pgid("malformed"), None);
    }
}
