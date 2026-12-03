//! Host AI Provider Account Pool engine (RFC 06 §3.2 & §4.2):
//! - Manages `Claude` and `Codex` account pools persisted under `settings.json["agents.accounts"]`
//!   with zero plaintext credentials in settings (API keys sealed via `CapabilitySecretStore`
//!   `local:v1:`).
//! - Prepares Unix `0o700` isolated homes for OAuth accounts:
//!   - Claude (`<profileDir>/accounts/claude/<id>/home`): selectively shares `CLAUDE.md`
//!     (`@~/.claude/CLAUDE.md`), `plugins`/`skills` symlinks, and sanitized `settings.json`
//!     (stripping `apiKeyHelper` and `ANTHROPIC_*` env overrides) while strictly excluding
//!     `.credentials.json`, `.claude.json`, `.session_ingress_token`, history/sessions/logs/cache.
//!   - Codex (`<profileDir>/accounts/codex/<id>/home`, T3 `CodexHomeLayout` Shadow Home): symlinks
//!     `sessions`, `archived_sessions`, `sqlite`, `skills`, `plugins`, `worktrees`, `config.toml`
//!     (copy fallback on Windows) while strictly keeping `auth.json` and `models_cache.json` private
//!     non-symlinks so multi-account hot-swap can resume existing sessions seamlessly.
//! - Read-only System Default inspection (`~/.claude` & `~/.codex`) without mutating native files.
//! - Asynchronous `ProcessTreeRegistry`-tracked OAuth login (`sign_in_start` / `sign_in_status` /
//!   `sign_in_cancel`) capturing strictly validated `https://` auth URLs and optional device codes.
//! - `cc-switch`-style API Gateway accounts (`upsert_api_gateway`) with secret preservation on edit
//!   and automatic `ANTHROPIC_API_KEY=""` + isolated `CLAUDE_CONFIG_DIR` isolation when Claude uses
//!   `ANTHROPIC_AUTH_TOKEN` + custom `baseUrl`.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use pigcode_protocol::domain::{
    AccountAuthState, AccountFamily, AccountFamilyState, AccountSignInPhase,
    AccountSignInStatusResult, AgentAccountBinding, AgentAccountKind, AgentAccountSummary,
    SystemDefaultAccountSummary,
};
use pigcode_protocol::methods::{
    AccountDeleteParams, AccountDeleteResult, AccountListResult, AccountRenameParams,
    AccountRenameResult, AccountSelectParams, AccountSelectResult, AccountSignInCancelParams,
    AccountSignInCancelResult, AccountSignInStartParams, AccountUpsertApiGatewayParams,
    AccountUpsertApiGatewayResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use crate::agents::adapter::AgentLaunchConfig;
use crate::agents::claude::detect::{
    BinaryResolution, detect_claude, parse_auth_status_json, resolve_claude_binary,
};
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, TrackedProcessRecord, capture_process_record,
    configure_isolated_command, resolve_windows_shim_command, terminate_process_tree,
};
use crate::capabilities::{CapabilityInfraError, CapabilitySecretStore};
use crate::config::{ConfigError, ensure_private_dir, write_private_file_atomic};
use crate::crypto::MasterKey;
use crate::settings::{SettingsError, SettingsStore};

/// Top-level `settings.json` key persisting the Host AI Provider Account Pool metadata.
pub const KEY_AGENT_ACCOUNTS: &str = "agents.accounts";

/// Subdirectory under `<profileDir>` storing isolated account homes (`0o700`).
const ACCOUNTS_DIR_NAME: &str = "accounts";

/// Hard upper bound for an asynchronous OAuth CLI login subprocess.
const OAUTH_LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for read-only System Default or post-login CLI status probes.
const ACCOUNT_STATUS_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// Brief grace window when starting an OAuth login so fast-emitting CLIs return `authUrl` on first response.
const SIGN_IN_INITIAL_PEEK: Duration = Duration::from_millis(800);

/// Maximum character length of a user-facing account label.
const MAX_ACCOUNT_LABEL_LEN: usize = 128;

/// Maximum bytes read per OAuth login stdout/stderr line.
const MAX_LOGIN_LINE_BYTES: usize = 16 * 1024;

/// Claude directories safely shared (read-only symlink on Unix) into isolated homes.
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

/// Codex files that MUST remain strictly private non-symlinks inside isolated homes.
const CODEX_PRIVATE_FILES: &[&str] = &["auth.json", "models_cache.json"];

/// Callback invoked after an asynchronous OAuth login completes and activates an account.
pub type AccountChangedCallback = Arc<dyn Fn() + Send + Sync>;

/// Errors returned by [`AccountManager`].
#[derive(Debug, Error)]
pub enum AccountError {
    #[error("invalid account parameters: {0}")]
    InvalidParams(String),

    #[error("account not found: {0}")]
    NotFound(String),

    #[error("CLI unavailable: {0}")]
    CliUnavailable(String),

    #[error("settings persistence error: {0}")]
    Settings(#[from] SettingsError),

    #[error("capability secret/infra error: {0}")]
    Infra(#[from] CapabilityInfraError),

    #[error("host config / directory error: {0}")]
    Config(#[from] ConfigError),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Configurable native CLI home directories and optional binary overrides (for deterministic tests).
#[derive(Debug, Clone, Default)]
pub struct AccountScanRoots {
    /// Native Claude Code config directory (`$CLAUDE_CONFIG_DIR` or `~/.claude`).
    pub claude_native_dir: Option<PathBuf>,
    /// Native Codex config directory (`$CODEX_HOME` or `~/.codex`).
    pub codex_native_dir: Option<PathBuf>,
    /// Optional explicit Claude CLI executable override (primarily for tests).
    pub claude_cli_override: Option<PathBuf>,
    /// Optional explicit Codex CLI executable override (primarily for tests).
    pub codex_cli_override: Option<PathBuf>,
}

impl AccountScanRoots {
    /// Resolves default native Claude and Codex directories from the current OS environment.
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
        Self {
            claude_native_dir,
            codex_native_dir,
            claude_cli_override: None,
            codex_cli_override: None,
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Persisted JSON document stored under `settings.json["agents.accounts"]`.
/// Never contains plaintext API keys — only secret slot IDs (`local:v1:`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAccountsState {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    active_by_family: BTreeMap<AccountFamily, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accounts: Vec<StoredAccountRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAccountRecord {
    id: String,
    family: AccountFamily,
    kind: AgentAccountKind,
    label: String,
    #[serde(default)]
    auth_state: Option<AccountAuthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_env_var: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret_slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    model_overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at_ms: Option<i64>,
}

impl StoredAccountRecord {
    fn to_summary(&self) -> AgentAccountSummary {
        let default_state = match self.kind {
            AgentAccountKind::IsolatedOauth => AccountAuthState::Unknown,
            AgentAccountKind::ApiGateway => AccountAuthState::Configured,
        };
        AgentAccountSummary {
            id: self.id.clone(),
            family: self.family,
            kind: self.kind,
            label: self.label.clone(),
            auth_state: self.auth_state.unwrap_or(default_state),
            email: self.email.clone(),
            plan: self.plan.clone(),
            provider_preset: self.provider_preset.clone(),
            base_url: self.base_url.clone(),
            auth_env_var: self.auth_env_var.clone(),
            has_api_key: self
                .secret_slot_id
                .as_deref()
                .is_some_and(|slot| !slot.trim().is_empty()),
            model_overrides: self.model_overrides.clone(),
            detail: self.detail.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        }
    }
}

/// Resolved runtime environment & hot-swap fingerprint for launching/probing an Agent instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedAccountContext {
    /// Environment variables contributed by the effective account (applied BEFORE instance overrides).
    pub env: BTreeMap<String, String>,
    /// Deterministic fingerprint incorporated into live session `capabilities_fingerprint` so
    /// switching accounts or editing gateway credentials smoothly restarts idle processes on the
    /// next turn without interrupting active streaming turns.
    pub account_fingerprint: String,
    /// Human-readable label of the resolved account (`"系统默认"` or account label).
    pub resolved_label: String,
    /// Resolved managed account ID (`None` for System Default).
    pub resolved_account_id: Option<String>,
    /// Resolved managed account kind (`None` for System Default).
    pub resolved_kind: Option<AgentAccountKind>,
    /// Concise authentication summary hint for `AgentInstanceOption.auth_summary`.
    pub auth_summary: Option<String>,
}

struct ActiveLoginSession {
    status: Mutex<AccountSignInStatusResult>,
    cancel_tx: watch::Sender<bool>,
    tracked_process: Mutex<Option<TrackedProcessRecord>>,
    is_new_account: bool,
    account_root_dir: PathBuf,
    done_tx: watch::Sender<bool>,
    update_tx: watch::Sender<u64>,
    /// Serializes the terminal `Succeeded` commit vs `Cancelled` cleanup transition so
    /// `sign_in_cancel` can never delete the isolated home of an account that just committed,
    /// and a late commit can never land after cancellation.
    terminal_lock: Mutex<()>,
}

/// Thread-safe AI Provider Account Pool manager shared by Host RPC handlers and Agent launch paths.
#[derive(Clone)]
pub struct AccountManager {
    inner: Arc<AccountManagerInner>,
}

struct AccountManagerInner {
    profile_dir: PathBuf,
    settings_store: SettingsStore,
    secret_store: CapabilitySecretStore,
    process_tree: ProcessTreeRegistry,
    effective_path: Option<OsString>,
    scan_roots: AccountScanRoots,
    write_lock: Mutex<()>,
    active_logins: Mutex<HashMap<String, Arc<ActiveLoginSession>>>,
}

impl std::fmt::Debug for AccountManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountManager")
            .field("profile_dir", &self.inner.profile_dir)
            .finish_non_exhaustive()
    }
}

impl AccountManager {
    /// Creates an [`AccountManager`] using OS environment native CLI roots (`~/.claude` / `~/.codex`).
    #[must_use]
    pub fn new(
        profile_dir: impl Into<PathBuf>,
        settings_store: SettingsStore,
        master_key: MasterKey,
        process_tree: ProcessTreeRegistry,
        effective_path: Option<OsString>,
    ) -> Self {
        Self::with_scan_roots(
            profile_dir,
            settings_store,
            master_key,
            process_tree,
            effective_path,
            AccountScanRoots::from_env(),
        )
    }

    /// Creates an [`AccountManager`] with explicit [`AccountScanRoots`] (used for isolated tests).
    #[must_use]
    pub fn with_scan_roots(
        profile_dir: impl Into<PathBuf>,
        settings_store: SettingsStore,
        master_key: MasterKey,
        process_tree: ProcessTreeRegistry,
        effective_path: Option<OsString>,
        scan_roots: AccountScanRoots,
    ) -> Self {
        let profile_dir = profile_dir.into();
        let secret_store = CapabilitySecretStore::in_profile_dir(&profile_dir, master_key);
        Self {
            inner: Arc::new(AccountManagerInner {
                profile_dir,
                settings_store,
                secret_store,
                process_tree,
                effective_path,
                scan_roots,
                write_lock: Mutex::new(()),
                active_logins: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Returns `<profileDir>/accounts/<family>/<account_id>`.
    #[must_use]
    pub fn account_root_dir(&self, family: AccountFamily, account_id: &str) -> PathBuf {
        self.inner
            .profile_dir
            .join(ACCOUNTS_DIR_NAME)
            .join(family_dir_name(family))
            .join(account_id)
    }

    /// Returns `<profileDir>/accounts/<family>/<account_id>/home`.
    #[must_use]
    pub fn account_home_dir(&self, family: AccountFamily, account_id: &str) -> PathBuf {
        self.account_root_dir(family, account_id).join("home")
    }

    /// Lists account pool states for one or all families (including read-only System Default probes).
    pub async fn list(
        &self,
        family: Option<AccountFamily>,
    ) -> Result<AccountListResult, AccountError> {
        let families_to_query: Vec<AccountFamily> = match family {
            Some(f) => vec![f],
            None => vec![AccountFamily::Claude, AccountFamily::Codex],
        };
        let mut states = Vec::with_capacity(families_to_query.len());
        for fam in families_to_query {
            states.push(self.build_family_state(fam).await?);
        }
        Ok(AccountListResult { families: states })
    }

    /// Builds the complete [`AccountFamilyState`] for `family`.
    pub async fn build_family_state(
        &self,
        family: AccountFamily,
    ) -> Result<AccountFamilyState, AccountError> {
        let state = {
            let _lock = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.load_state()?
        };
        let system_default = self.probe_system_default(family).await;
        Ok(project_family_state(&state, family, system_default))
    }

    /// Hot-switches the active default account for `family` (`None` returns to System Default).
    pub async fn select(
        &self,
        params: AccountSelectParams,
    ) -> Result<AccountSelectResult, AccountError> {
        let target_id = params
            .account_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let updated_state = {
            let _lock = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut state = self.load_state()?;
            match target_id {
                Some(id) => {
                    validate_account_id(&id)?;
                    let Some(acct) = state.accounts.iter().find(|a| a.id == id) else {
                        return Err(AccountError::NotFound(id));
                    };
                    if acct.family != params.family {
                        return Err(AccountError::InvalidParams(format!(
                            "account `{id}` belongs to `{}` and cannot be selected for `{}`",
                            family_dir_name(acct.family),
                            family_dir_name(params.family)
                        )));
                    }
                    state.active_by_family.insert(params.family, id);
                }
                None => {
                    state.active_by_family.remove(&params.family);
                }
            }
            self.save_state(&state)?;
            state
        };

        let system_default = self.probe_system_default(params.family).await;
        Ok(AccountSelectResult {
            family_state: project_family_state(&updated_state, params.family, system_default),
        })
    }

    /// Creates or updates a `cc-switch`-style API Gateway account, sealing `apiKey` via `local:v1:`
    /// and preserving the existing secret when `apiKey` is omitted during an edit.
    pub async fn upsert_api_gateway(
        &self,
        params: AccountUpsertApiGatewayParams,
    ) -> Result<AccountUpsertApiGatewayResult, AccountError> {
        let label = validate_account_label(&params.label)?;
        let provider_preset = params
            .provider_preset
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let base_url = match params
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(validate_gateway_base_url(raw)?),
            None => None,
        };
        let auth_env_var = match params
            .auth_env_var
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                validate_env_var_name(raw)?;
                Some(raw.to_owned())
            }
            None => None,
        };

        let mut clean_overrides = BTreeMap::new();
        for (k, v) in params.model_overrides {
            let kt = k.trim();
            let vt = v.trim();
            if kt.is_empty() || vt.is_empty() {
                continue;
            }
            validate_env_var_name(kt)?;
            clean_overrides.insert(kt.to_owned(), vt.to_owned());
        }

        let new_api_key = params
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let now_ms = Utc::now().timestamp_millis();

        let (summary, updated_state) = {
            let _lock = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut state = self.load_state()?;

            let editing_id = params
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);

            let (account_id, existing) = match editing_id {
                Some(id) => {
                    validate_account_id(&id)?;
                    let Some(found) = state.accounts.iter().find(|a| a.id == id).cloned() else {
                        return Err(AccountError::NotFound(id));
                    };
                    if found.family != params.family {
                        return Err(AccountError::InvalidParams(format!(
                            "account `{id}` belongs to `{}`, not `{}`",
                            family_dir_name(found.family),
                            family_dir_name(params.family)
                        )));
                    }
                    if found.kind != AgentAccountKind::ApiGateway {
                        return Err(AccountError::InvalidParams(format!(
                            "account `{id}` is an OAuth account and cannot be updated via upsertApiGateway"
                        )));
                    }
                    (id, Some(found))
                }
                None => (generate_account_id(), None),
            };

            let slot_id = existing
                .as_ref()
                .and_then(|e| e.secret_slot_id.clone())
                .unwrap_or_else(|| format!("acct-{account_id}"));

            let final_slot_id = if let Some(key) = new_api_key {
                let map = BTreeMap::from([("apiKey".to_owned(), key)]);
                self.inner.secret_store.seal_map(&slot_id, &map)?;
                Some(slot_id)
            } else if let Some(prev) = &existing {
                // Preserve existing sealed secret when editing and `apiKey` is omitted.
                prev.secret_slot_id.clone()
            } else {
                return Err(AccountError::InvalidParams(
                    "apiKey is required when creating a new API gateway account".to_owned(),
                ));
            };

            // For Claude API gateways, prepare a lightweight isolated `CLAUDE_CONFIG_DIR`
            // so the user's native `~/.claude` subscription never conflicts with custom gateway auth.
            if params.family == AccountFamily::Claude {
                self.prepare_claude_isolated_home(&account_id)?;
            }

            let detail = build_gateway_detail(base_url.as_deref(), &clean_overrides);
            let record = StoredAccountRecord {
                id: account_id.clone(),
                family: params.family,
                kind: AgentAccountKind::ApiGateway,
                label,
                auth_state: Some(AccountAuthState::Configured),
                email: None,
                plan: None,
                provider_preset,
                base_url,
                auth_env_var,
                secret_slot_id: final_slot_id,
                model_overrides: clean_overrides,
                detail,
                created_at_ms: existing.as_ref().map_or(now_ms, |e| e.created_at_ms),
                updated_at_ms: Some(now_ms),
            };

            let summary = record.to_summary();
            if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == account_id) {
                *slot = record;
            } else {
                state.accounts.push(record);
            }
            self.save_state(&state)?;
            (summary, state)
        };

        let system_default = self.probe_system_default(params.family).await;
        Ok(AccountUpsertApiGatewayResult {
            account: summary,
            family_state: project_family_state(&updated_state, params.family, system_default),
        })
    }

    /// Renames a managed account without touching its credentials or isolated home.
    pub fn rename(&self, params: AccountRenameParams) -> Result<AccountRenameResult, AccountError> {
        let id = params.account_id.trim();
        validate_account_id(id)?;
        let label = validate_account_label(&params.label)?;

        let _lock = self
            .inner
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = self.load_state()?;
        let Some(record) = state.accounts.iter_mut().find(|a| a.id == id) else {
            return Err(AccountError::NotFound(id.to_owned()));
        };
        record.label = label;
        record.updated_at_ms = Some(Utc::now().timestamp_millis());
        let summary = record.to_summary();
        self.save_state(&state)?;
        Ok(AccountRenameResult { account: summary })
    }

    /// Deletes a managed account, removing its sealed secret slot and isolated home directory,
    /// and falling back to System Default if it was the active account for its family.
    pub async fn delete(
        &self,
        params: AccountDeleteParams,
    ) -> Result<AccountDeleteResult, AccountError> {
        let id = params.account_id.trim().to_owned();
        validate_account_id(&id)?;

        // Cancel any active login targeting this account first.
        let matching_sessions: Vec<String> = {
            let guard = self
                .inner
                .active_logins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter_map(|(sid, handle)| {
                    let st = handle
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (st.account_id == id).then(|| sid.clone())
                })
                .collect()
        };
        for sid in matching_sessions {
            let _cancelled = self
                .sign_in_cancel(AccountSignInCancelParams {
                    login_session_id: sid,
                })
                .await;
        }

        let (removed_family, updated_state) = {
            let _lock = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut state = self.load_state()?;
            let Some(pos) = state.accounts.iter().position(|a| a.id == id) else {
                return Err(AccountError::NotFound(id));
            };
            let removed = state.accounts.remove(pos);
            if state
                .active_by_family
                .get(&removed.family)
                .map(String::as_str)
                == Some(id.as_str())
            {
                state.active_by_family.remove(&removed.family);
            }
            if let Some(slot_id) = removed.secret_slot_id.as_deref() {
                let _ = self.inner.secret_store.delete_slot(slot_id)?;
            }
            let root_dir = self.account_root_dir(removed.family, &removed.id);
            remove_account_dir_safely(&self.inner.profile_dir, &root_dir)?;
            self.save_state(&state)?;
            (removed.family, state)
        };

        let system_default = self.probe_system_default(removed_family).await;
        Ok(AccountDeleteResult {
            deleted: true,
            family_state: project_family_state(&updated_state, removed_family, system_default),
        })
    }

    /// Starts an asynchronous CLI OAuth login inside an isolated `0o700` account home.
    pub async fn sign_in_start(
        &self,
        params: AccountSignInStartParams,
        on_completed: Option<AccountChangedCallback>,
    ) -> Result<AccountSignInStatusResult, AccountError> {
        let family = params.family;
        let requested_label = params
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_account_label)
            .transpose()?;

        let (account_id, label, is_new_account) = {
            let _lock = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = self.load_state()?;
            match params
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(existing_id) => {
                    validate_account_id(existing_id)?;
                    let Some(found) = state.accounts.iter().find(|a| a.id == existing_id) else {
                        return Err(AccountError::NotFound(existing_id.to_owned()));
                    };
                    if found.family != family {
                        return Err(AccountError::InvalidParams(format!(
                            "account `{existing_id}` belongs to `{}`, not `{}`",
                            family_dir_name(found.family),
                            family_dir_name(family)
                        )));
                    }
                    if found.kind != AgentAccountKind::IsolatedOauth {
                        return Err(AccountError::InvalidParams(format!(
                            "account `{existing_id}` is an API gateway account and does not support OAuth sign-in"
                        )));
                    }
                    (
                        existing_id.to_owned(),
                        requested_label.unwrap_or_else(|| found.label.clone()),
                        false,
                    )
                }
                None => {
                    let count = state
                        .accounts
                        .iter()
                        .filter(|a| a.family == family && a.kind == AgentAccountKind::IsolatedOauth)
                        .count();
                    let default_label = match family {
                        AccountFamily::Claude => format!("Claude 账号 {}", count + 1),
                        AccountFamily::Codex => format!("Codex 账号 {}", count + 1),
                    };
                    (
                        generate_account_id(),
                        requested_label.unwrap_or(default_label),
                        true,
                    )
                }
            }
        };

        // Ensure the required CLI binary exists before creating isolated dirs.
        let cli_binary = self.resolve_cli_binary(family)?;
        let isolated_home = match family {
            AccountFamily::Claude => self.prepare_claude_isolated_home(&account_id)?,
            AccountFamily::Codex => self.prepare_codex_shadow_home(&account_id)?,
        };
        let account_root_dir = self.account_root_dir(family, &account_id);

        let login_session_id = format!("login-{}", Uuid::new_v4().simple());
        let initial_status = AccountSignInStatusResult {
            login_session_id: login_session_id.clone(),
            family,
            account_id: account_id.clone(),
            phase: AccountSignInPhase::Starting,
            auth_url: None,
            user_code: None,
            message: Some("正在启动登录流程…".to_owned()),
            account: None,
        };

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (done_tx, _done_rx) = watch::channel(false);
        let (update_tx, mut update_rx) = watch::channel(0u64);
        let handle = Arc::new(ActiveLoginSession {
            status: Mutex::new(initial_status),
            cancel_tx,
            tracked_process: Mutex::new(None),
            is_new_account,
            account_root_dir,
            done_tx,
            update_tx,
            terminal_lock: Mutex::new(()),
        });

        {
            let mut guard = self
                .inner
                .active_logins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(login_session_id.clone(), Arc::clone(&handle));
        }

        let manager = self.clone();
        let handle_bg = Arc::clone(&handle);
        let account_id_bg = account_id.clone();
        let label_bg = label.clone();
        tokio::spawn(async move {
            manager
                .run_oauth_login_task(
                    handle_bg,
                    family,
                    account_id_bg,
                    label_bg,
                    cli_binary,
                    isolated_home,
                    cancel_rx,
                    on_completed,
                )
                .await;
        });

        // Wait briefly for `authUrl` or terminal completion so fast-starting CLIs return immediately
        // without sleeping the full grace window.
        let deadline = tokio::time::Instant::now() + SIGN_IN_INITIAL_PEEK;
        loop {
            let snapshot = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if snapshot.auth_url.is_some()
                || matches!(
                    snapshot.phase,
                    AccountSignInPhase::Succeeded
                        | AccountSignInPhase::Failed
                        | AccountSignInPhase::Cancelled
                )
            {
                return Ok(snapshot);
            }
            if tokio::time::timeout_at(deadline, update_rx.changed())
                .await
                .is_err()
            {
                break;
            }
        }

        let snapshot = handle
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(snapshot)
    }

    /// Queries the current status of an in-flight or recently completed OAuth login session.
    pub fn sign_in_status(
        &self,
        login_session_id: &str,
    ) -> Result<AccountSignInStatusResult, AccountError> {
        let trimmed = login_session_id.trim();
        let guard = self
            .inner
            .active_logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(handle) = guard.get(trimmed) else {
            return Err(AccountError::NotFound(format!(
                "login session `{trimmed}` not found"
            )));
        };
        let status = handle
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Ok(status)
    }

    /// Cancels an active OAuth login session, terminating its process tree and cleaning up any
    /// uncommitted newly created isolated home directory.
    pub async fn sign_in_cancel(
        &self,
        params: AccountSignInCancelParams,
    ) -> Result<AccountSignInCancelResult, AccountError> {
        let trimmed = params.login_session_id.trim();
        let handle = {
            let guard = self
                .inner
                .active_logins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(trimmed).cloned()
        };
        let Some(handle) = handle else {
            return Ok(AccountSignInCancelResult { cancelled: false });
        };

        let already_terminal = {
            let st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            matches!(
                st.phase,
                AccountSignInPhase::Succeeded
                    | AccountSignInPhase::Failed
                    | AccountSignInPhase::Cancelled
            )
        };
        if already_terminal {
            return Ok(AccountSignInCancelResult { cancelled: false });
        }

        let _sent = handle.cancel_tx.send(true);
        let tracked = handle
            .tracked_process
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(record) = tracked {
            let _term = terminate_process_tree(
                record.pid,
                record.start_time_secs,
                record.pgid,
                DEFAULT_TERMINATE_GRACE,
            )
            .await;
            let _unreg = self
                .inner
                .process_tree
                .unregister_process(record.pid, record.start_time_secs);
        }

        // Wait briefly for the background task to finish unwinding or committing.
        let mut done_rx = handle.done_tx.subscribe();
        if !*done_rx.borrow() {
            let _wait = tokio::time::timeout(Duration::from_secs(2), done_rx.changed()).await;
        }

        // Serialize terminal state transition against `run_oauth_login_task`'s commit step:
        // if the session already reached `Succeeded`, do NOT wipe its isolated home!
        let did_cancel = {
            let _term_guard = handle
                .terminal_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let already_succeeded = {
                let mut st = handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if matches!(st.phase, AccountSignInPhase::Succeeded) {
                    true
                } else {
                    st.phase = AccountSignInPhase::Cancelled;
                    st.message = Some("已取消登录".to_owned());
                    false
                }
            };
            if already_succeeded {
                false
            } else {
                if handle.is_new_account {
                    let _removed = remove_account_dir_safely(
                        &self.inner.profile_dir,
                        &handle.account_root_dir,
                    );
                }
                true
            }
        };
        if did_cancel {
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
        }

        Ok(AccountSignInCancelResult {
            cancelled: did_cancel,
        })
    }

    /// Resolves the runtime environment overrides, hot-swap fingerprint, and human-readable label
    /// for launching or probing an Agent instance of `family` using `binding`.
    pub fn resolve_runtime_context(
        &self,
        family: AccountFamily,
        binding: &AgentAccountBinding,
    ) -> Result<ResolvedAccountContext, AccountError> {
        let state = {
            let _lock = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.load_state()?
        };

        let target_id = match binding {
            AgentAccountBinding::FollowActive {} => state.active_by_family.get(&family).cloned(),
            AgentAccountBinding::Pinned { account_id } => {
                let trimmed = account_id.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
        };

        let Some(record) = target_id.as_deref().and_then(|id| {
            state
                .accounts
                .iter()
                .find(|a| a.id == id && a.family == family)
        }) else {
            return Ok(ResolvedAccountContext {
                env: BTreeMap::new(),
                account_fingerprint: format!("{}:system-default", family_dir_name(family)),
                resolved_label: "系统默认".to_owned(),
                resolved_account_id: None,
                resolved_kind: None,
                auth_summary: None,
            });
        };

        let mut env = BTreeMap::new();
        let mut fp_hasher = Sha256::new();
        fp_hasher.update(family_dir_name(family).as_bytes());
        fp_hasher.update(b"\0");
        fp_hasher.update(record.id.as_bytes());
        fp_hasher.update(b"\0");
        if let Some(updated) = record.updated_at_ms {
            fp_hasher.update(updated.to_le_bytes());
        }

        match record.kind {
            AgentAccountKind::IsolatedOauth => {
                let isolated_home = match family {
                    AccountFamily::Claude => self.prepare_claude_isolated_home(&record.id)?,
                    AccountFamily::Codex => self.prepare_codex_shadow_home(&record.id)?,
                };
                let home_str = isolated_home.to_string_lossy().into_owned();
                match family {
                    AccountFamily::Claude => {
                        env.insert("CLAUDE_CONFIG_DIR".to_owned(), home_str.clone());
                    }
                    AccountFamily::Codex => {
                        env.insert("CODEX_HOME".to_owned(), home_str.clone());
                    }
                }
                fp_hasher.update(b"oauth\0");
                fp_hasher.update(home_str.as_bytes());

                let auth_summary = format_oauth_auth_summary(record);
                Ok(ResolvedAccountContext {
                    env,
                    account_fingerprint: hex::encode(fp_hasher.finalize()),
                    resolved_label: record.label.clone(),
                    resolved_account_id: Some(record.id.clone()),
                    resolved_kind: Some(AgentAccountKind::IsolatedOauth),
                    auth_summary: Some(auth_summary),
                })
            }
            AgentAccountKind::ApiGateway => {
                fp_hasher.update(b"gateway\0");
                let api_key = match record.secret_slot_id.as_deref() {
                    Some(slot) => self
                        .inner
                        .secret_store
                        .unseal_map(slot)?
                        .remove("apiKey")
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty()),
                    None => None,
                };

                match family {
                    AccountFamily::Claude => {
                        let isolated_home = self.prepare_claude_isolated_home(&record.id)?;
                        let home_str = isolated_home.to_string_lossy().into_owned();
                        env.insert("CLAUDE_CONFIG_DIR".to_owned(), home_str.clone());
                        fp_hasher.update(home_str.as_bytes());
                        fp_hasher.update(b"\0");

                        if let Some(url) = record.base_url.as_deref() {
                            env.insert("ANTHROPIC_BASE_URL".to_owned(), url.to_owned());
                            fp_hasher.update(url.as_bytes());
                        }
                        fp_hasher.update(b"\0");

                        let auth_var = record
                            .auth_env_var
                            .as_deref()
                            .unwrap_or("ANTHROPIC_API_KEY");
                        fp_hasher.update(auth_var.as_bytes());
                        fp_hasher.update(b"\0");

                        if let Some(key) = &api_key {
                            env.insert(auth_var.to_owned(), key.clone());
                            let mut key_hash = Sha256::new();
                            key_hash.update(key.as_bytes());
                            fp_hasher.update(key_hash.finalize());
                        }

                        // Guard: when Claude uses `ANTHROPIC_AUTH_TOKEN` + custom `baseUrl`
                        // (e.g. OpenRouter / GLM / MiniMax), explicitly set `ANTHROPIC_API_KEY=""`
                        // so Claude CLI never falls back to official Anthropic credentials.
                        if auth_var.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                            && record.base_url.is_some()
                        {
                            env.insert("ANTHROPIC_API_KEY".to_owned(), String::new());
                        }
                    }
                    AccountFamily::Codex => {
                        if let Some(url) = record.base_url.as_deref() {
                            env.insert("OPENAI_BASE_URL".to_owned(), url.to_owned());
                            fp_hasher.update(url.as_bytes());
                        }
                        fp_hasher.update(b"\0");

                        let auth_var = record.auth_env_var.as_deref().unwrap_or("OPENAI_API_KEY");
                        fp_hasher.update(auth_var.as_bytes());
                        fp_hasher.update(b"\0");

                        if let Some(key) = &api_key {
                            env.insert(auth_var.to_owned(), key.clone());
                            let mut key_hash = Sha256::new();
                            key_hash.update(key.as_bytes());
                            fp_hasher.update(key_hash.finalize());
                        }
                    }
                }

                for (k, v) in &record.model_overrides {
                    env.insert(k.clone(), v.clone());
                    fp_hasher.update(k.as_bytes());
                    fp_hasher.update(b"=");
                    fp_hasher.update(v.as_bytes());
                    fp_hasher.update(b"\0");
                }

                Ok(ResolvedAccountContext {
                    env,
                    account_fingerprint: hex::encode(fp_hasher.finalize()),
                    resolved_label: record.label.clone(),
                    resolved_account_id: Some(record.id.clone()),
                    resolved_kind: Some(AgentAccountKind::ApiGateway),
                    auth_summary: Some(format!("API 中转 · {}", record.label)),
                })
            }
        }
    }

    /// Prepares a Unix `0o700` isolated Claude Code home directory with selective safe sharing
    /// (`CLAUDE.md`, `plugins`, `skills`, sanitized `settings.json`) and strict credential isolation.
    pub fn prepare_claude_isolated_home(&self, account_id: &str) -> Result<PathBuf, AccountError> {
        validate_account_id(account_id)?;
        let accounts_root = self.inner.profile_dir.join(ACCOUNTS_DIR_NAME);
        let family_root = accounts_root.join(family_dir_name(AccountFamily::Claude));
        let account_root = family_root.join(account_id);
        let isolated_home = account_root.join("home");

        ensure_private_dir(&self.inner.profile_dir)?;
        ensure_private_dir(&accounts_root)?;
        ensure_private_dir(&family_root)?;
        ensure_private_dir(&account_root)?;
        ensure_private_dir(&isolated_home)?;

        let Some(native_dir) = self.inner.scan_roots.claude_native_dir.as_deref() else {
            return Ok(isolated_home);
        };
        if !native_dir.is_dir() {
            return Ok(isolated_home);
        }

        // 1. Lightweight `CLAUDE.md` import (`@~/.claude/CLAUDE.md` when targeting default home).
        let native_claude_md = native_dir.join("CLAUDE.md");
        let isolated_claude_md = isolated_home.join("CLAUDE.md");
        if native_claude_md.is_file() && !isolated_claude_md.exists() {
            let import_target = format_claude_md_import_path(&native_claude_md);
            let content = format!("@{import_target}\n");
            write_private_file_atomic(&isolated_claude_md, content.as_bytes()).map_err(
                |source| AccountError::Io {
                    path: isolated_claude_md.clone(),
                    source,
                },
            )?;
        }

        // 2. Read-only semantic symlinks for `plugins` and `skills` ONLY (Unix).
        #[cfg(unix)]
        for sub in CLAUDE_SHARED_SUBDIRS {
            let src = native_dir.join(sub);
            let dst = isolated_home.join(sub);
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
        let isolated_settings = isolated_home.join("settings.json");
        if native_settings.is_file()
            && !isolated_settings.exists()
            && let Ok(raw) = fs::read_to_string(&native_settings)
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
        {
            let sanitized = sanitize_claude_settings_json(parsed);
            if let Ok(bytes) = serde_json::to_vec_pretty(&sanitized) {
                write_private_file_atomic(&isolated_settings, &bytes).map_err(|source| {
                    AccountError::Io {
                        path: isolated_settings.clone(),
                        source,
                    }
                })?;
            }
        }

        Ok(isolated_home)
    }

    /// Prepares a Unix `0o700` Codex Shadow Home (T3 `CodexHomeLayout` pattern): shares
    /// `sessions`/`archived_sessions`/`sqlite`/`skills`/`plugins`/`worktrees`/`config.toml` while
    /// strictly keeping `auth.json` and `models_cache.json` private non-symlinks.
    pub fn prepare_codex_shadow_home(&self, account_id: &str) -> Result<PathBuf, AccountError> {
        validate_account_id(account_id)?;
        let accounts_root = self.inner.profile_dir.join(ACCOUNTS_DIR_NAME);
        let family_root = accounts_root.join(family_dir_name(AccountFamily::Codex));
        let account_root = family_root.join(account_id);
        let isolated_home = account_root.join("home");

        ensure_private_dir(&self.inner.profile_dir)?;
        ensure_private_dir(&accounts_root)?;
        ensure_private_dir(&family_root)?;
        ensure_private_dir(&account_root)?;
        ensure_private_dir(&isolated_home)?;

        // Defense-in-depth: ensure private files are NEVER symlinks pointing to native `~/.codex`.
        for private_file in CODEX_PRIVATE_FILES {
            let p = isolated_home.join(private_file);
            if let Ok(meta) = fs::symlink_metadata(&p)
                && meta.file_type().is_symlink()
            {
                let _removed = fs::remove_file(&p);
            }
        }

        let Some(native_dir) = self.inner.scan_roots.codex_native_dir.as_deref() else {
            return Ok(isolated_home);
        };
        if !native_dir.is_dir() {
            return Ok(isolated_home);
        }

        #[cfg(unix)]
        for sub in CODEX_SHADOW_DIRS {
            let src = native_dir.join(sub);
            let dst = isolated_home.join(sub);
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
        let dst_cfg = isolated_home.join("config.toml");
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

        Ok(isolated_home)
    }

    async fn probe_system_default(&self, family: AccountFamily) -> SystemDefaultAccountSummary {
        match family {
            AccountFamily::Claude => self.probe_claude_system_default().await,
            AccountFamily::Codex => self.probe_codex_system_default().await,
        }
    }

    async fn probe_claude_system_default(&self) -> SystemDefaultAccountSummary {
        let hint = self
            .inner
            .scan_roots
            .claude_native_dir
            .as_deref()
            .map(format_dir_hint);

        let mut env = BTreeMap::new();
        if let Some(dir) = self.inner.scan_roots.claude_native_dir.as_deref() {
            // Only pass explicit CLAUDE_CONFIG_DIR if it differs from standard `~/.claude`
            // or when overridden (keeps native behavior identical while staying test-isolated).
            let is_std_home = home_dir().is_some_and(|h| h.join(".claude") == dir);
            if !is_std_home {
                env.insert(
                    "CLAUDE_CONFIG_DIR".to_owned(),
                    dir.to_string_lossy().into_owned(),
                );
            }
        }

        let cfg = AgentLaunchConfig {
            binary_path: self.inner.scan_roots.claude_cli_override.clone(),
            env,
            effective_path: self.inner.effective_path.clone(),
            profile_dir: Some(self.inner.profile_dir.clone()),
            ..AgentLaunchConfig::default()
        };

        let det = detect_claude(&cfg, ACCOUNT_STATUS_PROBE_TIMEOUT).await;
        if !det.available {
            return SystemDefaultAccountSummary {
                family: AccountFamily::Claude,
                available: false,
                auth_state: AccountAuthState::Unknown,
                email: None,
                plan: None,
                detail: det
                    .reason
                    .or_else(|| Some("未检测到 Claude CLI".to_owned())),
                config_dir_hint: hint,
            };
        }

        match det.auth {
            Some(auth) if auth.logged_in => {
                let plan = auth.subscription_type.or(auth.auth_method);
                let detail = match (&plan, &auth.email) {
                    (Some(p), Some(e)) => Some(format!("已登录 · {p} · {e}")),
                    (Some(p), None) => Some(format!("已登录 · {p}")),
                    (None, Some(e)) => Some(format!("已登录 · {e}")),
                    (None, None) => Some("已登录".to_owned()),
                };
                SystemDefaultAccountSummary {
                    family: AccountFamily::Claude,
                    available: true,
                    auth_state: AccountAuthState::Authenticated,
                    email: auth.email,
                    plan,
                    detail,
                    config_dir_hint: hint,
                }
            }
            Some(_) => SystemDefaultAccountSummary {
                family: AccountFamily::Claude,
                available: true,
                auth_state: AccountAuthState::Unauthenticated,
                email: None,
                plan: None,
                detail: Some("未登录".to_owned()),
                config_dir_hint: hint,
            },
            None => SystemDefaultAccountSummary {
                family: AccountFamily::Claude,
                available: true,
                auth_state: AccountAuthState::Unknown,
                email: None,
                plan: None,
                detail: det.reason,
                config_dir_hint: hint,
            },
        }
    }

    async fn probe_codex_system_default(&self) -> SystemDefaultAccountSummary {
        let hint = self
            .inner
            .scan_roots
            .codex_native_dir
            .as_deref()
            .map(format_dir_hint);

        let cli_available = self.resolve_cli_binary(AccountFamily::Codex).is_ok();
        let auth_info = self
            .inner
            .scan_roots
            .codex_native_dir
            .as_deref()
            .and_then(inspect_codex_auth_json_readonly);

        match auth_info {
            Some(info) => {
                let detail = match (&info.plan, &info.email) {
                    (Some(p), Some(e)) => Some(format!("已登录 · {p} · {e}")),
                    (Some(p), None) => Some(format!("已登录 · {p}")),
                    (None, Some(e)) => Some(format!("已登录 · {e}")),
                    (None, None) => Some("已登录".to_owned()),
                };
                SystemDefaultAccountSummary {
                    family: AccountFamily::Codex,
                    available: true,
                    auth_state: AccountAuthState::Authenticated,
                    email: info.email,
                    plan: info.plan,
                    detail,
                    config_dir_hint: hint,
                }
            }
            None => SystemDefaultAccountSummary {
                family: AccountFamily::Codex,
                available: cli_available,
                auth_state: if cli_available {
                    AccountAuthState::Unauthenticated
                } else {
                    AccountAuthState::Unknown
                },
                email: None,
                plan: None,
                detail: Some(if cli_available {
                    "未登录".to_owned()
                } else {
                    "未检测到 Codex CLI".to_owned()
                }),
                config_dir_hint: hint,
            },
        }
    }

    fn resolve_cli_binary(&self, family: AccountFamily) -> Result<PathBuf, AccountError> {
        match family {
            AccountFamily::Claude => {
                let cfg = AgentLaunchConfig {
                    binary_path: self.inner.scan_roots.claude_cli_override.clone(),
                    effective_path: self.inner.effective_path.clone(),
                    ..AgentLaunchConfig::default()
                };
                match resolve_claude_binary(&cfg) {
                    BinaryResolution::Found(path) => Ok(path),
                    BinaryResolution::NotFound { reason } => {
                        Err(AccountError::CliUnavailable(reason))
                    }
                }
            }
            AccountFamily::Codex => {
                if let Some(explicit) = self.inner.scan_roots.codex_cli_override.as_deref() {
                    if explicit.is_file() {
                        return Ok(explicit.to_path_buf());
                    }
                    return Err(AccountError::CliUnavailable(format!(
                        "configured Codex CLI `{}` does not exist",
                        explicit.display()
                    )));
                }
                let search_path = self
                    .inner
                    .effective_path
                    .clone()
                    .or_else(|| std::env::var_os("PATH"));
                find_executable_in_path("codex", search_path.as_deref()).ok_or_else(|| {
                    AccountError::CliUnavailable(
                        "Codex CLI (`codex`) was not found in PATH".to_owned(),
                    )
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_oauth_login_task(
        &self,
        handle: Arc<ActiveLoginSession>,
        family: AccountFamily,
        account_id: String,
        label: String,
        cli_binary: PathBuf,
        isolated_home: PathBuf,
        mut cancel_rx: watch::Receiver<bool>,
        on_completed: Option<AccountChangedCallback>,
    ) {
        let attempts: Vec<Vec<String>> = match family {
            AccountFamily::Claude => vec![vec!["auth".to_owned(), "login".to_owned()]],
            AccountFamily::Codex => vec![
                vec!["login".to_owned()],
                vec!["login".to_owned(), "--device-auth".to_owned()],
            ],
        };

        let mut last_failure = String::new();
        let mut succeeded = false;

        for (idx, args) in attempts.iter().enumerate() {
            if *cancel_rx.borrow() {
                break;
            }
            let outcome = self
                .run_single_oauth_attempt(
                    &handle,
                    family,
                    &cli_binary,
                    args,
                    &isolated_home,
                    &mut cancel_rx,
                )
                .await;

            match outcome {
                OAuthAttemptOutcome::Succeeded => {
                    succeeded = true;
                    break;
                }
                OAuthAttemptOutcome::Cancelled => {
                    let mut st = handle
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.phase = AccountSignInPhase::Cancelled;
                    st.message = Some("已取消登录".to_owned());
                    drop(st);
                    if handle.is_new_account {
                        let _removed = remove_account_dir_safely(
                            &self.inner.profile_dir,
                            &handle.account_root_dir,
                        );
                    }
                    let _done = handle.done_tx.send(true);
                    handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
                    return;
                }
                OAuthAttemptOutcome::Failed { reason, had_url } => {
                    last_failure = reason;
                    // For Codex, retry with `--device-auth` only when first attempt failed without capturing a URL.
                    if family == AccountFamily::Codex
                        && idx == 0
                        && !had_url
                        && !*cancel_rx.borrow()
                    {
                        debug!(
                            account_id = %account_id,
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
            let mut st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.phase = AccountSignInPhase::Cancelled;
            st.message = Some("已取消登录".to_owned());
            drop(st);
            if handle.is_new_account {
                let _removed =
                    remove_account_dir_safely(&self.inner.profile_dir, &handle.account_root_dir);
            }
            let _done = handle.done_tx.send(true);
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
            return;
        }

        if !succeeded {
            let mut st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.phase = AccountSignInPhase::Failed;
            st.message = Some(if last_failure.is_empty() {
                "登录流程失败".to_owned()
            } else {
                last_failure
            });
            drop(st);
            if handle.is_new_account {
                let _removed =
                    remove_account_dir_safely(&self.inner.profile_dir, &handle.account_root_dir);
            }
            let _done = handle.done_tx.send(true);
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
            return;
        }

        // Verify login against the isolated home before committing & activating.
        let verified = self
            .verify_isolated_oauth_login(family, &cli_binary, &isolated_home)
            .await;

        let VerifiedOAuthIdentity {
            verified: is_verified,
            email,
            plan,
            detail,
        } = verified;

        if !is_verified {
            let mut st = handle
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.phase = AccountSignInPhase::Failed;
            st.message = Some(
                detail.unwrap_or_else(|| "CLI 已退出，但隔离目录中未检测到有效登录凭据".to_owned()),
            );
            drop(st);
            if handle.is_new_account {
                let _removed =
                    remove_account_dir_safely(&self.inner.profile_dir, &handle.account_root_dir);
            }
            let _done = handle.done_tx.send(true);
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
            return;
        }

        let committed_ok = {
            let _term_guard = handle
                .terminal_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            // Re-check cancellation after async verification under `terminal_lock` so a concurrent
            // `sign_in_cancel` can never race with committing/activating the account.
            let was_cancelled = *cancel_rx.borrow()
                || matches!(
                    handle
                        .status
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .phase,
                    AccountSignInPhase::Cancelled
                );
            if was_cancelled {
                let mut st = handle
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.phase = AccountSignInPhase::Cancelled;
                st.message = Some("已取消登录".to_owned());
                drop(st);
                if handle.is_new_account {
                    let _removed = remove_account_dir_safely(
                        &self.inner.profile_dir,
                        &handle.account_root_dir,
                    );
                }
                false
            } else {
                let commit_res = {
                    let _lock = self
                        .inner
                        .write_lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.load_state().and_then(|mut state| {
                        let now_ms = Utc::now().timestamp_millis();
                        let existing = state.accounts.iter().find(|a| a.id == account_id).cloned();
                        let record = StoredAccountRecord {
                            id: account_id.clone(),
                            family,
                            kind: AgentAccountKind::IsolatedOauth,
                            label,
                            auth_state: Some(AccountAuthState::Authenticated),
                            email,
                            plan,
                            provider_preset: None,
                            base_url: None,
                            auth_env_var: None,
                            secret_slot_id: None,
                            model_overrides: BTreeMap::new(),
                            detail,
                            created_at_ms: existing.as_ref().map_or(now_ms, |e| e.created_at_ms),
                            updated_at_ms: Some(now_ms),
                        };
                        let summary = record.to_summary();
                        if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == account_id) {
                            *slot = record;
                        } else {
                            state.accounts.push(record);
                        }
                        state.active_by_family.insert(family, account_id.clone());
                        self.save_state(&state).map(|()| summary)
                    })
                };

                match commit_res {
                    Ok(summary) => {
                        let mut st = handle
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.phase = AccountSignInPhase::Succeeded;
                        st.message = Some("登录成功并已切换为默认账号".to_owned());
                        st.account = Some(summary);
                        true
                    }
                    Err(err) => {
                        let mut st = handle
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        st.phase = AccountSignInPhase::Failed;
                        st.message = Some(format!("保存账号配置失败: {err}"));
                        drop(st);
                        if handle.is_new_account {
                            let _removed = remove_account_dir_safely(
                                &self.inner.profile_dir,
                                &handle.account_root_dir,
                            );
                        }
                        false
                    }
                }
            }
        };

        if committed_ok && let Some(cb) = on_completed {
            cb();
        }
        let _done = handle.done_tx.send(true);
        handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
    }

    async fn run_single_oauth_attempt(
        &self,
        handle: &Arc<ActiveLoginSession>,
        family: AccountFamily,
        cli_binary: &Path,
        args: &[String],
        isolated_home: &Path,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> OAuthAttemptOutcome {
        let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let resolved = resolve_windows_shim_command(cli_binary, &os_args);

        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if let Some(path) = self.inner.effective_path.as_ref().filter(|p| !p.is_empty()) {
            cmd.env("PATH", path);
        }
        match family {
            AccountFamily::Claude => {
                cmd.env("CLAUDE_CONFIG_DIR", isolated_home);
                cmd.env_remove("ANTHROPIC_API_KEY");
                cmd.env_remove("ANTHROPIC_AUTH_TOKEN");
                cmd.env_remove("ANTHROPIC_BASE_URL");
            }
            AccountFamily::Codex => {
                cmd.env("CODEX_HOME", isolated_home);
                cmd.env_remove("OPENAI_API_KEY");
                cmd.env_remove("OPENAI_BASE_URL");
            }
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
                Some(format!("account-login-{}", family_dir_name(family))),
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
                consume_login_stream(pipe, h_out).await
            } else {
                Vec::new()
            }
        });
        let err_task = tokio::spawn(async move {
            if let Some(pipe) = stderr {
                consume_login_stream(pipe, h_err).await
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
                let combined = match extra {
                    Some(line) => format!("{reason}: {line}"),
                    None => reason,
                };
                OAuthAttemptOutcome::Failed {
                    reason: combined,
                    had_url,
                }
            }
            other => other,
        }
    }

    async fn verify_isolated_oauth_login(
        &self,
        family: AccountFamily,
        cli_binary: &Path,
        isolated_home: &Path,
    ) -> VerifiedOAuthIdentity {
        match family {
            AccountFamily::Claude => {
                let raw_args = [
                    OsString::from("auth"),
                    OsString::from("status"),
                    OsString::from("--json"),
                ];
                let resolved = resolve_windows_shim_command(cli_binary, &raw_args);
                let mut cmd = Command::new(&resolved.program);
                cmd.args(&resolved.args);
                cmd.env("CLAUDE_CONFIG_DIR", isolated_home);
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
                    tokio::time::timeout(ACCOUNT_STATUS_PROBE_TIMEOUT, cmd.output()).await
                {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    if let Some(parsed) =
                        parse_auth_status_json(&stdout).or_else(|| parse_auth_status_json(&stderr))
                    {
                        if parsed.logged_in {
                            let plan = parsed.subscription_type.or(parsed.auth_method);
                            let detail = match (&plan, &parsed.email) {
                                (Some(p), Some(e)) => Some(format!("已登录 · {p} · {e}")),
                                (Some(p), None) => Some(format!("已登录 · {p}")),
                                (None, Some(e)) => Some(format!("已登录 · {e}")),
                                (None, None) => Some("已登录".to_owned()),
                            };
                            return VerifiedOAuthIdentity {
                                verified: true,
                                email: parsed.email,
                                plan,
                                detail,
                            };
                        }
                        return VerifiedOAuthIdentity {
                            verified: false,
                            email: None,
                            plan: None,
                            detail: Some("Claude auth status 报告未登录".to_owned()),
                        };
                    }
                }

                // Fallback: verify `.credentials.json` or `.claude.json` was created inside isolated home.
                if isolated_home.join(".credentials.json").is_file() {
                    return VerifiedOAuthIdentity {
                        verified: true,
                        email: None,
                        plan: None,
                        detail: Some("已登录".to_owned()),
                    };
                }
                VerifiedOAuthIdentity {
                    verified: false,
                    email: None,
                    plan: None,
                    detail: Some("未能校验 Claude 隔离登录状态".to_owned()),
                }
            }
            AccountFamily::Codex => {
                if let Some(info) = inspect_codex_auth_json_readonly(isolated_home) {
                    let detail = match (&info.plan, &info.email) {
                        (Some(p), Some(e)) => Some(format!("已登录 · {p} · {e}")),
                        (Some(p), None) => Some(format!("已登录 · {p}")),
                        (None, Some(e)) => Some(format!("已登录 · {e}")),
                        (None, None) => Some("已登录".to_owned()),
                    };
                    return VerifiedOAuthIdentity {
                        verified: true,
                        email: info.email,
                        plan: info.plan,
                        detail,
                    };
                }
                // Fallback: probe `CODEX_HOME=<isolated> codex login status`.
                let raw_args = [OsString::from("login"), OsString::from("status")];
                let resolved = resolve_windows_shim_command(cli_binary, &raw_args);
                let mut cmd = Command::new(&resolved.program);
                cmd.args(&resolved.args);
                cmd.env("CODEX_HOME", isolated_home);
                cmd.env_remove("OPENAI_API_KEY");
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
                    tokio::time::timeout(ACCOUNT_STATUS_PROBE_TIMEOUT, cmd.output()).await
                    && output.status.success()
                {
                    return VerifiedOAuthIdentity {
                        verified: true,
                        email: None,
                        plan: None,
                        detail: Some("已登录".to_owned()),
                    };
                }
                VerifiedOAuthIdentity {
                    verified: false,
                    email: None,
                    plan: None,
                    detail: Some("Codex 隔离目录中未检测到有效 auth.json".to_owned()),
                }
            }
        }
    }

    fn load_state(&self) -> Result<StoredAccountsState, AccountError> {
        let outcome = self.inner.settings_store.load()?;
        match outcome
            .document
            .get_typed::<StoredAccountsState>(KEY_AGENT_ACCOUNTS)
        {
            Ok(Some(state)) => Ok(state),
            Ok(None) => Ok(StoredAccountsState::default()),
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to decode settings.json[agents.accounts]; falling back to empty state"
                );
                Ok(StoredAccountsState::default())
            }
        }
    }

    fn save_state(&self, state: &StoredAccountsState) -> Result<(), AccountError> {
        let (res, _) = self
            .inner
            .settings_store
            .update(|doc| doc.set_typed(KEY_AGENT_ACCOUNTS, state))?;
        res?;
        Ok(())
    }
}

enum OAuthAttemptOutcome {
    Succeeded,
    Cancelled,
    Failed { reason: String, had_url: bool },
}

struct VerifiedOAuthIdentity {
    verified: bool,
    email: Option<String>,
    plan: Option<String>,
    detail: Option<String>,
}

struct CodexAuthInfo {
    email: Option<String>,
    plan: Option<String>,
}

async fn consume_login_stream<R: AsyncRead + Unpin>(
    pipe: R,
    handle: Arc<ActiveLoginSession>,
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
                if matches!(st.phase, AccountSignInPhase::Starting) {
                    st.phase = AccountSignInPhase::AwaitingBrowser;
                    st.message = Some("请在浏览器中完成授权登录".to_owned());
                }
            }
            if st.user_code.is_none()
                && let Some(code) = found_code
            {
                st.user_code = Some(code);
                if matches!(st.phase, AccountSignInPhase::Starting) {
                    st.phase = AccountSignInPhase::AwaitingBrowser;
                }
            }
            handle.update_tx.send_modify(|n| *n = n.wrapping_add(1));
        }
    }

    tail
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

/// Strips `apiKeyHelper` and any `ANTHROPIC_*` environment overrides from a Claude `settings.json`
/// document before copying user preferences into an isolated account home.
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

fn inspect_codex_auth_json_readonly(codex_dir: &Path) -> Option<CodexAuthInfo> {
    let auth_path = codex_dir.join("auth.json");
    let raw = fs::read_to_string(&auth_path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let obj = parsed.as_object()?;

    if let Some(api_key) = obj
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = api_key;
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

fn project_family_state(
    state: &StoredAccountsState,
    family: AccountFamily,
    system_default: SystemDefaultAccountSummary,
) -> AccountFamilyState {
    let accounts: Vec<AgentAccountSummary> = state
        .accounts
        .iter()
        .filter(|a| a.family == family)
        .map(StoredAccountRecord::to_summary)
        .collect();
    let active_account_id = state
        .active_by_family
        .get(&family)
        .filter(|id| accounts.iter().any(|a| &a.id == *id))
        .cloned();
    AccountFamilyState {
        family,
        active_account_id,
        system_default,
        accounts,
    }
}

fn family_dir_name(family: AccountFamily) -> &'static str {
    match family {
        AccountFamily::Claude => "claude",
        AccountFamily::Codex => "codex",
    }
}

fn generate_account_id() -> String {
    format!("acct-{}", &Uuid::new_v4().simple().to_string()[..12])
}

fn validate_account_id(id: &str) -> Result<(), AccountError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(AccountError::InvalidParams(
            "accountId must be 1..=128 ASCII alphanumeric, '-', or '_' characters".to_owned(),
        ));
    }
    Ok(())
}

fn validate_account_label(raw: &str) -> Result<String, AccountError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AccountError::InvalidParams(
            "account label must not be empty".to_owned(),
        ));
    }
    if trimmed.chars().count() > MAX_ACCOUNT_LABEL_LEN {
        return Err(AccountError::InvalidParams(format!(
            "account label must be at most {MAX_ACCOUNT_LABEL_LEN} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_gateway_base_url(raw: &str) -> Result<String, AccountError> {
    let parsed = Url::parse(raw)
        .map_err(|err| AccountError::InvalidParams(format!("invalid baseUrl `{raw}`: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(AccountError::InvalidParams(
            "baseUrl must use `http://` or `https://` with a valid host".to_owned(),
        ));
    }
    Ok(raw.to_owned())
}

fn validate_env_var_name(name: &str) -> Result<(), AccountError> {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 128
        || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(AccountError::InvalidParams(format!(
            "invalid environment variable name `{name}`"
        )));
    }
    Ok(())
}

fn format_claude_md_import_path(path: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.to_string_lossy().replace('\\', "/"));
    }
    path.to_string_lossy().into_owned()
}

fn format_dir_hint(dir: &Path) -> String {
    if let Some(home) = home_dir()
        && let Ok(rel) = dir.strip_prefix(&home)
    {
        return format!("~/{}", rel.to_string_lossy().replace('\\', "/"));
    }
    dir.to_string_lossy().into_owned()
}

fn format_oauth_auth_summary(record: &StoredAccountRecord) -> String {
    match (&record.plan, &record.email) {
        (Some(plan), Some(email)) => format!("已登录 · {plan} · {email}"),
        (Some(plan), None) => format!("已登录 · {plan}"),
        (None, Some(email)) => format!("已登录 · {email}"),
        (None, None) => format!("隔离登录 · {}", record.label),
    }
}

fn build_gateway_detail(
    base_url: Option<&str>,
    model_overrides: &BTreeMap<String, String>,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(url) = base_url {
        parts.push(url.to_owned());
    }
    if let Some(model) = model_overrides
        .get("ANTHROPIC_DEFAULT_SONNET_MODEL")
        .or_else(|| model_overrides.values().next())
    {
        parts.push(model.clone());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn remove_account_dir_safely(profile_dir: &Path, account_root: &Path) -> Result<(), AccountError> {
    if !account_root.exists() {
        return Ok(());
    }
    let accounts_root = profile_dir.join(ACCOUNTS_DIR_NAME);
    let Ok(canon_root) = fs::canonicalize(&accounts_root) else {
        return Ok(());
    };
    let Ok(canon_target) = fs::canonicalize(account_root) else {
        return Ok(());
    };
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        return Err(AccountError::InvalidParams(
            "refusing to delete account directory outside profile accounts root".to_owned(),
        ));
    }
    fs::remove_dir_all(&canon_target).map_err(|source| AccountError::Io {
        path: canon_target,
        source,
    })?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    fn test_manager(dir: &TempDir, roots: AccountScanRoots) -> AccountManager {
        let profile = dir.path().join("profile");
        let settings = SettingsStore::in_profile_dir(&profile);
        let key = MasterKey::from_bytes([0x5a; 32]);
        let tree = ProcessTreeRegistry::new(&profile);
        AccountManager::with_scan_roots(profile, settings, key, tree, None, roots)
    }

    #[test]
    fn claude_isolated_home_shares_safe_items_and_excludes_credentials() {
        let dir = TempDir::new().expect("tempdir");
        let native_claude = dir.path().join("native-claude");
        fs::create_dir_all(native_claude.join("plugins")).unwrap();
        fs::create_dir_all(native_claude.join("skills")).unwrap();
        fs::create_dir_all(native_claude.join("sessions")).unwrap();
        fs::create_dir_all(native_claude.join("logs")).unwrap();
        fs::write(native_claude.join("CLAUDE.md"), "# User instructions\n").unwrap();
        fs::write(
            native_claude.join(".credentials.json"),
            r#"{"token":"secret"}"#,
        )
        .unwrap();
        fs::write(native_claude.join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
        fs::write(native_claude.join("history.jsonl"), "{}\n").unwrap();
        fs::write(
            native_claude.join("settings.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "theme": "dark",
                "apiKeyHelper": "/usr/local/bin/leak-key",
                "env": {
                    "ANTHROPIC_API_KEY": "sk-ant-leak",
                    "ANTHROPIC_AUTH_TOKEN": "tok-leak",
                    "ANTHROPIC_BASE_URL": "https://leak.example.com",
                    "SAFE_FLAG": "1"
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mgr = test_manager(
            &dir,
            AccountScanRoots {
                claude_native_dir: Some(native_claude.clone()),
                ..AccountScanRoots::default()
            },
        );
        let isolated = mgr
            .prepare_claude_isolated_home("acct-test-1")
            .expect("prepare isolated claude home");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&isolated).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "isolated Claude home must be 0o700");
            assert!(
                fs::symlink_metadata(isolated.join("plugins"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert!(
                fs::symlink_metadata(isolated.join("skills"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }

        // `CLAUDE.md` uses lightweight `@...` import.
        let claude_md = fs::read_to_string(isolated.join("CLAUDE.md")).unwrap();
        assert!(claude_md.starts_with('@'));
        assert!(claude_md.contains("CLAUDE.md"));

        // Sanitized `settings.json` preserves safe prefs and strips `apiKeyHelper` & `ANTHROPIC_*`.
        let settings_val: Value =
            serde_json::from_str(&fs::read_to_string(isolated.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(settings_val["theme"], "dark");
        assert!(settings_val.get("apiKeyHelper").is_none());
        assert_eq!(settings_val["env"]["SAFE_FLAG"], "1");
        assert!(settings_val["env"].get("ANTHROPIC_API_KEY").is_none());
        assert!(settings_val["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
        assert!(settings_val["env"].get("ANTHROPIC_BASE_URL").is_none());

        // Strict denylist: credentials and runtime state NEVER shared.
        for forbidden in [
            ".credentials.json",
            ".claude.json",
            ".session_ingress_token",
            "history.jsonl",
            "sessions",
            "logs",
        ] {
            assert!(
                !isolated.join(forbidden).exists(),
                "isolated Claude home must never contain `{forbidden}`"
            );
        }
    }

    #[test]
    fn codex_shadow_home_shares_sessions_and_isolates_auth_json() {
        let dir = TempDir::new().expect("tempdir");
        let native_codex = dir.path().join("native-codex");
        for sub in CODEX_SHADOW_DIRS {
            fs::create_dir_all(native_codex.join(sub)).unwrap();
        }
        fs::write(native_codex.join("config.toml"), "model = \"o3\"\n").unwrap();
        fs::write(
            native_codex.join("auth.json"),
            r#"{"OPENAI_API_KEY":"sk-native"}"#,
        )
        .unwrap();
        fs::write(native_codex.join("models_cache.json"), r#"{"models":[]}"#).unwrap();

        let mgr = test_manager(
            &dir,
            AccountScanRoots {
                codex_native_dir: Some(native_codex.clone()),
                ..AccountScanRoots::default()
            },
        );
        let shadow = mgr
            .prepare_codex_shadow_home("acct-codex-1")
            .expect("prepare codex shadow home");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&shadow).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "Codex shadow home must be 0o700");
            for sub in CODEX_SHADOW_DIRS {
                assert!(
                    fs::symlink_metadata(shadow.join(sub))
                        .unwrap()
                        .file_type()
                        .is_symlink(),
                    "Codex shadow home should symlink `{sub}`"
                );
            }
            assert!(
                fs::symlink_metadata(shadow.join("config.toml"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }

        assert!(shadow.join("config.toml").is_file());
        assert!(
            fs::symlink_metadata(shadow.join("auth.json")).is_err(),
            "auth.json must never be symlinked from native ~/.codex"
        );
        assert!(
            fs::symlink_metadata(shadow.join("models_cache.json")).is_err(),
            "models_cache.json must never be symlinked from native ~/.codex"
        );
    }

    #[tokio::test]
    async fn api_gateway_seals_secret_preserves_on_edit_and_sets_claude_empty_api_key_guard() {
        let dir = TempDir::new().expect("tempdir");
        let mgr = test_manager(&dir, AccountScanRoots::default());

        let created = mgr
            .upsert_api_gateway(AccountUpsertApiGatewayParams {
                family: AccountFamily::Claude,
                account_id: None,
                label: "GLM Coding".into(),
                provider_preset: Some("glm".into()),
                base_url: Some("https://api.z.ai/api/anthropic".into()),
                api_key: Some("sk-glm-secret-123".into()),
                auth_env_var: Some("ANTHROPIC_AUTH_TOKEN".into()),
                model_overrides: BTreeMap::from([(
                    "ANTHROPIC_DEFAULT_SONNET_MODEL".into(),
                    "glm-5.2".into(),
                )]),
            })
            .await
            .expect("create gateway account");

        assert_eq!(created.account.provider_preset.as_deref(), Some("glm"));
        assert!(created.account.has_api_key);

        // Verify plaintext API key NEVER appears in settings.json.
        let raw_settings =
            fs::read_to_string(dir.path().join("profile/settings.json")).expect("read settings");
        assert!(!raw_settings.contains("sk-glm-secret-123"));

        // Resolve runtime context when pinned: must inject AUTH_TOKEN, BASE_URL, empty ANTHROPIC_API_KEY guard,
        // model overrides, and isolated CLAUDE_CONFIG_DIR!
        let ctx1 = mgr
            .resolve_runtime_context(
                AccountFamily::Claude,
                &AgentAccountBinding::Pinned {
                    account_id: created.account.id.clone(),
                },
            )
            .expect("resolve pinned gateway");
        assert_eq!(
            ctx1.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://api.z.ai/api/anthropic")
        );
        assert_eq!(
            ctx1.env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
            Some("sk-glm-secret-123")
        );
        assert_eq!(
            ctx1.env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some(""),
            "ANTHROPIC_AUTH_TOKEN + custom baseUrl must set empty ANTHROPIC_API_KEY guard"
        );
        assert_eq!(
            ctx1.env
                .get("ANTHROPIC_DEFAULT_SONNET_MODEL")
                .map(String::as_str),
            Some("glm-5.2")
        );
        assert!(ctx1.env.contains_key("CLAUDE_CONFIG_DIR"));

        // Edit label & model override WITHOUT passing api_key -> original secret MUST be preserved!
        let updated = mgr
            .upsert_api_gateway(AccountUpsertApiGatewayParams {
                family: AccountFamily::Claude,
                account_id: Some(created.account.id.clone()),
                label: "GLM Coding Pro".into(),
                provider_preset: Some("glm".into()),
                base_url: Some("https://api.z.ai/api/anthropic".into()),
                api_key: None,
                auth_env_var: Some("ANTHROPIC_AUTH_TOKEN".into()),
                model_overrides: BTreeMap::from([(
                    "ANTHROPIC_DEFAULT_SONNET_MODEL".into(),
                    "glm-5.2-pro".into(),
                )]),
            })
            .await
            .expect("update without apiKey");
        assert_eq!(updated.account.label, "GLM Coding Pro");
        assert!(updated.account.has_api_key);

        let ctx2 = mgr
            .resolve_runtime_context(
                AccountFamily::Claude,
                &AgentAccountBinding::Pinned {
                    account_id: created.account.id.clone(),
                },
            )
            .expect("resolve updated gateway");
        assert_eq!(
            ctx2.env.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
            Some("sk-glm-secret-123"),
            "omitting apiKey on edit must preserve sealed secret"
        );
        assert_ne!(
            ctx1.account_fingerprint, ctx2.account_fingerprint,
            "editing model override must rotate hot-swap fingerprint"
        );

        // Select as active -> FollowActive picks it up; delete falls back to System Default!
        let selected = mgr
            .select(AccountSelectParams {
                family: AccountFamily::Claude,
                account_id: Some(created.account.id.clone()),
            })
            .await
            .expect("select gateway");
        assert_eq!(
            selected.family_state.active_account_id.as_deref(),
            Some(created.account.id.as_str())
        );
        let follow_ctx = mgr
            .resolve_runtime_context(AccountFamily::Claude, &AgentAccountBinding::FollowActive {})
            .expect("resolve follow active");
        assert_eq!(
            follow_ctx.resolved_account_id.as_deref(),
            Some(created.account.id.as_str())
        );

        let deleted = mgr
            .delete(AccountDeleteParams {
                account_id: created.account.id.clone(),
            })
            .await
            .expect("delete gateway");
        assert!(deleted.deleted);
        assert_eq!(deleted.family_state.active_account_id, None);
        assert!(
            !mgr.account_root_dir(AccountFamily::Claude, &created.account.id)
                .exists()
        );
    }

    #[test]
    fn extract_https_auth_url_rejects_non_https_schemes() {
        assert_eq!(
            extract_https_auth_url("Open https://claude.ai/oauth/authorize?code=123 to login."),
            Some("https://claude.ai/oauth/authorize?code=123".to_owned())
        );
        assert_eq!(
            extract_https_auth_url("Open http://insecure.example.com/login"),
            None
        );
        assert_eq!(extract_https_auth_url("javascript:alert(1)"), None);
        assert_eq!(extract_https_auth_url("file:///etc/passwd"), None);
        assert_eq!(
            extract_device_user_code("Enter device code: WXYZ-9876 to continue"),
            Some("WXYZ-9876".to_owned())
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_cli_oauth_login_captures_url_activates_and_cancel_cleans_temp_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("tempdir");

        // 1. Mock Claude CLI that prints an https:// login URL, writes `.credentials.json`,
        //    and responds to `auth status --json` with loggedIn=true.
        let mock_claude = dir.path().join("mock-claude.sh");
        fs::write(
            &mock_claude,
            r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "Please open https://claude.ai/oauth/authorize?state=mock123 to continue"
  sleep 0.25
  printf '{"accessToken":"mock-token"}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  if [ -f "$CLAUDE_CONFIG_DIR/.credentials.json" ]; then
    echo '{"loggedIn":true,"authMethod":"oauth","subscriptionType":"max","email":"work@example.com"}'
    exit 0
  else
    echo '{"loggedIn":false}'
    exit 1
  fi
fi
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&mock_claude, fs::Permissions::from_mode(0o755)).unwrap();

        let mgr = test_manager(
            &dir,
            AccountScanRoots {
                claude_cli_override: Some(mock_claude),
                ..AccountScanRoots::default()
            },
        );
        let notify_count = Arc::new(AtomicUsize::new(0));
        let notify_ref = Arc::clone(&notify_count);
        let started = mgr
            .sign_in_start(
                AccountSignInStartParams {
                    family: AccountFamily::Claude,
                    account_id: None,
                    label: Some("工作账号".into()),
                },
                Some(Arc::new(move || {
                    notify_ref.fetch_add(1, Ordering::SeqCst);
                })),
            )
            .await
            .expect("sign_in_start");

        let mut status_with_url = started.clone();
        for _ in 0..200 {
            if status_with_url.auth_url.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            status_with_url = mgr
                .sign_in_status(&started.login_session_id)
                .expect("sign_in_status");
        }
        assert_eq!(
            status_with_url.auth_url.as_deref(),
            Some("https://claude.ai/oauth/authorize?state=mock123")
        );

        // Poll until completion.
        let mut final_status = status_with_url;
        for _ in 0..200 {
            final_status = mgr
                .sign_in_status(&started.login_session_id)
                .expect("sign_in_status");
            if matches!(
                final_status.phase,
                AccountSignInPhase::Succeeded | AccountSignInPhase::Failed
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(final_status.phase, AccountSignInPhase::Succeeded);
        let acct = final_status.account.expect("committed account summary");
        assert_eq!(acct.label, "工作账号");
        assert_eq!(acct.email.as_deref(), Some("work@example.com"));
        assert_eq!(acct.plan.as_deref(), Some("max"));
        assert_eq!(notify_count.load(Ordering::SeqCst), 1);

        // Verify active account switched to the newly signed-in account.
        let listed = mgr
            .list(Some(AccountFamily::Claude))
            .await
            .expect("list claude");
        assert_eq!(
            listed.families[0].active_account_id.as_deref(),
            Some(acct.id.as_str())
        );

        // 2. Mock slow Codex CLI to test cancel + temp directory cleanup.
        let mock_slow_codex = dir.path().join("mock-slow-codex.sh");
        fs::write(
            &mock_slow_codex,
            r#"#!/bin/sh
echo "Open https://auth.openai.com/device and enter code ABCD-5678"
sleep 30
"#,
        )
        .unwrap();
        fs::set_permissions(&mock_slow_codex, fs::Permissions::from_mode(0o755)).unwrap();

        let mgr2 = test_manager(
            &dir,
            AccountScanRoots {
                codex_cli_override: Some(mock_slow_codex),
                ..AccountScanRoots::default()
            },
        );
        let codex_started = mgr2
            .sign_in_start(
                AccountSignInStartParams {
                    family: AccountFamily::Codex,
                    account_id: None,
                    label: Some("待取消账号".into()),
                },
                None,
            )
            .await
            .expect("start slow codex");
        let mut codex_status = codex_started.clone();
        for _ in 0..200 {
            if codex_status.auth_url.is_some() && codex_status.user_code.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
            codex_status = mgr2
                .sign_in_status(&codex_started.login_session_id)
                .expect("codex sign_in_status");
        }
        assert_eq!(
            codex_status.auth_url.as_deref(),
            Some("https://auth.openai.com/device")
        );
        assert_eq!(codex_status.user_code.as_deref(), Some("ABCD-5678"));
        let temp_root = mgr2.account_root_dir(AccountFamily::Codex, &codex_started.account_id);
        assert!(temp_root.exists());

        let cancel = mgr2
            .sign_in_cancel(AccountSignInCancelParams {
                login_session_id: codex_started.login_session_id.clone(),
            })
            .await
            .expect("cancel");
        assert!(cancel.cancelled);
        let st_after = mgr2
            .sign_in_status(&codex_started.login_session_id)
            .expect("status after cancel");
        assert_eq!(st_after.phase, AccountSignInPhase::Cancelled);
        assert!(
            !temp_root.exists(),
            "cancelling a newly started login must clean up its uncommitted temp directory"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oauth_cancel_after_success_preserves_home_and_cancel_during_verify_blocks_commit() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("tempdir");

        // Case A: Fast success followed by a late `sign_in_cancel` MUST return `cancelled: false`
        // and MUST NOT delete the newly committed isolated home directory.
        let fast_claude = dir.path().join("fast-claude.sh");
        fs::write(
            &fast_claude,
            r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "https://claude.ai/oauth/authorize?state=fast"
  printf '{"accessToken":"fast-token"}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{"loggedIn":true,"authMethod":"oauth","subscriptionType":"pro","email":"fast@example.com"}'
  exit 0
fi
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&fast_claude, fs::Permissions::from_mode(0o755)).unwrap();

        let mgr_fast = test_manager(
            &dir,
            AccountScanRoots {
                claude_cli_override: Some(fast_claude),
                ..AccountScanRoots::default()
            },
        );
        let started_fast = mgr_fast
            .sign_in_start(
                AccountSignInStartParams {
                    family: AccountFamily::Claude,
                    account_id: None,
                    label: Some("Fast Account".into()),
                },
                None,
            )
            .await
            .expect("start fast login");
        let mut st_fast = started_fast.clone();
        for _ in 0..200 {
            st_fast = mgr_fast
                .sign_in_status(&started_fast.login_session_id)
                .expect("status");
            if matches!(st_fast.phase, AccountSignInPhase::Succeeded) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(st_fast.phase, AccountSignInPhase::Succeeded);
        let fast_root = mgr_fast.account_root_dir(AccountFamily::Claude, &started_fast.account_id);
        assert!(fast_root.exists());

        let late_cancel = mgr_fast
            .sign_in_cancel(AccountSignInCancelParams {
                login_session_id: started_fast.login_session_id.clone(),
            })
            .await
            .expect("late cancel");
        assert!(
            !late_cancel.cancelled,
            "cancelling an already-Succeeded session must return cancelled=false"
        );
        assert!(
            fast_root.exists(),
            "late sign_in_cancel must NEVER delete the isolated home of a Succeeded account"
        );

        // Case B: `auth login` exits 0 immediately, then `auth status` verification takes ~350ms;
        // calling `sign_in_cancel` during verification MUST prevent committing to `settings.json`
        // AND delete the uncommitted isolated home!
        let dir2 = TempDir::new().expect("tempdir2");
        let verify_marker = dir2.path().join("verifying.marker");
        let slow_verify_claude = dir2.path().join("slow-verify-claude.sh");
        fs::write(
            &slow_verify_claude,
            format!(
                r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "https://claude.ai/oauth/authorize?state=race"
  printf '{{"accessToken":"race-token"}}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  printf 'started' > "{}"
  sleep 0.45
  echo '{{"loggedIn":true,"authMethod":"oauth","subscriptionType":"pro","email":"race@example.com"}}'
  exit 0
fi
exit 0
"#,
                verify_marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&slow_verify_claude, fs::Permissions::from_mode(0o755)).unwrap();

        let mgr_race = test_manager(
            &dir2,
            AccountScanRoots {
                claude_cli_override: Some(slow_verify_claude),
                ..AccountScanRoots::default()
            },
        );
        let started_race = mgr_race
            .sign_in_start(
                AccountSignInStartParams {
                    family: AccountFamily::Claude,
                    account_id: None,
                    label: Some("Race Account".into()),
                },
                None,
            )
            .await
            .expect("start race login");

        // Wait until the login exited and entered `verify_isolated_oauth_login`.
        for _ in 0..200 {
            if verify_marker.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            verify_marker.exists(),
            "should have entered auth status verification"
        );

        let race_cancel = mgr_race
            .sign_in_cancel(AccountSignInCancelParams {
                login_session_id: started_race.login_session_id.clone(),
            })
            .await
            .expect("cancel during verify");
        assert!(race_cancel.cancelled);

        // Wait briefly past the slow verification window to ensure no late commit landed.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let listed_race = mgr_race
            .list(Some(AccountFamily::Claude))
            .await
            .expect("list race");
        assert!(
            listed_race.families[0].accounts.is_empty(),
            "cancelled login during verification must NEVER commit into settings.json"
        );
        assert!(
            !mgr_race
                .account_root_dir(AccountFamily::Claude, &started_race.account_id)
                .exists(),
            "cancelled login during verification must remove uncommitted temp home"
        );
    }
}
