//! Private directory creation, atomic `0o600` file writes, ephemeral runtime temp files,
//! process-env-safe `PATH` augmentation, and login-shell `PATH` probing.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::time::Duration;

use serde_json::Value;
use thiserror::Error;
#[cfg(unix)]
use tracing::debug;
use tracing::warn;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Canonical filename for the tracked live Agent process snapshot inside `profileDir`.
pub const AGENT_PROCESSES_FILE_NAME: &str = "agent-processes.json";

/// Subdirectory under `<profileDir>` holding `0o600` ephemeral per-session runtime files
/// (e.g. Claude `--mcp-config` and `--settings` files).
pub const RUNTIME_DIR_NAME: &str = "runtime";

/// Subdirectory under `<profileDir>` holding managed isolated per-instance homes.
pub const INSTANCES_DIR_NAME: &str = "instances";

/// Directory permissions enforced on POSIX profile and socket fallback directories.
#[cfg(unix)]
pub const PRIVATE_DIR_MODE: u32 = 0o700;

/// File permissions enforced on POSIX private host files (`settings.json`, `credential.key`,
/// `host.lock`, `agents/.secrets/<uuid>`).
#[cfg(unix)]
pub const PRIVATE_FILE_MODE: u32 = 0o600;

/// Timeout applied when probing the user's login shell for `PATH` on POSIX hosts.
#[cfg(unix)]
const SHELL_PATH_CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

/// Filesystem errors produced while preparing private profile or runtime directories.
#[derive(Debug, Error)]
pub enum SupportFsError {
    #[error("profile directory path must not be empty")]
    EmptyProfileDir,
    #[error("profile path `{path}` exists but is not a directory")]
    ProfilePathNotDirectory { path: PathBuf },
    #[error("filesystem error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Errors produced while writing an ephemeral [`RuntimeTempFile`].
#[derive(Debug, Error)]
pub enum RuntimeTempFileError {
    #[error("host config / directory error: {0}")]
    Fs(#[from] SupportFsError),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(unix)]
#[must_use]
pub const fn unix_o_nofollow_flag() -> Option<i32> {
    #[cfg(target_vendor = "apple")]
    {
        Some(0x0100)
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
    ))]
    {
        Some(0x0002_0000)
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        Some(0x0001_0000)
    }
    #[cfg(not(any(
        target_vendor = "apple",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        )
    )))]
    {
        None
    }
}

#[cfg(unix)]
#[must_use]
pub const fn unix_eloop_errno() -> Option<i32> {
    #[cfg(target_vendor = "apple")]
    {
        Some(62)
    }
    #[cfg(target_os = "linux")]
    {
        Some(40)
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    {
        None
    }
}

#[cfg(unix)]
#[must_use]
pub const fn unix_o_directory_flag() -> Option<i32> {
    #[cfg(target_vendor = "apple")]
    {
        Some(0x0010_0000)
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
    ))]
    {
        Some(0x0001_0000)
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        Some(0x0000_4000)
    }
    #[cfg(not(any(
        target_vendor = "apple",
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        )
    )))]
    {
        None
    }
}

#[cfg(unix)]
#[must_use]
pub const fn unix_o_nonblock_flag() -> Option<i32> {
    #[cfg(target_vendor = "apple")]
    {
        Some(0x0004)
    }
    #[cfg(target_os = "linux")]
    {
        Some(0x0800)
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    {
        None
    }
}

/// Strips trailing path separators (preserving root `"/"`) so POSIX `lstat`/`O_NOFOLLOW` never
/// transparently resolves a symlinked directory path ending in `/`.
#[must_use]
pub fn normalize_dir_path_no_trailing_slash(path: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = path.as_os_str().as_bytes();
        let mut end = bytes.len();
        while end > 1 && bytes[end - 1] == b'/' {
            end -= 1;
        }
        if end < bytes.len() {
            return PathBuf::from(OsString::from_vec(bytes[..end].to_vec()));
        }
    }
    path.to_path_buf()
}

/// Creates `profile_dir` (including missing parents) and enforces `0o700` permissions on POSIX.
pub fn ensure_profile_dir(profile_dir: &Path) -> Result<(), SupportFsError> {
    if profile_dir.as_os_str().is_empty() {
        return Err(SupportFsError::EmptyProfileDir);
    }
    let normalized = normalize_dir_path_no_trailing_slash(profile_dir);
    let profile_dir = normalized.as_path();

    match fs::symlink_metadata(profile_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(SupportFsError::ProfilePathNotDirectory {
                    path: profile_dir.to_path_buf(),
                });
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            create_dir_all_private(profile_dir)?;
        }
        Err(source) => {
            return Err(SupportFsError::Io {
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
        if let Some(nofollow_flag) = unix_o_nofollow_flag() {
            flags |= nofollow_flag;
        }
        if let Some(dir_flag) = unix_o_directory_flag() {
            flags |= dir_flag;
        }
        if let Some(nonblock_flag) = unix_o_nonblock_flag() {
            flags |= nonblock_flag;
        }
        if flags != 0 {
            opts.custom_flags(flags);
        }
        let dir_fd = opts.open(profile_dir).map_err(|source| {
            if source.raw_os_error() == unix_eloop_errno()
                || source.kind() == io::ErrorKind::NotADirectory
            {
                return SupportFsError::ProfilePathNotDirectory {
                    path: profile_dir.to_path_buf(),
                };
            }
            SupportFsError::Io {
                path: profile_dir.to_path_buf(),
                source,
            }
        })?;
        let meta = dir_fd.metadata().map_err(|source| SupportFsError::Io {
            path: profile_dir.to_path_buf(),
            source,
        })?;
        if !meta.is_dir() {
            return Err(SupportFsError::ProfilePathNotDirectory {
                path: profile_dir.to_path_buf(),
            });
        }
        if meta.permissions().mode() & 0o777 != PRIVATE_DIR_MODE {
            dir_fd
                .set_permissions(fs::Permissions::from_mode(PRIVATE_DIR_MODE))
                .map_err(|source| SupportFsError::Io {
                    path: profile_dir.to_path_buf(),
                    source,
                })?;
        }
    }

    Ok(())
}

/// Creates a private subdirectory (such as `<profileDir>/agents/.secrets`) with `0o700` on POSIX.
pub fn ensure_private_dir(dir: &Path) -> Result<(), SupportFsError> {
    ensure_profile_dir(dir)
}

fn create_dir_all_private(dir: &Path) -> Result<(), SupportFsError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR_MODE)
            .create(dir)
            .map_err(|source| SupportFsError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
    }

    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir).map_err(|source| SupportFsError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }

    Ok(())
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

/// Captures the user's login shell `PATH` without mutating global process environment variables.
///
/// On POSIX systems, runs `<$SHELL> -lc 'printf "%s" "$PATH"'` with a bounded 2-second timeout.
/// On non-Unix platforms (Windows) or on probe failure, returns `None` so callers fall back
/// cleanly to the inherited `PATH` plus common tool directories.
pub async fn capture_login_shell_path() -> Option<OsString> {
    #[cfg(unix)]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_owned());

        let mut cmd = tokio::process::Command::new(&shell);
        cmd.args(["-lc", "printf '%s' \"$PATH\""])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let output = match tokio::time::timeout(SHELL_PATH_CAPTURE_TIMEOUT, cmd.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                debug!(shell = %shell, error = %err, "failed to invoke login shell for PATH capture");
                return None;
            }
            Err(_) => {
                debug!(shell = %shell, "login shell PATH capture timed out");
                return None;
            }
        };

        if !output.status.success() {
            debug!(
                shell = %shell,
                status = ?output.status.code(),
                "login shell PATH capture exited with non-zero status"
            );
            return None;
        }

        let captured = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if captured.is_empty() {
            None
        } else {
            Some(OsString::from(captured))
        }
    }

    #[cfg(not(unix))]
    {
        None
    }
}

/// Sanitizes an `instanceId` into a filesystem-safe ASCII slug for `<profileDir>/instances/<provider>/<slug>`.
#[must_use]
pub fn sanitize_instance_dir_slug(instance_id: &str) -> String {
    // Do not fold distinct portable IDs such as work-a and work--a onto the same home.
    if pigcode_protocol::methods::valid_new_instance_id(instance_id) {
        return instance_id.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(instance_id.len().min(64));
    let mut prev_dash = false;
    for ch in instance_id.trim().chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "instance".to_owned()
    } else {
        trimmed
    }
}

/// Outcome of an atomic exclusive (`O_EXCL` + `hard_link`) file creation attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusiveCreateOutcome {
    Created,
    AlreadyExists,
}

/// RAII cleanup guard for same-directory temporary files.
pub struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn disarm(&mut self) {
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
pub fn create_synced_private_temp_file(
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
pub fn write_private_file_atomic(target: &Path, contents: &[u8]) -> io::Result<()> {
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
pub fn create_private_file_exclusive(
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
pub fn tighten_private_file_permissions(path: &Path) -> io::Result<()> {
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
pub fn sync_parent_dir(path: &Path) {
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

/// RAII handle owning a `0o600` ephemeral JSON file under `<profileDir>/runtime/` that is
/// automatically removed when dropped.
#[derive(Debug)]
pub struct RuntimeTempFile {
    path: PathBuf,
}

impl RuntimeTempFile {
    /// Atomically creates `<profile_dir>/runtime/<prefix>-<uuid>.json` with `0o600` permissions.
    pub fn create_json(
        profile_dir: &Path,
        prefix: &str,
        payload: &Value,
    ) -> Result<Self, RuntimeTempFileError> {
        let runtime_dir = profile_dir.join(RUNTIME_DIR_NAME);
        ensure_private_dir(profile_dir)?;
        ensure_private_dir(&runtime_dir)?;
        let file_name = format!("{prefix}-{}.json", Uuid::new_v4());
        let path = runtime_dir.join(file_name);
        let serialized = Zeroizing::new(serde_json::to_vec_pretty(payload)?);
        write_private_file_atomic(&path, &serialized).map_err(|source| {
            RuntimeTempFileError::Io {
                path: path.clone(),
                source,
            }
        })?;
        Ok(Self { path })
    }

    /// Returns the filesystem path of this ephemeral `0o600` runtime file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RuntimeTempFile {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_file(&self.path)
            && err.kind() != io::ErrorKind::NotFound
        {
            warn!(
                path = %self.path.display(),
                error = %err,
                "failed to remove ephemeral runtime capability file"
            );
        }
    }
}

/// Sweeps any orphaned `mcp-*.json` or `claude-settings-*.json` files left under
/// `<profile_dir>/runtime/` after an unclean shutdown. Returns the number of files removed.
#[must_use]
pub fn cleanup_stale_runtime_files(profile_dir: &Path) -> usize {
    let runtime_dir = profile_dir.join(RUNTIME_DIR_NAME);
    let Ok(entries) = fs::read_dir(&runtime_dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_managed_temp = (name.starts_with("mcp-") || name.starts_with("claude-settings-"))
            && name.ends_with(".json");
        if is_managed_temp && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}
