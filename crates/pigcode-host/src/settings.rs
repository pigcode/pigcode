//! Atomic `settings.json` persistence and corruption recovery.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use tracing::warn;

use crate::config::{
    ConfigError, HOST_SETTINGS_FILE_NAME, ensure_profile_dir, sync_parent_dir,
    tighten_private_file_permissions, write_private_file_atomic,
};

/// Canonical filename for host settings inside `profileDir`.
pub const SETTINGS_FILE_NAME: &str = HOST_SETTINGS_FILE_NAME;

/// Top-level `settings.json` key for the `local:v1:`-sealed host Noise static private key seed.
pub const KEY_HOST_IDENTITY: &str = "host.identity";

/// Top-level `settings.json` key for the user-visible host display name.
pub const KEY_HOST_NAME: &str = "host.name";

/// Top-level `settings.json` key for the persisted relay connection settings.
pub const KEY_RELAY_CONNECTION: &str = "relay.connection";

/// Top-level `settings.json` key for paired device records.
pub const KEY_DEVICES: &str = "devices";

/// Top-level `settings.json` key for configured cross-agent subagent role presets (`Settings -> 子代理`).
pub const KEY_SUBAGENT_PROFILES: &str = "delegation.subagents";

/// Built-in ZCode-aligned subagent role presets shipped out of the box.
#[must_use]
pub fn builtin_subagent_profiles() -> Vec<pigcode_protocol::SubagentProfile> {
    vec![
        pigcode_protocol::SubagentProfile {
            id: "explore".to_owned(),
            name: "Explore".to_owned(),
            description: "只读代码探索：快速搜索目录结构、追踪调用链、梳理上下文与风险，绝不修改文件。".to_owned(),
            system_prompt: "You are a read-only Explore subagent. Rapidly inspect files, trace call graphs, and gather concrete code evidence with file paths and line numbers. NEVER modify, create, or delete files, and NEVER call ExitPlanMode or write plan files; return a concise, structured summary directly in your final response.".to_owned(),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: "shared".to_owned(),
            read_only: true,
            permission_mode: Some("plan".to_owned()),
            allowed_tools: vec!["Read".to_owned(), "Grep".to_owned(), "Glob".to_owned()],
            enabled: true,
            builtin: true,
        },
        pigcode_protocol::SubagentProfile {
            id: "reviewer".to_owned(),
            name: "Reviewer".to_owned(),
            description: "只读代码审查：检查正确性、边界条件、并发安全、性能与可维护性，按严重度分级给出修复建议。".to_owned(),
            system_prompt: "You are a read-only code Reviewer subagent. Audit correctness, edge cases, concurrency/security bugs, performance bottlenecks, and missing tests. NEVER modify files, and NEVER call ExitPlanMode or write plan files; report findings ordered by severity with exact line numbers and concise fix suggestions directly in your final response.".to_owned(),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: "shared".to_owned(),
            read_only: true,
            permission_mode: Some("plan".to_owned()),
            allowed_tools: vec!["Read".to_owned(), "Grep".to_owned(), "Glob".to_owned()],
            enabled: true,
            builtin: true,
        },
        pigcode_protocol::SubagentProfile {
            id: "general".to_owned(),
            name: "General".to_owned(),
            description: "通用执行子代理：独立完成功能实现、重构、测试补全与问题修复，默认使用隔离 Git Worktree。".to_owned(),
            system_prompt: "You are an autonomous General subagent. Implement the assigned subtask cleanly, run relevant verification tests, keep changes focused on your scope, and return a clear summary of edits and verification results.".to_owned(),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: "worktree".to_owned(),
            read_only: false,
            permission_mode: None,
            allowed_tools: Vec::new(),
            enabled: true,
            builtin: true,
        },
    ]
}

/// Relay connection configuration stored under `settings.json["relay.connection"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayConnectionSetting {
    pub url: String,
    pub sealed_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_revision: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Forward-compatible JSON object representation of `<profileDir>/settings.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsDocument {
    entries: Map<String, Value>,
}

impl SettingsDocument {
    /// Creates an empty settings document (`{}`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Map::new(),
        }
    }

    /// Wraps an existing JSON object map.
    #[must_use]
    pub fn from_map(entries: Map<String, Value>) -> Self {
        Self { entries }
    }

    /// Borrows the underlying JSON object map.
    #[must_use]
    pub fn as_map(&self) -> &Map<String, Value> {
        &self.entries
    }

    /// Mutably borrows the underlying JSON object map.
    pub fn as_map_mut(&mut self) -> &mut Map<String, Value> {
        &mut self.entries
    }

    /// Consumes the document and returns the underlying JSON object map.
    #[must_use]
    pub fn into_map(self) -> Map<String, Value> {
        self.entries
    }

    /// Returns `true` when the settings object has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of top-level keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if `key` exists at the top level.
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Gets a raw JSON value by top-level key.
    #[must_use]
    pub fn get_raw(&self, key: &str) -> Option<&Value> {
        self.entries.get(key)
    }

    /// Sets a raw JSON value for a top-level key.
    pub fn set_raw(&mut self, key: impl Into<String>, value: Value) {
        self.entries.insert(key.into(), value);
    }

    /// Removes a top-level key and returns its previous value, if any.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.entries.remove(key)
    }

    /// Deserializes a typed value stored under `key`.
    pub fn get_typed<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>, SettingsError> {
        let Some(value) = self.entries.get(key) else {
            return Ok(None);
        };
        let parsed = serde_json::from_value(value.clone()).map_err(|source| {
            SettingsError::InvalidField {
                key: key.to_owned(),
                source,
            }
        })?;
        Ok(Some(parsed))
    }

    /// Serializes a typed value and stores it under `key`.
    pub fn set_typed<T: Serialize>(
        &mut self,
        key: impl Into<String>,
        value: &T,
    ) -> Result<(), SettingsError> {
        let key_str = key.into();
        let json_value =
            serde_json::to_value(value).map_err(|source| SettingsError::SerializeField {
                key: key_str.clone(),
                source,
            })?;
        self.entries.insert(key_str, json_value);
        Ok(())
    }

    /// Reads `settings.json["host.name"]`.
    pub fn host_name(&self) -> Result<Option<String>, SettingsError> {
        self.get_typed(KEY_HOST_NAME)
    }

    /// Writes `settings.json["host.name"]`.
    pub fn set_host_name(&mut self, name: impl Into<String>) {
        self.set_raw(KEY_HOST_NAME, Value::String(name.into()));
    }

    /// Reads the `local:v1:`-sealed host Noise static private key seed from `settings.json["host.identity"]`.
    pub fn host_identity_sealed(&self) -> Result<Option<String>, SettingsError> {
        self.get_typed(KEY_HOST_IDENTITY)
    }

    /// Writes the `local:v1:`-sealed host Noise static private key seed to `settings.json["host.identity"]`.
    pub fn set_host_identity_sealed(&mut self, sealed: impl Into<String>) {
        self.set_raw(KEY_HOST_IDENTITY, Value::String(sealed.into()));
    }

    /// Reads `settings.json["relay.connection"]`.
    pub fn relay_connection(&self) -> Result<Option<RelayConnectionSetting>, SettingsError> {
        self.get_typed(KEY_RELAY_CONNECTION)
    }

    /// Writes `settings.json["relay.connection"]`.
    pub fn set_relay_connection(
        &mut self,
        connection: &RelayConnectionSetting,
    ) -> Result<(), SettingsError> {
        self.set_typed(KEY_RELAY_CONNECTION, connection)
    }

    /// Removes `settings.json["relay.connection"]`.
    pub fn clear_relay_connection(&mut self) {
        self.remove(KEY_RELAY_CONNECTION);
    }

    /// Reads merged subagent role presets (built-in presets overlaid with any saved customizations
    /// plus user-created custom subagent profiles).
    pub fn subagent_profiles(
        &self,
    ) -> Result<Vec<pigcode_protocol::SubagentProfile>, SettingsError> {
        let saved: Vec<pigcode_protocol::SubagentProfile> =
            self.get_typed(KEY_SUBAGENT_PROFILES)?.unwrap_or_default();
        let mut by_id: std::collections::HashMap<String, pigcode_protocol::SubagentProfile> = saved
            .into_iter()
            .map(|p| (p.id.to_ascii_lowercase(), p))
            .collect();

        let mut merged = Vec::new();
        for mut builtin in builtin_subagent_profiles() {
            let key = builtin.id.to_ascii_lowercase();
            if let Some(mut custom) = by_id.remove(&key) {
                custom.id = builtin.id;
                custom.builtin = true;
                merged.push(custom);
            } else {
                builtin.builtin = true;
                merged.push(builtin);
            }
        }
        let mut extras: Vec<pigcode_protocol::SubagentProfile> = by_id
            .into_values()
            .map(|mut p| {
                p.builtin = false;
                p
            })
            .collect();
        extras.sort_by_key(|a| a.name.to_ascii_lowercase());
        merged.extend(extras);
        Ok(merged)
    }

    /// Persists the explicit list of customized/user-defined subagent profiles.
    pub fn set_subagent_profiles(
        &mut self,
        profiles: &[pigcode_protocol::SubagentProfile],
    ) -> Result<(), SettingsError> {
        self.set_typed(KEY_SUBAGENT_PROFILES, &profiles)
    }
}

/// Result returned when loading `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsLoadOutcome {
    pub document: SettingsDocument,
    /// Present when an unreadable or non-object `settings.json` was quarantined to
    /// `settings.json.corrupt-<unix_ms>` and safely rebuilt as `{}`.
    pub recovered_corrupt_path: Option<PathBuf>,
}

/// Errors produced by atomic `settings.json` persistence or typed field access.
#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("failed to prepare settings directory: {0}")]
    Config(#[from] ConfigError),
    #[error("failed to read or write `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to serialize settings document: {0}")]
    SerializeDocument(#[source] serde_json::Error),
    #[error("settings field `{key}` failed to deserialize: {source}")]
    InvalidField {
        key: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("settings field `{key}` failed to serialize: {source}")]
    SerializeField {
        key: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("unable to allocate unique corrupt backup path for `{path}`")]
    CorruptBackupExhausted { path: PathBuf },
}

// The desktop bridge, transport and host construct independent handles.
// A gate on each handle (or an atomic rename alone) still loses sibling keys.
fn file_gate(path: &Path) -> Arc<Mutex<()>> {
    static GATES: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> =
        LazyLock::new(Mutex::default);
    let key = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .zip(path.file_name())
        .map(|(parent, name)| parent.join(name))
        .unwrap_or_else(|| path.to_owned());
    let mut gates = GATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    gates.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = gates.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let gate = Arc::new(Mutex::new(()));
    gates.insert(key, Arc::downgrade(&gate));
    gate
}

/// Atomic file store for `<profileDir>/settings.json`.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
    gate: Arc<Mutex<()>>,
}

impl SettingsStore {
    /// Targets `<profile_dir>/settings.json`.
    #[must_use]
    pub fn in_profile_dir(profile_dir: &Path) -> Self {
        Self::from_path(profile_dir.join(SETTINGS_FILE_NAME))
    }

    /// Targets an explicit settings file path.
    #[must_use]
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            gate: file_gate(&path),
            path,
        }
    }

    /// Returns the settings file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads `settings.json`.
    ///
    /// - If missing, returns an empty [`SettingsDocument`] without error.
    /// - If corrupt JSON or a non-object root value, quarantines the broken file as
    ///   `settings.json.corrupt-<unix_ms>` and atomically rebuilds `settings.json` as `{}`.
    pub fn load(&self) -> Result<SettingsLoadOutcome, SettingsError> {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.load_locked()
    }

    fn load_locked(&self) -> Result<SettingsLoadOutcome, SettingsError> {
        let raw = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(SettingsLoadOutcome {
                    document: SettingsDocument::new(),
                    recovered_corrupt_path: None,
                });
            }
            Err(source) => {
                return Err(SettingsError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        };

        match serde_json::from_slice::<Value>(&raw) {
            Ok(Value::Object(map)) => {
                if let Err(err) = tighten_private_file_permissions(&self.path) {
                    warn!(
                        path = %self.path.display(),
                        error = %err,
                        "failed to tighten settings.json permissions to 0o600"
                    );
                }
                Ok(SettingsLoadOutcome {
                    document: SettingsDocument::from_map(map),
                    recovered_corrupt_path: None,
                })
            }
            Ok(other) => {
                let reason = format!("expected JSON object root, found {}", json_kind(&other));
                self.quarantine_and_rebuild(&reason)
            }
            Err(err) => {
                let reason = format!("invalid JSON: {err}");
                self.quarantine_and_rebuild(&reason)
            }
        }
    }

    /// Atomically persists `document` using a same-directory temp file (`0o600` + `sync_all()`)
    /// followed by atomic `rename`.
    pub fn save(&self, document: &SettingsDocument) -> Result<(), SettingsError> {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.save_locked(document)
    }

    fn save_locked(&self, document: &SettingsDocument) -> Result<(), SettingsError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_profile_dir(parent)?;
        }

        let mut bytes = serde_json::to_vec_pretty(&Value::Object(document.entries.clone()))
            .map_err(SettingsError::SerializeDocument)?;
        bytes.push(b'\n');

        write_private_file_atomic(&self.path, &bytes).map_err(|source| SettingsError::Io {
            path: self.path.clone(),
            source,
        })
    }

    /// Loads `settings.json` (recovering if corrupt), applies `mutate`, and atomically saves.
    pub fn update<F, R>(&self, mutate: F) -> Result<(R, Option<PathBuf>), SettingsError>
    where
        F: FnOnce(&mut SettingsDocument) -> R,
    {
        self.try_update(|doc| Ok(mutate(doc)))
    }

    /// Compare and patch under the same per-profile gate. A rejected patch
    /// does not run the mutation or replace a valid settings file.
    pub fn update_if(
        &self,
        matches: impl FnOnce(&SettingsDocument) -> bool,
        mutate: impl FnOnce(&mut SettingsDocument),
    ) -> Result<bool, SettingsError> {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut outcome = self.load_locked()?;
        if !matches(&outcome.document) {
            return Ok(false);
        }
        mutate(&mut outcome.document);
        self.save_locked(&outcome.document)?;
        Ok(true)
    }

    /// Apply a fallible patch under the same per-profile gate used by every
    /// writer. Failed patches leave the whole document untouched.
    pub fn try_update<R>(
        &self,
        mutate: impl FnOnce(&mut SettingsDocument) -> Result<R, SettingsError>,
    ) -> Result<(R, Option<PathBuf>), SettingsError> {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut outcome = self.load_locked()?;
        let result = mutate(&mut outcome.document)?;
        self.save_locked(&outcome.document)?;
        Ok((result, outcome.recovered_corrupt_path))
    }

    fn quarantine_and_rebuild(&self, reason: &str) -> Result<SettingsLoadOutcome, SettingsError> {
        let backup_path = self.allocate_corrupt_backup_link()?;
        let empty = SettingsDocument::new();
        self.save_locked(&empty)?;
        sync_parent_dir(&backup_path);

        warn!(
            settings_path = %self.path.display(),
            backup_path = %backup_path.display(),
            reason,
            "quarantined corrupt settings.json and rebuilt empty object"
        );

        Ok(SettingsLoadOutcome {
            document: empty,
            recovered_corrupt_path: Some(backup_path),
        })
    }

    fn allocate_corrupt_backup_link(&self) -> Result<PathBuf, SettingsError> {
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        let file_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(SETTINGS_FILE_NAME);
        let ts_ms = Utc::now().timestamp_millis();

        for suffix in 0..1000u32 {
            let backup_name = if suffix == 0 {
                format!("{file_name}.corrupt-{ts_ms}")
            } else {
                format!("{file_name}.corrupt-{ts_ms}-{suffix}")
            };
            let candidate = parent.join(backup_name);

            match fs::hard_link(&self.path, &candidate) {
                Ok(()) => {
                    if let Err(err) = tighten_private_file_permissions(&candidate) {
                        warn!(
                            path = %candidate.display(),
                            error = %err,
                            "failed to tighten corrupt backup permissions to 0o600"
                        );
                    }
                    return Ok(candidate);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => {
                    // Fallback when hard_link is unsupported on the underlying filesystem.
                    if candidate.exists() {
                        continue;
                    }
                    fs::rename(&self.path, &candidate).map_err(|source| SettingsError::Io {
                        path: candidate.clone(),
                        source,
                    })?;
                    if let Err(err) = tighten_private_file_permissions(&candidate) {
                        warn!(
                            path = %candidate.display(),
                            error = %err,
                            "failed to tighten corrupt backup permissions to 0o600"
                        );
                    }
                    return Ok(candidate);
                }
            }
        }

        Err(SettingsError::CorruptBackupExhausted {
            path: self.path.clone(),
        })
    }
}

/// Convenience helper to load `<profile_dir>/settings.json`.
pub fn load_settings(profile_dir: &Path) -> Result<SettingsLoadOutcome, SettingsError> {
    SettingsStore::in_profile_dir(profile_dir).load()
}

/// Convenience helper to atomically save `<profile_dir>/settings.json`.
pub fn save_settings(profile_dir: &Path, document: &SettingsDocument) -> Result<(), SettingsError> {
    SettingsStore::in_profile_dir(profile_dir).save(document)
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
