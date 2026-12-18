//! Host configuration, platform `profileDir` resolution, `host.sock` short-path fallback,
//! and process-env-safe `PATH` augmentation.

use std::ffi::OsString;
#[cfg(unix)]
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pigcode_agents::support::fs::SupportFsError;
#[cfg(unix)]
use pigcode_agents::support::fs::normalize_dir_path_no_trailing_slash;
use pigcode_protocol::HostId;
use pigcode_protocol::admin::UNIX_SOCK_MAX_PATH_BYTES;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub use pigcode_agents::support::fs::{
    AGENT_PROCESSES_FILE_NAME, build_augmented_path, default_extra_path_dirs,
};
pub(crate) use pigcode_agents::support::fs::{
    ExclusiveCreateOutcome, TempFileGuard, create_private_file_exclusive, sync_parent_dir,
    tighten_private_file_permissions, write_private_file_atomic,
};
#[cfg(unix)]
pub use pigcode_agents::support::fs::{PRIVATE_DIR_MODE, PRIVATE_FILE_MODE};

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

impl From<SupportFsError> for ConfigError {
    fn from(err: SupportFsError) -> Self {
        match err {
            SupportFsError::EmptyProfileDir => Self::EmptyProfileDir,
            SupportFsError::ProfilePathNotDirectory { path } => {
                Self::ProfilePathNotDirectory { path }
            }
            SupportFsError::Io { path, source } => Self::Io { path, source },
        }
    }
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

/// Creates `profile_dir` (including missing parents) and enforces `0o700` permissions on POSIX.
pub fn ensure_profile_dir(profile_dir: &Path) -> Result<(), ConfigError> {
    pigcode_agents::support::fs::ensure_profile_dir(profile_dir).map_err(Into::into)
}

/// Creates a private subdirectory (such as `<profileDir>/agents/.secrets`) with `0o700` on POSIX.
pub fn ensure_private_dir(dir: &Path) -> Result<(), ConfigError> {
    pigcode_agents::support::fs::ensure_private_dir(dir).map_err(Into::into)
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
