//! Per-Agent version control, install-method detection, upstream version lookup (with 1h TTL
//! cache), one-click updates, and targeted version pinning / rollback.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::future::join_all;
use hyper::Method;
use pigcode_protocol::domain::{
    AgentInstallMethod, AgentInstanceOrigin, AgentVersionInfo, AgentVersionStatus,
};
use serde_json::Value;
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{Mutex as TokioMutex, OwnedMutexGuard};
use tracing::debug;

use crate::agents::acp::catalog::resolve_executable;
use crate::agents::normalize_cli_version;
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, capture_process_record,
    configure_isolated_command, resolve_windows_shim_command, terminate_process_tree,
};
use crate::capabilities::{
    AcpRegistryManager, InstanceProviderKind, detect_instance_provider, send_http_request,
};

/// Default TTL (`1h`) for cached upstream version metadata.
pub const DEFAULT_VERSION_CACHE_TTL: Duration = Duration::from_secs(3600);

/// Timeout (`5s`) for upstream HTTP version queries.
pub const UPSTREAM_HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum HTTP response size (`8 MiB`) accepted for upstream version metadata.
pub const UPSTREAM_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Timeout (`4s`) for local `brew info --json=v2` queries.
pub const BREW_INFO_TIMEOUT: Duration = Duration::from_secs(4);

/// Maximum execution time (`180s`) for an Agent version update or rollback subprocess.
pub const UPDATE_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(180);

/// Maximum number of stable versions returned in `AgentVersionInfo.available_versions`.
pub const MAX_AVAILABLE_VERSIONS: usize = 12;

/// Maximum length of a caller-supplied `targetVersion` string.
pub const MAX_TARGET_VERSION_LEN: usize = 64;

/// Maximum bytes read from each stdout/stderr pipe of an update subprocess (`256 KiB`).
const MAX_SUBPROCESS_OUTPUT_BYTES: usize = 256 * 1024;

/// Default npm registry base URL.
pub const DEFAULT_NPM_REGISTRY_URL: &str = "https://registry.npmjs.org";
const CODEX_NPM_PACKAGE: &str = "@openai/codex";

/// Default Claude Code native installer latest release URL.
pub const DEFAULT_CLAUDE_RELEASES_URL: &str =
    "https://downloads.claude.ai/claude-code-releases/latest";

/// Default Antigravity native installer manifest base URL.
pub const DEFAULT_ANTIGRAVITY_MANIFEST_BASE_URL: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

/// Errors returned by [`AgentVersionManager`] operations.
#[derive(Debug, Error)]
pub enum AgentVersionError {
    #[error("{0}")]
    InvalidParams(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Unavailable(String),

    #[error("{0}")]
    UpdateFailed(String),
}

/// Injectable upstream endpoints and timeouts (overridden in offline integration tests).
#[derive(Debug, Clone)]
pub struct AgentVersionEndpoints {
    pub npm_registry_base: String,
    pub claude_latest_url: String,
    pub antigravity_manifest_base: String,
    pub host_platform_override: Option<String>,
    pub cache_ttl: Duration,
    pub http_timeout: Duration,
    pub brew_timeout: Duration,
    pub update_timeout: Duration,
}

impl Default for AgentVersionEndpoints {
    fn default() -> Self {
        Self {
            npm_registry_base: DEFAULT_NPM_REGISTRY_URL.to_owned(),
            claude_latest_url: DEFAULT_CLAUDE_RELEASES_URL.to_owned(),
            antigravity_manifest_base: DEFAULT_ANTIGRAVITY_MANIFEST_BASE_URL.to_owned(),
            host_platform_override: None,
            cache_ttl: DEFAULT_VERSION_CACHE_TTL,
            http_timeout: UPSTREAM_HTTP_TIMEOUT,
            brew_timeout: BREW_INFO_TIMEOUT,
            update_timeout: UPDATE_SUBPROCESS_TIMEOUT,
        }
    }
}

/// Parsed SemVer 2.0.0 version used for strict ordering (`major.minor.patch[-prerelease]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSemver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<PrereleaseIdent>,
}

/// Single dot-separated prerelease identifier per SemVer 2.0.0 §11.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereleaseIdent {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PrereleaseIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            // SemVer §11.4.3: numeric identifiers always have lower precedence than non-numeric.
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ParsedSemver {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    // SemVer §11.3: normal release has higher precedence than a pre-release.
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => {
                        for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                            let ord = a.cmp(b);
                            if ord != Ordering::Equal {
                                return ord;
                            }
                        }
                        self.prerelease.len().cmp(&other.prerelease.len())
                    }
                },
            )
    }
}

impl PartialOrd for ParsedSemver {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a `MAJOR.MINOR.PATCH[-prerelease][+build]` version string (tolerating optional leading
/// `v`/`V`). Build metadata (`+...`) is ignored for precedence per SemVer 2.0.0 §10.
#[must_use]
pub fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let without_build = match trimmed.split_once('+') {
        Some((before, build)) => {
            if build.is_empty()
                || !build
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return None;
            }
            before
        }
        None => trimmed,
    };

    let (core, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };

    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_str {
        if pre.is_empty() {
            return None;
        }
        for seg in pre.split('.') {
            if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return None;
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) {
                prerelease.push(PrereleaseIdent::Numeric(seg.parse().ok()?));
            } else {
                prerelease.push(PrereleaseIdent::AlphaNum(seg.to_owned()));
            }
        }
    }

    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// Strictly compares two semver strings according to SemVer 2.0.0 precedence.
/// Returns `None` if either version cannot be parsed as semver.
#[must_use]
pub fn compare_semver(current: &str, latest: &str) -> Option<Ordering> {
    let a = parse_semver(current)?;
    let b = parse_semver(latest)?;
    Some(a.cmp(&b))
}

/// Computes [`AgentVersionStatus`] by comparing `current` against `latest`.
#[must_use]
pub fn compute_version_status(current: Option<&str>, latest: Option<&str>) -> AgentVersionStatus {
    let (Some(cur), Some(lat)) = (current, latest) else {
        return AgentVersionStatus::Unknown;
    };
    match compare_semver(cur, lat) {
        Some(Ordering::Less) => AgentVersionStatus::UpdateAvailable,
        Some(Ordering::Equal | Ordering::Greater) => AgentVersionStatus::Current,
        None => AgentVersionStatus::Unknown,
    }
}

/// Strictly validates a caller-supplied `targetVersion` against
/// `^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$` (max 64 ASCII chars, zero shell metacharacters).
pub fn validate_target_version(raw: &str) -> Result<String, AgentVersionError> {
    if raw.is_empty() || raw.len() > MAX_TARGET_VERSION_LEN {
        return Err(AgentVersionError::InvalidParams(format!(
            "targetVersion must be 1..={MAX_TARGET_VERSION_LEN} ASCII semver characters"
        )));
    }
    if raw.bytes().any(|b| !b.is_ascii() || b.is_ascii_control()) {
        return Err(AgentVersionError::InvalidParams(
            "targetVersion contains invalid control or non-ASCII characters".to_owned(),
        ));
    }

    let (core, pre_opt) = match raw.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (raw, None),
    };

    let mut core_parts = core.split('.');
    let mut part_count = 0usize;
    for seg in &mut core_parts {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) || seg.parse::<u64>().is_err()
        {
            return Err(AgentVersionError::InvalidParams(format!(
                "targetVersion `{raw}` must match `MAJOR.MINOR.PATCH` (optional `-prerelease`)"
            )));
        }
        part_count += 1;
    }
    if part_count != 3 {
        return Err(AgentVersionError::InvalidParams(format!(
            "targetVersion `{raw}` must match `MAJOR.MINOR.PATCH` (optional `-prerelease`)"
        )));
    }

    if let Some(pre) = pre_opt
        && (pre.is_empty()
            || pre.starts_with('.')
            || pre.ends_with('.')
            || pre.contains("..")
            || !pre
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')))
    {
        return Err(AgentVersionError::InvalidParams(format!(
            "targetVersion `{raw}` has an invalid prerelease suffix"
        )));
    }

    Ok(raw.to_owned())
}

/// Input metadata used to classify how a single Agent instance's CLI binary was installed.
#[derive(Debug, Clone)]
pub struct AgentInstallDetectInput<'a> {
    pub driver_kind: Option<&'a str>,
    pub instance_id: &'a str,
    pub agent_id: &'a str,
    pub preset_id: Option<&'a str>,
    pub origin: Option<AgentInstanceOrigin>,
    pub registry_id: Option<&'a str>,
    pub binary_path: Option<&'a Path>,
    pub current_version: Option<&'a str>,
}

/// Upstream source describing where latest version & release history should be fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamVersionSource {
    NpmPackage {
        package_name: String,
    },
    ClaudeNative {
        npm_package: String,
    },
    AntigravityNative,
    Homebrew {
        is_cask: bool,
        formula_or_cask: String,
        fallback_npm_package: Option<String>,
    },
    AcpRegistry {
        registry_id: String,
    },
    None,
}

impl UpstreamVersionSource {
    /// Deterministic cache key used to deduplicate upstream fetches across multi-instances.
    #[must_use]
    pub fn cache_key(&self, platform: &str) -> Option<String> {
        match self {
            Self::NpmPackage { package_name } => Some(format!("npm:{package_name}")),
            Self::ClaudeNative { .. } => Some("claude-native".to_owned()),
            Self::AntigravityNative => Some(format!("antigravity:{platform}")),
            Self::Homebrew {
                is_cask,
                formula_or_cask,
                ..
            } => Some(format!(
                "brew:{}:{formula_or_cask}",
                if *is_cask { "cask" } else { "formula" }
            )),
            Self::AcpRegistry { registry_id } => Some(format!("acp-registry:{registry_id}")),
            Self::None => None,
        }
    }
}

/// Complete local install-method classification for an Agent instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedInstallMethod {
    pub provider: InstanceProviderKind,
    pub install_method: AgentInstallMethod,
    pub install_method_label: String,
    pub package_name: Option<String>,
    pub can_update: bool,
    pub supports_version_pinning: bool,
    pub update_command: Option<String>,
    pub brew_formula_or_cask: Option<String>,
    pub npm_prefix: Option<PathBuf>,
    pub resolved_binary: Option<PathBuf>,
    pub canonical_binary: Option<PathBuf>,
    pub registry_id: Option<String>,
    pub lock_key: String,
    pub upstream_source: UpstreamVersionSource,
}

/// Classifies an Agent binary's installation method, package name, upgrade/pinning capabilities,
/// and upstream lookup strategy cleanly across macOS, Linux, and Windows.
#[must_use]
pub fn detect_agent_install_method(input: &AgentInstallDetectInput<'_>) -> DetectedInstallMethod {
    let provider = input.driver_kind.map_or_else(
        || {
            detect_instance_provider(
                input.agent_id,
                input.instance_id,
                input.preset_id,
                input.binary_path,
                &Value::Null,
            )
        },
        super::instance_auth::provider_for_driver,
    );

    let resolved_binary = input
        .binary_path
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let canonical_binary = resolved_binary
        .as_deref()
        .and_then(|p| fs::canonicalize(p).ok());

    let raw_orig = resolved_binary
        .as_deref()
        .map(normalize_path_slashes)
        .unwrap_or_default();
    let canon_orig = canonical_binary
        .as_deref()
        .map(normalize_path_slashes)
        .unwrap_or_else(|| raw_orig.clone());
    let raw_lower = raw_orig.to_ascii_lowercase();
    let canon_lower = canon_orig.to_ascii_lowercase();

    let package_name = resolve_package_name(
        provider,
        input.preset_id,
        resolved_binary.as_deref(),
        &raw_orig,
        &canon_orig,
        input.current_version,
    );

    // 1. Official ACP Registry managed instance.
    if matches!(input.origin, Some(AgentInstanceOrigin::Registry))
        || input.registry_id.is_some_and(|s| !s.trim().is_empty())
    {
        let reg_id = input
            .registry_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(input.instance_id)
            .to_owned();
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::AcpRegistry,
            install_method_label: "官方 ACP 目录".to_owned(),
            package_name,
            can_update: true,
            supports_version_pinning: false,
            update_command: None,
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: Some(reg_id.clone()),
            lock_key: format!("registry:{reg_id}"),
            upstream_source: UpstreamVersionSource::AcpRegistry {
                registry_id: reg_id,
            },
        };
    }

    // A user command is not a managed installation. For Grok Build the
    // executable is Node itself, not the SDK. Never upgrade Node here.
    if matches!(input.driver_kind, Some("acpRegistry" | "cursor")) {
        let label = if input.driver_kind == Some("cursor") {
            "本地 Cursor SDK"
        } else {
            "自管 ACP 命令"
        };
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::Manual,
            install_method_label: label.into(),
            package_name: None,
            can_update: false,
            supports_version_pinning: false,
            update_command: None,
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key: format!("instance:{}", input.instance_id),
            upstream_source: UpstreamVersionSource::None,
        };
    }

    // 2. Binary path unavailable -> Unknown.
    if resolved_binary.is_none() {
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::Unknown,
            install_method_label: "未知".to_owned(),
            package_name: package_name.clone(),
            can_update: false,
            supports_version_pinning: false,
            update_command: recommended_manual_command(provider, package_name.as_deref()),
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary: None,
            canonical_binary: None,
            registry_id: None,
            lock_key: format!("instance:{}", input.instance_id),
            upstream_source: default_upstream_for_provider(provider, package_name.as_deref()),
        };
    }

    let lock_key = canonical_binary
        .as_deref()
        .or(resolved_binary.as_deref())
        .map_or_else(
            || format!("instance:{}", input.instance_id),
            |p| format!("bin:{}", p.to_string_lossy()),
        );

    // 3. Nix store.
    if canon_lower.contains("/nix/store/") || raw_lower.contains("/nix/store/") {
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::Nix,
            install_method_label: "Nix".to_owned(),
            package_name: package_name.clone(),
            can_update: false,
            supports_version_pinning: false,
            update_command: None,
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: default_upstream_for_provider(provider, package_name.as_deref()),
        };
    }

    // 4. mise (excluding `/mise/installs/node/` which hosts npm global binaries).
    let is_mise_shim = raw_lower.contains("/mise/shims/")
        || canon_lower.contains("/mise/shims/")
        || raw_lower.contains("/mise/command-wrappers/")
        || canon_lower.contains("/mise/command-wrappers/");
    let is_mise_non_node_install = (canon_lower.contains("/mise/installs/")
        && !canon_lower.contains("/mise/installs/node/"))
        || (raw_lower.contains("/mise/installs/") && !raw_lower.contains("/mise/installs/node/"));
    if is_mise_shim || is_mise_non_node_install {
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::Mise,
            install_method_label: "mise".to_owned(),
            package_name: package_name.clone(),
            can_update: false,
            supports_version_pinning: false,
            update_command: None,
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: default_upstream_for_provider(provider, package_name.as_deref()),
        };
    }

    // 5. Homebrew Formula (`/cellar/<formula>/`), skipping Node formulas that actually house
    //    `node_modules/` packages installed via npm.
    if let Some(formula) = extract_segment_after(&canon_orig, &canon_lower, "/cellar/")
        .or_else(|| extract_segment_after(&raw_orig, &raw_lower, "/cellar/"))
        .filter(|seg| is_safe_brew_token(seg))
    {
        let is_node_formula_with_npm = (formula.eq_ignore_ascii_case("node")
            || formula.to_ascii_lowercase().starts_with("node@"))
            && (canon_lower.contains("/node_modules/") || raw_lower.contains("/node_modules/"));
        if !is_node_formula_with_npm {
            return DetectedInstallMethod {
                provider,
                install_method: AgentInstallMethod::HomebrewFormula,
                install_method_label: "Homebrew".to_owned(),
                package_name: package_name.clone(),
                can_update: true,
                supports_version_pinning: false,
                update_command: Some(format!("brew upgrade {formula}")),
                brew_formula_or_cask: Some(formula.clone()),
                npm_prefix: None,
                resolved_binary,
                canonical_binary,
                registry_id: None,
                lock_key,
                upstream_source: UpstreamVersionSource::Homebrew {
                    is_cask: false,
                    formula_or_cask: formula,
                    // Only the formula tells us what an unpinned upgrade will install.
                    fallback_npm_package: package_name
                        .filter(|_| provider != InstanceProviderKind::OpenCode),
                },
            };
        }
    }

    // 6. Homebrew Cask (`/caskroom/<cask>/`).
    if let Some(cask) = extract_segment_after(&canon_orig, &canon_lower, "/caskroom/")
        .or_else(|| extract_segment_after(&raw_orig, &raw_lower, "/caskroom/"))
        .filter(|seg| is_safe_brew_token(seg))
    {
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::HomebrewCask,
            install_method_label: "Homebrew Cask".to_owned(),
            package_name: package_name.clone(),
            can_update: true,
            supports_version_pinning: false,
            update_command: Some(format!("brew upgrade --cask {cask}")),
            brew_formula_or_cask: Some(cask.clone()),
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: UpstreamVersionSource::Homebrew {
                is_cask: true,
                formula_or_cask: cask,
                // Only the formula tells us what an unpinned upgrade will install.
                fallback_npm_package: package_name
                    .filter(|_| provider != InstanceProviderKind::OpenCode),
            },
        };
    }

    // 7. Bun Global.
    if contains_any(
        &[&raw_lower, &canon_lower],
        &["/.bun/bin/", "/.bun/install/global/"],
    ) {
        let can_manage = package_name.is_some();
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::BunGlobal,
            install_method_label: "Bun 全局".to_owned(),
            package_name: package_name.clone(),
            can_update: can_manage,
            supports_version_pinning: can_manage,
            update_command: package_name
                .as_deref()
                .map(|package| plan_bun_global_update(package, "latest").display_command),
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: npm_or_provider_upstream(provider, package_name.as_deref()),
        };
    }

    // 8. pnpm Global.
    if contains_any(
        &[&raw_lower, &canon_lower],
        &[
            "/.local/share/pnpm/",
            "/library/pnpm/",
            "/pnpm/global/",
            "/appdata/local/pnpm/",
        ],
    ) {
        let can_manage = package_name.is_some();
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::PnpmGlobal,
            install_method_label: "pnpm 全局".to_owned(),
            package_name: package_name.clone(),
            can_update: can_manage,
            supports_version_pinning: can_manage,
            update_command: package_name
                .as_deref()
                .map(|p| format!("pnpm add -g {p}@latest")),
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: npm_or_provider_upstream(provider, package_name.as_deref()),
        };
    }

    // 9. Yarn Global.
    if contains_any(
        &[&raw_lower, &canon_lower],
        &[
            "/yarn/global/node_modules/",
            "/yarn/data/global/node_modules/",
        ],
    ) {
        let can_manage = package_name.is_some();
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::YarnGlobal,
            install_method_label: "Yarn 全局".to_owned(),
            package_name: package_name.clone(),
            can_update: can_manage,
            supports_version_pinning: can_manage,
            update_command: package_name
                .as_deref()
                .map(|p| format!("yarn global add {p}@latest")),
            brew_formula_or_cask: None,
            npm_prefix: None,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: npm_or_provider_upstream(provider, package_name.as_deref()),
        };
    }

    // 10. npm Global (`/lib/node_modules/<pkg>/` or `/node_modules/<pkg>/`).
    if contains_any(
        &[&canon_lower, &raw_lower],
        &["/lib/node_modules/", "/node_modules/"],
    ) {
        let custom_prefix = extract_custom_npm_prefix(&canon_orig, &canon_lower)
            .or_else(|| extract_custom_npm_prefix(&raw_orig, &raw_lower));
        let can_manage = package_name.is_some();
        let update_command = package_name.as_deref().map(|pkg| match &custom_prefix {
            Some(prefix) => format!("npm install -g --prefix {} {pkg}@latest", prefix.display()),
            None => format!("npm install -g {pkg}@latest"),
        });
        return DetectedInstallMethod {
            provider,
            install_method: AgentInstallMethod::NpmGlobal,
            install_method_label: "npm 全局".to_owned(),
            package_name: package_name.clone(),
            can_update: can_manage,
            supports_version_pinning: can_manage,
            update_command,
            brew_formula_or_cask: None,
            npm_prefix: custom_prefix,
            resolved_binary,
            canonical_binary,
            registry_id: None,
            lock_key,
            upstream_source: npm_or_provider_upstream(provider, package_name.as_deref()),
        };
    }

    // 11. Provider native installers.
    match provider {
        InstanceProviderKind::Claude => {
            let is_claude_native = contains_any(
                &[&canon_lower, &raw_lower],
                &["/.local/share/claude/", "/claude/versions/"],
            ) || raw_lower.ends_with("/.local/bin/claude.exe")
                || canon_lower.ends_with("/.local/bin/claude.exe")
                || raw_lower.ends_with("/.local/bin/claude");
            if is_claude_native {
                return DetectedInstallMethod {
                    provider,
                    install_method: AgentInstallMethod::Native,
                    install_method_label: "Claude 官方安装".to_owned(),
                    package_name: package_name.clone(),
                    can_update: true,
                    supports_version_pinning: true,
                    update_command: Some("claude update".to_owned()),
                    brew_formula_or_cask: None,
                    npm_prefix: None,
                    resolved_binary,
                    canonical_binary,
                    registry_id: None,
                    lock_key,
                    upstream_source: UpstreamVersionSource::ClaudeNative {
                        npm_package: package_name
                            .unwrap_or_else(|| "@anthropic-ai/claude-code".to_owned()),
                    },
                };
            }
        }
        InstanceProviderKind::Antigravity => {
            return DetectedInstallMethod {
                provider,
                install_method: AgentInstallMethod::Native,
                install_method_label: "Antigravity 官方安装".to_owned(),
                package_name: None,
                can_update: true,
                supports_version_pinning: false,
                update_command: Some("agy update".to_owned()),
                brew_formula_or_cask: None,
                npm_prefix: None,
                resolved_binary,
                canonical_binary,
                registry_id: None,
                lock_key,
                upstream_source: UpstreamVersionSource::AntigravityNative,
            };
        }
        InstanceProviderKind::OpenCode => {
            return DetectedInstallMethod {
                provider,
                install_method: AgentInstallMethod::Native,
                install_method_label: "OpenCode 官方安装".to_owned(),
                package_name: package_name.clone(),
                can_update: true,
                supports_version_pinning: true,
                update_command: Some("opencode upgrade".to_owned()),
                brew_formula_or_cask: None,
                npm_prefix: None,
                resolved_binary,
                canonical_binary,
                registry_id: None,
                lock_key,
                upstream_source: npm_or_provider_upstream(provider, package_name.as_deref()),
            };
        }
        InstanceProviderKind::Codex
        | InstanceProviderKind::GrokBuild
        | InstanceProviderKind::Other => {}
    }

    // 12. Manual fallback.
    DetectedInstallMethod {
        provider,
        install_method: AgentInstallMethod::Manual,
        install_method_label: "手动安装".to_owned(),
        package_name: package_name.clone(),
        can_update: false,
        supports_version_pinning: false,
        update_command: recommended_manual_command(provider, package_name.as_deref()),
        brew_formula_or_cask: None,
        npm_prefix: None,
        resolved_binary,
        canonical_binary,
        registry_id: None,
        lock_key,
        upstream_source: default_upstream_for_provider(provider, package_name.as_deref()),
    }
}

fn default_upstream_for_provider(
    provider: InstanceProviderKind,
    package_name: Option<&str>,
) -> UpstreamVersionSource {
    match provider {
        InstanceProviderKind::Antigravity => UpstreamVersionSource::AntigravityNative,
        _ => match package_name {
            Some(pkg) => UpstreamVersionSource::NpmPackage {
                package_name: pkg.to_owned(),
            },
            None => UpstreamVersionSource::None,
        },
    }
}

fn npm_or_provider_upstream(
    provider: InstanceProviderKind,
    package_name: Option<&str>,
) -> UpstreamVersionSource {
    match package_name {
        Some(pkg) => UpstreamVersionSource::NpmPackage {
            package_name: pkg.to_owned(),
        },
        None => default_upstream_for_provider(provider, None),
    }
}

fn recommended_manual_command(
    provider: InstanceProviderKind,
    package_name: Option<&str>,
) -> Option<String> {
    match provider {
        InstanceProviderKind::Claude => Some("claude update".to_owned()),
        InstanceProviderKind::Antigravity => Some("agy update".to_owned()),
        InstanceProviderKind::OpenCode => Some("opencode upgrade".to_owned()),
        InstanceProviderKind::Codex => {
            package_name.map(|pkg| format!("npm install -g {pkg}@latest"))
        }
        InstanceProviderKind::GrokBuild | InstanceProviderKind::Other => {
            package_name.map(|pkg| format!("npm install -g {pkg}@latest"))
        }
    }
}

fn resolve_package_name(
    provider: InstanceProviderKind,
    preset_id: Option<&str>,
    binary_path: Option<&Path>,
    raw_orig: &str,
    canon_orig: &str,
    current_version: Option<&str>,
) -> Option<String> {
    match provider {
        InstanceProviderKind::Claude => Some("@anthropic-ai/claude-code".to_owned()),
        InstanceProviderKind::Codex => {
            let stem = binary_stem_lowercase(binary_path);
            if stem.as_deref() == Some("codex-acp")
                || (stem.is_none()
                    && preset_id.is_some_and(|p| p.eq_ignore_ascii_case("codex-acp")))
            {
                Some("@zed-industries/codex-acp".to_owned())
            } else {
                Some(CODEX_NPM_PACKAGE.to_owned())
            }
        }
        InstanceProviderKind::OpenCode => {
            let canon_lower = canon_orig.to_ascii_lowercase();
            let raw_lower = raw_orig.to_ascii_lowercase();
            if contains_any(
                &[&canon_lower, &raw_lower],
                &["/@opencode/cli/", "/@opencode+cli@"],
            ) {
                return Some("@opencode/cli".to_owned());
            }
            if contains_any(
                &[&canon_lower, &raw_lower],
                &["/opencode-ai/", "/opencode-ai@"],
            ) {
                return Some("opencode-ai".to_owned());
            }
            if let Some(ver) = current_version.and_then(parse_semver) {
                if ver.major >= 2 {
                    return Some("@opencode/cli".to_owned());
                }
                return Some("opencode-ai".to_owned());
            }
            Some("@opencode/cli".to_owned())
        }
        InstanceProviderKind::Antigravity => None,
        InstanceProviderKind::GrokBuild | InstanceProviderKind::Other => {
            extract_npm_package_from_path(canon_orig)
                .or_else(|| extract_npm_package_from_path(raw_orig))
        }
    }
}

fn binary_stem_lowercase(path: Option<&Path>) -> Option<String> {
    let name = path?.file_name()?.to_string_lossy().to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stripped) = name.strip_suffix(ext)
            && !stripped.is_empty()
        {
            return Some(stripped.to_owned());
        }
    }
    (!name.is_empty()).then_some(name)
}

fn normalize_path_slashes(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    // Strip Windows extended-length prefix `//?/C:/...` -> `C:/...`.
    if let Some(stripped) = raw.strip_prefix("//?/") {
        stripped.to_owned()
    } else {
        raw
    }
}

fn contains_any(haystacks: &[&str], needles: &[&str]) -> bool {
    haystacks
        .iter()
        .any(|h| needles.iter().any(|n| h.contains(n)))
}

fn extract_segment_after(orig: &str, lower: &str, marker: &str) -> Option<String> {
    let idx = lower.find(marker)?;
    let start = idx + marker.len();
    let tail = orig.get(start..)?;
    let seg = tail.split('/').next()?.trim();
    if seg.is_empty() {
        None
    } else {
        Some(seg.to_owned())
    }
}

fn is_safe_brew_token(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 128
        && !seg.starts_with('-')
        && !seg.starts_with('.')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'@' | b'+' | b'.'))
}

fn is_safe_npm_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 214
        && !seg.starts_with('-')
        && !seg.starts_with('.')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
}

fn extract_npm_package_from_path(normalized_path: &str) -> Option<String> {
    let lower = normalized_path.to_ascii_lowercase();
    let marker = "/node_modules/";
    let idx = lower.rfind(marker)?;
    let tail = normalized_path.get(idx + marker.len()..)?;
    let mut parts = tail.split('/');
    let first = parts.next()?.trim();
    if first.is_empty() || first == ".bin" || first == ".pnpm" {
        return None;
    }
    if let Some(scope_body) = first.strip_prefix('@') {
        if !is_safe_npm_segment(scope_body) {
            return None;
        }
        let second = parts.next()?.trim();
        if !is_safe_npm_segment(second) {
            return None;
        }
        let full = format!("{first}/{second}");
        (full.len() <= 214).then_some(full)
    } else if is_safe_npm_segment(first) {
        Some(first.to_owned())
    } else {
        None
    }
}

fn extract_custom_npm_prefix(orig: &str, lower: &str) -> Option<PathBuf> {
    let idx = lower
        .rfind("/lib/node_modules/")
        .or_else(|| lower.rfind("/node_modules/"))?;
    let prefix_str = orig.get(..idx)?;
    let trimmed = prefix_str.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let trimmed_lower = trimmed.to_ascii_lowercase();
    // Standard default global prefixes do not require an explicit `--prefix` flag.
    if matches!(
        trimmed_lower.as_str(),
        "/usr" | "/usr/local" | "/opt/homebrew"
    ) || trimmed_lower.contains("/.nvm/versions/node/")
        || trimmed_lower.contains("/.volta/")
        || trimmed_lower.contains("/.fnm/")
        || trimmed_lower.contains("/mise/installs/node/")
        || trimmed_lower.contains("/.asdf/installs/nodejs/")
        || trimmed_lower.ends_with("/appdata/roaming/npm")
        || trimmed_lower.ends_with("/program files/nodejs")
    {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// Returns the Antigravity manifest platform key (`{darwin|linux|windows}_{arm64|amd64}`).
#[must_use]
pub fn current_antigravity_manifest_platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "windows",
        _ => "linux",
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "amd64",
    };
    format!("{os}_{arch}")
}

#[derive(Debug, Clone)]
struct CachedUpstreamVersion {
    latest_version: Option<String>,
    available_versions: Vec<String>,
    checked_at: Instant,
    checked_at_ms: i64,
    message: Option<String>,
}

struct AgentVersionManagerInner {
    endpoints: AgentVersionEndpoints,
    effective_path: Option<OsString>,
    process_tree: ProcessTreeRegistry,
    cache: StdMutex<HashMap<String, CachedUpstreamVersion>>,
    update_locks: StdMutex<HashMap<String, Weak<TokioMutex<()>>>>,
}

/// Manages Agent CLI install-method detection, upstream version checks (with 1h TTL cache),
/// serialized per-binary updates, and targeted version pinning / rollback.
#[derive(Clone)]
pub struct AgentVersionManager {
    inner: Arc<AgentVersionManagerInner>,
}

impl std::fmt::Debug for AgentVersionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentVersionManager")
            .field("endpoints", &self.inner.endpoints)
            .finish()
    }
}

/// Concrete CLI subprocess plan produced for a single update or version-pin operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedUpdateCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub display_command: String,
}

fn plan_bun_global_update(package: &str, version: &str) -> PlannedUpdateCommand {
    let package_spec = format!("{package}@{version}");
    let mut args = vec![
        OsString::from("add"),
        OsString::from("-g"),
        OsString::from(&package_spec),
    ];
    let mut display_command = format!("bun add -g {package_spec}");
    if package == CODEX_NPM_PACKAGE {
        // The version check reads the public release. Use the same registry for its platform packages.
        let registry = format!("--registry={DEFAULT_NPM_REGISTRY_URL}");
        display_command.push(' ');
        display_command.push_str(&registry);
        args.push(OsString::from(registry));
    }
    PlannedUpdateCommand {
        program: PathBuf::from("bun"),
        args,
        display_command,
    }
}

impl AgentVersionManager {
    /// Creates a new [`AgentVersionManager`] with default production upstream endpoints.
    #[must_use]
    pub fn new(effective_path: Option<OsString>, process_tree: ProcessTreeRegistry) -> Self {
        Self::with_endpoints(
            effective_path,
            process_tree,
            AgentVersionEndpoints::default(),
        )
    }

    /// Creates a new [`AgentVersionManager`] with custom endpoints/timeouts (used in tests).
    #[must_use]
    pub fn with_endpoints(
        effective_path: Option<OsString>,
        process_tree: ProcessTreeRegistry,
        endpoints: AgentVersionEndpoints,
    ) -> Self {
        Self {
            inner: Arc::new(AgentVersionManagerInner {
                endpoints,
                effective_path,
                process_tree,
                cache: StdMutex::new(HashMap::new()),
                update_locks: StdMutex::new(HashMap::new()),
            }),
        }
    }

    /// Returns the effective Antigravity manifest platform key (`{os}_{arch}`).
    #[must_use]
    pub fn antigravity_platform(&self) -> String {
        self.inner
            .endpoints
            .host_platform_override
            .clone()
            .unwrap_or_else(current_antigravity_manifest_platform)
    }

    /// Synchronously builds an [`AgentVersionInfo`] using ONLY local install-method detection and
    /// any unexpired cached upstream metadata — NEVER performs network I/O (`agent.list` path).
    #[must_use]
    pub fn build_cached_version_info(
        &self,
        input: &AgentInstallDetectInput<'_>,
    ) -> AgentVersionInfo {
        let detected = detect_agent_install_method(input);
        let current_version = input.current_version.and_then(normalize_cli_version);
        let platform = self.antigravity_platform();
        let cached = detected
            .upstream_source
            .cache_key(&platform)
            .and_then(|key| self.get_unexpired_cache(&key));

        assemble_version_info(&detected, current_version, cached.as_ref())
    }

    /// Checks upstream versions for a slice of Agent targets concurrently, deduplicating shared
    /// upstream sources by cache key and respecting the 1h cache TTL unless `force_refresh` is set.
    pub async fn check_versions(
        &self,
        targets: &[AgentInstallDetectInput<'_>],
        acp_registry: &AcpRegistryManager,
        force_refresh: bool,
    ) -> (BTreeMap<String, AgentVersionInfo>, i64) {
        let platform = self.antigravity_platform();
        let detected_list: Vec<(String, Option<String>, DetectedInstallMethod)> = targets
            .iter()
            .map(|input| {
                let detected = detect_agent_install_method(input);
                let current_version = input.current_version.and_then(normalize_cli_version);
                (input.instance_id.to_owned(), current_version, detected)
            })
            .collect();

        // Deduplicate upstream fetches by cache_key across all targets.
        let mut unique_sources: BTreeMap<String, UpstreamVersionSource> = BTreeMap::new();
        for (_, _, detected) in &detected_list {
            if let Some(key) = detected.upstream_source.cache_key(&platform) {
                if !force_refresh && self.get_unexpired_cache(&key).is_some() {
                    continue;
                }
                unique_sources
                    .entry(key)
                    .or_insert_with(|| detected.upstream_source.clone());
            }
        }

        // If any target relies on ACP Registry, fetch the registry list ONCE (deduplicated).
        let needs_registry = unique_sources
            .values()
            .any(|src| matches!(src, UpstreamVersionSource::AcpRegistry { .. }));
        let registry_versions: Option<Result<HashMap<String, String>, String>> = if needs_registry {
            Some(match acp_registry.list(force_refresh, &[]).await {
                Ok(res) => {
                    let map = res
                        .entries
                        .into_iter()
                        .filter_map(|entry| {
                            normalize_cli_version(&entry.version).map(|ver| (entry.id, ver))
                        })
                        .collect();
                    Ok(map)
                }
                Err(err) => Err(err.to_string()),
            })
        } else {
            None
        };

        let fetch_futs = unique_sources.into_iter().map(|(key, source)| {
            let platform_ref = platform.clone();
            let reg_ref = registry_versions.as_ref();
            async move {
                let fetched = self
                    .fetch_upstream_source(&source, &platform_ref, reg_ref)
                    .await;
                (key, fetched)
            }
        });
        let fetched_results = join_all(fetch_futs).await;
        let mut fetched_map: HashMap<String, CachedUpstreamVersion> =
            HashMap::with_capacity(fetched_results.len());

        {
            let mut guard = self
                .inner
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (key, entry) in fetched_results {
                // Only cache successful results so transient upstream errors never poison the
                // 1h TTL cache or clobber previously valid metadata on failed `forceRefresh`.
                if entry.latest_version.is_some() || !entry.available_versions.is_empty() {
                    guard.insert(key.clone(), entry.clone());
                }
                fetched_map.insert(key, entry);
            }
        }

        let checked_at_ms = Utc::now().timestamp_millis();
        let mut versions = BTreeMap::new();
        for (instance_id, current_version, detected) in detected_list {
            let entry = detected
                .upstream_source
                .cache_key(&platform)
                .and_then(|key| {
                    fetched_map
                        .get(&key)
                        .cloned()
                        .or_else(|| self.get_unexpired_cache(&key))
                });
            let info = assemble_version_info(&detected, current_version, entry.as_ref());
            versions.insert(instance_id, info);
        }

        (versions, checked_at_ms)
    }

    /// Acquires the per-runtime async lock (`lock_key`) so concurrent updates targeting the same
    /// underlying binary or package serialize cleanly.
    pub async fn acquire_update_lock(&self, lock_key: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut guard = self
                .inner
                .update_locks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = guard.get(lock_key).and_then(Weak::upgrade) {
                existing
            } else {
                let created = Arc::new(TokioMutex::new(()));
                guard.insert(lock_key.to_owned(), Arc::downgrade(&created));
                created
            }
        };
        lock.lock_owned().await
    }

    /// Clears a single upstream cache entry (e.g. after a binary update finishes).
    pub fn invalidate_cache_for(&self, detected: &DetectedInstallMethod) {
        let platform = self.antigravity_platform();
        if let Some(key) = detected.upstream_source.cache_key(&platform) {
            let mut guard = self
                .inner
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(&key);
        }
    }

    /// Builds the exact direct (no-shell) update or version-pin command for a detected install
    /// method. Returns `Err(InvalidParams)` when updates or pinning are unsupported.
    pub fn plan_cli_update_command(
        detected: &DetectedInstallMethod,
        target_version: Option<&str>,
    ) -> Result<PlannedUpdateCommand, AgentVersionError> {
        let validated_target = match target_version {
            Some(raw) => Some(validate_target_version(raw)?),
            None => None,
        };

        if validated_target.is_some() && !detected.supports_version_pinning {
            return Err(AgentVersionError::InvalidParams(format!(
                "安装方式「{}」不支持指定版本切换或回滚",
                detected.install_method_label
            )));
        }

        if !detected.can_update {
            let hint = detected
                .update_command
                .as_deref()
                .map_or_else(String::new, |cmd| format!("（建议手动执行：`{cmd}`）"));
            return Err(AgentVersionError::InvalidParams(format!(
                "安装方式「{}」不支持自动更新{hint}",
                detected.install_method_label
            )));
        }

        let spec_ver = validated_target.as_deref().unwrap_or("latest");
        match detected.install_method {
            AgentInstallMethod::NpmGlobal => {
                let pkg = detected.package_name.as_deref().ok_or_else(|| {
                    AgentVersionError::InvalidParams("无法解析 npm 包名，请手动更新".to_owned())
                })?;
                let mut args = vec![OsString::from("install"), OsString::from("-g")];
                let mut display = String::from("npm install -g");
                if let Some(ref prefix) = detected.npm_prefix {
                    args.push(OsString::from("--prefix"));
                    args.push(prefix.as_os_str().to_os_string());
                    display.push_str(&format!(" --prefix {}", prefix.display()));
                }
                let pkg_spec = format!("{pkg}@{spec_ver}");
                args.push(OsString::from(&pkg_spec));
                display.push_str(&format!(" {pkg_spec}"));
                Ok(PlannedUpdateCommand {
                    program: PathBuf::from("npm"),
                    args,
                    display_command: display,
                })
            }
            AgentInstallMethod::BunGlobal => {
                let pkg = detected.package_name.as_deref().ok_or_else(|| {
                    AgentVersionError::InvalidParams("无法解析 Bun 包名，请手动更新".to_owned())
                })?;
                Ok(plan_bun_global_update(pkg, spec_ver))
            }
            AgentInstallMethod::PnpmGlobal => {
                let pkg = detected.package_name.as_deref().ok_or_else(|| {
                    AgentVersionError::InvalidParams("无法解析 pnpm 包名，请手动更新".to_owned())
                })?;
                let pkg_spec = format!("{pkg}@{spec_ver}");
                Ok(PlannedUpdateCommand {
                    program: PathBuf::from("pnpm"),
                    args: vec![
                        OsString::from("add"),
                        OsString::from("-g"),
                        OsString::from(&pkg_spec),
                    ],
                    display_command: format!("pnpm add -g {pkg_spec}"),
                })
            }
            AgentInstallMethod::YarnGlobal => {
                let pkg = detected.package_name.as_deref().ok_or_else(|| {
                    AgentVersionError::InvalidParams("无法解析 Yarn 包名，请手动更新".to_owned())
                })?;
                let pkg_spec = format!("{pkg}@{spec_ver}");
                Ok(PlannedUpdateCommand {
                    program: PathBuf::from("yarn"),
                    args: vec![
                        OsString::from("global"),
                        OsString::from("add"),
                        OsString::from(&pkg_spec),
                    ],
                    display_command: format!("yarn global add {pkg_spec}"),
                })
            }
            AgentInstallMethod::HomebrewFormula => {
                let formula = detected.brew_formula_or_cask.as_deref().ok_or_else(|| {
                    AgentVersionError::InvalidParams(
                        "无法解析 Homebrew Formula 名称，请手动更新".to_owned(),
                    )
                })?;
                Ok(PlannedUpdateCommand {
                    program: PathBuf::from("brew"),
                    args: vec![OsString::from("upgrade"), OsString::from(formula)],
                    display_command: format!("brew upgrade {formula}"),
                })
            }
            AgentInstallMethod::HomebrewCask => {
                let cask = detected.brew_formula_or_cask.as_deref().ok_or_else(|| {
                    AgentVersionError::InvalidParams(
                        "无法解析 Homebrew Cask 名称，请手动更新".to_owned(),
                    )
                })?;
                Ok(PlannedUpdateCommand {
                    program: PathBuf::from("brew"),
                    args: vec![
                        OsString::from("upgrade"),
                        OsString::from("--cask"),
                        OsString::from(cask),
                    ],
                    display_command: format!("brew upgrade --cask {cask}"),
                })
            }
            AgentInstallMethod::Native => {
                let bin = detected.resolved_binary.clone().ok_or_else(|| {
                    AgentVersionError::Unavailable("未找到可执行文件路径".to_owned())
                })?;
                match detected.provider {
                    InstanceProviderKind::Claude => match validated_target {
                        Some(ver) => Ok(PlannedUpdateCommand {
                            program: bin,
                            args: vec![OsString::from("install"), OsString::from(&ver)],
                            display_command: format!("claude install {ver}"),
                        }),
                        None => Ok(PlannedUpdateCommand {
                            program: bin,
                            args: vec![OsString::from("update")],
                            display_command: "claude update".to_owned(),
                        }),
                    },
                    InstanceProviderKind::Antigravity => Ok(PlannedUpdateCommand {
                        program: bin,
                        args: vec![OsString::from("update")],
                        display_command: "agy update".to_owned(),
                    }),
                    InstanceProviderKind::OpenCode => match validated_target {
                        Some(ver) => Ok(PlannedUpdateCommand {
                            program: bin,
                            args: vec![OsString::from("upgrade"), OsString::from(&ver)],
                            display_command: format!("opencode upgrade {ver}"),
                        }),
                        None => Ok(PlannedUpdateCommand {
                            program: bin,
                            args: vec![OsString::from("upgrade")],
                            display_command: "opencode upgrade".to_owned(),
                        }),
                    },
                    _ => Err(AgentVersionError::InvalidParams(
                        "当前 Agent 不支持原生自动更新".to_owned(),
                    )),
                }
            }
            AgentInstallMethod::AcpRegistry => Err(AgentVersionError::InvalidParams(
                "AcpRegistry 实例需通过官方 ACP 目录更新器执行".to_owned(),
            )),
            AgentInstallMethod::Mise
            | AgentInstallMethod::Nix
            | AgentInstallMethod::Manual
            | AgentInstallMethod::Unknown => Err(AgentVersionError::InvalidParams(format!(
                "安装方式「{}」不支持自动更新",
                detected.install_method_label
            ))),
        }
    }

    /// Executes a planned CLI update subprocess directly (NO shell), tracked inside
    /// [`ProcessTreeRegistry`] with `180s` timeout and `kill_on_drop(true)`.
    pub async fn run_cli_update_command(
        &self,
        instance_id: &str,
        plan: &PlannedUpdateCommand,
    ) -> Result<(), AgentVersionError> {
        let executable = resolve_executable(&plan.program, self.inner.effective_path.as_deref())
            .unwrap_or_else(|| plan.program.clone());
        let resolved = resolve_windows_shim_command(&executable, &plan.args);
        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args);
        if plan.program == Path::new("brew") {
            // Keep the metadata used by the preflight for this invocation.
            cmd.env("HOMEBREW_NO_AUTO_UPDATE", "1");
        }
        if let Some(ref path) = self.inner.effective_path
            && !path.is_empty()
        {
            cmd.env("PATH", path);
        }
        configure_isolated_command(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            AgentVersionError::UpdateFailed(format!(
                "启动更新命令 `{}` 失败: {err}",
                plan.display_command
            ))
        })?;

        let tracked = child.id().and_then(|pid| {
            capture_process_record(
                pid,
                Some(plan.program.to_string_lossy().into_owned()),
                Some(format!("agent-version-update-{instance_id}")),
                None,
                None,
            )
        });
        if let Some(ref rec) = tracked {
            let _reg = self.inner.process_tree.register_process(rec.clone());
        }

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stdout_task = tokio::spawn(async move { read_bounded_pipe(stdout_pipe).await });
        let stderr_task = tokio::spawn(async move { read_bounded_pipe(stderr_pipe).await });

        let timeout = self.inner.endpoints.update_timeout;
        let wait_res = tokio::time::timeout(timeout, child.wait()).await;

        let cleanup_tracked = || {
            if let Some(ref rec) = tracked {
                let _unreg = self
                    .inner
                    .process_tree
                    .unregister_process(rec.pid, rec.start_time_secs);
            }
        };

        let status = match wait_res {
            Ok(Ok(status)) => {
                cleanup_tracked();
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
                }
                cleanup_tracked();
                stdout_task.abort();
                stderr_task.abort();
                return Err(AgentVersionError::UpdateFailed(format!(
                    "等待更新命令 `{}` 失败: {err}",
                    plan.display_command
                )));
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
                } else {
                    let _killed = child.kill().await;
                }
                cleanup_tracked();
                stdout_task.abort();
                stderr_task.abort();
                return Err(AgentVersionError::UpdateFailed(format!(
                    "更新命令 `{}` 超时（{}s）",
                    plan.display_command,
                    timeout.as_secs()
                )));
            }
        };

        let stdout = stdout_task.await.unwrap_or_default();
        let stderr = stderr_task.await.unwrap_or_default();
        if status.success() {
            return Ok(());
        }

        let code = status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string());
        let detail = last_sanitized_line(&stderr)
            .or_else(|| last_sanitized_line(&stdout))
            .unwrap_or_else(|| format!("exit code {code}"));
        Err(AgentVersionError::UpdateFailed(format!(
            "更新失败（`{}`，退出码 {code}）：{detail}",
            plan.display_command
        )))
    }

    fn get_unexpired_cache(&self, key: &str) -> Option<CachedUpstreamVersion> {
        let ttl = self.inner.endpoints.cache_ttl;
        let guard = self
            .inner
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(key)
            .filter(|entry| entry.checked_at.elapsed() < ttl)
            .cloned()
    }

    async fn fetch_upstream_source(
        &self,
        source: &UpstreamVersionSource,
        platform: &str,
        registry_versions: Option<&Result<HashMap<String, String>, String>>,
    ) -> CachedUpstreamVersion {
        let now = Instant::now();
        let now_ms = Utc::now().timestamp_millis();
        match source {
            UpstreamVersionSource::NpmPackage { package_name } => {
                match self.fetch_npm_package(package_name).await {
                    Ok((latest, available)) => CachedUpstreamVersion {
                        latest_version: latest,
                        available_versions: available,
                        checked_at: now,
                        checked_at_ms: now_ms,
                        message: None,
                    },
                    Err(err) => CachedUpstreamVersion {
                        latest_version: None,
                        available_versions: Vec::new(),
                        checked_at: now,
                        checked_at_ms: now_ms,
                        message: Some(err),
                    },
                }
            }
            UpstreamVersionSource::ClaudeNative { npm_package } => {
                let (native_res, npm_res) = tokio::join!(
                    self.fetch_claude_native_latest(),
                    self.fetch_npm_package(npm_package),
                );
                let available = npm_res
                    .as_ref()
                    .map(|(_, vers)| vers.clone())
                    .unwrap_or_default();
                match native_res {
                    Ok(latest) => CachedUpstreamVersion {
                        latest_version: Some(latest),
                        available_versions: available,
                        checked_at: now,
                        checked_at_ms: now_ms,
                        message: None,
                    },
                    Err(native_err) => {
                        if let Ok((Some(npm_latest), _)) = npm_res {
                            CachedUpstreamVersion {
                                latest_version: Some(npm_latest),
                                available_versions: available,
                                checked_at: now,
                                checked_at_ms: now_ms,
                                message: None,
                            }
                        } else {
                            CachedUpstreamVersion {
                                latest_version: None,
                                available_versions: available,
                                checked_at: now,
                                checked_at_ms: now_ms,
                                message: Some(native_err),
                            }
                        }
                    }
                }
            }
            UpstreamVersionSource::AntigravityNative => {
                match self.fetch_antigravity_manifest(platform).await {
                    Ok(latest) => CachedUpstreamVersion {
                        latest_version: Some(latest),
                        available_versions: Vec::new(),
                        checked_at: now,
                        checked_at_ms: now_ms,
                        message: None,
                    },
                    Err(err) => CachedUpstreamVersion {
                        latest_version: None,
                        available_versions: Vec::new(),
                        checked_at: now,
                        checked_at_ms: now_ms,
                        message: Some(err),
                    },
                }
            }
            UpstreamVersionSource::Homebrew {
                is_cask,
                formula_or_cask,
                fallback_npm_package,
            } => match self.fetch_homebrew_latest(*is_cask, formula_or_cask).await {
                Ok(latest) => CachedUpstreamVersion {
                    latest_version: Some(latest),
                    available_versions: Vec::new(),
                    checked_at: now,
                    checked_at_ms: now_ms,
                    message: None,
                },
                Err(brew_err) => {
                    if let Some(pkg) = fallback_npm_package {
                        match self.fetch_npm_package(pkg).await {
                            Ok((latest, available)) => CachedUpstreamVersion {
                                latest_version: latest,
                                available_versions: available,
                                checked_at: now,
                                checked_at_ms: now_ms,
                                message: None,
                            },
                            Err(_) => CachedUpstreamVersion {
                                latest_version: None,
                                available_versions: Vec::new(),
                                checked_at: now,
                                checked_at_ms: now_ms,
                                message: Some(brew_err),
                            },
                        }
                    } else {
                        CachedUpstreamVersion {
                            latest_version: None,
                            available_versions: Vec::new(),
                            checked_at: now,
                            checked_at_ms: now_ms,
                            message: Some(brew_err),
                        }
                    }
                }
            },
            UpstreamVersionSource::AcpRegistry { registry_id } => match registry_versions {
                Some(Ok(map)) => CachedUpstreamVersion {
                    latest_version: map.get(registry_id).cloned(),
                    available_versions: Vec::new(),
                    checked_at: now,
                    checked_at_ms: now_ms,
                    message: if map.contains_key(registry_id) {
                        None
                    } else {
                        Some(format!("官方 ACP 目录中未找到 `{registry_id}`"))
                    },
                },
                Some(Err(err)) => CachedUpstreamVersion {
                    latest_version: None,
                    available_versions: Vec::new(),
                    checked_at: now,
                    checked_at_ms: now_ms,
                    message: Some(err.clone()),
                },
                None => CachedUpstreamVersion {
                    latest_version: None,
                    available_versions: Vec::new(),
                    checked_at: now,
                    checked_at_ms: now_ms,
                    message: None,
                },
            },
            UpstreamVersionSource::None => CachedUpstreamVersion {
                latest_version: None,
                available_versions: Vec::new(),
                checked_at: now,
                checked_at_ms: now_ms,
                message: None,
            },
        }
    }

    async fn fetch_npm_package(
        &self,
        package_name: &str,
    ) -> Result<(Option<String>, Vec<String>), String> {
        let base = self.inner.endpoints.npm_registry_base.trim_end_matches('/');
        let url = format!("{base}/{package_name}");
        let mut headers = BTreeMap::new();
        headers.insert(
            "accept".to_owned(),
            "application/vnd.npm.install-v1+json".to_owned(),
        );
        let timeout = self.inner.endpoints.http_timeout;

        let primary_err = match send_http_request(
            Method::GET,
            &url,
            &headers,
            None,
            timeout,
            UPSTREAM_MAX_BODY_BYTES,
        )
        .await
        {
            Ok(resp) if resp.status.is_success() => {
                if let Ok(json) = serde_json::from_slice::<Value>(&resp.body) {
                    // Filter the release line before trimming the menu. A different
                    // major may have published dozens of releases in the meantime.
                    let major = match package_name {
                        "opencode-ai" => Some(1),
                        "@opencode/cli" => Some(2),
                        _ => None,
                    };
                    let parsed = parse_npm_releases(&json, major);
                    if parsed.0.is_some() || !parsed.1.is_empty() {
                        return Ok(parsed);
                    }
                    "npm packument 缺少 dist-tags.latest".to_owned()
                } else {
                    "无法解析 npm packument JSON".to_owned()
                }
            }
            Ok(resp) => format!("npm registry HTTP {}", resp.status.as_u16()),
            Err(err) => err.to_string(),
        };

        // Fallback to `/<pkg>/latest` when abbreviated packument fails or omits dist-tags.
        let latest_url = format!("{base}/{package_name}/latest");
        let empty_headers = BTreeMap::new();
        match send_http_request(
            Method::GET,
            &latest_url,
            &empty_headers,
            None,
            timeout,
            UPSTREAM_MAX_BODY_BYTES,
        )
        .await
        {
            Ok(resp) if resp.status.is_success() => {
                let json: Value = serde_json::from_slice(&resp.body)
                    .map_err(|err| format!("无法解析 npm /latest JSON: {err}"))?;
                let latest = json
                    .get("version")
                    .and_then(Value::as_str)
                    .and_then(normalize_cli_version);
                let available = latest.iter().cloned().collect();
                Ok((latest, available))
            }
            Ok(resp) => Err(format!(
                "{primary_err} (fallback /latest HTTP {})",
                resp.status.as_u16()
            )),
            Err(_) => Err(primary_err),
        }
    }

    async fn fetch_claude_native_latest(&self) -> Result<String, String> {
        let url = self.inner.endpoints.claude_latest_url.as_str();
        let headers = BTreeMap::new();
        let resp = send_http_request(
            Method::GET,
            url,
            &headers,
            None,
            self.inner.endpoints.http_timeout,
            64 * 1024,
        )
        .await
        .map_err(|err| err.to_string())?;
        if !resp.status.is_success() {
            return Err(format!(
                "Claude release check HTTP {}",
                resp.status.as_u16()
            ));
        }
        let raw = String::from_utf8_lossy(&resp.body);
        normalize_cli_version(&raw).ok_or_else(|| "Claude release check 返回了空版本号".to_owned())
    }

    async fn fetch_antigravity_manifest(&self, platform: &str) -> Result<String, String> {
        let base = self
            .inner
            .endpoints
            .antigravity_manifest_base
            .trim_end_matches('/');
        let url = format!("{base}/{platform}.json");
        let headers = BTreeMap::new();
        let resp = send_http_request(
            Method::GET,
            &url,
            &headers,
            None,
            self.inner.endpoints.http_timeout,
            256 * 1024,
        )
        .await
        .map_err(|err| err.to_string())?;
        if !resp.status.is_success() {
            return Err(format!(
                "Antigravity manifest HTTP {}",
                resp.status.as_u16()
            ));
        }
        let json: Value = serde_json::from_slice(&resp.body)
            .map_err(|err| format!("无法解析 Antigravity manifest JSON: {err}"))?;
        json.get("version")
            .and_then(Value::as_str)
            .and_then(normalize_cli_version)
            .ok_or_else(|| "Antigravity manifest 缺少 version 字段".to_owned())
    }

    async fn fetch_homebrew_latest(
        &self,
        is_cask: bool,
        formula_or_cask: &str,
    ) -> Result<String, String> {
        let mut raw_args = vec![OsString::from("info"), OsString::from("--json=v2")];
        if is_cask {
            raw_args.push(OsString::from("--cask"));
        }
        raw_args.push(OsString::from(formula_or_cask));

        let brew_bin = resolve_executable(Path::new("brew"), self.inner.effective_path.as_deref())
            .unwrap_or_else(|| PathBuf::from("brew"));
        let resolved = resolve_windows_shim_command(&brew_bin, &raw_args);
        let mut cmd = Command::new(&resolved.program);
        cmd.args(&resolved.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(ref path) = self.inner.effective_path
            && !path.is_empty()
        {
            cmd.env("PATH", path);
        }
        configure_isolated_command(&mut cmd);

        let output = tokio::time::timeout(self.inner.endpoints.brew_timeout, cmd.output())
            .await
            .map_err(|_| "brew info 超时".to_owned())?
            .map_err(|err| format!("无法执行 brew info: {err}"))?;
        if !output.status.success() {
            debug!(
                formula_or_cask,
                is_cask,
                code = ?output.status.code(),
                "brew info --json=v2 exited non-zero"
            );
            return Err(format!(
                "brew info `{formula_or_cask}` 返回状态码 {:?}",
                output.status.code()
            ));
        }
        let json: Value = serde_json::from_slice(&output.stdout)
            .map_err(|err| format!("无法解析 brew info JSON: {err}"))?;
        let raw_ver = if is_cask {
            json.get("casks")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|item| item.get("version"))
                .and_then(Value::as_str)
        } else {
            json.get("formulae")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|item| item.get("versions"))
                .and_then(|v| v.get("stable"))
                .and_then(Value::as_str)
        };
        raw_ver
            .and_then(normalize_cli_version)
            .ok_or_else(|| format!("brew info `{formula_or_cask}` 缺少版本号"))
    }
}

/// OpenCode 2 has a different package and migrates the service database.
/// Ordinary in-app updates stay on the major the host is currently running.
pub(crate) fn open_code_compatible(current: Option<&str>, candidate: &str) -> bool {
    current
        .and_then(parse_semver)
        .zip(parse_semver(candidate))
        .is_some_and(|(old, next)| {
            old.major == next.major && crate::agents::opencode::check_version(candidate).is_ok()
        })
}

fn assemble_version_info(
    detected: &DetectedInstallMethod,
    current_version: Option<String>,
    cached: Option<&CachedUpstreamVersion>,
) -> AgentVersionInfo {
    let mut latest_version = cached.and_then(|c| c.latest_version.clone());
    let mut available_versions = if detected.supports_version_pinning {
        cached
            .map(|c| c.available_versions.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut message = cached.and_then(|c| c.message.clone());
    let mut can_update = detected.can_update;
    if detected.provider == InstanceProviderKind::OpenCode
        && detected.install_method != AgentInstallMethod::AcpRegistry
    {
        let supported = |candidate: &String| {
            open_code_compatible(current_version.as_deref(), candidate)
                && parse_semver(candidate).is_some_and(|v| v.prerelease.is_empty())
        };
        available_versions.retain(supported);
        if latest_version
            .as_ref()
            .is_some_and(|latest| !supported(latest))
        {
            latest_version = available_versions.first().cloned();
            message = Some("仅提供同一主版本的稳定更新，跨版本迁移请在主机上完成。".into());
        } else if latest_version.is_none() {
            latest_version = available_versions.first().cloned();
        }
        can_update &= latest_version.is_some();
    }
    let status = compute_version_status(current_version.as_deref(), latest_version.as_deref());
    AgentVersionInfo {
        current_version,
        latest_version,
        status,
        install_method: detected.install_method,
        install_method_label: Some(detected.install_method_label.clone()),
        package_name: detected.package_name.clone(),
        can_update,
        supports_version_pinning: detected.supports_version_pinning,
        available_versions,
        update_command: detected.update_command.clone(),
        checked_at_ms: cached.map(|c| c.checked_at_ms),
        message,
    }
}

/// Extracts `(dist_tags.latest, top_12_stable_versions_desc)` from an npm packument JSON document.
#[must_use]
pub fn parse_npm_packument(json: &Value) -> (Option<String>, Vec<String>) {
    parse_npm_releases(json, None)
}

fn parse_npm_releases(json: &Value, major: Option<u64>) -> (Option<String>, Vec<String>) {
    let latest = json
        .get("dist-tags")
        .and_then(|dt| dt.get("latest"))
        .and_then(Value::as_str)
        .and_then(normalize_cli_version);

    let mut stable_versions: Vec<(ParsedSemver, String)> = json
        .get("versions")
        .and_then(Value::as_object)
        .map(|versions_map| {
            versions_map
                .keys()
                .filter_map(|key| {
                    let parsed = parse_semver(key)?;
                    if !parsed.prerelease.is_empty() || major.is_some_and(|m| m != parsed.major) {
                        return None;
                    }
                    let clean = key.trim().trim_start_matches(['v', 'V']).to_owned();
                    Some((parsed, clean))
                })
                .collect()
        })
        .unwrap_or_default();

    stable_versions.sort_by(|(a, _), (b, _)| b.cmp(a));
    stable_versions.dedup_by(|(_, a), (_, b)| a == b);

    let mut top: Vec<String> = stable_versions
        .into_iter()
        .take(MAX_AVAILABLE_VERSIONS)
        .map(|(_, ver)| ver)
        .collect();

    if let Some(ref lat) = latest
        && parse_semver(lat)
            .is_some_and(|p| p.prerelease.is_empty() && major.is_none_or(|m| m == p.major))
        && !top.iter().any(|v| v == lat)
    {
        top.insert(0, lat.clone());
        top.truncate(MAX_AVAILABLE_VERSIONS);
    }

    (latest, top)
}

async fn read_bounded_pipe<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> String {
    let Some(mut reader) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = MAX_SUBPROCESS_OUTPUT_BYTES.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn last_sanitized_line(output: &str) -> Option<String> {
    let line = output
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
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
    use serde_json::json;

    #[test]
    fn compare_semver_handles_numeric_and_prerelease_precedence() {
        assert_eq!(compare_semver("1.2.3", "1.2.3"), Some(Ordering::Equal));
        assert_eq!(compare_semver("1.2.3", "1.2.4"), Some(Ordering::Less));
        assert_eq!(compare_semver("1.10.0", "1.2.9"), Some(Ordering::Greater));
        assert_eq!(compare_semver("v2.0.0", "2.0.0"), Some(Ordering::Equal));
        // Normal release > prerelease.
        assert_eq!(compare_semver("2.0.0-rc.1", "2.0.0"), Some(Ordering::Less));
        assert_eq!(
            compare_semver("2.0.0", "2.0.0-rc.1"),
            Some(Ordering::Greater)
        );
        // Numeric prerelease ordering (`2 < 10`), numeric < alpha.
        assert_eq!(
            compare_semver("1.0.0-beta.2", "1.0.0-beta.10"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare_semver("1.0.0-1", "1.0.0-alpha"),
            Some(Ordering::Less)
        );
        // Build metadata ignored for precedence.
        assert_eq!(
            compare_semver("1.2.3+build.1", "1.2.3+build.99"),
            Some(Ordering::Equal)
        );
        // Non-semver returns None.
        assert_eq!(compare_semver("nightly", "1.2.3"), None);

        assert_eq!(
            compute_version_status(Some("2.1.0"), Some("2.2.0")),
            AgentVersionStatus::UpdateAvailable
        );
        assert_eq!(
            compute_version_status(Some("2.2.0"), Some("2.2.0")),
            AgentVersionStatus::Current
        );
        assert_eq!(
            compute_version_status(Some("2.3.0"), Some("2.2.0")),
            AgentVersionStatus::Current
        );
        assert_eq!(
            compute_version_status(None, Some("2.2.0")),
            AgentVersionStatus::Unknown
        );
    }

    #[test]
    fn validate_target_version_accepts_strict_semver_and_rejects_injection() {
        assert_eq!(validate_target_version("2.1.335").unwrap(), "2.1.335");
        assert_eq!(
            validate_target_version("1.0.0-beta.1").unwrap(),
            "1.0.0-beta.1"
        );
        assert_eq!(
            validate_target_version("0.12.3-rc-1.2").unwrap(),
            "0.12.3-rc-1.2"
        );

        for bad in [
            "",
            "latest",
            "v1.2.3",
            "1.2",
            "1.2.3.4",
            "1.2.3; rm -rf /",
            "1.2.3 && whoami",
            "1.2.3|cat /etc/passwd",
            "1.2.3$(id)",
            "1.2.3`id`",
            "1.2.3\n2.0.0",
            "1.2.3 ",
            " 1.2.3",
            "1.2.3-",
            "1.2.3-..",
            "1.2.3-.alpha",
            "1.2.3-alpha.",
            "1.2.3+build",
            &format!("1.2.3-{}", "a".repeat(64)),
        ] {
            assert!(
                validate_target_version(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn bun_codex_updates_use_the_same_registry_as_the_version_check() {
        let detected = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "codex",
            agent_id: "codex",
            preset_id: None,
            origin: Some(AgentInstanceOrigin::BuiltinDefault),
            registry_id: None,
            binary_path: Some(Path::new("/fixture/.bun/bin/codex")),
            current_version: Some("0.175.0"),
        });
        for (target, package) in [
            (None, "@openai/codex@latest"),
            (Some("0.177.1"), "@openai/codex@0.177.1"),
        ] {
            let plan = AgentVersionManager::plan_cli_update_command(&detected, target).unwrap();
            assert_eq!(plan.program, Path::new("bun"));
            assert_eq!(
                plan.args,
                [
                    "add",
                    "-g",
                    package,
                    "--registry=https://registry.npmjs.org"
                ]
            );
        }
    }

    #[test]
    fn detect_agent_install_method_covers_all_channels_and_package_names() {
        // 1. ACP Registry
        let reg = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "goose-reg",
            agent_id: "acp",
            preset_id: None,
            origin: Some(AgentInstanceOrigin::Registry),
            registry_id: Some("goose"),
            binary_path: Some(Path::new(
                "/Users/dev/.pigcode/acp-registry/goose/1.0/goose",
            )),
            current_version: Some("1.0.0"),
        });
        assert_eq!(reg.install_method, AgentInstallMethod::AcpRegistry);
        assert_eq!(reg.install_method_label, "官方 ACP 目录");
        assert!(reg.can_update);
        assert!(!reg.supports_version_pinning);

        // 2. Bun Global (Claude)
        let bun = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: Some(AgentInstanceOrigin::BuiltinDefault),
            registry_id: None,
            binary_path: Some(Path::new("/Users/dev/.bun/bin/claude")),
            current_version: Some("2.1.0"),
        });
        assert_eq!(bun.install_method, AgentInstallMethod::BunGlobal);
        assert_eq!(
            bun.package_name.as_deref(),
            Some("@anthropic-ai/claude-code")
        );
        assert!(bun.can_update);
        assert!(bun.supports_version_pinning);
        assert_eq!(
            bun.update_command.as_deref(),
            Some("bun add -g @anthropic-ai/claude-code@latest")
        );

        // 3. npm Global (default prefix) — Codex ACP vs Codex CLI
        let npm_default = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "codex-acp",
            agent_id: "acp",
            preset_id: Some("codex-acp"),
            origin: Some(AgentInstanceOrigin::AutoDiscovered),
            registry_id: None,
            binary_path: Some(Path::new(
                "/opt/homebrew/lib/node_modules/@zed-industries/codex-acp/bin/codex-acp",
            )),
            current_version: Some("0.4.0"),
        });
        assert_eq!(npm_default.install_method, AgentInstallMethod::NpmGlobal);
        assert_eq!(
            npm_default.package_name.as_deref(),
            Some("@zed-industries/codex-acp")
        );
        assert_eq!(npm_default.npm_prefix, None);
        assert_eq!(
            npm_default.update_command.as_deref(),
            Some("npm install -g @zed-industries/codex-acp@latest")
        );

        // 4. npm Global (custom prefix) — Codex non-acp binary stem
        let npm_custom = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "codex-cli",
            agent_id: "acp",
            preset_id: Some("codex-acp"),
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new(
                "/Users/dev/.npm-global/lib/node_modules/@openai/codex/bin/codex",
            )),
            current_version: Some("0.5.0"),
        });
        assert_eq!(npm_custom.install_method, AgentInstallMethod::NpmGlobal);
        assert_eq!(npm_custom.package_name.as_deref(), Some("@openai/codex"));
        assert_eq!(
            npm_custom.npm_prefix.as_deref(),
            Some(Path::new("/Users/dev/.npm-global"))
        );
        assert_eq!(
            npm_custom.update_command.as_deref(),
            Some("npm install -g --prefix /Users/dev/.npm-global @openai/codex@latest")
        );

        // 5. pnpm Global (OpenCode v1 -> `opencode-ai`, v2 -> `@opencode/cli`)
        let pnpm_v1 = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "opencode-acp",
            agent_id: "acp",
            preset_id: Some("opencode-acp"),
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/Users/dev/Library/pnpm/opencode")),
            current_version: Some("1.9.2"),
        });
        assert_eq!(pnpm_v1.install_method, AgentInstallMethod::PnpmGlobal);
        assert_eq!(pnpm_v1.package_name.as_deref(), Some("opencode-ai"));
        assert!(pnpm_v1.can_update && pnpm_v1.supports_version_pinning);

        let pnpm_v2 = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "opencode-acp",
            agent_id: "acp",
            preset_id: Some("opencode-acp"),
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/Users/dev/.local/share/pnpm/opencode")),
            current_version: Some("2.4.4"),
        });
        assert_eq!(pnpm_v2.install_method, AgentInstallMethod::PnpmGlobal);
        assert_eq!(pnpm_v2.package_name.as_deref(), Some("@opencode/cli"));

        // 6. Yarn Global
        let yarn = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new(
                "/Users/dev/.config/yarn/global/node_modules/@anthropic-ai/claude-code/cli.js",
            )),
            current_version: Some("2.1.0"),
        });
        assert_eq!(yarn.install_method, AgentInstallMethod::YarnGlobal);
        assert!(yarn.can_update && yarn.supports_version_pinning);
        assert_eq!(
            yarn.update_command.as_deref(),
            Some("yarn global add @anthropic-ai/claude-code@latest")
        );

        // 7. Homebrew Formula & Cask
        let brew_formula = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "opencode-acp",
            agent_id: "acp",
            preset_id: Some("opencode-acp"),
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new(
                "/opt/homebrew/Cellar/opencode/2.4.4/bin/opencode",
            )),
            current_version: Some("2.4.4"),
        });
        assert_eq!(
            brew_formula.install_method,
            AgentInstallMethod::HomebrewFormula
        );
        assert!(brew_formula.can_update);
        assert!(!brew_formula.supports_version_pinning);
        assert_eq!(
            brew_formula.update_command.as_deref(),
            Some("brew upgrade opencode")
        );

        let brew_cask = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/opt/homebrew/Caskroom/claude-code/2.1.0/claude")),
            current_version: Some("2.1.0"),
        });
        assert_eq!(brew_cask.install_method, AgentInstallMethod::HomebrewCask);
        assert!(brew_cask.can_update);
        assert!(!brew_cask.supports_version_pinning);
        assert_eq!(
            brew_cask.update_command.as_deref(),
            Some("brew upgrade --cask claude-code")
        );

        // 8. Native installers: Claude, Antigravity, OpenCode
        let claude_native = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/Users/dev/.local/share/claude/versions/2.1.335")),
            current_version: Some("2.1.335"),
        });
        assert_eq!(claude_native.install_method, AgentInstallMethod::Native);
        assert_eq!(claude_native.install_method_label, "Claude 官方安装");
        assert!(claude_native.can_update && claude_native.supports_version_pinning);

        let agy_native = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "antigravity-acp",
            agent_id: "acp",
            preset_id: Some("antigravity-acp"),
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/usr/local/bin/agy")),
            current_version: Some("1.5.23"),
        });
        assert_eq!(agy_native.install_method, AgentInstallMethod::Native);
        assert_eq!(agy_native.install_method_label, "Antigravity 官方安装");
        assert!(agy_native.can_update);
        assert!(!agy_native.supports_version_pinning);

        let oc_native = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "opencode-acp",
            agent_id: "acp",
            preset_id: Some("opencode-acp"),
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/Users/dev/.opencode/bin/opencode")),
            current_version: Some("2.4.4"),
        });
        assert_eq!(oc_native.install_method, AgentInstallMethod::Native);
        assert_eq!(oc_native.install_method_label, "OpenCode 官方安装");
        assert!(oc_native.can_update && oc_native.supports_version_pinning);

        // 9. mise (non-node -> Mise; node -> NpmGlobal)
        let mise = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new(
                "/Users/dev/.local/share/mise/installs/claude/2.1.0/claude",
            )),
            current_version: Some("2.1.0"),
        });
        assert_eq!(mise.install_method, AgentInstallMethod::Mise);
        assert!(!mise.can_update);

        let mise_node_npm = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new(
                "/Users/dev/.local/share/mise/installs/node/22.14.0/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            )),
            current_version: Some("2.1.0"),
        });
        assert_eq!(mise_node_npm.install_method, AgentInstallMethod::NpmGlobal);
        assert_eq!(mise_node_npm.npm_prefix, None);

        // 10. Nix
        let nix = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/nix/store/abc123-claude-code/bin/claude")),
            current_version: Some("2.1.0"),
        });
        assert_eq!(nix.install_method, AgentInstallMethod::Nix);
        assert!(!nix.can_update);

        // 11. Manual fallback (e.g. Claude placed manually in `/opt/custom/bin/claude`)
        let manual = detect_agent_install_method(&AgentInstallDetectInput {
            driver_kind: None,
            instance_id: "claude",
            agent_id: "claude",
            preset_id: None,
            origin: None,
            registry_id: None,
            binary_path: Some(Path::new("/opt/custom/bin/claude")),
            current_version: Some("2.1.0"),
        });
        assert_eq!(manual.install_method, AgentInstallMethod::Manual);
        assert!(!manual.can_update);
        assert_eq!(manual.update_command.as_deref(), Some("claude update"));
    }

    #[test]
    fn parse_npm_packument_sorts_top_12_stable_versions_descending() {
        let mut versions = serde_json::Map::new();
        for minor in 0..16 {
            versions.insert(format!("2.{minor}.0"), json!({}));
        }
        versions.insert("2.99.0-canary.1".to_owned(), json!({}));
        versions.insert("2.15.1".to_owned(), json!({}));
        let doc = json!({
            "dist-tags": { "latest": "2.15.1" },
            "versions": versions,
        });
        let (latest, list) = parse_npm_packument(&doc);
        assert_eq!(latest.as_deref(), Some("2.15.1"));
        assert_eq!(list.len(), 12);
        assert_eq!(list[0], "2.15.1");
        assert_eq!(list[1], "2.15.0");
        assert_eq!(list[11], "2.5.0");
        assert!(
            !list.iter().any(|v| v.contains("canary")),
            "prereleases must be excluded from stable available_versions"
        );
    }

    #[test]
    fn path_extracted_brew_and_npm_tokens_reject_flags_and_unsafe_chars() {
        // Adversarial Homebrew formula/cask paths must never inject CLI flags into `brew`.
        for bad_brew in [
            "/opt/homebrew/Cellar/--force/1.0/bin/tool",
            "/opt/homebrew/Cellar/-v/1.0/bin/tool",
            "/opt/homebrew/Cellar/bad formula/1.0/bin/tool",
            "/opt/homebrew/Cellar/foo;id/1.0/bin/tool",
            "/opt/homebrew/Caskroom/--cask-flag/1.0/tool",
            "/opt/homebrew/Caskroom/.hidden/1.0/tool",
        ] {
            let det = detect_agent_install_method(&AgentInstallDetectInput {
                driver_kind: None,
                instance_id: "custom-tool",
                agent_id: "acp",
                preset_id: None,
                origin: None,
                registry_id: None,
                binary_path: Some(Path::new(bad_brew)),
                current_version: Some("1.0.0"),
            });
            assert_eq!(
                det.install_method,
                AgentInstallMethod::Manual,
                "adversarial brew path `{bad_brew}` must not classify as Homebrew"
            );
            assert!(!det.can_update);
        }

        // Adversarial npm `node_modules` directory names must return `None` -> `can_update == false`.
        for bad_npm in [
            "/usr/local/lib/node_modules/--registry=http://evil/bin/tool",
            "/usr/local/lib/node_modules/@-evil/pkg/bin/tool",
            "/usr/local/lib/node_modules/@scope/--flag/bin/tool",
            "/usr/local/lib/node_modules/bad pkg/bin/tool",
            "/usr/local/lib/node_modules/pkg;id/bin/tool",
        ] {
            let det = detect_agent_install_method(&AgentInstallDetectInput {
                driver_kind: None,
                instance_id: "custom-tool",
                agent_id: "acp",
                preset_id: None,
                origin: None,
                registry_id: None,
                binary_path: Some(Path::new(bad_npm)),
                current_version: Some("1.0.0"),
            });
            assert_eq!(
                det.package_name, None,
                "adversarial npm path `{bad_npm}` must reject package name"
            );
            assert!(!det.can_update);
            assert!(!det.supports_version_pinning);
        }
    }
}
