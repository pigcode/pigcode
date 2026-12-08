//! Dual `CefRequestContext` profile isolation (M128+ single-level cache rules), site access
//! policy, human takeover state machine, and Noise IK remote `localhost` proxy descriptors.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

/// Dual profile strategy backed by separate `CefRequestContext` instances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BrowserProfileKind {
    /// Pure in-memory incognito profile (`cache_path = ""`); ideal for isolated automated research.
    IsolatedMemory,
    /// Persistent per-thread profile stored as a direct child of `root_cache_path` (`agent-<slug>`).
    IsolatedThread { thread_slug: String },
    /// Shared with Workbench everyday `Browser` tabs (`<root_cache_path>/default`) for seamless login/CAPTCHA handoff.
    UserShared,
}

/// Errors returned while validating profile paths or site/upload rules.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProfilePolicyError {
    #[error("invalid thread profile slug `{0}` (must match `[a-zA-Z0-9_-]`, no path separators)")]
    InvalidProfileSlug(String),
    #[error("invalid URL `{0}`: {1}")]
    InvalidUrl(String, String),
    #[error("file upload path `{path}` escapes session workspace `{workspace}`")]
    UploadOutsideWorkspace { path: String, workspace: String },
}

/// Resolves the CEF `CefRequestContextSettings.cache_path` enforcing M128+'s rule that every
/// persistent profile MUST be a direct single-level child of `root_cache_path` (or `None` for incognito).
pub fn resolve_profile_cache_dir(
    root_cache_path: &Path,
    profile: &BrowserProfileKind,
) -> Result<Option<PathBuf>, ProfilePolicyError> {
    match profile {
        BrowserProfileKind::IsolatedMemory => Ok(None),
        BrowserProfileKind::UserShared => Ok(Some(root_cache_path.join("default"))),
        BrowserProfileKind::IsolatedThread { thread_slug } => {
            if thread_slug.is_empty()
                || thread_slug.len() > 64
                || !thread_slug
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(ProfilePolicyError::InvalidProfileSlug(thread_slug.clone()));
            }
            Ok(Some(root_cache_path.join(format!("agent-{thread_slug}"))))
        }
    }
}

/// Control ownership state of a Workbench / Agent browser tab (`Take over` / `Return control`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TabControlState {
    #[default]
    Idle,
    AgentControlled {
        thread_id: String,
        run_id: String,
    },
    AwaitingHumanTakeover {
        thread_id: String,
        reason: String,
    },
    HumanTakenOver {
        thread_id: String,
    },
}

/// Live metadata for one CEF tab managed by `pigcode-browser-engine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TabState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_thread: Option<String>,
    pub tab_id: String,
    pub url: String,
    pub title: String,
    pub profile: BrowserProfileKind,
    pub visible: bool,
    pub control_state: TabControlState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_host_id: Option<String>,
}

/// Per-remote-host local loopback proxy rule applied strictly to that host's `CefRequestContext`
/// (`SetPreference("proxy", ...)`), tunneling `localhost:<port>` + WebSocket HMR over Noise IK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoteLoopbackProxyConfig {
    pub remote_host_id: String,
    /// Ephemeral local proxy endpoint (`http://127.0.0.1:<port>`).
    pub local_proxy_url: String,
    /// Only loopback targets (`localhost`, `127.0.0.1`, `[::1]`) route through the Noise tunnel;
    /// public internet requests go direct unless configured otherwise.
    #[serde(default = "default_true")]
    pub loopback_only: bool,
}

const fn default_true() -> bool {
    true
}

/// Site-level navigation and upload policy enforced by `builtin:browser-use` (independent of OS CUA).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SitePolicy {
    #[serde(default)]
    pub denied_domains: Vec<String>,
    /// Optional explicit allowlist; when non-empty, only listed domains (plus `localhost`) are auto-allowed.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// Domains that always escalate mutating actions to L3 human confirmation (banking, cloud billing, etc.).
    #[serde(default = "default_sensitive_domains")]
    pub sensitive_domains: Vec<String>,
    /// Disallow arbitrary non-http(s) navigation (e.g. `file://`, `chrome://`, `javascript:`).
    #[serde(default = "default_true")]
    pub http_https_only: bool,
}

impl Default for SitePolicy {
    fn default() -> Self {
        Self {
            denied_domains: Vec::new(),
            allowed_domains: Vec::new(),
            sensitive_domains: default_sensitive_domains(),
            http_https_only: true,
        }
    }
}

fn default_sensitive_domains() -> Vec<String> {
    vec![
        "accounts.google.com".to_owned(),
        "appleid.apple.com".to_owned(),
        "login.microsoftonline.com".to_owned(),
        "billing.stripe.com".to_owned(),
        "dashboard.stripe.com".to_owned(),
    ]
}

/// Result of checking a navigation target URL against [`SitePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteAccessDecision {
    Allow,
    RequireConfirmation { reason: String },
    Deny { reason: String },
}

/// Strips Windows `\\?\` extended-length prefix ONLY when followed by a local drive (`X:\`),
/// preserving UNC paths (`\\?\UNC\...`) untouched so CEF and Windows path comparisons work reliably.
#[must_use]
pub fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str()
            && let Some(rest) = s.strip_prefix(r"\\?\")
        {
            let bytes = rest.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
            {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

impl SitePolicy {
    /// Evaluates whether the Agent may navigate to `raw_url`.
    pub fn evaluate_url(&self, raw_url: &str) -> Result<SiteAccessDecision, ProfilePolicyError> {
        if raw_url.eq_ignore_ascii_case("about:blank") {
            return Ok(SiteAccessDecision::Allow);
        }
        let parsed = Url::parse(raw_url)
            .map_err(|e| ProfilePolicyError::InvalidUrl(raw_url.to_owned(), e.to_string()))?;

        let scheme = parsed.scheme();
        if scheme == "file" {
            return Ok(SiteAccessDecision::Deny {
                reason: "内置浏览器策略禁止访问本地 `file:` 协议".to_owned(),
            });
        }
        if self.http_https_only && !matches!(scheme, "http" | "https") {
            return Ok(SiteAccessDecision::Deny {
                reason: format!("内置浏览器策略禁止访问非 HTTP(S) 协议 `{scheme}:`"),
            });
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Ok(SiteAccessDecision::Deny {
                reason: "安全策略拒绝包含内嵌用户名/密码（userinfo）的 URL".to_owned(),
            });
        }

        let Some((host, is_loopback_host)) = canonicalize_url_host(&parsed) else {
            return Ok(SiteAccessDecision::Deny {
                reason: "目标 URL 缺少合法主机名".to_owned(),
            });
        };

        if self.denied_domains.iter().any(|d| host_matches(&host, d)) {
            return Ok(SiteAccessDecision::Deny {
                reason: format!("站点 `{host}` 已被策略列入黑名单"),
            });
        }

        if self
            .sensitive_domains
            .iter()
            .any(|d| host_matches(&host, d))
        {
            return Ok(SiteAccessDecision::RequireConfirmation {
                reason: format!("站点 `{host}` 属于敏感账号/支付域，需人工确认或接管"),
            });
        }

        let is_loopback = matches!(scheme, "http" | "https") && is_loopback_host;
        if !self.allowed_domains.is_empty()
            && !is_loopback
            && !self.allowed_domains.iter().any(|d| host_matches(&host, d))
        {
            return Ok(SiteAccessDecision::RequireConfirmation {
                reason: format!("站点 `{host}` 不在白名单内，需人工确认后访问"),
            });
        }

        Ok(SiteAccessDecision::Allow)
    }

    /// Loads user/enterprise browser site policy from `<profileDir>/browser-site-policy.json`.
    /// Missing file falls back to `Default`; malformed/unreadable existing file fails closed.
    #[must_use]
    pub fn load_from_profile(profile_dir: &Path) -> Self {
        let path = profile_dir.join("browser-site-policy.json");
        match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<Self>(&raw).unwrap_or_else(|_| Self {
                http_https_only: true,
                allowed_domains: Vec::new(),
                denied_domains: vec!["*".to_owned()],
                sensitive_domains: Vec::new(),
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self {
                http_https_only: true,
                allowed_domains: Vec::new(),
                denied_domains: vec!["*".to_owned()],
                sensitive_domains: Vec::new(),
            },
        }
    }

    /// Confines `DOM.setFileInputFiles` uploads strictly inside the active session workspace root.
    pub fn validate_upload_path(
        workspace_root: &Path,
        candidate_file: &Path,
    ) -> Result<PathBuf, ProfilePolicyError> {
        let canon_root =
            strip_windows_verbatim_prefix(std::fs::canonicalize(workspace_root).map_err(|_| {
                ProfilePolicyError::UploadOutsideWorkspace {
                    path: candidate_file.display().to_string(),
                    workspace: workspace_root.display().to_string(),
                }
            })?);
        let canon_file =
            strip_windows_verbatim_prefix(std::fs::canonicalize(candidate_file).map_err(|_| {
                ProfilePolicyError::UploadOutsideWorkspace {
                    path: candidate_file.display().to_string(),
                    workspace: workspace_root.display().to_string(),
                }
            })?);
        if !canon_file.starts_with(&canon_root) {
            return Err(ProfilePolicyError::UploadOutsideWorkspace {
                path: candidate_file.display().to_string(),
                workspace: workspace_root.display().to_string(),
            });
        }
        Ok(canon_file)
    }
}

fn canonicalize_url_host(parsed: &Url) -> Option<(String, bool)> {
    match parsed.host()? {
        url::Host::Domain(d) => {
            let clean = d.trim_end_matches('.').to_ascii_lowercase();
            if clean.is_empty() {
                return None;
            }
            let loopback = clean == "localhost" || clean.ends_with(".localhost");
            Some((clean, loopback))
        }
        url::Host::Ipv4(ip) => {
            let loopback = ip.is_loopback() || ip.is_unspecified();
            Some((ip.to_string(), loopback))
        }
        url::Host::Ipv6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                let loopback = v4.is_loopback() || v4.is_unspecified();
                return Some((v4.to_string(), loopback));
            }
            let loopback = ip.is_loopback() || ip.is_unspecified();
            Some((ip.to_string(), loopback))
        }
    }
}

fn normalize_host_pattern(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim_end_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        return Some(match ip {
            std::net::IpAddr::V4(v4) => v4.to_string(),
            std::net::IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map_or_else(|| v6.to_string(), |v4| v4.to_string()),
        });
    }
    let parse_input = if unbracketed.contains(':') {
        format!("[{unbracketed}]")
    } else {
        unbracketed.to_owned()
    };
    if let Ok(parsed) = url::Host::parse(&parse_input) {
        return Some(match parsed {
            url::Host::Domain(d) => d.trim_end_matches('.').to_ascii_lowercase(),
            url::Host::Ipv4(v4) => v4.to_string(),
            url::Host::Ipv6(v6) => v6
                .to_ipv4_mapped()
                .map_or_else(|| v6.to_string(), |v4| v4.to_string()),
        });
    }
    Some(unbracketed.to_ascii_lowercase())
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let p_raw = pattern.trim();
    if p_raw == "*" {
        return !host.trim().is_empty();
    }
    let Some(p) = normalize_host_pattern(p_raw) else {
        return false;
    };
    let h = normalize_host_pattern(host).unwrap_or_else(|| host.trim().to_ascii_lowercase());
    h == p || h.ends_with(&format!(".{p}"))
}

/// Validates an explicitly configured browser endpoint without contacting it.
pub fn remote_cdp_endpoint(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim())
        .map_err(|_| "请在宿主的「桌面与浏览器」设置中填写远端 CDP 地址".to_owned())?;
    if !matches!(url.scheme(), "ws" | "wss" | "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "CDP 地址须为 HTTP(S) 或 WS(S) 浏览器端点，不接受内嵌用户名、密码或片段".into(),
        );
    }
    if matches!(url.scheme(), "ws" | "wss")
        && !(url.path().ends_with("/devtools/browser")
            || url
                .path()
                .rsplit_once("/devtools/browser/")
                .is_some_and(|(_, id)| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }))
    {
        return Err("WebSocket 地址需要指向浏览器级 /devtools/browser 端点".into());
    }
    Ok(url)
}

/// Persistent browser site permission categories (`<profileDir>/browser-site-permissions.json`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SitePermissionKind {
    Camera,
    Microphone,
    Geolocation,
    Notifications,
    Clipboard,
}

impl SitePermissionKind {
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Camera => "摄像头",
            Self::Microphone => "麦克风",
            Self::Geolocation => "地理位置",
            Self::Notifications => "通知",
            Self::Clipboard => "剪贴板",
        }
    }
}

/// Persisted user decision for a `(origin, SitePermissionKind)` pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SitePermissionDecision {
    Allow,
    Deny,
    #[default]
    Ask,
}

/// One persisted site permission entry stored in `<profileDir>/browser-site-permissions.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SitePermissionRule {
    pub origin: String,
    pub permission: SitePermissionKind,
    pub decision: SitePermissionDecision,
}

/// File-backed site permissions store shared between `pigcode-desktop`, `pigcode-host`, and CEF sidecar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BrowserSitePermissionsStore {
    #[serde(default)]
    pub rules: Vec<SitePermissionRule>,
}

impl BrowserSitePermissionsStore {
    pub const FILE_NAME: &'static str = "browser-site-permissions.json";

    #[must_use]
    pub fn file_path(profile_dir: &Path) -> PathBuf {
        profile_dir.join(Self::FILE_NAME)
    }

    #[must_use]
    pub fn load(profile_dir: &Path) -> Self {
        let path = Self::file_path(profile_dir);
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, profile_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(profile_dir).map_err(|e| format!("无法创建配置目录：{e}"))?;
        let path = Self::file_path(profile_dir);
        let raw = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = profile_dir.join(format!(
            ".{}.{}.{}.tmp",
            Self::FILE_NAME,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        {
            use std::io::Write as _;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts
                .open(&tmp)
                .map_err(|e| format!("无法创建站点权限临时文件：{e}"))?;
            file.write_all(raw.as_bytes())
                .map_err(|e| format!("无法写入站点权限配置：{e}"))?;
            file.sync_all()
                .map_err(|e| format!("无法刷盘站点权限配置：{e}"))?;
        }
        std::fs::rename(&tmp, &path).map_err(|e| {
            drop(std::fs::remove_file(&tmp));
            format!("无法提交站点权限配置：{e}")
        })
    }

    #[must_use]
    pub fn normalize_origin(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        let mut parsed = Url::parse(trimmed)
            .or_else(|_| Url::parse(&format!("https://{trimmed}")))
            .ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        if let Some(clean) = parsed
            .host_str()
            .filter(|h| h.ends_with('.'))
            .map(|h| h.trim_end_matches('.').to_owned())
        {
            parsed.set_host(Some(&clean)).ok()?;
        }
        let origin = parsed.origin().ascii_serialization();
        (origin != "null").then_some(origin)
    }

    #[must_use]
    pub fn evaluate(&self, origin: &str, permission: SitePermissionKind) -> SitePermissionDecision {
        let normalized = Self::normalize_origin(origin).unwrap_or_else(|| origin.trim().to_owned());
        self.rules
            .iter()
            .find(|r| r.origin.eq_ignore_ascii_case(&normalized) && r.permission == permission)
            .map(|r| r.decision)
            .unwrap_or(SitePermissionDecision::Ask)
    }

    pub fn set(
        &mut self,
        origin: &str,
        permission: SitePermissionKind,
        decision: SitePermissionDecision,
    ) -> Result<(), String> {
        let normalized = Self::normalize_origin(origin)
            .ok_or_else(|| format!("无效的站点源 `{origin}`（需为 http:// 或 https:// 域名）"))?;
        if let Some(existing) = self
            .rules
            .iter_mut()
            .find(|r| r.origin.eq_ignore_ascii_case(&normalized) && r.permission == permission)
        {
            existing.decision = decision;
        } else {
            self.rules.push(SitePermissionRule {
                origin: normalized,
                permission,
                decision,
            });
            self.rules.sort_by(|a, b| {
                a.origin
                    .cmp(&b.origin)
                    .then_with(|| a.permission.cmp(&b.permission))
            });
        }
        Ok(())
    }

    pub fn remove(&mut self, origin: &str, permission: SitePermissionKind) -> bool {
        let normalized = Self::normalize_origin(origin).unwrap_or_else(|| origin.trim().to_owned());
        let before = self.rules.len();
        self.rules.retain(|r| {
            !(r.origin.eq_ignore_ascii_case(&normalized) && r.permission == permission)
        });
        self.rules.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_cache_enforces_single_level_child_and_blocks_traversal() {
        let root = Path::new("/tmp/pigcode-cef-root");
        assert_eq!(
            resolve_profile_cache_dir(root, &BrowserProfileKind::IsolatedMemory).unwrap(),
            None
        );
        assert_eq!(
            resolve_profile_cache_dir(root, &BrowserProfileKind::UserShared).unwrap(),
            Some(root.join("default"))
        );
        assert_eq!(
            resolve_profile_cache_dir(
                root,
                &BrowserProfileKind::IsolatedThread {
                    thread_slug: "th_abc-1".to_owned()
                }
            )
            .unwrap(),
            Some(root.join("agent-th_abc-1"))
        );
        assert!(
            resolve_profile_cache_dir(
                root,
                &BrowserProfileKind::IsolatedThread {
                    thread_slug: "../escape".to_owned()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn site_policy_blocks_non_http_and_escalates_sensitive_domains() {
        let policy = SitePolicy {
            denied_domains: vec!["evil.example".to_owned()],
            allowed_domains: vec!["docs.rs".to_owned()],
            ..Default::default()
        };
        assert_eq!(
            policy.evaluate_url("http://localhost:5173").unwrap(),
            SiteAccessDecision::Allow
        );
        assert_eq!(
            policy.evaluate_url("https://docs.rs/cef").unwrap(),
            SiteAccessDecision::Allow
        );
        assert!(matches!(
            policy.evaluate_url("file:///etc/passwd").unwrap(),
            SiteAccessDecision::Deny { .. }
        ));
        assert!(matches!(
            policy.evaluate_url("https://sub.evil.example/x").unwrap(),
            SiteAccessDecision::Deny { .. }
        ));
        assert!(matches!(
            policy
                .evaluate_url("https://dashboard.stripe.com/pay")
                .unwrap(),
            SiteAccessDecision::RequireConfirmation { .. }
        ));
    }

    #[test]
    fn upload_validation_rejects_paths_outside_workspace() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let ok_file = ws.path().join("demo.png");
        let bad_file = outside.path().join("secret.pem");
        std::fs::write(&ok_file, b"ok").unwrap();
        std::fs::write(&bad_file, b"secret").unwrap();

        assert!(SitePolicy::validate_upload_path(ws.path(), &ok_file).is_ok());
        assert!(SitePolicy::validate_upload_path(ws.path(), &bad_file).is_err());
    }

    #[test]
    fn audit_p0_1_p0_5_upload_symlink_escape_trailing_dot_fqdn_and_malformed_policy_fail_closed() {
        // 1. Trailing-dot FQDN & wildcard `*.` normalization must never bypass deny/sensitive rules.
        let policy = SitePolicy {
            denied_domains: vec!["*.evil.example".to_owned()],
            ..Default::default()
        };
        assert!(matches!(
            policy
                .evaluate_url("https://sub.evil.example./secret")
                .unwrap(),
            SiteAccessDecision::Deny { .. }
        ));
        assert!(matches!(
            policy.evaluate_url("https://evil.example./").unwrap(),
            SiteAccessDecision::Deny { .. }
        ));
        assert!(matches!(
            policy
                .evaluate_url("https://dashboard.stripe.com./pay")
                .unwrap(),
            SiteAccessDecision::RequireConfirmation { .. }
        ));

        // 2. Malformed browser-site-policy.json must fail-closed.
        let prof = tempfile::tempdir().unwrap();
        std::fs::write(
            prof.path().join("browser-site-policy.json"),
            "{ broken json",
        )
        .unwrap();
        let loaded = SitePolicy::load_from_profile(prof.path());
        assert!(matches!(
            loaded.evaluate_url("https://example.com").unwrap(),
            SiteAccessDecision::Deny { .. }
        ));

        // 3. Symlink leaf and intermediate directory symlinks pointing outside workspace must fail.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let ws = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("id_rsa");
            std::fs::write(&secret, b"private-key").unwrap();

            let leaf_link = ws.path().join("leak.txt");
            symlink(&secret, &leaf_link).unwrap();
            assert!(
                SitePolicy::validate_upload_path(ws.path(), &leaf_link).is_err(),
                "leaf symlink escaping workspace must be rejected"
            );

            let dir_link = ws.path().join("subdir");
            symlink(outside.path(), &dir_link).unwrap();
            assert!(
                SitePolicy::validate_upload_path(ws.path(), &dir_link.join("id_rsa")).is_err(),
                "intermediate directory symlink escaping workspace must be rejected"
            );
        }
    }
}
