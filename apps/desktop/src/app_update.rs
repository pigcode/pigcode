//! Verified pure-Rust Desktop self-update checker and downloader.
//!
//! Uses only workspace-pinned dependencies (`hyper`, `hyper-util`, `http-body-util`, `rustls`,
//! `tokio-rustls`, `webpki-roots`, `sha2`, `hex`, `subtle`, `url`) with zero new external crates.
//!
//! Security invariants:
//! - Rejects non-HTTPS URLs everywhere except `http://127.0.0.1` / `http://localhost` ONLY when
//!   `PIGCODE_UPDATE_CHECK_URL` is explicitly overridden (for deterministic local mock testing).
//! - Forbids HTTPS -> HTTP downgrades across redirects (max 5 redirects).
//! - Streams downloaded archives into `<profileDir>/updates/<safe-file-name>.part`, enforces a
//!   hard 256 MiB size cap, verifies SHA-256 in constant time (`subtle::ConstantTimeEq`) whenever
//!   a checksum is present (removing `.part` on any failure/mismatch), and atomically renames to
//!   the final archive path.

use std::cmp::Ordering;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::header::{ACCEPT, HOST, LOCATION, USER_AGENT};
use hyper::{Request, StatusCode, body::Incoming};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

/// Current desktop crate version from `Cargo.toml`.
pub const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default GitHub Releases latest endpoint for Pigcode.
pub const DEFAULT_UPDATE_CHECK_URL: &str =
    "https://api.github.com/repos/pigcode/pigcode/releases/latest";

/// Optional environment variable overriding the update check URL (enables loopback HTTP for tests).
pub const ENV_UPDATE_CHECK_URL: &str = "PIGCODE_UPDATE_CHECK_URL";

/// Maximum redirect hops followed during metadata or archive fetches.
pub const MAX_REDIRECTS: usize = 5;

/// Hard size cap for metadata JSON responses (2 MiB).
const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;

/// Hard size cap for `SHA256SUMS.txt` responses (256 KiB).
const MAX_CHECKSUMS_BYTES: usize = 256 * 1024;

/// Hard size cap for downloaded desktop update archives (256 MiB).
pub const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

/// Returns the release asset target triple for the currently running desktop binary.
#[must_use]
pub const fn current_target_triple() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "aarch64-pc-windows-msvc"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
    )))]
    {
        "unknown"
    }
}

/// Concise human-readable architecture badge label shown next to `Pigcode vX.Y.Z`.
#[must_use]
pub fn current_arch_badge() -> &'static str {
    match current_target_triple() {
        "aarch64-apple-darwin" => "macOS · Apple Silicon",
        "x86_64-apple-darwin" => "macOS · Intel",
        "x86_64-unknown-linux-gnu" => "Linux · x64",
        "aarch64-unknown-linux-gnu" => "Linux · ARM64",
        "x86_64-pc-windows-msvc" => "Windows · x64",
        "aarch64-pc-windows-msvc" => "Windows · ARM64",
        _ => current_target_triple(),
    }
}

/// One dot-separated SemVer prerelease identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereleaseId {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            // SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence than non-numeric.
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Strict pure-Rust SemVer 2.0.0 version (`major.minor.patch[-prerelease][+build]`).
///
/// Build metadata is preserved for display if needed, but ignored in equality and ordering
/// per SemVer 2.0.0 §10–11.
#[derive(Debug, Clone)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<PrereleaseId>,
}

impl PartialEq for SemVer {
    fn eq(&self, other: &Self) -> bool {
        self.major == other.major
            && self.minor == other.minor
            && self.patch == other.patch
            && self.prerelease == other.prerelease
    }
}

impl Eq for SemVer {}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    // SemVer 2.0.0 §11.3: normal version has higher precedence than a pre-release.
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

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            f.write_str("-")?;
            for (idx, id) in self.prerelease.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                match id {
                    PrereleaseId::Numeric(n) => write!(f, "{n}")?,
                    PrereleaseId::AlphaNum(s) => f.write_str(s)?,
                }
            }
        }
        Ok(())
    }
}

impl SemVer {
    /// Parses a SemVer string with optional leading `v`/`V` prefix.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        if without_v.is_empty() {
            return Err("版本号为空".into());
        }

        // Strip and validate optional `+build` metadata.
        let (before_build, build_opt) = match without_v.split_once('+') {
            Some((left, right)) => (left, Some(right)),
            None => (without_v, None),
        };
        if let Some(build) = build_opt {
            if build.is_empty() {
                return Err(format!("无效版本号（空 build 元数据）: {raw}"));
            }
            for seg in build.split('.') {
                if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(format!("无效版本号（非法 build 元数据）: {raw}"));
                }
            }
        }

        let (core, pre_opt) = match before_build.split_once('-') {
            Some((left, right)) => (left, Some(right)),
            None => (before_build, None),
        };

        let mut parts = core.split('.');
        let major = parse_semver_core_num(parts.next(), raw)?;
        let minor = parse_semver_core_num(parts.next(), raw)?;
        let patch = parse_semver_core_num(parts.next(), raw)?;
        if parts.next().is_some() {
            return Err(format!("无效版本号（段落过多）: {raw}"));
        }

        let mut prerelease = Vec::new();
        if let Some(pre) = pre_opt {
            if pre.is_empty() {
                return Err(format!("无效版本号（空预发布标识）: {raw}"));
            }
            for seg in pre.split('.') {
                if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                    return Err(format!("无效版本号（非法预发布标识）: {raw}"));
                }
                if seg.bytes().all(|b| b.is_ascii_digit()) {
                    if seg.len() > 1 && seg.starts_with('0') {
                        return Err(format!("无效版本号（预发布数字含前导零）: {raw}"));
                    }
                    let num = seg
                        .parse::<u64>()
                        .map_err(|_| format!("无效版本号（数字溢出）: {raw}"))?;
                    prerelease.push(PrereleaseId::Numeric(num));
                } else {
                    prerelease.push(PrereleaseId::AlphaNum(seg.to_owned()));
                }
            }
        }

        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

fn parse_semver_core_num(part: Option<&str>, raw: &str) -> Result<u64, String> {
    let seg = part.ok_or_else(|| format!("无效版本号（缺少段落）: {raw}"))?;
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("无效版本号: {raw}"));
    }
    if seg.len() > 1 && seg.starts_with('0') {
        return Err(format!("无效版本号（含前导零）: {raw}"));
    }
    seg.parse::<u64>()
        .map_err(|_| format!("无效版本号（数字溢出）: {raw}"))
}

/// Configured update check source and its loopback HTTP override permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheckSource {
    pub url: String,
    /// True ONLY when explicitly overridden via `PIGCODE_UPDATE_CHECK_URL` (or test constructor).
    pub allow_loopback_http: bool,
}

impl UpdateCheckSource {
    /// Resolves the update check URL from `PIGCODE_UPDATE_CHECK_URL` or defaults to GitHub Releases.
    #[must_use]
    pub fn from_env_or_default() -> Self {
        match std::env::var(ENV_UPDATE_CHECK_URL) {
            Ok(raw) if !raw.trim().is_empty() => Self {
                url: raw.trim().to_owned(),
                allow_loopback_http: true,
            },
            _ => Self {
                url: DEFAULT_UPDATE_CHECK_URL.to_owned(),
                allow_loopback_http: false,
            },
        }
    }
}

/// Downloadable platform archive entry for a desktop release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUpdateAsset {
    pub file_name: String,
    pub url: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Parsed release metadata ready for UI display and verified download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUpdateRelease {
    pub version: String,
    pub tag: String,
    pub published_at: Option<String>,
    pub notes_url: Option<String>,
    pub summary: String,
    pub asset: Option<AppUpdateAsset>,
    pub allow_loopback_http: bool,
}

/// Result of checking for a newer desktop version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppUpdateCheckOutcome {
    UpToDate {
        current_version: String,
        latest_version: String,
    },
    UpdateAvailable(AppUpdateRelease),
}

/// Result of a completed, verified archive download into `<profileDir>/updates/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUpdateDownload {
    pub file_path: PathBuf,
    pub directory: PathBuf,
    pub file_name: String,
    pub bytes_downloaded: u64,
    pub sha256_hex: String,
    pub verified_checksum: bool,
}

/// Checks whether a host string is strictly local loopback (`127.0.0.1`, `localhost`, `[::1]`).
#[must_use]
fn is_loopback_host(url: &Url) -> bool {
    match url.host_str() {
        Some(h) => {
            h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1" || h == "[::1]"
        }
        None => false,
    }
}

/// Enforces HTTPS on all update URLs, allowing `http://127.0.0.1` / `http://localhost` ONLY
/// when `allow_loopback_http` is enabled by explicit `PIGCODE_UPDATE_CHECK_URL` override.
pub fn validate_update_url(raw: &str, allow_loopback_http: bool) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.bytes().any(|b| b.is_ascii_control())
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err("更新链接格式无效".into());
    }
    let parsed = Url::parse(trimmed).map_err(|err| format!("更新链接解析失败: {err}"))?;
    if parsed.host_str().is_none() {
        return Err("更新链接缺少主机名".into());
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_loopback_http && is_loopback_host(&parsed) => Ok(parsed),
        "http" => Err("安全策略拒绝非 HTTPS 更新链接".into()),
        other => Err(format!("不支持的更新链接协议: {other}")),
    }
}

/// Validates a redirect hop, strictly forbidding any HTTPS -> HTTP downgrade even when loopback
/// HTTP is enabled for test overrides.
pub fn validate_redirect_transition(
    from: &Url,
    location: &str,
    allow_loopback_http: bool,
) -> Result<Url, String> {
    let loc = location.trim();
    if loc.is_empty() || loc.bytes().any(|b| b.is_ascii_control()) {
        return Err("重定向 Location 响应头无效".into());
    }
    let next = from
        .join(loc)
        .map_err(|err| format!("重定向地址解析失败: {err}"))?;
    if from.scheme() == "https" && next.scheme() != "https" {
        return Err("安全策略阻止 HTTPS 到 HTTP 的降级重定向".into());
    }
    validate_update_url(next.as_str(), allow_loopback_http)
}

/// Validates and sanitizes an update archive file name so it can never escape `<profileDir>/updates/`.
pub fn sanitize_update_file_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 180
        || trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Err(format!("更新包文件名不安全或无效: {raw}"));
    }
    let valid_chars = trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    if !valid_chars {
        return Err(format!("更新包文件名包含非法字符: {raw}"));
    }
    Ok(trimmed.to_owned())
}

/// Normalizes and validates a 64-character SHA-256 hex digest string.
pub fn normalize_sha256_hex(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("无效的 SHA-256 校验值".into());
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Compares `actual_digest` against an expected 64-char hex SHA-256 string in constant time.
pub fn verify_sha256_constant_time(
    actual_digest: &[u8; 32],
    expected_hex: &str,
) -> Result<bool, String> {
    let normalized = normalize_sha256_hex(expected_hex)?;
    let expected_bytes =
        hex::decode(&normalized).map_err(|_| "无效的 SHA-256 校验值".to_owned())?;
    if expected_bytes.len() != 32 {
        return Err("无效的 SHA-256 校验值".into());
    }
    Ok(bool::from(actual_digest.ct_eq(expected_bytes.as_slice())))
}

/// Parses a `SHA256SUMS.txt` file and looks up the SHA-256 hex digest for `target_file_name`.
#[must_use]
pub fn parse_sha256sums_for_file(text: &str, target_file_name: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash_part = parts.next()?.trim();
        let file_part = parts
            .next()?
            .trim()
            .trim_start_matches('*')
            .trim_start_matches("./");
        let base_name = file_part.rsplit(['/', '\\']).next().unwrap_or(file_part);
        if base_name == target_file_name
            && let Ok(valid_hash) = normalize_sha256_hex(hash_part)
        {
            return Some(valid_hash);
        }
    }
    None
}

// ---- Manifest & GitHub Releases JSON parsing ----

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LatestManifestJson {
    version: String,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    notes_url: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    assets: std::collections::HashMap<String, LatestManifestAssetJson>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LatestManifestAssetJson {
    file_name: String,
    url: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseJson {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAssetJson>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetJson {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

/// Intermediate parsed release before optional `SHA256SUMS.txt` lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReleaseCandidate {
    pub semver: SemVer,
    pub release: AppUpdateRelease,
    pub sha256sums_url: Option<String>,
}

/// Parses either Pigcode's `latest.json` manifest or GitHub Releases API JSON for `target_triple`.
pub fn parse_release_payload(
    json_bytes: &[u8],
    target_triple: &str,
    allow_loopback_http: bool,
) -> Result<ParsedReleaseCandidate, String> {
    let raw_val: serde_json::Value = serde_json::from_slice(json_bytes)
        .map_err(|err| format!("更新元数据 JSON 解析失败: {err}"))?;

    if raw_val.get("tag_name").is_some() {
        let gh: GithubReleaseJson = serde_json::from_value(raw_val)
            .map_err(|err| format!("GitHub Release 数据格式无效: {err}"))?;
        let semver = SemVer::parse(&gh.tag_name)?;
        let notes_url = gh
            .html_url
            .as_deref()
            .and_then(|u| validate_update_url(u, allow_loopback_http).ok())
            .map(|u| u.to_string());
        let summary = summarize_release_body(gh.body.as_deref());

        let chosen = pick_github_desktop_asset(&gh.assets, target_triple);
        let asset = match chosen {
            Some(a) => {
                let safe_name = sanitize_update_file_name(&a.name)?;
                let valid_url = validate_update_url(&a.browser_download_url, allow_loopback_http)?;
                Some(AppUpdateAsset {
                    file_name: safe_name,
                    url: valid_url.to_string(),
                    sha256: None,
                    size_bytes: a.size,
                })
            }
            None => None,
        };

        let sha256sums_url = pick_github_checksums_asset(&gh.assets, target_triple)
            .and_then(|a| validate_update_url(&a.browser_download_url, allow_loopback_http).ok())
            .map(|u| u.to_string());

        return Ok(ParsedReleaseCandidate {
            release: AppUpdateRelease {
                version: semver.to_string(),
                tag: gh.tag_name,
                published_at: gh.published_at,
                notes_url,
                summary,
                asset,
                allow_loopback_http,
            },
            semver,
            sha256sums_url,
        });
    }

    let manifest: LatestManifestJson = serde_json::from_value(raw_val)
        .map_err(|err| format!("latest.json 清单格式无效: {err}"))?;
    let semver = SemVer::parse(&manifest.version)?;
    let tag = manifest
        .tag
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("v{semver}"));
    let notes_url = manifest
        .notes_url
        .as_deref()
        .and_then(|u| validate_update_url(u, allow_loopback_http).ok())
        .map(|u| u.to_string());
    let summary = summarize_release_body(manifest.summary.as_deref());

    let asset = match manifest.assets.get(target_triple) {
        Some(a) => {
            let safe_name = sanitize_update_file_name(&a.file_name)?;
            let valid_url = validate_update_url(&a.url, allow_loopback_http)?;
            let sha256 = match &a.sha256 {
                Some(raw_hash) if !raw_hash.trim().is_empty() => {
                    Some(normalize_sha256_hex(raw_hash)?)
                }
                _ => None,
            };
            Some(AppUpdateAsset {
                file_name: safe_name,
                url: valid_url.to_string(),
                sha256,
                size_bytes: a.size_bytes,
            })
        }
        None => None,
    };

    Ok(ParsedReleaseCandidate {
        release: AppUpdateRelease {
            version: semver.to_string(),
            tag,
            published_at: manifest.published_at,
            notes_url,
            summary,
            asset,
            allow_loopback_http,
        },
        semver,
        sha256sums_url: None,
    })
}

fn pick_github_desktop_asset<'a>(
    assets: &'a [GithubAssetJson],
    target_triple: &str,
) -> Option<&'a GithubAssetJson> {
    let mut matches: Vec<&GithubAssetJson> = assets
        .iter()
        .filter(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.starts_with("pigcode-desktop-")
                && lower.contains(&target_triple.to_ascii_lowercase())
                && !lower.ends_with(".sha256")
                && !lower.ends_with(".sig")
                && !lower.ends_with(".txt")
        })
        .collect();
    if matches.is_empty() {
        return None;
    }
    matches.sort_by_key(|a| {
        let lower = a.name.to_ascii_lowercase();
        if target_triple.contains("apple-darwin") {
            if lower.ends_with(".dmg") {
                0
            } else if lower.ends_with(".tar.gz") {
                1
            } else {
                2
            }
        } else if target_triple.contains("windows") {
            if lower.ends_with(".msi") || lower.ends_with(".exe") {
                0
            } else if lower.ends_with(".zip") {
                1
            } else {
                2
            }
        } else if lower.ends_with(".tar.gz") {
            0
        } else {
            1
        }
    });
    matches.into_iter().next()
}

fn pick_github_checksums_asset<'a>(
    assets: &'a [GithubAssetJson],
    target_triple: &str,
) -> Option<&'a GithubAssetJson> {
    let per_target = format!("sha256sums-{}.txt", target_triple.to_ascii_lowercase());
    assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase() == per_target)
        })
}

/// Collapses markdown release body into a concise single-line summary for Settings UI.
#[must_use]
pub fn summarize_release_body(body: Option<&str>) -> String {
    let Some(raw) = body else {
        return String::new();
    };
    let mut cleaned_lines = Vec::new();
    for line in raw.lines() {
        let t = line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '•'])
            .trim();
        if t.is_empty() {
            continue;
        }
        cleaned_lines.push(t);
        if cleaned_lines.len() >= 2 {
            break;
        }
    }
    let joined = cleaned_lines.join(" · ");
    let max_chars = 140usize;
    if joined.chars().count() > max_chars {
        let truncated: String = joined.chars().take(max_chars).collect();
        format!("{truncated}…")
    } else {
        joined
    }
}

// ---- Pure-Rust Hyper + Rustls HTTP/1.1 client ----

fn build_tls_connector() -> Result<TlsConnector, String> {
    drop(rustls::crypto::ring::default_provider().install_default());
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(cfg)))
}

async fn send_single_http_get(
    url: &Url,
    accept_header: &str,
    timeout: Duration,
) -> Result<hyper::Response<Incoming>, String> {
    let host = url
        .host_str()
        .ok_or_else(|| "更新链接缺少主机名".to_owned())?
        .to_owned();
    let is_https = url.scheme() == "https";
    let port = url
        .port_or_known_default()
        .ok_or_else(|| "无法确定更新链接端口".to_owned())?;
    let host_header = match url.port() {
        Some(explicit_port) => format!("{host}:{explicit_port}"),
        None => host.clone(),
    };
    let path_and_query = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let path_and_query = if path_and_query.is_empty() {
        "/".to_owned()
    } else {
        path_and_query
    };

    let req = Request::builder()
        .method("GET")
        .uri(&path_and_query)
        .header(HOST, host_header)
        .header(USER_AGENT, format!("pigcode-desktop/{CURRENT_APP_VERSION}"))
        .header(ACCEPT, accept_header)
        .header("connection", "close")
        .body(Empty::<Bytes>::new())
        .map_err(|err| format!("构造更新请求失败: {err}"))?;

    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port)))
        .await
        .map_err(|_| "连接更新服务器超时".to_owned())?
        .map_err(|err| format!("连接更新服务器失败: {err}"))?;

    if is_https {
        let connector = build_tls_connector()?;
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| format!("无效的 TLS 服务器名: {host}"))?;
        let tls_stream = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
            .await
            .map_err(|_| "TLS 握手超时".to_owned())?
            .map_err(|err| format!("TLS 握手失败: {err}"))?;

        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls_stream))
            .await
            .map_err(|err| format!("HTTP 握手失败: {err}"))?;
        drop(tokio::spawn(async move {
            drop(conn.await);
        }));
        tokio::time::timeout(timeout, sender.send_request(req))
            .await
            .map_err(|_| "请求更新服务器超时".to_owned())?
            .map_err(|err| format!("发送更新请求失败: {err}"))
    } else {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
            .await
            .map_err(|err| format!("HTTP 握手失败: {err}"))?;
        drop(tokio::spawn(async move {
            drop(conn.await);
        }));
        tokio::time::timeout(timeout, sender.send_request(req))
            .await
            .map_err(|_| "请求更新服务器超时".to_owned())?
            .map_err(|err| format!("发送更新请求失败: {err}"))
    }
}

async fn get_following_redirects(
    raw_url: &str,
    allow_loopback_http: bool,
    accept_header: &str,
    timeout: Duration,
) -> Result<hyper::Response<Incoming>, String> {
    let mut current = validate_update_url(raw_url, allow_loopback_http)?;

    for hop in 0..=MAX_REDIRECTS {
        let resp = send_single_http_get(&current, accept_header, timeout).await?;
        let status = resp.status();
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            if hop == MAX_REDIRECTS {
                return Err(format!("更新请求重定向次数过多（超过 {MAX_REDIRECTS} 次）"));
            }
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "更新服务器返回重定向但缺少 Location 头".to_owned())?;
            current = validate_redirect_transition(&current, location, allow_loopback_http)?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("更新服务器返回 HTTP {}", status.as_u16()));
        }
        return Ok(resp);
    }

    Err("更新请求重定向次数过多".into())
}

async fn fetch_bounded_bytes(
    raw_url: &str,
    allow_loopback_http: bool,
    accept_header: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let resp = get_following_redirects(
        raw_url,
        allow_loopback_http,
        accept_header,
        METADATA_TIMEOUT,
    )
    .await?;
    if let Some(len) = resp
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        && len > max_bytes as u64
    {
        return Err("更新响应体积超出安全上限".into());
    }

    let mut body = resp.into_body();
    let mut out = Vec::new();
    tokio::time::timeout(METADATA_TIMEOUT, async {
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|err| format!("读取更新响应失败: {err}"))?;
            if let Some(chunk) = frame.data_ref() {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    return Err("更新响应体积超出安全上限".to_owned());
                }
                out.extend_from_slice(chunk);
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| "读取更新响应超时".to_owned())??;

    Ok(out)
}

/// Checks for an available desktop update against `source` (supports both `latest.json` and
/// GitHub Releases API JSON).
pub async fn check_for_updates(
    source: &UpdateCheckSource,
    current_version: &str,
    target_triple: &str,
) -> Result<AppUpdateCheckOutcome, String> {
    let current_sv = SemVer::parse(current_version)?;
    let bytes = fetch_bounded_bytes(
        &source.url,
        source.allow_loopback_http,
        "application/vnd.github+json, application/json",
        MAX_METADATA_BYTES,
    )
    .await?;

    let mut candidate = parse_release_payload(&bytes, target_triple, source.allow_loopback_http)?;

    // If this was a GitHub Release with an accompanying `SHA256SUMS.txt` asset, fetch the expected
    // SHA-256 for our platform archive now so the download can be verified end-to-end.
    if let (Some(asset), Some(sums_url)) = (
        candidate.release.asset.as_mut(),
        candidate.sha256sums_url.as_deref(),
    ) && asset.sha256.is_none()
        && let Ok(sums_bytes) = fetch_bounded_bytes(
            sums_url,
            source.allow_loopback_http,
            "text/plain, */*",
            MAX_CHECKSUMS_BYTES,
        )
        .await
        && let Ok(sums_text) = std::str::from_utf8(&sums_bytes)
    {
        asset.sha256 = parse_sha256sums_for_file(sums_text, &asset.file_name);
    }

    if candidate.semver > current_sv {
        Ok(AppUpdateCheckOutcome::UpdateAvailable(candidate.release))
    } else {
        Ok(AppUpdateCheckOutcome::UpToDate {
            current_version: current_sv.to_string(),
            latest_version: candidate.semver.to_string(),
        })
    }
}

/// Streams a release archive into `<profileDir>/updates/<safe-file-name>.part`, caps at 256 MiB,
/// verifies SHA-256 in constant time if provided (deleting `.part` on failure/mismatch), and
/// atomically renames to the final archive path.
pub async fn download_and_verify_update<F>(
    profile_dir: &Path,
    asset: &AppUpdateAsset,
    allow_loopback_http: bool,
    mut on_progress: F,
) -> Result<AppUpdateDownload, String>
where
    F: FnMut(u64, Option<u64>),
{
    let safe_name = sanitize_update_file_name(&asset.file_name)?;
    let expected_sha256 = match &asset.sha256 {
        Some(raw) if !raw.trim().is_empty() => Some(normalize_sha256_hex(raw)?),
        _ => None,
    };

    let updates_dir = profile_dir.join("updates");
    tokio::fs::create_dir_all(&updates_dir)
        .await
        .map_err(|err| format!("无法创建更新目录: {err}"))?;

    let part_path = updates_dir.join(format!("{safe_name}.part"));
    let final_path = updates_dir.join(&safe_name);

    let resp = get_following_redirects(
        &asset.url,
        allow_loopback_http,
        "application/octet-stream, */*",
        DOWNLOAD_TIMEOUT,
    )
    .await?;

    let content_len = resp
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .or(asset.size_bytes);
    if let Some(len) = content_len
        && len > MAX_UPDATE_DOWNLOAD_BYTES
    {
        return Err("更新包体积超过 256 MiB 安全上限".into());
    }

    let mut file = tokio::fs::File::create(&part_path)
        .await
        .map_err(|err| format!("无法创建临时更新文件: {err}"))?;

    let mut body = resp.into_body();
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_progress_emit = Instant::now();
    on_progress(0, content_len);

    let stream_res: Result<(), String> = tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|err| format!("下载更新包失败: {err}"))?;
            if let Some(chunk) = frame.data_ref() {
                let next_total = downloaded.saturating_add(chunk.len() as u64);
                if next_total > MAX_UPDATE_DOWNLOAD_BYTES {
                    return Err("更新包体积超过 256 MiB 安全上限".into());
                }
                file.write_all(chunk)
                    .await
                    .map_err(|err| format!("写入更新包失败: {err}"))?;
                hasher.update(chunk);
                downloaded = next_total;
                if last_progress_emit.elapsed() >= Duration::from_millis(80) {
                    on_progress(downloaded, content_len);
                    last_progress_emit = Instant::now();
                }
            }
        }
        file.flush()
            .await
            .map_err(|err| format!("刷新更新包到磁盘失败: {err}"))?;
        file.sync_data()
            .await
            .map_err(|err| format!("同步更新包到磁盘失败: {err}"))?;
        Ok(())
    })
    .await
    .unwrap_or_else(|_| Err("下载更新包超时".into()));

    drop(file);

    if let Err(err) = stream_res {
        drop(tokio::fs::remove_file(&part_path).await);
        return Err(err);
    }
    on_progress(downloaded, content_len);

    let actual_digest: [u8; 32] = hasher.finalize().into();
    let actual_hex = hex::encode(actual_digest);

    let verified_checksum = if let Some(expected_hex) = expected_sha256.as_deref() {
        let ok = verify_sha256_constant_time(&actual_digest, expected_hex).unwrap_or(false);
        if !ok {
            drop(tokio::fs::remove_file(&part_path).await);
            return Err("更新包 SHA-256 校验失败，已删除临时文件".into());
        }
        true
    } else {
        false
    };

    #[cfg(target_os = "windows")]
    if final_path.exists() {
        drop(tokio::fs::remove_file(&final_path).await);
    }

    if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
        drop(tokio::fs::remove_file(&part_path).await);
        return Err(format!("写入最终更新包失败: {err}"));
    }

    Ok(AppUpdateDownload {
        file_path: final_path,
        directory: updates_dir,
        file_name: safe_name,
        bytes_downloaded: downloaded,
        sha256_hex: actual_hex,
        verified_checksum,
    })
}

/// Opens a verified local directory in the OS file manager (Finder / Explorer / xdg-open)
/// without invoking a shell.
pub fn open_local_directory(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err("更新包目录不存在".into());
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(dir)
            .spawn()
            .map_err(|err| format!("无法打开更新包目录: {err}"))?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|err| format!("无法打开更新包目录: {err}"))?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(dir)
            .spawn()
            .map_err(|err| format!("无法打开更新包目录: {err}"))?;
    }
    Ok(())
}

/// Formats byte counts cleanly for download progress labels (e.g. `12.4 MB`).
#[must_use]
pub fn format_download_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.0} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::Response;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use serde_json::json;
    use tokio::net::TcpListener;

    #[test]
    fn semver_ordering_handles_stable_prerelease_and_build_metadata() {
        let v_rc1 = SemVer::parse("0.1.0-rc.1").expect("rc1");
        let v_rc2 = SemVer::parse("0.1.0-rc.2").expect("rc2");
        let v_rc10 = SemVer::parse("0.1.0-rc.10").expect("rc10");
        let v_stable = SemVer::parse("v0.1.0").expect("stable");
        let v_stable_build = SemVer::parse("0.1.0+20261204").expect("stable build");
        let v_next = SemVer::parse("0.2.0").expect("0.2.0");
        let v_num_pre = SemVer::parse("1.0.0-1").expect("1.0.0-1");
        let v_alpha = SemVer::parse("1.0.0-alpha").expect("alpha");
        let v_alpha_1 = SemVer::parse("1.0.0-alpha.1").expect("alpha.1");
        let v_beta = SemVer::parse("1.0.0-beta").expect("beta");

        assert!(v_rc1 < v_rc2);
        assert!(v_rc2 < v_rc10);
        assert!(v_rc10 < v_stable);
        assert_eq!(v_stable, v_stable_build);
        assert!(v_stable < v_next);
        assert!(v_num_pre < v_alpha);
        assert!(v_alpha < v_alpha_1);
        assert!(v_alpha_1 < v_beta);

        // Invalid SemVer formats rejected.
        assert!(SemVer::parse("").is_err());
        assert!(SemVer::parse("01.0.0").is_err());
        assert!(SemVer::parse("1.0").is_err());
        assert!(SemVer::parse("1.0.0-").is_err());
        assert!(SemVer::parse("1.0.0-rc..1").is_err());
        assert!(SemVer::parse("1.0.0-01").is_err());
        assert!(SemVer::parse("1.0.0+").is_err());
    }

    #[test]
    fn parses_latest_json_and_github_releases_json() {
        let sha = "a".repeat(64);
        let latest_json = json!({
            "version": "0.2.0",
            "tag": "v0.2.0",
            "publishedAt": "2026-12-04T08:00:00Z",
            "notesUrl": "https://github.com/pigcode/pigcode/releases/tag/v0.2.0",
            "summary": "新增首次使用引导与桌面端校验更新",
            "assets": {
                "aarch64-apple-darwin": {
                    "fileName": "pigcode-desktop-v0.2.0-aarch64-apple-darwin.dmg",
                    "url": "https://github.com/pigcode/pigcode/releases/download/v0.2.0/pigcode-desktop-v0.2.0-aarch64-apple-darwin.dmg",
                    "sha256": sha,
                }
            }
        });
        let parsed = parse_release_payload(
            latest_json.to_string().as_bytes(),
            "aarch64-apple-darwin",
            false,
        )
        .expect("parse latest.json");
        assert_eq!(parsed.semver, SemVer::parse("0.2.0").unwrap());
        assert_eq!(parsed.release.tag, "v0.2.0");
        let asset = parsed.release.asset.expect("macOS asset");
        assert_eq!(
            asset.file_name,
            "pigcode-desktop-v0.2.0-aarch64-apple-darwin.dmg"
        );
        assert_eq!(asset.sha256.as_deref(), Some(sha.as_str()));

        // GitHub Releases JSON prefers `.dmg` over `.tar.gz` on macOS and extracts SHA256SUMS.txt.
        let gh_json = json!({
            "tag_name": "v0.3.0-rc.1",
            "html_url": "https://github.com/pigcode/pigcode/releases/tag/v0.3.0-rc.1",
            "published_at": "2026-12-05T08:00:00Z",
            "body": "## Highlights\n- 新增桌面端引导向导\n- 优化手机端离线推送",
            "assets": [
                {
                    "name": "pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.tar.gz",
                    "browser_download_url": "https://github.com/pigcode/pigcode/releases/download/v0.3.0-rc.1/pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.tar.gz",
                    "size": 1000
                },
                {
                    "name": "pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.dmg",
                    "browser_download_url": "https://github.com/pigcode/pigcode/releases/download/v0.3.0-rc.1/pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.dmg",
                    "size": 2000
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.com/pigcode/pigcode/releases/download/v0.3.0-rc.1/SHA256SUMS.txt",
                    "size": 256
                }
            ]
        });
        let parsed_gh = parse_release_payload(
            gh_json.to_string().as_bytes(),
            "aarch64-apple-darwin",
            false,
        )
        .expect("parse GitHub release");
        assert_eq!(parsed_gh.semver, SemVer::parse("0.3.0-rc.1").unwrap());
        assert_eq!(
            parsed_gh.release.asset.as_ref().unwrap().file_name,
            "pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.dmg"
        );
        assert!(parsed_gh.sha256sums_url.is_some());
        assert!(parsed_gh.release.summary.contains("Highlights"));

        let sums = format!(
            "{sha}  pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.dmg\n{}  other.tar.gz\n",
            "b".repeat(64)
        );
        assert_eq!(
            parse_sha256sums_for_file(
                &sums,
                "pigcode-desktop-v0.3.0-rc.1-aarch64-apple-darwin.dmg"
            ),
            Some(sha)
        );
    }

    #[test]
    fn enforces_https_no_downgrade_and_safe_file_names() {
        assert!(
            validate_update_url(
                "https://api.github.com/repos/pigcode/pigcode/releases/latest",
                false
            )
            .is_ok()
        );
        assert!(validate_update_url("http://127.0.0.1:8080/latest.json", false).is_err());
        assert!(validate_update_url("http://127.0.0.1:8080/latest.json", true).is_ok());
        assert!(validate_update_url("http://localhost:8080/latest.json", true).is_ok());
        assert!(validate_update_url("http://example.com/latest.json", true).is_err());
        assert!(validate_update_url("file:///etc/passwd", true).is_err());

        // HTTPS -> HTTP downgrade MUST be rejected even when allow_loopback_http is true.
        let https_origin =
            Url::parse("https://github.com/pigcode/pigcode/releases/latest").unwrap();
        assert!(
            validate_redirect_transition(&https_origin, "http://127.0.0.1/evil.dmg", true).is_err(),
            "HTTPS -> HTTP downgrade must always fail"
        );
        assert!(
            validate_redirect_transition(
                &https_origin,
                "https://objects.githubusercontent.com/ok.dmg",
                false
            )
            .is_ok()
        );

        assert!(sanitize_update_file_name("pigcode-desktop-v0.2.0.dmg").is_ok());
        assert!(sanitize_update_file_name("../escape.dmg").is_err());
        assert!(sanitize_update_file_name("dir/file.dmg").is_err());
        assert!(sanitize_update_file_name(".hidden").is_err());
    }

    type MockRouteEntry = (StatusCode, Vec<(String, String)>, Vec<u8>);
    type MockRouteMap = std::collections::HashMap<String, MockRouteEntry>;

    async fn spawn_mock_http_server(
        routes: Arc<MockRouteMap>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock update server");
        let addr = listener.local_addr().expect("mock addr");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = Arc::clone(&routes);
                drop(tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let routes = Arc::clone(&routes);
                        async move {
                            let path = req.uri().path().to_owned();
                            let resp = if let Some((status, hdrs, body)) = routes.get(&path) {
                                let mut builder = Response::builder().status(*status);
                                for (k, v) in hdrs {
                                    builder = builder.header(k.as_str(), v.as_str());
                                }
                                builder
                                    .body(Full::new(Bytes::from(body.clone())))
                                    .expect("build response")
                            } else {
                                Response::builder()
                                    .status(StatusCode::NOT_FOUND)
                                    .body(Full::new(Bytes::from_static(b"not found")))
                                    .expect("404 response")
                            };
                            Ok::<_, hyper::Error>(resp)
                        }
                    });
                    drop(
                        http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), svc)
                            .await,
                    );
                }));
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn mock_server_verified_download_and_tampered_sha256_rejection() {
        let payload = b"pigcode-desktop-mock-release-archive-v0.2.0".to_vec();
        let good_sha = hex::encode(Sha256::digest(&payload));
        let tampered_sha = "0".repeat(64);
        let file_name = "pigcode-desktop-v0.2.0-aarch64-apple-darwin.tar.gz";

        let mut routes = std::collections::HashMap::new();
        routes.insert(
            "/download/archive.tar.gz".to_owned(),
            (StatusCode::OK, Vec::new(), payload.clone()),
        );
        routes.insert(
            "/redirect-to-archive".to_owned(),
            (
                StatusCode::FOUND,
                vec![("location".to_owned(), "/download/archive.tar.gz".to_owned())],
                Vec::new(),
            ),
        );
        let (addr, server_handle) = spawn_mock_http_server(Arc::new(routes)).await;

        let base = format!("http://{addr}");
        let mut routes_meta = std::collections::HashMap::new();
        routes_meta.insert(
            "/latest.json".to_owned(),
            (
                StatusCode::OK,
                Vec::new(),
                json!({
                    "version": "0.2.0",
                    "tag": "v0.2.0",
                    "publishedAt": "2026-12-04T09:00:00Z",
                    "notesUrl": "https://github.com/pigcode/pigcode/releases/tag/v0.2.0",
                    "summary": "桌面端首次引导与自动更新校验",
                    "assets": {
                        "aarch64-apple-darwin": {
                            "fileName": file_name,
                            "url": format!("{base}/redirect-to-archive"),
                            "sha256": good_sha,
                        }
                    }
                })
                .to_string()
                .into_bytes(),
            ),
        );
        let (meta_addr, meta_handle) = spawn_mock_http_server(Arc::new(routes_meta)).await;

        let source = UpdateCheckSource {
            url: format!("http://{meta_addr}/latest.json"),
            allow_loopback_http: true,
        };
        let outcome = check_for_updates(&source, "0.1.0", "aarch64-apple-darwin")
            .await
            .expect("check_for_updates");
        let release = match outcome {
            AppUpdateCheckOutcome::UpdateAvailable(rel) => rel,
            other => panic!("expected UpdateAvailable, got: {other:?}"),
        };
        assert_eq!(release.version, "0.2.0");
        let asset = release.asset.expect("asset");

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut progress_seen = false;
        let dl = download_and_verify_update(tmp.path(), &asset, true, |done, _| {
            if done == payload.len() as u64 {
                progress_seen = true;
            }
        })
        .await
        .expect("verified download must succeed");
        assert!(progress_seen);
        assert!(dl.verified_checksum);
        assert_eq!(dl.sha256_hex, good_sha);
        assert!(dl.file_path.exists());
        assert!(
            !tmp.path()
                .join("updates")
                .join(format!("{file_name}.part"))
                .exists()
        );
        assert_eq!(std::fs::read(&dl.file_path).unwrap(), payload);

        // Tampered SHA-256 MUST fail, delete `.part`, and NOT create final archive!
        let tmp_bad = tempfile::tempdir().expect("tempdir bad");
        let mut tampered_asset = asset.clone();
        tampered_asset.sha256 = Some(tampered_sha);
        let err = download_and_verify_update(tmp_bad.path(), &tampered_asset, true, |_, _| {})
            .await
            .expect_err("tampered sha256 must fail");
        assert!(err.contains("SHA-256"));
        assert!(
            !tmp_bad
                .path()
                .join("updates")
                .join(format!("{file_name}.part"))
                .exists()
        );
        assert!(!tmp_bad.path().join("updates").join(file_name).exists());

        server_handle.abort();
        meta_handle.abort();
    }
}
