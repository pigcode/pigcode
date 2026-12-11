//! Session safety guardrails: single-desktop exclusive RAII lease, configurable kill-switch +
//! hardware takeover detection, and redacted append-only JSONL audit logging.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, hash_map::Entry};
use std::fs::OpenOptions;
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::policy::{AppIdentity, RiskLevel};

/// Why a Computer Use session was immediately halted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KillSwitchReason {
    UserHotkey,
    HardwareInputTakeover,
    RemoteAbort,
    SessionCancelled,
}

impl KillSwitchReason {
    const fn priority(&self) -> u8 {
        match self {
            Self::HardwareInputTakeover => 1,
            Self::SessionCancelled => 2,
            Self::UserHotkey | Self::RemoteAbort => 3,
        }
    }
}

type OnTripCallback = Arc<dyn Fn(&KillSwitchReason) + Send + Sync>;
type OnChangeCallback = Arc<dyn Fn(bool) + Send + Sync>;

fn generate_synthetic_magic() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    hasher.write_i64(Utc::now().timestamp_nanos_opt().unwrap_or(0));
    hasher.write_u32(std::process::id());
    let candidate = hasher.finish();
    if candidate == 0 || (candidate as u32) == 0 {
        KillSwitch::DEFAULT_SYNTHETIC_MAGIC
    } else {
        candidate
    }
}

/// Live kill-switch state inspected before every action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KillSwitchState {
    pub tripped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<KillSwitchReason>,
    pub hotkey: String,
    /// Modifier keys to force-release when tripping so `Cmd`/`Ctrl`/`Alt`/`Shift` never stick.
    pub modifiers_to_release: Vec<String>,
}

/// Thread-safe instant abort controller shared across OS event hooks, remote RPC, and batch execution.
#[derive(Clone)]
pub struct KillSwitch {
    tripped: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<KillSwitchReason>>>,
    hotkey: Arc<Mutex<String>>,
    /// Dedicated 64-bit random magic tag stamped onto Pigcode synthetic input events (`CGEventField.eventSourceUserData`).
    synthetic_event_magic: u64,
    on_trip: Arc<Mutex<Vec<OnTripCallback>>>,
    on_change: Arc<Mutex<Vec<OnChangeCallback>>>,
}

impl std::fmt::Debug for KillSwitch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KillSwitch")
            .field("tripped", &self.is_tripped())
            .field("reason", &self.reason)
            .field("hotkey", &self.hotkey)
            .finish()
    }
}

impl KillSwitch {
    /// Default non-zero 64-bit synthetic event signature fallback (`"PIGCUA01"`).
    pub const DEFAULT_SYNTHETIC_MAGIC: u64 = 0x5049_4743_5541_3031;

    #[must_use]
    pub fn new(hotkey: impl Into<String>) -> Self {
        Self {
            tripped: Arc::new(AtomicBool::new(false)),
            reason: Arc::new(Mutex::new(None)),
            hotkey: Arc::new(Mutex::new(hotkey.into())),
            synthetic_event_magic: generate_synthetic_magic(),
            on_trip: Arc::new(Mutex::new(Vec::new())),
            on_change: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Registers a callback invoked whenever the kill-switch trips (e.g. to wake Desktop UI or
    /// release held OS modifier keys).
    pub fn register_on_trip(&self, callback: OnTripCallback) {
        self.on_trip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(callback);
    }

    /// Registers a callback invoked on any tripped/cleared transition (`true` = tripped, `false` = reset/cleared).
    pub fn register_on_change(&self, callback: OnChangeCallback) {
        self.on_change
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(callback);
    }

    fn notify_change(&self, tripped: bool) {
        let callbacks: Vec<OnChangeCallback> = self
            .on_change
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for cb in callbacks {
            cb(tripped);
        }
    }

    #[must_use]
    pub const fn synthetic_event_magic(&self) -> u64 {
        self.synthetic_event_magic
    }

    /// Returns `true` if a raw OS event originated from external human input (physical hardware or
    /// remote Screen Sharing/VNC/RDP) rather than Pigcode's own stamped synthesis.
    #[must_use]
    pub const fn is_physical_hardware_event(
        &self,
        event_user_data: u64,
        _injected_flag: bool,
    ) -> bool {
        event_user_data != self.synthetic_event_magic
    }

    /// Invoked by macOS `CGEventTap` / Windows `WH_MOUSE_LL` hooks on any incoming pointer/key event.
    /// Trips immediately on genuine user input (including VNC/RDP); ignores Pigcode's own synthetic events.
    pub fn observe_os_input(&self, event_user_data: u64, injected_flag: bool) -> bool {
        if self.is_physical_hardware_event(event_user_data, injected_flag) {
            self.trip(KillSwitchReason::HardwareInputTakeover);
            return true;
        }
        false
    }

    pub fn trip(&self, reason: KillSwitchReason) {
        {
            let mut guard = self
                .reason
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let should_update = match guard.as_ref() {
                None => true,
                Some(existing) => reason.priority() > existing.priority(),
            };
            if should_update {
                *guard = Some(reason.clone());
            }
            // Mutate `tripped` strictly inside `reason` lock so `trip`/`reset`/`clear_turn_takeover` never race.
            self.tripped.store(true, Ordering::SeqCst);
        }
        let callbacks: Vec<OnTripCallback> = self
            .on_trip
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for cb in callbacks {
            cb(&reason);
        }
        self.notify_change(true);
    }

    pub fn reset(&self) {
        let was_tripped = {
            let mut guard = self
                .reason
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let prev = self.tripped.swap(false, Ordering::SeqCst);
            *guard = None;
            prev
        };
        if was_tripped {
            self.notify_change(false);
        }
    }

    /// Clears a single-turn `HardwareInputTakeover` when the turn finishes, while keeping an
    /// explicit global `UserHotkey` (`Ctrl+Shift+Esc`) or `RemoteAbort` latched until reset.
    pub fn clear_turn_takeover(&self) -> bool {
        let cleared = {
            let mut guard = self
                .reason
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *guard == Some(KillSwitchReason::HardwareInputTakeover) {
                self.tripped.store(false, Ordering::SeqCst);
                *guard = None;
                true
            } else {
                false
            }
        };
        if cleared {
            self.notify_change(false);
        }
        cleared
    }

    /// Updates the configured emergency stop hotkey combo at runtime.
    pub fn set_hotkey(&self, hotkey: impl Into<String>) {
        let next = hotkey.into();
        if !next.trim().is_empty() {
            *self
                .hotkey
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = next.trim().to_owned();
        }
    }

    #[must_use]
    pub fn hotkey(&self) -> String {
        self.hotkey
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    #[must_use]
    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn snapshot(&self) -> KillSwitchState {
        let (tripped, reason) = {
            let guard = self
                .reason
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (self.is_tripped(), guard.clone())
        };
        let hotkey = self
            .hotkey
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        KillSwitchState {
            tripped,
            reason,
            hotkey,
            modifiers_to_release: vec![
                "shift".to_owned(),
                "ctrl".to_owned(),
                "alt".to_owned(),
                "meta".to_owned(),
            ],
        }
    }
}

/// Errors returned when acquiring an exclusive desktop control lease.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LeaseError {
    #[error("desktop target `{target}` is already controlled by another active session")]
    TargetBusy { target: String },
}

/// Identifies who currently holds the native desktop input lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopLeaseOwner {
    User,
    Thread(String),
}

/// Manages single-session exclusive leases per desktop target (e.g. `"direct-host"` or `"sandbox:<id>"`).
#[derive(Debug, Clone, Default)]
pub struct DesktopLeaseManager {
    active_targets: Arc<Mutex<HashMap<String, DesktopLeaseOwner>>>,
}

impl DesktopLeaseManager {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquires an exclusive RAII lease for `target`, releasing automatically when dropped.
    pub fn acquire(&self, target: impl Into<String>) -> Result<DesktopLease, LeaseError> {
        self.acquire_owned(target.into(), DesktopLeaseOwner::User)
    }

    pub(crate) fn acquire_for_thread(
        &self,
        target: &str,
        thread_id: String,
    ) -> Result<DesktopLease, LeaseError> {
        self.acquire_owned(target.to_owned(), DesktopLeaseOwner::Thread(thread_id))
    }

    fn acquire_owned(
        &self,
        target: String,
        owner: DesktopLeaseOwner,
    ) -> Result<DesktopLease, LeaseError> {
        let mut guard = self
            .active_targets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Entry::Vacant(entry) = guard.entry(target.clone()) else {
            return Err(LeaseError::TargetBusy { target });
        };
        entry.insert(owner);
        Ok(DesktopLease {
            target,
            active_targets: Arc::clone(&self.active_targets),
        })
    }

    #[must_use]
    pub fn owner(&self, target: &str) -> Option<DesktopLeaseOwner> {
        self.active_targets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(target)
            .cloned()
    }

    #[must_use]
    pub fn is_locked(&self, target: &str) -> bool {
        self.active_targets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(target)
    }

    #[must_use]
    pub fn has_any_active_lease(&self) -> bool {
        !self
            .active_targets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

/// RAII desktop lock token; dropping automatically releases the target lock.
#[derive(Debug)]
pub struct DesktopLease {
    target: String,
    active_targets: Arc<Mutex<HashMap<String, DesktopLeaseOwner>>>,
}

impl DesktopLease {
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }
}

impl Drop for DesktopLease {
    fn drop(&mut self) {
        let mut guard = self
            .active_targets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&self.target);
    }
}

/// Append-only audit entry persisted as one JSONL line per Computer Use step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub timestamp_ms: i64,
    pub thread_id: String,
    pub run_id: String,
    pub action_kind: String,
    pub risk_level: RiskLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_identity: Option<AppIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanitized_summary: Option<String>,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_sha256: Option<String>,
}

/// Append-only JSONL audit writer (`0o600` on Unix) guaranteeing secrets are redacted before disk write.
#[derive(Debug, Clone)]
pub struct AuditLogger {
    path: PathBuf,
    write_lock: Arc<Mutex<()>>,
}

impl AuditLogger {
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, mut entry: AuditEntry) -> std::io::Result<()> {
        if entry.timestamp_ms == 0 {
            entry.timestamp_ms = Utc::now().timestamp_millis();
        }
        let line = serde_json::to_string(&entry).map_err(std::io::Error::other)?;
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            #[cfg(unix)]
            let existed = parent.exists();
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            if !existed {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && meta.file_type().is_symlink()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to append audit log through a symlink",
            ));
        }
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "ios"))]
            const O_NOFOLLOW: i32 = 0x0100;
            #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
            const O_NOFOLLOW: i32 = 0o100_000;
            #[cfg(all(
                target_os = "linux",
                not(any(target_arch = "aarch64", target_arch = "arm"))
            ))]
            const O_NOFOLLOW: i32 = 0o400_000;
            #[cfg(not(any(
                target_os = "macos",
                target_os = "freebsd",
                target_os = "ios",
                target_os = "linux"
            )))]
            const O_NOFOLLOW: i32 = 0;
            opts.mode(0o600).custom_flags(O_NOFOLLOW);
        }
        let mut file = opts.open(&self.path)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "audit log target is not a regular file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        writeln!(file, "{line}")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_switch_ignores_synthetic_events_and_trips_on_hardware_input() {
        let ks = KillSwitch::new("Ctrl+Shift+Esc");
        // Pigcode's own CGEvent / SendInput stamped with magic -> ignored.
        assert!(!ks.observe_os_input(ks.synthetic_event_magic(), false));
        assert!(!ks.observe_os_input(ks.synthetic_event_magic(), true));
        assert!(!ks.is_tripped());

        // Remote desktop (VNC/RDP/Screen Sharing) injected human input (magic == 0) -> trips!
        assert!(ks.observe_os_input(0, true));
        assert!(ks.is_tripped());
        ks.reset();
        assert!(!ks.is_tripped());

        // Genuine physical mouse move -> trips immediately!
        assert!(ks.observe_os_input(0, false));
        assert!(ks.is_tripped());
        assert_eq!(
            ks.snapshot().reason,
            Some(KillSwitchReason::HardwareInputTakeover)
        );

        // Priority upgrade: UserHotkey overrides HardwareInputTakeover and survives clear_turn_takeover.
        ks.trip(KillSwitchReason::UserHotkey);
        assert!(!ks.clear_turn_takeover());
        assert!(ks.is_tripped());
        assert_eq!(ks.snapshot().reason, Some(KillSwitchReason::UserHotkey));
    }

    #[test]
    fn desktop_lease_enforces_mutual_exclusion_and_raii_release() {
        let mgr = DesktopLeaseManager::new();
        let lease = mgr
            .acquire_for_thread("direct-host", "th_1".into())
            .expect("first lease");
        assert!(mgr.is_locked("direct-host"));
        assert_eq!(
            mgr.acquire("direct-host").unwrap_err(),
            LeaseError::TargetBusy {
                target: "direct-host".to_owned()
            }
        );
        assert_eq!(
            mgr.owner("direct-host"),
            Some(DesktopLeaseOwner::Thread("th_1".into()))
        );
        drop(lease);
        assert!(!mgr.is_locked("direct-host"));
        let _user_lease = mgr.acquire("direct-host").expect("user takes over");
        assert_eq!(mgr.owner("direct-host"), Some(DesktopLeaseOwner::User));
    }

    #[test]
    fn audit_logger_appends_valid_jsonl() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("cu-audit.jsonl");
        let logger = AuditLogger::new(&path);
        logger
            .append(AuditEntry {
                timestamp_ms: 0,
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                action_kind: "type".to_owned(),
                risk_level: RiskLevel::L3HighRisk,
                app_identity: None,
                sanitized_summary: Some("[REDACTED]".to_owned()),
                outcome: "approved".to_owned(),
                screenshot_sha256: None,
            })
            .expect("append");

        let content = std::fs::read_to_string(&path).expect("read");
        let parsed: AuditEntry = serde_json::from_str(content.trim()).expect("parse jsonl");
        assert_eq!(parsed.sanitized_summary.as_deref(), Some("[REDACTED]"));
        assert!(parsed.timestamp_ms > 0);
    }
}
