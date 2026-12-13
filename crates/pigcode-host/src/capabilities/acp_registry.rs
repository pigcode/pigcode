//! Official ACP Registry client, cache manager, and verified distribution installer
//! (RFC 05 §4.2).
//!
//! - Fetches `https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json` (overridable
//!   via `PIGCODE_ACP_REGISTRY_URL`) through [`crate::capabilities::send_http_request`].
//! - Maintains a 15-minute in-memory + `<profileDir>/cache/acp-registry.json` (`0o600`) cache
//!   with stale offline fallback (`fromCache: true` + `warning`).
//! - Resolves Host OS/arch distribution targets (`darwin-aarch64`, `darwin-x86_64`,
//!   `linux-x86_64`, `linux-aarch64`, `windows-x86_64`, `windows-aarch64`) across `binary`,
//!   `npx`, and `uvx`.
//! - Enforces HTTPS-only binary downloads (allowing loopback `http://` only when a custom test
//!   registry URL is explicitly configured), `512 MiB` download cap, **mandatory constant-time
//!   SHA-256 verification** (fail closed on missing or mismatched hash), zip-slip and
//!   symlink-escape safe `.tar.gz` / `.zip` extraction, Unix `0o755` entrypoint permissions,
//!   atomic placement under `<profileDir>/acp-registry/<id>/<version>/`, and clean uninstall.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use flate2::read::GzDecoder;
use hyper::Method;
use pigcode_protocol::domain::{AcpDistributionKind, AcpRegistryEntry};
use pigcode_protocol::methods::AcpRegistryListResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tar::{Archive, EntryType};
use thiserror::Error;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;
use zip::ZipArchive;

use crate::agents::acp::catalog::resolve_executable;
use crate::capabilities::{CapabilityInfraError, send_http_request};
use crate::config::{
    ConfigError, build_augmented_path, default_extra_path_dirs, ensure_private_dir,
    tighten_private_file_permissions, write_private_file_atomic,
};

/// Default official ACP Registry catalog URL (RFC 05 §4.2).
pub const DEFAULT_ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// Environment variable overriding [`DEFAULT_ACP_REGISTRY_URL`] for mirrors and tests.
pub const ENV_ACP_REGISTRY_URL: &str = "PIGCODE_ACP_REGISTRY_URL";

/// Default cache TTL for the fetched ACP Registry catalog (15 minutes, RFC 05 §4.2).
pub const ACP_REGISTRY_CACHE_TTL: Duration = Duration::from_secs(15 * 60);

/// Maximum `registry.json` response size accepted from the Registry endpoint (`8 MiB`).
pub const MAX_REGISTRY_JSON_BYTES: usize = 8 * 1024 * 1024;

/// Hard maximum archive download size for `binary` distributions (`512 MiB`, RFC 05 §4.2).
pub const MAX_BINARY_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;

/// Hard cumulative decompression cap across all extracted files (`1 GiB`, zip-bomb guard).
pub const MAX_EXTRACTED_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum number of entries permitted inside a single registry archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 8_192;

/// Subdirectory under `<profileDir>` storing installed `binary` registry distributions.
pub const ACP_REGISTRY_DIR_NAME: &str = "acp-registry";

/// Cache subdirectory under `<profileDir>`.
const CACHE_DIR_NAME: &str = "cache";

/// Disk cache filename under `<profileDir>/cache/`.
const CACHE_FILE_NAME: &str = "acp-registry.json";

/// Maximum length of a validated registry ID or version path segment.
const MAX_SEGMENT_LEN: usize = 128;

/// Maximum byte length of a symlink target inside a `.zip` archive.
const MAX_SYMLINK_TARGET_BYTES: usize = 4 * 1024;

/// Default timeout for fetching `registry.json`.
const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Default timeout for downloading a binary distribution archive.
const DEFAULT_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

/// Errors emitted by [`AcpRegistryManager`].
#[derive(Debug, Error)]
pub enum AcpRegistryError {
    #[error("invalid ACP registry parameter: {0}")]
    InvalidParams(String),

    #[error("ACP registry entry `{0}` not found")]
    NotFound(String),

    #[error("ACP registry entry `{id}` is not supported on platform `{platform}`")]
    UnsupportedPlatform { id: String, platform: String },

    #[error("required local runtime unavailable: {0}")]
    RuntimeUnavailable(String),

    #[error("failed to fetch ACP registry catalog: {0}")]
    Fetch(String),

    #[error("insecure ACP registry download URL: {0}")]
    InsecureUrl(String),

    #[error("ACP registry archive integrity verification failed: {0}")]
    IntegrityCheckFailed(String),

    #[error("unsafe ACP registry archive rejected: {0}")]
    UnsafeArchive(String),

    #[error("failed to extract ACP registry archive: {0}")]
    Archive(String),

    #[error("host config error: {0}")]
    Config(#[from] ConfigError),

    #[error("capability HTTP/infra error: {0}")]
    Infra(#[from] CapabilityInfraError),

    #[error("I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Installed registry metadata extracted from a persisted `StoredAgentInstanceConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledRegistryInfo {
    pub registry_id: String,
    pub instance_id: String,
    pub installed_version: String,
}

/// Extracts [`InstalledRegistryInfo`] from an agent instance's `extra` JSON object, if that
/// instance originated from the ACP Registry.
#[must_use]
pub fn extract_installed_registry_info(
    instance_id: &str,
    extra: &Value,
) -> Option<InstalledRegistryInfo> {
    let obj = extra.as_object()?;
    let registry_id = obj
        .get("registryId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let installed_version = obj
        .get("installedVersion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    Some(InstalledRegistryInfo {
        registry_id,
        instance_id: instance_id.to_owned(),
        installed_version,
    })
}

/// Result of installing (or upgrading) one official ACP Registry entry onto the local Host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledRegistryAgent {
    pub registry_id: String,
    pub name: String,
    pub version: String,
    pub distribution_kind: AcpDistributionKind,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Populated for `Binary` installs (`<profileDir>/acp-registry/<id>/<version>`).
    pub install_dir: Option<PathBuf>,
}

impl InstalledRegistryAgent {
    /// Builds the `extra` JSON metadata fields persisted on `StoredAgentInstanceConfig` so
    /// subsequent `acp.registry.list` calls detect installed state and available upgrades.
    #[must_use]
    pub fn to_extra_metadata(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("registryId".to_owned(), json!(self.registry_id));
        map.insert("installedVersion".to_owned(), json!(self.version));
        map.insert(
            "distributionKind".to_owned(),
            serde_json::to_value(self.distribution_kind).unwrap_or_else(|_| json!("unsupported")),
        );
        if let Some(ref dir) = self.install_dir {
            map.insert(
                "registryInstallDir".to_owned(),
                json!(dir.to_string_lossy().into_owned()),
            );
        }
        map
    }
}

/// Returns the canonical ACP Registry platform key for the current compilation target
/// (e.g. `darwin-aarch64`, `darwin-x86_64`, `linux-x86_64`, `linux-aarch64`, `windows-x86_64`).
#[must_use]
pub fn current_host_platform() -> String {
    host_platform_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// Maps a Rust `(target_os, target_arch)` pair onto the official ACP Registry platform key.
#[must_use]
pub fn host_platform_for(os: &str, arch: &str) -> String {
    let mapped_os = match os {
        "macos" | "darwin" => "darwin",
        other => other,
    };
    let mapped_arch = match arch {
        "aarch64" | "arm64" => "aarch64",
        "x86_64" | "amd64" => "x86_64",
        other => other,
    };
    format!("{mapped_os}-{mapped_arch}")
}

/// Raw top-level document parsed from `registry.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegistryDocument {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    agents: Vec<RawRegistryAgent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRegistryAgent {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    distribution: RawDistribution,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDistribution {
    #[serde(default)]
    binary: BTreeMap<String, RawBinaryTarget>,
    #[serde(default)]
    npx: Option<RawPackageDistribution>,
    #[serde(default)]
    uvx: Option<RawPackageDistribution>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBinaryTarget {
    archive: String,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPackageDistribution {
    package: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedRegistrySnapshot {
    fetched_at_ms: i64,
    source_url: String,
    document: RegistryDocument,
}

impl RawRegistryAgent {
    fn revision(&self, source: &str, platform: &str) -> String {
        // All maps in RawRegistryAgent have deterministic key ordering.
        let bytes = serde_json::to_vec(&(source, platform, self))
            .expect("registry metadata contains only strings, sequences and maps");
        hex::encode(Sha256::digest(bytes))
    }
}

enum ResolvedDistribution<'a> {
    Binary(&'a RawBinaryTarget),
    Npx(&'a RawPackageDistribution),
    Uvx(&'a RawPackageDistribution),
    Unsupported,
}

impl RawDistribution {
    fn resolve_for(&self, host_platform: &str) -> ResolvedDistribution<'_> {
        if let Some(target) = self.binary.get(host_platform) {
            return ResolvedDistribution::Binary(target);
        }
        if let Some(ref npx) = self.npx {
            return ResolvedDistribution::Npx(npx);
        }
        if let Some(ref uvx) = self.uvx {
            return ResolvedDistribution::Uvx(uvx);
        }
        ResolvedDistribution::Unsupported
    }

    fn kind_for(&self, host_platform: &str) -> AcpDistributionKind {
        match self.resolve_for(host_platform) {
            ResolvedDistribution::Binary(_) => AcpDistributionKind::Binary,
            ResolvedDistribution::Npx(_) => AcpDistributionKind::Npx,
            ResolvedDistribution::Uvx(_) => AcpDistributionKind::Uvx,
            ResolvedDistribution::Unsupported => AcpDistributionKind::Unsupported,
        }
    }
}

#[derive(Clone)]
struct AcpRegistryInner {
    profile_dir: PathBuf,
    effective_path: Option<OsString>,
    augment_path: bool,
    host_platform: String,
    custom_registry_url: Option<String>,
    cache_ttl: Duration,
    fetch_timeout: Duration,
    download_timeout: Duration,
    memory_cache: Arc<Mutex<Option<CachedRegistrySnapshot>>>,
}

/// Thread-safe official ACP Registry client and installer shared by `HostRuntime` and Desktop RPC.
#[derive(Clone)]
pub struct AcpRegistryManager {
    inner: Arc<AcpRegistryInner>,
}

impl std::fmt::Debug for AcpRegistryManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpRegistryManager")
            .field("profile_dir", &self.inner.profile_dir)
            .field("host_platform", &self.inner.host_platform)
            .field("custom_registry_url", &self.inner.custom_registry_url)
            .finish()
    }
}

impl AcpRegistryManager {
    /// Creates a new [`AcpRegistryManager`] rooted at `profile_dir` for the current Host platform.
    #[must_use]
    pub fn new(profile_dir: impl Into<PathBuf>, effective_path: Option<OsString>) -> Self {
        Self {
            inner: Arc::new(AcpRegistryInner {
                profile_dir: profile_dir.into(),
                effective_path,
                augment_path: true,
                host_platform: current_host_platform(),
                custom_registry_url: None,
                cache_ttl: ACP_REGISTRY_CACHE_TTL,
                fetch_timeout: DEFAULT_FETCH_TIMEOUT,
                download_timeout: DEFAULT_DOWNLOAD_TIMEOUT,
                memory_cache: Arc::new(Mutex::new(None)),
            }),
        }
    }

    /// Overrides the registry catalog URL (also permitting loopback `http://` binary archives for
    /// local mirror / integration test servers).
    #[must_use]
    pub fn with_registry_url(mut self, url: impl Into<String>) -> Self {
        let inner = Arc::make_mut(&mut self.inner);
        inner.custom_registry_url = Some(url.into());
        self
    }

    /// Overrides the target Host platform string (useful for deterministic platform resolution tests).
    #[must_use]
    pub fn with_host_platform(mut self, platform: impl Into<String>) -> Self {
        let inner = Arc::make_mut(&mut self.inner);
        inner.host_platform = platform.into();
        self
    }

    /// Overrides the catalog cache TTL (defaults to 15 minutes).
    #[must_use]
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        let inner = Arc::make_mut(&mut self.inner);
        inner.cache_ttl = ttl;
        self
    }

    /// Overrides HTTP fetch and binary download timeouts.
    #[must_use]
    pub fn with_timeouts(mut self, fetch_timeout: Duration, download_timeout: Duration) -> Self {
        let inner = Arc::make_mut(&mut self.inner);
        inner.fetch_timeout = fetch_timeout;
        inner.download_timeout = download_timeout;
        self
    }

    /// Uses `path` verbatim without merging system `PATH` or default extra directories
    /// (for deterministic missing-runtime testing).
    #[must_use]
    pub fn with_strict_search_path(mut self, path: OsString) -> Self {
        let inner = Arc::make_mut(&mut self.inner);
        inner.effective_path = Some(path);
        inner.augment_path = false;
        self
    }

    /// Returns the Host platform key used when resolving `binary` distributions.
    #[must_use]
    pub fn host_platform(&self) -> &str {
        &self.inner.host_platform
    }

    /// Returns `<profileDir>/cache/acp-registry.json`.
    #[must_use]
    pub fn cache_path(&self) -> PathBuf {
        self.inner
            .profile_dir
            .join(CACHE_DIR_NAME)
            .join(CACHE_FILE_NAME)
    }

    /// Returns `<profileDir>/acp-registry`.
    #[must_use]
    pub fn registry_root_dir(&self) -> PathBuf {
        self.inner.profile_dir.join(ACP_REGISTRY_DIR_NAME)
    }

    /// Lists all entries from the official ACP Registry enriched with current Host platform
    /// compatibility and installed instance metadata.
    pub async fn list(
        &self,
        force_refresh: bool,
        installed: &[InstalledRegistryInfo],
    ) -> Result<AcpRegistryListResult, AcpRegistryError> {
        let (snapshot, from_cache, warning) = self.load_catalog(force_refresh).await?;
        let installed_by_id: BTreeMap<&str, &InstalledRegistryInfo> = installed
            .iter()
            .map(|info| (info.registry_id.as_str(), info))
            .collect();

        let entries = snapshot
            .document
            .agents
            .into_iter()
            .map(|agent| {
                let distribution_kind = agent.distribution.kind_for(&self.inner.host_platform);
                let inst = installed_by_id.get(agent.id.as_str()).copied();
                let installed_instance_id = inst.map(|i| i.instance_id.clone());
                let installed_version = inst.map(|i| i.installed_version.clone());
                let update_available = installed_version
                    .as_deref()
                    .is_some_and(|ver| ver != agent.version);
                let local_cli_detected = detect_local_cli_for_registry_entry(
                    &agent.id,
                    self.inner.effective_path.as_deref(),
                );

                AcpRegistryEntry {
                    entry_revision: Some(
                        agent.revision(&snapshot.source_url, &self.inner.host_platform),
                    ),
                    id: agent.id,
                    name: agent.name,
                    version: agent.version,
                    description: agent.description,
                    repository: clean_opt(agent.repository),
                    homepage: clean_opt(agent.homepage),
                    license: clean_opt(agent.license),
                    distribution_kind,
                    installed_instance_id,
                    installed_version,
                    update_available,
                    local_cli_detected,
                }
            })
            .collect();

        Ok(AcpRegistryListResult {
            fetched_at_ms: snapshot.fetched_at_ms,
            from_cache,
            host_platform: self.inner.host_platform.clone(),
            warning,
            entries,
        })
    }

    /// Installs (or upgrades) the ACP Registry agent identified by `registry_id` for this Host.
    ///
    /// - `binary`: verifies HTTPS policy, downloads up to `512 MiB`, enforces mandatory SHA-256
    ///   digest match, extracts `.tar.gz`/`.zip` with zip-slip & symlink-escape rejection, sets
    ///   Unix `0o755` on entrypoint, and atomically places into
    ///   `<profileDir>/acp-registry/<id>/<version>/`.
    /// - `npx`: probes local `node` & `npx` runtimes and returns `npx -y <package> ...`.
    /// - `uvx`: probes local `uvx` runtime and returns `uvx <package> ...`.
    pub async fn install(
        &self,
        registry_id: &str,
    ) -> Result<InstalledRegistryAgent, AcpRegistryError> {
        self.prepare(registry_id)
            .await?
            .publish(|agent| Ok(agent.clone()))?
    }

    pub(crate) async fn prepare(
        &self,
        registry_id: &str,
    ) -> Result<PreparedRegistryAgent, AcpRegistryError> {
        self.prepare_checked(registry_id, None).await
    }

    pub(crate) async fn prepare_checked(
        &self,
        registry_id: &str,
        expected_revision: Option<&str>,
    ) -> Result<PreparedRegistryAgent, AcpRegistryError> {
        let trimmed_id = registry_id.trim();
        validate_registry_segment(trimmed_id, "registryId")?;

        let (snapshot, _, _) = self.load_catalog(false).await?;
        let Some(agent) = snapshot
            .document
            .agents
            .into_iter()
            .find(|entry| entry.id == trimmed_id)
        else {
            return Err(AcpRegistryError::NotFound(trimmed_id.to_owned()));
        };

        let revision = agent.revision(&snapshot.source_url, &self.inner.host_platform);
        if expected_revision.is_some_and(|requested| requested != revision) {
            return Err(AcpRegistryError::InvalidParams(
                "目录条目已变化，请刷新并重新核对来源和版本".into(),
            ));
        }
        let version = agent.version.trim().to_owned();
        validate_registry_segment(&version, "version")?;

        let mut prepared = match agent.distribution.resolve_for(&self.inner.host_platform) {
            ResolvedDistribution::Binary(target) => {
                self.install_binary(&agent.id, &agent.name, &version, target)
                    .await
            }
            ResolvedDistribution::Npx(npx) => self
                .install_npx(&agent.id, &agent.name, &version, npx)
                .map(PreparedRegistryAgent::external),
            ResolvedDistribution::Uvx(uvx) => self
                .install_uvx(&agent.id, &agent.name, &version, uvx)
                .map(PreparedRegistryAgent::external),
            ResolvedDistribution::Unsupported => Err(AcpRegistryError::UnsupportedPlatform {
                id: agent.id,
                platform: self.inner.host_platform.clone(),
            }),
        }?;
        prepared.revision = revision;
        Ok(prepared)
    }

    /// Removes `<profileDir>/acp-registry/<registry_id>/` if present, returning `true` when
    /// files were actually removed.
    pub fn uninstall_registry_files(&self, registry_id: &str) -> Result<bool, AcpRegistryError> {
        self.uninstall_with(registry_id, || Ok(()))?
    }

    /// Detach a managed tree while the caller holds the instance write lock.
    /// Failed settings commits put the exact directory back in place.
    pub(crate) fn uninstall_with<E>(
        &self,
        registry_id: &str,
        save: impl FnOnce() -> Result<(), E>,
    ) -> Result<Result<bool, E>, AcpRegistryError> {
        let trimmed_id = registry_id.trim();
        validate_registry_segment(trimmed_id, "registryId")?;
        let root = self.registry_root_dir();
        if root.is_symlink() {
            return Err(AcpRegistryError::UnsafeArchive(
                "refusing to remove files through a linked registry root".into(),
            ));
        }
        let target = root.join(trimmed_id);
        let meta = match fs::symlink_metadata(&target) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(save().map(|_| false)),
            Err(source) => {
                return Err(AcpRegistryError::Io {
                    path: target,
                    source,
                });
            }
        };
        if meta.file_type().is_symlink() {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "refusing to remove symlinked registry directory `{}`",
                target.display()
            )));
        }
        if !meta.is_dir() {
            return Err(AcpRegistryError::UnsafeArchive(
                "expected a registry directory".into(),
            ));
        }
        let retired = root.join(format!(".old-{}", Uuid::new_v4()));
        rename_tree(&target, &retired)?;
        if let Err(err) = save() {
            rename_tree(&retired, &target)?;
            return Ok(Err(err));
        }
        drop(StagingDirGuard::new(retired));
        Ok(Ok(true))
    }

    /// Sweeps orphaned `.tmp-*` or `.old-*` staging directories left under
    /// `<profileDir>/acp-registry/` after an interrupted installation.
    pub fn cleanup_stale_staging_dirs(&self) -> usize {
        let root = self.registry_root_dir();
        let Ok(entries) = fs::read_dir(&root) else {
            return 0;
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if (name.starts_with(".tmp-") || name.starts_with(".old-"))
                && fs::remove_dir_all(&path).is_ok()
            {
                removed += 1;
            }
        }
        removed
    }

    fn resolve_registry_source(&self) -> (String, bool) {
        if let Some(ref custom) = self.inner.custom_registry_url {
            return (custom.clone(), true);
        }
        if let Ok(env_url) = std::env::var(ENV_ACP_REGISTRY_URL) {
            let trimmed = env_url.trim();
            if !trimmed.is_empty() {
                return (trimmed.to_owned(), true);
            }
        }
        (DEFAULT_ACP_REGISTRY_URL.to_owned(), false)
    }

    async fn load_catalog(
        &self,
        force_refresh: bool,
    ) -> Result<(CachedRegistrySnapshot, bool, Option<String>), AcpRegistryError> {
        let (url, allow_insecure_loopback) = self.resolve_registry_source();
        validate_remote_url(&url, allow_insecure_loopback)?;

        let now_ms = Utc::now().timestamp_millis();
        let ttl_ms = i64::try_from(self.inner.cache_ttl.as_millis()).unwrap_or(i64::MAX);

        let mut stale_candidate: Option<CachedRegistrySnapshot> = None;

        // 1. Check in-memory cache first.
        {
            let guard = self
                .inner
                .memory_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cached) = guard.as_ref()
                && cached.source_url == url
            {
                if !force_refresh && now_ms.saturating_sub(cached.fetched_at_ms) < ttl_ms {
                    return Ok((cached.clone(), true, None));
                }
                stale_candidate = Some(cached.clone());
            }
        }

        // 2. Check `<profileDir>/cache/acp-registry.json` disk cache.
        if let Some(disk_cached) = self.read_disk_cache()
            && disk_cached.source_url == url
        {
            if !force_refresh && now_ms.saturating_sub(disk_cached.fetched_at_ms) < ttl_ms {
                self.store_memory_cache(disk_cached.clone());
                return Ok((disk_cached, true, None));
            }
            if stale_candidate
                .as_ref()
                .is_none_or(|mem| disk_cached.fetched_at_ms > mem.fetched_at_ms)
            {
                stale_candidate = Some(disk_cached);
            }
        }

        // 3. Fetch live catalog from Registry URL.
        match self.fetch_remote_catalog(&url).await {
            Ok(doc) => {
                let snapshot = CachedRegistrySnapshot {
                    fetched_at_ms: Utc::now().timestamp_millis(),
                    source_url: url,
                    document: doc,
                };
                self.store_memory_cache(snapshot.clone());
                if let Err(err) = self.write_disk_cache(&snapshot) {
                    warn!(error = %err, "failed to persist ACP registry disk cache");
                }
                Ok((snapshot, false, None))
            }
            Err(fetch_err) => {
                if let Some(stale) = stale_candidate {
                    let warning =
                        format!("Using cached ACP Registry catalog (refresh failed: {fetch_err})");
                    self.store_memory_cache(stale.clone());
                    Ok((stale, true, Some(warning)))
                } else {
                    Err(AcpRegistryError::Fetch(fetch_err))
                }
            }
        }
    }

    async fn fetch_remote_catalog(&self, url: &str) -> Result<RegistryDocument, String> {
        let mut headers = BTreeMap::new();
        headers.insert("accept".to_owned(), "application/json".to_owned());
        let resp = send_http_request(
            Method::GET,
            url,
            &headers,
            None,
            self.inner.fetch_timeout,
            MAX_REGISTRY_JSON_BYTES,
        )
        .await
        .map_err(|err| err.to_string())?;

        if !resp.status.is_success() {
            return Err(format!("HTTP {} from `{url}`", resp.status.as_u16()));
        }

        serde_json::from_slice::<RegistryDocument>(&resp.body)
            .map_err(|err| format!("invalid ACP registry JSON: {err}"))
    }

    fn store_memory_cache(&self, snapshot: CachedRegistrySnapshot) {
        let mut guard = self
            .inner
            .memory_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(snapshot);
    }

    fn read_disk_cache(&self) -> Option<CachedRegistrySnapshot> {
        let path = self.cache_path();
        let bytes = fs::read(&path).ok()?;
        if let Err(err) = tighten_private_file_permissions(&path) {
            debug!(
                path = %path.display(),
                error = %err,
                "failed to tighten ACP registry cache file permissions"
            );
        }
        serde_json::from_slice::<CachedRegistrySnapshot>(&bytes).ok()
    }

    fn write_disk_cache(&self, snapshot: &CachedRegistrySnapshot) -> Result<(), AcpRegistryError> {
        let cache_dir = self.inner.profile_dir.join(CACHE_DIR_NAME);
        ensure_private_dir(&self.inner.profile_dir)?;
        ensure_private_dir(&cache_dir)?;
        let path = self.cache_path();
        let mut bytes = serde_json::to_vec_pretty(snapshot)
            .map_err(|err| AcpRegistryError::Fetch(format!("serialize cache: {err}")))?;
        bytes.push(b'\n');
        write_private_file_atomic(&path, &bytes)
            .map_err(|source| AcpRegistryError::Io { path, source })?;
        Ok(())
    }

    fn effective_search_path(&self) -> OsString {
        if !self.inner.augment_path {
            return self.inner.effective_path.clone().unwrap_or_default();
        }
        let base = self
            .inner
            .effective_path
            .clone()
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

    fn install_npx(
        &self,
        registry_id: &str,
        name: &str,
        version: &str,
        npx: &RawPackageDistribution,
    ) -> Result<InstalledRegistryAgent, AcpRegistryError> {
        let package = validate_package_spec(&npx.package, "npx.package")?;
        validate_args_and_env(&npx.args, &npx.env)?;

        let search_path = self.effective_search_path();
        if resolve_executable(Path::new("node"), Some(search_path.as_os_str())).is_none() {
            return Err(AcpRegistryError::RuntimeUnavailable(
                "Node.js (`node`) is required to run npx ACP agents but was not found in PATH"
                    .to_owned(),
            ));
        }
        if resolve_executable(Path::new("npx"), Some(search_path.as_os_str())).is_none() {
            return Err(AcpRegistryError::RuntimeUnavailable(
                "`npx` is required to run npx ACP agents but was not found in PATH".to_owned(),
            ));
        }

        let mut args = Vec::with_capacity(npx.args.len() + 2);
        args.push("-y".to_owned());
        args.push(package);
        args.extend(npx.args.iter().cloned());

        Ok(InstalledRegistryAgent {
            registry_id: registry_id.to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
            distribution_kind: AcpDistributionKind::Npx,
            command: PathBuf::from("npx"),
            args,
            env: npx.env.clone(),
            install_dir: None,
        })
    }

    fn install_uvx(
        &self,
        registry_id: &str,
        name: &str,
        version: &str,
        uvx: &RawPackageDistribution,
    ) -> Result<InstalledRegistryAgent, AcpRegistryError> {
        let package = validate_package_spec(&uvx.package, "uvx.package")?;
        validate_args_and_env(&uvx.args, &uvx.env)?;

        let search_path = self.effective_search_path();
        if resolve_executable(Path::new("uvx"), Some(search_path.as_os_str())).is_none() {
            return Err(AcpRegistryError::RuntimeUnavailable(
                "`uvx` (Astral uv) is required to run uvx ACP agents but was not found in PATH"
                    .to_owned(),
            ));
        }

        let mut args = Vec::with_capacity(uvx.args.len() + 1);
        args.push(package);
        args.extend(uvx.args.iter().cloned());

        Ok(InstalledRegistryAgent {
            registry_id: registry_id.to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
            distribution_kind: AcpDistributionKind::Uvx,
            command: PathBuf::from("uvx"),
            args,
            env: uvx.env.clone(),
            install_dir: None,
        })
    }

    async fn install_binary(
        &self,
        registry_id: &str,
        name: &str,
        version: &str,
        target: &RawBinaryTarget,
    ) -> Result<PreparedRegistryAgent, AcpRegistryError> {
        validate_args_and_env(&target.args, &target.env)?;

        let (_, allow_insecure_loopback) = self.resolve_registry_source();
        let archive_url = validate_remote_url(&target.archive, allow_insecure_loopback)?;

        // Fail closed BEFORE downloading if SHA-256 checksum is missing or malformed (RFC 05 §4.2).
        let expected_sha256 = parse_required_sha256(target.sha256.as_deref())?;
        let rel_cmd = validate_relative_cmd_path(&target.cmd)?;

        let headers = BTreeMap::new();
        let resp = send_http_request(
            Method::GET,
            archive_url.as_str(),
            &headers,
            None,
            self.inner.download_timeout,
            MAX_BINARY_ARCHIVE_BYTES,
        )
        .await?;

        if !resp.status.is_success() {
            return Err(AcpRegistryError::Fetch(format!(
                "archive download `{}` failed with HTTP {}",
                target.archive,
                resp.status.as_u16()
            )));
        }

        // Mandatory constant-time SHA-256 verification before touching the filesystem.
        let computed = Sha256::digest(&resp.body);
        if !bool::from(computed.as_slice().ct_eq(&expected_sha256)) {
            return Err(AcpRegistryError::IntegrityCheckFailed(format!(
                "SHA-256 mismatch for `{registry_id}` ({version}): expected {}, got {}",
                hex::encode(expected_sha256),
                hex::encode(computed)
            )));
        }

        let format = detect_archive_format(&archive_url, &resp.body)?;

        // Prepare isolated staging dir `<profileDir>/acp-registry/.tmp-<uuid>` (auto-cleaned on drop).
        ensure_private_dir(&self.inner.profile_dir)?;
        let registry_root = self.registry_root_dir();
        ensure_private_dir(&registry_root)?;

        let staging_dir = registry_root.join(format!(".tmp-{}", Uuid::new_v4()));
        ensure_private_dir(&staging_dir)?;
        let staging_guard = StagingDirGuard::new(staging_dir.clone());

        // Safe extraction with zip-slip, symlink-escape, entry-count, and decompression-bomb guards.
        match format {
            ArchiveFormat::TarGz => extract_tar_gz_safe(&resp.body, &staging_dir)?,
            ArchiveFormat::Zip => extract_zip_safe(&resp.body, &staging_dir)?,
        }

        // Canonical post-extraction audit: reject any extracted symlink (including multi-hop
        // symlink chains or dangling links) that resolves outside `canonical_staging`.
        let canonical_staging =
            fs::canonicalize(&staging_dir).map_err(|source| AcpRegistryError::Io {
                path: staging_dir.clone(),
                source,
            })?;
        verify_extracted_tree_containment(&staging_dir, &canonical_staging)?;

        // Validate entrypoint resides strictly inside the staging directory and mark `0o755` on Unix.
        let staged_cmd = staging_dir.join(&rel_cmd);
        let canonical_cmd = fs::canonicalize(&staged_cmd).map_err(|_| {
            AcpRegistryError::Archive(format!(
                "declared entrypoint `{}` was not found after extracting `{registry_id}`",
                target.cmd
            ))
        })?;
        if !canonical_cmd.starts_with(&canonical_staging) {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "entrypoint `{}` resolves outside installation directory",
                target.cmd
            )));
        }
        let cmd_meta = fs::metadata(&canonical_cmd).map_err(|source| AcpRegistryError::Io {
            path: canonical_cmd.clone(),
            source,
        })?;
        if !cmd_meta.is_file() {
            return Err(AcpRegistryError::Archive(format!(
                "declared entrypoint `{}` is not a regular file",
                target.cmd
            )));
        }
        set_executable_permissions(&canonical_cmd)?;

        let final_dir = registry_root.join(registry_id).join(version);
        Ok(PreparedRegistryAgent {
            revision: String::new(),
            agent: InstalledRegistryAgent {
                registry_id: registry_id.to_owned(),
                name: name.to_owned(),
                version: version.to_owned(),
                distribution_kind: AcpDistributionKind::Binary,
                command: final_dir.join(rel_cmd),
                args: target.args.clone(),
                env: target.env.clone(),
                install_dir: Some(final_dir),
            },
            staging: Some(staging_guard),
        })
    }
}

/// Verified but not published. A dropped or expired handle owns only its
/// private temporary tree, never a runtime from a previous installation.
pub(crate) struct PreparedRegistryAgent {
    pub revision: String,
    pub agent: InstalledRegistryAgent,
    staging: Option<StagingDirGuard>,
}

impl PreparedRegistryAgent {
    fn external(agent: InstalledRegistryAgent) -> Self {
        Self {
            revision: String::new(),
            agent,
            staging: None,
        }
    }

    pub fn ready(&self) -> bool {
        match (&self.agent.install_dir, &self.staging) {
            (None, None) => true,
            (Some(target), Some(staged)) => staged.path.as_deref().is_some_and(|path| {
                self.agent
                    .command
                    .strip_prefix(target)
                    .is_ok_and(|relative| path.join(relative).is_file())
            }),
            _ => false,
        }
    }

    /// A failed settings update restores the previous directory and retains the
    /// staged tree so the same preparation can be retried with another ID.
    pub fn publish<T, E>(
        &mut self,
        save: impl FnOnce(&InstalledRegistryAgent) -> Result<T, E>,
    ) -> Result<Result<T, E>, AcpRegistryError> {
        let Some(dest) = self.agent.install_dir.as_deref() else {
            return Ok(save(&self.agent));
        };
        let source = self
            .staging
            .as_ref()
            .and_then(|guard| guard.path.as_deref())
            .ok_or_else(|| AcpRegistryError::NotFound(self.agent.registry_id.clone()))?;
        let parent = dest.parent().ok_or_else(|| {
            AcpRegistryError::UnsafeArchive("missing registry destination".into())
        })?;
        if !self.ready() || source.is_symlink() || parent.is_symlink() || dest.is_symlink() {
            return Err(AcpRegistryError::UnsafeArchive(
                "invalid prepared registry directory".into(),
            ));
        }
        ensure_private_dir(parent)?;
        let previous = if dest.try_exists().map_err(|source| AcpRegistryError::Io {
            path: dest.to_owned(),
            source,
        })? {
            let backup = parent.join(format!(".old-{}", Uuid::new_v4()));
            rename_tree(dest, &backup)?;
            Some(backup)
        } else {
            None
        };
        if let Err(error) = rename_tree(source, dest) {
            if let Some(old) = &previous {
                rename_tree(old, dest)?;
            }
            return Err(error);
        }
        let result = save(&self.agent);
        if result.is_ok() {
            if let Some(mut staging) = self.staging.take() {
                staging.disarm();
            }
            if let Some(old) = previous {
                drop(StagingDirGuard::new(old));
            }
        } else {
            rename_tree(dest, source)?;
            if let Some(old) = &previous {
                rename_tree(old, dest)?;
            }
        }
        Ok(result)
    }
}

fn rename_tree(from: &Path, to: &Path) -> Result<(), AcpRegistryError> {
    fs::rename(from, to).map_err(|source| AcpRegistryError::Io {
        path: from.to_owned(),
        source,
    })
}

/// RAII cleanup guard ensuring temporary `.tmp-*` staging directories are removed on error.
struct StagingDirGuard {
    path: Option<PathBuf>,
}

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && let Err(err) = fs::remove_dir_all(&path)
            && err.kind() != io::ErrorKind::NotFound
        {
            warn!(
                path = %path.display(),
                error = %err,
                "failed to clean up temporary ACP registry staging directory"
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveFormat {
    TarGz,
    Zip,
}

fn detect_archive_format(url: &Url, bytes: &[u8]) -> Result<ArchiveFormat, AcpRegistryError> {
    let lower_path = url.path().to_ascii_lowercase();
    if lower_path.ends_with(".tar.gz") || lower_path.ends_with(".tgz") {
        return Ok(ArchiveFormat::TarGz);
    }
    if lower_path.ends_with(".zip") {
        return Ok(ArchiveFormat::Zip);
    }
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(ArchiveFormat::TarGz);
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Ok(ArchiveFormat::Zip);
    }
    Err(AcpRegistryError::Archive(format!(
        "unsupported archive format for `{}` (expected .tar.gz or .zip)",
        url.path()
    )))
}

fn validate_remote_url(raw: &str, allow_insecure_loopback: bool) -> Result<Url, AcpRegistryError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|err| AcpRegistryError::InsecureUrl(format!("invalid URL `{trimmed}`: {err}")))?;

    let host = parsed
        .host_str()
        .ok_or_else(|| AcpRegistryError::InsecureUrl(format!("URL `{trimmed}` missing host")))?;

    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_insecure_loopback && is_loopback_host(host) => Ok(parsed),
        "http" => Err(AcpRegistryError::InsecureUrl(format!(
            "plain HTTP URL `{trimmed}` is forbidden (HTTPS required)"
        ))),
        other => Err(AcpRegistryError::InsecureUrl(format!(
            "unsupported URL scheme `{other}` in `{trimmed}`"
        ))),
    }
}

fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    )
}

fn parse_required_sha256(raw: Option<&str>) -> Result<[u8; 32], AcpRegistryError> {
    let Some(value) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(AcpRegistryError::IntegrityCheckFailed(
            "binary distribution is missing mandatory `sha256` checksum".to_owned(),
        ));
    };
    let hex_part = value
        .strip_prefix("sha256:")
        .or_else(|| value.strip_prefix("SHA256:"))
        .unwrap_or(value)
        .trim();
    if hex_part.len() != 64 {
        return Err(AcpRegistryError::IntegrityCheckFailed(format!(
            "invalid sha256 length ({}, expected 64 hex chars)",
            hex_part.len()
        )));
    }
    let decoded = hex::decode(hex_part).map_err(|err| {
        AcpRegistryError::IntegrityCheckFailed(format!("invalid hex in sha256 checksum: {err}"))
    })?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&decoded);
    Ok(out)
}

fn validate_registry_segment(segment: &str, field: &str) -> Result<(), AcpRegistryError> {
    if segment.is_empty() || segment.len() > MAX_SEGMENT_LEN {
        return Err(AcpRegistryError::InvalidParams(format!(
            "{field} length must be 1..={MAX_SEGMENT_LEN}"
        )));
    }
    if segment.starts_with('.')
        || segment.contains("..")
        || !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AcpRegistryError::InvalidParams(format!(
            "{field} `{segment}` contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_package_spec(raw: &str, field: &str) -> Result<String, AcpRegistryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AcpRegistryError::InvalidParams(format!(
            "{field} must not be empty"
        )));
    }
    if trimmed.as_bytes().contains(&0) {
        return Err(AcpRegistryError::InvalidParams(format!(
            "{field} must not contain NUL bytes"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(AcpRegistryError::InvalidParams(format!(
            "{field} `{trimmed}` must not start with `-`"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_args_and_env(
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<(), AcpRegistryError> {
    for arg in args {
        if arg.as_bytes().contains(&0) {
            return Err(AcpRegistryError::InvalidParams(
                "distribution args must not contain NUL bytes".to_owned(),
            ));
        }
    }
    for (k, v) in env {
        if k.as_bytes().contains(&0) || v.as_bytes().contains(&0) {
            return Err(AcpRegistryError::InvalidParams(
                "distribution env entries must not contain NUL bytes".to_owned(),
            ));
        }
    }
    Ok(())
}

fn validate_relative_cmd_path(raw: &str) -> Result<PathBuf, AcpRegistryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AcpRegistryError::InvalidParams(
            "binary distribution `cmd` must not be empty".to_owned(),
        ));
    }
    validate_safe_archive_path(trimmed, "binary entrypoint `cmd`")
}

/// Validates that an archive entry path is strictly relative, contains no `..`, no root/drive
/// prefixes, and no NUL bytes, returning its normalized relative [`PathBuf`].
fn validate_safe_archive_path(raw: &str, label: &str) -> Result<PathBuf, AcpRegistryError> {
    if raw.as_bytes().contains(&0) {
        return Err(AcpRegistryError::UnsafeArchive(format!(
            "{label} contains NUL byte"
        )));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(AcpRegistryError::UnsafeArchive(format!(
            "{label} `{raw}` must not be absolute"
        )));
    }
    // Normalize Windows backslashes so zip archives created on Windows cannot sneak `..\`.
    let normalized_str = raw.replace('\\', "/");
    if normalized_str.starts_with('/') {
        return Err(AcpRegistryError::UnsafeArchive(format!(
            "{label} `{raw}` must not be absolute"
        )));
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized_str).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.contains(':') && clean.as_os_str().is_empty() {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "{label} `{raw}` contains forbidden drive prefix"
                    )));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AcpRegistryError::UnsafeArchive(format!(
                    "{label} `{raw}` attempts path traversal outside extraction root"
                )));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(AcpRegistryError::UnsafeArchive(format!(
            "{label} `{raw}` resolves to empty path"
        )));
    }
    Ok(clean)
}

/// Validates that a symlink target declared at `entry_rel_path` stays strictly inside the
/// extraction root (no absolute targets, no drive prefixes, and no `..` escaping depth 0).
fn validate_symlink_target_within_root(
    entry_rel_path: &Path,
    raw_target: &str,
) -> Result<PathBuf, AcpRegistryError> {
    if raw_target.is_empty() || raw_target.as_bytes().contains(&0) {
        return Err(AcpRegistryError::UnsafeArchive(
            "archive symlink has empty or NUL target".to_owned(),
        ));
    }
    if raw_target.starts_with('/') || raw_target.starts_with('\\') {
        return Err(AcpRegistryError::UnsafeArchive(format!(
            "archive symlink `{}` points to absolute target `{raw_target}`",
            entry_rel_path.display()
        )));
    }
    let normalized = raw_target.replace('\\', "/");
    let mut stack: Vec<OsString> = entry_rel_path
        .parent()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_os_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let mut first = true;
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                if first && seg.to_string_lossy().contains(':') {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "archive symlink `{}` target `{raw_target}` contains drive prefix",
                        entry_rel_path.display()
                    )));
                }
                first = false;
                stack.push(seg.to_os_string());
            }
            Component::CurDir => {
                first = false;
            }
            Component::ParentDir => {
                first = false;
                if stack.pop().is_none() {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "archive symlink `{}` escapes extraction directory via `{raw_target}`",
                        entry_rel_path.display()
                    )));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(AcpRegistryError::UnsafeArchive(format!(
                    "archive symlink `{}` points outside extraction directory via `{raw_target}`",
                    entry_rel_path.display()
                )));
            }
        }
    }

    Ok(PathBuf::from(&normalized))
}

/// Ensures every existing path prefix from `root` down to `rel_path` is a real directory
/// (never a symlink) so earlier archive symlinks cannot redirect subsequent writes.
fn ensure_no_symlink_components(root: &Path, rel_path: &Path) -> Result<(), AcpRegistryError> {
    let mut cursor = root.to_path_buf();
    for comp in rel_path.components() {
        let Component::Normal(seg) = comp else {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "invalid path component in `{}`",
                rel_path.display()
            )));
        };
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "refusing to traverse symlink component `{}` during extraction",
                        rel_path.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(source) => {
                return Err(AcpRegistryError::Io {
                    path: cursor,
                    source,
                });
            }
        }
    }
    Ok(())
}

fn ensure_safe_parent_dirs(root: &Path, rel_path: &Path) -> Result<(), AcpRegistryError> {
    let Some(parent) = rel_path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let mut cursor = root.to_path_buf();
    for comp in parent.components() {
        let Component::Normal(seg) = comp else {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "invalid parent component in `{}`",
                rel_path.display()
            )));
        };
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "parent `{}` is not a real directory",
                        cursor.display()
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cursor).map_err(|source| AcpRegistryError::Io {
                    path: cursor.clone(),
                    source,
                })?;
            }
            Err(source) => {
                return Err(AcpRegistryError::Io {
                    path: cursor,
                    source,
                });
            }
        }
    }
    Ok(())
}

fn copy_bounded<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    total_written: &mut u64,
    dest_path: &Path,
) -> Result<(), AcpRegistryError> {
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| AcpRegistryError::Archive(format!("read archive stream: {err}")))?;
        if n == 0 {
            break;
        }
        let next_total = total_written.saturating_add(n as u64);
        if next_total > MAX_EXTRACTED_TOTAL_BYTES {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "archive exceeds maximum extracted size of {MAX_EXTRACTED_TOTAL_BYTES} bytes"
            )));
        }
        writer
            .write_all(&buf[..n])
            .map_err(|source| AcpRegistryError::Io {
                path: dest_path.to_path_buf(),
                source,
            })?;
        *total_written = next_total;
    }
    Ok(())
}

fn extract_tar_gz_safe(archive_bytes: &[u8], staging_dir: &Path) -> Result<(), AcpRegistryError> {
    let decoder = GzDecoder::new(Cursor::new(archive_bytes));
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|err| AcpRegistryError::Archive(format!("open tar.gz entries: {err}")))?;

    let mut entry_count = 0usize;
    let mut total_written = 0u64;

    for entry_res in entries {
        entry_count += 1;
        if entry_count > MAX_ARCHIVE_ENTRIES {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "tar.gz archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})"
            )));
        }

        let mut entry = entry_res
            .map_err(|err| AcpRegistryError::Archive(format!("read tar.gz entry: {err}")))?;
        let entry_type = entry.header().entry_type();

        // Ignore PAX extended headers / GNU metadata records transparently.
        if matches!(
            entry_type,
            EntryType::XGlobalHeader
                | EntryType::XHeader
                | EntryType::GNULongName
                | EntryType::GNULongLink
        ) {
            continue;
        }

        let raw_path_bytes = entry.path_bytes();
        if raw_path_bytes.contains(&0) {
            return Err(AcpRegistryError::UnsafeArchive(
                "tar.gz entry path contains NUL byte".to_owned(),
            ));
        }
        let raw_path_str = std::str::from_utf8(&raw_path_bytes).map_err(|err| {
            AcpRegistryError::UnsafeArchive(format!("non-UTF-8 tar.gz entry path: {err}"))
        })?;
        if raw_path_str == "." || raw_path_str == "./" {
            continue;
        }
        let rel_path = validate_safe_archive_path(raw_path_str, "tar.gz entry")?;
        let dest_path = staging_dir.join(&rel_path);

        match entry_type {
            EntryType::Directory => {
                ensure_safe_parent_dirs(staging_dir, &rel_path)?;
                ensure_no_symlink_components(staging_dir, &rel_path)?;
                match fs::symlink_metadata(&dest_path) {
                    Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                    Ok(_) => {
                        return Err(AcpRegistryError::UnsafeArchive(format!(
                            "tar.gz directory entry `{}` collides with non-directory",
                            rel_path.display()
                        )));
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        fs::create_dir(&dest_path).map_err(|source| AcpRegistryError::Io {
                            path: dest_path.clone(),
                            source,
                        })?;
                    }
                    Err(source) => {
                        return Err(AcpRegistryError::Io {
                            path: dest_path,
                            source,
                        });
                    }
                }
            }
            EntryType::Regular | EntryType::Continuous => {
                ensure_safe_parent_dirs(staging_dir, &rel_path)?;
                ensure_no_symlink_components(staging_dir, &rel_path)?;
                let mode = entry.header().mode().ok();
                let mut out_file =
                    File::create(&dest_path).map_err(|source| AcpRegistryError::Io {
                        path: dest_path.clone(),
                        source,
                    })?;
                copy_bounded(&mut entry, &mut out_file, &mut total_written, &dest_path)?;
                out_file.flush().map_err(|source| AcpRegistryError::Io {
                    path: dest_path.clone(),
                    source,
                })?;
                if mode.is_some_and(|m| m & 0o111 != 0) {
                    set_executable_permissions(&dest_path)?;
                }
            }
            EntryType::Symlink => {
                let link_target_raw = entry
                    .link_name()
                    .map_err(|err| {
                        AcpRegistryError::Archive(format!("read tar.gz symlink target: {err}"))
                    })?
                    .ok_or_else(|| {
                        AcpRegistryError::UnsafeArchive(format!(
                            "tar.gz symlink `{}` missing link target",
                            rel_path.display()
                        ))
                    })?;
                let target_str = link_target_raw.to_string_lossy();
                let safe_target = validate_symlink_target_within_root(&rel_path, &target_str)?;
                ensure_safe_parent_dirs(staging_dir, &rel_path)?;
                ensure_no_symlink_components(staging_dir, &rel_path)?;
                create_safe_symlink(&safe_target, &dest_path)?;
            }
            EntryType::Link => {
                let link_target_raw = entry
                    .link_name()
                    .map_err(|err| {
                        AcpRegistryError::Archive(format!("read tar.gz hardlink target: {err}"))
                    })?
                    .ok_or_else(|| {
                        AcpRegistryError::UnsafeArchive(format!(
                            "tar.gz hardlink `{}` missing target",
                            rel_path.display()
                        ))
                    })?;
                let safe_target_rel = validate_safe_archive_path(
                    &link_target_raw.to_string_lossy(),
                    "tar.gz hardlink target",
                )?;
                ensure_no_symlink_components(staging_dir, &safe_target_rel)?;
                let source_path = staging_dir.join(&safe_target_rel);
                ensure_safe_parent_dirs(staging_dir, &rel_path)?;
                ensure_no_symlink_components(staging_dir, &rel_path)?;
                fs::hard_link(&source_path, &dest_path).map_err(|source| AcpRegistryError::Io {
                    path: dest_path,
                    source,
                })?;
            }
            other => {
                return Err(AcpRegistryError::UnsafeArchive(format!(
                    "unsupported tar.gz entry type `{other:?}` at `{}`",
                    rel_path.display()
                )));
            }
        }
    }

    Ok(())
}

fn extract_zip_safe(archive_bytes: &[u8], staging_dir: &Path) -> Result<(), AcpRegistryError> {
    let mut archive = ZipArchive::new(Cursor::new(archive_bytes))
        .map_err(|err| AcpRegistryError::Archive(format!("open zip archive: {err}")))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(AcpRegistryError::UnsafeArchive(format!(
            "zip archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})"
        )));
    }

    let mut total_written = 0u64;
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|err| AcpRegistryError::Archive(format!("read zip entry #{index}: {err}")))?;
        let raw_name = file
            .name()
            .map_err(|err| {
                AcpRegistryError::UnsafeArchive(format!("invalid zip entry name #{index}: {err}"))
            })?
            .into_owned();

        if raw_name == "." || raw_name == "./" {
            continue;
        }
        // Reject raw path traversal / absolute paths AND require `enclosed_name()` agreement.
        let rel_path = validate_safe_archive_path(&raw_name, "zip entry")?;
        if file.enclosed_name().is_none() {
            return Err(AcpRegistryError::UnsafeArchive(format!(
                "zip entry `{raw_name}` failed enclosed_name containment check"
            )));
        }

        let dest_path = staging_dir.join(&rel_path);
        let unix_mode = file.unix_mode();
        let is_symlink = file.is_symlink() || unix_mode.is_some_and(|m| (m & 0o170000) == 0o120000);

        if is_symlink {
            let mut target_buf = String::new();
            let mut limited = (&mut file).take((MAX_SYMLINK_TARGET_BYTES + 1) as u64);
            limited.read_to_string(&mut target_buf).map_err(|err| {
                AcpRegistryError::Archive(format!("read zip symlink target: {err}"))
            })?;
            if target_buf.len() > MAX_SYMLINK_TARGET_BYTES {
                return Err(AcpRegistryError::UnsafeArchive(format!(
                    "zip symlink `{raw_name}` target exceeds {MAX_SYMLINK_TARGET_BYTES} bytes"
                )));
            }
            let safe_target = validate_symlink_target_within_root(&rel_path, &target_buf)?;
            ensure_safe_parent_dirs(staging_dir, &rel_path)?;
            ensure_no_symlink_components(staging_dir, &rel_path)?;
            create_safe_symlink(&safe_target, &dest_path)?;
        } else if file.is_dir() || raw_name.ends_with('/') {
            ensure_safe_parent_dirs(staging_dir, &rel_path)?;
            ensure_no_symlink_components(staging_dir, &rel_path)?;
            match fs::symlink_metadata(&dest_path) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                Ok(_) => {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "zip directory entry `{}` collides with non-directory",
                        rel_path.display()
                    )));
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&dest_path).map_err(|source| AcpRegistryError::Io {
                        path: dest_path.clone(),
                        source,
                    })?;
                }
                Err(source) => {
                    return Err(AcpRegistryError::Io {
                        path: dest_path,
                        source,
                    });
                }
            }
        } else {
            ensure_safe_parent_dirs(staging_dir, &rel_path)?;
            ensure_no_symlink_components(staging_dir, &rel_path)?;
            let mut out_file = File::create(&dest_path).map_err(|source| AcpRegistryError::Io {
                path: dest_path.clone(),
                source,
            })?;
            copy_bounded(&mut file, &mut out_file, &mut total_written, &dest_path)?;
            out_file.flush().map_err(|source| AcpRegistryError::Io {
                path: dest_path.clone(),
                source,
            })?;
            if unix_mode.is_some_and(|m| m & 0o111 != 0) {
                set_executable_permissions(&dest_path)?;
            }
        }
    }

    Ok(())
}

fn create_safe_symlink(target: &Path, link_path: &Path) -> Result<(), AcpRegistryError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).map_err(|source| AcpRegistryError::Io {
            path: link_path.to_path_buf(),
            source,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (target, link_path);
        Err(AcpRegistryError::UnsafeArchive(
            "symlinks inside ACP registry archives are not supported on this platform".to_owned(),
        ))
    }
}

/// Walks the extracted staging tree without following symlinked directories and verifies that
/// every extracted symlink canonicalizes strictly inside `canonical_staging` (failing closed on
/// symlink chains escaping the root, symlink loops, or dangling symlinks).
fn verify_extracted_tree_containment(
    staging_dir: &Path,
    canonical_staging: &Path,
) -> Result<(), AcpRegistryError> {
    let mut stack = vec![staging_dir.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|source| AcpRegistryError::Io {
            path: dir.clone(),
            source,
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(|source| AcpRegistryError::Io {
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|source| AcpRegistryError::Io {
                path: path.clone(),
                source,
            })?;
            let rel_display = path
                .strip_prefix(staging_dir)
                .unwrap_or(&path)
                .display()
                .to_string();

            if meta.file_type().is_symlink() {
                let canonical_target = fs::canonicalize(&path).map_err(|err| {
                    AcpRegistryError::UnsafeArchive(format!(
                        "extracted symlink `{rel_display}` is dangling or cannot be resolved inside installation directory: {err}"
                    ))
                })?;
                if !canonical_target.starts_with(canonical_staging) {
                    return Err(AcpRegistryError::UnsafeArchive(format!(
                        "extracted symlink `{rel_display}` resolves outside installation directory"
                    )));
                }
            } else if meta.is_dir() {
                stack.push(path);
            } else if !meta.is_file() {
                return Err(AcpRegistryError::UnsafeArchive(format!(
                    "extracted entry `{rel_display}` is not a regular file, directory, or safe symlink"
                )));
            }
        }
    }

    Ok(())
}

fn set_executable_permissions(path: &Path) -> Result<(), AcpRegistryError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|source| {
            AcpRegistryError::Io {
                path: path.to_path_buf(),
                source,
            }
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Checks whether the underlying local CLI corresponding to an official ACP Registry entry
/// (`codex`, `claude`, `opencode`, `agy`, `gemini`, `goose`, `kiro-cli`) is already installed on `PATH`.
fn detect_local_cli_for_registry_entry(
    registry_id: &str,
    effective_path: Option<&std::ffi::OsStr>,
) -> bool {
    let normalized = registry_id.trim().to_ascii_lowercase();
    let binary_name = match normalized.as_str() {
        "codex-acp" | "codex" => "codex",
        "claude-acp" | "claude-agent-acp" | "claude" => "claude",
        "opencode" | "opencode-acp" | "opencode-v2" => "opencode",
        "antigravity-acp" | "antigravity" | "google-antigravity" | "agy" => "agy",
        "gemini" | "gemini-cli" | "gemini-acp" => "gemini",
        "goose" | "goose-acp" => "goose",
        "kiro" | "kiro-cli" | "kiro-acp" => "kiro-cli",
        _ => return false,
    };
    let owned_fallback;
    let search_path = match effective_path {
        Some(p) if !p.is_empty() => Some(p),
        _ => {
            owned_fallback = std::env::var_os("PATH");
            owned_fallback.as_deref()
        }
    };
    crate::capabilities::instance_auth::find_executable_in_path(binary_name, search_path).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};

    use bytes::Bytes;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use http_body_util::Full;
    use hyper::service::service_fn;
    use hyper::{Response, StatusCode};
    use hyper_util::rt::TokioIo;
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    async fn spawn_mock_registry_server(
        routes: BTreeMap<String, Vec<u8>>,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let routes = Arc::new(routes);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                let hits = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let _res = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let routes = Arc::clone(&routes);
                                let hits = Arc::clone(&hits);
                                async move {
                                    hits.fetch_add(1, Ordering::AcqRel);
                                    let path = req.uri().path().to_owned();
                                    if let Some(body) = routes.get(&path) {
                                        Ok::<_, hyper::Error>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .body(Full::new(Bytes::from(body.clone())))
                                                .expect("build ok response"),
                                        )
                                    } else {
                                        Ok(Response::builder()
                                            .status(StatusCode::NOT_FOUND)
                                            .body(Full::new(Bytes::from_static(b"not found")))
                                            .expect("build 404 response"))
                                    }
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        (format!("http://{addr}"), hits, handle)
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    fn build_valid_tar_gz(entry_path: &str, content: &[u8]) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut tar_builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar_builder
            .append_data(&mut header, entry_path, content)
            .expect("append tar entry");
        let encoder = tar_builder.into_inner().expect("finish tar");
        encoder.finish().expect("finish gzip")
    }

    /// Crafts a raw POSIX tar.gz whose entry name contains `..` (bypassing `tar::Builder`'s
    /// safety checks to simulate a malicious remote archive).
    fn build_malicious_tar_gz_raw_path(raw_name: &str, content: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        let name_bytes = raw_name.as_bytes();
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_octal = format!("{:011o}\0", content.len());
        header[124..136].copy_from_slice(size_octal.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        // Checksum field filled with spaces before summing.
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0'; // regular file
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let cksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        header[148..156].copy_from_slice(cksum_str.as_bytes());

        let mut raw_tar = Vec::new();
        raw_tar.extend_from_slice(&header);
        raw_tar.extend_from_slice(content);
        let pad = (512 - (content.len() % 512)) % 512;
        raw_tar.resize(raw_tar.len() + pad, 0);
        // Two zero blocks mark EOF.
        raw_tar.resize(raw_tar.len() + 1024, 0);

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw_tar).expect("gzip write");
        encoder.finish().expect("gzip finish")
    }

    fn build_malicious_tar_gz_escaping_symlink(link_path: &str, target: &str) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut tar_builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        tar_builder
            .append_link(&mut header, link_path, target)
            .expect("append symlink");
        let encoder = tar_builder.into_inner().expect("finish tar");
        encoder.finish().expect("finish gzip")
    }

    fn build_valid_zip(entry_path: &str, content: &[u8]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer
            .start_file(entry_path, opts)
            .expect("start zip entry");
        writer.write_all(content).expect("write zip content");
        writer.finish().expect("finish zip").into_inner()
    }

    fn build_malicious_zip_traversal(raw_name: &str, content: &[u8]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer
            .start_file(raw_name, opts)
            .expect("start malicious zip entry");
        writer.write_all(content).expect("write content");
        writer.finish().expect("finish zip").into_inner()
    }

    fn build_malicious_zip_escaping_symlink(link_name: &str, target: &str) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .add_symlink(link_name, target, SimpleFileOptions::default())
            .expect("add zip symlink");
        writer.finish().expect("finish zip").into_inner()
    }

    fn create_fake_executable(dir: &Path, name: &str) -> PathBuf {
        #[cfg(windows)]
        let file_name = format!("{name}.cmd");
        #[cfg(not(windows))]
        let file_name = name.to_owned();

        let path = dir.join(file_name);
        fs::write(&path, "#!/bin/sh\necho ok\n").expect("write fake bin");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        path
    }

    #[test]
    fn platform_mapping_matches_official_acp_registry_keys() {
        assert_eq!(host_platform_for("macos", "aarch64"), "darwin-aarch64");
        assert_eq!(host_platform_for("macos", "x86_64"), "darwin-x86_64");
        assert_eq!(host_platform_for("linux", "x86_64"), "linux-x86_64");
        assert_eq!(host_platform_for("linux", "aarch64"), "linux-aarch64");
        assert_eq!(host_platform_for("windows", "x86_64"), "windows-x86_64");
        assert_eq!(host_platform_for("windows", "aarch64"), "windows-aarch64");
    }

    #[tokio::test]
    async fn binary_tar_gz_and_zip_install_verify_sha256_extract_and_uninstall() {
        let tar_bytes = build_valid_tar_gz("bin/mock-acp", b"#!/bin/sh\necho tar-ok\n");
        let tar_sha = sha256_hex(&tar_bytes);

        let zip_bytes = build_valid_zip("agent/mock-zip-acp", b"#!/bin/sh\necho zip-ok\n");
        let zip_sha = sha256_hex(&zip_bytes);

        let platform = "darwin-aarch64";
        let mut routes = BTreeMap::new();
        routes.insert("/dl/tar-agent.tar.gz".to_owned(), tar_bytes);
        routes.insert("/dl/zip-agent.zip".to_owned(), zip_bytes);

        // Start server once to obtain bound port, then populate `registry.json` via second server
        // or use placeholder port via dynamic server below.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        let registry_json = serde_json::to_vec(&json!({
            "version": "1.0.0",
            "agents": [
                {
                    "id": "tar-agent",
                    "name": "Tar Agent",
                    "version": "1.2.3",
                    "description": "Distributed as tar.gz",
                    "repository": "https://example.com/tar-agent",
                    "distribution": {
                        "binary": {
                            "darwin-aarch64": {
                                "archive": format!("{base_url}/dl/tar-agent.tar.gz"),
                                "cmd": "./bin/mock-acp",
                                "args": ["--stdio"],
                                "env": { "MODE": "acp" },
                                "sha256": tar_sha
                            }
                        }
                    }
                },
                {
                    "id": "zip-agent",
                    "name": "Zip Agent",
                    "version": "2.0.0",
                    "description": "Distributed as zip",
                    "distribution": {
                        "binary": {
                            "darwin-aarch64": {
                                "archive": format!("{base_url}/dl/zip-agent.zip"),
                                "cmd": "agent/mock-zip-acp",
                                "sha256": format!("sha256:{zip_sha}")
                            }
                        }
                    }
                },
                {
                    "id": "linux-only",
                    "name": "Linux Only",
                    "version": "0.1.0",
                    "description": "Unsupported on darwin-aarch64",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/none.tar.gz"),
                                "cmd": "./none",
                                "sha256": "0".repeat(64)
                            }
                        }
                    }
                }
            ]
        }))
        .expect("serialize registry");
        routes.insert("/registry.json".to_owned(), registry_json);

        let routes = Arc::new(routes);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let _res = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let routes = Arc::clone(&routes);
                                async move {
                                    let path = req.uri().path().to_owned();
                                    let resp = if let Some(body) = routes.get(&path) {
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from(body.clone())))
                                            .expect("ok")
                                    } else {
                                        Response::builder()
                                            .status(StatusCode::NOT_FOUND)
                                            .body(Full::new(Bytes::from_static(b"404")))
                                            .expect("404")
                                    };
                                    Ok::<_, hyper::Error>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_host_platform(platform);

        let listed = mgr.list(false, &[]).await.expect("list");
        assert!(!listed.from_cache);
        assert_eq!(listed.host_platform, platform);
        assert_eq!(listed.entries.len(), 3);
        assert_eq!(
            listed.entries[0].distribution_kind,
            AcpDistributionKind::Binary
        );
        assert_eq!(
            listed.entries[1].distribution_kind,
            AcpDistributionKind::Binary
        );
        assert_eq!(
            listed.entries[2].distribution_kind,
            AcpDistributionKind::Unsupported
        );

        // Cancelling after verification leaves no published entry or temp tree.
        let pending = mgr.prepare("tar-agent").await.expect("staged");
        let staged = pending.staging.as_ref().unwrap().path.clone().unwrap();
        assert!(pending.ready() && staged.is_dir());
        assert!(!pending.agent.install_dir.as_ref().unwrap().exists());
        drop(pending);
        assert!(!staged.exists());
        // Install .tar.gz
        let installed_tar = mgr.install("tar-agent").await.expect("install tar.gz");
        assert_eq!(installed_tar.distribution_kind, AcpDistributionKind::Binary);
        assert_eq!(installed_tar.args, vec!["--stdio"]);
        assert_eq!(
            installed_tar.env.get("MODE").map(String::as_str),
            Some("acp")
        );
        assert!(installed_tar.command.is_file());
        assert_eq!(
            installed_tar.install_dir,
            Some(
                dir.path()
                    .join("acp-registry")
                    .join("tar-agent")
                    .join("1.2.3")
            )
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&installed_tar.command)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        let sentinel = installed_tar.install_dir.as_ref().unwrap().join("original");
        fs::write(&sentinel, "preserve").unwrap();
        let mut retry = mgr.prepare("tar-agent").await.unwrap();
        assert!(sentinel.is_file());
        assert!(
            retry
                .publish(|_| Err::<(), _>("simulated settings failure"))
                .unwrap()
                .is_err()
        );
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "preserve");
        assert!(retry.ready());
        drop(retry);
        // Install .zip
        let installed_zip = mgr.install("zip-agent").await.expect("install zip");
        assert_eq!(installed_zip.distribution_kind, AcpDistributionKind::Binary);
        assert!(installed_zip.command.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&installed_zip.command)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        // Verify metadata extraction + update detection on list.
        let extra = Value::Object(installed_tar.to_extra_metadata());
        let info = extract_installed_registry_info("inst-tar", &extra).expect("extract info");
        assert_eq!(info.registry_id, "tar-agent");
        assert_eq!(info.installed_version, "1.2.3");

        let listed_with_inst = mgr
            .list(
                false,
                &[
                    info,
                    InstalledRegistryInfo {
                        registry_id: "zip-agent".to_owned(),
                        instance_id: "inst-zip".to_owned(),
                        installed_version: "1.9.0".to_owned(),
                    },
                ],
            )
            .await
            .expect("list with installed");
        assert!(listed_with_inst.from_cache);
        let tar_entry = listed_with_inst
            .entries
            .iter()
            .find(|e| e.id == "tar-agent")
            .expect("tar entry");
        assert_eq!(tar_entry.installed_instance_id.as_deref(), Some("inst-tar"));
        assert!(!tar_entry.update_available);

        let zip_entry = listed_with_inst
            .entries
            .iter()
            .find(|e| e.id == "zip-agent")
            .expect("zip entry");
        assert_eq!(zip_entry.installed_instance_id.as_deref(), Some("inst-zip"));
        assert!(zip_entry.update_available);

        assert_eq!(
            mgr.uninstall_with("tar-agent", || Err("settings unavailable"))
                .unwrap(),
            Err("settings unavailable")
        );
        assert!(installed_tar.command.is_file());

        // Clean uninstall removes files on first call and returns false on second.
        assert!(
            mgr.uninstall_registry_files("tar-agent")
                .expect("uninstall")
        );
        assert!(!installed_tar.command.exists());
        assert!(
            !mgr.uninstall_registry_files("tar-agent")
                .expect("uninstall again")
        );

        // No leftover `.tmp-*` staging directories.
        let leftovers: Vec<_> = fs::read_dir(mgr.registry_root_dir())
            .expect("read registry root")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());

        server_task.abort();
    }

    #[tokio::test]
    async fn binary_install_rejects_sha256_tamper_missing_hash_and_insecure_http() {
        let payload = build_valid_tar_gz("bin/app", b"legit");
        let mut bad_sha = sha256_hex(&payload);
        // Flip the first hex character so length/format is valid but digest mismatches.
        let flipped = if bad_sha.starts_with('0') { '1' } else { '0' };
        bad_sha.replace_range(0..1, &flipped.to_string());

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        let registry_json = serde_json::to_vec(&json!({
            "agents": [
                {
                    "id": "tampered",
                    "name": "Tampered",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/app.tar.gz"),
                                "cmd": "bin/app",
                                "sha256": bad_sha
                            }
                        }
                    }
                },
                {
                    "id": "no-hash",
                    "name": "No Hash",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/app.tar.gz"),
                                "cmd": "bin/app"
                            }
                        }
                    }
                },
                {
                    "id": "plain-http-remote",
                    "name": "Insecure Remote",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": "http://evil.example.com/app.tar.gz",
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&payload)
                            }
                        }
                    }
                }
            ]
        }))
        .expect("registry json");

        let mut routes = BTreeMap::new();
        routes.insert("/registry.json".to_owned(), registry_json);
        routes.insert("/dl/app.tar.gz".to_owned(), payload);
        let routes = Arc::new(routes);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let _res = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let routes = Arc::clone(&routes);
                                async move {
                                    let path = req.uri().path().to_owned();
                                    let body = routes.get(&path).cloned().unwrap_or_default();
                                    Ok::<_, hyper::Error>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from(body)))
                                            .expect("resp"),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_host_platform("linux-x86_64");

        let err = mgr
            .install("tampered")
            .await
            .expect_err("tampered sha256 must fail closed");
        assert!(matches!(err, AcpRegistryError::IntegrityCheckFailed(_)));

        let err = mgr
            .install("no-hash")
            .await
            .expect_err("missing sha256 must fail closed");
        assert!(matches!(err, AcpRegistryError::IntegrityCheckFailed(_)));

        let err = mgr
            .install("plain-http-remote")
            .await
            .expect_err("non-loopback http must be rejected");
        assert!(matches!(err, AcpRegistryError::InsecureUrl(_)));

        assert!(!mgr.registry_root_dir().join("tampered").exists());
        server_task.abort();
    }

    #[tokio::test]
    async fn binary_install_rejects_zip_slip_and_symlink_escape_for_zip_and_tar() {
        let evil_zip_slip = build_malicious_zip_traversal("../escaped.txt", b"pwned");
        let evil_zip_sym = build_malicious_zip_escaping_symlink("bin/link", "../../../etc/passwd");
        let evil_tar_slip = build_malicious_tar_gz_raw_path("../escaped-tar.txt", b"pwned");
        let evil_tar_sym =
            build_malicious_tar_gz_escaping_symlink("bin/link", "../../../etc/passwd");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        let registry_json = serde_json::to_vec(&json!({
            "agents": [
                {
                    "id": "zip-slip",
                    "name": "Zip Slip",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/slip.zip"),
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&evil_zip_slip)
                            }
                        }
                    }
                },
                {
                    "id": "zip-sym",
                    "name": "Zip Symlink Escape",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/sym.zip"),
                                "cmd": "bin/link",
                                "sha256": sha256_hex(&evil_zip_sym)
                            }
                        }
                    }
                },
                {
                    "id": "tar-slip",
                    "name": "Tar Slip",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/slip.tar.gz"),
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&evil_tar_slip)
                            }
                        }
                    }
                },
                {
                    "id": "tar-sym",
                    "name": "Tar Symlink Escape",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/sym.tar.gz"),
                                "cmd": "bin/link",
                                "sha256": sha256_hex(&evil_tar_sym)
                            }
                        }
                    }
                }
            ]
        }))
        .expect("registry");

        let mut routes = BTreeMap::new();
        routes.insert("/registry.json".to_owned(), registry_json);
        routes.insert("/dl/slip.zip".to_owned(), evil_zip_slip);
        routes.insert("/dl/sym.zip".to_owned(), evil_zip_sym);
        routes.insert("/dl/slip.tar.gz".to_owned(), evil_tar_slip);
        routes.insert("/dl/sym.tar.gz".to_owned(), evil_tar_sym);
        let routes = Arc::new(routes);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let _res = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let routes = Arc::clone(&routes);
                                async move {
                                    let path = req.uri().path().to_owned();
                                    let body = routes.get(&path).cloned().unwrap_or_default();
                                    Ok::<_, hyper::Error>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from(body)))
                                            .expect("resp"),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_host_platform("linux-x86_64");

        for id in ["zip-slip", "zip-sym", "tar-slip", "tar-sym"] {
            let err = mgr
                .install(id)
                .await
                .expect_err(&format!("malicious archive `{id}` must be rejected"));
            assert!(
                matches!(err, AcpRegistryError::UnsafeArchive(_)),
                "expected UnsafeArchive for `{id}`, got {err:?}"
            );
        }

        // Verify zero escaped files and zero leftover staging dirs.
        assert!(!mgr.registry_root_dir().join("escaped.txt").exists());
        assert!(!mgr.registry_root_dir().join("escaped-tar.txt").exists());
        if let Ok(entries) = fs::read_dir(mgr.registry_root_dir()) {
            for e in entries.flatten() {
                assert!(
                    !e.file_name().to_string_lossy().starts_with(".tmp-"),
                    "staging dir should be cleaned on extraction error"
                );
            }
        }

        server_task.abort();
    }

    #[tokio::test]
    async fn npx_and_uvx_install_resolve_local_runtimes_and_reject_when_missing() {
        let registry_json = serde_json::to_vec(&json!({
            "agents": [
                {
                    "id": "npx-agent",
                    "name": "NPX Agent",
                    "version": "0.5.0",
                    "description": "Runs via npx",
                    "distribution": {
                        "npx": {
                            "package": "@acme/acp-agent@0.5.0",
                            "args": ["--stdio"],
                            "env": { "LOG_LEVEL": "warn" }
                        }
                    }
                },
                {
                    "id": "uvx-agent",
                    "name": "UVX Agent",
                    "version": "0.3.1",
                    "description": "Runs via uvx",
                    "distribution": {
                        "uvx": {
                            "package": "acme-acp==0.3.1",
                            "args": ["acp"]
                        }
                    }
                }
            ]
        }))
        .expect("registry");

        let mut routes = BTreeMap::new();
        routes.insert("/registry.json".to_owned(), registry_json);
        let (base_url, _, server_task) = spawn_mock_registry_server(routes).await;

        let dir = TempDir::new().expect("tempdir");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("bin dir");
        create_fake_executable(&bin_dir, "node");
        create_fake_executable(&bin_dir, "npx");
        create_fake_executable(&bin_dir, "uvx");

        let mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_strict_search_path(bin_dir.as_os_str().to_os_string());

        let npx = mgr.install("npx-agent").await.expect("install npx");
        assert_eq!(npx.distribution_kind, AcpDistributionKind::Npx);
        assert_eq!(npx.command, PathBuf::from("npx"));
        assert_eq!(npx.args, vec!["-y", "@acme/acp-agent@0.5.0", "--stdio"]);
        assert_eq!(npx.env.get("LOG_LEVEL").map(String::as_str), Some("warn"));
        assert!(npx.install_dir.is_none());

        let uvx = mgr.install("uvx-agent").await.expect("install uvx");
        assert_eq!(uvx.distribution_kind, AcpDistributionKind::Uvx);
        assert_eq!(uvx.command, PathBuf::from("uvx"));
        assert_eq!(uvx.args, vec!["acme-acp==0.3.1", "acp"]);
        assert!(uvx.install_dir.is_none());

        // Missing runtimes under an empty search PATH must fail with RuntimeUnavailable.
        let empty_bin = dir.path().join("empty-bin");
        fs::create_dir_all(&empty_bin).expect("empty bin");
        let mgr_missing = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_strict_search_path(empty_bin.as_os_str().to_os_string());

        assert!(matches!(
            mgr_missing.install("npx-agent").await,
            Err(AcpRegistryError::RuntimeUnavailable(_))
        ));
        assert!(matches!(
            mgr_missing.install("uvx-agent").await,
            Err(AcpRegistryError::RuntimeUnavailable(_))
        ));

        server_task.abort();
    }

    #[tokio::test]
    async fn registry_cache_hits_within_ttl_and_falls_back_to_stale_disk_cache_offline() {
        let registry_json = serde_json::to_vec(&json!({
            "agents": [
                {
                    "id": "cached-agent",
                    "name": "Cached Agent",
                    "version": "1.0.0",
                    "description": "Offline resilient",
                    "distribution": {
                        "npx": { "package": "@acme/cached@1.0.0" }
                    }
                }
            ]
        }))
        .expect("registry");

        let mut routes = BTreeMap::new();
        routes.insert("/registry.json".to_owned(), registry_json);
        let (base_url, hits, server_task) = spawn_mock_registry_server(routes).await;
        let url = format!("{base_url}/registry.json");

        let dir = TempDir::new().expect("tempdir");
        let mgr = AcpRegistryManager::new(dir.path(), None).with_registry_url(url.clone());

        // 1. Live fetch populates memory & disk cache.
        let first = mgr.list(false, &[]).await.expect("first fetch");
        assert!(!first.from_cache);
        assert!(first.warning.is_none());
        assert_eq!(first.entries.len(), 1);
        assert_eq!(hits.load(Ordering::Acquire), 1);
        assert!(mgr.cache_path().is_file());

        // 2. Second call within 15m TTL hits cache without another HTTP request.
        let second = mgr.list(false, &[]).await.expect("cached list");
        assert!(second.from_cache);
        assert!(second.warning.is_none());
        assert_eq!(hits.load(Ordering::Acquire), 1);

        // 3. Shut down server and backdate disk cache past TTL -> new manager falls back to stale cache!
        server_task.abort();
        let _aborted = server_task.await;
        let raw_cache = fs::read_to_string(mgr.cache_path()).expect("read disk cache");
        let mut parsed: Value = serde_json::from_str(&raw_cache).expect("parse disk cache");
        parsed["fetchedAtMs"] = json!(1_000_000_i64);
        fs::write(
            mgr.cache_path(),
            serde_json::to_vec_pretty(&parsed).expect("serialize stale cache"),
        )
        .expect("write stale cache");

        let offline_mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(url)
            .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));

        let fallback = offline_mgr.list(false, &[]).await.expect("stale fallback");
        assert!(fallback.from_cache);
        assert!(
            fallback
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("Using cached ACP Registry")),
            "expected stale cache warning, got: {:?}",
            fallback.warning
        );
        assert_eq!(fallback.entries.len(), 1);
        assert_eq!(fallback.entries[0].id, "cached-agent");
    }

    fn build_tar_gz_with_files_and_symlinks(
        files: &[(&str, &[u8])],
        symlinks: &[(&str, &str)],
    ) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut tar_builder = tar::Builder::new(encoder);
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar_builder
                .append_data(&mut header, path, *content)
                .expect("append tar file");
        }
        for (link_path, target) in symlinks {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            tar_builder
                .append_link(&mut header, link_path, target)
                .expect("append tar symlink");
        }
        let encoder = tar_builder.into_inner().expect("finish tar");
        encoder.finish().expect("finish gzip")
    }

    fn build_zip_with_files_and_symlinks(
        files: &[(&str, &[u8])],
        symlinks: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (path, content) in files {
            writer.start_file(*path, opts).expect("start zip file");
            writer.write_all(content).expect("write zip file");
        }
        for (link_path, target) in symlinks {
            writer
                .add_symlink(*link_path, *target, SimpleFileOptions::default())
                .expect("add zip symlink");
        }
        writer.finish().expect("finish zip").into_inner()
    }

    #[tokio::test]
    async fn binary_install_rejects_symlink_chain_escape_and_dangling_symlinks_in_tar_and_zip() {
        // Symlink chain: `a/b/c/d -> ../../..` (lands on staging root lexically) +
        // `e -> a/b/c/d/..` (lexically looks inside staging root, yet resolves to staging root's
        // parent on disk!).
        let chain_files: &[(&str, &[u8])] = &[("bin/app", b"#!/bin/sh\necho ok\n")];
        let chain_links: &[(&str, &str)] = &[("a/b/c/d", "../../.."), ("e", "a/b/c/d/..")];
        let tar_chain = build_tar_gz_with_files_and_symlinks(chain_files, chain_links);
        let zip_chain = build_zip_with_files_and_symlinks(chain_files, chain_links);

        let dangling_links: &[(&str, &str)] = &[("bin/dangling", "missing-target")];
        let tar_dangling = build_tar_gz_with_files_and_symlinks(chain_files, dangling_links);
        let zip_dangling = build_zip_with_files_and_symlinks(chain_files, dangling_links);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        let registry_json = serde_json::to_vec(&json!({
            "agents": [
                {
                    "id": "tar-chain",
                    "name": "Tar Symlink Chain",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/chain.tar.gz"),
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&tar_chain)
                            }
                        }
                    }
                },
                {
                    "id": "zip-chain",
                    "name": "Zip Symlink Chain",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/chain.zip"),
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&zip_chain)
                            }
                        }
                    }
                },
                {
                    "id": "tar-dangling",
                    "name": "Tar Dangling Symlink",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/dangling.tar.gz"),
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&tar_dangling)
                            }
                        }
                    }
                },
                {
                    "id": "zip-dangling",
                    "name": "Zip Dangling Symlink",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": format!("{base_url}/dl/dangling.zip"),
                                "cmd": "bin/app",
                                "sha256": sha256_hex(&zip_dangling)
                            }
                        }
                    }
                }
            ]
        }))
        .expect("registry");

        let mut routes = BTreeMap::new();
        routes.insert("/registry.json".to_owned(), registry_json);
        routes.insert("/dl/chain.tar.gz".to_owned(), tar_chain);
        routes.insert("/dl/chain.zip".to_owned(), zip_chain);
        routes.insert("/dl/dangling.tar.gz".to_owned(), tar_dangling);
        routes.insert("/dl/dangling.zip".to_owned(), zip_dangling);
        let routes = Arc::new(routes);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let _res = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let routes = Arc::clone(&routes);
                                async move {
                                    let path = req.uri().path().to_owned();
                                    let body = routes.get(&path).cloned().unwrap_or_default();
                                    Ok::<_, hyper::Error>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from(body)))
                                            .expect("resp"),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_host_platform("linux-x86_64");

        for id in ["tar-chain", "zip-chain", "tar-dangling", "zip-dangling"] {
            let err = mgr
                .install(id)
                .await
                .expect_err(&format!("symlink attack `{id}` must fail closed"));
            assert!(
                matches!(err, AcpRegistryError::UnsafeArchive(_)),
                "expected UnsafeArchive for `{id}`, got {err:?}"
            );
            assert!(
                !mgr.registry_root_dir().join(id).exists(),
                "rejected install `{id}` must not leave final directory behind"
            );
        }

        if let Ok(entries) = fs::read_dir(mgr.registry_root_dir()) {
            for entry in entries.flatten() {
                assert!(
                    !entry.file_name().to_string_lossy().starts_with(".tmp-"),
                    "staging dir must be cleaned after post-extraction symlink rejection"
                );
            }
        }

        server_task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn binary_install_allows_valid_intra_archive_relative_symlink() {
        let files: &[(&str, &[u8])] = &[("bin/real-acp", b"#!/bin/sh\necho ok\n")];
        let links: &[(&str, &str)] = &[("bin/mock-acp", "real-acp")];
        let tar_ok = build_tar_gz_with_files_and_symlinks(files, links);
        let zip_ok = build_zip_with_files_and_symlinks(files, links);

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let base_url = format!("http://{addr}");

        let registry_json = serde_json::to_vec(&json!({
            "agents": [
                {
                    "id": "tar-safe-link",
                    "name": "Tar Safe Link",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "darwin-aarch64": {
                                "archive": format!("{base_url}/dl/safe.tar.gz"),
                                "cmd": "bin/mock-acp",
                                "sha256": sha256_hex(&tar_ok)
                            }
                        }
                    }
                },
                {
                    "id": "zip-safe-link",
                    "name": "Zip Safe Link",
                    "version": "1.0.0",
                    "distribution": {
                        "binary": {
                            "darwin-aarch64": {
                                "archive": format!("{base_url}/dl/safe.zip"),
                                "cmd": "bin/mock-acp",
                                "sha256": sha256_hex(&zip_ok)
                            }
                        }
                    }
                }
            ]
        }))
        .expect("registry");

        let mut routes = BTreeMap::new();
        routes.insert("/registry.json".to_owned(), registry_json);
        routes.insert("/dl/safe.tar.gz".to_owned(), tar_ok);
        routes.insert("/dl/safe.zip".to_owned(), zip_ok);
        let routes = Arc::new(routes);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                tokio::spawn(async move {
                    let _res = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                                let routes = Arc::clone(&routes);
                                async move {
                                    let path = req.uri().path().to_owned();
                                    let body = routes.get(&path).cloned().unwrap_or_default();
                                    Ok::<_, hyper::Error>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from(body)))
                                            .expect("resp"),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let mgr = AcpRegistryManager::new(dir.path(), None)
            .with_registry_url(format!("{base_url}/registry.json"))
            .with_host_platform("darwin-aarch64");

        let tar_inst = mgr
            .install("tar-safe-link")
            .await
            .expect("valid intra-archive tar symlink should install");
        assert!(tar_inst.command.exists());

        let zip_inst = mgr
            .install("zip-safe-link")
            .await
            .expect("valid intra-archive zip symlink should install");
        assert!(zip_inst.command.exists());

        server_task.abort();
    }

    #[cfg(unix)]
    #[test]
    fn detect_local_cli_marks_codex_and_opencode_when_present_in_effective_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("tempdir");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let mock_codex = bin_dir.join("codex");
        fs::write(&mock_codex, "#!/bin/sh\necho codex 0.1.0\n").unwrap();
        fs::set_permissions(&mock_codex, fs::Permissions::from_mode(0o755)).unwrap();
        let mock_agy = bin_dir.join("agy");
        fs::write(&mock_agy, "#!/bin/sh\necho agy 1.5.23\n").unwrap();
        fs::set_permissions(&mock_agy, fs::Permissions::from_mode(0o755)).unwrap();

        let eff_path = OsString::from(bin_dir.as_os_str());
        assert!(detect_local_cli_for_registry_entry(
            "codex-acp",
            Some(&eff_path)
        ));
        assert!(detect_local_cli_for_registry_entry(
            "antigravity-acp",
            Some(&eff_path)
        ));
        assert!(detect_local_cli_for_registry_entry(
            "google-antigravity",
            Some(&eff_path)
        ));
        assert!(detect_local_cli_for_registry_entry(
            "antigravity",
            Some(&eff_path)
        ));
        assert!(!detect_local_cli_for_registry_entry(
            "opencode",
            Some(&eff_path)
        ));
        assert!(!detect_local_cli_for_registry_entry(
            "unknown-agent",
            Some(&eff_path)
        ));
    }
}
