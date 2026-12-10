//! Fail-safe global Emergency Stop (`<profile_dir>/ESTOP`) sentinel controller.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use pigcode_protocol::BotEstopStatus;
use serde::{Deserialize, Serialize};

use crate::config::{ConfigError, ensure_private_dir, sync_parent_dir, write_private_file_atomic};
use crate::storage::now_utc_iso8601;

use super::BotError;
use super::home::file_mtime_rfc3339;
#[cfg(unix)]
use super::home::same_unix_file_identity;

/// Canonical filename for the Host-wide fail-safe Emergency Stop sentinel inside `profile_dir`.
pub const ESTOP_FILE_NAME: &str = "ESTOP";

/// Maximum byte length permitted for an `ESTOP` reason string persisted by [`EstopController::set`].
pub const MAX_ESTOP_REASON_BYTES: usize = 1024;

const FAIL_SAFE_UNREADABLE_REASON: &str = "ESTOP sentinel unreadable (fail-safe engaged)";
const MAX_ESTOP_READ_BYTES: usize = 8192;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EstopPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
}

/// Controller for reading and toggling `<profile_dir>/ESTOP`.
#[derive(Debug, Clone)]
pub struct EstopController {
    path: PathBuf,
}

impl EstopController {
    /// Creates an [`EstopController`] watching `<profile_dir>/ESTOP`.
    #[must_use]
    pub fn new(profile_dir: &Path) -> Self {
        Self {
            path: profile_dir.join(ESTOP_FILE_NAME),
        }
    }

    /// Returns the sentinel file path (`<profile_dir>/ESTOP`).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn valid_parent_dir(&self) -> Option<&Path> {
        let parent = self.path.parent()?;
        if parent.as_os_str().is_empty() || parent.to_str().is_some_and(|s| s.trim().is_empty()) {
            return None;
        }
        Some(parent)
    }

    /// Inspects `<profile_dir>/ESTOP` with fail-safe semantics:
    /// - Empty `profile_dir` => **fail-safe engaged** (never probes `./ESTOP` in CWD)
    /// - `ErrorKind::NotFound` with valid/missing parent dir => disengaged (`engaged = false`)
    /// - Present regular file => engaged (`engaged = true`), parsing JSON or trimmed plain text reason
    /// - Any other I/O error, symlink/non-regular file, identity swap, or oversized payload =>
    ///   **fail-safe engaged** (`engaged = true`)
    #[must_use]
    pub fn status(&self) -> BotEstopStatus {
        let Some(parent) = self.valid_parent_dir() else {
            return fail_safe_engaged();
        };

        let lstat_meta = match fs::symlink_metadata(&self.path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Cross-platform guard (including Windows where `ERROR_PATH_NOT_FOUND` maps to
                // `NotFound` even when `parent` is a regular file): verify `parent` is either a
                // directory or genuinely absent.
                match fs::metadata(parent) {
                    Ok(parent_meta) if parent_meta.is_dir() => {
                        return BotEstopStatus {
                            engaged: false,
                            reason: None,
                            updated_at: None,
                        };
                    }
                    Err(parent_err) if parent_err.kind() == io::ErrorKind::NotFound => {
                        return BotEstopStatus {
                            engaged: false,
                            reason: None,
                            updated_at: None,
                        };
                    }
                    Ok(_) | Err(_) => return fail_safe_engaged(),
                }
            }
            Err(_) => return fail_safe_engaged(),
        };

        // Never follow symlinks or block opening FIFOs/directories; fail-safe engaged instead.
        if lstat_meta.file_type().is_symlink() || !lstat_meta.is_file() {
            return fail_safe_engaged();
        }

        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(_) => return fail_safe_engaged(),
        };
        let file_meta = match file.metadata() {
            Ok(meta) => meta,
            Err(_) => return fail_safe_engaged(),
        };
        if !file_meta.is_file() {
            return fail_safe_engaged();
        }
        #[cfg(unix)]
        if !same_unix_file_identity(&file_meta, &lstat_meta) {
            return fail_safe_engaged();
        }

        let mut buf = Vec::new();
        let read_cap = (MAX_ESTOP_READ_BYTES as u64).saturating_add(1);
        if file.take(read_cap).read_to_end(&mut buf).is_err() {
            return fail_safe_engaged();
        }
        if buf.len() > MAX_ESTOP_READ_BYTES {
            return fail_safe_engaged();
        }

        let raw = String::from_utf8_lossy(&buf);
        let trimmed = raw.trim();

        if let Ok(payload) = serde_json::from_str::<EstopPayload>(trimmed) {
            let reason = payload
                .reason
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty());
            let updated_at = payload
                .updated_at
                .map(|ts| ts.trim().to_owned())
                .filter(|ts| !ts.is_empty())
                .or_else(|| file_mtime_rfc3339(&file_meta));
            return BotEstopStatus {
                engaged: true,
                reason,
                updated_at,
            };
        }

        // Fallback for manual `touch ~/.pigcode/ESTOP` or plain-text notes.
        let reason = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        BotEstopStatus {
            engaged: true,
            reason,
            updated_at: file_mtime_rfc3339(&file_meta),
        }
    }

    /// Returns `true` when global `ESTOP` is engaged (including fail-safe on unreadable path).
    #[must_use]
    pub fn is_engaged(&self) -> bool {
        self.status().engaged
    }

    /// Engages or disengages global `ESTOP` atomically.
    pub fn set(&self, engaged: bool, reason: Option<String>) -> Result<BotEstopStatus, BotError> {
        let parent = self
            .valid_parent_dir()
            .ok_or(ConfigError::EmptyProfileDir)?;

        if engaged {
            let normalized_reason = reason
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty());
            if let Some(ref r) = normalized_reason
                && r.len() > MAX_ESTOP_REASON_BYTES
            {
                return Err(BotError::InvalidInput(format!(
                    "ESTOP reason length {} exceeds maximum {MAX_ESTOP_REASON_BYTES} bytes",
                    r.len()
                )));
            }

            ensure_private_dir(parent)?;

            let updated_at = now_utc_iso8601();
            let payload = EstopPayload {
                reason: normalized_reason.clone(),
                updated_at: Some(updated_at.clone()),
            };
            let mut bytes = serde_json::to_vec_pretty(&payload).map_err(|err| {
                BotError::InvalidInput(format!("failed to serialize ESTOP payload: {err}"))
            })?;
            bytes.push(b'\n');

            write_private_file_atomic(&self.path, &bytes).map_err(|source| BotError::Io {
                path: self.path.clone(),
                source,
            })?;

            Ok(BotEstopStatus {
                engaged: true,
                reason: normalized_reason,
                updated_at: Some(updated_at),
            })
        } else {
            match fs::remove_file(&self.path) {
                Ok(()) => {
                    sync_parent_dir(&self.path);
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => match fs::metadata(parent) {
                    Ok(parent_meta) if !parent_meta.is_dir() => {
                        return Err(ConfigError::ProfilePathNotDirectory {
                            path: parent.to_path_buf(),
                        }
                        .into());
                    }
                    Ok(_) => {}
                    Err(parent_err) if parent_err.kind() == io::ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(BotError::Io {
                            path: parent.to_path_buf(),
                            source,
                        });
                    }
                },
                Err(source) => {
                    return Err(BotError::Io {
                        path: self.path.clone(),
                        source,
                    });
                }
            }

            Ok(BotEstopStatus {
                engaged: false,
                reason: None,
                updated_at: None,
            })
        }
    }
}

fn fail_safe_engaged() -> BotEstopStatus {
    BotEstopStatus {
        engaged: true,
        reason: Some(FAIL_SAFE_UNREADABLE_REASON.to_owned()),
        updated_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn estop_toggles_cleanly_with_json_payload_and_private_permissions() {
        let dir = tempdir().expect("tempdir");
        let estop = EstopController::new(dir.path());
        assert_eq!(estop.path(), dir.path().join(ESTOP_FILE_NAME));
        assert!(!estop.is_engaged());
        assert_eq!(
            estop.status(),
            BotEstopStatus {
                engaged: false,
                reason: None,
                updated_at: None,
            }
        );

        let engaged = estop
            .set(true, Some("manual pause".into()))
            .expect("engage estop");
        assert!(engaged.engaged);
        assert_eq!(engaged.reason.as_deref(), Some("manual pause"));
        assert!(engaged.updated_at.is_some());
        assert!(estop.is_engaged());
        assert_eq!(estop.status(), engaged);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(estop.path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let disengaged = estop.set(false, None).expect("disengage estop");
        assert!(!disengaged.engaged);
        assert_eq!(disengaged.reason, None);
        assert_eq!(disengaged.updated_at, None);
        assert!(!estop.is_engaged());

        // Idempotent disengage when file is already absent
        let disengaged_again = estop.set(false, None).expect("idempotent disengage");
        assert!(!disengaged_again.engaged);
    }

    #[test]
    fn estop_recognizes_manual_touch_and_plain_text_files() {
        let dir = tempdir().expect("tempdir");
        let estop = EstopController::new(dir.path());

        // Simulates `touch ~/.pigcode/ESTOP`
        fs::write(estop.path(), "").expect("touch ESTOP");
        let empty_status = estop.status();
        assert!(empty_status.engaged);
        assert_eq!(empty_status.reason, None);

        // Simulates `echo "incident response" > ~/.pigcode/ESTOP`
        fs::write(estop.path(), "  incident response \n").expect("write text ESTOP");
        let text_status = estop.status();
        assert!(text_status.engaged);
        assert_eq!(text_status.reason.as_deref(), Some("incident response"));
    }

    #[test]
    fn estop_fails_safe_on_empty_profile_unreadable_oversized_and_symlinked_sentinels() {
        // Empty profile_dir MUST fail-safe in status() and reject set() without touching CWD
        for empty in [Path::new(""), Path::new("   ")] {
            let empty_estop = EstopController::new(empty);
            let st = empty_estop.status();
            assert!(st.engaged);
            assert_eq!(st.reason.as_deref(), Some(FAIL_SAFE_UNREADABLE_REASON));
            assert!(matches!(
                empty_estop.set(true, Some("nope".into())),
                Err(BotError::Config(ConfigError::EmptyProfileDir))
            ));
            assert!(matches!(
                empty_estop.set(false, None),
                Err(BotError::Config(ConfigError::EmptyProfileDir))
            ));
        }

        // Passing a regular file as profile_dir makes `<file>/ESTOP` fail-safe even under root
        let dir = tempdir().expect("tempdir");
        let regular_file = dir.path().join("not-a-dir");
        fs::write(&regular_file, "blocker").expect("write blocker file");
        let broken_estop = EstopController::new(&regular_file);
        let status = broken_estop.status();
        assert!(
            status.engaged,
            "unreadable ESTOP path MUST fail-safe engaged"
        );
        assert_eq!(status.reason.as_deref(), Some(FAIL_SAFE_UNREADABLE_REASON));

        // Non-regular directory at ESTOP path also stays safely engaged
        let dir2 = tempdir().expect("tempdir 2");
        fs::create_dir(dir2.path().join(ESTOP_FILE_NAME)).expect("dir at ESTOP");
        let dir_estop = EstopController::new(dir2.path());
        assert!(dir_estop.is_engaged());

        // Overlong reason rejected before writing
        let dir3 = tempdir().expect("tempdir 3");
        let estop3 = EstopController::new(dir3.path());
        assert!(matches!(
            estop3.set(true, Some("x".repeat(MAX_ESTOP_REASON_BYTES + 1))),
            Err(BotError::InvalidInput(_))
        ));
        assert!(!estop3.is_engaged());

        // Oversized ESTOP file on disk fails safe cleanly without leaking huge contents
        fs::write(estop3.path(), "z".repeat(MAX_ESTOP_READ_BYTES + 64))
            .expect("write oversized ESTOP");
        let oversized_status = estop3.status();
        assert!(oversized_status.engaged);
        assert_eq!(
            oversized_status.reason.as_deref(),
            Some(FAIL_SAFE_UNREADABLE_REASON)
        );

        // Symlinked ESTOP must fail safe WITHOUT leaking target file contents
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tempdir().expect("outside tempdir");
            let secret_path = outside.path().join("secret.txt");
            fs::write(&secret_path, "SUPER_SECRET_CREDENTIAL_42").expect("write secret");

            let dir_sym = tempdir().expect("symlink tempdir");
            let sym_estop = EstopController::new(dir_sym.path());
            symlink(&secret_path, sym_estop.path()).expect("symlink ESTOP");
            let sym_status = sym_estop.status();
            assert!(sym_status.engaged);
            assert_eq!(
                sym_status.reason.as_deref(),
                Some(FAIL_SAFE_UNREADABLE_REASON)
            );
            assert!(
                !sym_status
                    .reason
                    .as_deref()
                    .unwrap_or("")
                    .contains("SUPER_SECRET_CREDENTIAL_42")
            );
        }

        // Unreadable ESTOP file (chmod 0o000) fails safe on non-root POSIX
        #[cfg(unix)]
        if rustix::process::getuid().as_raw() != 0 {
            use std::os::unix::fs::PermissionsExt;
            let dir4 = tempdir().expect("tempdir 4");
            let estop4 = EstopController::new(dir4.path());
            fs::write(estop4.path(), "secret").expect("write estop");
            fs::set_permissions(estop4.path(), fs::Permissions::from_mode(0o000))
                .expect("chmod 000");
            let st = estop4.status();
            // Restore permissions before asserting so tempdir cleanup always succeeds
            fs::set_permissions(estop4.path(), fs::Permissions::from_mode(0o600))
                .expect("restore chmod 600");
            assert!(st.engaged);
            assert_eq!(st.reason.as_deref(), Some(FAIL_SAFE_UNREADABLE_REASON));
        }
    }
}
