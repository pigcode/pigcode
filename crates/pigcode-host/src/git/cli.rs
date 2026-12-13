//! Native system `git` asynchronous CLI wrapper and deterministic path helpers.

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pigcode_protocol::ErrorCode;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// Default timeout for standard git CLI operations.
pub const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Structured error type for all native git CLI, worktree, checkpoint, diff, and restore operations.
#[derive(Debug, Error)]
pub enum GitError {
    #[error("git I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("path is not inside a git repository ({}): {stderr}", path.display())]
    NotAGitRepository { path: PathBuf, stderr: String },

    #[error("git command failed (exit={exit_code:?}, args={args:?}): {stderr}")]
    CommandFailed {
        args: Vec<String>,
        cwd: Option<PathBuf>,
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
    },

    #[error("git command timed out after {timeout:?} (args={args:?})")]
    CommandTimedOut {
        args: Vec<String>,
        cwd: Option<PathBuf>,
        timeout: Duration,
    },

    #[error("invalid git branch name '{name}': {reason}")]
    InvalidBranchName { name: String, reason: String },

    #[error("invalid checkpoint ref segment '{segment}': {reason}")]
    InvalidRefSegment { segment: String, reason: String },

    #[error("invalid repository subdirectory '{subdir}': {reason}")]
    InvalidSubdir { subdir: String, reason: String },

    #[error("invalid path '{}': {reason}", path.display())]
    InvalidPath { path: PathBuf, reason: String },

    #[error("invalid diff pagination cursor '{cursor}': {reason}")]
    InvalidCursor { cursor: String, reason: String },

    #[error("invalid git revision '{rev}': {reason}")]
    InvalidRevision { rev: String, reason: String },

    #[error("git branch already exists: '{branch}'")]
    BranchAlreadyExists { branch: String },

    #[error("external worktree '{}' is read-only and cannot be removed", path.display())]
    WorktreeExternalReadOnly { path: PathBuf },

    #[error(
        "refusing to remove worktree '{}' because it contains {} untracked ignored file(s) (e.g. {}): pass force=true to override",
        path.display(),
        files.len(),
        preview_file_list(files)
    )]
    WorktreeHasIgnoredFiles { path: PathBuf, files: Vec<String> },

    #[error(
        "worktree operation failed: {message}{}",
        format_rollback_errors(rollback_errors)
    )]
    WorktreeOperationFailed {
        message: String,
        rollback_errors: Vec<String>,
    },

    #[error("symlink escape detected at '{}' -> '{}'", path.display(), target.display())]
    SymlinkEscape { path: PathBuf, target: PathBuf },
}

impl GitError {
    /// Maps a [`GitError`] to the unified protocol [`ErrorCode`].
    #[must_use]
    pub const fn error_code(&self) -> ErrorCode {
        match self {
            Self::InvalidBranchName { .. } => ErrorCode::GitInvalidBranchName,
            Self::BranchAlreadyExists { .. } => ErrorCode::Conflict,
            Self::WorktreeExternalReadOnly { .. } => ErrorCode::Forbidden,
            Self::WorktreeHasIgnoredFiles { .. } | Self::WorktreeOperationFailed { .. } => {
                ErrorCode::WorktreeFailed
            }
            Self::NotAGitRepository { .. }
            | Self::InvalidRefSegment { .. }
            | Self::InvalidSubdir { .. }
            | Self::InvalidPath { .. }
            | Self::InvalidCursor { .. }
            | Self::InvalidRevision { .. }
            | Self::SymlinkEscape { .. } => ErrorCode::InvalidParams,
            Self::Io { .. } | Self::CommandFailed { .. } | Self::CommandTimedOut { .. } => {
                ErrorCode::InternalError
            }
        }
    }
}

fn preview_file_list(files: &[String]) -> String {
    const MAX_PREVIEW: usize = 5;
    if files.len() <= MAX_PREVIEW {
        files.join(", ")
    } else {
        let head = files[..MAX_PREVIEW].join(", ");
        format!("{head}, ... (+{} more)", files.len() - MAX_PREVIEW)
    }
}

fn format_rollback_errors(errors: &[String]) -> String {
    if errors.is_empty() {
        String::new()
    } else {
        format!("; rollback warnings: {}", errors.join("; "))
    }
}

/// Execution options for a single `git` CLI invocation.
#[derive(Debug, Clone)]
pub struct GitExecOptions {
    /// Maximum wall-clock duration allowed before killing the subprocess.
    pub timeout: Duration,
    /// Extra child-scoped environment variables (never mutates process global env).
    pub envs: Vec<(OsString, OsString)>,
    /// Optional raw bytes fed to child `stdin`. When `None`, `stdin` is attached to null.
    pub stdin: Option<Vec<u8>>,
    /// Optional explicit `--git-dir` passed before the subcommand.
    pub git_dir: Option<PathBuf>,
    /// When `true`, passes global `--literal-pathspecs` before the subcommand.
    pub literal_pathspecs: bool,
    /// When `false`, sets `GIT_OPTIONAL_LOCKS=0` so read-only calls never touch index locks.
    pub optional_locks: bool,
}

impl Default for GitExecOptions {
    fn default() -> Self {
        Self::new(DEFAULT_GIT_TIMEOUT)
    }
}

impl GitExecOptions {
    /// Creates execution options with the specified timeout.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            envs: Vec::new(),
            stdin: None,
            git_dir: None,
            literal_pathspecs: false,
            optional_locks: true,
        }
    }

    /// Marks the command as read-only (`GIT_OPTIONAL_LOCKS=0`).
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.optional_locks = false;
        self
    }

    /// Enables `--literal-pathspecs` as a global `git` flag.
    #[must_use]
    pub fn with_literal_pathspecs(mut self) -> Self {
        self.literal_pathspecs = true;
        self
    }

    /// Attaches an explicit `--git-dir <path>` global flag.
    #[must_use]
    pub fn with_git_dir(mut self, git_dir: impl Into<PathBuf>) -> Self {
        self.git_dir = Some(git_dir.into());
        self
    }

    /// Appends a child-scoped environment variable.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<OsString>, val: impl Into<OsString>) -> Self {
        self.envs.push((key.into(), val.into()));
        self
    }

    /// Attaches raw bytes to feed into child `stdin`.
    #[must_use]
    pub fn with_stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }
}

/// Captured stdout/stderr and exit code from a completed `git` CLI command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    pub status_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl GitOutput {
    /// Returns `true` if the command exited with status code `0`.
    #[must_use]
    pub const fn success(&self) -> bool {
        matches!(self.status_code, Some(0))
    }

    /// Decodes `stdout` as UTF-8 (lossy for arbitrary binary output).
    #[must_use]
    pub fn stdout_string(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Decodes `stderr` as UTF-8 (lossy).
    #[must_use]
    pub fn stderr_string(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// Decodes `stdout` and trims trailing CR/LF/whitespace.
    #[must_use]
    pub fn stdout_trimmed(&self) -> String {
        self.stdout_string().trim().to_owned()
    }

    /// Parses NUL-delimited (`-z`) path output into `/`-normalized strings.
    #[must_use]
    pub fn split_nul_paths(&self) -> Vec<String> {
        self.stdout
            .split(|&b| b == 0)
            .filter(|chunk| !chunk.is_empty())
            .map(|chunk| normalize_rel_path(&String::from_utf8_lossy(chunk)))
            .filter(|p| !p.is_empty())
            .collect()
    }
}

/// Thin async runner around the system `git` binary.
///
/// Enforces deterministic locale (`LC_ALL=C`), non-interactive execution (`GIT_TERMINAL_PROMPT=0`),
/// disabled pagers (`--no-pager`, `GIT_PAGER=cat`, `core.pager=cat`), unquoted UTF-8 paths
/// (`core.quotepath=false`), and explicit per-command timeouts.
#[derive(Debug, Clone)]
pub struct GitCli {
    git_bin: PathBuf,
    default_timeout: Duration,
    stdout_limit: Option<usize>,
}

impl Default for GitCli {
    fn default() -> Self {
        Self::new()
    }
}

impl GitCli {
    /// Creates a runner invoking `"git"` from `PATH` with [`DEFAULT_GIT_TIMEOUT`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            git_bin: PathBuf::from("git"),
            default_timeout: DEFAULT_GIT_TIMEOUT,
            stdout_limit: None,
        }
    }

    /// Creates a runner invoking an explicit git executable path.
    #[must_use]
    pub fn with_binary(git_bin: impl Into<PathBuf>) -> Self {
        Self {
            git_bin: git_bin.into(),
            default_timeout: DEFAULT_GIT_TIMEOUT,
            stdout_limit: None,
        }
    }

    /// Only for commands whose consumer needs a prefix, never for path lists.
    pub(super) fn capture_prefix(&self, bytes: usize) -> Self {
        Self {
            stdout_limit: Some(bytes),
            ..self.clone()
        }
    }

    /// Overrides the default timeout used by convenience methods.
    #[must_use]
    pub const fn with_default_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = timeout;
        self
    }

    /// Returns the configured git executable path.
    #[must_use]
    pub fn binary(&self) -> &Path {
        &self.git_bin
    }

    /// Returns the configured default timeout.
    #[must_use]
    pub const fn default_timeout(&self) -> Duration {
        self.default_timeout
    }

    /// Runs `git` with default options and returns an error if exit code != 0.
    pub async fn run<I, S>(&self, cwd: Option<&Path>, args: I) -> Result<GitOutput, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let opts = GitExecOptions::new(self.default_timeout);
        self.run_checked(cwd, args, &opts).await
    }

    /// Runs `git` with custom options and returns [`GitError::CommandFailed`] (with full stderr)
    /// when the exit code is non-zero.
    pub async fn run_checked<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        opts: &GitExecOptions,
    ) -> Result<GitOutput, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let collected: Vec<OsString> = args
            .into_iter()
            .map(|a| a.as_ref().to_os_string())
            .collect();
        let output = self.run_raw(cwd, &collected, opts).await?;
        if output.success() {
            Ok(output)
        } else {
            Err(GitError::CommandFailed {
                args: format_os_args(&collected),
                cwd: cwd.map(Path::to_path_buf),
                exit_code: output.status_code,
                stdout: output.stdout_string(),
                stderr: output.stderr_string(),
            })
        }
    }

    /// Runs `git` and returns raw [`GitOutput`] regardless of non-zero exit code.
    ///
    /// Still returns errors for spawn failures, I/O errors, or timeouts.
    pub async fn run_raw<I, S>(
        &self,
        cwd: Option<&Path>,
        args: I,
        opts: &GitExecOptions,
    ) -> Result<GitOutput, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let user_args: Vec<OsString> = args
            .into_iter()
            .map(|a| a.as_ref().to_os_string())
            .collect();

        let mut cmd = Command::new(&self.git_bin);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        // Global deterministic git options (must precede the subcommand).
        cmd.arg("--no-pager")
            .arg("-c")
            .arg("core.pager=cat")
            .arg("-c")
            .arg("core.quotepath=false");

        if opts.literal_pathspecs {
            cmd.arg("--literal-pathspecs");
        }
        if let Some(git_dir) = &opts.git_dir {
            cmd.arg("--git-dir").arg(git_dir);
        }
        cmd.args(&user_args);

        // Mandatory child-scoped deterministic environment.
        cmd.env("LC_ALL", "C")
            .env("LANG", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat");

        if !opts.optional_locks {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }
        for (k, v) in &opts.envs {
            cmd.env(k, v);
        }

        cmd.stdin(if opts.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|source| GitError::Io {
            context: format!("spawning git binary '{}'", self.git_bin.display()),
            source,
        })?;

        let mut stdin_pipe = child.stdin.take();
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();

        let stdin_payload = opts.stdin.clone();

        let io_and_wait = async {
            let write_fut = async move {
                if let (Some(mut pipe), Some(bytes)) = (stdin_pipe.take(), stdin_payload) {
                    pipe.write_all(&bytes).await?;
                    pipe.shutdown().await?;
                }
                Ok::<(), std::io::Error>(())
            };

            let read_stdout = async move {
                let mut buf = Vec::new();
                if let Some(mut pipe) = stdout_pipe.take() {
                    if let Some(limit) = self.stdout_limit {
                        (&mut pipe).take(limit as u64).read_to_end(&mut buf).await?;
                        // Drain the rest so Git can finish without a blocked pipe
                        // or SIGPIPE. We still check the command's real status.
                        tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
                    } else {
                        pipe.read_to_end(&mut buf).await?;
                    }
                }
                Ok::<Vec<u8>, std::io::Error>(buf)
            };

            let read_stderr = async move {
                let mut buf = Vec::new();
                if let Some(mut pipe) = stderr_pipe.take() {
                    pipe.read_to_end(&mut buf).await?;
                }
                Ok::<Vec<u8>, std::io::Error>(buf)
            };

            let (write_res, out_res, err_res, wait_res) =
                tokio::join!(write_fut, read_stdout, read_stderr, child.wait());

            // Check process wait and pipe reads; tolerate EPIPE on stdin if git exited early.
            let status = wait_res.map_err(|source| GitError::Io {
                context: "waiting for git subprocess".to_owned(),
                source,
            })?;
            let stdout = out_res.map_err(|source| GitError::Io {
                context: "reading git stdout".to_owned(),
                source,
            })?;
            let stderr = err_res.map_err(|source| GitError::Io {
                context: "reading git stderr".to_owned(),
                source,
            })?;
            if let Err(source) = write_res
                && source.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(GitError::Io {
                    context: "writing git stdin".to_owned(),
                    source,
                });
            }

            Ok(GitOutput {
                status_code: status.code(),
                stdout,
                stderr,
            })
        };

        match tokio::time::timeout(opts.timeout, io_and_wait).await {
            Ok(result) => result,
            Err(_) => {
                if let Err(kill_err) = child.kill().await {
                    tracing::debug!(error = %kill_err, "failed to kill timed-out git child");
                }
                Err(GitError::CommandTimedOut {
                    args: format_os_args(&user_args),
                    cwd: cwd.map(Path::to_path_buf),
                    timeout: opts.timeout,
                })
            }
        }
    }
}

fn format_os_args(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Resolved Git repository layout for a given project or worktree directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoLayout {
    /// Canonicalized worktree top-level directory (`--show-toplevel`).
    pub repo_root: PathBuf,
    /// Canonicalized `--git-dir` for this checkout (linked worktree metadata dir or `.git`).
    pub git_dir: PathBuf,
    /// Canonicalized `--git-common-dir` shared across all worktrees (survives worktree deletion).
    pub git_common_dir: PathBuf,
    /// Normalized `/`-separated relative path from `repo_root` to the inspected path (`""` at root).
    pub subdir: String,
}

/// Resolves the Git repository root, `.git` dir, common git dir, and relative subdirectory
/// for `path`.
pub async fn resolve_repo_layout(cli: &GitCli, path: &Path) -> Result<RepoLayout, GitError> {
    if !path.exists() {
        return Err(GitError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path does not exist".to_owned(),
        });
    }
    if !path.is_dir() {
        return Err(GitError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path is not a directory".to_owned(),
        });
    }

    let canonical_input = canonicalize_or_normalize(path);
    let opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let out = cli
        .run_raw(
            Some(&canonical_input),
            [
                "rev-parse",
                "--show-toplevel",
                "--git-dir",
                "--git-common-dir",
            ],
            &opts,
        )
        .await?;

    if !out.success() {
        return Err(GitError::NotAGitRepository {
            path: path.to_path_buf(),
            stderr: out.stderr_string().trim().to_owned(),
        });
    }

    let stdout = out.stdout_string();
    let lines: Vec<&str> = stdout.lines().map(str::trim_end).collect();
    if lines.len() < 3 || lines[0].is_empty() || lines[1].is_empty() || lines[2].is_empty() {
        return Err(GitError::NotAGitRepository {
            path: path.to_path_buf(),
            stderr: format!("unexpected git rev-parse output: {stdout:?}"),
        });
    }

    let repo_root = canonicalize_or_normalize(&resolve_relative(&canonical_input, lines[0]));
    let git_dir = canonicalize_or_normalize(&resolve_relative(&canonical_input, lines[1]));
    let git_common_dir = canonicalize_or_normalize(&resolve_relative(&canonical_input, lines[2]));

    let subdir = match canonical_input.strip_prefix(&repo_root) {
        Ok(rel) => normalize_rel_path(&normalize_git_path(rel)),
        Err(_) => {
            return Err(GitError::InvalidPath {
                path: path.to_path_buf(),
                reason: format!(
                    "resolved path '{}' is not inside repository root '{}'",
                    canonical_input.display(),
                    repo_root.display()
                ),
            });
        }
    };

    Ok(RepoLayout {
        repo_root,
        git_dir,
        git_common_dir,
        subdir,
    })
}

fn resolve_relative(base: &Path, raw: &str) -> PathBuf {
    let candidate = PathBuf::from(raw);
    if candidate.is_absolute() {
        candidate
    } else {
        base.join(candidate)
    }
}

/// Validates a single revision string (commit SHA, branch, or hidden ref) against option
/// injection, range syntax (`..`), and control/whitespace characters.
pub fn validate_revision_arg(rev: &str) -> Result<(), GitError> {
    if rev.is_empty() {
        return Err(GitError::InvalidRevision {
            rev: rev.to_owned(),
            reason: "revision must not be empty".to_owned(),
        });
    }
    if rev.starts_with('-') {
        return Err(GitError::InvalidRevision {
            rev: rev.to_owned(),
            reason: "revision must not start with '-'".to_owned(),
        });
    }
    if rev.contains("..") {
        return Err(GitError::InvalidRevision {
            rev: rev.to_owned(),
            reason: "revision must be a single ref or commit and must not contain '..'".to_owned(),
        });
    }
    if rev.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(GitError::InvalidRevision {
            rev: rev.to_owned(),
            reason: "revision must not contain whitespace or control characters".to_owned(),
        });
    }
    Ok(())
}

/// Normalizes a filesystem path into a `/`-separated string (stripping Windows `\\?\` verbatim prefix).
#[must_use]
pub fn normalize_git_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('\\', "/")
}

/// Normalizes a relative Git path to use `/` separators without leading `./`, redundant `/`,
/// or trailing `/`.
#[must_use]
pub fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        parts.push(seg);
    }
    parts.join("/")
}

/// Canonicalizes `path` when possible (handling macOS `/var` -> `/private/var` and symlinks),
/// falling back to canonicalizing the longest existing ancestor plus lexical normalization
/// for paths that do not yet exist.
#[must_use]
pub fn canonicalize_or_normalize(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return strip_windows_verbatim(canon);
    }

    // Walk upwards until an existing ancestor can be canonicalized.
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = path;
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => break,
        }
    }

    let mut base = std::fs::canonicalize(cur)
        .map(strip_windows_verbatim)
        .unwrap_or_else(|_| lexical_normalize(cur));

    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    lexical_normalize(&base)
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str()
            && let Some(rest) = s.strip_prefix(r"\\?\")
        {
            return PathBuf::from(rest);
        }
    }
    path
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rel_path_cleans_separators() {
        assert_eq!(
            normalize_rel_path(r".\apps\desktop\src\"),
            "apps/desktop/src"
        );
        assert_eq!(normalize_rel_path("./a//b/./c/"), "a/b/c");
        assert_eq!(normalize_rel_path(""), "");
        assert_eq!(normalize_rel_path("."), "");
    }

    #[test]
    fn validate_revision_rejects_option_injection_and_controls() {
        assert!(validate_revision_arg("HEAD").is_ok());
        assert!(validate_revision_arg("refs/pigcode/checkpoints/t1/r1/baseline").is_ok());
        assert!(validate_revision_arg("").is_err());
        assert!(validate_revision_arg("--exec=evil").is_err());
        assert!(validate_revision_arg("abc\ndef").is_err());
        assert!(validate_revision_arg("abc def").is_err());
        assert!(validate_revision_arg("abc\0def").is_err());
        assert!(validate_revision_arg("HEAD~1..HEAD").is_err());
        assert!(validate_revision_arg("main...feat").is_err());
        assert!(validate_revision_arg("..").is_err());
    }
}
