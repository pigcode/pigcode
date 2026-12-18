//! Host capability plugin subsystem (RFC 05): shared `local:v1:` secret slots, `0o600` ephemeral
//! runtime config files, HTTP/HTTPS client helper, JSONC parser, and MCP / Skills / ACP Registry
//! managers.

pub mod acp_registry;
pub mod agent_usage;
pub mod agent_versions;
pub mod builtin_skills;
pub mod instance_auth;
pub mod mcp;
pub mod skills;
pub mod usage_sync;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bytes::Bytes;
use hyper::Method;
use pigcode_agents::support::http::HttpError;
use thiserror::Error;
use tracing::warn;
use url::Url;
use zeroize::Zeroizing;

use crate::config::{
    ConfigError, ensure_private_dir, tighten_private_file_permissions, write_private_file_atomic,
};
use crate::crypto::{CryptoError, MasterKey};

pub use pigcode_agents::mcp::{CompiledMcpServer, CompiledMcpTransport, compute_mcp_fingerprint};
pub use pigcode_agents::support::fs::{
    RUNTIME_DIR_NAME, RuntimeTempFile, cleanup_stale_runtime_files,
};
pub use pigcode_agents::support::http::SimpleHttpResponse;

pub use acp_registry::{
    AcpRegistryError, AcpRegistryManager, InstalledRegistryAgent, InstalledRegistryInfo,
    extract_installed_registry_info,
};
pub use agent_usage::{
    ANTIGRAVITY_USAGE_TIMEOUT, AgentUsageConfig, AgentUsageManager, AgentUsageProbeTarget,
    CLAUDE_JSONL_CACHE_TTL, CLAUDE_USAGE_TIMEOUT, CODEX_USAGE_TIMEOUT,
    DEFAULT_OPENCODE_GO_USAGE_URL, DEFAULT_USAGE_CACHE_TTL, MAX_CLAUDE_JSONL_FILES,
    MAX_CLAUDE_JSONL_TOTAL_BYTES, OPENCODE_USAGE_TIMEOUT, discover_opencode_go_keys,
    merge_local_usage_max, parse_antigravity_usage_json, parse_claude_get_usage_response,
    parse_codex_rate_limits_response, parse_opencode_go_usage_json, resolve_opencode_data_dir,
    scan_claude_jsonl_usage,
};
pub use agent_versions::{
    AgentInstallDetectInput, AgentVersionEndpoints, AgentVersionError, AgentVersionManager,
    DEFAULT_ANTIGRAVITY_MANIFEST_BASE_URL, DEFAULT_CLAUDE_RELEASES_URL, DEFAULT_NPM_REGISTRY_URL,
    DEFAULT_VERSION_CACHE_TTL, DetectedInstallMethod, MAX_AVAILABLE_VERSIONS, PlannedUpdateCommand,
    UpstreamVersionSource, compare_semver, compute_version_status,
    current_antigravity_manifest_platform, detect_agent_install_method, parse_npm_packument,
    parse_semver, validate_target_version,
};
pub use instance_auth::{
    ANTIGRAVITY_APP_DATA_DIR, ANTIGRAVITY_OAUTH_TOKEN_FILE, ANTIGRAVITY_SSH_CONNECTION_TRICK,
    ANTIGRAVITY_STRIP_ENV_VARS, CodexAuthInfo, INSTANCES_DIR_NAME, InstanceAuthChangedCallback,
    InstanceAuthError, InstanceAuthInspection, InstanceAuthManager, InstanceAuthStartTarget,
    InstanceLaunchAuthInput, InstanceLogoutTarget, InstanceProviderKind, InstanceScanRoots,
    ResolvedInstanceLaunchAuth, allocate_managed_instance_dir, detect_instance_provider,
    expand_tilde_path, extract_antigravity_auth_url, extract_device_user_code,
    extract_https_auth_url, inspect_antigravity_token_exists, inspect_codex_auth_json_readonly,
    inspect_native_antigravity_token_exists, prepare_antigravity_isolated_profile,
    prepare_claude_isolated_home, prepare_codex_isolated_home, remove_managed_instance_dir_safely,
    sanitize_claude_settings_json, sanitize_instance_dir_slug, validate_antigravity_login_response,
};
pub use mcp::{McpError, McpManager, McpScanRoots};
pub use skills::{
    ResolvedTurnSkill, SkillError, SkillScanRoots, SkillsManager, format_turn_prompt_with_skills,
};
pub use usage_sync::{
    UsageSyncRoots, UsageSyncTarget, UsageSyncThrottle, estimate_cost_usd, normalize_codex_model,
    scan_claude_dir_incremental, scan_codex_dir_incremental, scan_opencode_db_incremental,
    sync_external_usage_sources,
};

/// Maximum length of a capability secret slot identifier.
const MAX_SLOT_ID_LEN: usize = 128;

/// Errors emitted by shared capability infrastructure (secret slots, runtime files, HTTP helper).
#[derive(Debug, Error)]
pub enum CapabilityInfraError {
    #[error("invalid secret slot id `{slot_id}`: {reason}")]
    InvalidSlotId { slot_id: String, reason: String },

    #[error("local credential crypto error: {0}")]
    Crypto(#[from] CryptoError),

    #[error("host config / directory error: {0}")]
    Config(#[from] ConfigError),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("HTTP request error: {0}")]
    Http(String),
}

impl From<HttpError> for CapabilityInfraError {
    fn from(err: HttpError) -> Self {
        Self::Http(err.0)
    }
}

/// Validates a capability secret slot filename so it cannot traverse directories.
pub fn validate_capability_slot_id(slot_id: &str) -> Result<(), CapabilityInfraError> {
    if slot_id.is_empty() || slot_id.len() > MAX_SLOT_ID_LEN {
        return Err(CapabilityInfraError::InvalidSlotId {
            slot_id: slot_id.to_owned(),
            reason: format!("length must be 1..={MAX_SLOT_ID_LEN}"),
        });
    }
    if !slot_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || slot_id.starts_with('.')
        || slot_id.contains("..")
    {
        return Err(CapabilityInfraError::InvalidSlotId {
            slot_id: slot_id.to_owned(),
            reason: "only ASCII letters, digits, `-`, `_`, `.` (no leading `.` or `..`) allowed"
                .to_owned(),
        });
    }
    Ok(())
}

/// Sealed storage for `<profileDir>/capabilities/.secrets/<slot_id>` using the Host's `local:v1:`
/// AES-256-GCM [`MasterKey`].
#[derive(Debug, Clone)]
pub struct CapabilitySecretStore {
    secrets_dir: PathBuf,
    master_key: MasterKey,
}

impl CapabilitySecretStore {
    /// Targets `<profile_dir>/capabilities/.secrets`.
    #[must_use]
    pub fn in_profile_dir(profile_dir: &Path, master_key: MasterKey) -> Self {
        Self {
            secrets_dir: profile_dir.join("capabilities").join(".secrets"),
            master_key,
        }
    }

    /// Returns `<profileDir>/capabilities/.secrets`.
    #[must_use]
    pub fn secrets_dir(&self) -> &Path {
        &self.secrets_dir
    }

    /// Resolves and validates the file path for `slot_id`.
    pub fn slot_path(&self, slot_id: &str) -> Result<PathBuf, CapabilityInfraError> {
        validate_capability_slot_id(slot_id)?;
        Ok(self.secrets_dir.join(slot_id))
    }

    /// Seals a string map into `<profileDir>/capabilities/.secrets/<slot_id>` (`0o600`).
    /// If `map` is empty, deletes any existing slot instead of keeping an empty secret file.
    pub fn seal_map(
        &self,
        slot_id: &str,
        map: &BTreeMap<String, String>,
    ) -> Result<(), CapabilityInfraError> {
        if map.is_empty() {
            let _ = self.delete_slot(slot_id)?;
            return Ok(());
        }
        let path = self.slot_path(slot_id)?;
        if let Some(cap_dir) = self.secrets_dir.parent() {
            ensure_private_dir(cap_dir)?;
        }
        ensure_private_dir(&self.secrets_dir)?;

        let payload = Zeroizing::new(serde_json::to_vec(map)?);
        let sealed = self.master_key.seal_bytes(&payload)?;
        let content = format!("{sealed}\n");
        write_private_file_atomic(&path, content.as_bytes()).map_err(|source| {
            CapabilityInfraError::Io {
                path: path.clone(),
                source,
            }
        })?;
        Ok(())
    }

    /// Reads and unseals a string map from `<profileDir>/capabilities/.secrets/<slot_id>`.
    /// Returns an empty map when the slot does not exist.
    pub fn unseal_map(
        &self,
        slot_id: &str,
    ) -> Result<BTreeMap<String, String>, CapabilityInfraError> {
        let path = self.slot_path(slot_id)?;
        let raw = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(source) => return Err(CapabilityInfraError::Io { path, source }),
        };

        if let Err(err) = tighten_private_file_permissions(&path) {
            warn!(
                path = %path.display(),
                error = %err,
                "failed to tighten capability secret slot permissions to 0o600"
            );
        }

        let plaintext = self.master_key.unseal_bytes(raw.trim())?;
        let parsed: BTreeMap<String, String> = serde_json::from_slice(&plaintext)?;
        Ok(parsed)
    }

    /// Removes `<profileDir>/capabilities/.secrets/<slot_id>` if present.
    pub fn delete_slot(&self, slot_id: &str) -> Result<bool, CapabilityInfraError> {
        let path = self.slot_path(slot_id)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(CapabilityInfraError::Io { path, source }),
        }
    }
}

/// Strips JSONC comments (`//`, `/* */`) and trailing commas before `}`/`]` while keeping string
/// literals intact and rejecting unterminated `/*` block comments.
pub fn strip_jsonc(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len);
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < len {
        let b = bytes[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            out.push(b' ');
            out.push(b' ');
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    out.push(b' ');
                    out.push(b' ');
                    i += 2;
                    closed = true;
                    break;
                }
                out.push(if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    bytes[i]
                } else {
                    b' '
                });
                i += 1;
            }
            if !closed {
                return Err("unterminated `/*` block comment".to_owned());
            }
            continue;
        }

        out.push(b);
        i += 1;
    }

    // Blank single trailing comma before `}` or `]` outside strings.
    let mut in_str = false;
    let mut esc = false;
    let mut idx = 0;
    while idx < out.len() {
        let b = out[idx];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            idx += 1;
            continue;
        }
        if b == b',' {
            let mut look = idx + 1;
            while look < out.len() && out[look].is_ascii_whitespace() {
                look += 1;
            }
            if look < out.len() && (out[look] == b'}' || out[look] == b']') {
                out[idx] = b' ';
            }
        }
        idx += 1;
    }

    String::from_utf8(out).map_err(|err| format!("invalid UTF-8 after JSONC strip: {err}"))
}

/// Executes a single HTTP/1.1 or HTTPS (rustls + webpki-roots) request with strict timeout and
/// maximum response size cap. Follows up to 5 HTTP redirects for `GET` requests while blocking
/// HTTPS→HTTP downgrades / non-HTTP(S) schemes and stripping sensitive headers across origin hops.
pub async fn send_http_request(
    method: Method,
    url_str: &str,
    headers: &BTreeMap<String, String>,
    body: Option<Bytes>,
    timeout: Duration,
    max_body_bytes: usize,
) -> Result<SimpleHttpResponse, CapabilityInfraError> {
    pigcode_agents::support::http::send_http_request(
        method,
        url_str,
        headers,
        body,
        timeout,
        max_body_bytes,
    )
    .await
    .map_err(Into::into)
}

#[cfg(test)]
pub(crate) fn resolve_redirect_target(
    current_url: &Url,
    location: &str,
) -> Result<Url, CapabilityInfraError> {
    pigcode_agents::support::http::resolve_redirect_target(current_url, location)
        .map_err(Into::into)
}

pub(crate) async fn send_http_once(
    method: Method,
    url: &Url,
    headers: &BTreeMap<String, String>,
    body: Option<Bytes>,
    max_body_bytes: usize,
) -> Result<SimpleHttpResponse, CapabilityInfraError> {
    pigcode_agents::support::http::send_http_once(method, url, headers, body, max_body_bytes)
        .await
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::body::Incoming;
    use hyper::{Request, StatusCode};
    use hyper_util::rt::TokioIo;
    use pigcode_agents::support::http::same_http_origin;
    use serde_json::{Map, Value, json};
    use tempfile::TempDir;

    #[test]
    fn capability_secret_store_seals_unseals_and_rejects_traversal() {
        let dir = TempDir::new().expect("tempdir");
        let key = MasterKey::from_bytes([0x42; 32]);
        let store = CapabilitySecretStore::in_profile_dir(dir.path(), key);

        assert!(store.slot_path("../escape").is_err());
        assert!(store.slot_path(".hidden").is_err());
        assert!(store.slot_path("a/b").is_err());

        let mut secrets = BTreeMap::new();
        secrets.insert("GITHUB_TOKEN".to_owned(), "ghp_super_secret".to_owned());
        store.seal_map("mcp-github", &secrets).expect("seal");

        let raw_on_disk =
            fs::read_to_string(store.slot_path("mcp-github").unwrap()).expect("read raw");
        assert!(raw_on_disk.starts_with("local:v1:"));
        assert!(!raw_on_disk.contains("ghp_super_secret"));

        let unsealed = store.unseal_map("mcp-github").expect("unseal");
        assert_eq!(unsealed, secrets);

        // Sealing an empty map deletes the slot cleanly.
        store
            .seal_map("mcp-github", &BTreeMap::new())
            .expect("clear");
        assert!(!store.slot_path("mcp-github").unwrap().exists());
    }

    #[test]
    fn runtime_temp_file_drops_and_stale_cleanup_sweeps_orphans() {
        let dir = TempDir::new().expect("tempdir");
        let path = {
            let guard = RuntimeTempFile::create_json(dir.path(), "mcp", &json!({"ok": true}))
                .expect("create runtime file");
            assert!(guard.path().exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(guard.path()).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
            guard.path().to_path_buf()
        };
        assert!(!path.exists(), "RuntimeTempFile must delete on Drop");

        // Orphaned file is swept by startup cleanup.
        let runtime_dir = dir.path().join(RUNTIME_DIR_NAME);
        fs::create_dir_all(&runtime_dir).unwrap();
        let orphan = runtime_dir.join("mcp-stale.json");
        let keep = runtime_dir.join("other.txt");
        fs::write(&orphan, "{}").unwrap();
        fs::write(&keep, "keep").unwrap();

        let swept = cleanup_stale_runtime_files(dir.path());
        assert_eq!(swept, 1);
        assert!(!orphan.exists());
        assert!(keep.exists());
    }

    #[test]
    fn strip_jsonc_handles_comments_trailing_commas_and_unterminated_block() {
        let input = r#"{
            // line comment with "quotes"
            "mcpServers": {
                "demo": {
                    "url": "https://example.com/a//b/*c*/", /* inline comment */
                },
            }
        }"#;
        let stripped = strip_jsonc(input).expect("strip");
        let parsed: Value = serde_json::from_str(&stripped).expect("parse json");
        assert_eq!(
            parsed["mcpServers"]["demo"]["url"],
            "https://example.com/a//b/*c*/"
        );
        assert!(strip_jsonc("{ /* unterminated }").is_err());
    }

    #[test]
    fn http_redirect_blocks_https_downgrade_and_non_http_schemes() {
        let https_origin = Url::parse("https://cdn.example.com/registry/v1/agent.tar.gz").unwrap();

        let downgrade = resolve_redirect_target(&https_origin, "http://cdn.example.com/agent.tgz")
            .expect_err("HTTPS -> HTTP downgrade must be rejected");
        assert!(downgrade.to_string().contains("downgrade"));

        let file_scheme = resolve_redirect_target(&https_origin, "file:///etc/passwd")
            .expect_err("non-HTTP(S) redirect scheme must be rejected");
        assert!(file_scheme.to_string().contains("unsupported URL scheme"));

        let ftp_scheme = resolve_redirect_target(&https_origin, "ftp://mirror.example.com/a")
            .expect_err("ftp redirect scheme must be rejected");
        assert!(ftp_scheme.to_string().contains("unsupported URL scheme"));

        let valid_https = resolve_redirect_target(&https_origin, "https://mirror.example.com/b")
            .expect("HTTPS -> HTTPS redirect allowed");
        assert_eq!(valid_https.as_str(), "https://mirror.example.com/b");
        assert!(!same_http_origin(&https_origin, &valid_https));

        let same_origin = resolve_redirect_target(&https_origin, "/v2/agent.tar.gz")
            .expect("relative HTTPS redirect allowed");
        assert!(same_http_origin(&https_origin, &same_origin));
    }

    #[tokio::test]
    async fn http_redirect_strips_sensitive_headers_across_origins_and_preserves_same_origin() {
        use hyper::Response;
        use hyper::service::service_fn;
        use tokio::net::TcpListener;

        let dest_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dest_addr = dest_listener.local_addr().unwrap();
        let dest_task = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((stream, _)) = dest_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _served = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(|req: Request<Incoming>| async move {
                                let mut seen = Map::new();
                                for (k, v) in req.headers() {
                                    if let Ok(val) = v.to_str() {
                                        seen.insert(
                                            k.as_str().to_owned(),
                                            Value::String(val.to_owned()),
                                        );
                                    }
                                }
                                let body = serde_json::to_vec(&Value::Object(seen)).unwrap();
                                Ok::<_, hyper::Error>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        });

        let src_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let src_addr = src_listener.local_addr().unwrap();
        let dest_url = format!("http://{dest_addr}/dest");
        let src_task = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((stream, _)) = src_listener.accept().await else {
                    break;
                };
                let dest_url = dest_url.clone();
                tokio::spawn(async move {
                    let _served = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |req: Request<Incoming>| {
                                let dest_url = dest_url.clone();
                                async move {
                                    let resp = match req.uri().path() {
                                        "/same" => Response::builder()
                                            .status(StatusCode::FOUND)
                                            .header("location", "/final")
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                        "/final" => {
                                            let mut seen = Map::new();
                                            for (k, v) in req.headers() {
                                                if let Ok(val) = v.to_str() {
                                                    seen.insert(
                                                        k.as_str().to_owned(),
                                                        Value::String(val.to_owned()),
                                                    );
                                                }
                                            }
                                            let body =
                                                serde_json::to_vec(&Value::Object(seen)).unwrap();
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .body(Full::new(Bytes::from(body)))
                                                .unwrap()
                                        }
                                        "/cross" => Response::builder()
                                            .status(StatusCode::TEMPORARY_REDIRECT)
                                            .header("location", dest_url)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                        "/bad-scheme" => Response::builder()
                                            .status(StatusCode::FOUND)
                                            .header("location", "file:///etc/passwd")
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                        _ => Response::builder()
                                            .status(StatusCode::NOT_FOUND)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                    };
                                    Ok::<_, hyper::Error>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let mut req_headers = BTreeMap::new();
        req_headers.insert("Authorization".to_owned(), "Bearer top-secret".to_owned());
        req_headers.insert(
            "Proxy-Authorization".to_owned(),
            "Basic c2VjcmV0".to_owned(),
        );
        req_headers.insert("Cookie".to_owned(), "session=abc123".to_owned());
        req_headers.insert("X-Api-Key".to_owned(), "key_999".to_owned());
        req_headers.insert("X-Custom-Secret".to_owned(), "custom_123".to_owned());
        req_headers.insert("Accept".to_owned(), "application/json".to_owned());

        // 1. Same-origin redirect preserves caller headers.
        let same_resp = send_http_request(
            Method::GET,
            &format!("http://{src_addr}/same"),
            &req_headers,
            None,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .expect("same-origin redirect succeeds");
        let same_seen: Value = serde_json::from_slice(&same_resp.body).unwrap();
        assert_eq!(same_seen["authorization"], "Bearer top-secret");
        assert_eq!(same_seen["x-api-key"], "key_999");

        // 2. Cross-origin redirect strips ALL sensitive/custom headers while preserving Accept.
        let cross_resp = send_http_request(
            Method::GET,
            &format!("http://{src_addr}/cross"),
            &req_headers,
            None,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .expect("cross-origin redirect succeeds");
        let cross_seen: Value = serde_json::from_slice(&cross_resp.body).unwrap();
        assert!(cross_seen.get("authorization").is_none());
        assert!(cross_seen.get("proxy-authorization").is_none());
        assert!(cross_seen.get("cookie").is_none());
        assert!(cross_seen.get("x-api-key").is_none());
        assert!(cross_seen.get("x-custom-secret").is_none());
        assert_eq!(cross_seen["accept"], "application/json");

        // 3. Non-HTTP(S) redirect scheme is rejected live.
        let bad_err = send_http_request(
            Method::GET,
            &format!("http://{src_addr}/bad-scheme"),
            &req_headers,
            None,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .expect_err("file:// redirect must fail");
        assert!(bad_err.to_string().contains("unsupported URL scheme"));

        src_task.abort();
        dest_task.abort();
    }
}
