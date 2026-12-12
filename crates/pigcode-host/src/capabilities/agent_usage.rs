//! Per-Agent subscription quota / rate-limit probing (`agent.usageCheck`), live Claude
//! `rate_limit_event` ingestion, and bounded local Claude JSONL usage scanning.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use pigcode_protocol::domain::{
    AgentAuthState, AgentInstanceUsageSnapshot, AgentLocalUsageSummary, AgentModelUsageSummary,
    AgentUsageLimits, AgentUsageUnavailableReason, AgentUsageWindow, AgentUsageWindowKind,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::process::Command;
use uuid::Uuid;

use crate::agents::acp::catalog::resolve_executable;
use crate::agents::adapter::AgentLaunchConfig;
use crate::agents::claude::detect::{BinaryResolution, resolve_claude_binary};
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, capture_process_record,
    configure_isolated_command, resolve_windows_shim_command, terminate_process_tree,
};
use crate::capabilities::{
    ANTIGRAVITY_APP_DATA_DIR, ANTIGRAVITY_OAUTH_TOKEN_FILE, ANTIGRAVITY_SSH_CONNECTION_TRICK,
    ANTIGRAVITY_STRIP_ENV_VARS, InstanceProviderKind, UsageSyncRoots, UsageSyncTarget,
    UsageSyncThrottle, send_http_request, sync_external_usage_sources,
};
use crate::config::{ensure_private_dir, write_private_file_atomic};
use crate::storage::{
    MAX_BY_MODEL_SUMMARY, ROLLING_DAY_MS, ROLLING_WEEK_MS, StorageHandle, usage::round_usd,
};

/// Default in-memory TTL (`2m`) for probed remote rate-limit windows.
pub const DEFAULT_USAGE_CACHE_TTL: Duration = Duration::from_secs(120);

/// Default TTL (`60s`) for bounded local Claude `.jsonl` usage scans.
pub const CLAUDE_JSONL_CACHE_TTL: Duration = Duration::from_secs(60);

/// Timeout (`15s`) for `agy usage --json`.
pub const ANTIGRAVITY_USAGE_TIMEOUT: Duration = Duration::from_secs(15);

/// Timeout (`8s`) for ephemeral Claude `control_request(get_usage)` probe.
pub const CLAUDE_USAGE_TIMEOUT: Duration = Duration::from_secs(8);

/// Timeout (`8s`) for ephemeral `codex app-server` `account/rateLimits/read` probe.
pub const CODEX_USAGE_TIMEOUT: Duration = Duration::from_secs(8);

/// Default OpenCode Go subscription usage endpoint (`GET` with `Authorization: Bearer <key>`).
pub const DEFAULT_OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";

/// Timeout (`6s`) for OpenCode Go HTTPS usage check.
pub const OPENCODE_USAGE_TIMEOUT: Duration = Duration::from_secs(6);

/// Max bytes (`1 MiB`) read from `<data_home>/opencode/auth.json`.
const MAX_OPENCODE_AUTH_FILE_BYTES: u64 = 1024 * 1024;

/// Hard cap on newest Claude `.jsonl` session files scanned per directory.
pub const MAX_CLAUDE_JSONL_FILES: usize = 100;

/// Hard cap (`16 MiB`) on total bytes read across Claude `.jsonl` files in one scan.
pub const MAX_CLAUDE_JSONL_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Hard cap (`512 KiB`) per line / stdout buffer read from usage probe subprocesses.
const MAX_PROBE_OUTPUT_BYTES: usize = 512 * 1024;

/// Configurable timeouts, cache TTLs, and optional CLI/directory overrides (for offline tests).
#[derive(Debug, Clone)]
pub struct AgentUsageConfig {
    pub cache_ttl: Duration,
    pub jsonl_cache_ttl: Duration,
    pub antigravity_timeout: Duration,
    pub claude_timeout: Duration,
    pub codex_timeout: Duration,
    pub opencode_timeout: Duration,
    pub opencode_usage_url: String,
    pub claude_native_dir: Option<PathBuf>,
    pub codex_native_dir: Option<PathBuf>,
    pub opencode_native_data_dir: Option<PathBuf>,
    pub gemini_native_dir: Option<PathBuf>,
    pub inherit_process_opencode_env: bool,
    pub claude_cli_override: Option<PathBuf>,
    pub codex_cli_override: Option<PathBuf>,
    pub agy_cli_override: Option<PathBuf>,
}

impl Default for AgentUsageConfig {
    fn default() -> Self {
        Self {
            cache_ttl: DEFAULT_USAGE_CACHE_TTL,
            jsonl_cache_ttl: CLAUDE_JSONL_CACHE_TTL,
            antigravity_timeout: ANTIGRAVITY_USAGE_TIMEOUT,
            claude_timeout: CLAUDE_USAGE_TIMEOUT,
            codex_timeout: CODEX_USAGE_TIMEOUT,
            opencode_timeout: OPENCODE_USAGE_TIMEOUT,
            opencode_usage_url: DEFAULT_OPENCODE_GO_USAGE_URL.to_owned(),
            claude_native_dir: default_home_dir().map(|h| h.join(".claude")),
            codex_native_dir: default_home_dir().map(|h| h.join(".codex")),
            opencode_native_data_dir: default_opencode_data_dir(),
            gemini_native_dir: std::env::var_os("GEMINI_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| default_home_dir().map(|h| h.join(".gemini"))),
            inherit_process_opencode_env: true,
            claude_cli_override: None,
            codex_cli_override: None,
            agy_cli_override: None,
        }
    }
}

/// Resolved per-instance launch & authentication metadata passed to [`AgentUsageManager`].
#[derive(Debug, Clone)]
pub struct AgentUsageProbeTarget {
    pub instance_id: String,
    pub agent_id: String,
    pub provider: InstanceProviderKind,
    pub binary_path: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub shadow_home: Option<PathBuf>,
    pub auth_method_id: Option<String>,
    pub auth_state: Option<AgentAuthState>,
    pub auth_fingerprint: String,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub has_api_key_auth: bool,
}

#[derive(Debug, Clone)]
struct CachedLimitsEntry {
    auth_fingerprint: String,
    limits: AgentUsageLimits,
    fetched_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedJsonlEntry {
    summary: AgentLocalUsageSummary,
    scanned_at: Instant,
}

struct AgentUsageManagerInner {
    effective_path: Option<OsString>,
    process_tree: ProcessTreeRegistry,
    config: AgentUsageConfig,
    limits_cache: StdMutex<HashMap<String, CachedLimitsEntry>>,
    jsonl_cache: StdMutex<HashMap<PathBuf, CachedJsonlEntry>>,
    sync_throttle: UsageSyncThrottle,
}

/// Manages per-Agent subscription quota probing (`agent.usageCheck`), live rate-limit ingestion,
/// and merged local token/cost telemetry.
#[derive(Clone)]
pub struct AgentUsageManager {
    inner: Arc<AgentUsageManagerInner>,
}

impl std::fmt::Debug for AgentUsageManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentUsageManager")
            .field("config", &self.inner.config)
            .finish()
    }
}

impl AgentUsageManager {
    /// Creates an [`AgentUsageManager`] with default timeouts and native CLI scan roots.
    #[must_use]
    pub fn new(effective_path: Option<OsString>, process_tree: ProcessTreeRegistry) -> Self {
        Self::with_config(effective_path, process_tree, AgentUsageConfig::default())
    }

    /// Creates an [`AgentUsageManager`] with custom configuration (used in tests).
    #[must_use]
    pub fn with_config(
        effective_path: Option<OsString>,
        process_tree: ProcessTreeRegistry,
        config: AgentUsageConfig,
    ) -> Self {
        Self {
            inner: Arc::new(AgentUsageManagerInner {
                effective_path,
                process_tree,
                config,
                limits_cache: StdMutex::new(HashMap::new()),
                jsonl_cache: StdMutex::new(HashMap::new()),
                sync_throttle: UsageSyncThrottle::new(),
            }),
        }
    }

    /// Synchronously returns unexpired cached [`AgentUsageLimits`] for `instance_id` without
    /// spawning any subprocess or performing network I/O (used by `agent.list`).
    #[must_use]
    pub fn get_cached_limits(
        &self,
        instance_id: &str,
        expected_fingerprint: Option<&str>,
    ) -> Option<AgentUsageLimits> {
        let ttl = self.inner.config.cache_ttl;
        let guard = self
            .inner
            .limits_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.get(instance_id)?;
        if entry.fetched_at.elapsed() >= ttl {
            return None;
        }
        if let Some(fp) = expected_fingerprint
            && !entry.auth_fingerprint.is_empty()
            && entry.auth_fingerprint != fp
        {
            return None;
        }
        Some(entry.limits.clone())
    }

    /// Updates cached rate-limit windows for `instance_id` in real time when a live Claude turn
    /// emits a `rate_limit_event`.
    pub fn ingest_live_rate_limit(
        &self,
        instance_id: &str,
        window: AgentUsageWindow,
        plan: Option<String>,
    ) {
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self
            .inner
            .limits_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let entry = guard
            .entry(instance_id.to_owned())
            .or_insert_with(|| CachedLimitsEntry {
                auth_fingerprint: String::new(),
                limits: AgentUsageLimits {
                    checked_at_ms: now_ms,
                    windows: Vec::new(),
                    plan: None,
                    unavailable_reason: None,
                    message: None,
                },
                fetched_at: Instant::now(),
            });

        entry.fetched_at = Instant::now();
        entry.limits.checked_at_ms = now_ms;
        entry.limits.unavailable_reason = None;
        entry.limits.message = None;
        if let Some(p) = plan {
            entry.limits.plan = Some(p);
        }
        if let Some(existing) = entry.limits.windows.iter_mut().find(|w| w.id == window.id) {
            *existing = window;
        } else {
            entry.limits.windows.push(window);
        }
    }

    /// Invalidates cached usage limits for a single instance (e.g. after auth login/logout).
    pub fn invalidate_instance(&self, instance_id: &str) {
        let mut guard = self
            .inner
            .limits_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(instance_id);
    }

    /// Incrementally synchronizes external CLI session logs (Claude `.jsonl`, OpenCode
    /// `opencode.db`, Codex `sessions/**/*.jsonl`) into Host SQLite using this manager's
    /// configured native scan roots and throttle.
    pub async fn sync_external_usage(
        &self,
        targets: &[UsageSyncTarget],
        storage: &StorageHandle,
        force_sync: bool,
    ) -> i64 {
        let roots = UsageSyncRoots {
            claude_native_dir: self.inner.config.claude_native_dir.clone(),
            codex_native_dir: self.inner.config.codex_native_dir.clone(),
            opencode_native_data_dir: self.inner.config.opencode_native_data_dir.clone(),
            gemini_native_dir: self.inner.config.gemini_native_dir.clone(),
        };
        sync_external_usage_sources(
            targets,
            &roots,
            storage,
            Some(&self.inner.sync_throttle),
            force_sync,
        )
        .await
    }

    /// Checks remote subscription limits (concurrently across targets, with 2m TTL cache &
    /// non-poisoning on failed probes) and aggregates local token/cost telemetry from SQLite
    /// `run_usage` (plus bounded Claude JSONL logs when applicable).
    pub async fn check_usage(
        &self,
        targets: &[AgentUsageProbeTarget],
        storage: &StorageHandle,
        force_refresh: bool,
    ) -> (BTreeMap<String, AgentInstanceUsageSnapshot>, i64) {
        let now_ms = Utc::now().timestamp_millis();
        let futs = targets.iter().map(|target| async move {
            let limits = self.resolve_target_limits(target, force_refresh).await;
            let sqlite_usage = storage
                .summarize_instance_usage(target.instance_id.clone(), now_ms)
                .await
                .unwrap_or_default();

            let local_usage = if target.provider == InstanceProviderKind::Claude {
                if let Some(claude_dir) = target
                    .config_dir
                    .clone()
                    .or_else(|| self.inner.config.claude_native_dir.clone())
                {
                    let jsonl_usage = self.scan_claude_jsonl_cached(claude_dir, now_ms).await;
                    merge_local_usage_max(sqlite_usage, jsonl_usage)
                } else {
                    sqlite_usage
                }
            } else {
                sqlite_usage
            };

            (
                target.instance_id.clone(),
                AgentInstanceUsageSnapshot {
                    instance_id: target.instance_id.clone(),
                    limits,
                    local_usage,
                },
            )
        });

        let pairs = join_all(futs).await;
        let checked_at_ms = Utc::now().timestamp_millis();
        let usage = pairs.into_iter().collect();
        (usage, checked_at_ms)
    }

    async fn resolve_target_limits(
        &self,
        target: &AgentUsageProbeTarget,
        force_refresh: bool,
    ) -> AgentUsageLimits {
        if !force_refresh
            && let Some(cached) =
                self.get_cached_limits(&target.instance_id, Some(&target.auth_fingerprint))
        {
            return cached;
        }

        let probed = self.probe_target_limits(target).await;

        // Failed probes must NEVER poison the 2m cache or clobber previously valid windows.
        let is_transient_failure = probed.unavailable_reason
            == Some(AgentUsageUnavailableReason::ProbeFailed)
            && probed.windows.is_empty();
        if !is_transient_failure {
            let mut guard = self
                .inner
                .limits_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(
                target.instance_id.clone(),
                CachedLimitsEntry {
                    auth_fingerprint: target.auth_fingerprint.clone(),
                    limits: probed.clone(),
                    fetched_at: Instant::now(),
                },
            );
        }

        probed
    }

    async fn probe_target_limits(&self, target: &AgentUsageProbeTarget) -> AgentUsageLimits {
        let now_ms = Utc::now().timestamp_millis();
        match target.provider {
            InstanceProviderKind::Antigravity => {
                self.probe_antigravity_limits(target, now_ms).await
            }
            InstanceProviderKind::Claude => self.probe_claude_limits(target, now_ms).await,
            InstanceProviderKind::Codex => self.probe_codex_limits(target, now_ms).await,
            InstanceProviderKind::OpenCode => self.probe_opencode_limits(target, now_ms).await,
            InstanceProviderKind::GrokBuild | InstanceProviderKind::Other => unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "此 Agent 暂不提供远程订阅配额窗口",
            ),
        }
    }

    async fn probe_antigravity_limits(
        &self,
        target: &AgentUsageProbeTarget,
        now_ms: i64,
    ) -> AgentUsageLimits {
        if target.has_api_key_auth
            || matches!(
                target.auth_method_id.as_deref(),
                Some("gemini-api-key" | "agent-platform")
            )
        {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "API Key / Agent Platform 模式无订阅配额窗口",
            );
        }

        let Some(agy_bin) = self.resolve_agy_binary(target.binary_path.as_deref()) else {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::ProbeFailed,
                "未找到 agy 可执行文件",
            );
        };

        // Keep RAII temp dir alive for the duration of the isolated `agy usage --json` call.
        let mut _temp_home_guard: Option<TempUsageDir> = None;
        let mut env_overrides: BTreeMap<String, String> = BTreeMap::new();
        let mut env_remove: Vec<String> = target.env_remove.clone();

        if let Some(ref config_dir) = target.config_dir {
            let token_path = config_dir
                .join(ANTIGRAVITY_APP_DATA_DIR)
                .join(ANTIGRAVITY_OAUTH_TOKEN_FILE);
            let Ok(token_bytes) = fs::read(&token_path) else {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::Unauthenticated,
                    "请先完成 Google 登录以查看配额",
                );
            };
            if token_bytes.is_empty() {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::Unauthenticated,
                    "请先完成 Google 登录以查看配额",
                );
            }

            let temp_dir = match TempUsageDir::create("agy-usage") {
                Ok(dir) => dir,
                Err(err) => {
                    return unavailable_limits(
                        now_ms,
                        AgentUsageUnavailableReason::ProbeFailed,
                        format!("创建隔离配额目录失败: {err}"),
                    );
                }
            };
            let temp_gemini_dir = temp_dir.path().join(".gemini");
            let cli_token_dir = temp_gemini_dir.join("antigravity-cli");
            let cli_token_path = cli_token_dir.join(ANTIGRAVITY_OAUTH_TOKEN_FILE);
            if let Err(err) = ensure_private_dir(&cli_token_dir)
                .map_err(|e| e.to_string())
                .and_then(|()| {
                    write_private_file_atomic(&cli_token_path, &token_bytes)
                        .map_err(|e| e.to_string())
                })
            {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::ProbeFailed,
                    format!("准备隔离 OAuth 凭据失败: {err}"),
                );
            }

            // Preserve benign user proxy / network env vars without letting caller env
            // override our isolated HOME/GEMINI_HOME or inject stripped auth variables.
            for (k, v) in &target.env {
                if !ANTIGRAVITY_STRIP_ENV_VARS
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(k))
                {
                    env_overrides.insert(k.clone(), v.clone());
                }
            }

            for key in ANTIGRAVITY_STRIP_ENV_VARS {
                env_remove.push((*key).to_owned());
            }
            env_remove.push("DISPLAY".to_owned());
            env_remove.push("WAYLAND_DISPLAY".to_owned());

            let temp_home_str = temp_dir.path().to_string_lossy().into_owned();
            env_overrides.insert("HOME".to_owned(), temp_home_str.clone());
            env_overrides.insert("USERPROFILE".to_owned(), temp_home_str);
            env_overrides.insert(
                "GEMINI_HOME".to_owned(),
                temp_gemini_dir.to_string_lossy().into_owned(),
            );
            env_overrides.insert(
                "AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(),
                "1".to_owned(),
            );
            env_overrides.insert("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned());
            env_overrides.insert(
                "SSH_CONNECTION".to_owned(),
                ANTIGRAVITY_SSH_CONNECTION_TRICK.to_owned(),
            );
            env_overrides.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned());
            _temp_home_guard = Some(temp_dir);
        } else {
            if target.auth_state == Some(AgentAuthState::Unauthenticated) {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::Unauthenticated,
                    "请先完成 Google 登录以查看配额",
                );
            }
            env_overrides.extend(target.env.clone());
            env_overrides.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned());
        }

        let args = vec![OsString::from("usage"), OsString::from("--json")];
        let output = match self
            .run_tracked_oneshot(
                &agy_bin,
                &args,
                &env_overrides,
                &env_remove,
                self.inner.config.antigravity_timeout,
                &format!("agy-usage-{}", target.instance_id),
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                return unavailable_limits(now_ms, AgentUsageUnavailableReason::ProbeFailed, err);
            }
        };

        if !output.success {
            let combined = format!("{}\n{}", output.stderr, output.stdout).to_ascii_lowercase();
            if combined.contains("not logged in")
                || combined.contains("unauthenticated")
                || combined.contains("login required")
                || combined.contains("oauth")
                    && (combined.contains("missing") || combined.contains("expired"))
            {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::Unauthenticated,
                    "请先完成 Google 登录以查看配额",
                );
            }
            let detail = last_clean_line(&output.stderr)
                .or_else(|| last_clean_line(&output.stdout))
                .unwrap_or_else(|| "agy usage 返回非零状态".to_owned());
            return unavailable_limits(now_ms, AgentUsageUnavailableReason::ProbeFailed, detail);
        }

        match parse_antigravity_usage_json(&output.stdout, now_ms) {
            Ok(limits) => limits,
            Err(err) => {
                // Retry parsing stderr just in case stdout was empty.
                if output.stdout.trim().is_empty()
                    && let Ok(limits) = parse_antigravity_usage_json(&output.stderr, now_ms)
                {
                    return limits;
                }
                unavailable_limits(now_ms, AgentUsageUnavailableReason::ProbeFailed, err)
            }
        }
    }

    async fn probe_claude_limits(
        &self,
        target: &AgentUsageProbeTarget,
        now_ms: i64,
    ) -> AgentUsageLimits {
        if target.has_api_key_auth {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "API Key / 网关模式无订阅配额窗口",
            );
        }
        if let Some(ref dir) = target.config_dir
            && !is_non_empty_file(&dir.join(".credentials.json"))
            && target.auth_state == Some(AgentAuthState::Unauthenticated)
        {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unauthenticated,
                "请先完成 Claude 登录以查看配额",
            );
        }

        let Some(claude_bin) = self.resolve_claude_binary(target.binary_path.as_deref()) else {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::ProbeFailed,
                "未找到 Claude CLI 可执行文件",
            );
        };

        let raw_args = vec![
            OsString::from("--print"),
            OsString::from("--verbose"),
            OsString::from("--input-format"),
            OsString::from("stream-json"),
            OsString::from("--output-format"),
            OsString::from("stream-json"),
        ];
        let resolved = resolve_windows_shim_command(&claude_bin, &raw_args);
        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if let Some(ref path) = self.inner.effective_path
            && !path.is_empty()
        {
            cmd.env("PATH", path);
        }
        for k in &target.env_remove {
            cmd.env_remove(k);
        }
        for (k, v) in &target.env {
            cmd.env(k, v);
        }
        if let Some(ref dir) = target.config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", dir);
        }
        configure_isolated_command(&mut cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::ProbeFailed,
                    format!("启动 Claude 用量探测失败: {err}"),
                );
            }
        };

        let tracked = child.id().and_then(|pid| {
            capture_process_record(
                pid,
                Some(claude_bin.to_string_lossy().into_owned()),
                Some(format!("claude-usage-{}", target.instance_id)),
                None,
                None,
            )
        });
        if let Some(ref rec) = tracked {
            let _reg = self.inner.process_tree.register_process(rec.clone());
        }
        // Drain stderr concurrently so `--verbose` never backpressures and fast CLI exits
        // preserve diagnostics for error classification.
        let mut stderr_task = tokio::spawn(read_bounded_async(child.stderr.take()));

        let probe_res = tokio::time::timeout(self.inner.config.claude_timeout, async {
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| "Claude stdin pipe unavailable".to_owned())?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "Claude stdout pipe unavailable".to_owned())?;
            let mut reader = TokioBufReader::new(stdout);

            // 1. Send `initialize` control_request.
            let init_req = json!({
                "type": "control_request",
                "request_id": "usage_init",
                "request": { "subtype": "initialize" }
            });
            let init_line = format!("{init_req}\n");
            stdin
                .write_all(init_line.as_bytes())
                .await
                .map_err(|err| format!("写入 initialize 请求失败: {err}"))?;
            let _flush1 = stdin.flush().await;

            let init_resp = read_claude_control_response(&mut reader, "usage_init").await?;
            let init_plan = extract_plan_from_value(&init_resp);

            // 2. Send `get_usage` control_request.
            let usage_req = json!({
                "type": "control_request",
                "request_id": "usage_get",
                "request": { "subtype": "get_usage" }
            });
            let usage_line = format!("{usage_req}\n");
            stdin
                .write_all(usage_line.as_bytes())
                .await
                .map_err(|err| format!("写入 get_usage 请求失败: {err}"))?;
            let _flush2 = stdin.flush().await;

            let usage_resp = read_claude_control_response(&mut reader, "usage_get").await?;
            drop(stdin);
            Ok::<(Value, Option<String>), String>((usage_resp, init_plan))
        })
        .await;

        // Clean up ephemeral child process deterministically.
        if let Some(ref rec) = tracked {
            let _term = terminate_process_tree(
                rec.pid,
                rec.start_time_secs,
                rec.pgid,
                Duration::from_millis(300),
            )
            .await;
            let _unreg = self
                .inner
                .process_tree
                .unregister_process(rec.pid, rec.start_time_secs);
        } else {
            let _killed = child.kill().await;
        }
        let _reaped = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
        let stderr_text =
            match tokio::time::timeout(Duration::from_millis(200), &mut stderr_task).await {
                Ok(Ok(s)) => s,
                Ok(Err(_)) => String::new(),
                Err(_) => {
                    stderr_task.abort();
                    String::new()
                }
            };

        match probe_res {
            Ok(Ok((resp_val, init_plan))) => {
                parse_claude_get_usage_response(&resp_val, init_plan, now_ms)
            }
            Ok(Err(err)) => {
                let stderr_tail = last_clean_line(&stderr_text);
                let combined_lower = format!("{err}\n{stderr_text}").to_ascii_lowercase();
                if combined_lower.contains("not logged in")
                    || combined_lower.contains("unauthenticated")
                    || combined_lower.contains("login required")
                {
                    unavailable_limits(
                        now_ms,
                        AgentUsageUnavailableReason::Unauthenticated,
                        "请先完成 Claude 登录以查看配额",
                    )
                } else if combined_lower.contains("unknown control")
                    || combined_lower.contains("unsupported")
                    || combined_lower.contains("unknown option")
                    || combined_lower.contains("unrecognized")
                {
                    unavailable_limits(
                        now_ms,
                        AgentUsageUnavailableReason::Unsupported,
                        "当前 Claude CLI 版本暂不支持 get_usage 接口",
                    )
                } else {
                    let message = combine_probe_error(err, stderr_tail);
                    unavailable_limits(now_ms, AgentUsageUnavailableReason::ProbeFailed, message)
                }
            }
            Err(_) => unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::ProbeFailed,
                "Claude 用量查询超时",
            ),
        }
    }

    async fn probe_codex_limits(
        &self,
        target: &AgentUsageProbeTarget,
        now_ms: i64,
    ) -> AgentUsageLimits {
        if target.has_api_key_auth {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "API Key 模式无订阅配额窗口",
            );
        }

        let effective_codex_home = target.shadow_home.as_ref().or(target.config_dir.as_ref());
        if let Some(home) = effective_codex_home
            && !is_non_empty_file(&home.join("auth.json"))
        {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unauthenticated,
                "请先完成 Codex 登录以查看配额",
            );
        }
        if effective_codex_home.is_none()
            && target.auth_state == Some(AgentAuthState::Unauthenticated)
        {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unauthenticated,
                "请先完成 Codex 登录以查看配额",
            );
        }

        let Some(codex_bin) = self.resolve_codex_cli_binary(target.binary_path.as_deref()) else {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "未找到支持 app-server 的 codex CLI",
            );
        };

        let raw_args = vec![OsString::from("app-server")];
        let resolved = resolve_windows_shim_command(&codex_bin, &raw_args);
        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if let Some(ref path) = self.inner.effective_path
            && !path.is_empty()
        {
            cmd.env("PATH", path);
        }
        for k in &target.env_remove {
            cmd.env_remove(k);
        }
        for (k, v) in &target.env {
            cmd.env(k, v);
        }
        if let Some(home) = effective_codex_home {
            cmd.env("CODEX_HOME", home);
        }
        configure_isolated_command(&mut cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return unavailable_limits(
                    now_ms,
                    AgentUsageUnavailableReason::ProbeFailed,
                    format!("启动 codex app-server 失败: {err}"),
                );
            }
        };

        let tracked = child.id().and_then(|pid| {
            capture_process_record(
                pid,
                Some(codex_bin.to_string_lossy().into_owned()),
                Some(format!("codex-usage-{}", target.instance_id)),
                None,
                None,
            )
        });
        if let Some(ref rec) = tracked {
            let _reg = self.inner.process_tree.register_process(rec.clone());
        }
        // Drain stderr concurrently so pipe buffers never stall and early subcommand/auth errors
        // are captured for classification even when stdout hits EOF immediately.
        let mut stderr_task = tokio::spawn(read_bounded_async(child.stderr.take()));

        let probe_res = tokio::time::timeout(self.inner.config.codex_timeout, async {
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| "codex stdin pipe unavailable".to_owned())?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "codex stdout pipe unavailable".to_owned())?;
            let mut reader = TokioBufReader::new(stdout);

            let init_msg = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": {
                        "name": "pigcode-host",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }
            });
            stdin
                .write_all(format!("{init_msg}\n").as_bytes())
                .await
                .map_err(|err| format!("写入 codex initialize 失败: {err}"))?;
            let _f1 = stdin.flush().await;
            let _init_res = read_jsonrpc_response(&mut reader, 1).await?;

            let initialized = json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
                "params": {}
            });
            let read_limits = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "account/rateLimits/read",
                "params": {}
            });
            stdin
                .write_all(format!("{initialized}\n{read_limits}\n").as_bytes())
                .await
                .map_err(|err| format!("写入 account/rateLimits/read 失败: {err}"))?;
            let _f2 = stdin.flush().await;

            let resp = read_jsonrpc_response(&mut reader, 2).await?;
            drop(stdin);
            Ok::<Value, String>(resp)
        })
        .await;

        if let Some(ref rec) = tracked {
            let _term = terminate_process_tree(
                rec.pid,
                rec.start_time_secs,
                rec.pgid,
                Duration::from_millis(300),
            )
            .await;
            let _unreg = self
                .inner
                .process_tree
                .unregister_process(rec.pid, rec.start_time_secs);
        } else {
            let _killed = child.kill().await;
        }
        let _reaped = tokio::time::timeout(Duration::from_millis(300), child.wait()).await;
        let stderr_text =
            match tokio::time::timeout(Duration::from_millis(200), &mut stderr_task).await {
                Ok(Ok(s)) => s,
                Ok(Err(_)) => String::new(),
                Err(_) => {
                    stderr_task.abort();
                    String::new()
                }
            };

        match probe_res {
            Ok(Ok(result_val)) => parse_codex_rate_limits_response(&result_val, now_ms),
            Ok(Err(err)) => {
                let stderr_tail = last_clean_line(&stderr_text);
                let combined_lower = format!("{err}\n{stderr_text}").to_ascii_lowercase();
                if combined_lower.contains("unauthenticated")
                    || combined_lower.contains("not logged in")
                    || combined_lower.contains("unauthorized")
                {
                    unavailable_limits(
                        now_ms,
                        AgentUsageUnavailableReason::Unauthenticated,
                        "请先完成 Codex 登录以查看配额",
                    )
                } else if combined_lower.contains("method not found")
                    || combined_lower.contains("unrecognized subcommand")
                    || combined_lower.contains("unknown command")
                {
                    unavailable_limits(
                        now_ms,
                        AgentUsageUnavailableReason::Unsupported,
                        "当前 Codex CLI 暂不支持 app-server 配额查询",
                    )
                } else {
                    let message = combine_probe_error(err, stderr_tail);
                    unavailable_limits(now_ms, AgentUsageUnavailableReason::ProbeFailed, message)
                }
            }
            Err(_) => unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::ProbeFailed,
                "Codex 配额查询超时",
            ),
        }
    }

    async fn probe_opencode_limits(
        &self,
        target: &AgentUsageProbeTarget,
        now_ms: i64,
    ) -> AgentUsageLimits {
        if target
            .env
            .get("OPENCODE_SERVER_URL")
            .map(|s| s.trim())
            .is_some_and(|s| !s.is_empty())
        {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "外部 OpenCode 服务器由远端管理凭证，不读取本机配额",
            );
        }

        let native_data_dir = self.inner.config.opencode_native_data_dir.clone();
        let inherit_env = self.inner.config.inherit_process_opencode_env;
        let target_clone = target.clone();
        let keys = tokio::task::spawn_blocking(move || {
            discover_opencode_go_keys(&target_clone, native_data_dir.as_deref(), inherit_env)
        })
        .await
        .unwrap_or_default();

        if keys.is_empty() {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unauthenticated,
                "未检测到 OpenCode Go 凭证，请在 OpenCode 中运行 /connect 登录",
            );
        }

        let url = self.inner.config.opencode_usage_url.clone();
        let timeout = self.inner.config.opencode_timeout;
        let mut saw_no_subscription = false;
        let mut saw_unauthorized = false;
        let mut last_probe_error: Option<String> = None;

        for key in &keys {
            let mut headers = BTreeMap::new();
            headers.insert("Authorization".to_owned(), format!("Bearer {key}"));
            headers.insert("Accept".to_owned(), "application/json".to_owned());

            match send_http_request(
                hyper::Method::GET,
                &url,
                &headers,
                None,
                timeout,
                MAX_PROBE_OUTPUT_BYTES,
            )
            .await
            {
                Ok(resp) => {
                    let body_str = String::from_utf8_lossy(&resp.body);
                    if resp.status.is_success() {
                        match parse_opencode_go_usage_json(&body_str, now_ms) {
                            Some(limits) => return limits,
                            None => {
                                let is_html = resp.headers.get("content-type").is_some_and(|ct| {
                                    ct.to_ascii_lowercase().contains("text/html")
                                });
                                if is_html {
                                    saw_unauthorized = true;
                                    continue;
                                }
                                last_probe_error = Some("无法解析 OpenCode Go 额度响应".to_owned());
                                break;
                            }
                        }
                    }

                    let err_type = parse_opencode_error_type(&body_str);
                    if err_type.as_deref() == Some("EntitlementError")
                        || resp.status == hyper::StatusCode::FORBIDDEN
                    {
                        saw_no_subscription = true;
                        continue;
                    }
                    if err_type.as_deref() == Some("AuthError")
                        || resp.status == hyper::StatusCode::UNAUTHORIZED
                    {
                        saw_unauthorized = true;
                        continue;
                    }
                    last_probe_error = Some(format!(
                        "OpenCode Go 额度接口返回 HTTP {}",
                        resp.status.as_u16()
                    ));
                    break;
                }
                Err(err) => {
                    last_probe_error = Some(format!("OpenCode Go 额度请求失败：{err}"));
                    break;
                }
            }
        }

        if let Some(msg) = last_probe_error {
            return unavailable_limits(now_ms, AgentUsageUnavailableReason::ProbeFailed, msg);
        }
        if saw_no_subscription {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unsupported,
                "当前账号未开通 OpenCode Go 订阅",
            );
        }
        if saw_unauthorized {
            return unavailable_limits(
                now_ms,
                AgentUsageUnavailableReason::Unauthenticated,
                "OpenCode Go 凭证已失效，请在 OpenCode 中重新运行 /connect",
            );
        }
        unavailable_limits(
            now_ms,
            AgentUsageUnavailableReason::ProbeFailed,
            "无法获取 OpenCode Go 额度",
        )
    }

    async fn scan_claude_jsonl_cached(
        &self,
        claude_dir: PathBuf,
        now_ms: i64,
    ) -> AgentLocalUsageSummary {
        let ttl = self.inner.config.jsonl_cache_ttl;
        {
            let guard = self
                .inner
                .jsonl_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get(&claude_dir)
                && entry.scanned_at.elapsed() < ttl
            {
                return entry.summary.clone();
            }
        }

        let dir_for_scan = claude_dir.clone();
        let scanned =
            tokio::task::spawn_blocking(move || scan_claude_jsonl_usage(&dir_for_scan, now_ms))
                .await
                .unwrap_or_default();

        {
            let mut guard = self
                .inner
                .jsonl_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(
                claude_dir,
                CachedJsonlEntry {
                    summary: scanned.clone(),
                    scanned_at: Instant::now(),
                },
            );
        }

        scanned
    }

    fn resolve_agy_binary(&self, instance_binary: Option<&Path>) -> Option<PathBuf> {
        if let Some(ref ov) = self.inner.config.agy_cli_override {
            return Some(ov.clone());
        }
        if let Some(bin) = instance_binary
            && let Some(found) = resolve_executable(bin, self.inner.effective_path.as_deref())
        {
            return Some(found);
        }
        resolve_executable(Path::new("agy"), self.inner.effective_path.as_deref())
    }

    fn resolve_claude_binary(&self, instance_binary: Option<&Path>) -> Option<PathBuf> {
        if let Some(ref ov) = self.inner.config.claude_cli_override {
            return Some(ov.clone());
        }
        if let Some(bin) = instance_binary
            && let Some(found) = resolve_executable(bin, self.inner.effective_path.as_deref())
        {
            return Some(found);
        }
        let launch = AgentLaunchConfig {
            effective_path: self.inner.effective_path.clone(),
            ..AgentLaunchConfig::default()
        };
        match resolve_claude_binary(&launch) {
            BinaryResolution::Found(path) => Some(path),
            BinaryResolution::NotFound { .. } => None,
        }
    }

    fn resolve_codex_cli_binary(&self, instance_binary: Option<&Path>) -> Option<PathBuf> {
        if let Some(ref ov) = self.inner.config.codex_cli_override {
            return Some(ov.clone());
        }
        // `codex-acp` is the ACP shim; prefer the `codex` CLI binary which implements `app-server`.
        if let Some(bin) = instance_binary
            && bin
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| stem.eq_ignore_ascii_case("codex"))
            && let Some(found) = resolve_executable(bin, self.inner.effective_path.as_deref())
        {
            return Some(found);
        }
        resolve_executable(Path::new("codex"), self.inner.effective_path.as_deref())
    }

    async fn run_tracked_oneshot(
        &self,
        program: &Path,
        args: &[OsString],
        env: &BTreeMap<String, String>,
        env_remove: &[String],
        timeout: Duration,
        label: &str,
    ) -> Result<OneshotOutput, String> {
        let resolved = resolve_windows_shim_command(program, args);
        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if let Some(ref path) = self.inner.effective_path
            && !path.is_empty()
        {
            cmd.env("PATH", path);
        }
        for k in env_remove {
            cmd.env_remove(k);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        configure_isolated_command(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|err| format!("启动 `{}` 失败: {err}", program.display()))?;

        let tracked = child.id().and_then(|pid| {
            capture_process_record(
                pid,
                Some(program.to_string_lossy().into_owned()),
                Some(label.to_owned()),
                None,
                None,
            )
        });
        if let Some(ref rec) = tracked {
            let _reg = self.inner.process_tree.register_process(rec.clone());
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let out_task = tokio::spawn(async move { read_bounded_async(stdout_pipe).await });
        let err_task = tokio::spawn(async move { read_bounded_async(stderr_pipe).await });

        let wait_res = tokio::time::timeout(timeout, child.wait()).await;
        let status = match wait_res {
            Ok(Ok(status)) => {
                if let Some(ref rec) = tracked {
                    let _unreg = self
                        .inner
                        .process_tree
                        .unregister_process(rec.pid, rec.start_time_secs);
                }
                status
            }
            Ok(Err(err)) => {
                if let Some(ref rec) = tracked {
                    let _term = terminate_process_tree(
                        rec.pid,
                        rec.start_time_secs,
                        rec.pgid,
                        DEFAULT_TERMINATE_GRACE,
                    )
                    .await;
                    let _unreg = self
                        .inner
                        .process_tree
                        .unregister_process(rec.pid, rec.start_time_secs);
                }
                out_task.abort();
                err_task.abort();
                return Err(format!("等待 `{}` 失败: {err}", program.display()));
            }
            Err(_) => {
                if let Some(ref rec) = tracked {
                    let _term = terminate_process_tree(
                        rec.pid,
                        rec.start_time_secs,
                        rec.pgid,
                        DEFAULT_TERMINATE_GRACE,
                    )
                    .await;
                    let _unreg = self
                        .inner
                        .process_tree
                        .unregister_process(rec.pid, rec.start_time_secs);
                } else {
                    let _killed = child.kill().await;
                }
                out_task.abort();
                err_task.abort();
                return Err(format!(
                    "`{}` 超时（{}s）",
                    program.display(),
                    timeout.as_secs()
                ));
            }
        };

        let stdout = out_task.await.unwrap_or_default();
        let stderr = err_task.await.unwrap_or_default();
        Ok(OneshotOutput {
            success: status.success(),
            stdout,
            stderr,
        })
    }
}

struct OneshotOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

struct TempUsageDir {
    path: PathBuf,
}

impl TempUsageDir {
    fn create(prefix: &str) -> Result<Self, String> {
        let dir =
            std::env::temp_dir().join(format!("pigcode-{prefix}-{}", Uuid::new_v4().simple()));
        ensure_private_dir(&dir).map_err(|err| err.to_string())?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempUsageDir {
    fn drop(&mut self) {
        let _removed = fs::remove_dir_all(&self.path);
    }
}

fn unavailable_limits(
    checked_at_ms: i64,
    reason: AgentUsageUnavailableReason,
    message: impl Into<String>,
) -> AgentUsageLimits {
    AgentUsageLimits {
        checked_at_ms,
        windows: Vec::new(),
        plan: None,
        unavailable_reason: Some(reason),
        message: Some(message.into()),
    }
}

fn combine_probe_error(err: String, stderr_tail: Option<String>) -> String {
    match stderr_tail {
        Some(tail) if err.contains("在响应前退出") => tail,
        Some(tail) if !err.contains(&tail) => format!("{err}: {tail}"),
        _ => err,
    }
}

fn round_percent(pct: f64) -> f64 {
    (pct.clamp(0.0, 100.0) * 10.0).round() / 10.0
}

fn parse_positive_timestamp_ms(val: Option<&Value>) -> Option<i64> {
    let val = val?;
    if let Some(n) = val.as_i64() {
        if n <= 0 {
            return None;
        }
        return Some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        let n = f.round() as i64;
        return (n > 0).then_some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            let ms = dt.timestamp_millis();
            return (ms > 0).then_some(ms);
        }
        if let Ok(n) = s.parse::<i64>()
            && n > 0
        {
            return Some(if n < 10_000_000_000 { n * 1000 } else { n });
        }
    }
    None
}

/// Parses `agy usage --json` output into normalized [`AgentUsageLimits`].
pub fn parse_antigravity_usage_json(
    raw: &str,
    checked_at_ms: i64,
) -> Result<AgentUsageLimits, String> {
    let doc: Value =
        parse_embedded_json(raw).ok_or_else(|| "无法解析 agy usage JSON 输出".to_owned())?;
    let data = doc
        .get("command")
        .and_then(|c| c.get("data"))
        .or_else(|| doc.get("data"))
        .unwrap_or(&doc);

    let plan = data
        .get("plan")
        .or_else(|| data.get("tier"))
        .or_else(|| doc.get("plan"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let groups = data
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(|| "agy usage JSON 缺少 groups 字段".to_owned())?;

    let mut windows = Vec::new();
    for (g_idx, group) in groups.iter().enumerate() {
        let raw_group_name = group
            .get("name")
            .or_else(|| group.get("label"))
            .or_else(|| group.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let localized_group = localize_antigravity_group_name(raw_group_name);
        let group_slug = slugify_segment(if raw_group_name.is_empty() {
            "group"
        } else {
            raw_group_name
        });

        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        for (b_idx, bucket) in buckets.iter().enumerate() {
            let raw_win = bucket
                .get("window")
                .or_else(|| bucket.get("type"))
                .or_else(|| bucket.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let (kind, win_label, duration_mins) = match raw_win.to_ascii_lowercase().as_str() {
                "5h" | "five_hour" | "session" => (
                    AgentUsageWindowKind::Session,
                    "5 小时".to_owned(),
                    Some(300),
                ),
                "weekly" | "7d" | "seven_day" => (
                    AgentUsageWindowKind::Weekly,
                    "每周".to_owned(),
                    Some(10_080),
                ),
                "monthly" | "30d" => (
                    AgentUsageWindowKind::Monthly,
                    "每月".to_owned(),
                    Some(43_200),
                ),
                "" => (
                    AgentUsageWindowKind::Other,
                    format!("窗口 {}", b_idx + 1),
                    None,
                ),
                _ => (AgentUsageWindowKind::Other, raw_win.to_owned(), None),
            };

            let used_percent = if let Some(rem) = bucket
                .get("remaining_fraction")
                .or_else(|| bucket.get("remainingFraction"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                round_percent((1.0 - rem) * 100.0)
            } else if let Some(used_frac) = bucket
                .get("used_fraction")
                .or_else(|| bucket.get("usedFraction"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                round_percent(used_frac * 100.0)
            } else if let Some(used_pct) = bucket
                .get("used_percent")
                .or_else(|| bucket.get("usedPercent"))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                round_percent(used_pct)
            } else {
                continue;
            };

            let resets_at_ms = parse_positive_timestamp_ms(
                bucket
                    .get("reset_time")
                    .or_else(|| bucket.get("resetTime"))
                    .or_else(|| bucket.get("resets_at"))
                    .or_else(|| bucket.get("resetsAt")),
            );

            let label = if localized_group.is_empty() {
                win_label
            } else {
                format!("{localized_group} · {win_label}")
            };
            let win_slug = slugify_segment(if raw_win.is_empty() {
                "bucket"
            } else {
                raw_win
            });
            let id = format!("{group_slug}_{g_idx}_{win_slug}_{b_idx}");

            windows.push(AgentUsageWindow {
                id,
                kind,
                label,
                used_percent,
                resets_at_ms,
                window_duration_mins: duration_mins,
            });
        }
    }

    if windows.is_empty() {
        return Ok(AgentUsageLimits {
            checked_at_ms,
            windows,
            plan,
            unavailable_reason: Some(AgentUsageUnavailableReason::Unsupported),
            message: Some("当前账号未返回配额窗口".to_owned()),
        });
    }

    Ok(AgentUsageLimits {
        checked_at_ms,
        windows,
        plan,
        unavailable_reason: None,
        message: None,
    })
}

fn localize_antigravity_group_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("Gemini Models") {
        "Gemini 模型".to_owned()
    } else if trimmed.eq_ignore_ascii_case("Claude and GPT models")
        || trimmed.eq_ignore_ascii_case("Claude & GPT models")
    {
        "Claude / GPT 模型".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Parses Claude Code CLI `control_response(get_usage)` payload into [`AgentUsageLimits`].
#[must_use]
pub fn parse_claude_get_usage_response(
    payload: &Value,
    fallback_plan: Option<String>,
    checked_at_ms: i64,
) -> AgentUsageLimits {
    let plan = extract_plan_from_value(payload).or(fallback_plan);
    let rate_limits_available = payload
        .get("rate_limits_available")
        .or_else(|| payload.get("rateLimitsAvailable"))
        .and_then(Value::as_bool);

    let limits_root = payload
        .get("rate_limits")
        .or_else(|| payload.get("rateLimits"))
        .unwrap_or(payload);

    let mut windows = Vec::new();
    if let Some(obj) = limits_root.as_object() {
        if let Some(five) = obj.get("five_hour").or_else(|| obj.get("fiveHour"))
            && let Some(win) = parse_claude_window_entry(
                "five_hour",
                AgentUsageWindowKind::Session,
                "5 小时会话",
                Some(300),
                five,
            )
        {
            windows.push(win);
        }
        if let Some(seven) = obj.get("seven_day").or_else(|| obj.get("sevenDay"))
            && let Some(win) = parse_claude_window_entry(
                "seven_day",
                AgentUsageWindowKind::Weekly,
                "每周限额",
                Some(10_080),
                seven,
            )
        {
            windows.push(win);
        }

        // `model_scoped` may be a map `{ "sonnet": {...} }` or an array `[{ "model": "sonnet", ... }]`.
        if let Some(scoped) = obj.get("model_scoped").or_else(|| obj.get("modelScoped")) {
            match scoped {
                Value::Object(map) => {
                    let mut keys: Vec<&String> = map.keys().collect();
                    keys.sort();
                    for key in keys {
                        if let Some(val) = map.get(key)
                            && let Some(win) = parse_claude_window_entry(
                                &format!("model_{}", slugify_segment(key)),
                                AgentUsageWindowKind::Weekly,
                                &format!("每周 · {key}"),
                                Some(10_080),
                                val,
                            )
                        {
                            windows.push(win);
                        }
                    }
                }
                Value::Array(items) => {
                    for item in items {
                        let name = item
                            .get("name")
                            .or_else(|| item.get("model"))
                            .or_else(|| item.get("label"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("模型");
                        if let Some(win) = parse_claude_window_entry(
                            &format!("model_{}", slugify_segment(name)),
                            AgentUsageWindowKind::Weekly,
                            &format!("每周 · {name}"),
                            Some(10_080),
                            item,
                        ) {
                            windows.push(win);
                        }
                    }
                }
                _ => {}
            }
        }

        // Flat `seven_day_<model>` keys (e.g. `seven_day_sonnet`, `seven_day_opus`).
        let mut flat_keys: Vec<&String> = obj
            .keys()
            .filter(|k| k.starts_with("seven_day_") || k.starts_with("sevenDay"))
            .filter(|k| k.as_str() != "sevenDay")
            .collect();
        flat_keys.sort();
        for key in flat_keys {
            let suffix = key
                .strip_prefix("seven_day_")
                .or_else(|| key.strip_prefix("sevenDay"))
                .unwrap_or(key)
                .trim_start_matches('_');
            if suffix.is_empty() {
                continue;
            }
            if let Some(val) = obj.get(key)
                && let Some(win) = parse_claude_window_entry(
                    key,
                    AgentUsageWindowKind::Weekly,
                    &format!("每周 · {suffix}"),
                    Some(10_080),
                    val,
                )
            {
                windows.push(win);
            }
        }

        // `extra_usage` or `spend` (monthly overage budget).
        if let Some(extra) = obj
            .get("extra_usage")
            .or_else(|| obj.get("extraUsage"))
            .or_else(|| obj.get("spend"))
            .or_else(|| payload.get("extra_usage"))
            .or_else(|| payload.get("extraUsage"))
            .or_else(|| payload.get("spend"))
        {
            let disabled = extra
                .get("is_enabled")
                .or_else(|| extra.get("isEnabled"))
                .or_else(|| extra.get("enabled"))
                .and_then(Value::as_bool)
                == Some(false);
            if !disabled
                && let Some(win) = parse_claude_window_entry(
                    "extra_usage",
                    AgentUsageWindowKind::Monthly,
                    "超额预算",
                    None,
                    extra,
                )
            {
                windows.push(win);
            }
        }
    }

    if windows.is_empty() && rate_limits_available == Some(false) {
        return AgentUsageLimits {
            checked_at_ms,
            windows,
            plan,
            unavailable_reason: Some(AgentUsageUnavailableReason::Unsupported),
            message: Some("当前账号未返回订阅配额窗口".to_owned()),
        };
    }

    if windows.is_empty() {
        return AgentUsageLimits {
            checked_at_ms,
            windows,
            plan,
            unavailable_reason: Some(AgentUsageUnavailableReason::Unsupported),
            message: Some("当前账号未返回订阅配额窗口".to_owned()),
        };
    }

    AgentUsageLimits {
        checked_at_ms,
        windows,
        plan,
        unavailable_reason: None,
        message: None,
    }
}

fn parse_claude_window_entry(
    id: &str,
    kind: AgentUsageWindowKind,
    label: &str,
    window_duration_mins: Option<u32>,
    val: &Value,
) -> Option<AgentUsageWindow> {
    let obj = val.as_object()?;
    let used_percent = if let Some(pct) = obj
        .get("used_percent")
        .or_else(|| obj.get("usedPercent"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        round_percent(pct)
    } else if let Some(util) = obj
        .get("utilization")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        round_percent(if util <= 1.0 { util * 100.0 } else { util })
    } else if let (Some(used), Some(limit)) = (
        obj.get("used_credits")
            .or_else(|| obj.get("usedCredits"))
            .or_else(|| obj.get("used"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite()),
        obj.get("monthly_limit")
            .or_else(|| obj.get("monthlyLimit"))
            .or_else(|| obj.get("limit"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0),
    ) {
        round_percent((used / limit) * 100.0)
    } else {
        return None;
    };

    let resets_at_ms = parse_positive_timestamp_ms(
        obj.get("resets_at")
            .or_else(|| obj.get("resetsAt"))
            .or_else(|| obj.get("reset_at"))
            .or_else(|| obj.get("resetAt")),
    );

    Some(AgentUsageWindow {
        id: id.to_owned(),
        kind,
        label: label.to_owned(),
        used_percent,
        resets_at_ms,
        window_duration_mins,
    })
}

/// Parses Codex `account/rateLimits/read` JSON-RPC result into [`AgentUsageLimits`].
#[must_use]
pub fn parse_codex_rate_limits_response(result: &Value, checked_at_ms: i64) -> AgentUsageLimits {
    let root = result
        .get("rateLimits")
        .or_else(|| result.get("rate_limits"))
        .unwrap_or(result);

    let plan = root
        .get("planType")
        .or_else(|| root.get("plan_type"))
        .or_else(|| result.get("planType"))
        .or_else(|| result.get("plan_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut windows = Vec::new();
    if let Some(primary) = root.get("primary")
        && let Some(win) = parse_codex_window("primary", primary, true)
    {
        windows.push(win);
    }
    if let Some(secondary) = root.get("secondary")
        && let Some(win) = parse_codex_window("secondary", secondary, false)
    {
        windows.push(win);
    }
    if let Some(indiv) = root
        .get("individualLimit")
        .or_else(|| root.get("individual_limit"))
        .or_else(|| result.get("individualLimit"))
        .or_else(|| result.get("individual_limit"))
        && let Some(mut win) = parse_codex_window("individual_limit", indiv, false)
    {
        win.label = "独立配额".to_owned();
        windows.push(win);
    }

    if windows.is_empty() {
        return AgentUsageLimits {
            checked_at_ms,
            windows,
            plan,
            unavailable_reason: Some(AgentUsageUnavailableReason::Unsupported),
            message: Some("当前 Codex 账号未返回订阅配额窗口".to_owned()),
        };
    }

    AgentUsageLimits {
        checked_at_ms,
        windows,
        plan,
        unavailable_reason: None,
        message: None,
    }
}

fn parse_codex_window(id: &str, val: &Value, is_primary: bool) -> Option<AgentUsageWindow> {
    let obj = val.as_object()?;
    let raw_pct = obj
        .get("usedPercent")
        .or_else(|| obj.get("used_percent"))
        .or_else(|| obj.get("utilization"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())?;
    let used_percent = if obj.get("utilization").is_some()
        && obj.get("usedPercent").is_none()
        && obj.get("used_percent").is_none()
        && raw_pct <= 1.0
    {
        round_percent(raw_pct * 100.0)
    } else {
        round_percent(raw_pct)
    };

    let window_duration_mins = obj
        .get("windowDurationMins")
        .or_else(|| obj.get("window_duration_mins"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0);

    let (kind, label) = match window_duration_mins {
        Some(300) => (AgentUsageWindowKind::Session, "5 小时会话".to_owned()),
        Some(10_080) => (AgentUsageWindowKind::Weekly, "每周限额".to_owned()),
        Some(mins) if mins < 1_440 => {
            let hours = (mins / 60).max(1);
            (AgentUsageWindowKind::Session, format!("{hours} 小时窗口"))
        }
        Some(mins) if mins <= 10_080 => (AgentUsageWindowKind::Weekly, "每周限额".to_owned()),
        Some(_) => (AgentUsageWindowKind::Monthly, "月度限额".to_owned()),
        None if is_primary => (AgentUsageWindowKind::Session, "当前会话窗口".to_owned()),
        None => (AgentUsageWindowKind::Weekly, "每周限额".to_owned()),
    };

    let resets_at_ms = parse_positive_timestamp_ms(
        obj.get("resetsAt")
            .or_else(|| obj.get("resets_at"))
            .or_else(|| obj.get("resetAt"))
            .or_else(|| obj.get("reset_at")),
    );

    Some(AgentUsageWindow {
        id: id.to_owned(),
        kind,
        label,
        used_percent,
        resets_at_ms,
        window_duration_mins,
    })
}

/// Parses OpenCode Go `GET /zen/go/v1/usage` JSON body into [`AgentUsageLimits`].
#[must_use]
pub fn parse_opencode_go_usage_json(raw: &str, checked_at_ms: i64) -> Option<AgentUsageLimits> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let usage = parsed.get("usage")?.as_object()?;

    let mut windows = Vec::new();
    let specs: [(&str, &str, AgentUsageWindowKind, &str, Option<u32>); 3] = [
        (
            "rolling",
            "go_rolling",
            AgentUsageWindowKind::Session,
            "Go · 5 小时",
            Some(300),
        ),
        (
            "weekly",
            "go_weekly",
            AgentUsageWindowKind::Weekly,
            "Go · 7 天",
            Some(10_080),
        ),
        (
            "monthly",
            "go_monthly",
            AgentUsageWindowKind::Monthly,
            "Go · 30 天",
            Some(43_200),
        ),
    ];

    for (field, id, kind, label, mins) in specs {
        let Some(entry) = usage.get(field).and_then(Value::as_object) else {
            continue;
        };
        let limited = entry
            .get("limited")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let pct = if limited {
            100.0
        } else {
            let Some(raw_pct) = entry
                .get("percent")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            else {
                continue;
            };
            round_percent(raw_pct)
        };
        let resets_at_ms =
            parse_positive_timestamp_ms(entry.get("resetsAt").or_else(|| entry.get("resets_at")));
        windows.push(AgentUsageWindow {
            id: id.to_owned(),
            kind,
            label: label.to_owned(),
            used_percent: pct,
            resets_at_ms,
            window_duration_mins: mins,
        });
    }

    if windows.is_empty() {
        return None;
    }

    Some(AgentUsageLimits {
        checked_at_ms,
        windows,
        plan: Some("Go".to_owned()),
        unavailable_reason: None,
        message: None,
    })
}

fn parse_opencode_error_type(raw: &str) -> Option<String> {
    if raw.len() > 8192 {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    parsed
        .get("error")
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

/// Resolves the OpenCode data directory (`<XDG_DATA_HOME>/opencode`, `<HOME>/.local/share/opencode`,
/// or `native_data_dir`) for an OpenCode instance target.
#[must_use]
pub fn resolve_opencode_data_dir(
    target: &AgentUsageProbeTarget,
    native_data_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(xdg) = target
        .env
        .get("XDG_DATA_HOME")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(xdg).join("opencode"));
    }
    if let Some(home) = target
        .env
        .get("HOME")
        .or_else(|| target.env.get("USERPROFILE"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return Some(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("opencode"),
        );
    }
    if let Some(cfg) = target.config_dir.as_deref() {
        if cfg.join("opencode.db").is_file() || cfg.join("auth.json").is_file() {
            return Some(cfg.to_path_buf());
        }
        let nested = cfg.join("data").join("opencode");
        if nested.is_dir() {
            return Some(nested);
        }
    }
    native_data_dir.map(Path::to_path_buf)
}

fn default_opencode_data_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return Some(xdg.join("opencode"));
    }
    default_home_dir().map(|h| h.join(".local").join("share").join("opencode"))
}

/// Discovers deduplicated OpenCode Go API keys in priority order:
/// 1. `OPENCODE_AUTH_CONTENT` (`["opencode-go"]` with `type == "api"`)
/// 2. `<data_dir>/<OPENCODE_DB|opencode.db>` `credential` table (`active IS NOT 0`)
/// 3. `<data_dir>/auth.json` (`["opencode-go"]` with `type == "api"`)
/// 4. `OPENCODE_API_KEY`
#[must_use]
pub fn discover_opencode_go_keys(
    target: &AgentUsageProbeTarget,
    native_data_dir: Option<&Path>,
    inherit_process_env: bool,
) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut push_unique = |candidate: Option<String>| {
        if let Some(raw) = candidate {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !keys.iter().any(|k| k == trimmed) {
                keys.push(trimmed.to_owned());
            }
        }
    };

    let lookup_env = |name: &str| -> Option<String> {
        if let Some(v) = target.env.get(name) {
            let trimmed = v.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if inherit_process_env && !target.env_remove.iter().any(|r| r == name) {
            return std::env::var(name)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
        }
        None
    };

    let auth_content = lookup_env("OPENCODE_AUTH_CONTENT");
    if let Some(ref raw_auth) = auth_content {
        push_unique(extract_opencode_go_auth_json_key(raw_auth));
    }

    let data_dir = resolve_opencode_data_dir(target, native_data_dir);
    let db_file = lookup_env("OPENCODE_DB").unwrap_or_else(|| "opencode.db".to_owned());

    if auth_content.is_none()
        && db_file != ":memory:"
        && let Some(ref dir) = data_dir
    {
        let db_path = dir.join(&db_file);
        if db_path.is_file() {
            for key in read_opencode_db_credential_keys(&db_path) {
                push_unique(Some(key));
            }
        }
    }

    if auth_content.is_none()
        && let Some(ref dir) = data_dir
    {
        let auth_path = dir.join("auth.json");
        if let Ok(meta) = fs::metadata(&auth_path)
            && meta.len() <= MAX_OPENCODE_AUTH_FILE_BYTES
            && let Ok(raw) = fs::read_to_string(&auth_path)
        {
            push_unique(extract_opencode_go_auth_json_key(&raw));
        }
    }

    push_unique(lookup_env("OPENCODE_API_KEY"));

    keys
}

fn extract_opencode_go_auth_json_key(raw: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let entry = parsed.get("opencode-go")?.as_object()?;
    if entry.get("type").and_then(Value::as_str) != Some("api") {
        return None;
    }
    entry
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn read_opencode_db_credential_keys(db_path: &Path) -> Vec<String> {
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = rusqlite::Connection::open_with_flags(db_path, flags) else {
        return Vec::new();
    };
    drop(conn.busy_timeout(Duration::from_millis(100)));

    let Ok(mut stmt) = conn.prepare(
        "SELECT value FROM credential
         WHERE integration_id IN ('opencode-go', 'opencode')
           AND active IS NOT 0
         ORDER BY
           CASE integration_id WHEN 'opencode-go' THEN 0 ELSE 1 END,
           active DESC,
           time_created DESC,
           id DESC",
    ) else {
        return Vec::new();
    };

    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for raw in rows.flatten() {
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if val.get("type").and_then(Value::as_str) != Some("key") {
            continue;
        }
        if let Some(server_str) = val
            .get("metadata")
            .and_then(|m| m.get("server"))
            .and_then(Value::as_str)
        {
            let Ok(parsed_url) = url::Url::parse(server_str) else {
                continue;
            };
            let normalized = format!(
                "{}{}",
                parsed_url.origin().ascii_serialization(),
                parsed_url.path().trim_end_matches('/')
            );
            if normalized != "https://opencode.ai/console" {
                continue;
            }
        }
        if let Some(key) = val
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(key.to_owned());
        }
    }
    out
}

/// Scans up to [`MAX_CLAUDE_JSONL_FILES`] newest `.jsonl` files under `<claude_dir>/projects/`
/// (bounded to [`MAX_CLAUDE_JSONL_TOTAL_BYTES`]), deduplicating streaming assistant snapshots by
/// `message.id:requestId`, and aggregates rolling 24h / 7d / total / top-5 model usage.
#[must_use]
pub fn scan_claude_jsonl_usage(claude_dir: &Path, now_ms: i64) -> AgentLocalUsageSummary {
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return AgentLocalUsageSummary::default();
    }

    let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
    collect_jsonl_files_bounded(&projects_dir, 0, &mut files);
    files.sort_by(|(a, _), (b, _)| b.cmp(a));
    files.truncate(MAX_CLAUDE_JSONL_FILES);

    #[derive(Clone)]
    struct DedupeEntry {
        timestamp_ms: i64,
        model_id: Option<String>,
        input_tokens: u64,
        output_tokens: u64,
        cached_tokens: u64,
        cost_usd: Option<f64>,
    }

    let mut deduped: HashMap<String, DedupeEntry> = HashMap::new();
    let mut anon_counter = 0u64;
    let mut bytes_read = 0usize;

    for (_, path) in files {
        if bytes_read >= MAX_CLAUDE_JSONL_TOTAL_BYTES {
            break;
        }
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            let Ok(n) = reader.read_line(&mut line) else {
                break;
            };
            if n == 0 {
                break;
            }
            bytes_read = bytes_read.saturating_add(n);
            if bytes_read > MAX_CLAUDE_JSONL_TOTAL_BYTES {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.contains("\"usage\"") {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let msg = val.get("message").unwrap_or(&val);
            let Some(usage) = msg.get("usage").and_then(Value::as_object) else {
                continue;
            };

            let input = usage
                .get("input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = usage
                .get("output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_read = usage
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_create = usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cached = cache_read.saturating_add(cache_create);
            let cost_usd = val
                .get("costUSD")
                .or_else(|| val.get("cost_usd"))
                .or_else(|| msg.get("costUSD"))
                .and_then(Value::as_f64)
                .filter(|c| c.is_finite() && *c >= 0.0);

            if input == 0 && output == 0 && cached == 0 && cost_usd.is_none() {
                continue;
            }

            let timestamp_ms = parse_positive_timestamp_ms(val.get("timestamp")).unwrap_or(0);
            let model_id = msg
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let msg_id = msg
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let req_id = val
                .get("requestId")
                .or_else(|| val.get("request_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let dedupe_key = match (msg_id, req_id) {
                (Some(m), Some(r)) => format!("{m}:{r}"),
                (Some(m), None) => m.to_owned(),
                (None, Some(r)) => format!("req:{r}"),
                (None, None) => {
                    anon_counter = anon_counter.saturating_add(1);
                    format!("anon:{anon_counter}")
                }
            };

            let candidate = DedupeEntry {
                timestamp_ms,
                model_id,
                input_tokens: input,
                output_tokens: output,
                cached_tokens: cached,
                cost_usd,
            };

            // When the same `message.id:requestId` appears multiple times during streaming, keep
            // the snapshot with the largest total token count.
            deduped
                .entry(dedupe_key)
                .and_modify(|prev| {
                    let prev_total = prev
                        .input_tokens
                        .saturating_add(prev.output_tokens)
                        .saturating_add(prev.cached_tokens);
                    let cand_total = candidate
                        .input_tokens
                        .saturating_add(candidate.output_tokens)
                        .saturating_add(candidate.cached_tokens);
                    if cand_total >= prev_total {
                        *prev = candidate.clone();
                    }
                })
                .or_insert(candidate);
        }
    }

    let day_cutoff = now_ms.saturating_sub(ROLLING_DAY_MS);
    let week_cutoff = now_ms.saturating_sub(ROLLING_WEEK_MS);
    let mut summary = AgentLocalUsageSummary::default();
    let mut today_cost = 0.0_f64;
    let mut today_has_cost = false;
    let mut week_cost = 0.0_f64;
    let mut week_has_cost = false;
    let mut total_cost = 0.0_f64;
    let mut total_has_cost = false;
    let mut by_model_map: HashMap<String, (u64, u64, f64, bool)> = HashMap::new();

    for entry in deduped.into_values() {
        let row_tokens = entry
            .input_tokens
            .saturating_add(entry.output_tokens)
            .saturating_add(entry.cached_tokens);
        summary.total_tokens = summary.total_tokens.saturating_add(row_tokens);
        if let Some(c) = entry.cost_usd {
            total_cost += c;
            total_has_cost = true;
        }
        if entry.timestamp_ms >= week_cutoff {
            summary.week_tokens = summary.week_tokens.saturating_add(row_tokens);
            summary.week_turns = summary.week_turns.saturating_add(1);
            if let Some(c) = entry.cost_usd {
                week_cost += c;
                week_has_cost = true;
            }
        }
        if entry.timestamp_ms >= day_cutoff {
            summary.today_input_tokens = summary
                .today_input_tokens
                .saturating_add(entry.input_tokens);
            summary.today_output_tokens = summary
                .today_output_tokens
                .saturating_add(entry.output_tokens);
            summary.today_cached_tokens = summary
                .today_cached_tokens
                .saturating_add(entry.cached_tokens);
            summary.today_tokens = summary.today_tokens.saturating_add(row_tokens);
            summary.today_turns = summary.today_turns.saturating_add(1);
            if let Some(c) = entry.cost_usd {
                today_cost += c;
                today_has_cost = true;
            }
        }
        if let Some(model) = entry.model_id {
            let slot = by_model_map.entry(model).or_insert((0, 0, 0.0, false));
            slot.0 = slot.0.saturating_add(row_tokens);
            slot.1 = slot.1.saturating_add(1);
            if let Some(c) = entry.cost_usd {
                slot.2 += c;
                slot.3 = true;
            }
        }
    }

    summary.today_cost_usd = today_has_cost.then(|| round_usd(today_cost));
    summary.week_cost_usd = week_has_cost.then(|| round_usd(week_cost));
    summary.total_cost_usd = total_has_cost.then(|| round_usd(total_cost));

    let mut models: Vec<AgentModelUsageSummary> = by_model_map
        .into_iter()
        .map(
            |(model_id, (total_tokens, turns, cost_sum, has_cost))| AgentModelUsageSummary {
                model_id,
                total_tokens,
                cost_usd: has_cost.then(|| round_usd(cost_sum)),
                turns,
            },
        )
        .collect();
    models.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    models.truncate(MAX_BY_MODEL_SUMMARY);
    summary.by_model = models;
    summary
}

fn collect_jsonl_files_bounded(dir: &Path, depth: usize, out: &mut Vec<(SystemTime, PathBuf)>) {
    if depth > 4 || out.len() >= 1000 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            collect_jsonl_files_bounded(&path, depth + 1, out);
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((mtime, path));
        }
    }
}

/// Merges SQLite `run_usage` and Claude local `.jsonl` aggregates taking the per-metric maximum
/// so local Pigcode runs are never double-counted with Claude's own JSONL transcripts.
#[must_use]
pub fn merge_local_usage_max(
    sqlite: AgentLocalUsageSummary,
    jsonl: AgentLocalUsageSummary,
) -> AgentLocalUsageSummary {
    let mut by_model_map: HashMap<String, AgentModelUsageSummary> = HashMap::new();
    for item in sqlite.by_model.into_iter().chain(jsonl.by_model) {
        by_model_map
            .entry(item.model_id.clone())
            .and_modify(|prev| {
                if item.total_tokens > prev.total_tokens {
                    prev.total_tokens = item.total_tokens;
                }
                if item.turns > prev.turns {
                    prev.turns = item.turns;
                }
                prev.cost_usd = max_opt_f64(prev.cost_usd, item.cost_usd);
            })
            .or_insert(item);
    }
    let mut by_model: Vec<AgentModelUsageSummary> = by_model_map.into_values().collect();
    by_model.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    by_model.truncate(MAX_BY_MODEL_SUMMARY);

    AgentLocalUsageSummary {
        today_tokens: sqlite.today_tokens.max(jsonl.today_tokens),
        week_tokens: sqlite.week_tokens.max(jsonl.week_tokens),
        total_tokens: sqlite.total_tokens.max(jsonl.total_tokens),
        today_input_tokens: sqlite.today_input_tokens.max(jsonl.today_input_tokens),
        today_output_tokens: sqlite.today_output_tokens.max(jsonl.today_output_tokens),
        today_cached_tokens: sqlite.today_cached_tokens.max(jsonl.today_cached_tokens),
        today_cost_usd: max_opt_f64(sqlite.today_cost_usd, jsonl.today_cost_usd),
        week_cost_usd: max_opt_f64(sqlite.week_cost_usd, jsonl.week_cost_usd),
        total_cost_usd: max_opt_f64(sqlite.total_cost_usd, jsonl.total_cost_usd),
        today_turns: sqlite.today_turns.max(jsonl.today_turns),
        week_turns: sqlite.week_turns.max(jsonl.week_turns),
        by_model,
    }
}

fn max_opt_f64(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

async fn read_claude_control_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_request_id: &str,
) -> Result<Value, String> {
    let mut line = String::new();
    let mut lines_read = 0usize;
    while lines_read < 256 {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("读取 Claude stdout 失败: {err}"))?;
        if n == 0 {
            return Err(format!(
                "Claude 进程在返回 `{expected_request_id}` 响应前退出"
            ));
        }
        if n > MAX_PROBE_OUTPUT_BYTES {
            return Err("Claude stdout 行超出最大限制".to_owned());
        }
        lines_read += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("type").and_then(Value::as_str) != Some("control_response") {
            continue;
        }
        let Some(resp) = val.get("response") else {
            continue;
        };
        if resp.get("request_id").and_then(Value::as_str) != Some(expected_request_id) {
            continue;
        }
        let subtype = resp.get("subtype").and_then(Value::as_str).unwrap_or("");
        if subtype == "error" {
            let msg = resp
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| {
                    resp.get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("Claude control_request error");
            return Err(msg.to_owned());
        }
        return Ok(resp.get("response").cloned().unwrap_or(Value::Null));
    }
    Err(format!("未收到 `{expected_request_id}` 控制响应"))
}

async fn read_jsonrpc_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_id: i64,
) -> Result<Value, String> {
    let mut line = String::new();
    let mut lines_read = 0usize;
    while lines_read < 256 {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("读取 codex app-server stdout 失败: {err}"))?;
        if n == 0 {
            return Err(format!("codex app-server 在响应 id={expected_id} 前退出"));
        }
        if n > MAX_PROBE_OUTPUT_BYTES {
            return Err("codex app-server stdout 行超出最大限制".to_owned());
        }
        lines_read += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("id").and_then(Value::as_i64) != Some(expected_id) {
            continue;
        }
        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("codex app-server error");
            return Err(msg.to_owned());
        }
        return Ok(val.get("result").cloned().unwrap_or(Value::Null));
    }
    Err(format!("未收到 codex id={expected_id} 响应"))
}

fn extract_plan_from_value(val: &Value) -> Option<String> {
    val.get("subscription_type")
        .or_else(|| val.get("subscriptionType"))
        .or_else(|| val.get("plan"))
        .or_else(|| val.get("account").and_then(|a| a.get("subscription_type")))
        .or_else(|| val.get("account").and_then(|a| a.get("subscriptionType")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_embedded_json(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&trimmed[start..=end]).ok()
}

fn slugify_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    out.trim_matches('_').to_owned()
}

fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn default_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

async fn read_bounded_async<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> String {
    use tokio::io::AsyncReadExt;
    let Some(mut reader) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = MAX_PROBE_OUTPUT_BYTES.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn last_clean_line(raw: &str) -> Option<String> {
    let line = raw.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    let cleaned: String = line
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(240)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parse_antigravity_usage_json_localizes_groups_and_ignores_epoch_zero_reset() {
        let raw = r#"{
            "command": {
                "name": "usage",
                "data": {
                    "plan": "google-ai-pro",
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {
                                    "window": "5h",
                                    "remaining_fraction": 0.785,
                                    "reset_time": "2026-12-04T15:30:00Z"
                                },
                                {
                                    "window": "weekly",
                                    "remaining_fraction": 1.0,
                                    "reset_time": "1970-01-01T00:00:00Z"
                                }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {
                                    "window": "5h",
                                    "remaining_fraction": 0.25,
                                    "reset_time": 0
                                }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let parsed = parse_antigravity_usage_json(raw, 1_760_000_000_000).expect("parse agy");
        assert_eq!(parsed.plan.as_deref(), Some("google-ai-pro"));
        assert_eq!(parsed.unavailable_reason, None);
        assert_eq!(parsed.windows.len(), 3);

        assert_eq!(parsed.windows[0].kind, AgentUsageWindowKind::Session);
        assert_eq!(parsed.windows[0].label, "Gemini 模型 · 5 小时");
        assert_eq!(parsed.windows[0].used_percent, 21.5);
        assert_eq!(parsed.windows[0].window_duration_mins, Some(300));
        assert!(parsed.windows[0].resets_at_ms.is_some());

        // Untouched bucket with epoch-0 reset_time must produce `resets_at_ms == None`!
        assert_eq!(parsed.windows[1].kind, AgentUsageWindowKind::Weekly);
        assert_eq!(parsed.windows[1].label, "Gemini 模型 · 每周");
        assert_eq!(parsed.windows[1].used_percent, 0.0);
        assert_eq!(parsed.windows[1].resets_at_ms, None);
        assert_eq!(parsed.windows[1].window_duration_mins, Some(10_080));

        assert_eq!(parsed.windows[2].label, "Claude / GPT 模型 · 5 小时");
        assert_eq!(parsed.windows[2].used_percent, 75.0);
        assert_eq!(parsed.windows[2].resets_at_ms, None);
    }

    #[test]
    fn parse_claude_get_usage_response_handles_all_buckets_and_unavailable() {
        let payload = json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": { "utilization": 0.342, "resets_at": "2026-12-04T18:00:00Z" },
                "seven_day": { "utilization": 0.618, "resets_at": 1_760_500_000 },
                "model_scoped": {
                    "opus": { "utilization": 0.125, "resets_at": 1_760_500_000 }
                },
                "extra_usage": { "is_enabled": true, "used_credits": 15.0, "monthly_limit": 50.0 }
            }
        });
        let limits = parse_claude_get_usage_response(&payload, None, 1_760_000_000_000);
        assert_eq!(limits.plan.as_deref(), Some("max"));
        assert_eq!(limits.unavailable_reason, None);
        assert_eq!(limits.windows.len(), 4);
        assert_eq!(limits.windows[0].label, "5 小时会话");
        assert_eq!(limits.windows[0].used_percent, 34.2);
        assert_eq!(limits.windows[1].label, "每周限额");
        assert_eq!(limits.windows[1].used_percent, 61.8);
        assert_eq!(limits.windows[2].label, "每周 · opus");
        assert_eq!(limits.windows[2].used_percent, 12.5);
        assert_eq!(limits.windows[3].label, "超额预算");
        assert_eq!(limits.windows[3].kind, AgentUsageWindowKind::Monthly);
        assert_eq!(limits.windows[3].used_percent, 30.0);

        let unavail = parse_claude_get_usage_response(
            &json!({ "rate_limits_available": false }),
            Some("pro".to_owned()),
            1_760_000_000_000,
        );
        assert_eq!(
            unavail.unavailable_reason,
            Some(AgentUsageUnavailableReason::Unsupported)
        );
        assert_eq!(unavail.plan.as_deref(), Some("pro"));
    }

    #[test]
    fn parse_codex_rate_limits_response_maps_primary_secondary_and_plan() {
        let resp = json!({
            "rateLimits": {
                "planType": "plus",
                "primary": {
                    "usedPercent": 48.4,
                    "windowDurationMins": 300,
                    "resetsAt": 1_760_018_000
                },
                "secondary": {
                    "usedPercent": 19.0,
                    "windowDurationMins": 10080,
                    "resetsAt": 1_760_600_000
                },
                "individualLimit": {
                    "usedPercent": 5.0
                }
            }
        });
        let limits = parse_codex_rate_limits_response(&resp, 1_760_000_000_000);
        assert_eq!(limits.plan.as_deref(), Some("plus"));
        assert_eq!(limits.unavailable_reason, None);
        assert_eq!(limits.windows.len(), 3);
        assert_eq!(limits.windows[0].kind, AgentUsageWindowKind::Session);
        assert_eq!(limits.windows[0].label, "5 小时会话");
        assert_eq!(limits.windows[0].used_percent, 48.4);
        assert_eq!(limits.windows[0].resets_at_ms, Some(1_760_018_000_000));
        assert_eq!(limits.windows[1].kind, AgentUsageWindowKind::Weekly);
        assert_eq!(limits.windows[1].label, "每周限额");
        assert_eq!(limits.windows[1].used_percent, 19.0);
        assert_eq!(limits.windows[2].label, "独立配额");
        assert_eq!(limits.windows[2].used_percent, 5.0);
    }

    #[test]
    fn scan_claude_jsonl_usage_dedupes_streaming_snapshots_and_rolls_up_windows() {
        let dir = TempDir::new().expect("tempdir");
        let proj = dir.path().join("projects/demo");
        fs::create_dir_all(&proj).expect("mkdir proj");

        let now_ms = DateTime::parse_from_rfc3339("2026-12-04T12:00:00Z")
            .unwrap()
            .timestamp_millis();

        // Two streaming snapshots with the same `message.id` + `requestId` -> must dedupe to the larger one!
        // Plus one turn 3 days ago (week only) and one turn 20 days ago (total only).
        let jsonl = [
            json!({
                "timestamp": "2026-12-04T11:00:00Z",
                "requestId": "req-1",
                "costUSD": 0.05,
                "message": {
                    "id": "msg-1",
                    "model": "claude-sonnet-4-5",
                    "usage": { "input_tokens": 500, "output_tokens": 100, "cache_read_input_tokens": 200 }
                }
            }),
            json!({
                "timestamp": "2026-12-04T11:00:02Z",
                "requestId": "req-1",
                "costUSD": 0.12,
                "message": {
                    "id": "msg-1",
                    "model": "claude-sonnet-4-5",
                    "usage": { "input_tokens": 1000, "output_tokens": 300, "cache_read_input_tokens": 200, "cache_creation_input_tokens": 100 }
                }
            }),
            json!({
                "timestamp": "2026-12-01T10:00:00Z",
                "requestId": "req-2",
                "costUSD": 0.40,
                "message": {
                    "id": "msg-2",
                    "model": "claude-opus-4-5",
                    "usage": { "input_tokens": 2000, "output_tokens": 500 }
                }
            }),
            json!({
                "timestamp": "2026-11-10T10:00:00Z",
                "requestId": "req-3",
                "costUSD": 1.00,
                "message": {
                    "id": "msg-3",
                    "model": "claude-sonnet-4-5",
                    "usage": { "input_tokens": 5000, "output_tokens": 1000 }
                }
            }),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        fs::write(proj.join("session.jsonl"), jsonl).expect("write jsonl");

        let summary = scan_claude_jsonl_usage(dir.path(), now_ms);
        // Today: only deduped msg-1 (1000 + 300 + 300 = 1600, 1 turn)
        assert_eq!(summary.today_input_tokens, 1000);
        assert_eq!(summary.today_output_tokens, 300);
        assert_eq!(summary.today_cached_tokens, 300);
        assert_eq!(summary.today_tokens, 1600);
        assert_eq!(summary.today_turns, 1);
        assert_eq!(summary.today_cost_usd, Some(0.12));

        // Week: msg-1 (1600) + msg-2 (2500) = 4100, 2 turns
        assert_eq!(summary.week_tokens, 4100);
        assert_eq!(summary.week_turns, 2);
        assert_eq!(summary.week_cost_usd, Some(0.52));

        // Total: 4100 + 6000 = 10100
        assert_eq!(summary.total_tokens, 10_100);
        assert_eq!(summary.total_cost_usd, Some(1.52));
        assert_eq!(summary.by_model.len(), 2);
        assert_eq!(summary.by_model[0].model_id, "claude-sonnet-4-5");
        assert_eq!(summary.by_model[0].total_tokens, 7600);
        assert_eq!(summary.by_model[1].model_id, "claude-opus-4-5");
        assert_eq!(summary.by_model[1].total_tokens, 2500);
    }

    #[test]
    fn ingest_live_rate_limit_updates_and_deduplicates_window_in_cache() {
        let dir = TempDir::new().expect("tempdir");
        let mgr = AgentUsageManager::new(None, ProcessTreeRegistry::new(dir.path()));

        mgr.ingest_live_rate_limit(
            "claude",
            AgentUsageWindow {
                id: "five_hour".to_owned(),
                kind: AgentUsageWindowKind::Session,
                label: "5 小时会话".to_owned(),
                used_percent: 15.0,
                resets_at_ms: Some(1_760_018_000_000),
                window_duration_mins: Some(300),
            },
            Some("max".to_owned()),
        );
        mgr.ingest_live_rate_limit(
            "claude",
            AgentUsageWindow {
                id: "five_hour".to_owned(),
                kind: AgentUsageWindowKind::Session,
                label: "5 小时会话".to_owned(),
                used_percent: 28.5,
                resets_at_ms: Some(1_760_018_000_000),
                window_duration_mins: Some(300),
            },
            None,
        );

        let cached = mgr.get_cached_limits("claude", None).expect("cached");
        assert_eq!(cached.plan.as_deref(), Some("max"));
        assert_eq!(cached.windows.len(), 1);
        assert_eq!(cached.windows[0].used_percent, 28.5);
    }

    #[test]
    fn parse_opencode_go_usage_json_maps_three_windows_and_plan() {
        let raw = json!({
            "usage": {
                "rolling": { "percent": 18.44, "resetsAt": "2026-12-04T18:00:00Z" },
                "weekly":  { "percent": 42.0,  "resetsAt": "2026-12-10T00:00:00Z" },
                "monthly": { "percent": 61.2,  "resetsAt": "2027-01-01T00:00:00Z", "limited": false }
            }
        })
        .to_string();

        let limits = parse_opencode_go_usage_json(&raw, 1_760_000_000_000).expect("parsed");
        assert_eq!(limits.plan.as_deref(), Some("Go"));
        assert_eq!(limits.unavailable_reason, None);
        assert_eq!(limits.windows.len(), 3);
        assert_eq!(limits.windows[0].id, "go_rolling");
        assert_eq!(limits.windows[0].kind, AgentUsageWindowKind::Session);
        assert_eq!(limits.windows[0].used_percent, 18.4);
        assert_eq!(limits.windows[0].window_duration_mins, Some(300));
        assert!(limits.windows[0].resets_at_ms.is_some());
        assert_eq!(limits.windows[1].id, "go_weekly");
        assert_eq!(limits.windows[1].kind, AgentUsageWindowKind::Weekly);
        assert_eq!(limits.windows[1].window_duration_mins, Some(10_080));
        assert_eq!(limits.windows[2].id, "go_monthly");
        assert_eq!(limits.windows[2].kind, AgentUsageWindowKind::Monthly);
        assert_eq!(limits.windows[2].window_duration_mins, Some(43_200));
    }

    #[test]
    fn discover_opencode_go_keys_respects_priority_and_null_active_credential_rows() {
        let dir = TempDir::new().expect("tempdir");
        let oc_dir = dir.path().join("opencode");
        fs::create_dir_all(&oc_dir).expect("mkdir opencode");

        let db_path = oc_dir.join("opencode.db");
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            "CREATE TABLE credential (
                id TEXT PRIMARY KEY,
                integration_id TEXT NOT NULL,
                active INTEGER,
                time_created INTEGER NOT NULL,
                value TEXT NOT NULL
            );",
        )
        .expect("create table");
        conn.execute(
            "INSERT INTO credential VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "c1",
                "opencode-go",
                Option::<i64>::None,
                100,
                json!({"type":"key","key":"db-go-key","metadata":{"server":"https://opencode.ai/console/"}}).to_string()
            ],
        )
        .expect("insert c1");
        conn.execute(
            "INSERT INTO credential VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "c2",
                "opencode",
                Some(0i64),
                200,
                json!({"type":"key","key":"inactive-key"}).to_string()
            ],
        )
        .expect("insert c2");
        conn.execute(
            "INSERT INTO credential VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "c3",
                "opencode",
                Some(1i64),
                300,
                json!({"type":"key","key":"foreign-server-key","metadata":{"server":"https://evil.example/console"}}).to_string()
            ],
        )
        .expect("insert c3");
        drop(conn);

        fs::write(
            oc_dir.join("auth.json"),
            json!({"opencode-go": {"type": "api", "key": "auth-json-key"}}).to_string(),
        )
        .expect("write auth.json");

        let mut env = BTreeMap::new();
        env.insert(
            "XDG_DATA_HOME".to_owned(),
            dir.path().to_string_lossy().into_owned(),
        );
        env.insert("OPENCODE_API_KEY".to_owned(), "env-fallback-key".to_owned());
        let target = AgentUsageProbeTarget {
            instance_id: "opencode-acp".to_owned(),
            agent_id: "acp".to_owned(),
            provider: InstanceProviderKind::OpenCode,
            binary_path: None,
            config_dir: None,
            shadow_home: None,
            auth_method_id: None,
            auth_state: None,
            auth_fingerprint: String::new(),
            env,
            env_remove: Vec::new(),
            has_api_key_auth: false,
        };

        let keys = discover_opencode_go_keys(&target, None, false);
        assert_eq!(keys, vec!["db-go-key", "auth-json-key", "env-fallback-key"]);
    }

    #[tokio::test]
    async fn probe_opencode_limits_retries_next_key_on_401_and_handles_entitlement_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = if req.contains("Bearer good-key") {
                    (
                        "200 OK",
                        json!({
                            "usage": {
                                "rolling": { "percent": 25.0, "resetsAt": "2026-12-04T18:00:00Z" },
                                "weekly":  { "percent": 40.0, "resetsAt": "2026-12-10T00:00:00Z" },
                                "monthly": { "percent": 50.0, "resetsAt": "2027-01-01T00:00:00Z" }
                            }
                        })
                        .to_string(),
                    )
                } else if req.contains("Bearer no-sub-key") {
                    (
                        "403 Forbidden",
                        json!({"error": {"type": "EntitlementError", "message": "no go"}})
                            .to_string(),
                    )
                } else {
                    (
                        "401 Unauthorized",
                        json!({"error": {"type": "AuthError"}}).to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.expect("write");
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let oc_dir = dir.path().join("opencode");
        fs::create_dir_all(&oc_dir).expect("mkdir");
        fs::write(
            oc_dir.join("auth.json"),
            json!({"opencode-go": {"type": "api", "key": "stale-key"}}).to_string(),
        )
        .expect("write auth");

        let cfg = AgentUsageConfig {
            opencode_usage_url: format!("http://{addr}/zen/go/v1/usage"),
            opencode_native_data_dir: Some(oc_dir.clone()),
            inherit_process_opencode_env: false,
            ..AgentUsageConfig::default()
        };
        let mgr = AgentUsageManager::with_config(None, ProcessTreeRegistry::new(dir.path()), cfg);

        let mut env = BTreeMap::new();
        env.insert("OPENCODE_API_KEY".to_owned(), "good-key".to_owned());
        let target = AgentUsageProbeTarget {
            instance_id: "opencode-acp".to_owned(),
            agent_id: "acp".to_owned(),
            provider: InstanceProviderKind::OpenCode,
            binary_path: None,
            config_dir: None,
            shadow_home: None,
            auth_method_id: None,
            auth_state: None,
            auth_fingerprint: String::new(),
            env,
            env_remove: Vec::new(),
            has_api_key_auth: false,
        };
        let limits = mgr.probe_target_limits(&target).await;
        assert_eq!(limits.plan.as_deref(), Some("Go"));
        assert_eq!(limits.windows.len(), 3);
        assert_eq!(limits.windows[0].used_percent, 25.0);

        let mut env2 = BTreeMap::new();
        env2.insert(
            "OPENCODE_AUTH_CONTENT".to_owned(),
            json!({"opencode-go": {"type": "api", "key": "no-sub-key"}}).to_string(),
        );
        let target2 = AgentUsageProbeTarget {
            env: env2,
            ..target
        };
        let limits2 = mgr.probe_target_limits(&target2).await;
        assert_eq!(
            limits2.unavailable_reason,
            Some(AgentUsageUnavailableReason::Unsupported)
        );

        server.await.expect("server join");
    }
}
