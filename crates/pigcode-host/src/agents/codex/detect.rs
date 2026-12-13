//! Codex CLI binary discovery, `--version` parsing, ephemeral `codex app-server`
//! `account/read` + `model/list` probing, and fingerprint-scoped model caching.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pigcode_protocol::{AgentModelOption, ModelEffortOption};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

use crate::agents::acp::catalog::resolve_executable;
use crate::agents::adapter::{
    AgentAuthStatus, AgentDetection, AgentError, AgentLaunchConfig, normalize_cli_version,
};
use crate::agents::codex::protocol::{
    CodexWireMessage, ENV_CODEX_PATH, MAX_CODEX_LINE_BYTES, build_codex_app_server_args,
    build_codex_env, build_initialize_request, build_initialized_notification, build_rpc_request,
    parse_wire_message,
};
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, capture_process_record, configure_isolated_command,
    resolve_windows_shim_command, terminate_process_tree,
};
use crate::storage::resolve_catalog_model_context_window;

/// Default timeout for `codex --version` detection.
pub const DEFAULT_CODEX_DETECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default timeout for ephemeral `codex app-server` `account/read` + `model/list` probe.
pub const DEFAULT_CODEX_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// TTL for positive cached `model/list` snapshots.
const POSITIVE_MODEL_CACHE_TTL: Duration = Duration::from_secs(300);

/// TTL for negative (fallback) cached snapshots so transient errors recover quickly.
const NEGATIVE_MODEL_CACHE_TTL: Duration = Duration::from_secs(30);

/// Resolved Codex executable path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCodexBinary {
    pub path: PathBuf,
}

/// Resolves the `codex` CLI binary following Pigcode precedence:
/// 1. Explicit `launch_config.binary_path` (no silent fallback if explicitly invalid)
/// 2. `PIGCODE_CODEX_PATH` environment variable
/// 3. `codex` searched across `effective_path` / `PATH`
pub fn resolve_codex_binary(config: &AgentLaunchConfig) -> Result<ResolvedCodexBinary, AgentError> {
    if config.extra.get("setupMode").and_then(Value::as_str) == Some("managed") {
        let path = config
            .profile_dir
            .as_deref()
            .and_then(|dir| super::managed::installed_binary(dir).ok())
            .ok_or_else(|| AgentError::Unavailable {
                message: "托管 Codex 尚未就绪，请在当前实例中登录".to_owned(),
            })?;
        return Ok(ResolvedCodexBinary { path });
    }
    if let Some(explicit) = config
        .binary_path
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
    {
        if let Some(found) = resolve_executable(explicit, config.effective_path.as_deref()) {
            return Ok(ResolvedCodexBinary { path: found });
        }
        return Err(AgentError::Unavailable {
            message: format!("未找到配置的 Codex 可执行文件：{}", explicit.display()),
        });
    }

    if let Some(env_override) = std::env::var_os(ENV_CODEX_PATH).filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(env_override);
        if let Some(found) = resolve_executable(&candidate, config.effective_path.as_deref()) {
            return Ok(ResolvedCodexBinary { path: found });
        }
    }

    if let Some(found) = resolve_executable(Path::new("codex"), config.effective_path.as_deref()) {
        return Ok(ResolvedCodexBinary { path: found });
    }

    Err(AgentError::Unavailable {
        message: "未检测到本机 codex CLI，请安装 @openai/codex 后重新探测".to_owned(),
    })
}

/// Parses `codex --version` output (e.g. `"codex-cli 0.173.0"`) into `"0.173.0"`.
#[must_use]
pub fn parse_codex_version_output(raw: &str) -> Option<String> {
    normalize_cli_version(raw)
}

/// Probes `codex --version` with timeout and child-only env.
pub async fn probe_codex_version(
    binary: &Path,
    config: &AgentLaunchConfig,
    detect_timeout: Duration,
) -> Option<String> {
    let mut cmd = build_codex_command(binary, &["--version".to_owned()], config);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = timeout(detect_timeout, cmd.output()).await.ok()?.ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_codex_version_output(&combined)
}

/// Combined snapshot returned by an ephemeral `codex app-server --stdio` handshake probe.
#[derive(Debug, Clone, Default)]
pub struct CodexAppServerProbeSnapshot {
    pub auth: Option<AgentAuthStatus>,
    pub models: Vec<AgentModelOption>,
    pub user_agent: Option<String>,
}

/// Runs a single fast ephemeral `codex app-server --stdio` handshake querying both
/// `account/read` and `model/list`, then terminates the helper child cleanly.
pub async fn probe_codex_app_server(
    binary: &Path,
    config: &AgentLaunchConfig,
    probe_timeout: Duration,
) -> Result<CodexAppServerProbeSnapshot, AgentError> {
    let args = build_codex_app_server_args(&config.launch_args);
    let mut cmd = build_codex_command(binary, &args, config);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().map_err(|err| AgentError::Unavailable {
        message: format!("启动 codex app-server 失败: {err}"),
    })?;
    let tracked = child.id().and_then(|pid| {
        capture_process_record(
            pid,
            Some(binary.to_string_lossy().into_owned()),
            Some("codex-probe".to_owned()),
            None,
            None,
        )
    });

    let Some(mut stdin) = child.stdin.take() else {
        child.kill().await.ok();
        return Err(AgentError::Process {
            message: "无法获取 codex app-server stdin".to_owned(),
        });
    };
    let Some(stdout) = child.stdout.take() else {
        child.kill().await.ok();
        return Err(AgentError::Process {
            message: "无法获取 codex app-server stdout".to_owned(),
        });
    };

    let probe_fut = async {
        let mut reader = BufReader::new(stdout);
        let init_line = serde_json::to_string(&build_initialize_request(1)).unwrap_or_default();
        stdin
            .write_all(format!("{init_line}\n").as_bytes())
            .await
            .map_err(|err| AgentError::Process {
                message: format!("写入 codex initialize 失败: {err}"),
            })?;
        stdin.flush().await.map_err(|err| AgentError::Process {
            message: format!("刷新 codex initialize 失败: {err}"),
        })?;

        let init_result = wait_for_rpc_response(&mut reader, 1).await?;
        let user_agent = init_result
            .get("userAgent")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let codex_home_dir = init_result
            .get("codexHome")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let notif_line =
            serde_json::to_string(&build_initialized_notification()).unwrap_or_default();
        let acct_line = serde_json::to_string(&build_rpc_request(2, "account/read", json!({})))
            .unwrap_or_default();
        let models_line = serde_json::to_string(&build_rpc_request(
            3,
            "model/list",
            json!({ "includeHidden": false }),
        ))
        .unwrap_or_default();

        stdin
            .write_all(format!("{notif_line}\n{acct_line}\n{models_line}\n").as_bytes())
            .await
            .map_err(|err| AgentError::Process {
                message: format!("写入 codex probe 请求失败: {err}"),
            })?;
        stdin.flush().await.map_err(|err| AgentError::Process {
            message: format!("刷新 codex probe 请求失败: {err}"),
        })?;

        let mut snapshot = CodexAppServerProbeSnapshot {
            user_agent,
            ..CodexAppServerProbeSnapshot::default()
        };
        let mut got_account = false;
        let mut got_models = false;
        let mut lines_read = 0usize;

        while !(got_account && got_models) && lines_read < 256 {
            let mut buf = Vec::new();
            let n =
                reader
                    .read_until(b'\n', &mut buf)
                    .await
                    .map_err(|err| AgentError::Process {
                        message: format!("读取 codex app-server stdout 失败: {err}"),
                    })?;
            if n == 0 {
                break;
            }
            if n > MAX_CODEX_LINE_BYTES {
                return Err(AgentError::Protocol {
                    code: None,
                    message: "codex app-server 响应超出最大行限制".to_owned(),
                });
            }
            lines_read += 1;
            let line = String::from_utf8_lossy(&buf);
            match parse_wire_message(&line) {
                Some(CodexWireMessage::Response { id, result }) => {
                    if id.as_u64() == Some(2) {
                        snapshot.auth = parse_account_read_response(&result);
                        got_account = true;
                    } else if id.as_u64() == Some(3) {
                        snapshot.models =
                            parse_model_list_response_with_home(&result, codex_home_dir.as_deref());
                        got_models = true;
                    }
                }
                Some(CodexWireMessage::ErrorResponse { id, .. }) => {
                    if id.as_u64() == Some(2) {
                        got_account = true;
                    } else if id.as_u64() == Some(3) {
                        got_models = true;
                    }
                }
                _ => {}
            }
        }

        Ok::<CodexAppServerProbeSnapshot, AgentError>(snapshot)
    };

    let outcome = timeout(probe_timeout, probe_fut).await;
    drop(stdin);
    if let Some(rec) = tracked {
        terminate_process_tree(
            rec.pid,
            rec.start_time_secs,
            rec.pgid,
            Duration::from_millis(300),
        )
        .await
        .ok();
    } else {
        child.kill().await.ok();
    }
    child.wait().await.ok();

    match outcome {
        Ok(res) => res,
        Err(_) => Err(AgentError::Timeout {
            message: "codex app-server 探测超时".to_owned(),
        }),
    }
}

async fn wait_for_rpc_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_id: u64,
) -> Result<Value, AgentError> {
    let mut lines_read = 0usize;
    while lines_read < 128 {
        let mut buf = Vec::new();
        let n = reader
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|err| AgentError::Process {
                message: format!("读取 codex app-server 响应失败: {err}"),
            })?;
        if n == 0 {
            return Err(AgentError::Process {
                message: format!("codex app-server 在响应 id={expected_id} 前退出"),
            });
        }
        if n > MAX_CODEX_LINE_BYTES {
            return Err(AgentError::Protocol {
                code: None,
                message: "codex app-server 响应超出最大行限制".to_owned(),
            });
        }
        lines_read += 1;
        let line = String::from_utf8_lossy(&buf);
        match parse_wire_message(&line) {
            Some(CodexWireMessage::Response { id, result }) if id.as_u64() == Some(expected_id) => {
                return Ok(result);
            }
            Some(CodexWireMessage::ErrorResponse {
                id, code, message, ..
            }) if id.as_u64() == Some(expected_id) => {
                return Err(AgentError::Protocol { code, message });
            }
            _ => {}
        }
    }
    Err(AgentError::Protocol {
        code: None,
        message: format!("未收到 codex app-server 响应 id={expected_id}"),
    })
}

/// Parses `account/read` result into Pigcode's [`AgentAuthStatus`].
///
/// Mirrors T3 Code semantics: when `requiresOpenaiAuth == false` (custom provider in
/// `~/.codex/config.toml`), Codex is ready even if `account` is `null`.
#[must_use]
pub fn parse_account_read_response(result: &Value) -> Option<AgentAuthStatus> {
    let requires_auth = result
        .get("requiresOpenaiAuth")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let account = result.get("account").filter(|v| !v.is_null());

    if let Some(acct) = account {
        let acct_type = acct.get("type").and_then(Value::as_str).unwrap_or("");
        match acct_type {
            "chatgpt" => {
                let email = acct
                    .get("email")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let plan = acct
                    .get("planType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "unknown")
                    .map(str::to_owned);
                return Some(AgentAuthStatus {
                    logged_in: true,
                    auth_method: Some("chatgpt".to_owned()),
                    subscription_type: plan,
                    email,
                });
            }
            "apiKey" => {
                return Some(AgentAuthStatus {
                    logged_in: true,
                    auth_method: Some("api_key".to_owned()),
                    subscription_type: None,
                    email: None,
                });
            }
            "amazonBedrock" => {
                return Some(AgentAuthStatus {
                    logged_in: true,
                    auth_method: Some("bedrock".to_owned()),
                    subscription_type: None,
                    email: None,
                });
            }
            _ => {}
        }
    }

    if !requires_auth {
        return Some(AgentAuthStatus {
            logged_in: true,
            auth_method: Some("custom_provider".to_owned()),
            subscription_type: None,
            email: None,
        });
    }

    Some(AgentAuthStatus {
        logged_in: false,
        auth_method: None,
        subscription_type: None,
        email: None,
    })
}

/// Maps Codex reasoning effort identifiers to clean user-facing labels.
#[must_use]
pub fn reasoning_effort_label(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" => "关闭".to_owned(),
        "minimal" => "极简".to_owned(),
        "low" => "低".to_owned(),
        "medium" => "中".to_owned(),
        "high" => "高".to_owned(),
        "xhigh" => "极高".to_owned(),
        "max" => "最大".to_owned(),
        "ultra" => "极限".to_owned(),
        other => other.to_owned(),
    }
}

/// Parses `model/list` JSON response (`{ data: [...] }`) into ordered [`AgentModelOption`] entries.
#[must_use]
pub fn parse_model_list_response(result: &Value) -> Vec<AgentModelOption> {
    parse_model_list_response_with_home(result, None)
}

fn parse_model_list_response_with_home(
    result: &Value,
    codex_home: Option<&Path>,
) -> Vec<AgentModelOption> {
    let Some(data) = result.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut parsed: Vec<(bool, AgentModelOption)> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for item in data {
        if item.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let id = item
            .get("model")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(id) = id else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let display_name = item
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let is_default = item
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut efforts: Vec<ModelEffortOption> = Vec::new();
        if let Some(arr) = item
            .get("supportedReasoningEfforts")
            .and_then(Value::as_array)
        {
            for entry in arr {
                let eff = entry
                    .get("reasoningEffort")
                    .and_then(Value::as_str)
                    .or_else(|| entry.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(val) = eff
                    && !efforts.iter().any(|e| e.value == val)
                {
                    efforts.push(ModelEffortOption {
                        value: val.to_owned(),
                        label: reasoning_effort_label(val),
                    });
                }
            }
        }
        let default_effort = item
            .get("defaultReasoningEffort")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "none")
            .map(str::to_owned)
            .filter(|def| efforts.is_empty() || efforts.iter().any(|e| e.value == *def))
            .or_else(|| efforts.first().map(|e| e.value.clone()));

        let context_window = resolve_catalog_model_context_window(id, Some("codex"), codex_home)
            .and_then(|v| u32::try_from(v).ok());

        parsed.push((
            is_default,
            AgentModelOption {
                id: id.to_owned(),
                display_name,
                context_window,
                efforts,
                default_effort,
            },
        ));
    }

    // Place default model first while preserving provider order for remaining models.
    parsed.sort_by_key(|(is_def, _)| !*is_def);
    parsed.into_iter().map(|(_, m)| m).collect()
}

/// Safe fallback Codex models used only when `model/list` probing fails or times out.
#[must_use]
pub fn fallback_codex_models() -> Vec<AgentModelOption> {
    let std_efforts = || {
        vec![
            ModelEffortOption {
                value: "low".into(),
                label: "低".into(),
            },
            ModelEffortOption {
                value: "medium".into(),
                label: "中".into(),
            },
            ModelEffortOption {
                value: "high".into(),
                label: "高".into(),
            },
            ModelEffortOption {
                value: "xhigh".into(),
                label: "极高".into(),
            },
        ]
    };
    vec![
        AgentModelOption {
            id: "gpt-5.4".into(),
            display_name: "GPT-5.4".into(),
            context_window: Some(400_000),
            efforts: std_efforts(),
            default_effort: Some("medium".into()),
        },
        AgentModelOption {
            id: "gpt-5.3-codex".into(),
            display_name: "GPT-5.3 Codex".into(),
            context_window: Some(400_000),
            efforts: std_efforts(),
            default_effort: Some("medium".into()),
        },
        AgentModelOption {
            id: "gpt-5.4-mini".into(),
            display_name: "GPT-5.4 Mini".into(),
            context_window: Some(400_000),
            efforts: std_efforts(),
            default_effort: Some("medium".into()),
        },
    ]
}

/// Builds a process-tree-isolated [`Command`] targeting the `codex` binary with child-only env.
#[must_use]
pub fn build_codex_command(binary: &Path, args: &[String], config: &AgentLaunchConfig) -> Command {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(binary, &os_args);
    let mut cmd = Command::new(&resolved.program);
    cmd.args(&resolved.args);
    for key in &config.env_remove {
        cmd.env_remove(key);
    }
    for (k, v) in build_codex_env(config) {
        cmd.env(k, v);
    }
    configure_isolated_command(&mut cmd);
    cmd
}

/// Fingerprint-scoped cache for `codex app-server` `model/list` + `account/read` probes,
/// with per-key single-flight serialization so concurrent `detect_codex` and
/// `list_codex_models` calls never spawn duplicate `codex app-server` subprocesses.
#[derive(Debug, Default, Clone)]
pub struct CodexProbeCache {
    entries: Arc<Mutex<HashMap<String, CachedProbeEntry>>>,
    in_flight: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

#[derive(Debug, Clone)]
struct CachedProbeEntry {
    snapshot: CodexAppServerProbeSnapshot,
    positive: bool,
    cached_at: Instant,
}

impl CodexProbeCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes a deterministic cache key covering binary path, instance ID, account
    /// fingerprint, and auth-relevant environment overrides (`CODEX_HOME`, `OPENAI_BASE_URL`, etc.).
    #[must_use]
    pub fn cache_key(binary: &Path, config: &AgentLaunchConfig) -> String {
        let mut hasher = Sha256::new();
        hasher.update(binary.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        if let Some(ref iid) = config.instance_id {
            hasher.update(iid.as_bytes());
        }
        hasher.update(b"\0");
        if let Some(ref fp) = config.account_fingerprint {
            hasher.update(fp.as_bytes());
        }
        hasher.update(b"\0");
        for (k, v) in &config.env {
            hasher.update(k.as_bytes());
            hasher.update(b"=");
            hasher.update(v.as_bytes());
            hasher.update(b"\n");
        }
        if config.api_key.is_some() {
            hasher.update(b"has_api_key=1");
        }
        format!(
            "{}:{:x}",
            config.instance_id.as_deref().unwrap_or_default(),
            hasher.finalize()
        )
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<CodexAppServerProbeSnapshot> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.get(key)?;
        let ttl = if entry.positive {
            POSITIVE_MODEL_CACHE_TTL
        } else {
            NEGATIVE_MODEL_CACHE_TTL
        };
        if entry.cached_at.elapsed() <= ttl {
            Some(entry.snapshot.clone())
        } else {
            None
        }
    }

    pub fn insert(&self, key: String, snapshot: CodexAppServerProbeSnapshot, positive: bool) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(
            key,
            CachedProbeEntry {
                snapshot,
                positive,
                cached_at: Instant::now(),
            },
        );
    }

    pub fn invalidate_instance(&self, instance: &str) {
        let prefix = format!("{instance}:");
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|k, _| !k.starts_with(&prefix));
    }

    pub fn clear(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
    }

    fn key_gate(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() > 64 {
            guard.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        Arc::clone(
            guard
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Returns a fresh cached snapshot or executes `probe` once under a per-key async lock,
    /// coalescing concurrent cold-cache callers (`detect_codex` + `list_codex_models`).
    pub async fn get_or_probe_with<F, Fut, E>(
        &self,
        key: String,
        probe: F,
    ) -> Option<CodexAppServerProbeSnapshot>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<CodexAppServerProbeSnapshot, E>>,
    {
        if let Some(cached) = self.get(&key) {
            return Some(cached);
        }
        let gate = self.key_gate(&key);
        let _permit = gate.lock().await;
        if let Some(cached) = self.get(&key) {
            return Some(cached);
        }
        match probe().await {
            Ok(snap) => {
                let positive = !snap.models.is_empty();
                self.insert(key, snap.clone(), positive);
                Some(snap)
            }
            Err(_) => {
                self.insert(key, CodexAppServerProbeSnapshot::default(), false);
                None
            }
        }
    }
}

/// Full detection flow: resolves `codex` binary, reads `codex --version`, and queries
/// `codex app-server` (`account/read` + `model/list`, cached + single-flight by account fingerprint).
pub async fn detect_codex(
    config: &AgentLaunchConfig,
    cache: &CodexProbeCache,
    detect_timeout: Duration,
    probe_timeout: Duration,
) -> AgentDetection {
    let binary = match resolve_codex_binary(config) {
        Ok(b) => b.path,
        Err(err) => {
            return AgentDetection {
                available: false,
                version: None,
                binary_path: None,
                auth: None,
                reason: Some(err.to_string()),
            };
        }
    };

    let cache_key = CodexProbeCache::cache_key(&binary, config);
    let (version, snapshot) = tokio::join!(
        probe_codex_version(&binary, config, detect_timeout),
        cache.get_or_probe_with(cache_key, || {
            probe_codex_app_server(&binary, config, probe_timeout)
        })
    );

    let version_final = version.or_else(|| {
        snapshot
            .as_ref()
            .and_then(|s| s.user_agent.as_deref())
            .and_then(parse_codex_version_output)
    });

    AgentDetection {
        available: true,
        version: version_final,
        binary_path: Some(binary),
        auth: snapshot.and_then(|s| s.auth),
        reason: None,
    }
}

/// Lists models for Codex via cached + single-flight `codex app-server` `model/list`, falling back
/// to [`fallback_codex_models`] if the live probe returns empty or errors.
pub async fn list_codex_models(
    config: &AgentLaunchConfig,
    cache: &CodexProbeCache,
    probe_timeout: Duration,
) -> Result<Vec<AgentModelOption>, AgentError> {
    let binary = resolve_codex_binary(config)?.path;
    let cache_key = CodexProbeCache::cache_key(&binary, config);

    if let Some(snap) = cache
        .get_or_probe_with(cache_key, || {
            probe_codex_app_server(&binary, config, probe_timeout)
        })
        .await
        && !snap.models.is_empty()
    {
        return Ok(snap.models);
    }
    Ok(fallback_codex_models())
}

/// Re-exported grace constant so tests stay aligned with process-tree cleanup defaults.
pub const CODEX_TERMINATE_GRACE: Duration = DEFAULT_TERMINATE_GRACE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_version_banner() {
        assert_eq!(
            parse_codex_version_output("codex-cli 0.173.0\n").as_deref(),
            Some("0.173.0")
        );
        assert_eq!(
            parse_codex_version_output("pigcode/0.173.0 (Mac OS 15.6.1; arm64)").as_deref(),
            Some("0.173.0")
        );
    }

    #[test]
    fn account_read_treats_custom_provider_without_openai_auth_as_ready() {
        let custom = parse_account_read_response(&json!({
            "account": null,
            "requiresOpenaiAuth": false,
        }))
        .unwrap();
        assert!(custom.logged_in);
        assert_eq!(custom.auth_method.as_deref(), Some("custom_provider"));

        let pro = parse_account_read_response(&json!({
            "account": {
                "type": "chatgpt",
                "email": "dev@example.com",
                "planType": "pro"
            },
            "requiresOpenaiAuth": true,
        }))
        .unwrap();
        assert!(pro.logged_in);
        assert_eq!(pro.subscription_type.as_deref(), Some("pro"));
        assert_eq!(pro.email.as_deref(), Some("dev@example.com"));
    }

    #[test]
    fn parses_model_list_with_default_first_and_efforts() {
        let models = parse_model_list_response(&json!({
            "data": [
                {
                    "id": "m-secondary",
                    "model": "m-secondary",
                    "displayName": "Secondary",
                    "hidden": false,
                    "isDefault": false,
                    "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "high"}],
                    "defaultReasoningEffort": "high"
                },
                {
                    "id": "m-hidden",
                    "model": "m-hidden",
                    "displayName": "Hidden",
                    "hidden": true,
                    "isDefault": false,
                    "supportedReasoningEfforts": []
                },
                {
                    "id": "gpt-5.4",
                    "model": "gpt-5.4",
                    "displayName": "GPT-5.4",
                    "hidden": false,
                    "isDefault": true,
                    "supportedReasoningEfforts": [{"reasoningEffort": "medium"}, {"reasoningEffort": "xhigh"}],
                    "defaultReasoningEffort": "medium"
                }
            ]
        }));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-5.4");
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert_eq!(models[0].efforts.len(), 2);
        assert_eq!(models[1].id, "m-secondary");
    }

    #[tokio::test]
    async fn probe_cache_coalesces_concurrent_cold_cache_probes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = CodexProbeCache::new();
        let invocations = Arc::new(AtomicUsize::new(0));
        let inv1 = Arc::clone(&invocations);
        let inv2 = Arc::clone(&invocations);

        let (a, b) = tokio::join!(
            cache.get_or_probe_with("same-key".to_owned(), move || async move {
                inv1.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok::<_, ()>(CodexAppServerProbeSnapshot {
                    user_agent: Some("codex-cli 0.175.0".to_owned()),
                    auth: None,
                    models: fallback_codex_models(),
                })
            }),
            cache.get_or_probe_with("same-key".to_owned(), move || async move {
                inv2.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok::<_, ()>(CodexAppServerProbeSnapshot {
                    user_agent: Some("codex-cli 0.175.0".to_owned()),
                    auth: None,
                    models: fallback_codex_models(),
                })
            })
        );

        assert_eq!(
            invocations.load(Ordering::SeqCst),
            1,
            "concurrent cold-cache probes for the same key must execute only once"
        );
        assert!(a.is_some());
        assert!(b.is_some());
    }
}
