//! Chrome login-state importer (Cookies + LocalStorage) for Pigcode's built-in CEF browser.
//!
//! Security & privacy invariants:
//! - Never reads or imports Chrome passwords or autofill data.
//! - Operates strictly on read-only snapshots inside `0o700` temporary directories; never locks
//!   or mutates Chrome's live profile databases.
//! - Zeroizes derived key material and decrypted cookie buffers promptly and never logs secret
//!   values, cookie values, or LocalStorage values.
//! - Honors macOS Keychain access refusal (`errSecInteractionNotAllowed`, `errSecAuthFailed`,
//!   `errSecUserCanceled`) by aborting the entire import immediately without touching LocalStorage.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes::Aes128;
use aes::cipher::{BlockDecrypt as _, KeyInit as _};
use aes_gcm::aead::Aead as _;
use aes_gcm::{Aes256Gcm, Nonce};
#[cfg(target_os = "windows")]
use base64::Engine as _;
#[cfg(target_os = "windows")]
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::cef_runtime::{discover_cef_sidecar_executable, spawn_cef_sidecar_with_options};
use crate::ipc::{BrowserCommand, BrowserEvent};
use crate::profile::BrowserProfileKind;
use crate::transport::{SidecarClient, default_sidecar_socket_path};

/// Seconds between Windows/Chrome epoch (1601-01-01) and Unix epoch (1970-01-01).
const CHROME_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;
/// Chromium maximum cookie lifetime (400 days) applied when persisting Chrome session cookies.
const IMPORTED_SESSION_COOKIE_MAX_AGE_SECS: i64 = 400 * 24 * 60 * 60;
const COOKIE_BATCH_SIZE: usize = 64;
const MAX_LOCAL_STORAGE_ORIGINS: usize = 1_000;
const MAX_LOCAL_STORAGE_BYTES: usize = 128 * 1024 * 1024;
#[cfg(any(target_os = "macos", target_os = "windows"))]
const CREDENTIAL_TIMEOUT: Duration = Duration::from_secs(15);
const DATABASE_SNAPSHOT_ATTEMPTS: usize = 3;
const BLANK_DOCUMENT_BODY_BASE64: &str = "PCFET0NUWVBFIGh0bWw+PG1ldGEgY2hhcnNldD11dGYtOD4=";

/// Structured error categories matching ZCode's user-facing Chrome login-state import copy.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChromeImportError {
    #[error("未找到可导入的 Chrome Profile。请先打开 Chrome 并确认已有浏览数据。")]
    ProfileNotFound,
    #[error(
        "发现多个 Chrome Profile，但无法确定最近使用的 Profile。请先打开要导入的 Profile 后重试。"
    )]
    ProfileAmbiguous,
    #[error("已取消导入：你未允许访问 macOS 钥匙串中的 Chrome 安全存储，未导入任何 Chrome 数据。")]
    KeychainAccessDenied,
    #[error("Chrome Profile 正在被占用，无法创建一致的数据快照。请关闭 Chrome 后重试。")]
    ProfileLocked,
    #[error(
        "Chrome Cookie 受系统的应用绑定保护，当前无法安全导入。LocalStorage 中没有可导入的数据。"
    )]
    CookieProtectionUnsupported,
    #[error("未找到配套内置浏览器引擎，无法写入登录状态。请安装包含 CEF 引擎的完整发布包。")]
    SidecarUnavailable,
    #[error("内置浏览器引擎未能完成写入：{0}")]
    SidecarFailed(String),
    #[error("Chrome 浏览器数据导入失败：{0}")]
    Failed(String),
}

/// Discovered local Chrome profile ready for snapshot import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeProfileSource {
    pub user_data_dir: PathBuf,
    pub profile_directory: String,
    pub profile_path: PathBuf,
}

/// Single decrypted Chrome cookie formatted for CDP `Network.setCookies` / `Network.setCookie`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeCookieParam {
    pub name: String,
    pub value: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_site: Option<String>,
    pub expires: f64,
}

/// Result of reading and decrypting Chrome's `Cookies` database snapshot.
#[derive(Debug, Clone, Default)]
pub struct ChromeCookieReadResult {
    pub database_found: bool,
    pub cookies: Vec<ChromeCookieParam>,
    pub skipped: usize,
    pub failed: usize,
    pub protection_unsupported: bool,
}

/// Decrypted LocalStorage key/value pairs for one HTTP(S) origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeLocalStorageRecord {
    pub origin: String,
    pub entries: Vec<(String, String)>,
}

/// Final user-facing summary after importing Chrome login state into Pigcode's built-in browser.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChromeImportReport {
    pub cookies_imported: usize,
    pub cookies_skipped: usize,
    pub cookies_failed: usize,
    pub origins_imported: usize,
    pub entries_imported: usize,
    pub local_storage_partial: bool,
    pub cookie_protection_unsupported: bool,
}

impl ChromeImportReport {
    /// Formats a concise Chinese status message aligned with ZCode's `formatImportSummary`.
    #[must_use]
    pub fn format_zh_summary(&self) -> String {
        if self.cookie_protection_unsupported && self.cookies_imported == 0 {
            if self.entries_imported > 0 {
                return format!(
                    "已导入 {} 个站点的 {} 条 LocalStorage 数据，但 Chrome Cookie 受系统保护未导入。",
                    self.origins_imported, self.entries_imported
                );
            }
            return ChromeImportError::CookieProtectionUnsupported.to_string();
        }
        if self.local_storage_partial && self.origins_imported == 0 {
            return format!(
                "已导入 {} 个 Cookie，但部分 LocalStorage 数据未导入。关闭 Chrome 后重试可提高成功率。",
                self.cookies_imported
            );
        }
        format!(
            "已导入 {} 个 Cookie，以及 {} 个站点的 {} 条 LocalStorage 数据。",
            self.cookies_imported, self.origins_imported, self.entries_imported
        )
    }
}

/// Cookie decryptor strategy selected per host OS.
pub enum CookieDecryptor {
    /// macOS (`v10`, 1003 iterations) or Linux (`v10`, 1 iteration) AES-128-CBC.
    Aes128Cbc(Zeroizing<[u8; 16]>),
    /// Windows DPAPI-unwrapped master key (`v10` / `v11`) AES-256-GCM.
    Aes256Gcm(Zeroizing<[u8; 32]>),
    /// No OS secret available: only plaintext rows can be imported.
    PlaintextOnly,
}

impl CookieDecryptor {
    /// Builds a macOS/Linux PBKDF2-HMAC-SHA1 + AES-128-CBC decryptor.
    #[must_use]
    pub fn from_cbc_secret(secret: &[u8], iterations: u32) -> Self {
        Self::Aes128Cbc(derive_chrome_cbc_key(secret, iterations))
    }

    /// Builds a Windows AES-256-GCM decryptor from an already DPAPI-unwrapped 32-byte key.
    #[must_use]
    pub fn from_windows_master_key(master_key: [u8; 32]) -> Self {
        Self::Aes256Gcm(Zeroizing::new(master_key))
    }

    fn decrypt(&self, encrypted: &[u8], schema_version: i64) -> Result<String, CookieDecryptError> {
        if encrypted.len() < 3 {
            return Err(CookieDecryptError::InvalidPayload);
        }
        let prefix = &encrypted[..3];
        match self {
            Self::Aes128Cbc(key) => {
                if prefix == b"v10" {
                    decrypt_chrome_v10_cbc(encrypted, key, schema_version)
                        .ok_or(CookieDecryptError::InvalidPayload)
                } else if prefix == b"v11" || prefix == b"v20" {
                    Err(CookieDecryptError::ProtectionUnsupported)
                } else {
                    Err(CookieDecryptError::InvalidPayload)
                }
            }
            Self::Aes256Gcm(key) => {
                if prefix == b"v10" || prefix == b"v11" {
                    decrypt_chrome_windows_gcm(encrypted, key, schema_version)
                        .ok_or(CookieDecryptError::InvalidPayload)
                } else if prefix == b"v20" {
                    Err(CookieDecryptError::ProtectionUnsupported)
                } else {
                    Err(CookieDecryptError::InvalidPayload)
                }
            }
            Self::PlaintextOnly => Err(CookieDecryptError::ProtectionUnsupported),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CookieDecryptError {
    ProtectionUnsupported,
    InvalidPayload,
}

/// Derives Chrome's 16-byte AES-128-CBC cookie key via PBKDF2-HMAC-SHA1 (`salt = "saltysalt"`).
#[must_use]
pub fn derive_chrome_cbc_key(secret: &[u8], iterations: u32) -> Zeroizing<[u8; 16]> {
    let mut key = Zeroizing::new([0u8; 16]);
    let iters = std::num::NonZeroU32::new(iterations.max(1)).expect("non-zero iterations");
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        iters,
        b"saltysalt",
        secret,
        &mut *key,
    );
    key
}

/// Decrypts a Chrome `v10` AES-128-CBC cookie blob (IV = 16 × `0x20`, PKCS#7 padding) and strips
/// Chrome schema 24+'s 32-byte leading `SHA-256(host_key)` digest.
#[must_use]
pub fn decrypt_chrome_v10_cbc(
    encrypted: &[u8],
    key: &[u8; 16],
    schema_version: i64,
) -> Option<String> {
    if !encrypted.starts_with(b"v10") {
        return None;
    }
    let ciphertext = &encrypted[3..];
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return None;
    }
    let cipher = Aes128::new_from_slice(key).ok()?;
    let mut plain = Zeroizing::new(Vec::with_capacity(ciphertext.len()));
    let mut prev = [0x20u8; 16];
    for chunk in ciphertext.as_chunks::<16>().0 {
        let mut block = aes::Block::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= *p;
        }
        plain.extend_from_slice(&block);
        prev.copy_from_slice(chunk);
    }
    let pad = *plain.last()? as usize;
    if pad == 0 || pad > 16 || pad > plain.len() {
        return None;
    }
    if !plain[plain.len() - pad..]
        .iter()
        .all(|&b| b as usize == pad)
    {
        return None;
    }
    let unpadded = &plain[..plain.len() - pad];
    let payload = strip_chrome_host_digest(unpadded, schema_version);
    String::from_utf8(payload.to_vec()).ok()
}

/// Decrypts a Chrome Windows `v10`/`v11` AES-256-GCM cookie blob and strips schema 24+'s digest.
#[must_use]
pub fn decrypt_chrome_windows_gcm(
    encrypted: &[u8],
    master_key: &[u8; 32],
    schema_version: i64,
) -> Option<String> {
    if encrypted.len() < 3 + 12 + 16 {
        return None;
    }
    let prefix = &encrypted[..3];
    if prefix != b"v10" && prefix != b"v11" {
        return None;
    }
    let nonce = Nonce::from_slice(&encrypted[3..15]);
    let ciphertext = &encrypted[15..];
    let cipher = Aes256Gcm::new_from_slice(master_key).ok()?;
    let plain = Zeroizing::new(cipher.decrypt(nonce, ciphertext).ok()?);
    let payload = strip_chrome_host_digest(&plain, schema_version);
    String::from_utf8(payload.to_vec()).ok()
}

fn strip_chrome_host_digest(plain: &[u8], schema_version: i64) -> &[u8] {
    if schema_version >= 24 && plain.len() >= 32 {
        &plain[32..]
    } else {
        plain
    }
}

/// Discovers the standard Chrome user data directories for the current operating system.
#[must_use]
pub fn standard_chrome_user_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join("Library/Application Support/Google/Chrome"));
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        dirs.push(local.join(r"Google\Chrome\User Data"));
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        if let Some(env_dir) = std::env::var_os("CHROME_USER_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            dirs.push(env_dir);
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join(".config/google-chrome"));
            dirs.push(home.join(".config/chromium"));
        }
    }
    dirs
}

/// Discovers the active/most-recent local Chrome profile across the standard OS directories.
pub fn discover_chrome_profile() -> Result<ChromeProfileSource, ChromeImportError> {
    discover_chrome_profile_in(&standard_chrome_user_data_dirs())
}

/// Discovers the most-recent importable Chrome profile within an explicit ordered list of
/// `User Data` directories (deterministic and unit-testable).
pub fn discover_chrome_profile_in(
    user_data_dirs: &[PathBuf],
) -> Result<ChromeProfileSource, ChromeImportError> {
    let mut ambiguous = false;
    for user_data_dir in user_data_dirs {
        if !user_data_dir.is_dir() {
            continue;
        }
        let (last_used, candidates) = read_profile_directory_candidates(user_data_dir);
        let importable: Vec<String> = candidates
            .into_iter()
            .filter(|name| has_importable_profile_data(&user_data_dir.join(name)))
            .collect();
        if importable.is_empty() {
            continue;
        }
        if let Some(last) = last_used
            && importable.iter().any(|p| p == &last)
        {
            return Ok(ChromeProfileSource {
                user_data_dir: user_data_dir.clone(),
                profile_path: user_data_dir.join(&last),
                profile_directory: last,
            });
        }
        if importable.iter().any(|p| p == "Default") {
            return Ok(ChromeProfileSource {
                user_data_dir: user_data_dir.clone(),
                profile_path: user_data_dir.join("Default"),
                profile_directory: "Default".to_owned(),
            });
        }
        if importable.len() == 1 {
            let only = importable.into_iter().next().expect("single profile");
            return Ok(ChromeProfileSource {
                user_data_dir: user_data_dir.clone(),
                profile_path: user_data_dir.join(&only),
                profile_directory: only,
            });
        }
        ambiguous = true;
    }
    if ambiguous {
        Err(ChromeImportError::ProfileAmbiguous)
    } else {
        Err(ChromeImportError::ProfileNotFound)
    }
}

fn read_profile_directory_candidates(user_data_dir: &Path) -> (Option<String>, Vec<String>) {
    let mut names = BTreeSet::new();
    let mut last_used = None;
    if let Ok(raw) = std::fs::read_to_string(user_data_dir.join("Local State"))
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(profile) = val.get("profile")
    {
        last_used = profile
            .get("last_used")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(cache) = profile.get("info_cache").and_then(Value::as_object) {
            for key in cache.keys() {
                if !key.trim().is_empty() && !key.contains('/') && !key.contains('\\') {
                    names.insert(key.clone());
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(user_data_dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_dir())
                && let Some(name) = entry.file_name().to_str()
                && is_chrome_profile_dir_name(name)
            {
                names.insert(name.to_owned());
            }
        }
    }
    let existing = names
        .into_iter()
        .filter(|name| user_data_dir.join(name).is_dir())
        .collect();
    (last_used, existing)
}

fn is_chrome_profile_dir_name(name: &str) -> bool {
    if name == "Default" {
        return true;
    }
    name.strip_prefix("Profile ")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn has_importable_profile_data(profile_path: &Path) -> bool {
    profile_path.join("Network").join("Cookies").is_file()
        || profile_path.join("Cookies").is_file()
        || profile_path.join("Local Storage").join("leveldb").is_dir()
}

fn resolve_chrome_cookie_db_path(profile_path: &Path) -> Option<PathBuf> {
    let modern = profile_path.join("Network").join("Cookies");
    if modern.is_file() {
        return Some(modern);
    }
    let legacy = profile_path.join("Cookies");
    if legacy.is_file() {
        return Some(legacy);
    }
    None
}

fn create_private_temp_dir(prefix: &str) -> Result<tempfile::TempDir, ChromeImportError> {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .map_err(|e| ChromeImportError::Failed(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        drop(std::fs::set_permissions(
            dir.path(),
            std::fs::Permissions::from_mode(0o700),
        ));
    }
    Ok(dir)
}

fn snapshot_sqlite_database(
    source_path: &Path,
    snapshot_path: &Path,
) -> Result<(), ChromeImportError> {
    // 1) Try SQLite Online Backup directly from read-only source.
    if let Ok(src) = Connection::open_with_flags(
        source_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        let backup_ok = Connection::open(snapshot_path).and_then(|mut dst| {
            let backup = rusqlite::backup::Backup::new(&src, &mut dst)?;
            backup.run_to_completion(200, Duration::from_millis(5), None)
        });
        if backup_ok.is_ok() {
            return Ok(());
        }
        drop(std::fs::remove_file(snapshot_path));
    }

    // 2) Fallback: copy DB + optional `-wal` into a private staged file and run Online Backup.
    let parent = snapshot_path
        .parent()
        .ok_or_else(|| ChromeImportError::Failed("invalid snapshot path".to_owned()))?;
    let mut last_err: Option<String> = None;
    for attempt in 1..=DATABASE_SNAPSHOT_ATTEMPTS {
        let staged = parent.join(format!("staged-{attempt}.sqlite"));
        let staged_wal = parent.join(format!("staged-{attempt}.sqlite-wal"));
        let staged_shm = parent.join(format!("staged-{attempt}.sqlite-shm"));
        drop(std::fs::remove_file(snapshot_path));
        let copy_res = (|| -> Result<(), String> {
            std::fs::copy(source_path, &staged).map_err(|e| e.to_string())?;
            let src_wal = PathBuf::from(format!("{}-wal", source_path.display()));
            if src_wal.is_file() {
                drop(std::fs::copy(&src_wal, &staged_wal));
            }
            let src = Connection::open_with_flags(
                &staged,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|e| e.to_string())?;
            let mut dst = Connection::open(snapshot_path).map_err(|e| e.to_string())?;
            let backup =
                rusqlite::backup::Backup::new(&src, &mut dst).map_err(|e| e.to_string())?;
            backup
                .run_to_completion(200, Duration::from_millis(5), None)
                .map_err(|e| e.to_string())
        })();
        drop(std::fs::remove_file(&staged));
        drop(std::fs::remove_file(&staged_wal));
        drop(std::fs::remove_file(&staged_shm));
        match copy_res {
            Ok(()) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }
    let _ = last_err;
    Err(ChromeImportError::ProfileLocked)
}

/// Reads and decrypts all unexpired Chrome cookies from `profile_path` using `decryptor`.
pub fn read_chrome_cookies_from_profile(
    profile_path: &Path,
    decryptor: &CookieDecryptor,
    now_unix_secs: i64,
) -> Result<ChromeCookieReadResult, ChromeImportError> {
    let Some(db_path) = resolve_chrome_cookie_db_path(profile_path) else {
        return Ok(ChromeCookieReadResult::default());
    };
    let tmp = create_private_temp_dir("pigcode-chrome-cookies-")?;
    let snapshot_path = tmp.path().join("cookies.sqlite");
    snapshot_sqlite_database(&db_path, &snapshot_path)?;

    let conn = Connection::open_with_flags(
        &snapshot_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| ChromeImportError::Failed(e.to_string()))?;

    let schema_version: i64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
            let val: String = row.get(0)?;
            Ok(val.parse::<i64>().unwrap_or(0))
        })
        .unwrap_or(0);

    let mut stmt = conn
        .prepare(
            "SELECT host_key, name, path, expires_utc, is_secure, is_httponly, samesite, value, encrypted_value FROM cookies",
        )
        .map_err(|e| ChromeImportError::Failed(e.to_string()))?;

    let mut out = ChromeCookieReadResult {
        database_found: true,
        ..Default::default()
    };

    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Vec<u8>>(8)?,
            ))
        })
        .map_err(|e| ChromeImportError::Failed(e.to_string()))?;

    for row in rows {
        let Ok((
            host_key,
            name,
            path,
            expires_utc,
            is_secure,
            is_httponly,
            samesite,
            plain_val,
            encrypted_val,
        )) = row
        else {
            out.failed += 1;
            continue;
        };

        let host_trimmed = host_key.trim();
        let host_clean = host_trimmed.trim_start_matches('.');
        if name.is_empty() || host_clean.is_empty() {
            out.skipped += 1;
            continue;
        }

        let expires = chrome_time_to_unix_secs(expires_utc, now_unix_secs);
        if expires <= now_unix_secs as f64 {
            out.skipped += 1;
            continue;
        }

        let value = if !plain_val.is_empty() || encrypted_val.is_empty() {
            plain_val
        } else {
            match decryptor.decrypt(&encrypted_val, schema_version) {
                Ok(decrypted) => decrypted,
                Err(CookieDecryptError::ProtectionUnsupported) => {
                    out.protection_unsupported = true;
                    out.skipped += 1;
                    continue;
                }
                Err(CookieDecryptError::InvalidPayload) => {
                    out.failed += 1;
                    continue;
                }
            }
        };

        let secure = is_secure != 0;
        let normalized_path = if path.is_empty() {
            "/".to_owned()
        } else {
            path
        };
        let url = format!(
            "{}://{}{}",
            if secure { "https" } else { "http" },
            host_clean,
            normalized_path
        );
        let domain = host_trimmed
            .starts_with('.')
            .then(|| host_trimmed.to_owned());
        let same_site = match samesite {
            0 => Some("None".to_owned()),
            1 => Some("Lax".to_owned()),
            2 => Some("Strict".to_owned()),
            _ => None,
        };

        out.cookies.push(ChromeCookieParam {
            name,
            value,
            url,
            domain,
            path: normalized_path,
            secure,
            http_only: is_httponly != 0,
            same_site,
            expires,
        });
    }

    Ok(out)
}

fn chrome_time_to_unix_secs(expires_utc: i64, now_unix_secs: i64) -> f64 {
    if expires_utc <= 0 {
        (now_unix_secs + IMPORTED_SESSION_COOKIE_MAX_AGE_SECS) as f64
    } else {
        let unix = (expires_utc / 1_000_000) - CHROME_EPOCH_OFFSET_SECS;
        unix as f64
    }
}

/// Scans `<profile_path>/Local Storage/leveldb` files for `META:<origin>` markers and returns a
/// deduplicated, sorted list of valid `http://` / `https://` origins (capped at 1000).
#[must_use]
pub fn discover_chrome_local_storage_origins(profile_path: &Path) -> Vec<String> {
    let leveldb = profile_path.join("Local Storage").join("leveldb");
    let Ok(entries) = std::fs::read_dir(&leveldb) else {
        return Vec::new();
    };
    let mut origins = BTreeSet::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        extract_meta_origins_from_bytes(&bytes, &mut origins);
    }
    origins
        .into_iter()
        .take(MAX_LOCAL_STORAGE_ORIGINS)
        .collect()
}

fn extract_meta_origins_from_bytes(bytes: &[u8], out: &mut BTreeSet<String>) {
    const NEEDLE: &[u8] = b"META:http";
    let mut offset = 0usize;
    while let Some(pos) = find_subslice(&bytes[offset..], NEEDLE) {
        let start = offset + pos + 5; // skip `META:`
        let mut end = start;
        while end < bytes.len() && is_origin_byte(bytes[end]) {
            end += 1;
        }
        if let Ok(candidate) = std::str::from_utf8(&bytes[start..end])
            && let Ok(parsed) = url::Url::parse(candidate)
            && matches!(parsed.scheme(), "http" | "https")
        {
            let origin = parsed.origin().ascii_serialization();
            if origin == candidate {
                out.insert(origin);
            }
        }
        offset = start.saturating_add(4);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_origin_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b':' | b'/' | b'.' | b'-' | b'[' | b']')
}

/// Runs a short OS credential command with an explicit wall-clock timeout so a stalled Keychain
/// prompt can never block the import thread indefinitely.
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn run_command_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::Output, (Option<i32>, String)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| (None, e.to_string()))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return child.wait_with_output().map_err(|e| (None, e.to_string()));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    drop(child.kill());
                    drop(child.wait());
                    return Err((Some(128), "credential prompt timed out".to_owned()));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => {
                drop(child.kill());
                drop(child.wait());
                return Err((None, e.to_string()));
            }
        }
    }
}

/// Builds the platform-specific Chrome cookie decryptor.
///
/// On macOS this reads the `Chrome Safe Storage` Keychain secret (triggering macOS's standard
/// Keychain consent dialog if not yet permitted, and returning `KeychainAccessDenied` on denial).
pub fn create_platform_cookie_decryptor(
    profile_source: &ChromeProfileSource,
) -> Result<CookieDecryptor, ChromeImportError> {
    #[cfg(target_os = "macos")]
    {
        let _ = profile_source;
        let output = run_command_with_timeout(
            "security",
            &["find-generic-password", "-w", "-s", "Chrome Safe Storage"],
            CREDENTIAL_TIMEOUT,
        )
        .map_err(|(code, msg)| {
            if matches!(code, Some(36 | 51 | 128)) {
                ChromeImportError::KeychainAccessDenied
            } else {
                ChromeImportError::Failed(msg)
            }
        })?;
        if !output.status.success() {
            let code = output.status.code();
            if matches!(code, Some(36 | 51 | 128)) {
                return Err(ChromeImportError::KeychainAccessDenied);
            }
            return Err(ChromeImportError::Failed(format!(
                "keychain lookup failed with status {code:?}"
            )));
        }
        let secret_str = Zeroizing::new(
            String::from_utf8(output.stdout)
                .map_err(|_| ChromeImportError::Failed("invalid keychain UTF-8".to_owned()))?
                .trim()
                .to_owned(),
        );
        if secret_str.is_empty() {
            return Err(ChromeImportError::KeychainAccessDenied);
        }
        Ok(CookieDecryptor::from_cbc_secret(
            secret_str.as_bytes(),
            1003,
        ))
    }

    #[cfg(target_os = "windows")]
    {
        let local_state_path = profile_source.user_data_dir.join("Local State");
        let raw = std::fs::read_to_string(&local_state_path)
            .map_err(|e| ChromeImportError::Failed(e.to_string()))?;
        let val: Value =
            serde_json::from_str(&raw).map_err(|e| ChromeImportError::Failed(e.to_string()))?;
        let Some(enc_b64) = val
            .get("os_crypt")
            .and_then(|o| o.get("encrypted_key"))
            .and_then(Value::as_str)
        else {
            return Ok(CookieDecryptor::PlaintextOnly);
        };
        let script = format!(
            "Add-Type -AssemblyName System.Security; \
             $data=[Convert]::FromBase64String('{enc_b64}'); \
             if ([Text.Encoding]::ASCII.GetString($data,0,5) -eq 'DPAPI') {{ $data=$data[5..($data.Length-1)] }}; \
             $plain=[Security.Cryptography.ProtectedData]::Unprotect($data,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser); \
             [Convert]::ToBase64String($plain)"
        );
        let output = run_command_with_timeout(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
            CREDENTIAL_TIMEOUT,
        )
        .map_err(|(_, msg)| ChromeImportError::Failed(msg))?;
        if !output.status.success() {
            return Ok(CookieDecryptor::PlaintextOnly);
        }
        let decoded = Zeroizing::new(
            BASE64_STANDARD
                .decode(String::from_utf8_lossy(&output.stdout).trim())
                .map_err(|e| ChromeImportError::Failed(e.to_string()))?,
        );
        let key: [u8; 32] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| ChromeImportError::Failed("unexpected DPAPI key length".to_owned()))?;
        Ok(CookieDecryptor::from_windows_master_key(key))
    }

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let _ = profile_source;
        Ok(CookieDecryptor::from_cbc_secret(b"peanuts", 1))
    }
}

fn copy_leveldb_snapshot(src_dir: &Path, dst_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst_dir)?;
    for entry in std::fs::read_dir(src_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == "LOCK" {
            continue;
        }
        let src = entry.path();
        let dst = dst_dir.join(&name);
        if entry.file_type()?.is_dir() {
            copy_leveldb_snapshot(&src, &dst)?;
        } else if entry.file_type()?.is_file() {
            drop(std::fs::copy(&src, &dst));
        }
    }
    Ok(())
}

/// Navigates `tab_id` to synthetic blank HTML at `origin/` using CDP `Fetch.requestPaused`
/// (zero real network requests) so `localStorage` for that exact origin can be read or written.
async fn navigate_to_synthetic_origin(
    client: &SidecarClient,
    cdp: &std::sync::Arc<crate::cdp::CdpSession>,
    events: &mut tokio::sync::broadcast::Receiver<BrowserEvent>,
    tab_id: &str,
    origin: &str,
) -> Result<(), String> {
    let target_url = format!("{origin}/");
    let cdp_nav = cdp.call("Page.navigate", json!({ "url": target_url }));
    tokio::pin!(cdp_nav);
    let mut nav_done = false;
    let mut loaded = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut handled_reqs = HashSet::new();

    while !(nav_done && loaded) {
        tokio::select! {
            res = &mut cdp_nav, if !nav_done => {
                res.map_err(|e| e.to_string())?;
                nav_done = true;
            }
            evt = events.recv() => {
                match evt {
                    Ok(BrowserEvent::CdpEvent { tab_id: tid, method, params }) if tid == tab_id => {
                        if method == "Fetch.requestPaused"
                            && let Some(req_id) = params.get("requestId").and_then(Value::as_str)
                            && handled_reqs.insert(req_id.to_owned())
                        {
                            let is_doc = params
                                .get("resourceType")
                                .and_then(Value::as_str)
                                .is_some_and(|rt| rt == "Document");
                            let cdp_clone = std::sync::Arc::clone(cdp);
                            let req_id_owned = req_id.to_owned();
                            tokio::spawn(async move {
                                if is_doc {
                                    drop(cdp_clone.call(
                                        "Fetch.fulfillRequest",
                                        json!({
                                            "requestId": req_id_owned,
                                            "responseCode": 200,
                                            "responseHeaders": [
                                                { "name": "Content-Type", "value": "text/html; charset=utf-8" },
                                                { "name": "Cache-Control", "value": "no-store" }
                                            ],
                                            "body": BLANK_DOCUMENT_BODY_BASE64,
                                        }),
                                    ).await);
                                } else {
                                    drop(cdp_clone.call(
                                        "Fetch.failRequest",
                                        json!({
                                            "requestId": req_id_owned,
                                            "errorReason": "Aborted",
                                        }),
                                    ).await);
                                }
                            });
                        } else if method == "Page.loadEventFired" {
                            loaded = true;
                        }
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return Err("sidecar event stream closed".to_owned()),
                }
            }
            () = tokio::time::sleep_until(deadline) => {
                return Err("synthetic origin navigation timed out".to_owned());
            }
        }
    }

    let _ = client;
    let check = cdp
        .call(
            "Runtime.evaluate",
            json!({ "expression": "location.origin", "returnByValue": true }),
        )
        .await
        .map_err(|e| e.to_string())?;
    let actual_origin = check
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if actual_origin != origin {
        return Err("local_storage_origin_mismatch".to_owned());
    }
    Ok(())
}

async fn create_hidden_import_tab(
    client: &SidecarClient,
    tab_id: &str,
) -> Result<std::sync::Arc<crate::cdp::CdpSession>, String> {
    let mut events = client.subscribe_events();
    client
        .send_command(BrowserCommand::CreateTab {
            owner_thread: None,
            tab_id: tab_id.to_owned(),
            url: "about:blank".to_owned(),
            profile: BrowserProfileKind::UserShared,
            width: 800,
            height: 600,
            scale_factor: 1.0,
            visible: false,
            preserve_if_exists: false,
            remote_proxy: None,
        })
        .await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await {
                Ok(BrowserEvent::NavigationStateChanged { tab_id: ready, .. })
                    if ready == tab_id =>
                {
                    return Ok(());
                }
                Ok(BrowserEvent::Error {
                    tab_id: Some(failed),
                    message,
                }) if failed == tab_id => return Err(message),
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(err) => return Err(err.to_string()),
            }
        }
    })
    .await
    .map_err(|_| "hidden import tab creation timed out".to_owned())??;

    Ok(client.cdp_session(tab_id))
}

async fn read_chrome_local_storage_via_temp_cef(
    cef_exe: &Path,
    profile_path: &Path,
    origins: &[String],
) -> (Vec<ChromeLocalStorageRecord>, bool) {
    if origins.is_empty() {
        return (Vec::new(), false);
    }
    let src_leveldb = profile_path.join("Local Storage").join("leveldb");
    if !src_leveldb.is_dir() {
        return (Vec::new(), false);
    }
    let Ok(tmp) = create_private_temp_dir("pigcode-chrome-ls-") else {
        return (Vec::new(), true);
    };
    let temp_cache = tmp.path().join("cache");
    let dst_leveldb = temp_cache
        .join("default")
        .join("Local Storage")
        .join("leveldb");
    if copy_leveldb_snapshot(&src_leveldb, &dst_leveldb).is_err() {
        return (Vec::new(), true);
    }
    let temp_socket = default_sidecar_socket_path(tmp.path());
    let mut cmd = Command::new(cef_exe);
    cmd.arg("--socket")
        .arg(&temp_socket)
        .arg("--root-cache-path")
        .arg(&temp_cache)
        .arg("--headless")
        .env("PIGCODE_CEF_MOCK_KEYCHAIN", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return (Vec::new(), true);
    };

    let result = async {
        let client = SidecarClient::connect_starting(&temp_socket, &mut child).await?;
        client.require_real_engine().await?;
        let tab_id = format!("pigcode-ls-read-{}", uuid::Uuid::new_v4().simple());
        let cdp = create_hidden_import_tab(&client, &tab_id).await?;
        let mut events = client.subscribe_events();
        drop(cdp.call("Page.enable", json!({})).await);
        drop(cdp.call("Runtime.enable", json!({})).await);
        drop(
            cdp.call(
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "http*", "requestStage": "Request" }] }),
            )
            .await,
        );

        let mut records = Vec::new();
        let mut partial = false;
        let mut total_bytes = 0usize;
        for origin in origins.iter().take(MAX_LOCAL_STORAGE_ORIGINS) {
            if navigate_to_synthetic_origin(&client, &cdp, &mut events, &tab_id, origin)
                .await
                .is_err()
            {
                partial = true;
                continue;
            }
            let Ok(eval) = cdp
                .call(
                    "Runtime.evaluate",
                    json!({
                        "expression": "JSON.stringify(Object.entries(localStorage))",
                        "returnByValue": true
                    }),
                )
                .await
            else {
                partial = true;
                continue;
            };
            let Some(json_str) = eval
                .get("result")
                .and_then(|r| r.get("value"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let Ok(entries) = serde_json::from_str::<Vec<(String, String)>>(json_str) else {
                continue;
            };
            if entries.is_empty() {
                continue;
            }
            let bytes: usize = entries.iter().map(|(k, v)| k.len() + v.len()).sum();
            if total_bytes.saturating_add(bytes) > MAX_LOCAL_STORAGE_BYTES {
                continue;
            }
            total_bytes += bytes;
            records.push(ChromeLocalStorageRecord {
                origin: origin.clone(),
                entries,
            });
        }

        drop(
            client
                .send_command(BrowserCommand::CloseTab {
                    tab_id: tab_id.clone(),
                })
                .await,
        );
        drop(client.send_command(BrowserCommand::Shutdown).await);
        client.detach_cdp_session(&tab_id);
        Ok::<_, String>((records, partial))
    }
    .await;

    drop(child.kill());
    drop(child.wait());
    result.unwrap_or_else(|_| (Vec::new(), true))
}

/// Full end-to-end Chrome login state import into Pigcode's built-in persistent CEF browser
/// (`BrowserProfileKind::UserShared` under `<profile_dir>/browser-cache/default`).
pub async fn import_chrome_login_state(
    profile_dir: &Path,
    ignore_certificate_errors: bool,
) -> Result<ChromeImportReport, ChromeImportError> {
    let source = discover_chrome_profile()?;
    let now_unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    // Step 1: Decrypt Chrome Cookies first (if user denies Keychain, abort cleanly before LS!).
    let cookie_result = if resolve_chrome_cookie_db_path(&source.profile_path).is_some() {
        let decryptor = create_platform_cookie_decryptor(&source)?;
        read_chrome_cookies_from_profile(&source.profile_path, &decryptor, now_unix_secs)?
    } else {
        ChromeCookieReadResult::default()
    };

    // Step 2: Discover & read Chrome LocalStorage via isolated temp CEF snapshot.
    let cef_exe = discover_cef_sidecar_executable().ok_or(ChromeImportError::SidecarUnavailable)?;
    let ls_origins = discover_chrome_local_storage_origins(&source.profile_path);
    let (ls_records, ls_partial) =
        read_chrome_local_storage_via_temp_cef(&cef_exe, &source.profile_path, &ls_origins).await;

    if cookie_result.cookies.is_empty() && ls_records.is_empty() {
        if cookie_result.protection_unsupported {
            return Err(ChromeImportError::CookieProtectionUnsupported);
        }
        return Ok(ChromeImportReport {
            cookies_skipped: cookie_result.skipped,
            cookies_failed: cookie_result.failed,
            local_storage_partial: ls_partial,
            cookie_protection_unsupported: cookie_result.protection_unsupported,
            ..Default::default()
        });
    }

    // Step 3: Connect to (or launch) Pigcode's persistent built-in CEF browser sidecar.
    let socket_path = default_sidecar_socket_path(profile_dir);
    let root_cache_path = profile_dir.join("browser-cache");
    let mut owned_child: Option<std::process::Child> = None;
    let client = match SidecarClient::connect(socket_path.clone()).await {
        Ok(c) => c,
        Err(_) => {
            let mut child = spawn_cef_sidecar_with_options(
                &cef_exe,
                &socket_path,
                &root_cache_path,
                true,
                ignore_certificate_errors,
            )
            .map_err(|e| ChromeImportError::SidecarFailed(e.to_string()))?;
            match SidecarClient::connect_starting(&socket_path, &mut child).await {
                Ok(c) => {
                    owned_child = Some(child);
                    c
                }
                Err(msg) => {
                    drop(child.kill());
                    drop(child.wait());
                    return Err(ChromeImportError::SidecarFailed(msg));
                }
            }
        }
    };
    if let Err(msg) = client.require_real_engine().await {
        if let Some(mut child) = owned_child.take() {
            drop(child.kill());
            drop(child.wait());
        }
        return Err(ChromeImportError::SidecarFailed(msg));
    }

    let tab_id = format!("pigcode-chrome-import-{}", uuid::Uuid::new_v4().simple());
    let cdp = match create_hidden_import_tab(&client, &tab_id).await {
        Ok(c) => c,
        Err(msg) => {
            if let Some(mut child) = owned_child.take() {
                drop(child.kill());
                drop(child.wait());
            }
            return Err(ChromeImportError::SidecarFailed(msg));
        }
    };

    let mut report = ChromeImportReport {
        cookies_skipped: cookie_result.skipped,
        cookies_failed: cookie_result.failed,
        local_storage_partial: ls_partial,
        cookie_protection_unsupported: cookie_result.protection_unsupported,
        ..Default::default()
    };

    // Step 4: Inject Cookies via CDP `Network.setCookies` in batches (fallback per-cookie).
    for chunk in cookie_result.cookies.chunks(COOKIE_BATCH_SIZE) {
        let batch_res = cdp
            .call("Network.setCookies", json!({ "cookies": chunk }))
            .await;
        if batch_res.is_ok() {
            report.cookies_imported += chunk.len();
        } else {
            for cookie in chunk {
                match cdp
                    .call(
                        "Network.setCookie",
                        serde_json::to_value(cookie).unwrap_or_default(),
                    )
                    .await
                {
                    Ok(val) if val.get("success").and_then(Value::as_bool) != Some(false) => {
                        report.cookies_imported += 1;
                    }
                    _ => {
                        report.cookies_failed += 1;
                    }
                }
            }
        }
    }

    // Step 5: Inject LocalStorage entries per origin via synthetic Fetch document (zero network!).
    if !ls_records.is_empty() {
        let mut events = client.subscribe_events();
        drop(cdp.call("Page.enable", json!({})).await);
        drop(cdp.call("Runtime.enable", json!({})).await);
        drop(
            cdp.call(
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "http*", "requestStage": "Request" }] }),
            )
            .await,
        );
        for record in &ls_records {
            if navigate_to_synthetic_origin(&client, &cdp, &mut events, &tab_id, &record.origin)
                .await
                .is_err()
            {
                report.local_storage_partial = true;
                continue;
            }
            let Ok(payload_json) = serde_json::to_string(&record.entries) else {
                continue;
            };
            let expr = format!(
                "(() => {{ const items = {payload_json}; let n = 0; for (const [k, v] of items) {{ try {{ localStorage.setItem(k, v); n++; }} catch (_) {{}} }} return n; }})()"
            );
            match cdp
                .call(
                    "Runtime.evaluate",
                    json!({ "expression": expr, "returnByValue": true }),
                )
                .await
            {
                Ok(val) => {
                    let count = val
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if count > 0 {
                        report.origins_imported += 1;
                        report.entries_imported += count;
                    }
                }
                Err(_) => {
                    report.local_storage_partial = true;
                }
            }
        }
    }

    drop(
        client
            .send_command(BrowserCommand::CloseTab {
                tab_id: tab_id.clone(),
            })
            .await,
    );
    client.detach_cdp_session(&tab_id);
    if let Some(mut child) = owned_child.take() {
        // Give Chromium a brief moment to flush cookies/LevelDB to disk cleanly before shutting down
        // the temporary sidecar we launched specifically for this import.
        tokio::time::sleep(Duration::from_millis(250)).await;
        drop(client.send_command(BrowserCommand::Shutdown).await);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        drop(child.kill());
        drop(child.wait());
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt as _;

    fn encrypt_v10_cbc_for_test(plain: &[u8], key: &[u8; 16]) -> Vec<u8> {
        let cipher = Aes128::new_from_slice(key).expect("aes key");
        let pad_len = 16 - (plain.len() % 16);
        let mut padded = plain.to_vec();
        padded.extend(std::iter::repeat_n(pad_len as u8, pad_len));
        let mut out = b"v10".to_vec();
        let mut prev = [0x20u8; 16];
        for chunk in padded.as_chunks::<16>().0 {
            let mut block = aes::Block::clone_from_slice(chunk);
            for (b, p) in block.iter_mut().zip(prev.iter()) {
                *b ^= *p;
            }
            cipher.encrypt_block(&mut block);
            out.extend_from_slice(&block);
            prev.copy_from_slice(&block);
        }
        out
    }

    #[test]
    fn decrypts_v10_cbc_and_strips_schema_24_host_digest() {
        let key = derive_chrome_cbc_key(b"test-chrome-secret", 1003);
        let mut with_digest = vec![0xABu8; 32];
        with_digest.extend_from_slice(b"session_token=abc123");
        let blob = encrypt_v10_cbc_for_test(&with_digest, &key);

        assert_eq!(
            decrypt_chrome_v10_cbc(&blob, &key, 24).as_deref(),
            Some("session_token=abc123")
        );
        // Schema < 24 does not strip leading 32 bytes.
        let legacy_blob = encrypt_v10_cbc_for_test(b"legacy_val", &key);
        assert_eq!(
            decrypt_chrome_v10_cbc(&legacy_blob, &key, 20).as_deref(),
            Some("legacy_val")
        );
    }

    #[test]
    fn discovers_last_used_profile_and_detects_ambiguity() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user_data = tmp.path().join("Chrome");
        std::fs::create_dir_all(user_data.join("Profile 1/Network")).unwrap();
        std::fs::create_dir_all(user_data.join("Profile 2/Network")).unwrap();
        std::fs::write(user_data.join("Profile 1/Network/Cookies"), b"").unwrap();
        std::fs::write(user_data.join("Profile 2/Network/Cookies"), b"").unwrap();

        // Without Local State or Default -> ambiguous.
        assert_eq!(
            discover_chrome_profile_in(std::slice::from_ref(&user_data)),
            Err(ChromeImportError::ProfileAmbiguous)
        );

        // With Local State last_used = "Profile 2" -> selects Profile 2.
        std::fs::write(
            user_data.join("Local State"),
            r#"{"profile":{"last_used":"Profile 2","info_cache":{"Profile 1":{},"Profile 2":{}}}}"#,
        )
        .unwrap();
        let found = discover_chrome_profile_in(std::slice::from_ref(&user_data)).unwrap();
        assert_eq!(found.profile_directory, "Profile 2");
    }

    #[test]
    fn reads_and_decrypts_synthetic_chrome_cookie_database() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let profile = tmp.path().join("Default");
        let net_dir = profile.join("Network");
        std::fs::create_dir_all(&net_dir).unwrap();
        let db_path = net_dir.join("Cookies");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
             INSERT INTO meta (key, value) VALUES ('version', '24');
             CREATE TABLE cookies (
                 host_key TEXT NOT NULL,
                 name TEXT NOT NULL,
                 path TEXT NOT NULL,
                 expires_utc INTEGER NOT NULL,
                 is_secure INTEGER NOT NULL,
                 is_httponly INTEGER NOT NULL,
                 samesite INTEGER NOT NULL,
                 value TEXT NOT NULL,
                 encrypted_value BLOB NOT NULL
             );",
        )
        .unwrap();

        let decryptor = CookieDecryptor::from_cbc_secret(b"my-keychain-secret", 1003);
        let key = derive_chrome_cbc_key(b"my-keychain-secret", 1003);
        let mut payload = vec![0x42u8; 32];
        payload.extend_from_slice(b"gho_secret_cookie");
        let enc = encrypt_v10_cbc_for_test(&payload, &key);

        let now = 1_750_000_000i64;
        let future_chrome_us = (now + 86_400 + CHROME_EPOCH_OFFSET_SECS) * 1_000_000;
        let past_chrome_us = (now - 3_600 + CHROME_EPOCH_OFFSET_SECS) * 1_000_000;

        // Valid encrypted persistent cookie
        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                ".github.com",
                "user_session",
                "/",
                future_chrome_us,
                1i64,
                1i64,
                1i64,
                "",
                enc
            ],
        )
        .unwrap();
        // Valid session cookie (expires_utc = 0)
        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                "example.com",
                "sid",
                "/app",
                0i64,
                0i64,
                0i64,
                2i64,
                "plain_session",
                Vec::<u8>::new()
            ],
        )
        .unwrap();
        // Expired cookie (must be skipped)
        conn.execute(
            "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                "expired.example.com",
                "old",
                "/",
                past_chrome_us,
                1i64,
                0i64,
                0i64,
                "gone",
                Vec::<u8>::new()
            ],
        )
        .unwrap();
        drop(conn);

        let res = read_chrome_cookies_from_profile(&profile, &decryptor, now).unwrap();
        assert!(res.database_found);
        assert_eq!(res.cookies.len(), 2);
        assert_eq!(res.skipped, 1);
        assert_eq!(res.failed, 0);

        let gh = res
            .cookies
            .iter()
            .find(|c| c.name == "user_session")
            .expect("github cookie");
        assert_eq!(gh.value, "gho_secret_cookie");
        assert_eq!(gh.url, "https://github.com/");
        assert_eq!(gh.domain.as_deref(), Some(".github.com"));
        assert!(gh.secure);
        assert!(gh.http_only);
        assert_eq!(gh.same_site.as_deref(), Some("Lax"));

        let ex = res.cookies.iter().find(|c| c.name == "sid").expect("sid");
        assert_eq!(ex.url, "http://example.com/app");
        assert_eq!(ex.domain, None);
        assert_eq!(ex.same_site.as_deref(), Some("Strict"));
        assert_eq!(
            ex.expires,
            (now + IMPORTED_SESSION_COOKIE_MAX_AGE_SECS) as f64
        );
    }

    #[test]
    fn discovers_local_storage_origins_from_leveldb_bytes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ldb = tmp.path().join("Local Storage/leveldb");
        std::fs::create_dir_all(&ldb).unwrap();
        std::fs::write(
            ldb.join("000001.ldb"),
            b"\x00META:https://github.com\x00junkMETA:http://localhost:3000\x01META:chrome://settings\x00META:https://github.com\x00",
        )
        .unwrap();
        let origins = discover_chrome_local_storage_origins(tmp.path());
        assert_eq!(
            origins,
            vec![
                "http://localhost:3000".to_owned(),
                "https://github.com".to_owned()
            ]
        );
    }
}
