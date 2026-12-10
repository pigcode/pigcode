//! Host configuration, platform `profileDir` resolution, `host.sock` short-path fallback,
//! and process-env-safe `PATH` augmentation.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use pigcode_protocol::HostId;
use pigcode_protocol::admin::UNIX_SOCK_MAX_PATH_BYTES;
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

/// Environment variable that overrides the default platform `profileDir`.
pub const ENV_PROFILE_DIR: &str = "PIGCODE_PROFILE_DIR";

/// Environment variable that overrides the SQLite database path (`<profileDir>/pigcode.db`).
pub const ENV_DB_PATH: &str = "PIGCODE_DB_PATH";

/// Default LAN WebSocket listening port.
pub const DEFAULT_LAN_PORT: u16 = 39_871;

/// Default runtime identifier for the headless host process.
pub const DEFAULT_RUNTIME: &str = "headless";

/// Canonical filename for the SQLite database inside `profileDir`.
pub const HOST_DB_FILE_NAME: &str = "pigcode.db";

/// Canonical filename for atomic host settings inside `profileDir`.
pub const HOST_SETTINGS_FILE_NAME: &str = "settings.json";

/// Canonical filename for the local credential master key inside `profileDir`.
pub const HOST_CREDENTIAL_KEY_FILE_NAME: &str = "credential.key";

/// Canonical filename for the cross-runtime single-instance lock inside `profileDir`.
pub const HOST_LOCK_FILE_NAME: &str = "host.lock";

/// Canonical filename for the local Unix admin socket inside `profileDir`.
pub const HOST_SOCKET_FILE_NAME: &str = "host.sock";

/// Canonical filename for the tracked live Agent process snapshot inside `profileDir`.
pub const AGENT_PROCESSES_FILE_NAME: &str = "agent-processes.json";

/// Directory permissions enforced on POSIX profile and socket fallback directories.
#[cfg(unix)]
pub const PRIVATE_DIR_MODE: u32 = 0o700;

/// File permissions enforced on POSIX private host files (`settings.json`, `credential.key`,
/// `host.lock`, `agents/.secrets/<uuid>`).
#[cfg(unix)]
pub const PRIVATE_FILE_MODE: u32 = 0o600;

/// Target platform classification used for deterministic `profileDir` resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    MacOs,
    Linux,
    Windows,
}

impl TargetPlatform {
    /// Returns the platform of the current compilation target.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// Resolved local admin control channel endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminSocketEndpoint {
    /// POSIX Unix domain socket path, with whether short-path fallback was triggered.
    Unix { path: PathBuf, used_fallback: bool },
    /// Windows Named Pipe name (`\\.\pipe\pigcode-host-<sha256[:16]>`).
    WindowsNamedPipe(String),
}

impl AdminSocketEndpoint {
    /// Converts the endpoint into the UTF-8 `socketPath` string stored in `host.lock`.
    pub fn to_lock_socket_path(&self) -> Result<String, ConfigError> {
        match self {
            Self::Unix { path, .. } => path
                .to_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| ConfigError::NonUtf8SocketPath { path: path.clone() }),
            Self::WindowsNamedPipe(pipe) => Ok(pipe.clone()),
        }
    }
}

/// Resolution result for a POSIX Unix domain socket path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnixSocketResolution {
    pub path: PathBuf,
    pub used_fallback: bool,
}

/// Errors produced while resolving or preparing host configuration paths.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("profile directory path must not be empty")]
    EmptyProfileDir,
    #[error("unable to resolve default profile directory on {platform:?}: missing `{env_var}`")]
    MissingBaseDir {
        platform: TargetPlatform,
        env_var: &'static str,
    },
    #[error("profile path `{path}` exists but is not a directory")]
    ProfilePathNotDirectory { path: PathBuf },
    #[error("resolved Unix socket path `{path}` is {len} bytes, exceeding limit {max}")]
    SocketPathTooLong {
        path: PathBuf,
        len: usize,
        max: usize,
    },
    #[error("resolved Unix socket path `{path}` is not valid UTF-8")]
    NonUtf8SocketPath { path: PathBuf },
    #[error("insecure Unix socket directory `{path}`: {reason}")]
    InsecureSocketDir { path: PathBuf, reason: String },
    #[error("filesystem error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Runtime configuration for a Pigcode host instance.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub host_id: HostId,
    pub display_name: String,
    pub profile_dir: PathBuf,
    pub db_path: Option<PathBuf>,
    pub runtime: String,
    pub shell_path: Option<OsString>,
    pub lan_port: Option<u16>,
}

impl HostConfig {
    /// Returns a compatible default local configuration.
    ///
    /// Preserves the M0/Wave-1 default `host_id` (`"local"`) and `display_name`
    /// (`"Local Host"`) while resolving the platform `profileDir` when available.
    #[must_use]
    pub fn local_default() -> Self {
        let profile_dir = resolve_profile_dir(None).unwrap_or_else(|_| PathBuf::from(".pigcode"));
        let db_path = env_non_empty(ENV_DB_PATH).map(PathBuf::from);
        Self {
            host_id: HostId("local".into()),
            display_name: "Local Host".into(),
            profile_dir,
            db_path,
            runtime: DEFAULT_RUNTIME.into(),
            shell_path: None,
            lan_port: Some(DEFAULT_LAN_PORT),
        }
    }

    /// Resolves host configuration from CLI override and current process environment.
    pub fn resolve(cli_profile_dir: Option<&Path>) -> Result<Self, ConfigError> {
        Self::resolve_with_env(cli_profile_dir, TargetPlatform::current(), |key| {
            std::env::var(key).ok()
        })
    }

    /// Resolves host configuration using an injected platform and environment lookup
    /// (never mutating global process environment variables).
    pub fn resolve_with_env<F>(
        cli_profile_dir: Option<&Path>,
        platform: TargetPlatform,
        env_get: F,
    ) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let profile_dir = resolve_profile_dir_with(cli_profile_dir, platform, &env_get)?;
        let db_path = env_get(ENV_DB_PATH)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Ok(Self {
            host_id: HostId("local".into()),
            display_name: "Local Host".into(),
            profile_dir,
            db_path,
            runtime: DEFAULT_RUNTIME.into(),
            shell_path: None,
            lan_port: Some(DEFAULT_LAN_PORT),
        })
    }

    /// Returns `true` when this host is running inside the local Desktop app runtime rather
    /// than a headless/remote daemon.
    #[must_use]
    pub fn is_desktop_runtime(&self) -> bool {
        self.runtime.eq_ignore_ascii_case("desktop")
            || self.runtime.to_ascii_lowercase().starts_with("desktop-")
    }

    /// Ensures `profile_dir` exists on disk with `0o700` permissions on POSIX.
    pub fn ensure_profile_dir(&self) -> Result<(), ConfigError> {
        ensure_profile_dir(&self.profile_dir)
    }

    /// Returns the effective SQLite database path (`PIGCODE_DB_PATH` override or `<profileDir>/pigcode.db`).
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.db_path
            .clone()
            .unwrap_or_else(|| self.profile_dir.join(HOST_DB_FILE_NAME))
    }

    /// Returns `<profileDir>/settings.json`.
    #[must_use]
    pub fn settings_path(&self) -> PathBuf {
        self.profile_dir.join(HOST_SETTINGS_FILE_NAME)
    }

    /// Returns `<profileDir>/credential.key`.
    #[must_use]
    pub fn credential_key_path(&self) -> PathBuf {
        self.profile_dir.join(HOST_CREDENTIAL_KEY_FILE_NAME)
    }

    /// Returns `<profileDir>/host.lock`.
    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        self.profile_dir.join(HOST_LOCK_FILE_NAME)
    }

    /// Returns `<profileDir>/agent-processes.json`.
    #[must_use]
    pub fn agent_processes_path(&self) -> PathBuf {
        self.profile_dir.join(AGENT_PROCESSES_FILE_NAME)
    }

    /// Returns `<profileDir>/agents/.secrets`.
    #[must_use]
    pub fn agent_secrets_dir(&self) -> PathBuf {
        self.profile_dir.join("agents").join(".secrets")
    }

    /// Resolves and prepares the local admin control channel endpoint for this host.
    pub fn admin_socket_endpoint(&self) -> Result<AdminSocketEndpoint, ConfigError> {
        resolve_admin_socket_endpoint(&self.profile_dir)
    }

    /// Builds the child-process `PATH` value without mutating global process environment.
    #[must_use]
    pub fn effective_path(&self) -> OsString {
        let base = self.shell_path.clone().or_else(|| std::env::var_os("PATH"));
        let home = env_non_empty("HOME")
            .or_else(|| env_non_empty("USERPROFILE"))
            .map(PathBuf::from);
        let extra = default_extra_path_dirs(home.as_deref());
        build_augmented_path(base.as_deref(), &extra)
    }
}

/// Resolves `profileDir` according to RFC 02 §1.2 precedence:
/// CLI `--profile-dir` > `PIGCODE_PROFILE_DIR` > platform default path.
pub fn resolve_profile_dir(cli_override: Option<&Path>) -> Result<PathBuf, ConfigError> {
    resolve_profile_dir_with(cli_override, TargetPlatform::current(), |key| {
        std::env::var(key).ok()
    })
}

/// Deterministic, side-effect-free `profileDir` resolver accepting explicit platform and env lookup.
///
/// Platform defaults (intentionally NOT using `directories::ProjectDirs` so headless host
/// and desktop share one exact directory):
/// - macOS: `~/Library/Application Support/Pigcode/profiles/desktop`
/// - Linux: `${XDG_CONFIG_HOME:-~/.config}/Pigcode/profiles/desktop`
/// - Windows: `%APPDATA%\Pigcode\profiles\desktop`
pub fn resolve_profile_dir_with<F>(
    cli_override: Option<&Path>,
    platform: TargetPlatform,
    env_get: F,
) -> Result<PathBuf, ConfigError>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(cli_path) = cli_override {
        if cli_path.as_os_str().is_empty() || cli_path.to_str().is_some_and(|s| s.trim().is_empty())
        {
            return Err(ConfigError::EmptyProfileDir);
        }
        return Ok(cli_path.to_path_buf());
    }

    if let Some(env_dir) = env_get(ENV_PROFILE_DIR) {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    let base = match platform {
        TargetPlatform::MacOs => {
            let home = env_get("HOME")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .ok_or(ConfigError::MissingBaseDir {
                    platform,
                    env_var: "HOME",
                })?;
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
        }
        TargetPlatform::Linux => {
            // Per XDG Base Directory Spec, only absolute XDG_CONFIG_HOME overrides ~/.config.
            let xdg = env_get("XDG_CONFIG_HOME")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty() && v.starts_with('/'));
            if let Some(xdg_dir) = xdg {
                PathBuf::from(xdg_dir)
            } else {
                let home = env_get("HOME")
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
                    .ok_or(ConfigError::MissingBaseDir {
                        platform,
                        env_var: "HOME",
                    })?;
                PathBuf::from(home).join(".config")
            }
        }
        TargetPlatform::Windows => {
            if let Some(appdata) = env_get("APPDATA")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
            {
                PathBuf::from(appdata)
            } else if let Some(userprofile) = env_get("USERPROFILE")
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
            {
                PathBuf::from(userprofile).join("AppData").join("Roaming")
            } else {
                return Err(ConfigError::MissingBaseDir {
                    platform,
                    env_var: "APPDATA",
                });
            }
        }
    };

    Ok(base.join("Pigcode").join("profiles").join("desktop"))
}

/// Strips trailing path separators (preserving root `"/"`) so POSIX `lstat`/`O_NOFOLLOW` never
/// transparently resolves a symlinked directory path ending in `/`.
fn normalize_dir_path_no_trailing_slash(path: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = path.as_os_str().as_bytes();
        let mut end = bytes.len();
        while end > 1 && bytes[end - 1] == b'/' {
            end -= 1;
        }
        if end < bytes.len() {
            return PathBuf::from(std::ffi::OsString::from_vec(bytes[..end].to_vec()));
        }
    }
    path.to_path_buf()
}

/// Creates `profile_dir` (including missing parents) and enforces `0o700` permissions on POSIX.
pub fn ensure_profile_dir(profile_dir: &Path) -> Result<(), ConfigError> {
    if profile_dir.as_os_str().is_empty() {
        return Err(ConfigError::EmptyProfileDir);
    }
    let normalized = normalize_dir_path_no_trailing_slash(profile_dir);
    let profile_dir = normalized.as_path();

    match fs::symlink_metadata(profile_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(ConfigError::ProfilePathNotDirectory {
                    path: profile_dir.to_path_buf(),
                });
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            create_dir_all_private(profile_dir)?;
        }
        Err(source) => {
            return Err(ConfigError::Io {
                path: profile_dir.to_path_buf(),
                source,
            });
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        let mut flags = 0i32;
        if let Some(nofollow_flag) = crate::bots::routine_scheduler::unix_o_nofollow_flag() {
            flags |= nofollow_flag;
        }
        if let Some(dir_flag) = crate::bots::routine_scheduler::unix_o_directory_flag() {
            flags |= dir_flag;
        }
        if let Some(nonblock_flag) = crate::bots::routine_scheduler::unix_o_nonblock_flag() {
            flags |= nonblock_flag;
        }
        if flags != 0 {
            opts.custom_flags(flags);
        }
        let dir_fd = opts.open(profile_dir).map_err(|source| {
            if source.raw_os_error() == crate::bots::routine_scheduler::unix_eloop_errno()
                || source.kind() == io::ErrorKind::NotADirectory
            {
                return ConfigError::ProfilePathNotDirectory {
                    path: profile_dir.to_path_buf(),
                };
            }
            ConfigError::Io {
                path: profile_dir.to_path_buf(),
                source,
            }
        })?;
        let meta = dir_fd.metadata().map_err(|source| ConfigError::Io {
            path: profile_dir.to_path_buf(),
            source,
        })?;
        if !meta.is_dir() {
            return Err(ConfigError::ProfilePathNotDirectory {
                path: profile_dir.to_path_buf(),
            });
        }
        if meta.permissions().mode() & 0o777 != PRIVATE_DIR_MODE {
            dir_fd
                .set_permissions(fs::Permissions::from_mode(PRIVATE_DIR_MODE))
                .map_err(|source| ConfigError::Io {
                    path: profile_dir.to_path_buf(),
                    source,
                })?;
        }
    }

    Ok(())
}

/// Creates a private subdirectory (such as `<profileDir>/agents/.secrets`) with `0o700` on POSIX.
pub fn ensure_private_dir(dir: &Path) -> Result<(), ConfigError> {
    ensure_profile_dir(dir)
}

/// Computes the deterministic lowercase SHA-256 hex digest of a path.
#[must_use]
pub fn sha256_path_hex(path: &Path) -> String {
    let bytes = canonical_hash_bytes(path);
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

/// Computes the canonical Windows Named Pipe name for `profile_dir`:
/// `\\.\pipe\pigcode-host-<sha256(profileDir)[:16]>`.
#[must_use]
pub fn windows_named_pipe_name(profile_dir: &Path) -> String {
    let hash = sha256_path_hex(profile_dir);
    format!(r"\\.\pipe\pigcode-host-{}", &hash[..16])
}

/// Resolves the POSIX Unix domain socket path for `profile_dir` using an explicit `tmp_dir` and `uid`.
///
/// Default path is `<profileDir>/host.sock`. If its UTF-8 byte length exceeds
/// [`UNIX_SOCK_MAX_PATH_BYTES`] (`96` bytes, guarding macOS `sun_path` 104B limit), it falls back
/// to `<tmp_dir>/pigcode-<uid>/p-<sha256(profileDir)[:12]>.sock` (or `/tmp/pigcode-<uid>/...` if
/// `<tmp_dir>` itself makes the path exceed 96 bytes).
pub fn resolve_unix_socket_path_with_tmpdir(
    profile_dir: &Path,
    tmp_dir: &Path,
    uid: u32,
) -> Result<UnixSocketResolution, ConfigError> {
    if profile_dir.as_os_str().is_empty() {
        return Err(ConfigError::EmptyProfileDir);
    }

    let default_path = profile_dir.join(HOST_SOCKET_FILE_NAME);
    if path_byte_len(&default_path) <= UNIX_SOCK_MAX_PATH_BYTES {
        return Ok(UnixSocketResolution {
            path: default_path,
            used_fallback: false,
        });
    }

    let hash = sha256_path_hex(profile_dir);
    let file_name = format!("p-{}.sock", &hash[..12]);
    let dir_name = format!("pigcode-{uid}");
    let fallback_path = tmp_dir.join(&dir_name).join(&file_name);
    if path_byte_len(&fallback_path) <= UNIX_SOCK_MAX_PATH_BYTES {
        return Ok(UnixSocketResolution {
            path: fallback_path,
            used_fallback: true,
        });
    }

    let short_tmp_fallback = PathBuf::from("/tmp").join(&dir_name).join(&file_name);
    let len = path_byte_len(&short_tmp_fallback);
    if len <= UNIX_SOCK_MAX_PATH_BYTES {
        return Ok(UnixSocketResolution {
            path: short_tmp_fallback,
            used_fallback: true,
        });
    }

    Err(ConfigError::SocketPathTooLong {
        path: short_tmp_fallback,
        len,
        max: UNIX_SOCK_MAX_PATH_BYTES,
    })
}

/// Resolves the POSIX Unix domain socket path using `std::env::temp_dir()` and the current UID
/// obtained via safe `rustix::process::getuid()`.
#[cfg(unix)]
pub fn resolve_unix_socket_path(profile_dir: &Path) -> Result<UnixSocketResolution, ConfigError> {
    let uid = rustix::process::getuid().as_raw();
    let tmp_dir = std::env::temp_dir();
    resolve_unix_socket_path_with_tmpdir(profile_dir, &tmp_dir, uid)
}

/// Creates (if absent) and strictly validates a POSIX Unix socket fallback directory
/// (`<tmpdir>/pigcode-<uid>`): must not be a symlink, must be a directory, must be owned by
/// the current UID (`rustix::process::getuid()`), and must have exact `0o700` permissions.
#[cfg(unix)]
pub fn prepare_and_validate_unix_socket_dir(dir: &Path) -> Result<(), ConfigError> {
    let uid = rustix::process::getuid().as_raw();
    prepare_and_validate_unix_socket_dir_for_uid(dir, uid)
}

/// Creates (if absent) and validates a POSIX Unix socket fallback directory against `expected_uid`.
#[cfg(unix)]
pub fn prepare_and_validate_unix_socket_dir_for_uid(
    dir: &Path,
    expected_uid: u32,
) -> Result<(), ConfigError> {
    use std::os::unix::fs::DirBuilderExt;

    match fs::DirBuilder::new().mode(PRIVATE_DIR_MODE).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(source) => {
            return Err(ConfigError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    }

    validate_unix_socket_dir_for_uid(dir, expected_uid)
}

/// Strictly validates an existing POSIX Unix socket directory without modifying it:
/// rejects symlinks, non-directories, owner UID mismatches, and any permission bits other than `0o700`.
#[cfg(unix)]
pub fn validate_unix_socket_dir_for_uid(dir: &Path, expected_uid: u32) -> Result<(), ConfigError> {
    use std::os::unix::fs::MetadataExt;

    let normalized = normalize_dir_path_no_trailing_slash(dir);
    let dir = normalized.as_path();

    let meta = fs::symlink_metadata(dir).map_err(|source| ConfigError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    if meta.file_type().is_symlink() {
        return Err(ConfigError::InsecureSocketDir {
            path: dir.to_path_buf(),
            reason: "socket directory must not be a symlink".into(),
        });
    }

    if !meta.is_dir() {
        return Err(ConfigError::InsecureSocketDir {
            path: dir.to_path_buf(),
            reason: "socket directory path is not a directory".into(),
        });
    }

    if meta.uid() != expected_uid {
        return Err(ConfigError::InsecureSocketDir {
            path: dir.to_path_buf(),
            reason: format!("owned by uid {}, expected uid {}", meta.uid(), expected_uid),
        });
    }

    let mode = meta.mode() & 0o777;
    if mode != PRIVATE_DIR_MODE {
        return Err(ConfigError::InsecureSocketDir {
            path: dir.to_path_buf(),
            reason: format!("permissions are {mode:04o}, expected {PRIVATE_DIR_MODE:04o}"),
        });
    }

    Ok(())
}

/// Resolves and prepares the platform-appropriate local admin control endpoint for `profile_dir`.
pub fn resolve_admin_socket_endpoint(
    profile_dir: &Path,
) -> Result<AdminSocketEndpoint, ConfigError> {
    #[cfg(unix)]
    {
        ensure_profile_dir(profile_dir)?;
        let resolved = resolve_unix_socket_path(profile_dir)?;
        if resolved.used_fallback
            && let Some(parent) = resolved.path.parent()
        {
            prepare_and_validate_unix_socket_dir(parent)?;
        }
        Ok(AdminSocketEndpoint::Unix {
            path: resolved.path,
            used_fallback: resolved.used_fallback,
        })
    }

    #[cfg(windows)]
    {
        ensure_profile_dir(profile_dir)?;
        Ok(AdminSocketEndpoint::WindowsNamedPipe(
            windows_named_pipe_name(profile_dir),
        ))
    }

    #[cfg(not(any(unix, windows)))]
    {
        ensure_profile_dir(profile_dir)?;
        Ok(AdminSocketEndpoint::Unix {
            path: profile_dir.join(HOST_SOCKET_FILE_NAME),
            used_fallback: false,
        })
    }
}

/// Resolves and prepares the local admin control path string stored in `host.lock`.
pub fn resolve_admin_socket_path(profile_dir: &Path) -> Result<String, ConfigError> {
    resolve_admin_socket_endpoint(profile_dir)?.to_lock_socket_path()
}

/// Returns common user CLI tool directories to append to a child process `PATH`.
#[must_use]
pub fn default_extra_path_dirs(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home_dir {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".opencode").join("bin"));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/sbin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

/// Builds a deduplicated `PATH` value by appending `extra_dirs` to `base_path` without ever
/// mutating global process environment variables.
#[must_use]
pub fn build_augmented_path(base_path: Option<&OsStr>, extra_dirs: &[PathBuf]) -> OsString {
    let mut entries: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(base) = base_path {
        for dir in std::env::split_paths(base) {
            if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
                entries.push(dir);
            }
        }
    }

    for dir in extra_dirs {
        if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
            entries.push(dir.clone());
        }
    }

    std::env::join_paths(entries)
        .unwrap_or_else(|_| base_path.map(ToOwned::to_owned).unwrap_or_default())
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn canonical_hash_bytes(path: &Path) -> &[u8] {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut end = bytes.len();
    while end > 1 && (bytes[end - 1] == b'/' || bytes[end - 1] == b'\\') {
        end -= 1;
    }
    &bytes[..end]
}

fn path_byte_len(path: &Path) -> usize {
    path.as_os_str().as_encoded_bytes().len()
}

fn create_dir_all_private(dir: &Path) -> Result<(), ConfigError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR_MODE)
            .create(dir)
            .map_err(|source| ConfigError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
    }

    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir).map_err(|source| ConfigError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }

    Ok(())
}

/// Outcome of an atomic exclusive (`O_EXCL` + `hard_link`) file creation attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExclusiveCreateOutcome {
    Created,
    AlreadyExists,
}

/// RAII cleanup guard for same-directory temporary files.
pub(crate) struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active
            && let Err(err) = fs::remove_file(&self.path)
            && err.kind() != io::ErrorKind::NotFound
        {
            tracing::debug!(
                path = %self.path.display(),
                error = %err,
                "failed to remove temporary file on drop"
            );
        }
    }
}

/// Creates a unique temporary file in the same directory as `target`, writes `contents`,
/// enforces `0o600` on POSIX, and calls `sync_all()`.
pub(crate) fn create_synced_private_temp_file(
    target: &Path,
    contents: &[u8],
) -> io::Result<TempFileGuard> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path `{}` has no parent directory", target.display()),
        )
    })?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");

    let tmp_name = format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(PRIVATE_FILE_MODE);
    }

    let mut file = opts.open(&tmp_path)?;
    let guard = TempFileGuard::new(tmp_path);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    }

    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);

    Ok(guard)
}

/// Atomically writes `target` via same-directory temp file (`O_EXCL` + `0o600` + `sync_all`) + `rename`.
pub(crate) fn write_private_file_atomic(target: &Path, contents: &[u8]) -> io::Result<()> {
    let mut guard = create_synced_private_temp_file(target, contents)?;
    fs::rename(guard.path(), target)?;
    guard.disarm();
    sync_parent_dir(target);
    Ok(())
}

/// Atomically creates `target` exclusively via same-directory temp file
/// (`O_EXCL` + `0o600` + `sync_all`) + `hard_link`.
///
/// The temporary file is always removed before returning. If `target` already exists,
/// returns `Ok(ExclusiveCreateOutcome::AlreadyExists)` without modifying `target`.
pub(crate) fn create_private_file_exclusive(
    target: &Path,
    contents: &[u8],
) -> io::Result<ExclusiveCreateOutcome> {
    let guard = create_synced_private_temp_file(target, contents)?;
    match fs::hard_link(guard.path(), target) {
        Ok(()) => {
            drop(guard);
            sync_parent_dir(target);
            Ok(ExclusiveCreateOutcome::Created)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            drop(guard);
            Ok(ExclusiveCreateOutcome::AlreadyExists)
        }
        Err(err) => {
            drop(guard);
            Err(err)
        }
    }
}

/// Best-effort tightens POSIX file permissions to `0o600` if group/other bits are set.
pub(crate) fn tighten_private_file_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(path)?;
        if meta.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Best-effort fsync of the parent directory on POSIX after atomic `rename` or `hard_link`.
pub(crate) fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        if let Some(parent) = path.parent()
            && let Ok(dir) = fs::File::open(parent)
            && let Err(err) = dir.sync_all()
        {
            tracing::debug!(
                dir = %parent.display(),
                error = %err,
                "best-effort parent directory fsync failed"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn map_env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    #[test]
    fn resolves_platform_defaults_and_precedence() {
        let mac = resolve_profile_dir_with(
            None,
            TargetPlatform::MacOs,
            map_env(&[("HOME", "/Users/alice")]),
        )
        .expect("mac default");
        assert_eq!(
            mac,
            PathBuf::from("/Users/alice/Library/Application Support/Pigcode/profiles/desktop")
        );

        let linux_default = resolve_profile_dir_with(
            None,
            TargetPlatform::Linux,
            map_env(&[("HOME", "/home/bob")]),
        )
        .expect("linux default");
        assert_eq!(
            linux_default,
            PathBuf::from("/home/bob/.config/Pigcode/profiles/desktop")
        );

        let linux_xdg = resolve_profile_dir_with(
            None,
            TargetPlatform::Linux,
            map_env(&[("HOME", "/home/bob"), ("XDG_CONFIG_HOME", "/etc/xdg-bob")]),
        )
        .expect("linux xdg");
        assert_eq!(
            linux_xdg,
            PathBuf::from("/etc/xdg-bob/Pigcode/profiles/desktop")
        );

        let win = resolve_profile_dir_with(
            None,
            TargetPlatform::Windows,
            map_env(&[("APPDATA", r"C:\Users\carol\AppData\Roaming")]),
        )
        .expect("windows default");
        assert_eq!(
            win,
            PathBuf::from(r"C:\Users\carol\AppData\Roaming")
                .join("Pigcode")
                .join("profiles")
                .join("desktop")
        );

        let env_override = resolve_profile_dir_with(
            None,
            TargetPlatform::MacOs,
            map_env(&[
                ("HOME", "/Users/alice"),
                ("PIGCODE_PROFILE_DIR", "/var/lib/pigcode-env"),
            ]),
        )
        .expect("env override");
        assert_eq!(env_override, PathBuf::from("/var/lib/pigcode-env"));

        let cli_override = resolve_profile_dir_with(
            Some(Path::new("/srv/pigcode-cli")),
            TargetPlatform::MacOs,
            map_env(&[
                ("HOME", "/Users/alice"),
                ("PIGCODE_PROFILE_DIR", "/var/lib/pigcode-env"),
            ]),
        )
        .expect("cli override");
        assert_eq!(cli_override, PathBuf::from("/srv/pigcode-cli"));
    }

    #[test]
    fn augmented_path_deduplicates_without_mutating_env() {
        let base = std::env::join_paths([Path::new("/usr/bin"), Path::new("/bin")]).expect("join");
        let augmented = build_augmented_path(
            Some(&base),
            &[PathBuf::from("/usr/bin"), PathBuf::from("/opt/custom/bin")],
        );
        let parsed: Vec<PathBuf> = std::env::split_paths(&augmented).collect();
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/opt/custom/bin"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn round6_trailing_slash_symlink_profile_dir_is_rejected() {
        use std::os::unix::fs::MetadataExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let real_dir = tmp.path().join("real_profile");
        fs::create_dir_all(&real_dir).expect("create real dir");
        let sym_path = tmp.path().join("sym_profile");
        std::os::unix::fs::symlink(&real_dir, &sym_path).expect("create symlink");

        let with_slash = PathBuf::from(format!("{}/", sym_path.display()));
        let err = ensure_profile_dir(&with_slash)
            .expect_err("trailing-slash symlink profile dir must be rejected");
        assert!(
            matches!(err, ConfigError::ProfilePathNotDirectory { .. }),
            "expected ProfilePathNotDirectory, got {err:?}"
        );

        let uid = fs::metadata(&real_dir).expect("real dir meta").uid();
        let sock_err = validate_unix_socket_dir_for_uid(&with_slash, uid)
            .expect_err("trailing-slash symlink unix socket dir must be rejected");
        assert!(
            matches!(sock_err, ConfigError::InsecureSocketDir { .. }),
            "expected InsecureSocketDir, got {sock_err:?}"
        );
    }
}
