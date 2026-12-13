//! Per-instance Agent authentication & isolated profile engine (T3 Code exact multi-instance model).
//!
//! Replaces the global Account Pool with self-contained per-instance isolation:
//! - **Claude Code**: `0o700` isolated `CLAUDE_CONFIG_DIR` sharing safe user config (`CLAUDE.md`
//!   import, `plugins`/`skills` symlinks, sanitized `settings.json` stripping `apiKeyHelper` &
//!   `ANTHROPIC_*` env) while keeping `.credentials.json`/`.claude.json` strictly isolated, plus
//!   `ANTHROPIC_API_KEY=""` guard for `ANTHROPIC_AUTH_TOKEN` + `ANTHROPIC_BASE_URL` gateways.
//! - **Codex**: `0o700` Shadow Home (`CODEX_HOME`) symlinking `sessions`, `archived_sessions`,
//!   `sqlite`, `skills`, `plugins`, `worktrees`, `config.toml` while keeping `auth.json` and
//!   `models_cache.json` strictly private non-symlinks.
//! - **Antigravity**: `0o700` isolated `--gemini-dir` / `GEMINI_HOME` profile with
//!   `antigravity-acp/settings.json`, safe `~/.gemini` item sharing, ambient Google/Gemini env
//!   stripping, and T3 Code's `SSH_CONNECTION=127.0.0.1 0 127.0.0.1 0` +
//!   `AGY_ACP_FORCE_FILE_STORAGE=1` trick for parallel multi-account OAuth login (`agy acp
//!   --gemini-dir <dir> --app-data-dir antigravity-acp --login`) with strict URL/callback-code
//!   validation via `agent.authStart` -> `agent.authRespond` -> `agent.authLogout`.
//! - **OpenCode**: isolated `OPENCODE_CONFIG_DIR`.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pigcode_protocol::domain::{AgentAuthPhase, AgentAuthState, AgentAuthStatusResult};
use pigcode_protocol::methods::{AgentAuthCancelResult, AgentAuthLogoutResult};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::watch;
use tracing::debug;
use url::Url;
use uuid::Uuid;

use crate::agents::adapter::{AgentAuthStatus, AgentLaunchConfig};
use crate::agents::claude::detect::{
    BinaryResolution, parse_auth_status_json, resolve_claude_binary,
};
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, TrackedProcessRecord, capture_process_record,
    configure_isolated_command, resolve_windows_shim_command, terminate_process_tree,
};
use crate::capabilities::extract_installed_registry_info;
use crate::config::{ConfigError, ensure_private_dir, write_private_file_atomic};

/// Subdirectory under `<profileDir>` holding Host-managed per-instance isolated directories (`0o700`).
pub const INSTANCES_DIR_NAME: &str = "instances";

/// Fixed `--app-data-dir` subdirectory inside an isolated Antigravity profile directory.
pub const ANTIGRAVITY_APP_DATA_DIR: &str = "antigravity-acp";

/// OAuth token filename persisted by `agy` when `SSH_CONNECTION` + `AGY_ACP_FORCE_FILE_STORAGE=1`
/// are set.
pub const ANTIGRAVITY_OAUTH_TOKEN_FILE: &str = "antigravity-oauth-token";

/// Secondary ACP token file cleaned up on `agent.authLogout` if present.
const ANTIGRAVITY_ACP_TOKEN_FILE: &str = "acp_token.json";

/// Synthetic `SSH_CONNECTION` value that instructs `agy` to bypass the global OS keychain and store
/// OAuth tokens in `<gemini-dir>/antigravity-acp/antigravity-oauth-token` (T3 Code trick).
pub const ANTIGRAVITY_SSH_CONNECTION_TRICK: &str = "127.0.0.1 0 127.0.0.1 0";

/// Ambient host environment variables stripped from isolated Antigravity subprocesses so host
/// global credentials never bleed into an isolated multi-instance profile.
pub const ANTIGRAVITY_STRIP_ENV_VARS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
];

/// Hard upper bound for an asynchronous interactive CLI login subprocess.
const OAUTH_LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for post-login CLI verification probes (`claude auth status`, `codex login status`).
const AUTH_VERIFY_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// Initial grace wait in `agent.authStart` for Claude/Codex so fast CLIs return `authUrl` immediately.
const BROWSER_AUTH_START_PEEK: Duration = Duration::from_millis(800);

/// Initial grace wait in `agent.authStart` for Antigravity (`agy --login`) so it usually returns
/// `AwaitingCode` + `authUrl` directly in the `agent.authStart` response.
const ANTIGRAVITY_AUTH_START_PEEK: Duration = Duration::from_millis(1500);

/// Bounded wait in `agent.authRespond` after closing stdin so quick code exchanges return the final
/// `Succeeded`/`Failed` state synchronously without needing a follow-up poll.
const AUTH_RESPOND_WAIT: Duration = Duration::from_secs(15);

/// Maximum bytes read per OAuth login stdout/stderr line.
const MAX_LOGIN_LINE_BYTES: usize = 16 * 1024;

/// Maximum length of an Antigravity bare authorization code token (`^[\w./~-]{1,2048}$`).
const MAX_ANTIGRAVITY_CODE_LEN: usize = 2048;

/// Claude directories safely shared (symlink on Unix) into isolated homes.
#[cfg(unix)]
const CLAUDE_SHARED_SUBDIRS: &[&str] = &["plugins", "skills"];

/// Codex Shadow Home directories symlinked into isolated homes (T3 `CodexHomeLayout` pattern).
#[cfg(any(unix, test))]
const CODEX_SHADOW_DIRS: &[&str] = &[
    "sessions",
    "archived_sessions",
    "sqlite",
    "skills",
    "plugins",
    "worktrees",
];

/// Codex files that MUST remain strictly private non-symlinks inside isolated Shadow Homes.
const CODEX_PRIVATE_FILES: &[&str] = &["auth.json", "models_cache.json"];

/// Safe items selectively shared from native `~/.gemini` into isolated Antigravity profiles.
const ANTIGRAVITY_SHARED_ITEMS: &[&str] = &[
    "AGENTS.md",
    "GEMINI.md",
    "config/skills.json",
    "config/mcp_config.json",
    "config/skills",
    "antigravity-cli/skills",
];

/// Callback invoked after a per-instance login or logout mutates auth state. Receives `instance_id`.
pub type InstanceAuthChangedCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Errors returned by [`InstanceAuthManager`] and isolated profile helpers.
#[derive(Debug, Error)]
pub enum InstanceAuthError {
    #[error("invalid authentication parameters: {0}")]
    InvalidParams(String),

    #[error("authentication session or instance not found: {0}")]
    NotFound(String),

    #[error("CLI unavailable: {0}")]
    CliUnavailable(String),

    #[error("host config / directory error: {0}")]
    Config(#[from] ConfigError),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Provider family inferred for an Agent instance (drives config directory & auth isolation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstanceProviderKind {
    Claude,
    Codex,
    OpenCode,
    GrokBuild,
    Antigravity,
    Other,
}

impl InstanceProviderKind {
    /// Directory slug under `<profileDir>/instances/<slug>/`.
    #[must_use]
    pub const fn dir_slug(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::GrokBuild => "cursor",
            Self::Other => "custom",
        }
    }

    /// Provider filter used by usage.summary on both sides of the desktop bridge.
    #[must_use]
    pub const fn usage_slug(self) -> &'static str {
        match self {
            Self::Other => "other",
            _ => self.dir_slug(),
        }
    }
}

/// Configurable native CLI home directories and optional binary overrides (for deterministic tests).
#[derive(Debug, Clone, Default)]
pub struct InstanceScanRoots {
    /// Native Claude Code config directory (`$CLAUDE_CONFIG_DIR` or `~/.claude`).
    pub claude_native_dir: Option<PathBuf>,
    /// Native Codex config directory (`$CODEX_HOME` or `~/.codex`).
    pub codex_native_dir: Option<PathBuf>,
    /// Native Gemini / Antigravity config directory (`$GEMINI_HOME` or `~/.gemini`).
    pub gemini_native_dir: Option<PathBuf>,
    /// Native OpenCode data directory (`$XDG_DATA_HOME/opencode` or `~/.local/share/opencode`).
    pub opencode_data_dir: Option<PathBuf>,
    /// Optional explicit Claude CLI executable override (primarily for tests).
    pub claude_cli_override: Option<PathBuf>,
    /// Optional explicit Codex CLI executable override (primarily for tests).
    pub codex_cli_override: Option<PathBuf>,
    /// Optional explicit Antigravity (`agy`) CLI executable override (primarily for tests).
    pub agy_cli_override: Option<PathBuf>,
}

impl InstanceScanRoots {
    /// Resolves default native Claude, Codex, Gemini, and OpenCode directories from the OS env.
    #[must_use]
    pub fn from_env() -> Self {
        let home = home_dir();
        let claude_native_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".claude")));
        let codex_native_dir = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".codex")));
        let gemini_native_dir = std::env::var_os("GEMINI_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".gemini")));
        let opencode_data_dir = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(|d| PathBuf::from(d).join("opencode"))
            .or_else(|| {
                home.as_ref()
                    .map(|h| h.join(".local").join("share").join("opencode"))
            });
        Self {
            claude_native_dir,
            codex_native_dir,
            gemini_native_dir,
            opencode_data_dir,
            claude_cli_override: None,
            codex_cli_override: None,
            agy_cli_override: None,
        }
    }
}

/// Read-only authentication status & capability projection for [`pigcode_protocol::AgentInstanceOption`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceAuthInspection {
    pub auth_state: AgentAuthState,
    pub auth_summary: Option<String>,
    pub can_sign_in: bool,
    pub can_sign_out: bool,
}

/// Inputs for resolving an instance's isolated launch environment, arguments, fingerprint, and
/// read-only auth inspection.
pub struct InstanceLaunchAuthInput<'a> {
    pub agent_id: &'a str,
    pub instance_id: &'a str,
    pub binary_path: Option<&'a Path>,
    pub launch_args: &'a [String],
    pub config_dir: Option<&'a Path>,
    pub shadow_home: Option<&'a Path>,
    pub gcp_project: Option<&'a str>,
    pub gcp_location: Option<&'a str>,
    pub plain_env: &'a BTreeMap<String, String>,
    pub secret_env: &'a BTreeMap<String, String>,
    pub legacy_api_key: Option<&'a str>,
    pub extra: &'a Value,
}

/// Resolved per-instance launch environment, ambient env removals, launch arguments, cache/session
/// invalidation fingerprint, and read-only auth inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInstanceLaunchAuth {
    pub provider: InstanceProviderKind,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub launch_args: Vec<String>,
    /// When `true`, callers MUST NOT forward legacy single-slot `api_key` into
    /// [`AgentLaunchConfig::api_key`] (e.g. Antigravity switched back to an OAuth mode).
    pub suppress_legacy_api_key: bool,
    pub auth_fingerprint: String,
    pub inspection: InstanceAuthInspection,
}

/// Target metadata passed to [`InstanceAuthManager::start_auth`].
#[derive(Debug, Clone)]
pub struct InstanceAuthStartTarget {
    pub managed_codex: bool,
    pub instance_id: String,
    pub agent_id: String,
    pub provider: InstanceProviderKind,
    pub binary_path: Option<PathBuf>,
    pub config_dir: Option<PathBuf>,
    pub shadow_home: Option<PathBuf>,
    pub auth_method_id: Option<String>,
    pub gcp_project: Option<String>,
    pub gcp_location: Option<String>,
}

/// Target metadata passed to [`InstanceAuthManager::logout_instance`].
#[derive(Debug, Clone)]
pub struct InstanceLogoutTarget {
    pub instance_id: String,
    pub provider: InstanceProviderKind,
    pub config_dir: Option<PathBuf>,
    pub shadow_home: Option<PathBuf>,
}

/// Parsed identity metadata from a Codex `auth.json` file (read-only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexAuthInfo {
    pub email: Option<String>,
    pub plan: Option<String>,
}

struct ActiveAuthSession {
    status: Mutex<AgentAuthStatusResult>,
    expected_state: Mutex<Option<String>>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    cancel_tx: watch::Sender<bool>,
    tracked_process: Mutex<Option<TrackedProcessRecord>>,
    done_tx: watch::Sender<bool>,
    update_tx: watch::Sender<u64>,
    terminal_lock: Mutex<()>,
}

/// Thread-safe per-instance authentication & profile isolation manager shared by Host RPC handlers
/// and Mobile instance synchronization.
#[derive(Clone)]
pub struct InstanceAuthManager {
    inner: Arc<InstanceAuthManagerInner>,
}

struct InstanceAuthManagerInner {
    profile_dir: PathBuf,
    process_tree: ProcessTreeRegistry,
    effective_path: Option<OsString>,
    scan_roots: InstanceScanRoots,
    active_sessions: Mutex<HashMap<String, Arc<ActiveAuthSession>>>,
}

impl std::fmt::Debug for InstanceAuthManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceAuthManager")
            .field("profile_dir", &self.inner.profile_dir)
            .finish_non_exhaustive()
    }
}

impl InstanceAuthManager {
    /// Creates an [`InstanceAuthManager`] using OS environment native CLI roots.
    #[must_use]
    pub fn new(
        profile_dir: impl Into<PathBuf>,
        process_tree: ProcessTreeRegistry,
        effective_path: Option<OsString>,
    ) -> Self {
        Self::with_scan_roots(
            profile_dir,
            process_tree,
            effective_path,
            InstanceScanRoots::from_env(),
        )
    }

    /// Creates an [`InstanceAuthManager`] with explicit [`InstanceScanRoots`] (for deterministic tests).
    #[must_use]
    pub fn with_scan_roots(
        profile_dir: impl Into<PathBuf>,
        process_tree: ProcessTreeRegistry,
        effective_path: Option<OsString>,
        scan_roots: InstanceScanRoots,
    ) -> Self {
        Self {
            inner: Arc::new(InstanceAuthManagerInner {
                profile_dir: profile_dir.into(),
                process_tree,
                effective_path,
                scan_roots,
                active_sessions: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Returns the configured native CLI scan roots.
    #[must_use]
    pub fn scan_roots(&self) -> &InstanceScanRoots {
        &self.inner.scan_roots
    }

    /// Returns the Host profile directory root.
    #[must_use]
    pub fn profile_dir(&self) -> &Path {
        &self.inner.profile_dir
    }

    /// Allocates a Host-managed isolated directory path `<profileDir>/instances/<provider>/<slug>`.
    #[must_use]
    pub fn allocate_instance_dir(
        &self,
        provider: InstanceProviderKind,
        instance_id: &str,
    ) -> PathBuf {
        allocate_managed_instance_dir(&self.inner.profile_dir, provider, instance_id)
    }

    /// Resolves per-instance isolated env, ambient `env_remove` keys, launch arguments,
    /// cache/session invalidation fingerprint, and fast read-only auth inspection.
    pub fn resolve_instance_launch(
        &self,
        input: &InstanceLaunchAuthInput<'_>,
    ) -> Result<ResolvedInstanceLaunchAuth, InstanceAuthError> {
        let preset_id = extract_preset_id_from_extra(input.extra);
        let provider = detect_instance_provider(
            input.agent_id,
            input.instance_id,
            preset_id.as_deref(),
            input.binary_path,
            input.extra,
        );
        let auth_method_id = extract_auth_method_from_extra(input.extra);

        let mut user_env = BTreeMap::new();
        for (k, v) in input.plain_env {
            user_env.insert(k.clone(), v.clone());
        }
        for (k, v) in input.secret_env {
            user_env.insert(k.clone(), v.clone());
        }

        let mut env = BTreeMap::new();
        let mut env_remove = Vec::new();
        let mut launch_args = input.launch_args.to_vec();
        let mut auth_files_for_fp: Vec<PathBuf> = Vec::new();
        let mut suppress_legacy_api_key = false;

        let inspection = match provider {
            InstanceProviderKind::Antigravity => {
                let has_gemini_api_key = user_env
                    .get("GEMINI_API_KEY")
                    .is_some_and(|v| !v.trim().is_empty())
                    || input.legacy_api_key.is_some_and(|v| !v.trim().is_empty());
                let has_google_api_key = user_env
                    .get("GOOGLE_API_KEY")
                    .is_some_and(|v| !v.trim().is_empty());
                let has_api_key_secret = has_gemini_api_key || has_google_api_key;
                let normalized_auth_method = auth_method_id
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                let is_non_personal_auth = matches!(
                    normalized_auth_method.as_deref(),
                    Some("gemini-api-key" | "agent-platform" | "oauth-business")
                );
                let is_isolated =
                    input.config_dir.is_some() || is_non_personal_auth || has_api_key_secret;

                if is_isolated {
                    let effective_dir = input
                        .config_dir
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| self.allocate_instance_dir(provider, input.instance_id));
                    let effective_auth_method =
                        normalized_auth_method
                            .as_deref()
                            .unwrap_or(if has_gemini_api_key {
                                "gemini-api-key"
                            } else if has_google_api_key {
                                "agent-platform"
                            } else {
                                "oauth-personal"
                            });

                    prepare_antigravity_isolated_profile(
                        &effective_dir,
                        effective_auth_method,
                        input.gcp_project,
                        input.gcp_location,
                        self.inner.scan_roots.gemini_native_dir.as_deref(),
                    )?;

                    for key in ANTIGRAVITY_STRIP_ENV_VARS {
                        env_remove.push((*key).to_owned());
                    }

                    let dir_str = effective_dir.to_string_lossy().into_owned();
                    if !has_gemini_dir_flag(&launch_args) {
                        launch_args.push("--gemini-dir".to_owned());
                        launch_args.push(dir_str.clone());
                    }
                    if !has_app_data_dir_flag(&launch_args) {
                        launch_args.push("--app-data-dir".to_owned());
                        launch_args.push(ANTIGRAVITY_APP_DATA_DIR.to_owned());
                    }

                    env.insert("GEMINI_HOME".to_owned(), dir_str);
                    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned());
                    let is_oauth_mode = effective_auth_method
                        .eq_ignore_ascii_case("oauth-personal")
                        || effective_auth_method.eq_ignore_ascii_case("oauth-business");
                    if is_oauth_mode {
                        env.insert(
                            "SSH_CONNECTION".to_owned(),
                            ANTIGRAVITY_SSH_CONNECTION_TRICK.to_owned(),
                        );
                        env.insert("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned());
                        env.insert(
                            "AGY_CLI_FORCE_FILE_TOKEN_STORAGE".to_owned(),
                            "1".to_owned(),
                        );
                    }

                    // Filter conflicting Google/Gemini credential env vars per active auth mode
                    // so switching back from API Key -> OAuth (or between API Key & Agent Platform)
                    // never bleeds stale `secretEnv` keys into the child process!
                    if is_oauth_mode {
                        user_env.remove("GEMINI_API_KEY");
                        user_env.remove("GOOGLE_API_KEY");
                        suppress_legacy_api_key = true;
                    } else if effective_auth_method.eq_ignore_ascii_case("gemini-api-key") {
                        user_env.remove("GOOGLE_API_KEY");
                    } else if effective_auth_method.eq_ignore_ascii_case("agent-platform") {
                        user_env.remove("GEMINI_API_KEY");
                        suppress_legacy_api_key = true;
                    }
                    env.extend(user_env);

                    let token_path = effective_dir
                        .join(ANTIGRAVITY_APP_DATA_DIR)
                        .join(ANTIGRAVITY_OAUTH_TOKEN_FILE);
                    let settings_path = effective_dir
                        .join(ANTIGRAVITY_APP_DATA_DIR)
                        .join("settings.json");
                    auth_files_for_fp.push(token_path.clone());
                    auth_files_for_fp.push(settings_path);

                    let has_token = is_non_empty_file(&token_path);
                    let oauth_email = has_token
                        .then(|| read_antigravity_oauth_email(&token_path))
                        .flatten();
                    match effective_auth_method {
                        "gemini-api-key" => {
                            let has_key = env
                                .get("GEMINI_API_KEY")
                                .is_some_and(|v| !v.trim().is_empty())
                                || input.legacy_api_key.is_some_and(|v| !v.trim().is_empty());
                            InstanceAuthInspection {
                                auth_state: if has_key {
                                    AgentAuthState::Configured
                                } else {
                                    AgentAuthState::Unauthenticated
                                },
                                auth_summary: Some(if has_key {
                                    "Gemini API Key（独立目录）".to_owned()
                                } else {
                                    "未配置 GEMINI_API_KEY".to_owned()
                                }),
                                can_sign_in: false,
                                can_sign_out: false,
                            }
                        }
                        "agent-platform" => {
                            let has_creds = env
                                .get("GOOGLE_API_KEY")
                                .is_some_and(|v| !v.trim().is_empty())
                                || input.gcp_project.is_some_and(|s| !s.trim().is_empty());
                            InstanceAuthInspection {
                                auth_state: if has_creds {
                                    AgentAuthState::Configured
                                } else {
                                    AgentAuthState::Unauthenticated
                                },
                                auth_summary: Some(if has_creds {
                                    match input.gcp_project.filter(|s| !s.trim().is_empty()) {
                                        Some(proj) => format!("Agent Platform · {proj}"),
                                        None => "Agent Platform（独立目录）".to_owned(),
                                    }
                                } else {
                                    "未配置 Agent Platform 凭据".to_owned()
                                }),
                                can_sign_in: false,
                                can_sign_out: false,
                            }
                        }
                        "oauth-business" => {
                            let has_proj = input.gcp_project.is_some_and(|s| !s.trim().is_empty());
                            InstanceAuthInspection {
                                auth_state: if has_token {
                                    AgentAuthState::Authenticated
                                } else {
                                    AgentAuthState::Unauthenticated
                                },
                                auth_summary: Some(if has_token {
                                    match (
                                        input.gcp_project.filter(|s| !s.trim().is_empty()),
                                        oauth_email.as_deref(),
                                    ) {
                                        (Some(proj), Some(email)) => {
                                            format!("Google 企业账号 · {proj} · {email}")
                                        }
                                        (Some(proj), None) => format!("Google 企业账号 · {proj}"),
                                        (None, Some(email)) => {
                                            format!("Google 企业账号 · {email}")
                                        }
                                        (None, None) => "Google 企业账号（独立目录）".to_owned(),
                                    }
                                } else if has_proj {
                                    "Vertex / 企业配置（待登录）".to_owned()
                                } else {
                                    "未登录 · 请配置企业项目并登录".to_owned()
                                }),
                                can_sign_in: true,
                                can_sign_out: has_token,
                            }
                        }
                        _ => InstanceAuthInspection {
                            auth_state: if has_token {
                                AgentAuthState::Authenticated
                            } else {
                                AgentAuthState::Unauthenticated
                            },
                            auth_summary: Some(if has_token {
                                oauth_email.map_or_else(
                                    || "Google 账号（独立目录）".to_owned(),
                                    |email| format!("已登录 · {email}"),
                                )
                            } else {
                                "未登录 · 请点击使用 Google 登录".to_owned()
                            }),
                            can_sign_in: true,
                            can_sign_out: has_token,
                        },
                    }
                } else {
                    // Default un-isolated Antigravity: plain `agy acp`, native OS login.
                    env.extend(user_env);
                    let native_has_token = inspect_native_antigravity_token_exists(
                        self.inner.scan_roots.gemini_native_dir.as_deref(),
                    );
                    let native_email = inspect_native_antigravity_oauth_email(
                        self.inner.scan_roots.gemini_native_dir.as_deref(),
                    );
                    if let Some(native_dir) = self.inner.scan_roots.gemini_native_dir.as_deref() {
                        auth_files_for_fp.push(
                            native_dir
                                .join(ANTIGRAVITY_APP_DATA_DIR)
                                .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
                        );
                        auth_files_for_fp.push(
                            native_dir
                                .join("antigravity-cli")
                                .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
                        );
                    }
                    InstanceAuthInspection {
                        auth_state: if native_has_token {
                            AgentAuthState::Authenticated
                        } else {
                            AgentAuthState::Unknown
                        },
                        auth_summary: Some(native_email.map_or_else(
                            || "沿用本机 agy 登录".to_owned(),
                            |email| format!("已登录 · {email}"),
                        )),
                        can_sign_in: true,
                        can_sign_out: false,
                    }
                }
            }
            InstanceProviderKind::Claude => {
                if let Some(dir) = input.config_dir {
                    prepare_claude_isolated_home(
                        dir,
                        self.inner.scan_roots.claude_native_dir.as_deref(),
                    )?;
                    env.insert(
                        "CLAUDE_CONFIG_DIR".to_owned(),
                        dir.to_string_lossy().into_owned(),
                    );
                    auth_files_for_fp.push(dir.join(".credentials.json"));
                    auth_files_for_fp.push(dir.join(".claude.json"));
                } else if let Some(native) = self.inner.scan_roots.claude_native_dir.as_deref() {
                    auth_files_for_fp.push(native.join(".credentials.json"));
                }

                env.extend(user_env);

                if let Some(window) = input
                    .extra
                    .get("autoCompactWindow")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    && pigcode_protocol::domain::CLAUDE_COMPACT_RANGE.contains(&window)
                {
                    env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), window.to_string());
                }

                // Claude API Gateway guard: when `ANTHROPIC_AUTH_TOKEN` + `ANTHROPIC_BASE_URL` are
                // configured and `ANTHROPIC_API_KEY` is not set, inject `ANTHROPIC_API_KEY=""` so
                // Claude CLI never falls back to official Anthropic credentials.
                let has_auth_token = env
                    .get("ANTHROPIC_AUTH_TOKEN")
                    .is_some_and(|v| !v.trim().is_empty());
                let has_base_url = env
                    .get("ANTHROPIC_BASE_URL")
                    .is_some_and(|v| !v.trim().is_empty());
                let has_explicit_api_key = env
                    .get("ANTHROPIC_API_KEY")
                    .is_some_and(|v| !v.trim().is_empty())
                    || input.legacy_api_key.is_some_and(|v| !v.trim().is_empty());
                if has_auth_token
                    && has_base_url
                    && !env.contains_key("ANTHROPIC_API_KEY")
                    && input.legacy_api_key.is_none()
                {
                    env.insert("ANTHROPIC_API_KEY".to_owned(), String::new());
                }

                if has_explicit_api_key || has_auth_token {
                    let summary = env
                        .get("ANTHROPIC_BASE_URL")
                        .and_then(|u| Url::parse(u.trim()).ok())
                        .and_then(|u| u.host_str().map(ToOwned::to_owned))
                        .map_or_else(
                            || "API 密钥".to_owned(),
                            |host| format!("API 中转 · {host}"),
                        );
                    InstanceAuthInspection {
                        auth_state: AgentAuthState::Configured,
                        auth_summary: Some(summary),
                        can_sign_in: false,
                        can_sign_out: false,
                    }
                } else if let Some(dir) = input.config_dir {
                    let has_creds = is_non_empty_file(&dir.join(".credentials.json"));
                    InstanceAuthInspection {
                        auth_state: if has_creds {
                            AgentAuthState::Authenticated
                        } else {
                            AgentAuthState::Unauthenticated
                        },
                        auth_summary: Some(if has_creds {
                            "Claude 账号（独立目录）".to_owned()
                        } else {
                            "未登录 · 请点击登录 Claude".to_owned()
                        }),
                        can_sign_in: true,
                        can_sign_out: has_creds,
                    }
                } else {
                    InstanceAuthInspection {
                        auth_state: AgentAuthState::Unknown,
                        auth_summary: Some("沿用本机 Claude 登录".to_owned()),
                        can_sign_in: true,
                        can_sign_out: false,
                    }
                }
            }
            InstanceProviderKind::Codex => {
                let is_isolated = input.shadow_home.is_some() || input.config_dir.is_some();
                if is_isolated {
                    env_remove.extend(
                        ["OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_BASE_URL"].map(str::to_owned),
                    );
                }
                let effective_codex_home = if let Some(shadow) = input.shadow_home {
                    let source =
                        input
                            .config_dir
                            .or(self.inner.scan_roots.codex_native_dir.as_deref());
                    prepare_codex_isolated_home(shadow, source)?;
                    env.insert(
                        "CODEX_HOME".to_owned(),
                        shadow.to_string_lossy().into_owned(),
                    );
                    Some(shadow.to_path_buf())
                } else if let Some(dir) = input.config_dir {
                    ensure_private_dir(dir)?;
                    env.insert("CODEX_HOME".to_owned(), dir.to_string_lossy().into_owned());
                    Some(dir.to_path_buf())
                } else {
                    self.inner.scan_roots.codex_native_dir.clone()
                };

                if let Some(ref home) = effective_codex_home {
                    auth_files_for_fp.push(home.join("auth.json"));
                }

                env.extend(user_env);

                let has_api_key = env
                    .get("OPENAI_API_KEY")
                    .is_some_and(|v| !v.trim().is_empty())
                    || input.legacy_api_key.is_some_and(|v| !v.trim().is_empty());
                if has_api_key {
                    let summary = env
                        .get("OPENAI_BASE_URL")
                        .and_then(|u| Url::parse(u.trim()).ok())
                        .and_then(|u| u.host_str().map(ToOwned::to_owned))
                        .map_or_else(
                            || "OpenAI API Key".to_owned(),
                            |host| format!("API 中转 · {host}"),
                        );
                    InstanceAuthInspection {
                        auth_state: AgentAuthState::Configured,
                        auth_summary: Some(summary),
                        can_sign_in: false,
                        can_sign_out: false,
                    }
                } else if let Some(info) = effective_codex_home
                    .as_deref()
                    .and_then(inspect_codex_auth_json_readonly)
                {
                    let summary = format_identity_summary(
                        info.plan.as_deref(),
                        info.email.as_deref(),
                        if is_isolated {
                            "Codex 账号（独立目录）"
                        } else {
                            "已登录"
                        },
                    );
                    InstanceAuthInspection {
                        auth_state: AgentAuthState::Authenticated,
                        auth_summary: Some(summary),
                        can_sign_in: true,
                        can_sign_out: is_isolated,
                    }
                } else {
                    InstanceAuthInspection {
                        auth_state: AgentAuthState::Unauthenticated,
                        auth_summary: Some(if is_isolated {
                            "未登录 · 请点击登录 Codex".to_owned()
                        } else {
                            "未登录".to_owned()
                        }),
                        can_sign_in: true,
                        can_sign_out: false,
                    }
                }
            }
            InstanceProviderKind::OpenCode
                if input
                    .extra
                    .get("serverUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|url| !url.trim().is_empty()) =>
            {
                env.extend(user_env);
                InstanceAuthInspection {
                    auth_state: AgentAuthState::Unknown,
                    auth_summary: Some("外部 OpenCode 服务".into()),
                    can_sign_in: false,
                    can_sign_out: false,
                }
            }
            InstanceProviderKind::OpenCode => {
                if let Some(dir) = input.config_dir {
                    ensure_private_dir(dir)?;
                    env.insert(
                        "OPENCODE_CONFIG_DIR".to_owned(),
                        dir.to_string_lossy().into_owned(),
                    );
                }
                env.extend(user_env);
                let has_secrets = !input.secret_env.is_empty()
                    || input.legacy_api_key.is_some_and(|v| !v.trim().is_empty());
                let auth_json_path =
                    input
                        .config_dir
                        .map(|dir| dir.join("auth.json"))
                        .or_else(|| {
                            self.inner
                                .scan_roots
                                .opencode_data_dir
                                .as_ref()
                                .map(|dir| dir.join("auth.json"))
                        });
                if let Some(ref path) = auth_json_path {
                    auth_files_for_fp.push(path.clone());
                }
                let configured_providers = auth_json_path
                    .as_deref()
                    .map(read_opencode_auth_providers)
                    .unwrap_or_default();
                let provider_summary = format_opencode_providers_summary(&configured_providers);
                InstanceAuthInspection {
                    auth_state: if has_secrets
                        || input.config_dir.is_some()
                        || provider_summary.is_some()
                    {
                        AgentAuthState::Configured
                    } else {
                        AgentAuthState::Unknown
                    },
                    auth_summary: Some(if input.config_dir.is_some() {
                        provider_summary.map_or_else(
                            || "独立配置目录".to_owned(),
                            |s| format!("独立目录 · {s}"),
                        )
                    } else if let Some(summary) = provider_summary {
                        format!("已配置 · {summary}")
                    } else if has_secrets {
                        "已配置凭据".to_owned()
                    } else {
                        "沿用本机 OpenCode 配置".to_owned()
                    }),
                    can_sign_in: false,
                    can_sign_out: false,
                }
            }
            InstanceProviderKind::GrokBuild => {
                let dir = self.allocate_instance_dir(provider, input.instance_id);
                ensure_private_dir(&dir)?;
                let file = dir.join(".cursor/sdk/auth.json");
                auth_files_for_fp.push(file.clone());
                env_remove.push("CURSOR_API_KEY".into());
                env.extend(user_env);
                let api_key = env
                    .get("CURSOR_API_KEY")
                    .is_some_and(|v| !v.trim().is_empty());
                let signed = is_non_empty_file(&file);
                InstanceAuthInspection {
                    auth_state: if api_key {
                        AgentAuthState::Configured
                    } else if signed {
                        AgentAuthState::Authenticated
                    } else {
                        AgentAuthState::Unauthenticated
                    },
                    auth_summary: Some(
                        if api_key {
                            "Grok Build · 实例密钥"
                        } else if signed {
                            "Grok Build · 独立登录"
                        } else {
                            "尚未登录 Grok Build"
                        }
                        .into(),
                    ),
                    can_sign_in: !api_key,
                    can_sign_out: !api_key && signed,
                }
            }
            InstanceProviderKind::Other => {
                env.extend(user_env);
                if input.agent_id == "pi" {
                    let dir = input
                        .config_dir
                        .map(Path::to_path_buf)
                        .or_else(|| env.get("PI_CODING_AGENT_DIR").map(PathBuf::from))
                        .or_else(|| {
                            std::env::var_os("PI_CODING_AGENT_DIR")
                                .filter(|s| !s.is_empty())
                                .map(PathBuf::from)
                        })
                        .or_else(|| home_dir().map(|home| home.join(".pi/agent")));
                    if let Some(dir) = dir {
                        auth_files_for_fp.push(dir.join("auth.json"));
                        auth_files_for_fp.push(dir.join("models.json"));
                    }
                }
                if input.agent_id == "pi"
                    && let Some(dir) = input.config_dir
                {
                    ensure_private_dir(dir)?;
                    env.insert(
                        "PI_CODING_AGENT_DIR".into(),
                        dir.to_string_lossy().into_owned(),
                    );
                }
                let has_secrets = !input.secret_env.is_empty()
                    || input.legacy_api_key.is_some_and(|v| !v.trim().is_empty());
                InstanceAuthInspection {
                    auth_state: if has_secrets {
                        AgentAuthState::Configured
                    } else {
                        AgentAuthState::Unknown
                    },
                    auth_summary: has_secrets.then(|| "已配置凭据".to_owned()),
                    can_sign_in: false,
                    can_sign_out: false,
                }
            }
        };

        let effective_legacy_api_key = if suppress_legacy_api_key {
            None
        } else {
            input.legacy_api_key
        };
        let auth_fingerprint = compute_instance_launch_fingerprint(
            provider,
            input.config_dir,
            input.shadow_home,
            auth_method_id.as_deref(),
            input.gcp_project,
            input.gcp_location,
            &env,
            &env_remove,
            effective_legacy_api_key,
            &auth_files_for_fp,
        );

        Ok(ResolvedInstanceLaunchAuth {
            provider,
            env,
            env_remove,
            launch_args,
            suppress_legacy_api_key,
            auth_fingerprint,
            inspection,
        })
    }

    /// Refines an instance's [`InstanceAuthInspection`] using live Claude detection output
    /// (`claude auth status`) or discovered model availability for un-isolated Antigravity.
    #[must_use]
    pub fn refine_inspection_with_probe(
        &self,
        provider: InstanceProviderKind,
        base: InstanceAuthInspection,
        is_isolated: bool,
        claude_auth: Option<&AgentAuthStatus>,
        models_discovered: bool,
    ) -> InstanceAuthInspection {
        match provider {
            InstanceProviderKind::Claude => {
                if base.auth_state == AgentAuthState::Configured {
                    return base;
                }
                if let Some(auth) = claude_auth {
                    if auth.logged_in {
                        let helper_gateway_host = if !is_isolated
                            && auth.email.is_none()
                            && auth.subscription_type.is_none()
                            && auth.auth_method.as_deref() == Some("api_key_helper")
                        {
                            self.inner
                                .scan_roots
                                .claude_native_dir
                                .as_deref()
                                .and_then(read_claude_settings_base_url_host)
                        } else {
                            None
                        };
                        let summary = if let Some(host) = helper_gateway_host {
                            format!("已登录 · API 中转 · {host}")
                        } else {
                            let plan = auth
                                .subscription_type
                                .as_deref()
                                .or(auth.auth_method.as_deref());
                            format_identity_summary(
                                plan,
                                auth.email.as_deref(),
                                if is_isolated {
                                    "Claude 账号（独立目录）"
                                } else {
                                    "已登录"
                                },
                            )
                        };
                        return InstanceAuthInspection {
                            auth_state: AgentAuthState::Authenticated,
                            auth_summary: Some(summary),
                            can_sign_in: true,
                            can_sign_out: is_isolated,
                        };
                    }
                    return InstanceAuthInspection {
                        auth_state: AgentAuthState::Unauthenticated,
                        auth_summary: Some(if is_isolated {
                            "未登录 · 请点击登录 Claude".to_owned()
                        } else {
                            "未登录".to_owned()
                        }),
                        can_sign_in: true,
                        can_sign_out: false,
                    };
                }
                base
            }
            InstanceProviderKind::Codex => {
                let auth_state = cli_account_state(Some(base.auth_state), claude_auth)
                    .unwrap_or(base.auth_state);
                let auth_summary = match auth_state {
                    AgentAuthState::Authenticated if auth_state != base.auth_state => {
                        Some("已登录".to_owned())
                    }
                    AgentAuthState::Unauthenticated if auth_state != base.auth_state => {
                        Some("未登录".to_owned())
                    }
                    _ => base.auth_summary,
                };
                InstanceAuthInspection {
                    auth_state,
                    auth_summary,
                    ..base
                }
            }
            InstanceProviderKind::Antigravity => {
                if !is_isolated && base.auth_state == AgentAuthState::Unknown && models_discovered {
                    return InstanceAuthInspection {
                        auth_state: AgentAuthState::Authenticated,
                        ..base
                    };
                }
                base
            }
            InstanceProviderKind::GrokBuild if base.auth_state != AgentAuthState::Configured => {
                if let Some(status) = claude_auth
                    && !status.logged_in
                {
                    return InstanceAuthInspection {
                        auth_state: AgentAuthState::Unauthenticated,
                        auth_summary: Some("请登录 Grok Build".into()),
                        can_sign_in: true,
                        can_sign_out: false,
                    };
                }
                base
            }
            InstanceProviderKind::Other if claude_auth.is_some() => {
                let auth_state = cli_account_state(Some(base.auth_state), claude_auth)
                    .unwrap_or(base.auth_state);
                InstanceAuthInspection {
                    auth_state,
                    auth_summary: Some(
                        match auth_state {
                            AgentAuthState::Authenticated => "已登录主机 CLI",
                            AgentAuthState::Configured => "已配置凭据",
                            _ => "尚未登录主机 CLI",
                        }
                        .to_owned(),
                    ),
                    ..base
                }
            }
            _ => base,
        }
    }

    /// Starts an asynchronous per-instance interactive CLI login (`agent.authStart`).
    pub async fn start_auth(
        &self,
        target: InstanceAuthStartTarget,
        on_changed: Option<InstanceAuthChangedCallback>,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        // Cancel any previous in-flight login for the same instance first.
        self.cancel_all_for_instance(&target.instance_id).await;

        match target.provider {
            InstanceProviderKind::Antigravity => {
                self.start_antigravity_auth(target, on_changed).await
            }
            InstanceProviderKind::Claude => self.start_claude_auth(target, on_changed).await,
            InstanceProviderKind::Codex => self.start_codex_auth(target, on_changed).await,
            InstanceProviderKind::GrokBuild => {
                let cfg = AgentLaunchConfig {
                    instance_id: Some(target.instance_id.clone()),
                    profile_dir: Some(self.inner.profile_dir.clone()),
                    effective_path: self.inner.effective_path.clone(),
                    binary_path: target.binary_path.clone(),
                    ..Default::default()
                };
                let (node, args) = crate::agents::grok::login(&cfg)
                    .map_err(|e| InstanceAuthError::CliUnavailable(e.to_string()))?;
                self.start_browser_oauth_flow(target, node, vec![args], on_changed)
                    .await
            }
            InstanceProviderKind::OpenCode | InstanceProviderKind::Other => {
                Err(InstanceAuthError::InvalidParams(format!(
                    "instance `{}` does not support interactive in-app sign-in",
                    target.instance_id
                )))
            }
        }
    }

    /// Returns the latest status of an active or recently finished per-instance login session.
    pub fn auth_status(
        &self,
        login_session_id: &str,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        let trimmed = login_session_id.trim();
        if trimmed.is_empty() {
            return Err(InstanceAuthError::InvalidParams(
                "loginSessionId must not be empty".to_owned(),
            ));
        }
        let handle = {
            let guard = self
                .inner
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(trimmed).cloned()
        }
        .ok_or_else(|| InstanceAuthError::NotFound(trimmed.to_owned()))?;

        let snapshot = handle
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(snapshot)
    }

    /// Submits an OAuth authorization code or callback URL to a pending login session (`agent.authRespond`).
    pub async fn respond_auth(
        &self,
        login_session_id: &str,
        raw_code: &str,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        let trimmed = login_session_id.trim();
        if trimmed.is_empty() {
            return Err(InstanceAuthError::InvalidParams(
                "loginSessionId must not be empty".to_owned(),
            ));
        }
        let handle = {
            let guard = self
                .inner
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(trimmed).cloned()
        }
        .ok_or_else(|| InstanceAuthError::NotFound(trimmed.to_owned()))?;

        let (phase, expected_state) = {
            let st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let exp = handle
                .expected_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            (st.phase, exp)
        };
        if !matches!(
            phase,
            AgentAuthPhase::AwaitingCode | AgentAuthPhase::Starting
        ) {
            return Err(InstanceAuthError::InvalidParams(format!(
                "login session `{trimmed}` is not awaiting an authorization code (phase: {phase:?})"
            )));
        }

        let validated = validate_antigravity_login_response(raw_code, expected_state.as_deref())?;

        let mut stdin = {
            let mut guard = handle.stdin.lock().await;
            guard.take()
        }
        .ok_or_else(|| {
            InstanceAuthError::InvalidParams(format!(
                "login session `{trimmed}` does not accept interactive code input"
            ))
        })?;

        {
            let mut st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.phase = AgentAuthPhase::Verifying;
            st.message = Some("正在校验授权码…".to_owned());
        }
        handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));

        let payload = format!("{validated}\n");
        if let Err(err) = stdin.write_all(payload.as_bytes()).await {
            return Err(InstanceAuthError::InvalidParams(format!(
                "failed to deliver authorization code to login process: {err}"
            )));
        }
        let _flush = stdin.flush().await;
        drop(stdin);

        let mut done_rx = handle.done_tx.subscribe();
        let _waited = tokio::time::timeout(AUTH_RESPOND_WAIT, async {
            while !*done_rx.borrow() {
                if done_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        let snapshot = handle
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(snapshot)
    }

    /// Cancels an active per-instance login session and terminates its subprocess tree (`agent.authCancel`).
    pub async fn cancel_auth(
        &self,
        login_session_id: &str,
    ) -> Result<AgentAuthCancelResult, InstanceAuthError> {
        let trimmed = login_session_id.trim().to_owned();
        if trimmed.is_empty() {
            return Err(InstanceAuthError::InvalidParams(
                "loginSessionId must not be empty".to_owned(),
            ));
        }
        let handle = {
            let guard = self
                .inner
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(&trimmed).cloned()
        };
        let Some(handle) = handle else {
            return Ok(AgentAuthCancelResult {
                login_session_id: trimmed,
                cancelled: false,
            });
        };

        let _sent = handle.cancel_tx.send(true);
        {
            let mut stdin_guard = handle.stdin.lock().await;
            stdin_guard.take();
        }
        let tracked = handle
            .tracked_process
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(rec) = tracked {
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

        let mut done_rx = handle.done_tx.subscribe();
        let _waited = tokio::time::timeout(Duration::from_secs(3), async {
            while !*done_rx.borrow() {
                if done_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        let cancelled = {
            let _term_guard = handle
                .terminal_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.phase == AgentAuthPhase::Succeeded {
                false
            } else {
                st.phase = AgentAuthPhase::Cancelled;
                st.message = Some("已取消登录".to_owned());
                true
            }
        };

        Ok(AgentAuthCancelResult {
            login_session_id: trimmed,
            cancelled,
        })
    }

    pub(crate) fn has_pending_login(&self, instance_id: &str) -> bool {
        self.inner
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .any(|handle| {
                let status = handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                status.instance_id == instance_id
                    && !matches!(
                        status.phase,
                        AgentAuthPhase::Succeeded
                            | AgentAuthPhase::Failed
                            | AgentAuthPhase::Cancelled
                    )
            })
    }

    /// Cancels all active login sessions targeting `instance_id` (e.g. before delete or logout).
    pub async fn cancel_all_for_instance(&self, instance_id: &str) {
        let matching_ids: Vec<String> = {
            let guard = self
                .inner
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter_map(|(sid, handle)| {
                    let st = handle
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (st.instance_id == instance_id
                        && !matches!(
                            st.phase,
                            AgentAuthPhase::Succeeded
                                | AgentAuthPhase::Failed
                                | AgentAuthPhase::Cancelled
                        ))
                    .then(|| sid.clone())
                })
                .collect()
        };
        for sid in matching_ids {
            let _cancelled = self.cancel_auth(&sid).await;
        }
    }

    /// Logs out a single isolated Agent instance by removing its instance-local auth credential files
    /// (`agent.authLogout`). Never deletes un-isolated global native `~/.claude` / `~/.codex` /
    /// `~/.gemini` credentials.
    pub async fn logout_instance(
        &self,
        target: &InstanceLogoutTarget,
    ) -> Result<AgentAuthLogoutResult, InstanceAuthError> {
        self.cancel_all_for_instance(&target.instance_id).await;

        match target.provider {
            InstanceProviderKind::Antigravity => {
                let Some(dir) = target.config_dir.as_deref() else {
                    return Err(InstanceAuthError::InvalidParams(
                        "default un-isolated Antigravity instance uses native OS login and cannot be logged out here"
                            .to_owned(),
                    ));
                };
                let mut removed_any = false;
                for rel in [
                    Path::new(ANTIGRAVITY_APP_DATA_DIR).join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
                    Path::new(ANTIGRAVITY_APP_DATA_DIR).join(ANTIGRAVITY_ACP_TOKEN_FILE),
                    Path::new("antigravity-cli").join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
                ] {
                    let path = dir.join(rel);
                    if remove_non_symlink_file(&path)? {
                        removed_any = true;
                    }
                }
                Ok(AgentAuthLogoutResult {
                    instance_id: target.instance_id.clone(),
                    logged_out: removed_any,
                    auth_state: AgentAuthState::Unauthenticated,
                    auth_summary: Some("未登录 · 请点击使用 Google 登录".to_owned()),
                })
            }
            InstanceProviderKind::Claude => {
                let Some(dir) = target.config_dir.as_deref() else {
                    return Err(InstanceAuthError::InvalidParams(
                        "default un-isolated Claude instance uses native `~/.claude` and cannot be logged out here"
                            .to_owned(),
                    ));
                };
                let mut removed_any = false;
                for file in [".credentials.json", ".claude.json"] {
                    if remove_non_symlink_file(&dir.join(file))? {
                        removed_any = true;
                    }
                }
                Ok(AgentAuthLogoutResult {
                    instance_id: target.instance_id.clone(),
                    logged_out: removed_any,
                    auth_state: AgentAuthState::Unauthenticated,
                    auth_summary: Some("未登录 · 请点击登录 Claude".to_owned()),
                })
            }
            InstanceProviderKind::Codex => {
                let Some(home) = target
                    .shadow_home
                    .as_deref()
                    .or(target.config_dir.as_deref())
                else {
                    return Err(InstanceAuthError::InvalidParams(
                        "default un-isolated Codex instance uses native `~/.codex` and cannot be logged out here"
                            .to_owned(),
                    ));
                };
                let mut removed_any = false;
                for file in CODEX_PRIVATE_FILES {
                    if remove_non_symlink_file(&home.join(file))? {
                        removed_any = true;
                    }
                }
                Ok(AgentAuthLogoutResult {
                    instance_id: target.instance_id.clone(),
                    logged_out: removed_any,
                    auth_state: AgentAuthState::Unauthenticated,
                    auth_summary: Some("未登录 · 请点击登录 Codex".to_owned()),
                })
            }
            InstanceProviderKind::GrokBuild => {
                let dir = self.allocate_instance_dir(target.provider, &target.instance_id);
                let removed = remove_non_symlink_file(&dir.join(".cursor/sdk/auth.json"))?;
                Ok(AgentAuthLogoutResult {
                    instance_id: target.instance_id.clone(),
                    logged_out: removed,
                    auth_state: AgentAuthState::Unauthenticated,
                    auth_summary: Some("已退出此实例的 Grok Build 账号".into()),
                })
            }
            InstanceProviderKind::OpenCode | InstanceProviderKind::Other => {
                Err(InstanceAuthError::InvalidParams(format!(
                    "instance `{}` does not support per-instance sign-out",
                    target.instance_id
                )))
            }
        }
    }

    async fn start_antigravity_auth(
        &self,
        target: InstanceAuthStartTarget,
        on_changed: Option<InstanceAuthChangedCallback>,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        let Some(config_dir) = target.config_dir.clone() else {
            return Err(InstanceAuthError::InvalidParams(
                "Antigravity isolated sign-in requires a configured or allocated configDir"
                    .to_owned(),
            ));
        };
        let auth_method = target
            .auth_method_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("oauth-personal");
        if matches!(auth_method, "gemini-api-key" | "agent-platform") {
            return Err(InstanceAuthError::InvalidParams(format!(
                "Antigravity auth method `{auth_method}` uses API/GCP credentials rather than interactive Google OAuth sign-in"
            )));
        }

        let cli_binary = self.resolve_agy_binary(target.binary_path.as_deref())?;
        prepare_antigravity_isolated_profile(
            &config_dir,
            auth_method,
            target.gcp_project.as_deref(),
            target.gcp_location.as_deref(),
            self.inner.scan_roots.gemini_native_dir.as_deref(),
        )?;

        let login_session_id = format!("auth-{}", Uuid::new_v4().simple());
        let initial_status = AgentAuthStatusResult {
            login_session_id: login_session_id.clone(),
            instance_id: target.instance_id.clone(),
            phase: AgentAuthPhase::Starting,
            auth_url: None,
            user_code: None,
            message: Some("正在启动 Antigravity 隔离登录…".to_owned()),
            auth_state: Some(AgentAuthState::Unauthenticated),
            auth_summary: None,
        };

        let raw_args = vec![
            OsString::from("acp"),
            OsString::from("--gemini-dir"),
            config_dir.as_os_str().to_os_string(),
            OsString::from("--app-data-dir"),
            OsString::from(ANTIGRAVITY_APP_DATA_DIR),
            OsString::from("--login"),
        ];
        let resolved = resolve_windows_shim_command(&cli_binary, &raw_args);

        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if let Some(path) = self.inner.effective_path.as_ref().filter(|p| !p.is_empty()) {
            cmd.env("PATH", path);
        }
        cmd.env_remove("DISPLAY");
        cmd.env_remove("WAYLAND_DISPLAY");
        for key in ANTIGRAVITY_STRIP_ENV_VARS {
            cmd.env_remove(key);
        }
        cmd.env("GEMINI_HOME", &config_dir);
        cmd.env("SSH_CONNECTION", ANTIGRAVITY_SSH_CONNECTION_TRICK);
        cmd.env("AGY_ACP_FORCE_FILE_STORAGE", "1");
        cmd.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
        cmd.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        configure_isolated_command(&mut cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            InstanceAuthError::CliUnavailable(format!("启动 Antigravity 登录进程失败: {err}"))
        })?;

        let tracked = child.id().and_then(|pid| {
            capture_process_record(
                pid,
                Some(cli_binary.to_string_lossy().into_owned()),
                Some(format!("instance-auth-{}", target.instance_id)),
                None,
                None,
            )
        });
        if let Some(ref rec) = tracked {
            let _reg = self.inner.process_tree.register_process(rec.clone());
        }

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (done_tx, _done_rx) = watch::channel(false);
        let (update_tx, mut update_rx) = watch::channel(0u64);

        let handle = Arc::new(ActiveAuthSession {
            status: Mutex::new(initial_status),
            expected_state: Mutex::new(None),
            stdin: tokio::sync::Mutex::new(stdin),
            cancel_tx,
            tracked_process: Mutex::new(tracked.clone()),
            done_tx,
            update_tx,
            terminal_lock: Mutex::new(()),
        });

        self.register_session(&login_session_id, Arc::clone(&handle));

        let manager = self.clone();
        let task_handle = Arc::clone(&handle);
        let instance_id = target.instance_id.clone();
        tokio::spawn(async move {
            let h_out = Arc::clone(&task_handle);
            let h_err = Arc::clone(&task_handle);
            let out_task = tokio::spawn(async move {
                if let Some(pipe) = stdout {
                    consume_antigravity_login_stream(pipe, h_out).await
                } else {
                    Vec::new()
                }
            });
            let err_task = tokio::spawn(async move {
                if let Some(pipe) = stderr {
                    consume_antigravity_login_stream(pipe, h_err).await
                } else {
                    Vec::new()
                }
            });

            let timeout_fut = tokio::time::sleep(OAUTH_LOGIN_TIMEOUT);
            tokio::pin!(timeout_fut);

            let exit_outcome = tokio::select! {
                res = child.wait() => {
                    match res {
                        Ok(status) if status.success() => OAuthAttemptOutcome::Succeeded,
                        Ok(status) => {
                            let code = status.code().map_or_else(|| "signal".to_owned(), |c| c.to_string());
                            OAuthAttemptOutcome::Failed {
                                reason: format!("Antigravity 登录进程退出（code={code}）"),
                                had_url: true,
                            }
                        }
                        Err(err) => OAuthAttemptOutcome::Failed {
                            reason: format!("等待 Antigravity 登录进程失败: {err}"),
                            had_url: false,
                        },
                    }
                }
                _ = cancel_rx.changed() => {
                    if let Some(ref rec) = tracked {
                        let _term = terminate_process_tree(
                            rec.pid,
                            rec.start_time_secs,
                            rec.pgid,
                            DEFAULT_TERMINATE_GRACE,
                        )
                        .await;
                    }
                    let _kill = child.start_kill();
                    let _wait = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                    OAuthAttemptOutcome::Cancelled
                }
                () = &mut timeout_fut => {
                    if let Some(ref rec) = tracked {
                        let _term = terminate_process_tree(
                            rec.pid,
                            rec.start_time_secs,
                            rec.pgid,
                            DEFAULT_TERMINATE_GRACE,
                        )
                        .await;
                    }
                    let _kill = child.start_kill();
                    let _wait = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                    OAuthAttemptOutcome::Failed {
                        reason: "登录超时（超过 5 分钟），请重试".to_owned(),
                        had_url: true,
                    }
                }
            };

            {
                let mut stdin_guard = task_handle.stdin.lock().await;
                stdin_guard.take();
            }
            if let Some(ref rec) = tracked {
                let _unreg = manager
                    .inner
                    .process_tree
                    .unregister_process(rec.pid, rec.start_time_secs);
                *task_handle
                    .tracked_process
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }

            let err_tail = err_task.await.unwrap_or_default();
            let out_tail = out_task.await.unwrap_or_default();

            let notify_changed = {
                let _term_guard = task_handle
                    .terminal_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut st = task_handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                if *cancel_rx.borrow() || st.phase == AgentAuthPhase::Cancelled {
                    st.phase = AgentAuthPhase::Cancelled;
                    st.message = Some("已取消登录".to_owned());
                    false
                } else {
                    match exit_outcome {
                        OAuthAttemptOutcome::Succeeded => {
                            if inspect_antigravity_token_exists(&config_dir) {
                                let email = read_antigravity_oauth_email(
                                    &config_dir
                                        .join(ANTIGRAVITY_APP_DATA_DIR)
                                        .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
                                );
                                st.phase = AgentAuthPhase::Succeeded;
                                st.auth_state = Some(AgentAuthState::Authenticated);
                                st.auth_summary = Some(email.map_or_else(
                                    || "Google 账号（独立目录）".to_owned(),
                                    |e| format!("已登录 · {e}"),
                                ));
                                st.message = Some("Google 账号登录成功".to_owned());
                                true
                            } else {
                                st.phase = AgentAuthPhase::Failed;
                                st.auth_state = Some(AgentAuthState::Unauthenticated);
                                st.message = Some(
                                    "Antigravity 登录进程已退出，但隔离目录中未生成有效 token 文件"
                                        .to_owned(),
                                );
                                false
                            }
                        }
                        OAuthAttemptOutcome::Cancelled => {
                            st.phase = AgentAuthPhase::Cancelled;
                            st.message = Some("已取消登录".to_owned());
                            false
                        }
                        OAuthAttemptOutcome::Failed { reason, .. } => {
                            let extra = err_tail
                                .last()
                                .or_else(|| out_tail.last())
                                .map(|s| s.trim())
                                .filter(|s| !s.is_empty());
                            st.phase = AgentAuthPhase::Failed;
                            st.auth_state = Some(AgentAuthState::Unauthenticated);
                            st.message = Some(match extra {
                                Some(line) if line.to_ascii_lowercase().contains("invalid_grant") => {
                                    "Google 授权码无效或已使用，请点击「重试」重新打开新的登录链接并粘贴最新授权码"
                                        .to_owned()
                                }
                                Some(line) => format!("{reason}: {line}"),
                                None => reason,
                            });
                            false
                        }
                    }
                }
            };

            if notify_changed && let Some(cb) = on_changed {
                cb(&instance_id);
            }
            let _done = task_handle.done_tx.send(true);
            task_handle
                .update_tx
                .send_modify(|n| *n = n.wrapping_add(1));
        });

        let _peek = tokio::time::timeout(ANTIGRAVITY_AUTH_START_PEEK, async {
            loop {
                {
                    let st = handle
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if st.auth_url.is_some()
                        || matches!(
                            st.phase,
                            AgentAuthPhase::AwaitingCode
                                | AgentAuthPhase::Succeeded
                                | AgentAuthPhase::Failed
                                | AgentAuthPhase::Cancelled
                        )
                    {
                        break;
                    }
                }
                if update_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        let snapshot = handle
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(snapshot)
    }

    async fn start_claude_auth(
        &self,
        target: InstanceAuthStartTarget,
        on_changed: Option<InstanceAuthChangedCallback>,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        let cli_binary = self.resolve_claude_cli(target.binary_path.as_deref())?;
        if let Some(ref dir) = target.config_dir {
            prepare_claude_isolated_home(dir, self.inner.scan_roots.claude_native_dir.as_deref())?;
        }
        self.start_browser_oauth_flow(
            target,
            cli_binary,
            vec![vec!["auth".to_owned(), "login".to_owned()]],
            on_changed,
        )
        .await
    }

    async fn start_codex_auth(
        &self,
        target: InstanceAuthStartTarget,
        on_changed: Option<InstanceAuthChangedCallback>,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        let cli_binary = if target.managed_codex {
            let expected =
                self.allocate_instance_dir(InstanceProviderKind::Codex, &target.instance_id);
            if target.config_dir.as_ref() != Some(&expected)
                || target.shadow_home.is_some()
                || expected.is_symlink()
            {
                return Err(InstanceAuthError::InvalidParams(
                    "托管 Codex 的账号目录无效".into(),
                ));
            }
            crate::agents::codex::managed::binary(self.profile_dir()).ok_or_else(|| {
                InstanceAuthError::CliUnavailable("此主机暂不支持托管 Codex".into())
            })?
        } else {
            self.resolve_codex_cli(target.binary_path.as_deref())?
        };
        if let Some(ref shadow) = target.shadow_home {
            let source = target.config_dir.as_deref().or(self
                .inner
                .scan_roots
                .codex_native_dir
                .as_deref());
            prepare_codex_isolated_home(shadow, source)?;
        } else if let Some(ref dir) = target.config_dir {
            ensure_private_dir(dir)?;
        }
        self.start_browser_oauth_flow(
            target,
            cli_binary,
            vec![
                vec!["login".to_owned()],
                vec!["login".to_owned(), "--device-auth".to_owned()],
            ],
            on_changed,
        )
        .await
    }

    async fn start_browser_oauth_flow(
        &self,
        target: InstanceAuthStartTarget,
        cli_binary: PathBuf,
        attempts: Vec<Vec<String>>,
        on_changed: Option<InstanceAuthChangedCallback>,
    ) -> Result<AgentAuthStatusResult, InstanceAuthError> {
        let login_session_id = format!("auth-{}", Uuid::new_v4().simple());
        let initial_status = AgentAuthStatusResult {
            login_session_id: login_session_id.clone(),
            instance_id: target.instance_id.clone(),
            phase: AgentAuthPhase::Starting,
            auth_url: None,
            user_code: None,
            message: Some(
                if target.managed_codex {
                    "正在准备并校验官方 Codex，首次下载可能需要几分钟…"
                } else {
                    "正在启动登录流程…"
                }
                .to_owned(),
            ),
            auth_state: Some(AgentAuthState::Unauthenticated),
            auth_summary: None,
        };

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (done_tx, _done_rx) = watch::channel(false);
        let (update_tx, mut update_rx) = watch::channel(0u64);

        let handle = Arc::new(ActiveAuthSession {
            status: Mutex::new(initial_status),
            expected_state: Mutex::new(None),
            stdin: tokio::sync::Mutex::new(None),
            cancel_tx,
            tracked_process: Mutex::new(None),
            done_tx,
            update_tx,
            terminal_lock: Mutex::new(()),
        });

        self.register_session(&login_session_id, Arc::clone(&handle));

        let manager = self.clone();
        let task_handle = Arc::clone(&handle);
        tokio::spawn(async move {
            let mut last_failure = String::new();
            let mut succeeded = false;

            if target.managed_codex {
                let preparation = tokio::select! {
                    biased;
                    _=cancel_rx.changed()=>Ok(()),
                    result=crate::agents::codex::managed::ensure_installed(manager.profile_dir())=>result,
                };
                if let Err(e) = preparation {
                    last_failure = format!("准备 Codex 失败 · {e}");
                } else if !*cancel_rx.borrow() {
                    {
                        let mut status = task_handle
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        status.message = Some("正在启动 ChatGPT 登录…".into());
                    }
                    task_handle
                        .update_tx
                        .send_modify(|n| *n = n.wrapping_add(1));
                    if let Some(cb) = on_changed.as_ref() {
                        cb(&target.instance_id);
                    }
                }
            }
            let installation_failed = !last_failure.is_empty();
            for (idx, args) in attempts.iter().enumerate() {
                if installation_failed {
                    break;
                }
                if *cancel_rx.borrow() {
                    break;
                }
                let outcome = manager
                    .run_single_browser_attempt(
                        &task_handle,
                        &target,
                        &cli_binary,
                        args,
                        &mut cancel_rx,
                    )
                    .await;
                match outcome {
                    OAuthAttemptOutcome::Succeeded => {
                        succeeded = true;
                        break;
                    }
                    OAuthAttemptOutcome::Cancelled => {
                        let mut st = task_handle
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.phase = AgentAuthPhase::Cancelled;
                        st.message = Some("已取消登录".to_owned());
                        drop(st);
                        let _done = task_handle.done_tx.send(true);
                        task_handle
                            .update_tx
                            .send_modify(|n| *n = n.wrapping_add(1));
                        return;
                    }
                    OAuthAttemptOutcome::Failed { reason, had_url } => {
                        last_failure = reason;
                        if target.provider == InstanceProviderKind::Codex
                            && idx == 0
                            && !had_url
                            && !*cancel_rx.borrow()
                        {
                            debug!(
                                instance_id = %target.instance_id,
                                reason = %last_failure,
                                "retrying Codex OAuth login with --device-auth"
                            );
                            continue;
                        }
                        break;
                    }
                }
            }

            if *cancel_rx.borrow() {
                let mut st = task_handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.phase = AgentAuthPhase::Cancelled;
                st.message = Some("已取消登录".to_owned());
                drop(st);
                let _done = task_handle.done_tx.send(true);
                task_handle
                    .update_tx
                    .send_modify(|n| *n = n.wrapping_add(1));
                return;
            }

            if !succeeded {
                let mut st = task_handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.phase = AgentAuthPhase::Failed;
                st.auth_state = Some(AgentAuthState::Unauthenticated);
                st.message = Some(if last_failure.is_empty() {
                    "登录流程失败".to_owned()
                } else {
                    last_failure
                });
                drop(st);
                let _done = task_handle.done_tx.send(true);
                task_handle
                    .update_tx
                    .send_modify(|n| *n = n.wrapping_add(1));
                return;
            }

            let verified = manager
                .verify_browser_oauth_login(&target, &cli_binary)
                .await;

            let notify_changed = {
                let _term_guard = task_handle
                    .terminal_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut st = task_handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);

                if *cancel_rx.borrow() || st.phase == AgentAuthPhase::Cancelled {
                    st.phase = AgentAuthPhase::Cancelled;
                    st.message = Some("已取消登录".to_owned());
                    false
                } else if verified.verified {
                    st.phase = AgentAuthPhase::Succeeded;
                    st.auth_state = Some(AgentAuthState::Authenticated);
                    st.auth_summary = verified.summary.clone();
                    st.message = Some("登录成功".to_owned());
                    true
                } else {
                    st.phase = AgentAuthPhase::Failed;
                    st.auth_state = Some(AgentAuthState::Unauthenticated);
                    st.message = Some(
                        verified
                            .summary
                            .unwrap_or_else(|| "CLI 已退出，但未检测到有效登录凭据".to_owned()),
                    );
                    false
                }
            };

            if notify_changed && let Some(cb) = on_changed {
                cb(&target.instance_id);
            }
            let _done = task_handle.done_tx.send(true);
            task_handle
                .update_tx
                .send_modify(|n| *n = n.wrapping_add(1));
        });

        let _peek = tokio::time::timeout(BROWSER_AUTH_START_PEEK, async {
            loop {
                {
                    let st = handle
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if st.auth_url.is_some()
                        || st.user_code.is_some()
                        || matches!(
                            st.phase,
                            AgentAuthPhase::Succeeded
                                | AgentAuthPhase::Failed
                                | AgentAuthPhase::Cancelled
                        )
                    {
                        break;
                    }
                }
                if update_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

        let snapshot = handle
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(snapshot)
    }

    async fn run_single_browser_attempt(
        &self,
        handle: &Arc<ActiveAuthSession>,
        target: &InstanceAuthStartTarget,
        cli_binary: &Path,
        args: &[String],
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> OAuthAttemptOutcome {
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let resolved = resolve_windows_shim_command(cli_binary, &os_args);

        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if let Some(path) = self.inner.effective_path.as_ref().filter(|p| !p.is_empty()) {
            cmd.env("PATH", path);
        }
        match target.provider {
            InstanceProviderKind::Claude => {
                if let Some(ref dir) = target.config_dir {
                    cmd.env("CLAUDE_CONFIG_DIR", dir);
                }
                cmd.env_remove("ANTHROPIC_API_KEY");
                cmd.env_remove("ANTHROPIC_AUTH_TOKEN");
                cmd.env_remove("ANTHROPIC_BASE_URL");
            }
            InstanceProviderKind::Codex => {
                if let Some(home) = target
                    .shadow_home
                    .as_deref()
                    .or(target.config_dir.as_deref())
                {
                    cmd.env("CODEX_HOME", home);
                }
                cmd.env_remove("OPENAI_API_KEY");
                cmd.env_remove("CODEX_API_KEY");
                cmd.env_remove("OPENAI_BASE_URL");
            }
            InstanceProviderKind::GrokBuild => {
                cmd.env_remove("CURSOR_API_KEY")
                    .env_remove("NODE_OPTIONS")
                    .env_remove("NODE_PATH");
                cmd.current_dir(self.allocate_instance_dir(target.provider, &target.instance_id));
            }
            _ => {}
        }
        configure_isolated_command(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return OAuthAttemptOutcome::Failed {
                    reason: format!("启动登录进程失败: {err}"),
                    had_url: false,
                };
            }
        };

        let tracked = child.id().and_then(|pid| {
            capture_process_record(
                pid,
                Some(cli_binary.to_string_lossy().into_owned()),
                Some(format!("instance-auth-{}", target.instance_id)),
                None,
                None,
            )
        });
        if let Some(ref rec) = tracked {
            let _reg = self.inner.process_tree.register_process(rec.clone());
            *handle
                .tracked_process
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rec.clone());
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let h_out = Arc::clone(handle);
        let h_err = Arc::clone(handle);

        let out_task = tokio::spawn(async move {
            if let Some(pipe) = stdout {
                consume_browser_login_stream(pipe, h_out).await
            } else {
                Vec::new()
            }
        });
        let err_task = tokio::spawn(async move {
            if let Some(pipe) = stderr {
                consume_browser_login_stream(pipe, h_err).await
            } else {
                Vec::new()
            }
        });

        let timeout_fut = tokio::time::sleep(OAUTH_LOGIN_TIMEOUT);
        tokio::pin!(timeout_fut);

        let exit_outcome = tokio::select! {
            res = child.wait() => {
                match res {
                    Ok(status) if status.success() => OAuthAttemptOutcome::Succeeded,
                    Ok(status) => {
                        let had_url = handle
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .auth_url
                            .is_some();
                        let code = status.code().map_or_else(|| "signal".to_owned(), |c| c.to_string());
                        OAuthAttemptOutcome::Failed {
                            reason: format!("登录进程退出（code={code}）"),
                            had_url,
                        }
                    }
                    Err(err) => OAuthAttemptOutcome::Failed {
                        reason: format!("等待登录进程失败: {err}"),
                        had_url: false,
                    },
                }
            }
            _ = cancel_rx.changed() => {
                if let Some(ref rec) = tracked {
                    let _term = terminate_process_tree(
                        rec.pid,
                        rec.start_time_secs,
                        rec.pgid,
                        DEFAULT_TERMINATE_GRACE,
                    )
                    .await;
                }
                let _kill = child.start_kill();
                let _wait = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                OAuthAttemptOutcome::Cancelled
            }
            () = &mut timeout_fut => {
                if let Some(ref rec) = tracked {
                    let _term = terminate_process_tree(
                        rec.pid,
                        rec.start_time_secs,
                        rec.pgid,
                        DEFAULT_TERMINATE_GRACE,
                    )
                    .await;
                }
                let _kill = child.start_kill();
                let _wait = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                OAuthAttemptOutcome::Failed {
                    reason: "登录超时（超过 5 分钟），请重试".to_owned(),
                    had_url: true,
                }
            }
        };

        if let Some(ref rec) = tracked {
            let _unreg = self
                .inner
                .process_tree
                .unregister_process(rec.pid, rec.start_time_secs);
            *handle
                .tracked_process
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }

        let err_tail = err_task.await.unwrap_or_default();
        let out_tail = out_task.await.unwrap_or_default();

        match exit_outcome {
            OAuthAttemptOutcome::Failed { reason, had_url } => {
                let extra = err_tail
                    .last()
                    .or_else(|| out_tail.last())
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                OAuthAttemptOutcome::Failed {
                    reason: match extra {
                        Some(line) => format!("{reason}: {line}"),
                        None => reason,
                    },
                    had_url,
                }
            }
            other => other,
        }
    }

    async fn verify_browser_oauth_login(
        &self,
        target: &InstanceAuthStartTarget,
        cli_binary: &Path,
    ) -> VerifiedLoginOutcome {
        match target.provider {
            InstanceProviderKind::Claude => {
                let raw_args = [
                    OsString::from("auth"),
                    OsString::from("status"),
                    OsString::from("--json"),
                ];
                let resolved = resolve_windows_shim_command(cli_binary, &raw_args);
                let mut cmd = Command::new(&resolved.program);
                cmd.args(&resolved.args);
                if let Some(ref dir) = target.config_dir {
                    cmd.env("CLAUDE_CONFIG_DIR", dir);
                }
                cmd.env_remove("ANTHROPIC_API_KEY");
                cmd.env_remove("ANTHROPIC_AUTH_TOKEN");
                cmd.env_remove("ANTHROPIC_BASE_URL");
                if let Some(path) = self.inner.effective_path.as_ref().filter(|p| !p.is_empty()) {
                    cmd.env("PATH", path);
                }
                configure_isolated_command(&mut cmd);
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);

                if let Ok(Ok(output)) =
                    tokio::time::timeout(AUTH_VERIFY_PROBE_TIMEOUT, cmd.output()).await
                {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    if let Some(parsed) =
                        parse_auth_status_json(&stdout).or_else(|| parse_auth_status_json(&stderr))
                    {
                        if parsed.logged_in {
                            let plan = parsed
                                .subscription_type
                                .as_deref()
                                .or(parsed.auth_method.as_deref());
                            return VerifiedLoginOutcome {
                                verified: true,
                                summary: Some(format_identity_summary(
                                    plan,
                                    parsed.email.as_deref(),
                                    "已登录",
                                )),
                            };
                        }
                        return VerifiedLoginOutcome {
                            verified: false,
                            summary: Some("Claude auth status 报告未登录".to_owned()),
                        };
                    }
                }

                if target
                    .config_dir
                    .as_deref()
                    .is_some_and(|dir| is_non_empty_file(&dir.join(".credentials.json")))
                {
                    return VerifiedLoginOutcome {
                        verified: true,
                        summary: Some("Claude 账号（独立目录）".to_owned()),
                    };
                }
                VerifiedLoginOutcome {
                    verified: false,
                    summary: Some("未能校验 Claude 登录状态".to_owned()),
                }
            }
            InstanceProviderKind::Codex => {
                let effective_home = target
                    .shadow_home
                    .as_deref()
                    .or(target.config_dir.as_deref())
                    .or(self.inner.scan_roots.codex_native_dir.as_deref());
                if let Some(info) = effective_home.and_then(inspect_codex_auth_json_readonly) {
                    return VerifiedLoginOutcome {
                        verified: true,
                        summary: Some(format_identity_summary(
                            info.plan.as_deref(),
                            info.email.as_deref(),
                            "已登录",
                        )),
                    };
                }

                let raw_args = [OsString::from("login"), OsString::from("status")];
                let resolved = resolve_windows_shim_command(cli_binary, &raw_args);
                let mut cmd = Command::new(&resolved.program);
                cmd.args(&resolved.args);
                if let Some(home) = target
                    .shadow_home
                    .as_deref()
                    .or(target.config_dir.as_deref())
                {
                    cmd.env("CODEX_HOME", home);
                }
                cmd.env_remove("OPENAI_API_KEY");
                cmd.env_remove("CODEX_API_KEY");
                cmd.env_remove("OPENAI_BASE_URL");
                if let Some(path) = self.inner.effective_path.as_ref().filter(|p| !p.is_empty()) {
                    cmd.env("PATH", path);
                }
                configure_isolated_command(&mut cmd);
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);

                if let Ok(Ok(output)) =
                    tokio::time::timeout(AUTH_VERIFY_PROBE_TIMEOUT, cmd.output()).await
                    && output.status.success()
                {
                    return VerifiedLoginOutcome {
                        verified: true,
                        summary: Some("已登录".to_owned()),
                    };
                }
                VerifiedLoginOutcome {
                    verified: false,
                    summary: Some("Codex 目录中未检测到有效 auth.json".to_owned()),
                }
            }
            InstanceProviderKind::GrokBuild => {
                let dir = self.allocate_instance_dir(target.provider, &target.instance_id);
                let signed = is_non_empty_file(&dir.join(".cursor/sdk/auth.json"));
                VerifiedLoginOutcome {
                    verified: signed,
                    summary: Some(
                        if signed {
                            "Grok Build 已登录"
                        } else {
                            "没有找到此实例的登录状态"
                        }
                        .into(),
                    ),
                }
            }
            _ => VerifiedLoginOutcome {
                verified: false,
                summary: None,
            },
        }
    }

    fn resolve_claude_cli(
        &self,
        instance_binary: Option<&Path>,
    ) -> Result<PathBuf, InstanceAuthError> {
        let cfg = AgentLaunchConfig {
            binary_path: self
                .inner
                .scan_roots
                .claude_cli_override
                .clone()
                .or_else(|| {
                    instance_binary
                        .filter(|p| command_stem_from_path(p).is_some_and(|s| s == "claude"))
                        .map(Path::to_path_buf)
                }),
            effective_path: self.inner.effective_path.clone(),
            ..AgentLaunchConfig::default()
        };
        match resolve_claude_binary(&cfg) {
            BinaryResolution::Found(path) => Ok(path),
            BinaryResolution::NotFound { reason } => Err(InstanceAuthError::CliUnavailable(reason)),
        }
    }

    fn resolve_codex_cli(
        &self,
        instance_binary: Option<&Path>,
    ) -> Result<PathBuf, InstanceAuthError> {
        if let Some(explicit) = self.inner.scan_roots.codex_cli_override.as_deref() {
            if explicit.is_file() {
                return Ok(explicit.to_path_buf());
            }
            return Err(InstanceAuthError::CliUnavailable(format!(
                "configured Codex CLI `{}` does not exist",
                explicit.display()
            )));
        }
        if let Some(bin) = instance_binary
            && command_stem_from_path(bin).is_some_and(|s| s == "codex")
            && bin.is_file()
        {
            return Ok(bin.to_path_buf());
        }
        let search_path = self
            .inner
            .effective_path
            .clone()
            .or_else(|| std::env::var_os("PATH"));
        find_executable_in_path("codex", search_path.as_deref()).ok_or_else(|| {
            InstanceAuthError::CliUnavailable(
                "Codex CLI (`codex`) was not found in PATH".to_owned(),
            )
        })
    }

    fn resolve_agy_binary(
        &self,
        instance_binary: Option<&Path>,
    ) -> Result<PathBuf, InstanceAuthError> {
        if let Some(explicit) = self.inner.scan_roots.agy_cli_override.as_deref() {
            if explicit.is_file() {
                return Ok(explicit.to_path_buf());
            }
            return Err(InstanceAuthError::CliUnavailable(format!(
                "configured Antigravity CLI `{}` does not exist",
                explicit.display()
            )));
        }
        let search_path = self
            .inner
            .effective_path
            .clone()
            .or_else(|| std::env::var_os("PATH"));
        if let Some(bin) = instance_binary {
            if bin.is_file() {
                return Ok(bin.to_path_buf());
            }
            if let Some(name) = bin.file_name().and_then(|n| n.to_str())
                && let Some(found) = find_executable_in_path(name, search_path.as_deref())
            {
                return Ok(found);
            }
        }
        find_executable_in_path("agy", search_path.as_deref()).ok_or_else(|| {
            InstanceAuthError::CliUnavailable(
                "Antigravity CLI (`agy`) was not found in PATH".to_owned(),
            )
        })
    }

    fn register_session(&self, session_id: &str, handle: Arc<ActiveAuthSession>) {
        let mut guard = self
            .inner
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() > 32 {
            guard.retain(|_, s| {
                let st = s
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                !matches!(
                    st.phase,
                    AgentAuthPhase::Succeeded | AgentAuthPhase::Failed | AgentAuthPhase::Cancelled
                )
            });
        }
        guard.insert(session_id.to_owned(), handle);
    }
}

enum OAuthAttemptOutcome {
    Succeeded,
    Cancelled,
    Failed { reason: String, had_url: bool },
}

struct VerifiedLoginOutcome {
    verified: bool,
    summary: Option<String>,
}

async fn consume_browser_login_stream<R: AsyncRead + Unpin>(
    pipe: R,
    handle: Arc<ActiveAuthSession>,
) -> Vec<String> {
    let mut reader = BufReader::new(pipe);
    let mut tail: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', &mut buf).await else {
            break;
        };
        if n == 0 {
            break;
        }
        if buf.len() > MAX_LOGIN_LINE_BYTES {
            buf.truncate(MAX_LOGIN_LINE_BYTES);
        }
        let line = String::from_utf8_lossy(&buf).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if tail.len() >= 8 {
            tail.remove(0);
        }
        tail.push(line.clone());

        let found_url = extract_https_auth_url(&line);
        let found_code = extract_device_user_code(&line);
        if found_url.is_some() || found_code.is_some() {
            let mut st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.auth_url.is_none()
                && let Some(url) = found_url
            {
                st.auth_url = Some(url);
                if matches!(st.phase, AgentAuthPhase::Starting) {
                    st.phase = AgentAuthPhase::AwaitingBrowser;
                    st.message = Some("请在浏览器中完成授权登录".to_owned());
                }
            }
            if st.user_code.is_none()
                && let Some(code) = found_code
            {
                st.user_code = Some(code);
                if matches!(st.phase, AgentAuthPhase::Starting) {
                    st.phase = AgentAuthPhase::AwaitingBrowser;
                }
            }
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    tail
}

async fn consume_antigravity_login_stream<R: AsyncRead + Unpin>(
    pipe: R,
    handle: Arc<ActiveAuthSession>,
) -> Vec<String> {
    let mut reader = BufReader::new(pipe);
    let mut tail: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', &mut buf).await else {
            break;
        };
        if n == 0 {
            break;
        }
        if buf.len() > MAX_LOGIN_LINE_BYTES {
            buf.truncate(MAX_LOGIN_LINE_BYTES);
        }
        let line = String::from_utf8_lossy(&buf).trim().to_owned();
        if line.is_empty() {
            continue;
        }
        if tail.len() >= 8 {
            tail.remove(0);
        }
        tail.push(line.clone());

        if let Some((url, state)) = extract_antigravity_auth_url(&line) {
            {
                let mut exp = handle
                    .expected_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if exp.is_none() {
                    *exp = Some(state);
                }
            }
            {
                let mut st = handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if st.auth_url.is_none() {
                    st.auth_url = Some(url);
                }
                if matches!(st.phase, AgentAuthPhase::Starting) {
                    st.phase = AgentAuthPhase::AwaitingCode;
                    st.message =
                        Some("请在浏览器中完成 Google 授权并粘贴回调链接或授权码".to_owned());
                }
            }
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    tail
}

/// Resolve the account family of an explicit catalog driver.
#[must_use]
pub fn provider_for_driver(kind: &str) -> InstanceProviderKind {
    match kind {
        "claudeAgent" => InstanceProviderKind::Claude,
        "codex" => InstanceProviderKind::Codex,
        "antigravity" => InstanceProviderKind::Antigravity,
        "opencode" => InstanceProviderKind::OpenCode,
        "cursor" => InstanceProviderKind::GrokBuild,
        _ => InstanceProviderKind::Other,
    }
}

/// Infers the provider family for an Agent instance from its `agent_id`, `instance_id`, `presetId`,
/// binary/command stem, or Registry ID.
#[must_use]
pub fn detect_instance_provider(
    agent_id: &str,
    instance_id: &str,
    preset_id: Option<&str>,
    binary_path: Option<&Path>,
    extra: &Value,
) -> InstanceProviderKind {
    // Only legacy records infer an account family from the ID, binary, or preset.
    // A local command named "opencode" must never inherit an OpenCode login.
    if let Some(kind) = extra.get("driverKind").and_then(Value::as_str) {
        return provider_for_driver(kind);
    }
    if agent_id == "claude" || matches!(instance_id, "claude" | "claude-default" | "claude-acp") {
        return InstanceProviderKind::Claude;
    }
    if agent_id == "codex" || matches!(instance_id, "codex" | "codex-default" | "codex-acp") {
        return InstanceProviderKind::Codex;
    }

    let normalized_preset = preset_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    if let Some(ref pid) = normalized_preset {
        match pid.as_str() {
            "claude-acp" | "claude-agent-acp" => return InstanceProviderKind::Claude,
            "codex-acp" | "codex" => return InstanceProviderKind::Codex,
            "opencode-acp" | "opencode" | "opencode-v2" => return InstanceProviderKind::OpenCode,
            "antigravity-acp" | "antigravity" | "google-antigravity" | "agy" => {
                return InstanceProviderKind::Antigravity;
            }
            _ => {}
        }
    }

    if let Some(reg) = extract_installed_registry_info(instance_id, extra) {
        match reg.registry_id.to_ascii_lowercase().as_str() {
            "claude-acp" | "claude-agent-acp" => return InstanceProviderKind::Claude,
            "codex-acp" => return InstanceProviderKind::Codex,
            "opencode" | "opencode-acp" => return InstanceProviderKind::OpenCode,
            "antigravity-acp" | "antigravity" => return InstanceProviderKind::Antigravity,
            _ => {}
        }
    }

    match instance_id.trim().to_ascii_lowercase().as_str() {
        "codex-acp" => return InstanceProviderKind::Codex,
        "opencode-acp" => return InstanceProviderKind::OpenCode,
        "antigravity-acp" => return InstanceProviderKind::Antigravity,
        _ => {}
    }

    if let Some(stem) = command_stem_lowercase(binary_path, extra) {
        match stem.as_str() {
            "claude" | "claude-agent-acp" => return InstanceProviderKind::Claude,
            "codex" | "codex-acp" => return InstanceProviderKind::Codex,
            "opencode" | "opencode2" => return InstanceProviderKind::OpenCode,
            "agy" | "agy_acp_server" => return InstanceProviderKind::Antigravity,
            _ => {}
        }
    }

    InstanceProviderKind::Other
}

/// Sanitizes an `instanceId` into a filesystem-safe ASCII slug for `<profileDir>/instances/<provider>/<slug>`.
#[must_use]
pub fn sanitize_instance_dir_slug(instance_id: &str) -> String {
    // Do not fold distinct portable IDs such as work-a and work--a onto the same home.
    if pigcode_protocol::methods::valid_new_instance_id(instance_id) {
        return instance_id.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(instance_id.len().min(64));
    let mut prev_dash = false;
    for ch in instance_id.trim().chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "instance".to_owned()
    } else {
        trimmed
    }
}

/// Computes `<profileDir>/instances/<provider>/<sanitized_instance_id>`.
#[must_use]
pub fn allocate_managed_instance_dir(
    profile_dir: &Path,
    provider: InstanceProviderKind,
    instance_id: &str,
) -> PathBuf {
    profile_dir
        .join(INSTANCES_DIR_NAME)
        .join(provider.dir_slug())
        .join(sanitize_instance_dir_slug(instance_id))
}

/// Expands a leading `~` / `~/` / `~\` against `HOME` (Unix) or `USERPROFILE` (Windows).
#[must_use]
pub fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(home) = home_dir() {
        if trimmed == "~" {
            return home;
        }
        if let Some(rest) = trimmed
            .strip_prefix("~/")
            .or_else(|| trimmed.strip_prefix("~\\"))
        {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Removes a Host-managed isolated instance directory ONLY when it resides strictly inside
/// `<profileDir>/instances/`. Arbitrary external user paths are never touched.
pub fn remove_managed_instance_dir_safely(
    profile_dir: &Path,
    target_dir: &Path,
) -> Result<bool, InstanceAuthError> {
    if !target_dir.exists() {
        return Ok(false);
    }
    let instances_root = profile_dir.join(INSTANCES_DIR_NAME);
    let Ok(canon_root) = fs::canonicalize(&instances_root) else {
        return Ok(false);
    };
    let Ok(canon_target) = fs::canonicalize(target_dir) else {
        return Ok(false);
    };
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Ok(false);
    }
    fs::remove_dir_all(&canon_target).map_err(|source| InstanceAuthError::Io {
        path: canon_target,
        source,
    })?;
    Ok(true)
}

/// Prepares a Unix `0o700` isolated Claude Code home directory with selective safe sharing
/// (`CLAUDE.md`, `plugins`, `skills`, sanitized `settings.json`) and strict credential isolation.
pub fn prepare_claude_isolated_home(
    target_dir: &Path,
    native_claude_dir: Option<&Path>,
) -> Result<(), InstanceAuthError> {
    ensure_private_dir(target_dir)?;

    let Some(native_dir) = native_claude_dir else {
        return Ok(());
    };
    if !native_dir.is_dir() || paths_refer_to_same_dir(native_dir, target_dir) {
        return Ok(());
    }

    // 1. Lightweight `CLAUDE.md` import (`@~/.claude/CLAUDE.md` when targeting default home).
    let native_claude_md = native_dir.join("CLAUDE.md");
    let isolated_claude_md = target_dir.join("CLAUDE.md");
    if native_claude_md.is_file() && !isolated_claude_md.exists() {
        let import_target = format_claude_md_import_path(&native_claude_md);
        let content = format!("@{import_target}\n");
        write_private_file_atomic(&isolated_claude_md, content.as_bytes()).map_err(|source| {
            InstanceAuthError::Io {
                path: isolated_claude_md,
                source,
            }
        })?;
    }

    // 2. Symlinks for `plugins` and `skills` ONLY (Unix).
    #[cfg(unix)]
    for sub in CLAUDE_SHARED_SUBDIRS {
        let src = native_dir.join(sub);
        let dst = target_dir.join(sub);
        clean_dangling_symlink(&dst);
        if src.is_dir()
            && fs::symlink_metadata(&dst).is_err()
            && let Err(err) = std::os::unix::fs::symlink(&src, &dst)
        {
            debug!(
                src = %src.display(),
                dst = %dst.display(),
                error = %err,
                "failed to symlink Claude shared subdir into isolated home"
            );
        }
    }

    // 3. Copy sanitized `settings.json` stripping `apiKeyHelper` and all `ANTHROPIC_*` env keys.
    let native_settings = native_dir.join("settings.json");
    let isolated_settings = target_dir.join("settings.json");
    if native_settings.is_file()
        && !isolated_settings.exists()
        && let Ok(raw) = fs::read_to_string(&native_settings)
        && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
    {
        let sanitized = sanitize_claude_settings_json(parsed);
        if let Ok(bytes) = serde_json::to_vec_pretty(&sanitized) {
            write_private_file_atomic(&isolated_settings, &bytes).map_err(|source| {
                InstanceAuthError::Io {
                    path: isolated_settings,
                    source,
                }
            })?;
        }
    }

    Ok(())
}

/// Prepares a Unix `0o700` Codex Shadow Home (T3 `CodexHomeLayout` pattern): shares
/// `sessions`/`archived_sessions`/`sqlite`/`skills`/`plugins`/`worktrees`/`config.toml` from
/// `source_dir` while strictly keeping `auth.json` and `models_cache.json` private non-symlinks.
pub fn prepare_codex_isolated_home(
    shadow_dir: &Path,
    source_dir: Option<&Path>,
) -> Result<(), InstanceAuthError> {
    ensure_private_dir(shadow_dir)?;

    // Defense-in-depth: private auth/cache files MUST NEVER be symlinks to another home.
    for private_file in CODEX_PRIVATE_FILES {
        let p = shadow_dir.join(private_file);
        if let Ok(meta) = fs::symlink_metadata(&p)
            && meta.file_type().is_symlink()
        {
            let _removed = fs::remove_file(&p);
        }
    }

    let Some(native_dir) = source_dir else {
        return Ok(());
    };
    if !native_dir.is_dir() || paths_refer_to_same_dir(native_dir, shadow_dir) {
        return Ok(());
    }

    #[cfg(unix)]
    for sub in CODEX_SHADOW_DIRS {
        let src = native_dir.join(sub);
        let dst = shadow_dir.join(sub);
        clean_dangling_symlink(&dst);
        if src.exists()
            && fs::symlink_metadata(&dst).is_err()
            && let Err(err) = std::os::unix::fs::symlink(&src, &dst)
        {
            debug!(
                src = %src.display(),
                dst = %dst.display(),
                error = %err,
                "failed to symlink Codex shadow subdir"
            );
        }
    }

    // `config.toml`: symlink on Unix, copy fallback on Windows/if symlink fails.
    let src_cfg = native_dir.join("config.toml");
    let dst_cfg = shadow_dir.join("config.toml");
    clean_dangling_symlink(&dst_cfg);
    if src_cfg.is_file() && fs::symlink_metadata(&dst_cfg).is_err() {
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&src_cfg, &dst_cfg).is_ok();
        #[cfg(not(unix))]
        let linked = false;

        if !linked
            && let Ok(bytes) = fs::read(&src_cfg)
            && let Err(err) = write_private_file_atomic(&dst_cfg, &bytes)
        {
            debug!(
                dst = %dst_cfg.display(),
                error = %err,
                "failed to copy Codex config.toml into shadow home"
            );
        }
    }

    Ok(())
}

/// Prepares a Unix `0o700` isolated Antigravity profile directory:
/// - Creates `<profile_dir>` and `<profile_dir>/antigravity-acp` with `0o700`.
/// - Atomically writes `<profile_dir>/antigravity-acp/settings.json` with `{"auth":{"type":...}}`
///   and optional `{"gcp":{"project":...,"location":...}}` (NEVER writing plaintext API keys).
/// - Selectively symlinks (Unix) or safely copies (Windows) safe `~/.gemini` items while cleaning
///   dangling symlinks and preserving non-empty user files.
pub fn prepare_antigravity_isolated_profile(
    profile_dir: &Path,
    auth_method: &str,
    gcp_project: Option<&str>,
    gcp_location: Option<&str>,
    native_gemini_dir: Option<&Path>,
) -> Result<(), InstanceAuthError> {
    let app_data_dir = profile_dir.join(ANTIGRAVITY_APP_DATA_DIR);
    ensure_private_dir(profile_dir)?;
    ensure_private_dir(&app_data_dir)?;

    let settings_path = app_data_dir.join("settings.json");
    let mut settings_obj = fs::read_to_string(&settings_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|val| val.as_object().cloned())
        .unwrap_or_default();

    let clean_auth = auth_method.trim();
    let effective_auth = if clean_auth.is_empty() {
        "oauth-personal"
    } else {
        clean_auth
    };
    settings_obj.insert("auth".to_owned(), json!({ "type": effective_auth }));

    let clean_proj = gcp_project.map(str::trim).filter(|s| !s.is_empty());
    let clean_loc = gcp_location.map(str::trim).filter(|s| !s.is_empty());
    if clean_proj.is_some() || clean_loc.is_some() {
        let mut gcp_map = Map::new();
        if let Some(p) = clean_proj {
            gcp_map.insert("project".to_owned(), Value::String(p.to_owned()));
        }
        if let Some(l) = clean_loc {
            gcp_map.insert("location".to_owned(), Value::String(l.to_owned()));
        }
        settings_obj.insert("gcp".to_owned(), Value::Object(gcp_map));
    } else {
        settings_obj.remove("gcp");
    }

    // Defense-in-depth: never persist plaintext keys inside `settings.json`.
    settings_obj.remove("apiKey");
    settings_obj.remove("geminiApiKey");
    settings_obj.remove("googleApiKey");

    let serialized = serde_json::to_vec_pretty(&Value::Object(settings_obj)).unwrap_or_default();
    let needs_write = fs::read(&settings_path).ok().as_deref() != Some(serialized.as_slice());
    if needs_write {
        write_private_file_atomic(&settings_path, &serialized).map_err(|source| {
            InstanceAuthError::Io {
                path: settings_path,
                source,
            }
        })?;
    }

    let Some(native_dir) = native_gemini_dir else {
        return Ok(());
    };
    if !native_dir.is_dir() || paths_refer_to_same_dir(native_dir, profile_dir) {
        return Ok(());
    }

    for rel in ANTIGRAVITY_SHARED_ITEMS {
        let src = native_dir.join(rel);
        let dst = profile_dir.join(rel);
        clean_dangling_symlink(&dst);
        if !src.exists() {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&dst) {
            if meta.file_type().is_symlink() || meta.is_dir() {
                continue;
            }
            if meta.is_file() && meta.len() > 0 {
                // Skip non-empty user-authored files.
                continue;
            }
            let _removed = fs::remove_file(&dst);
        }
        if let Some(parent) = dst.parent() {
            let _created = ensure_private_dir(parent);
        }

        #[cfg(unix)]
        {
            if let Err(err) = std::os::unix::fs::symlink(&src, &dst) {
                debug!(
                    src = %src.display(),
                    dst = %dst.display(),
                    error = %err,
                    "failed to symlink Antigravity shared item into isolated profile"
                );
            }
        }
        #[cfg(not(unix))]
        {
            if src.is_file() {
                if let Ok(bytes) = fs::read(&src) {
                    let _written = write_private_file_atomic(&dst, &bytes);
                }
            } else if src.is_dir() {
                let _copied = copy_dir_shallow_best_effort(&src, &dst);
            }
        }
    }

    Ok(())
}

#[cfg(not(unix))]
fn copy_dir_shallow_best_effort(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_file() {
            let _copied = fs::copy(&src_path, &dst_path);
        } else if src_path.is_dir() {
            let _copied = copy_dir_shallow_best_effort(&src_path, &dst_path);
        }
    }
    Ok(())
}

/// Extracts and validates an Antigravity Google OAuth URL from CLI output, returning
/// `(validated_url, state)`.
///
/// Strictly requires:
/// - `https://accounts.google.com/o/oauth2/auth?...`
/// - `redirect_uri=https://antigravity.google/oauth-callback`
/// - `response_type=code`
/// - non-empty `state`
#[must_use]
pub fn extract_antigravity_auth_url(line: &str) -> Option<(String, String)> {
    let cleaned = strip_ansi_escapes(line);
    let mut rest = cleaned.as_str();
    while let Some(pos) = rest.find("https://") {
        let candidate_raw = &rest[pos..];
        let end = candidate_raw
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | ')' | ']' | '}')
            })
            .unwrap_or(candidate_raw.len());
        let token = candidate_raw[..end].trim_end_matches(['.', ',', ';']);
        if let Ok(parsed) = Url::parse(token)
            && parsed.scheme() == "https"
            && parsed.host_str() == Some("accounts.google.com")
            && parsed.path() == "/o/oauth2/auth"
        {
            let mut redirect_ok = false;
            let mut response_type_ok = false;
            let mut state_val: Option<String> = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "redirect_uri" if v == "https://antigravity.google/oauth-callback" => {
                        redirect_ok = true;
                    }
                    "response_type" if v == "code" => {
                        response_type_ok = true;
                    }
                    "state" if !v.trim().is_empty() => {
                        state_val = Some(v.into_owned());
                    }
                    _ => {}
                }
            }
            if redirect_ok
                && response_type_ok
                && let Some(state) = state_val
            {
                return Some((parsed.to_string(), state));
            }
        }
        rest = &rest[pos + 8..];
    }
    None
}

/// Validates user input submitted to `agent.authRespond` using T3 Code's `antigravityLoginResponse`
/// rules:
/// - Rejects empty input, newlines (`\n`/`\r`), or embedded whitespace.
/// - Accepts either:
///   1. A bare code matching `^[\w./~-]{1,2048}$`
///   2. A callback URL `https://antigravity.google/oauth-callback?...` with a valid non-empty
///      `code` and (when `expected_state` is known) matching `state`.
pub fn validate_antigravity_login_response(
    raw: &str,
    expected_state: Option<&str>,
) -> Result<String, InstanceAuthError> {
    if raw.contains('\n') || raw.contains('\r') {
        return Err(InstanceAuthError::InvalidParams(
            "authorization response must be a single line without newlines".to_owned(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(InstanceAuthError::InvalidParams(
            "authorization code or callback URL must not be empty".to_owned(),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(InstanceAuthError::InvalidParams(
            "authorization code or callback URL must not contain whitespace".to_owned(),
        ));
    }

    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        let parsed = Url::parse(trimmed).map_err(|err| {
            InstanceAuthError::InvalidParams(format!("invalid OAuth callback URL: {err}"))
        })?;
        if parsed.scheme() != "https"
            || parsed.host_str() != Some("antigravity.google")
            || parsed.path() != "/oauth-callback"
        {
            return Err(InstanceAuthError::InvalidParams(
                "callback URL must target `https://antigravity.google/oauth-callback`".to_owned(),
            ));
        }
        let mut code_val: Option<String> = None;
        let mut state_val: Option<String> = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" if !v.trim().is_empty() => code_val = Some(v.into_owned()),
                "state" if !v.trim().is_empty() => state_val = Some(v.into_owned()),
                _ => {}
            }
        }
        let Some(code) = code_val else {
            return Err(InstanceAuthError::InvalidParams(
                "callback URL is missing non-empty `code` query parameter".to_owned(),
            ));
        };
        if !is_valid_antigravity_code_token(&code) {
            return Err(InstanceAuthError::InvalidParams(
                "callback URL `code` parameter contains disallowed characters".to_owned(),
            ));
        }
        if let Some(exp) = expected_state
            && state_val.as_deref() != Some(exp)
        {
            return Err(InstanceAuthError::InvalidParams(
                "callback URL `state` parameter does not match the active login session".to_owned(),
            ));
        }
        return Ok(trimmed.to_owned());
    }

    if !is_valid_antigravity_code_token(trimmed) {
        return Err(InstanceAuthError::InvalidParams(
            "authorization code must match `^[\\w./~-]{1,2048}$` or be a valid `https://antigravity.google/oauth-callback?...` URL"
                .to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn is_valid_antigravity_code_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ANTIGRAVITY_CODE_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'~' | b'-'))
}

/// Extracts the first strictly validated `https://` URL from a CLI stdout/stderr line.
/// Rejects `http://`, `file://`, `javascript:`, and malformed URLs.
#[must_use]
pub fn extract_https_auth_url(line: &str) -> Option<String> {
    let cleaned = strip_ansi_escapes(line);
    let mut rest = cleaned.as_str();
    while let Some(pos) = rest.find("https://") {
        let candidate_raw = &rest[pos..];
        let end = candidate_raw
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | ')' | ']' | '}')
            })
            .unwrap_or(candidate_raw.len());
        let token = candidate_raw[..end].trim_end_matches(['.', ',', ';']);
        if let Ok(parsed) = Url::parse(token)
            && parsed.scheme() == "https"
            && parsed.host_str().is_some()
        {
            return Some(parsed.to_string());
        }
        rest = &rest[pos + 8..];
    }
    None
}

/// Extracts an optional device authorization code (e.g. `ABCD-1234` or `WXYZ-12345`) from CLI output.
#[must_use]
pub fn extract_device_user_code(line: &str) -> Option<String> {
    let cleaned = strip_ansi_escapes(line);
    let lower = cleaned.to_ascii_lowercase();
    if !lower.contains("code") && !lower.contains("enter") && !lower.contains("device") {
        return None;
    }
    for raw_tok in cleaned.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | '(' | ')' | '[' | ']' | ':' | ',' | '.' | ';'
            )
        });
        if let Some((left, right)) = tok.split_once('-')
            && (3..=6).contains(&left.len())
            && (3..=6).contains(&right.len())
            && left
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && right
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Some(tok.to_owned());
        }
    }
    None
}

/// Reads `env.ANTHROPIC_BASE_URL`'s hostname from a Claude `settings.json` directory if present.
fn read_claude_settings_base_url_host(claude_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(claude_dir.join("settings.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let base_url = value
        .get("env")
        .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
        .and_then(Value::as_str)?
        .trim();
    if base_url.is_empty() {
        return None;
    }
    Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(ToOwned::to_owned))
        .filter(|h| !h.is_empty())
}

/// Strips `apiKeyHelper` and any `ANTHROPIC_*` environment overrides from a Claude `settings.json`
/// document before copying user preferences into an isolated home.
#[must_use]
pub fn sanitize_claude_settings_json(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut() {
        obj.remove("apiKeyHelper");
        if let Some(env_obj) = obj.get_mut("env").and_then(Value::as_object_mut) {
            let keys_to_remove: Vec<String> = env_obj
                .keys()
                .filter(|k| k.to_ascii_uppercase().starts_with("ANTHROPIC_"))
                .cloned()
                .collect();
            for k in keys_to_remove {
                env_obj.remove(&k);
            }
            if env_obj.is_empty() {
                obj.remove("env");
            }
        }
    } else {
        return Value::Object(Map::new());
    }
    value
}

/// Read-only inspection of a Codex `auth.json` file (extracts optional email/plan from JWT claims).
#[must_use]
pub fn inspect_codex_auth_json_readonly(codex_dir: &Path) -> Option<CodexAuthInfo> {
    let auth_path = codex_dir.join("auth.json");
    let raw = fs::read_to_string(&auth_path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let obj = parsed.as_object()?;

    if obj
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Some(CodexAuthInfo {
            email: None,
            plan: Some("API Key".to_owned()),
        });
    }

    let tokens = obj.get("tokens").and_then(Value::as_object)?;
    let has_access = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let id_token = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !has_access && id_token.is_none() {
        return None;
    }

    let (email, plan) = id_token
        .and_then(decode_jwt_identity_claims)
        .unwrap_or((None, None));
    Some(CodexAuthInfo { email, plan })
}

/// Returns `true` when `<config_dir>/antigravity-acp/antigravity-oauth-token` exists and is non-empty.
#[must_use]
pub fn inspect_antigravity_token_exists(config_dir: &Path) -> bool {
    is_non_empty_file(
        &config_dir
            .join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
    )
}

/// Reads the Google account email (`id_token_email` or `email`) from an Antigravity OAuth
/// token JSON file without exposing or retaining the underlying OAuth tokens.
#[must_use]
pub fn read_antigravity_oauth_email(token_path: &Path) -> Option<String> {
    let raw = fs::read_to_string(token_path).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value
        .get("id_token_email")
        .or_else(|| value.get("email"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Reads the Google account email from a native `~/.gemini` Antigravity OAuth token file.
#[must_use]
pub fn inspect_native_antigravity_oauth_email(native_gemini_dir: Option<&Path>) -> Option<String> {
    let dir = native_gemini_dir?;
    read_antigravity_oauth_email(
        &dir.join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
    )
    .or_else(|| {
        read_antigravity_oauth_email(
            &dir.join("antigravity-cli")
                .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
        )
    })
}

/// Reads configured provider labels from OpenCode's `auth.json` without exposing any secret values.
fn read_opencode_auth_providers(auth_json_path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(auth_json_path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(obj) = value.as_object() else {
        return Vec::new();
    };
    let mut entries: Vec<(u8, String)> = Vec::new();
    for (provider_id, entry) in obj {
        let Some(entry_obj) = entry.as_object() else {
            continue;
        };
        let has_cred = ["key", "access", "refresh", "token"].iter().any(|k| {
            entry_obj
                .get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        });
        if !has_cred {
            continue;
        }
        let slug = provider_id.trim();
        if slug.is_empty() {
            continue;
        }
        let (rank, label) = match slug.to_ascii_lowercase().as_str() {
            "opencode-go" => (0, "OpenCode Go".to_owned()),
            "opencode" => (1, "OpenCode".to_owned()),
            "deepseek" => (2, "DeepSeek".to_owned()),
            "anthropic" => (3, "Anthropic".to_owned()),
            "openai" => (4, "OpenAI".to_owned()),
            "google" | "gemini" => (5, "Google".to_owned()),
            "openrouter" => (6, "OpenRouter".to_owned()),
            "zai" | "zhipu" | "glm" => (7, "智谱".to_owned()),
            "minimax" => (8, "MiniMax".to_owned()),
            "kimi" | "moonshot" => (9, "Kimi".to_owned()),
            _ => (20, slug.to_owned()),
        };
        if !entries.iter().any(|(_, existing)| existing == &label) {
            entries.push((rank, label));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    entries.into_iter().map(|(_, label)| label).collect()
}

fn format_opencode_providers_summary(providers: &[String]) -> Option<String> {
    match providers {
        [] => None,
        [one] => Some(one.clone()),
        [first, second] => Some(format!("{first} / {second}")),
        [first, second, rest @ ..] => Some(format!("{first} / {second} +{}", rest.len())),
    }
}

/// Returns `true` when a native Antigravity OAuth token file exists under `~/.gemini`.
#[must_use]
pub fn inspect_native_antigravity_token_exists(native_gemini_dir: Option<&Path>) -> bool {
    let Some(dir) = native_gemini_dir else {
        return false;
    };
    is_non_empty_file(
        &dir.join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
    ) || is_non_empty_file(
        &dir.join("antigravity-cli")
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_instance_launch_fingerprint(
    provider: InstanceProviderKind,
    config_dir: Option<&Path>,
    shadow_home: Option<&Path>,
    auth_method_id: Option<&str>,
    gcp_project: Option<&str>,
    gcp_location: Option<&str>,
    env: &BTreeMap<String, String>,
    env_remove: &[String],
    legacy_api_key: Option<&str>,
    auth_files: &[PathBuf],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider.dir_slug().as_bytes());
    hasher.update([0]);
    if let Some(dir) = config_dir {
        hasher.update(dir.to_string_lossy().as_bytes());
    }
    hasher.update([1]);
    if let Some(sh) = shadow_home {
        hasher.update(sh.to_string_lossy().as_bytes());
    }
    hasher.update([2]);
    if let Some(m) = auth_method_id {
        hasher.update(m.as_bytes());
    }
    hasher.update([3]);
    if let Some(p) = gcp_project {
        hasher.update(p.as_bytes());
    }
    hasher.update([4]);
    if let Some(l) = gcp_location {
        hasher.update(l.as_bytes());
    }
    hasher.update([5]);
    for (k, v) in env {
        hasher.update(k.as_bytes());
        hasher.update(b"=");
        let mut vh = Sha256::new();
        vh.update(v.as_bytes());
        hasher.update(vh.finalize());
        hasher.update([0]);
    }
    hasher.update([6]);
    let mut sorted_remove = env_remove.to_vec();
    sorted_remove.sort();
    sorted_remove.dedup();
    for key in sorted_remove {
        hasher.update(key.as_bytes());
        hasher.update([0]);
    }
    hasher.update([7]);
    if let Some(key) = legacy_api_key.filter(|s| !s.trim().is_empty()) {
        let mut kh = Sha256::new();
        kh.update(key.as_bytes());
        hasher.update(kh.finalize());
    }
    hasher.update([8]);
    for path in auth_files {
        hasher.update(path.to_string_lossy().as_bytes());
        hasher.update(b":");
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() => {
                hasher.update(b"file:");
                hasher.update(meta.len().to_le_bytes());
                if let Ok(mtime) = meta.modified()
                    && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
                {
                    hasher.update(dur.as_nanos().to_le_bytes());
                }
            }
            _ => {
                hasher.update(b"absent");
            }
        }
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

/// Combines the configured credential state with the CLI's own login check.
pub(crate) fn cli_account_state(
    configured: Option<AgentAuthState>,
    probe: Option<&AgentAuthStatus>,
) -> Option<AgentAuthState> {
    if configured == Some(AgentAuthState::Configured) {
        return configured;
    }
    probe
        .map(|probe| {
            if probe.logged_in {
                AgentAuthState::Authenticated
            } else {
                AgentAuthState::Unauthenticated
            }
        })
        .or(configured)
}

pub(crate) fn find_executable_in_path(
    binary_name: &str,
    search_path: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let path_var = search_path?;
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary_name);
        if is_runnable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let win_candidate = dir.join(format!("{binary_name}.{ext}"));
                if is_runnable_file(&win_candidate) {
                    return Some(win_candidate);
                }
            }
        }
    }
    None
}

fn is_runnable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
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

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn remove_non_symlink_file(path: &Path) -> Result<bool, InstanceAuthError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Ok(false);
            }
            fs::remove_file(path).map_err(|source| InstanceAuthError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(InstanceAuthError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn clean_dangling_symlink(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
        && !path.exists()
    {
        let _removed = fs::remove_file(path);
    }
}

fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn has_gemini_dir_flag(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lower = arg.trim().to_ascii_lowercase();
        lower == "--gemini-dir"
            || lower == "--gemini_dir"
            || lower.starts_with("--gemini-dir=")
            || lower.starts_with("--gemini_dir=")
    })
}

fn has_app_data_dir_flag(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lower = arg.trim().to_ascii_lowercase();
        lower == "--app-data-dir"
            || lower == "--app_data_dir"
            || lower.starts_with("--app-data-dir=")
            || lower.starts_with("--app_data_dir=")
    })
}

fn extract_preset_id_from_extra(extra: &Value) -> Option<String> {
    extra
        .as_object()
        .and_then(|obj| obj.get("presetId").or_else(|| obj.get("preset")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_auth_method_from_extra(extra: &Value) -> Option<String> {
    extra
        .as_object()
        .and_then(|obj| obj.get("authMethodId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn command_stem_from_path(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let file_name = raw.rsplit(['/', '\\']).next()?.trim().to_ascii_lowercase();
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".cmd"))
        .or_else(|| file_name.strip_suffix(".bat"))
        .or_else(|| file_name.strip_suffix(".sh"))
        .or_else(|| file_name.strip_suffix(".par"))
        .unwrap_or(&file_name);
    (!stem.is_empty()).then(|| stem.to_owned())
}

fn command_stem_lowercase(binary_path: Option<&Path>, extra: &Value) -> Option<String> {
    if let Some(p) = binary_path
        && !p.as_os_str().is_empty()
    {
        return command_stem_from_path(p);
    }
    let raw = extra
        .as_object()
        .and_then(|obj| obj.get("command"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    command_stem_from_path(Path::new(raw))
}

fn format_claude_md_import_path(path: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.to_string_lossy().replace('\\', "/"));
    }
    path.to_string_lossy().into_owned()
}

fn format_identity_summary(plan: Option<&str>, email: Option<&str>, fallback: &str) -> String {
    match (plan, email) {
        (Some(p), Some(e)) => format!("已登录 · {p} · {e}"),
        (Some(p), None) => format!("已登录 · {p}"),
        (None, Some(e)) => format!("已登录 · {e}"),
        (None, None) => fallback.to_owned(),
    }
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

fn decode_jwt_identity_claims(jwt: &str) -> Option<(Option<String>, Option<String>)> {
    let payload_b64 = jwt.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let val: Value = serde_json::from_slice(&decoded).ok()?;
    let obj = val.as_object()?;
    let email = obj
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let plan = obj
        .get("https://api.openai.com/auth")
        .and_then(Value::as_object)
        .and_then(|auth| auth.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Some((email, plan))
}

#[cfg(test)]
mod tests {
    #[test]
    fn cli_probe_recognizes_codex_without_a_chatgpt_auth_file() {
        let probe = AgentAuthStatus {
            logged_in: true,
            ..AgentAuthStatus::default()
        };
        assert_eq!(
            cli_account_state(Some(AgentAuthState::Unauthenticated), Some(&probe)),
            Some(AgentAuthState::Authenticated),
        );
        let signed_out = AgentAuthStatus::default();
        assert_eq!(
            cli_account_state(Some(AgentAuthState::Configured), Some(&signed_out)),
            Some(AgentAuthState::Configured),
        );
    }

    use super::*;
    use tempfile::TempDir;

    #[test]
    fn claude_isolated_home_shares_safe_items_and_excludes_credentials() {
        let dir = TempDir::new().expect("tempdir");
        let native_claude = dir.path().join("native-claude");
        fs::create_dir_all(native_claude.join("plugins")).unwrap();
        fs::create_dir_all(native_claude.join("skills")).unwrap();
        fs::create_dir_all(native_claude.join("sessions")).unwrap();
        fs::write(native_claude.join("CLAUDE.md"), "# User instructions\n").unwrap();
        fs::write(
            native_claude.join(".credentials.json"),
            r#"{"token":"secret"}"#,
        )
        .unwrap();
        fs::write(native_claude.join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
        fs::write(
            native_claude.join("settings.json"),
            r#"{"theme":"dark","apiKeyHelper":"/bin/secret","env":{"ANTHROPIC_API_KEY":"sk-old","KEEP_ME":"1"}}"#,
        )
        .unwrap();

        let target = dir.path().join("isolated-claude");
        prepare_claude_isolated_home(&target, Some(&native_claude)).expect("prepare claude home");

        assert!(target.join("CLAUDE.md").is_file());
        assert!(
            fs::read_to_string(target.join("CLAUDE.md"))
                .unwrap()
                .starts_with('@')
        );
        assert!(!target.join(".credentials.json").exists());
        assert!(!target.join(".claude.json").exists());
        assert!(!target.join("sessions").exists());

        #[cfg(unix)]
        {
            assert!(
                fs::symlink_metadata(target.join("plugins"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(
                fs::symlink_metadata(target.join("skills"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }

        let sanitized: Value =
            serde_json::from_str(&fs::read_to_string(target.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(sanitized["theme"], "dark");
        assert!(sanitized.get("apiKeyHelper").is_none());
        assert!(sanitized["env"].get("ANTHROPIC_API_KEY").is_none());
        assert_eq!(sanitized["env"]["KEEP_ME"], "1");
    }

    #[test]
    fn codex_shadow_home_shares_sessions_and_isolates_auth_json() {
        let dir = TempDir::new().expect("tempdir");
        let native_codex = dir.path().join("native-codex");
        for sub in CODEX_SHADOW_DIRS {
            fs::create_dir_all(native_codex.join(sub)).unwrap();
        }
        fs::write(native_codex.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        fs::write(native_codex.join("auth.json"), r#"{"OPENAI_API_KEY":"sk"}"#).unwrap();
        fs::write(native_codex.join("models_cache.json"), r#"{"models":[]}"#).unwrap();

        let shadow = dir.path().join("codex-shadow");
        prepare_codex_isolated_home(&shadow, Some(&native_codex)).expect("prepare codex shadow");

        assert!(shadow.join("config.toml").exists());
        assert!(!shadow.join("auth.json").exists());
        assert!(!shadow.join("models_cache.json").exists());
        #[cfg(unix)]
        for sub in CODEX_SHADOW_DIRS {
            assert!(
                fs::symlink_metadata(shadow.join(sub))
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "expected symlink for `{sub}`"
            );
        }
    }

    #[test]
    fn antigravity_isolated_profile_writes_settings_and_shares_safe_gemini_items() {
        let dir = TempDir::new().expect("tempdir");
        let native_gemini = dir.path().join("native-gemini");
        fs::create_dir_all(native_gemini.join("config/skills")).unwrap();
        fs::create_dir_all(native_gemini.join("antigravity-cli/skills")).unwrap();
        fs::create_dir_all(native_gemini.join("antigravity-acp")).unwrap();
        fs::write(native_gemini.join("AGENTS.md"), "# Agents\n").unwrap();
        fs::write(native_gemini.join("GEMINI.md"), "# Gemini\n").unwrap();
        fs::write(native_gemini.join("config/skills.json"), "{}").unwrap();
        fs::write(native_gemini.join("config/mcp_config.json"), "{}").unwrap();
        fs::write(
            native_gemini.join("antigravity-acp/antigravity-oauth-token"),
            "native-secret-token",
        )
        .unwrap();

        let isolated = dir.path().join("agy-work");
        prepare_antigravity_isolated_profile(
            &isolated,
            "oauth-personal",
            Some("proj-123"),
            Some("us-central1"),
            Some(&native_gemini),
        )
        .expect("prepare antigravity isolated profile");

        let settings: Value = serde_json::from_str(
            &fs::read_to_string(isolated.join("antigravity-acp/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(settings["auth"]["type"], "oauth-personal");
        assert_eq!(settings["gcp"]["project"], "proj-123");
        assert_eq!(settings["gcp"]["location"], "us-central1");

        // Native OAuth token MUST NOT be copied or symlinked into the isolated profile!
        assert!(
            !isolated
                .join("antigravity-acp/antigravity-oauth-token")
                .exists()
        );
        assert!(isolated.join("AGENTS.md").exists());
        assert!(isolated.join("GEMINI.md").exists());
        assert!(isolated.join("config/skills.json").exists());
        assert!(isolated.join("config/mcp_config.json").exists());
        assert!(isolated.join("config/skills").exists());
        assert!(isolated.join("antigravity-cli/skills").exists());
    }

    #[test]
    fn antigravity_auth_url_and_code_validation_enforce_strict_rules() {
        let valid_url = "Visit: https://accounts.google.com/o/oauth2/auth?client_id=abc&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=state-xyz-123";
        let (url, state) = extract_antigravity_auth_url(valid_url).expect("valid google oauth url");
        assert_eq!(state, "state-xyz-123");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/auth?"));

        // Reject wrong host / missing redirect_uri / missing state.
        assert!(extract_antigravity_auth_url("https://evil.example/o/oauth2/auth?response_type=code&state=1&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback").is_none());
        assert!(extract_antigravity_auth_url("https://accounts.google.com/o/oauth2/auth?response_type=code&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback").is_none());

        // Bare code validation
        assert_eq!(
            validate_antigravity_login_response(" 4/0AbCd_Ef-123.~xyz ", Some("state-xyz-123"))
                .expect("valid bare code"),
            "4/0AbCd_Ef-123.~xyz"
        );
        // Full callback URL with matching state
        let cb = "https://antigravity.google/oauth-callback?code=4%2F0AbCd&state=state-xyz-123";
        assert_eq!(
            validate_antigravity_login_response(cb, Some("state-xyz-123")).expect("valid callback"),
            cb
        );
        // Mismatched state rejected
        assert!(
            validate_antigravity_login_response(
                "https://antigravity.google/oauth-callback?code=4%2F0AbCd&state=wrong",
                Some("state-xyz-123")
            )
            .is_err()
        );
        // Newlines / whitespace rejected
        assert!(validate_antigravity_login_response("abc\ndef", None).is_err());
        assert!(validate_antigravity_login_response("abc def", None).is_err());
        assert!(validate_antigravity_login_response("", None).is_err());
    }

    #[test]
    fn extract_https_auth_url_rejects_non_https_schemes() {
        assert_eq!(
            extract_https_auth_url("Open https://auth.openai.com/authorize?state=1 now."),
            Some("https://auth.openai.com/authorize?state=1".to_owned())
        );
        assert!(extract_https_auth_url("http://insecure.example.com/login").is_none());
        assert!(extract_https_auth_url("file:///etc/passwd").is_none());
        assert!(extract_https_auth_url("javascript:alert(1)").is_none());
    }

    #[test]
    fn remove_managed_instance_dir_refuses_external_paths() {
        let dir = TempDir::new().expect("tempdir");
        let profile_dir = dir.path().join("profile");
        let managed = allocate_managed_instance_dir(
            &profile_dir,
            InstanceProviderKind::Antigravity,
            "agy-work",
        );
        let external = dir.path().join("user-custom-dir");
        fs::create_dir_all(&managed).unwrap();
        fs::create_dir_all(&external).unwrap();

        assert!(
            !remove_managed_instance_dir_safely(&profile_dir, &external)
                .expect("external check ok")
        );
        assert!(
            external.exists(),
            "external directory must never be deleted"
        );

        assert!(
            remove_managed_instance_dir_safely(&profile_dir, &managed).expect("managed removal ok")
        );
        assert!(!managed.exists(), "managed directory should be removed");
    }

    #[test]
    fn antigravity_auth_mode_env_filtering_and_oauth_business_file_storage_parity() {
        let dir = TempDir::new().expect("tempdir");
        let profile_dir = dir.path().join("profile");
        fs::create_dir_all(&profile_dir).unwrap();
        let manager = InstanceAuthManager::with_scan_roots(
            profile_dir.clone(),
            ProcessTreeRegistry::new(&profile_dir),
            None,
            InstanceScanRoots {
                claude_native_dir: Some(dir.path().join("empty-claude")),
                codex_native_dir: Some(dir.path().join("empty-codex")),
                gemini_native_dir: Some(dir.path().join("empty-gemini")),
                opencode_data_dir: Some(dir.path().join("empty-opencode")),
                claude_cli_override: None,
                codex_cli_override: None,
                agy_cli_override: None,
            },
        );
        let config_dir = profile_dir.join("instances/antigravity/agy-switch");
        let mut secret_env = BTreeMap::new();
        secret_env.insert("GEMINI_API_KEY".to_owned(), "gk-gemini-secret".to_owned());
        secret_env.insert("GOOGLE_API_KEY".to_owned(), "gk-platform-secret".to_owned());
        let mut plain_env = BTreeMap::new();
        plain_env.insert("CUSTOM_FLAG".to_owned(), "keep-me".to_owned());

        let resolve_mode = |mode: &str| {
            let extra = json!({
                "presetId": "antigravity-acp",
                "authMethodId": mode,
            });
            manager
                .resolve_instance_launch(&InstanceLaunchAuthInput {
                    agent_id: "acp",
                    instance_id: "agy-switch",
                    binary_path: None,
                    launch_args: &["acp".to_owned()],
                    config_dir: Some(&config_dir),
                    shadow_home: None,
                    gcp_project: Some("corp-proj"),
                    gcp_location: Some("us-central1"),
                    plain_env: &plain_env,
                    secret_env: &secret_env,
                    legacy_api_key: Some("legacy-single-slot-key"),
                    extra: &extra,
                })
                .expect("resolve mode")
        };

        // 1. `oauth-personal`: strips both GEMINI_API_KEY & GOOGLE_API_KEY, suppresses legacy
        //    api_key, and injects SSH_CONNECTION + AGY_ACP_FORCE_FILE_STORAGE=1.
        let personal = resolve_mode("oauth-personal");
        assert_eq!(
            personal.env.get("SSH_CONNECTION").map(String::as_str),
            Some(ANTIGRAVITY_SSH_CONNECTION_TRICK)
        );
        assert_eq!(
            personal
                .env
                .get("AGY_ACP_FORCE_FILE_STORAGE")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            personal
                .env
                .get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            personal.env.get("CUSTOM_FLAG").map(String::as_str),
            Some("keep-me")
        );
        assert!(!personal.env.contains_key("GEMINI_API_KEY"));
        assert!(!personal.env.contains_key("GOOGLE_API_KEY"));
        assert!(personal.env_remove.iter().any(|k| k == "GEMINI_API_KEY"));
        assert!(personal.env_remove.iter().any(|k| k == "GOOGLE_API_KEY"));
        assert!(personal.suppress_legacy_api_key);

        // 2. `oauth-business`: parity with `oauth-personal` for isolated file storage + stripping.
        let business = resolve_mode("oauth-business");
        assert_eq!(
            business.env.get("SSH_CONNECTION").map(String::as_str),
            Some(ANTIGRAVITY_SSH_CONNECTION_TRICK)
        );
        assert_eq!(
            business
                .env
                .get("AGY_ACP_FORCE_FILE_STORAGE")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            business
                .env
                .get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
                .map(String::as_str),
            Some("1")
        );
        assert!(!business.env.contains_key("GEMINI_API_KEY"));
        assert!(!business.env.contains_key("GOOGLE_API_KEY"));
        assert!(business.suppress_legacy_api_key);
        assert_ne!(
            personal.auth_fingerprint, business.auth_fingerprint,
            "switching OAuth mode must change auth_fingerprint"
        );

        // 3. `gemini-api-key`: keeps GEMINI_API_KEY & legacy api_key, strips GOOGLE_API_KEY & SSH trick.
        let api_key = resolve_mode("gemini-api-key");
        assert_eq!(
            api_key.env.get("GEMINI_API_KEY").map(String::as_str),
            Some("gk-gemini-secret")
        );
        assert!(!api_key.env.contains_key("GOOGLE_API_KEY"));
        assert!(!api_key.env.contains_key("SSH_CONNECTION"));
        assert!(!api_key.env.contains_key("AGY_ACP_FORCE_FILE_STORAGE"));
        assert!(!api_key.env.contains_key("AGY_CLI_FORCE_FILE_TOKEN_STORAGE"));
        assert!(!api_key.suppress_legacy_api_key);

        // 4. `agent-platform`: keeps GOOGLE_API_KEY, strips GEMINI_API_KEY & legacy api_key & SSH trick.
        let platform = resolve_mode("agent-platform");
        assert_eq!(
            platform.env.get("GOOGLE_API_KEY").map(String::as_str),
            Some("gk-platform-secret")
        );
        assert!(!platform.env.contains_key("GEMINI_API_KEY"));
        assert!(!platform.env.contains_key("SSH_CONNECTION"));
        assert!(!platform.env.contains_key("AGY_ACP_FORCE_FILE_STORAGE"));
        assert!(
            !platform
                .env
                .contains_key("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
        );
        assert!(platform.suppress_legacy_api_key);
        assert_ne!(
            api_key.auth_fingerprint, platform.auth_fingerprint,
            "switching between gemini-api-key and agent-platform must change auth_fingerprint"
        );
    }

    #[test]
    fn extracts_antigravity_oauth_email_and_opencode_configured_providers() {
        let dir = TempDir::new().expect("tempdir");
        let profile_dir = dir.path().join("profile");
        let agy_cfg = dir.path().join("agy-isolated");
        let agy_token_dir = agy_cfg.join(ANTIGRAVITY_APP_DATA_DIR);
        fs::create_dir_all(&agy_token_dir).unwrap();
        fs::write(
            agy_token_dir.join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
            r#"{"token":{"access_token":"secret"},"auth_method":"consumer","id_token_email":"alice@gmail.com"}"#,
        )
        .unwrap();

        let opencode_data = dir.path().join("opencode-data");
        fs::create_dir_all(&opencode_data).unwrap();
        fs::write(
            opencode_data.join("auth.json"),
            r#"{"opencode-go":{"type":"api","key":"k1"},"deepseek":{"type":"api","key":"k2"},"opendesign":{"type":"api","key":"k3"},"empty":{"type":"api","key":""}}"#,
        )
        .unwrap();

        let manager = InstanceAuthManager::with_scan_roots(
            profile_dir.clone(),
            ProcessTreeRegistry::new(&profile_dir),
            None,
            InstanceScanRoots {
                claude_native_dir: Some(dir.path().join("empty-claude")),
                codex_native_dir: Some(dir.path().join("empty-codex")),
                gemini_native_dir: Some(dir.path().join("empty-gemini")),
                opencode_data_dir: Some(opencode_data),
                claude_cli_override: None,
                codex_cli_override: None,
                agy_cli_override: None,
            },
        );

        let agy_extra = json!({
            "presetId": "antigravity-acp",
            "authMethodId": "oauth-personal",
        });
        let empty_env = BTreeMap::new();
        let agy_resolved = manager
            .resolve_instance_launch(&InstanceLaunchAuthInput {
                agent_id: "acp",
                instance_id: "antigravity-acp",
                binary_path: Some(Path::new("agy")),
                launch_args: &["acp".to_owned()],
                config_dir: Some(&agy_cfg),
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                plain_env: &empty_env,
                secret_env: &empty_env,
                legacy_api_key: None,
                extra: &agy_extra,
            })
            .expect("resolve agy");
        assert_eq!(
            agy_resolved.inspection.auth_state,
            AgentAuthState::Authenticated
        );
        assert_eq!(
            agy_resolved.inspection.auth_summary.as_deref(),
            Some("已登录 · alice@gmail.com")
        );

        let oc_extra = json!({
            "presetId": "opencode-acp",
        });
        let oc_resolved = manager
            .resolve_instance_launch(&InstanceLaunchAuthInput {
                agent_id: "acp",
                instance_id: "opencode-acp",
                binary_path: Some(Path::new("opencode")),
                launch_args: &["acp".to_owned()],
                config_dir: None,
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                plain_env: &empty_env,
                secret_env: &empty_env,
                legacy_api_key: None,
                extra: &oc_extra,
            })
            .expect("resolve opencode");
        assert_eq!(
            oc_resolved.inspection.auth_state,
            AgentAuthState::Configured
        );
        assert_eq!(
            oc_resolved.inspection.auth_summary.as_deref(),
            Some("已配置 · OpenCode Go / DeepSeek +1")
        );
    }
}
